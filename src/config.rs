use anyhow::{Context, Result};
use kdl::KdlDocument;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{debug, info};

use conchy_config::{
    ast::merge_documents_mut,
    schema::session::{
        default_session_kdl, parse_session_config, IdleConfig as KdlIdleConfig,
        SessionConfig as KdlSessionConfig, SessionRestoreConfig as KdlSessionRestoreConfig,
        SessionRestoreMode,
    },
    store::{resolve_defaults_dir, resolve_system_dir},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    Always,
    #[default]
    OnFailure,
    Never,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub restart: RestartPolicy,
    #[serde(default = "default_restart_delay_ms")]
    pub restart_delay_ms: u64,
    #[serde(default = "default_max_restarts")]
    pub max_restarts: u32,
    #[serde(default = "default_restart_window_secs")]
    pub restart_window_secs: u64,
    #[serde(default = "default_wait_for_wayland")]
    pub wait_for_wayland: bool,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_restart_delay_ms() -> u64 {
    500
}

fn default_max_restarts() -> u32 {
    5
}

fn default_restart_window_secs() -> u64 {
    60
}

fn default_wait_for_wayland() -> bool {
    true
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositorConfig {
    #[serde(default = "default_compositor_command")]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

fn default_compositor_command() -> String {
    "conchy-wm".to_string()
}

impl Default for CompositorConfig {
    fn default() -> Self {
        Self {
            command: default_compositor_command(),
            args: Vec::new(),
            env: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSettings {
    #[serde(default = "default_socket_wait_timeout")]
    pub socket_wait_timeout_secs: u64,
    #[serde(default = "default_true")]
    pub autostart: bool,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

fn default_socket_wait_timeout() -> u64 {
    10
}

impl Default for SessionSettings {
    fn default() -> Self {
        Self {
            socket_wait_timeout_secs: default_socket_wait_timeout(),
            autostart: true,
            env: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleConfig {
    #[serde(default = "default_idle_lock_secs")]
    pub lock_secs: u64,
    #[serde(default = "default_idle_screen_off_secs")]
    pub screen_off_secs: u64,
    #[serde(default = "default_idle_suspend_secs")]
    pub suspend_secs: u64,
    #[serde(default = "default_true")]
    pub suspend_on_battery_only: bool,
    #[serde(default = "default_idle_hibernate_delay_secs")]
    pub hibernate_delay_secs: u64,
}

fn default_idle_lock_secs() -> u64 {
    300
}

fn default_idle_screen_off_secs() -> u64 {
    330
}

fn default_idle_suspend_secs() -> u64 {
    900
}

fn default_idle_hibernate_delay_secs() -> u64 {
    10800
}

impl Default for IdleConfig {
    fn default() -> Self {
        Self {
            lock_secs: default_idle_lock_secs(),
            screen_off_secs: default_idle_screen_off_secs(),
            suspend_secs: default_idle_suspend_secs(),
            suspend_on_battery_only: true,
            hibernate_delay_secs: default_idle_hibernate_delay_secs(),
        }
    }
}

impl From<KdlIdleConfig> for IdleConfig {
    fn from(idle: KdlIdleConfig) -> Self {
        Self {
            lock_secs: idle.lock_secs,
            screen_off_secs: idle.screen_off_secs,
            suspend_secs: idle.suspend_secs,
            suspend_on_battery_only: idle.suspend_on_battery_only,
            hibernate_delay_secs: idle.hibernate_delay_secs,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRestoreSettings {
    #[serde(default)]
    pub mode: SessionRestoreMode,
    #[serde(default = "default_restore_slot_timeout")]
    pub slot_timeout_secs: u64,
    #[serde(default = "default_restore_exclude")]
    pub exclude: Vec<String>,
}

fn default_restore_slot_timeout() -> u64 {
    20
}

fn default_restore_exclude() -> Vec<String> {
    KdlSessionRestoreConfig::default().exclude
}

impl Default for SessionRestoreSettings {
    fn default() -> Self {
        let def = KdlSessionRestoreConfig::default();
        Self {
            mode: def.mode,
            slot_timeout_secs: def.slot_timeout_secs,
            exclude: def.exclude,
        }
    }
}

impl From<KdlSessionRestoreConfig> for SessionRestoreSettings {
    fn from(r: KdlSessionRestoreConfig) -> Self {
        Self {
            mode: r.mode,
            slot_timeout_secs: r.slot_timeout_secs,
            exclude: r.exclude,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub session: SessionSettings,
    #[serde(default)]
    pub compositor: CompositorConfig,
    #[serde(default)]
    pub idle: IdleConfig,
    #[serde(default)]
    pub restore: SessionRestoreSettings,
    #[serde(default)]
    pub services: Vec<ServiceConfig>,
}

impl From<KdlSessionConfig> for Config {
    fn from(s: KdlSessionConfig) -> Self {
        Self {
            session: SessionSettings {
                socket_wait_timeout_secs: s.socket_wait_timeout_secs,
                autostart: s.autostart,
                env: s.env,
            },
            compositor: CompositorConfig {
                command: s.compositor,
                args: s.compositor_args,
                env: HashMap::new(),
            },
            idle: s.idle.into(),
            restore: s.restore.into(),
            services: s
                .services
                .into_iter()
                .map(|svc| ServiceConfig {
                    name: svc.name,
                    command: svc.command,
                    args: svc.args,
                    restart: match svc.restart.as_str() {
                        "always" => RestartPolicy::Always,
                        "never" => RestartPolicy::Never,
                        _ => RestartPolicy::OnFailure,
                    },
                    restart_delay_ms: 1000,
                    max_restarts: 10,
                    restart_window_secs: 60,
                    wait_for_wayland: svc.wait_for_wayland,
                    env: HashMap::new(),
                    enabled: true,
                })
                .collect(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        let doc: KdlDocument = default_session_kdl().parse().unwrap();
        let kdl_cfg = parse_session_config(&doc).unwrap();
        kdl_cfg.into()
    }
}

impl Config {
    /// Attempt to load configuration from given path, or fallback to standard XDG/system paths.
    /// Supports both session.kdl (standard) and session.toml (legacy).
    pub fn load(custom_path: Option<&Path>) -> Result<Self> {
        if let Some(path) = custom_path {
            info!("Loading configuration from explicit path: {:?}", path);
            let content = std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read config file {:?}", path))?;

            if path.extension().and_then(|s| s.to_str()) == Some("kdl") {
                let doc: KdlDocument = content
                    .parse()
                    .with_context(|| format!("Failed to parse KDL syntax in {:?}", path))?;
                let kdl_cfg = parse_session_config(&doc).with_context(|| {
                    format!("Failed to validate KDL session config in {:?}", path)
                })?;
                return Ok(kdl_cfg.into());
            }

            let config: Config = toml::from_str(&content)
                .with_context(|| format!("Failed to parse TOML configuration from {:?}", path))?;
            return Ok(config);
        }

        // Standard search paths: layered factory defaults -> system /etc/conchy -> user ~/.config/conchy.
        let user_kdl = user_session_path("session.kdl");
        let user_toml = user_session_path("session.toml");
        if user_kdl.as_ref().is_none_or(|p| !p.is_file()) {
            if let Some(toml_path) = user_toml.filter(|p| p.is_file()) {
                info!(
                    "Found legacy TOML session configuration at: {:?}",
                    toml_path
                );
                let content = std::fs::read_to_string(&toml_path)
                    .with_context(|| format!("Failed to read config file {:?}", toml_path))?;
                let config: Config = toml::from_str(&content).with_context(|| {
                    format!("Failed to parse TOML configuration from {:?}", toml_path)
                })?;
                return Ok(config);
            }
        }

        let defaults_kdl = resolve_defaults_dir().join("session.kdl");
        let mut doc: KdlDocument = if defaults_kdl.is_file() {
            info!("Loading factory session defaults from: {:?}", defaults_kdl);
            let content = std::fs::read_to_string(&defaults_kdl)
                .with_context(|| format!("Failed to read config file {:?}", defaults_kdl))?;
            content
                .parse()
                .with_context(|| format!("Failed to parse KDL syntax in {:?}", defaults_kdl))?
        } else {
            default_session_kdl()
                .parse()
                .context("Failed to parse built-in session defaults")?
        };

        let sys_kdl = resolve_system_dir().join("session.kdl");
        if sys_kdl.is_file() {
            info!("Merging system session overrides from: {:?}", sys_kdl);
            let content = std::fs::read_to_string(&sys_kdl)
                .with_context(|| format!("Failed to read config file {:?}", sys_kdl))?;
            let sys_doc: KdlDocument = content
                .parse()
                .with_context(|| format!("Failed to parse KDL syntax in {:?}", sys_kdl))?;
            merge_documents_mut(&mut doc, &sys_doc);
        }

        if let Some(user_path) = user_kdl.filter(|p| p.is_file()) {
            info!("Merging user session configuration from: {:?}", user_path);
            let content = std::fs::read_to_string(&user_path)
                .with_context(|| format!("Failed to read config file {:?}", user_path))?;
            let user_doc: KdlDocument = content
                .parse()
                .with_context(|| format!("Failed to parse KDL syntax in {:?}", user_path))?;
            merge_documents_mut(&mut doc, &user_doc);
        } else {
            debug!("No user session.kdl found; using factory defaults.");
        }

        let kdl_cfg = parse_session_config(&doc)
            .context("Failed to validate layered KDL session configuration")?;
        Ok(kdl_cfg.into())
    }

    /// Returns standard default KDL string representation
    pub fn to_kdl_string(&self) -> String {
        default_session_kdl().to_string()
    }

    /// Serialize configuration to pretty TOML string (backwards compatibility)
    #[allow(dead_code)]
    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string_pretty(self).context("Failed to serialize config to TOML")
    }
}

fn user_session_path(file_name: &str) -> Option<PathBuf> {
    if let Ok(xdg_config) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg_config.is_empty() {
            return Some(PathBuf::from(xdg_config).join("conchy").join(file_name));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return Some(
                PathBuf::from(home)
                    .join(".config")
                    .join("conchy")
                    .join(file_name),
            );
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config_loading() {
        let config = Config::default();
        assert_eq!(config.compositor.command, "conchy-wm");
        assert_eq!(config.idle, IdleConfig::default());
        assert_eq!(config.services.len(), 5);
        assert_eq!(config.services[0].name, "pipewire");
        assert_eq!(config.services[2].name, "conchy-config");
        assert_eq!(config.services[4].name, "conchy-idle");
        assert!(config.services[4].wait_for_wayland);
    }

    #[test]
    fn test_custom_kdl_parsing() {
        let raw = r#"
session {
    socket-wait-timeout 20
    autostart false
}

compositor "/custom/conchy-wm"

service "mako" {
    command "mako"
    restart "always"
    wait-for-wayland true
}
"#;
        let doc: KdlDocument = raw.parse().unwrap();
        let kdl_cfg = parse_session_config(&doc).unwrap();
        let config: Config = kdl_cfg.into();

        assert_eq!(config.compositor.command, "/custom/conchy-wm");
        assert_eq!(config.session.socket_wait_timeout_secs, 20);
        assert!(!config.session.autostart);
        assert_eq!(config.services.len(), 1);
        assert_eq!(config.services[0].name, "mako");
    }

    #[test]
    fn test_layered_session_defaults_merge_user_overrides() {
        let mut base: KdlDocument = default_session_kdl().parse().unwrap();
        let user: KdlDocument = r#"
session {
    socket-wait-timeout 25
}
idle {
    lock 120
    suspend 0
}
service "conchy-shell" {
    restart "never"
}
"#
        .parse()
        .unwrap();
        merge_documents_mut(&mut base, &user);
        let cfg: Config = parse_session_config(&base).unwrap().into();
        assert_eq!(cfg.session.socket_wait_timeout_secs, 25);
        assert!(cfg.session.autostart);
        assert_eq!(cfg.idle.lock_secs, 120);
        assert_eq!(cfg.idle.screen_off_secs, 330);
        assert_eq!(cfg.idle.suspend_secs, 0);
        assert!(cfg.idle.suspend_on_battery_only);
        let shell = cfg
            .services
            .iter()
            .find(|s| s.name == "conchy-shell")
            .unwrap();
        assert_eq!(shell.restart, RestartPolicy::Never);
        assert_eq!(shell.command, "conchy-shell");
        assert!(cfg.services.iter().any(|s| s.name == "pipewire"));
    }
}

use anyhow::{bail, Context, Result};
use kdl::KdlDocument;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{info, warn};

const DEFAULT_USER_MIGRATIONS_DIR: &str = "/usr/share/conchy/migrations/user";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppliedMigration {
    id: String,
    checksum: String,
    applied_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct MigrationJournal {
    applied: BTreeMap<String, AppliedMigration>,
}

/// Runs one-shot idempotent user migrations before services/autostart start.
/// Delegates to `conchy-system user-migrate` when available and not overridden
/// by `$CONCHY_USER_MIGRATIONS_DIR`, otherwise runs cleanly in-process.
pub fn run_pending_user_migrations() {
    let dir = env::var_os("CONCHY_USER_MIGRATIONS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_USER_MIGRATIONS_DIR));
    if !dir.is_dir() {
        return;
    }

    if env::var_os("CONCHY_USER_MIGRATIONS_DIR").is_none() {
        if let Ok(status) = Command::new("conchy-system").arg("user-migrate").status() {
            if status.success() {
                return;
            }
        }
    }

    if let Err(err) = apply_in_process(&dir) {
        warn!("Failed to apply pending user migrations: {err:#}");
    }
}

fn apply_in_process(migrations_dir: &Path) -> Result<()> {
    let user_home = env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let xdg_config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home.join(".config"));
    let xdg_state = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home.join(".local/state"));
    let journal_path = xdg_state.join("conchy/migrations/journal.json");

    let mut entries: Vec<(String, PathBuf)> = fs::read_dir(migrations_dir)
        .with_context(|| format!("failed to read {}", migrations_dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            (name, p)
        })
        .filter(|(name, path)| path.is_file() && !name.starts_with('.'))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    if entries.is_empty() {
        return Ok(());
    }

    let mut journal: MigrationJournal = if journal_path.is_file() {
        let raw = fs::read_to_string(&journal_path)?;
        serde_json::from_str(&raw).unwrap_or_default()
    } else {
        MigrationJournal::default()
    };

    for (id, path) in entries {
        if journal.applied.contains_key(&id) {
            continue;
        }
        let checksum = fnv1a_hex(&fs::read(&path)?);
        if path.extension().and_then(|s| s.to_str()) == Some("kdl") {
            execute_declarative_kdl(&path, &user_home, &xdg_config)?;
        } else {
            let output = Command::new(&path)
                .env("HOME", &user_home)
                .env("XDG_CONFIG_HOME", &xdg_config)
                .env("XDG_STATE_HOME", &xdg_state)
                .output()
                .with_context(|| format!("failed to execute {}", path.display()))?;
            if !output.status.success() {
                bail!(
                    "user migration {} exited with {}: {}",
                    path.display(),
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
        }

        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        journal.applied.insert(
            id.clone(),
            AppliedMigration {
                id: id.clone(),
                checksum,
                applied_at: secs.to_string(),
            },
        );
        if let Some(parent) = journal_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&journal_path, serde_json::to_string_pretty(&journal)?)?;
        info!("Applied user migration: {id}");
    }
    Ok(())
}

fn execute_declarative_kdl(path: &Path, user_home: &Path, xdg_config: &Path) -> Result<()> {
    let raw = fs::read_to_string(path)?;
    let doc: KdlDocument = raw
        .parse()
        .with_context(|| format!("invalid KDL in {}", path.display()))?;

    let resolve = |rel: &str| -> Result<PathBuf> {
        let rel_path = Path::new(rel);
        if rel_path.is_absolute()
            || rel_path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            bail!("migration path '{rel}' must be relative without '..'");
        }
        Ok(if let Some(stripped) = rel.strip_prefix(".config/") {
            xdg_config.join(stripped)
        } else {
            user_home.join(rel_path)
        })
    };

    for node in doc.nodes() {
        match node.name().value() {
            "copy-if-missing" => {
                let src = node
                    .get("from")
                    .and_then(|v| v.value().as_string())
                    .context("copy-if-missing requires 'from'")?;
                let dst = node
                    .get("to")
                    .and_then(|v| v.value().as_string())
                    .context("copy-if-missing requires 'to'")?;
                let dst_path = resolve(dst)?;
                let src_path = Path::new(src);
                if !dst_path.exists() && src_path.is_file() {
                    if let Some(p) = dst_path.parent() {
                        fs::create_dir_all(p)?;
                    }
                    fs::copy(src_path, &dst_path)?;
                }
            }
            "ensure-line" => {
                let target = node
                    .get("file")
                    .and_then(|v| v.value().as_string())
                    .context("ensure-line requires 'file'")?;
                let line = node
                    .get("line")
                    .and_then(|v| v.value().as_string())
                    .context("ensure-line requires 'line'")?;
                let dst_path = resolve(target)?;
                let existing = fs::read_to_string(&dst_path).unwrap_or_default();
                if !existing.lines().any(|l| l == line) {
                    if let Some(p) = dst_path.parent() {
                        fs::create_dir_all(p)?;
                    }
                    let mut next = existing;
                    if !next.is_empty() && !next.ends_with('\n') {
                        next.push('\n');
                    }
                    next.push_str(line);
                    next.push('\n');
                    fs::write(&dst_path, next)?;
                }
            }
            other => bail!("unsupported user migration op '{other}'"),
        }
    }
    Ok(())
}

fn fnv1a_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

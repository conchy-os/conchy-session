use anyhow::{bail, Result};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::{sleep, timeout};
use tracing::{debug, info};

pub struct WaylandWatcher;

impl WaylandWatcher {
    /// Waits until the Wayland compositor socket appears in XDG_RUNTIME_DIR and accepts connections.
    /// Once connected, exports WAYLAND_DISPLAY into process environment.
    pub async fn wait_for_display(
        runtime_dir: &Path,
        preferred_display: Option<&str>,
        timeout_secs: u64,
    ) -> Result<String> {
        let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs);

        debug!(
            "Waiting for Wayland socket in {} (timeout {}s)...",
            runtime_dir.display(),
            timeout_secs
        );

        while std::time::Instant::now() < deadline {
            // If preferred display is specified, check that one first
            if let Some(name) = preferred_display {
                let path = runtime_dir.join(name);
                if path.exists() && Self::can_connect(&path).await {
                    info!("Connected to preferred Wayland display: {}", name);
                    env::set_var("WAYLAND_DISPLAY", name);
                    return Ok(name.to_string());
                }
            } else if let Ok(existing) = env::var("WAYLAND_DISPLAY") {
                let path = runtime_dir.join(&existing);
                if path.exists() && Self::can_connect(&path).await {
                    info!("Connected to existing WAYLAND_DISPLAY: {}", existing);
                    return Ok(existing);
                }
            }

            // Otherwise, search for wayland-0, wayland-1, etc.
            if let Ok(mut entries) = tokio::fs::read_dir(runtime_dir).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let file_name = entry.file_name();
                    let name_str = file_name.to_string_lossy();

                    // Check for standard wayland-N sockets (and skip .lock files)
                    if name_str.starts_with("wayland-") && !name_str.ends_with(".lock") {
                        let path = entry.path();
                        if Self::can_connect(&path).await {
                            info!("Detected active Wayland socket: {}", name_str);
                            env::set_var("WAYLAND_DISPLAY", &*name_str);
                            return Ok(name_str.into_owned());
                        }
                    }
                }
            }

            sleep(Duration::from_millis(50)).await;
        }

        bail!(
            "Timed out after {}s waiting for Wayland socket to appear in {}",
            timeout_secs,
            runtime_dir.display()
        )
    }

    /// Waits for conchy-wm's IPC socket (`conchy.<wayland-socket>.<pid>.sock` in the runtime
    /// dir) and exports it as `CONCHY_SOCKET` and `NIRI_SOCKET`. The compositor sets these only
    /// for its own children, while the shell and other services are children of the session.
    /// Returns `None` for compositors without this IPC (after `timeout`).
    pub async fn export_compositor_ipc(
        runtime_dir: &Path,
        wayland_socket: &str,
        compositor_pid: u32,
        timeout: Duration,
    ) -> Option<PathBuf> {
        let exact = runtime_dir.join(format!("conchy.{wayland_socket}.{compositor_pid}.sock"));
        // A wrapper script that does not `exec` changes the PID, so also accept any
        // socket bound to this Wayland display.
        let prefix = format!("conchy.{wayland_socket}.");
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let mut found = None;
            if exact.exists() && Self::can_connect(&exact).await {
                found = Some(exact.clone());
            } else if let Ok(mut entries) = tokio::fs::read_dir(runtime_dir).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with(&prefix)
                        && name.ends_with(".sock")
                        && Self::can_connect(&entry.path()).await
                    {
                        found = Some(entry.path());
                        break;
                    }
                }
            }
            if let Some(path) = found {
                info!("Compositor IPC socket: {}", path.display());
                env::set_var("CONCHY_SOCKET", &path);
                env::set_var("NIRI_SOCKET", &path);
                return Some(path);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Xwayland's DISPLAY is set inside conchy-wm after the IPC socket is
    /// bound. Session services are siblings of the compositor, so they need
    /// the actual display number from the compositor's X11 lock and socket.
    pub async fn export_xwayland_display(
        compositor_pid: u32,
        ipc_socket: Option<&Path>,
        wait_timeout: Duration,
    ) {
        let pid = ipc_socket
            .and_then(ipc_compositor_pid)
            .unwrap_or(compositor_pid);
        let display = wait_for_x11_display(Path::new("/tmp"), pid, ipc_socket, wait_timeout).await;
        if let Some(name) = display {
            env::set_var("DISPLAY", &name);
            info!("Xwayland display: {name}");
        } else if ipc_socket.is_some() {
            // A Conchy session without Xwayland must not accidentally launch
            // X11 clients on a display inherited from another session.
            env::remove_var("DISPLAY");
            debug!("Compositor has no Xwayland display");
        }
    }

    /// Tests if a unix socket path is connectable
    async fn can_connect(socket_path: &PathBuf) -> bool {
        match UnixStream::connect(socket_path).await {
            Ok(_) => true,
            Err(e) => {
                debug!(
                    "Socket exists at {} but connect failed: {}",
                    socket_path.display(),
                    e
                );
                false
            }
        }
    }
}

fn ipc_compositor_pid(socket: &Path) -> Option<u32> {
    let name = socket.file_name()?.to_str()?;
    let (_, pid) = name
        .strip_prefix("conchy.")?
        .strip_suffix(".sock")?
        .rsplit_once('.')?;
    pid.parse().ok()
}

fn find_x11_display(tmp_dir: &Path, compositor_pid: u32) -> Option<String> {
    let uid = nix::unistd::getuid().as_raw();
    let mut display = None;
    for entry in fs::read_dir(tmp_dir.join(".X11-unix")).ok()?.flatten() {
        let name = entry.file_name();
        let Some(raw_number) = name.to_str().and_then(|name| name.strip_prefix('X')) else {
            continue;
        };
        let Ok(number) = raw_number.parse::<u32>() else {
            continue;
        };
        if raw_number != number.to_string() {
            continue;
        }
        let Ok(socket) = entry.metadata() else {
            continue;
        };
        if !socket.file_type().is_socket() || socket.uid() != uid {
            continue;
        }

        let lock_path = tmp_dir.join(format!(".X{number}-lock"));
        // /tmp is shared. Only accept an ordinary lock file belonging to our
        // user, never a symlink or a FIFO.
        let Ok(lock) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&lock_path)
        else {
            continue;
        };
        let Ok(metadata) = lock.metadata() else {
            continue;
        };
        if !metadata.is_file() || metadata.uid() != uid || metadata.len() > 64 {
            continue;
        }
        let mut contents = String::new();
        if lock.take(64).read_to_string(&mut contents).is_ok()
            && contents.trim().parse::<u32>().ok() == Some(compositor_pid)
        {
            display = Some(display.map_or(number, |current: u32| current.min(number)));
        }
    }
    display.map(|number| format!(":{number}"))
}

async fn ipc_version_ready(path: &Path) -> bool {
    // Version is processed in the compositor's event loop, after it has set
    // up (or deliberately disabled) Xwayland.
    async fn request(path: &Path) -> std::io::Result<bool> {
        let mut socket = UnixStream::connect(path).await?;
        socket.write_all(b"\"Version\"\n").await?;
        let mut reply = String::new();
        BufReader::new(socket).read_line(&mut reply).await?;
        Ok(serde_json::from_str::<serde_json::Value>(&reply)
            .ok()
            .is_some_and(|reply| reply["Ok"]["Version"].is_string()))
    }
    request(path).await.unwrap_or(false)
}

async fn wait_for_x11_display(
    tmp_dir: &Path,
    compositor_pid: u32,
    ipc_socket: Option<&Path>,
    wait_timeout: Duration,
) -> Option<String> {
    let deadline = std::time::Instant::now() + wait_timeout;
    loop {
        if let Some(display) = find_x11_display(tmp_dir, compositor_pid) {
            return Some(display);
        }
        let ipc_socket = ipc_socket?;
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        // Never connect to the X11 socket: that would start Xwayland even
        // when no X11 client actually needs it.
        if timeout(
            remaining.min(Duration::from_millis(150)),
            ipc_version_ready(ipc_socket),
        )
        .await
        .unwrap_or(false)
        {
            return find_x11_display(tmp_dir, compositor_pid);
        }
        sleep(
            Duration::from_millis(50)
                .min(deadline.saturating_duration_since(std::time::Instant::now())),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    fn make_x11_socket(tmp: &Path, number: u32, pid: u32) -> std::os::unix::net::UnixListener {
        let sockets = tmp.join(".X11-unix");
        fs::create_dir_all(&sockets).unwrap();
        fs::write(tmp.join(format!(".X{number}-lock")), format!("{pid:>10}\n")).unwrap();
        std::os::unix::net::UnixListener::bind(sockets.join(format!("X{number}"))).unwrap()
    }

    #[test]
    fn finds_only_the_compositors_actual_x11_display() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path();
        let _foreign_socket = make_x11_socket(path, 0, 1111);
        let _actual_socket = make_x11_socket(path, 7, 2222);
        // A stale lock without an X socket and a regular file posing as an
        // X socket must not be used, even with the right PID.
        fs::write(path.join(".X1-lock"), "2222\n").unwrap();
        fs::write(path.join(".X2-lock"), "2222\n").unwrap();
        fs::write(path.join(".X11-unix/X2"), "").unwrap();
        // A symlink in place of the X lock must also be ignored.
        let _bad_socket =
            std::os::unix::net::UnixListener::bind(path.join(".X11-unix/X3")).unwrap();
        std::os::unix::fs::symlink(path.join(".X7-lock"), path.join(".X3-lock")).unwrap();

        assert_eq!(find_x11_display(path, 2222).as_deref(), Some(":7"));
        assert!(find_x11_display(path, 3333).is_none());
    }

    #[tokio::test]
    async fn waits_for_xwayland_setup_using_the_actual_ipc_pid() {
        let tmp = tempfile::tempdir().unwrap();
        let ipc = tmp.path().join("conchy.wayland-7.4242.sock");
        assert_eq!(ipc_compositor_pid(&ipc), Some(4242));
        let listener = UnixListener::bind(&ipc).unwrap();
        let path = tmp.path().to_path_buf();
        let setup = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut request = String::new();
            BufReader::new(&mut client)
                .read_line(&mut request)
                .await
                .unwrap();
            assert_eq!(request, "\"Version\"\n");
            let x11_socket = make_x11_socket(&path, 8, 4242);
            client
                .write_all(b"{\"Ok\":{\"Version\":\"test\"}}\n")
                .await
                .unwrap();
            x11_socket
        });
        let display = wait_for_x11_display(
            tmp.path(),
            ipc_compositor_pid(&ipc).unwrap(),
            Some(&ipc),
            Duration::from_secs(2),
        )
        .await;
        assert_eq!(display.as_deref(), Some(":8"));
        let _socket = setup.await.unwrap();
    }

    #[tokio::test]
    async fn ready_compositor_without_xwayland_does_not_invent_display() {
        let tmp = tempfile::tempdir().unwrap();
        let ipc = tmp.path().join("conchy.wayland-7.4242.sock");
        let listener = UnixListener::bind(&ipc).unwrap();
        let ready = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut request = String::new();
            BufReader::new(&mut client)
                .read_line(&mut request)
                .await
                .unwrap();
            client
                .write_all(b"{\"Ok\":{\"Version\":\"test\"}}\n")
                .await
                .unwrap();
        });
        assert!(
            wait_for_x11_display(tmp.path(), 4242, Some(&ipc), Duration::from_secs(2),)
                .await
                .is_none()
        );
        ready.await.unwrap();
    }

    #[tokio::test]
    async fn does_not_wait_indefinitely_for_ipc_readiness() {
        let tmp = tempfile::tempdir().unwrap();
        let ipc = tmp.path().join("conchy.wayland-7.4242.sock");
        let _listener = UnixListener::bind(&ipc).unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            wait_for_x11_display(tmp.path(), 4242, Some(&ipc), Duration::from_millis(100)),
        )
        .await
        .unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_wayland_socket_detection() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let socket_path = tmp_dir.path().join("wayland-99");

        // Spawn a dummy unix listener to emulate compositor socket
        let listener = UnixListener::bind(&socket_path).unwrap();

        let handle = tokio::spawn(async move {
            let res = WaylandWatcher::wait_for_display(tmp_dir.path(), Some("wayland-99"), 2).await;
            assert!(res.is_ok());
            assert_eq!(res.unwrap(), "wayland-99");
        });

        // Accept connection in background
        if let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }

        handle.await.unwrap();
    }

    #[tokio::test]
    async fn test_compositor_ipc_socket_found_by_display_name() {
        let tmp_dir = tempfile::tempdir().unwrap();
        // Different PID than the one we pass: found through the display-name prefix.
        let sock = tmp_dir.path().join("conchy.wayland-7.4242.sock");
        let _listener = UnixListener::bind(&sock).unwrap();
        let _other = UnixListener::bind(tmp_dir.path().join("conchy.wayland-8.1.sock")).unwrap();

        let found = WaylandWatcher::export_compositor_ipc(
            tmp_dir.path(),
            "wayland-7",
            1,
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(found.as_deref(), Some(sock.as_path()));

        let none = WaylandWatcher::export_compositor_ipc(
            tmp_dir.path(),
            "wayland-9",
            1,
            Duration::from_millis(100),
        )
        .await;
        assert!(none.is_none());
    }
}

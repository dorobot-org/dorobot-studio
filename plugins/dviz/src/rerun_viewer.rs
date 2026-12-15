//! Opens a Rerun viewer that matches the SDK and connects a recording stream
//! to it; shared by Dviz's 3D window and the capture page's live view.
//! Compiled only with the `rerun` feature.

use rerun::{RecordingStream, RecordingStreamBuilder};
use std::{
    io::Read,
    net::{SocketAddr, TcpStream},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// How long `rerun --version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a starting viewer is checked.
const POLL: Duration = Duration::from_millis(50);

/// Which viewer `connect_viewer` starts, and where it listens.
#[derive(Debug, Clone)]
pub struct ViewerOptions {
    /// The viewer executable, looked up on `PATH` unless it is a path.
    pub executable: String,
    /// The viewer's gRPC port on 127.0.0.1.
    pub port: u16,
    /// How long a started viewer may take to open its port.
    pub bind_timeout: Duration,
}

impl Default for ViewerOptions {
    fn default() -> Self {
        Self {
            executable: "rerun".into(),
            port: rerun::SpawnOptions::default().port,
            bind_timeout: Duration::from_secs(10),
        }
    }
}

/// Opens a Rerun viewer and connects a recording stream to it; returns the
/// stream and the viewer's version. First `<executable> --version` must
/// report the SDK's major.minor. Then the viewer is started, unless
/// something already listens on the port (taken for a viewer, as Rerun's own
/// spawn does), and the stream is made only once the port accepts: a stream
/// to a viewer that never comes up would queue every message without bound.
///
/// Blocks for up to `VERSION_TIMEOUT` plus `bind_timeout`, so never call it
/// on the UI thread.
pub fn connect_viewer(
    app_id: &str,
    options: &ViewerOptions,
) -> Result<(RecordingStream, String), String> {
    let version = viewer_version(&options.executable)?;
    let addr = SocketAddr::from(([127, 0, 0, 1], options.port));
    if !accepts(addr) {
        start_viewer(options, addr)?;
    }
    let rec = RecordingStreamBuilder::new(app_id)
        .connect_grpc_opts(format!("rerun+http://{addr}/proxy"))
        .map_err(|e| format!("Could not connect to the Rerun viewer at {addr}: {e}"))?;
    Ok((rec, version))
}

/// How to install the viewer that matches the SDK (`cargo install rerun-cli`
/// does not build on Rust 1.95; see docs/DVIZ.md).
fn install_hint() -> String {
    let sdk = rerun::build_info().version;
    format!(
        "install it with `pip install rerun-sdk=={sdk}` in its own venv \
         and put that venv's bin on PATH"
    )
}

/// The viewer's version, if `<executable> --version` reports the SDK's
/// major.minor (Rerun breaks compatibility on the minor before 1.0).
fn viewer_version(executable: &str) -> Result<String, String> {
    let output = run_version(executable)?;
    let sdk = rerun::build_info().version;
    let Some((major, minor, version)) = parse_version(&output) else {
        let line: String = output
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(80)
            .collect();
        return Err(format!(
            "Could not read the Rerun viewer version: `{executable} --version` printed {line:?}; \
             Studio needs Rerun {}.{}",
            sdk.major, sdk.minor
        ));
    };
    if (major, minor) != (sdk.major, sdk.minor) {
        return Err(format!(
            "Rerun viewer {version} (`{executable}`) does not match Studio's Rerun SDK {sdk}; {}",
            install_hint()
        ));
    }
    Ok(version)
}

/// What `<executable> --version` prints (at most 4 KiB), waiting at most
/// `VERSION_TIMEOUT`.
fn run_version(executable: &str) -> Result<String, String> {
    let mut child = Command::new(executable)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!(
                "The Rerun viewer `{executable}` is not on PATH; {}",
                install_hint()
            ),
            _ => format!("Could not run `{executable} --version`: {e}"),
        })?;
    let deadline = Instant::now() + VERSION_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "`{executable} --version` did not answer within {} s",
                    VERSION_TIMEOUT.as_secs()
                ));
            }
            Err(e) => return Err(format!("Could not run `{executable} --version`: {e}")),
        }
    }
    let mut output = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        // A read error leaves the output short, which then reads as no version.
        let _ = stdout.take(4096).read_to_end(&mut output);
    }
    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// Major, minor and the whole version from a `--version` line such as
/// `rerun-cli 0.28.2 [rustc 1.88.0, LLVM 20.1.5] aarch64-unknown-linux-gnu …`.
pub(crate) fn parse_version(output: &str) -> Option<(u8, u8, String)> {
    let version = output.split_whitespace().nth(1)?;
    let mut numbers = version.split('.');
    let major = numbers.next()?.parse().ok()?;
    let minor = numbers.next()?.parse().ok()?;
    Some((major, minor, version.to_string()))
}

/// Starts the viewer and waits until `addr` accepts. Fails if the viewer
/// exits first, or does not open its port within `bind_timeout` (it is then
/// killed).
fn start_viewer(options: &ViewerOptions, addr: SocketAddr) -> Result<(), String> {
    // The same arguments as Rerun's own spawn.
    let defaults = rerun::SpawnOptions::default();
    let mut command = Command::new(&options.executable);
    command
        .stdin(Stdio::null())
        .arg(format!("--port={}", options.port))
        .arg(format!("--memory-limit={}", defaults.memory_limit))
        .arg(format!(
            "--server-memory-limit={}",
            defaults.server_memory_limit
        ))
        .arg("--expect-data-soon");
    // Its own process group, as Rerun detaches it: a Ctrl-C meant for
    // Studio leaves the viewer open.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|e| {
        format!(
            "Could not start the Rerun viewer `{}`: {e}",
            options.executable
        )
    })?;
    let deadline = Instant::now() + options.bind_timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Err(format!(
                    "The Rerun viewer exited ({status}) before opening port {}",
                    options.port
                ))
            }
            Ok(None) => {}
            Err(e) => return Err(format!("Lost track of the Rerun viewer: {e}")),
        }
        if accepts(addr) {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "The Rerun viewer did not open port {} within {} s",
                options.port,
                options.bind_timeout.as_secs()
            ));
        }
        thread::sleep(POLL);
    }
    // Reaps the viewer once it is closed, so it does not linger as a zombie.
    let _ = thread::Builder::new()
        .name("dviz-viewer-wait".into())
        .spawn(move || child.wait());
    Ok(())
}

fn accepts(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn install_hint_names_the_pip_package_of_the_sdk_version() {
        let hint = super::install_hint();
        let sdk = rerun::build_info().version;
        assert!(
            hint.contains(&format!("pip install rerun-sdk=={sdk}")),
            "{hint}"
        );
        assert!(!hint.contains("cargo install"), "{hint}");
    }
}

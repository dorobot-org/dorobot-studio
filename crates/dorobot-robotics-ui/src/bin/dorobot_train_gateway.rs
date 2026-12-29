//! Standalone Rust HTTP/HTTPS training gateway binary (`dorobot-train-gateway`).
//!
//! Drop-in replacement for `tools/g1_workbench/remote_training_server.py`.

use dorobot_robotics_ui::closed_loop::train_gateway::{
    TrainingGatewayConfig, TrainingGatewayCore, TrainingGatewayHttpConfig,
    TrainingGatewayHttpServer, DEFAULT_MAX_UPLOAD_BYTES,
};
use std::{
    env,
    io::{self, Read},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

#[derive(Debug, PartialEq, Eq)]
struct CliArgs {
    host: String,
    port: u16,
    node_id: Option<String>,
    work_dir: PathBuf,
    worker_dir: Option<PathBuf>,
    python: Option<PathBuf>,
    token: Option<String>,
    tls_cert: Option<PathBuf>,
    tls_key: Option<PathBuf>,
    allow_local_file_uri: bool,
    max_upload_bytes: usize,
    steps_per_epoch: u32,
    batch_size: u32,
    chunk_size: u32,
    n_action_steps: u32,
    random_backbone: bool,
    device: String,
    parent_watchdog_stdin: bool,
    show_help: bool,
}

fn take_value<'a>(
    args: &'a [String],
    idx: &mut usize,
    flag: &str,
    reject_dash_prefix: bool,
) -> Result<&'a str, String> {
    let next = *idx + 1;
    let Some(val) = args.get(next) else {
        return Err(format!("Missing value for {flag}"));
    };
    if val.is_empty() || (reject_dash_prefix && val.starts_with("--")) {
        return Err(format!("Missing or invalid value for {flag}: {val:?}"));
    }
    *idx = next;
    Ok(val.as_str())
}

fn parse_u32_flag(val: &str, name: &str) -> Result<u32, String> {
    val.parse::<u32>()
        .map_err(|_| format!("Invalid {name}: {val}"))
}

fn parse_cli_args(args: &[String], env_token: Option<String>) -> Result<CliArgs, String> {
    let mut parsed = CliArgs {
        host: String::from("127.0.0.1"),
        port: 8090,
        node_id: None,
        work_dir: env::temp_dir().join("dorobot-train-gateway"),
        worker_dir: None,
        python: None,
        token: env_token,
        tls_cert: None,
        tls_key: None,
        allow_local_file_uri: false,
        max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
        steps_per_epoch: 1,
        batch_size: 2,
        chunk_size: 4,
        n_action_steps: 2,
        random_backbone: false,
        device: String::from("auto"),
        parent_watchdog_stdin: false,
        show_help: false,
    };

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--host" => {
                parsed.host = take_value(args, &mut i, "--host", true)?.to_string();
            }
            "--port" => {
                let v = take_value(args, &mut i, "--port", true)?;
                parsed.port = v
                    .parse::<u16>()
                    .map_err(|_| format!("Invalid --port: {v}"))?;
            }
            "--node-id" => {
                parsed.node_id = Some(take_value(args, &mut i, "--node-id", true)?.to_string());
            }
            "--work-dir" => {
                parsed.work_dir = PathBuf::from(take_value(args, &mut i, "--work-dir", true)?);
            }
            "--worker-dir" => {
                parsed.worker_dir = Some(PathBuf::from(take_value(args, &mut i, "--worker-dir", true)?));
            }
            "--python" => {
                parsed.python = Some(PathBuf::from(take_value(args, &mut i, "--python", true)?));
            }
            "--token" => {
                let v = take_value(args, &mut i, "--token", true)?;
                parsed.token = Some(v.to_string());
            }
            "--tls-cert" => {
                parsed.tls_cert = Some(PathBuf::from(take_value(args, &mut i, "--tls-cert", true)?));
            }
            "--tls-key" => {
                parsed.tls_key = Some(PathBuf::from(take_value(args, &mut i, "--tls-key", true)?));
            }
            "--allow-local-file-uri" => parsed.allow_local_file_uri = true,
            "--max-upload-bytes" => {
                let v = take_value(args, &mut i, "--max-upload-bytes", true)?;
                parsed.max_upload_bytes = v
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid --max-upload-bytes: {v}"))?;
            }
            "--steps-per-epoch" => {
                let v = take_value(args, &mut i, "--steps-per-epoch", true)?;
                parsed.steps_per_epoch = parse_u32_flag(v, "--steps-per-epoch")?;
            }
            "--batch-size" => {
                let v = take_value(args, &mut i, "--batch-size", true)?;
                parsed.batch_size = parse_u32_flag(v, "--batch-size")?;
            }
            "--chunk-size" => {
                let v = take_value(args, &mut i, "--chunk-size", true)?;
                parsed.chunk_size = parse_u32_flag(v, "--chunk-size")?;
            }
            "--n-action-steps" => {
                let v = take_value(args, &mut i, "--n-action-steps", true)?;
                parsed.n_action_steps = parse_u32_flag(v, "--n-action-steps")?;
            }
            "--random-backbone" => parsed.random_backbone = true,
            "--device" => {
                parsed.device = take_value(args, &mut i, "--device", true)?.to_string();
            }
            "--parent-watchdog-stdin" => parsed.parent_watchdog_stdin = true,
            "--help" | "-h" => {
                parsed.show_help = true;
                return Ok(parsed);
            }
            other => {
                return Err(format!("Unknown argument: {other}"));
            }
        }
        i += 1;
    }
    Ok(parsed)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let parsed = parse_cli_args(&args, env::var("DOROBOT_TRAIN_TOKEN").ok()).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    if parsed.show_help {
        println!(
            "Usage: dorobot-train-gateway [--host 127.0.0.1] [--port 8090] [--node-id <id>] [--work-dir <dir>] \
             [--worker-dir <dir>] [--python <path>] \
             [--token <tok>] [--tls-cert <pem>] [--tls-key <pem>] [--allow-local-file-uri] \
             [--max-upload-bytes N] [--steps-per-epoch N] [--batch-size N] [--chunk-size N] \
             [--n-action-steps N] [--random-backbone] [--device auto|cuda|cpu] [--parent-watchdog-stdin]"
        );
        return;
    }

    let cfg = TrainingGatewayConfig {
        work_dir: parsed.work_dir,
        node_id: parsed.node_id,
        token: parsed.token,
        allow_local_file_uri: parsed.allow_local_file_uri,
        max_upload_bytes: parsed.max_upload_bytes,
        steps_per_epoch: parsed.steps_per_epoch,
        batch_size: parsed.batch_size,
        chunk_size: parsed.chunk_size,
        n_action_steps: parsed.n_action_steps,
        random_backbone: parsed.random_backbone,
        device: parsed.device,
        studio_root: parsed.worker_dir,
        python_path: parsed.python,
    };
    let core = Arc::new(TrainingGatewayCore::new(cfg).unwrap_or_else(|e| {
        eprintln!("Failed to initialize training gateway core: {}", e.message);
        std::process::exit(1);
    }));
    let mut server = TrainingGatewayHttpServer::start(
        Arc::clone(&core),
        TrainingGatewayHttpConfig {
            host: parsed.host,
            port: parsed.port,
            tls_cert: parsed.tls_cert,
            tls_key: parsed.tls_key,
        },
    )
    .unwrap_or_else(|e| {
        eprintln!("Failed to start training gateway server: {}", e.message);
        std::process::exit(1);
    });
    println!("dorobot-train-gateway ready at {}", server.url());

    let stop = Arc::new(AtomicBool::new(false));
    if parsed.parent_watchdog_stdin {
        let s = Arc::clone(&stop);
        thread::Builder::new()
            .name("train-gw-stdin-watchdog".into())
            .spawn(move || {
                let mut stdin = io::stdin();
                let mut buf = [0u8; 4096];
                while matches!(stdin.read(&mut buf), Ok(n) if n > 0) {}
                s.store(true, Ordering::SeqCst);
            })
            .ok();
    }

    while !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(100));
    }
    server.stop();
    core.shutdown_jobs();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p2_4_missing_or_empty_flag_values_fail_closed() {
        let s = |vals: &[&str]| vals.iter().map(|v| v.to_string()).collect::<Vec<_>>();
        // Trailing --token must NOT clear DOROBOT_TRAIN_TOKEN to None.
        assert!(parse_cli_args(&s(&["--token"]), Some("secret".into())).is_err());
        assert!(parse_cli_args(&s(&["--token", ""]), Some("secret".into())).is_err());
        assert!(parse_cli_args(&s(&["--token", "--allow-local-file-uri"]), Some("secret".into())).is_err());
        assert!(parse_cli_args(&s(&["--host", "--allow-local-file-uri"]), None).is_err());
        assert!(parse_cli_args(&s(&["--port"]), None).is_err());
        let ok = parse_cli_args(&s(&["--port", "9001"]), Some("secret".into())).unwrap();
        assert_eq!(ok.port, 9001);
        assert_eq!(ok.token.as_deref(), Some("secret"));
    }

    #[test]
    fn s5_worker_dir_and_python_flags_parse_and_fail_closed() {
        let s = |vals: &[&str]| vals.iter().map(|v| v.to_string()).collect::<Vec<_>>();
        let ok = parse_cli_args(
            &s(&[
                "--worker-dir",
                "/opt/dorobot-node/worker",
                "--python",
                "/opt/venv/bin/python",
            ]),
            None,
        )
        .unwrap();
        assert_eq!(ok.worker_dir, Some(PathBuf::from("/opt/dorobot-node/worker")));
        assert_eq!(ok.python, Some(PathBuf::from("/opt/venv/bin/python")));
        for bad in [
            vec!["--worker-dir"],
            vec!["--worker-dir", ""],
            vec!["--worker-dir", "--python"],
            vec!["--python"],
            vec!["--python", ""],
            vec!["--python", "--host"],
        ] {
            assert!(parse_cli_args(&s(&bad), None).is_err(), "expected err for {bad:?}");
        }
    }
}

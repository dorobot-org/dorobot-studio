//! Read-only Dora node observing Super-LIO clouds and odometry.

use dora_node_api::{DoraArray, DoraNode, Event};
use dorobot_nav_bridge::mapping::{MappingConfig, MappingPublisher};
use std::{
    io::Write,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
        Arc,
    },
    time::{Duration, Instant},
};

const USAGE: &str =
    "usage: dorobot-map-preview <config.json>  (read-only Super-LIO observer in a Dora dataflow)";
const MAX_CLOUD_BYTES: usize = 4_000_012;
const MAX_ODOM_BYTES: usize = 16_384;
const INPUT_QUEUE: usize = 8;
const PUBLISH_PERIOD: Duration = Duration::from_millis(200);
const SHUTDOWN_WAIT: Duration = Duration::from_secs(1);

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if matches!(args.as_slice(), [arg] if arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return;
    }
    let (node, mut events) = match DoraNode::init_from_env_force() {
        Ok(node) => node,
        Err(err) => {
            eprintln!("map-preview: {err}\n{USAGE}");
            std::process::exit(1);
        }
    };
    // Initialize Dora first so observer configuration failures leave the rest of
    // the mapping dataflow running. All Zenoh I/O and voxelization use the worker.
    let (tx, rx) = mpsc::sync_channel(INPUT_QUEUE);
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let worker = (|| {
        let [path] = args.as_slice() else {
            return Err(USAGE.to_owned());
        };
        let bytes = std::fs::read(path).map_err(|err| format!("read {path:?}: {err}"))?;
        let mut config: MappingConfig =
            serde_json::from_slice(&bytes).map_err(|err| format!("config {path:?}: {err}"))?;
        if let Ok(run_id) = std::env::var("MAPPING_PREVIEW_RUN_ID") {
            config.run_id = run_id;
        }
        if config.run_id.is_empty() {
            config.run_id = node.dataflow_id().to_string();
        }
        std::thread::Builder::new()
            .name("map-preview-publisher".into())
            .spawn(move || {
                let mut publisher = match MappingPublisher::listen(config) {
                    Ok(publisher) => publisher,
                    Err(err) => {
                        eprintln!("map-preview: {err}; observing disabled");
                        return;
                    }
                };
                println!("map-preview: mapping observer active");
                publish(&mut publisher, &rx, &worker_stop);
                publisher.close();
            })
            .map_err(|err| format!("start worker: {err}"))
    })()
    .map_err(|err| eprintln!("map-preview: {err}; observing disabled"))
    .ok();

    let mut dropped = 0_u64;
    while let Some(event) = events.recv() {
        match event {
            Event::Input { id, data, .. }
                if worker.as_ref().is_some_and(|worker| !worker.is_finished()) =>
            {
                let (input, limit) = match id.as_str() {
                    "cloud_world" => ("cloud_world", MAX_CLOUD_BYTES),
                    "odom" => ("odom", MAX_ODOM_BYTES),
                    _ => continue,
                };
                if input_bytes(&data, limit)
                    .is_none_or(|bytes| tx.try_send((input, bytes)).is_err())
                {
                    dropped += 1;
                }
            }
            Event::Stop(_) => break,
            Event::Error(err) => eprintln!("map-preview: Dora: {err}"),
            _ => {}
        }
    }
    stop.store(true, Ordering::Relaxed);
    drop(tx);
    drop(events);
    drop(node);
    let deadline = Instant::now() + SHUTDOWN_WAIT;
    if let Some(worker) = worker {
        while !worker.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if worker.is_finished() {
            let _ = worker.join();
        }
    }
    println!("map-preview: stopped ({dropped} inputs dropped before processing)");
    // Zenoh may still be closing a stalled client's socket. As in the nav bridge,
    // bypass process-wide Zenoh destructors while that thread can still use them.
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    extern "C" {
        fn _exit(status: std::os::raw::c_int) -> !;
    }
    // SAFETY: no state owned by the observer needs to be persisted at exit.
    unsafe { _exit(0) }
}

fn input_bytes(data: &DoraArray, limit: usize) -> Option<Vec<u8>> {
    let bytes = <&[u8]>::try_from(data)
        .ok()
        .or_else(|| <&str>::try_from(data).ok().map(str::as_bytes))?;
    (bytes.len() <= limit).then(|| bytes.to_vec())
}

fn publish(
    publisher: &mut MappingPublisher,
    rx: &mpsc::Receiver<(&'static str, Vec<u8>)>,
    stop: &AtomicBool,
) {
    let mut deadline = Instant::now() + PUBLISH_PERIOD;
    let mut malformed = 0_u64;
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= deadline {
            publisher.publish_pending();
            deadline = now + PUBLISH_PERIOD;
        }
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((id, bytes)) => {
                if let Err(err) = publisher.ingest_source(id, &bytes) {
                    malformed += 1;
                    if malformed == 1 {
                        eprintln!("map-preview: invalid {id}: {err}");
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    if malformed > 0 {
        eprintln!("map-preview: ignored {malformed} malformed source messages");
    }
}

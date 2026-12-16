// SPDX-License-Identifier: Apache-2.0
//! Live cross-language Rust ⇄ Python `NexusSimServer` interoperability verifier.
//!
//! Connects a pure-Rust `StudioSimClient` to a live Python `NexusSimServer` over
//! real loopback TCP (`DSIM`) + HTTP/1.1 (`SimControlV1`), verifying:
//!   1. `GET /capabilities` & `GET /status`
//!   2. `reset` -> `pause` -> `step(3)` -> `resume` -> `estop` with monotonic `id`/`ack`
//!   3. Live `DSIM` frames (`TAG_JOINT_STATE`, `TAG_TIME`, `TAG_IMAGE`), byte-level
//!      header magic `"DSIM"`, FNV-1a tags, monotonic `sim_time_ns`, and Studio
//!      `PoseFrame` / `NexusPreview` (`>QHH`) projections
//!   4. Fail-closed `FAULT_DISCONNECTED` latching when the Python server closes abruptly.

use std::env;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use dorobot_sim_protocol::{
    decode_frame, encode_frame, project_image_to_nexus_preview, ClientError, ClientState,
    DsimFrame, NexusPreview, PoseFrame, StudioSimClient, DSIM_MAGIC, TAG_IMAGE, TAG_JOINT_STATE,
    TAG_TIME,
};

fn parse_arg(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let host = parse_arg(&args, "--host").unwrap_or_else(|| "127.0.0.1".to_string());
    let data_port: u16 = parse_arg(&args, "--data-port")
        .unwrap_or_else(|| "0".to_string())
        .parse()?;
    let control_port: u16 = parse_arg(&args, "--control-port")
        .ok_or("missing required --control-port <port>")?
        .parse()?;

    println!("=== [Rust] Track 4 Live Interop Client (dorobot-sim-protocol) ===");
    println!("[1/5] Connecting to NexusSimServer control={host}:{control_port} data_port={data_port}");

    let mut client = StudioSimClient::connect(
        host.clone(),
        data_port,
        control_port,
        Duration::from_secs(5),
    )?;
    let desc = client.descriptor().clone();
    println!(
        "  GET /capabilities OK: protocol_version={} backend_id={} robot_id={} joints={} cameras={} data_port={} pause_step={} estop={}",
        desc.protocol_version,
        desc.backend_id,
        desc.robot_id,
        desc.joint_names.len(),
        desc.cameras.len(),
        desc.data_port,
        desc.capabilities.pause_step,
        desc.capabilities.estop
    );
    assert_eq!(desc.protocol_version, 1);
    assert_eq!(desc.backend_id, "dora-nexus");
    assert_eq!(desc.robot_id, "so101");
    assert_eq!(desc.joint_names.len(), 6);
    assert!(desc.capabilities.pause_step);
    assert!(desc.capabilities.estop);

    let st0 = client.get_status()?;
    println!(
        "  GET /status OK: phase={} ack={} control_epoch={} reset_id={} sim_tick={}",
        st0.phase, st0.ack, st0.control_epoch, st0.reset_id, st0.sim_tick
    );
    assert_eq!(st0.version, 1);
    assert_eq!(st0.phase, "reset_required");

    // Step 2: Exercise SimControlV1 HTTP commands: reset -> pause -> step(3) -> resume
    println!("[2/5] Running SimControlV1 HTTP lifecycle: reset -> pause -> step(3) -> resume");
    let r1 = client.reset()?;
    println!(
        "  POST reset   -> ok={} phase={} ack={} reset_id={} msg=\"{}\"",
        r1.ok, r1.snapshot.phase, r1.snapshot.ack, r1.snapshot.reset_id, r1.snapshot.message
    );
    assert!(r1.ok && r1.snapshot.phase == "ready" && r1.snapshot.ack == 1 && r1.snapshot.reset_id == 1);

    let r2 = client.pause()?;
    println!(
        "  POST pause   -> ok={} phase={} ack={} paused={} sim_tick={}",
        r2.ok, r2.snapshot.phase, r2.snapshot.ack, r2.snapshot.paused, r2.snapshot.sim_tick
    );
    assert!(r2.ok && r2.snapshot.phase == "paused" && r2.snapshot.paused && r2.snapshot.ack == 2);
    let tick_before_step = r2.snapshot.sim_tick;

    let r3 = client.step(3)?;
    println!(
        "  POST step(3) -> ok={} phase={} ack={} sim_tick={} (delta={})",
        r3.ok,
        r3.snapshot.phase,
        r3.snapshot.ack,
        r3.snapshot.sim_tick,
        r3.snapshot.sim_tick.saturating_sub(tick_before_step)
    );
    assert!(
        r3.ok
            && r3.snapshot.phase == "paused"
            && r3.snapshot.ack == 3
            && r3.snapshot.sim_tick >= tick_before_step + 3
    );

    let r4 = client.resume()?;
    println!(
        "  POST resume  -> ok={} phase={} ack={} paused={}",
        r4.ok, r4.snapshot.phase, r4.snapshot.ack, r4.snapshot.paused
    );
    assert!(r4.ok && r4.snapshot.phase == "ready" && !r4.snapshot.paused && r4.snapshot.ack == 4);

    // Step 3: Receive live DSIM frames over TCP and verify magic, tags, FlatBuffers, monotonic sim_time_ns
    println!("[3/5] Receiving live DSIM TCP frames from Python NexusSimServer...");
    let mut joint_frames = 0u64;
    let mut time_frames = 0u64;
    let mut image_frames = 0u64;
    let mut time_samples: Vec<i64> = Vec::new();

    while joint_frames < 4 || time_frames < 4 || image_frames < 4 {
        let frame = client.read_next_frame()?;
        // Verify exact byte-level DSIM framing roundtrip ("DSIM" magic + LE <4sIII header)
        let reencoded = encode_frame(&frame)?;
        assert_eq!(&reencoded[0..4], &DSIM_MAGIC);
        let (redecoded, consumed) = decode_frame(&reencoded)?;
        assert_eq!(consumed, reencoded.len());
        assert_eq!(redecoded.tag, frame.tag);

        match frame.tag {
            TAG_JOINT_STATE => {
                joint_frames += 1;
                let js = client.latest_joint_state().unwrap();
                assert_eq!(js.names.len(), 6);
                assert_eq!(js.position.len(), 6);
                assert_eq!(js.velocity.len(), 6);
                if joint_frames == 1 {
                    println!(
                        "  RX TAG_JOINT_STATE (0x{:08X}): meta={}B frame_id={} joints={:?} ts_ns={}",
                        frame.tag,
                        frame.meta.len(),
                        js.frame_id,
                        js.names,
                        js.timestamp_ns
                    );
                }
            }
            TAG_TIME => {
                time_frames += 1;
                let t_ns = client.latest_time_ns().unwrap();
                if let Some(&prev) = time_samples.last() {
                    assert!(
                        t_ns >= prev,
                        "sim_time_ns must be monotonic: {t_ns} < {prev}"
                    );
                }
                time_samples.push(t_ns);
                if time_frames <= 3 {
                    println!(
                        "  RX TAG_TIME        (0x{:08X}): meta={}B sim_time_ns={}",
                        frame.tag,
                        frame.meta.len(),
                        t_ns
                    );
                }
            }
            TAG_IMAGE => {
                image_frames += 1;
                let (meta, blob) = client.latest_image().unwrap();
                assert_eq!(meta.encoding, "rgb8");
                assert_eq!(blob.len(), (meta.width * meta.height * 3) as usize);
                if image_frames == 1 {
                    println!(
                        "  RX TAG_IMAGE       (0x{:08X}): meta={}B blob={}B {}x{} {} frame_id={} px0={:02X?}",
                        frame.tag,
                        frame.meta.len(),
                        blob.len(),
                        meta.width,
                        meta.height,
                        meta.encoding,
                        meta.frame_id,
                        &blob[0..3]
                    );
                }
            }
            other => {
                return Err(format!("unexpected DSIM tag 0x{other:08X}").into());
            }
        }
    }

    assert!(
        time_samples.last().unwrap() > time_samples.first().unwrap(),
        "expected sim_time_ns to strictly advance across live frames: {:?}",
        time_samples
    );
    println!(
        "  Verified live DSIM stream: joint_state={} time={} image={} sim_time_ns={} -> {} (strictly monotonic)",
        joint_frames,
        time_frames,
        image_frames,
        time_samples.first().unwrap(),
        time_samples.last().unwrap()
    );

    // Project live decoded frames into Studio PoseFrame & NexusPreview (>QHH + RGB)
    let js = client.latest_joint_state().unwrap();
    let pose = PoseFrame::from_joint_state(
        js,
        &desc.robot_id,
        "550e8400-e29b-41d4-a716-446655440000",
        "so101_v1",
        joint_frames,
        js.timestamp_ns.max(0) as u64,
    )?;
    let pose_json = pose.to_json_bytes()?;
    let (img_meta, img_blob) = client.latest_image().unwrap();
    let preview_pkt = project_image_to_nexus_preview(img_meta, img_blob, image_frames)?;
    let preview_dec = NexusPreview::decode(&preview_pkt, Some(image_frames - 1))?;
    println!(
        "  Studio projections OK: PoseFrame topic={} ({}B JSON, {} joints) | NexusPreview (>QHH) seq={} {}x{} ({}B)",
        pose.topic(),
        pose_json.len(),
        pose.joints.len(),
        preview_dec.sequence,
        preview_dec.width,
        preview_dec.height,
        preview_pkt.len()
    );

    // Step 4: Send estop and verify latched state
    println!("[4/5] Sending SimControlV1 estop and verifying control_epoch bump");
    let r5 = client.estop()?;
    println!(
        "  POST estop   -> ok={} phase={} ack={} estop_latched={} control_epoch={}",
        r5.ok,
        r5.snapshot.phase,
        r5.snapshot.ack,
        r5.snapshot.estop_latched,
        r5.snapshot.control_epoch
    );
    assert!(
        r5.ok
            && r5.snapshot.phase == "estopped"
            && r5.snapshot.estop_latched
            && r5.snapshot.control_epoch >= 2
            && r5.snapshot.ack == 5
    );

    let st_estop = client.get_status()?;
    assert_eq!(st_estop.phase, "estopped");
    assert!(st_estop.estop_latched);
    assert_eq!(st_estop.ack, 5);

    // Step 5: Signal test harness to abruptly close Python NexusSimServer and verify FAULT_DISCONNECTED latch
    println!("[5/5] Waiting for abrupt Python NexusSimServer close to verify FAULT_DISCONNECTED...");
    println!("READY_FOR_ABRUPT_SERVER_CLOSE");
    io::stdout().flush()?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut latched_reason: Option<String> = None;
    while Instant::now() < deadline {
        match client.read_next_frame() {
            Ok(_) => continue,
            Err(ClientError::FaultDisconnected(reason)) => {
                latched_reason = Some(reason);
                break;
            }
            Err(other) => {
                return Err(format!("unexpected non-fault error on disconnect: {other}").into());
            }
        }
    }

    let reason = latched_reason.ok_or("timed out waiting for FAULT_DISCONNECTED after server close")?;
    assert!(client.is_faulted());
    assert!(matches!(
        client.state(),
        ClientState::FaultDisconnected { .. }
    ));
    println!("  FAULT_DISCONNECTED latched immediately: {reason}");

    // Confirm fail-closed persistence on subsequent read & write attempts
    let post_read = client.read_next_frame();
    let post_write = client.send_dsim_frame(&DsimFrame::new(TAG_TIME, vec![], vec![]));
    assert!(matches!(post_read, Err(ClientError::FaultDisconnected(_))));
    assert!(matches!(post_write, Err(ClientError::FaultDisconnected(_))));
    println!("  Fail-closed persistence verified: subsequent read & send both refused while faulted.");
    println!("=== [Rust] LIVE RUST <-> PYTHON INTEROP PASSED 100% ===");
    Ok(())
}

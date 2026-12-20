// SPDX-License-Identifier: Apache-2.0
//! Live cross-backend E2E integration test for `dorobot-studio-core` `FileBackend` + `NexusRuntime`
//! against any `SimControlV1` + `DSIM` backend (`dorobot-nexus` MuJoCo or `dora-isaac-sim-ucx`).
//!
//! Activated when `DOROBOT_SIM_E2E_ENDPOINT` (e.g. `127.0.0.1:18401`) is set.

use std::time::{Duration, Instant};

use dorobot_studio_core::api::{
    files::FileBackend,
    nexus::{NexusIntent, NexusSettings, NexusState},
    Backend, Intent,
};

fn wait_for<F: Fn(&NexusState) -> bool>(backend: &mut FileBackend, timeout: Duration, pred: F) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        backend.poll();
        if pred(backend.nexus().expect("nexus state available")) {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    backend.poll();
    let st = backend.nexus().unwrap();
    panic!(
        "Timed out waiting for condition; state: phase={}, busy={}, ack={}, frames={}, steps={}, source={:?}, msg={:?}, preview={:?}",
        st.snapshot.phase,
        st.busy,
        st.snapshot.ack,
        st.snapshot.frames,
        st.snapshot.steps,
        st.snapshot.source_mode,
        st.snapshot.message,
        st.preview.as_ref().map(|p| (p.sequence, p.width, p.height, p.rgb.len())),
    );
}

#[test]
#[ignore = "requires live SimControlV1+DSIM server: set DOROBOT_SIM_E2E_ENDPOINT"]
fn live_studio_remote_sim_backend_e2e() {
    let endpoint = std::env::var("DOROBOT_SIM_E2E_ENDPOINT")
        .expect("set DOROBOT_SIM_E2E_ENDPOINT (e.g. 127.0.0.1:18401) to run");
    let expected_backend =
        std::env::var("DOROBOT_SIM_E2E_BACKEND_ID").unwrap_or_else(|_| "dora-nexus".into());
    let expect_pause_step =
        std::env::var("DOROBOT_SIM_E2E_PAUSE_STEP").unwrap_or_else(|_| "1".into()) == "1";
    let expect_nonblank_rgb =
        std::env::var("DOROBOT_SIM_E2E_NONBLANK_RGB").unwrap_or_else(|_| "0".into()) == "1";

    let tmp = std::env::temp_dir().join(format!("studio-remote-e2e-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);

    let mut backend = FileBackend::new(&tmp);
    let settings = NexusSettings {
        output_root: tmp.display().to_string(),
        remote_endpoint: Some(endpoint.clone()),
        ..Default::default()
    };
    backend.dispatch(Intent::Nexus(NexusIntent::Configure(settings)));
    backend.dispatch(Intent::Nexus(NexusIntent::StartCapture));

    // 1. Connect & verify backend capability advertisement
    wait_for(&mut backend, Duration::from_secs(6), |s| {
        s.snapshot.source_mode.as_deref() == Some(expected_backend.as_str())
            && s.snapshot.phase == "reset_required"
    });

    // 2. Reset -> ready
    backend.dispatch(Intent::Nexus(NexusIntent::Reset));
    wait_for(&mut backend, Duration::from_secs(6), |s| {
        s.snapshot.phase == "ready" && !s.command_pending
    });

    // 3. Verify live DSIM joint positions & dynamic-resolution RGB preview arrive into Studio
    wait_for(&mut backend, Duration::from_secs(6), |s| {
        s.snapshot.positions.is_some()
            && s.preview
                .as_ref()
                .is_some_and(|p| p.width == 320 && p.height == 240 && p.rgb.len() == 320 * 240 * 3)
    });

    {
        let st = backend.nexus().unwrap();
        let preview = st.preview.as_ref().unwrap();
        if expect_nonblank_rgb {
            let mean: f64 =
                preview.rgb.iter().map(|&b| f64::from(b)).sum::<f64>() / preview.rgb.len() as f64;
            let var: f64 = preview
                .rgb
                .iter()
                .map(|&b| {
                    let d = f64::from(b) - mean;
                    d * d
                })
                .sum::<f64>()
                / preview.rgb.len() as f64;
            assert!(
                var.sqrt() > 1.0,
                "Expected non-blank real MuJoCo rendered RGB frame (mean={mean:.2}, std={:.2})",
                var.sqrt()
            );
            println!(
                "STUDIO_E2E_RENDER_OK: backend={expected_backend} {}x{} mean={mean:.2} std={:.2} seq={}",
                preview.width,
                preview.height,
                var.sqrt(),
                preview.sequence
            );
        } else {
            println!(
                "STUDIO_E2E_PREVIEW_OK: backend={expected_backend} {}x{} bytes={} seq={}",
                preview.width,
                preview.height,
                preview.rgb.len(),
                preview.sequence
            );
        }
    }

    // 4. Exercise state machine according to negotiated capabilities
    if expect_pause_step {
        backend.dispatch(Intent::Nexus(NexusIntent::Pause));
        wait_for(&mut backend, Duration::from_secs(5), |s| {
            s.snapshot.phase == "paused" && !s.command_pending
        });

        let steps_before = backend.nexus().unwrap().snapshot.steps;
        backend.dispatch(Intent::Nexus(NexusIntent::Step));
        wait_for(&mut backend, Duration::from_secs(5), |s| {
            !s.command_pending && s.snapshot.steps > steps_before
        });

        backend.dispatch(Intent::Nexus(NexusIntent::Resume));
        wait_for(&mut backend, Duration::from_secs(5), |s| {
            s.snapshot.phase == "ready" && !s.command_pending
        });

        backend.dispatch(Intent::Nexus(NexusIntent::Record));
        wait_for(&mut backend, Duration::from_secs(5), |s| {
            s.snapshot.phase == "recording" && !s.command_pending
        });

        backend.dispatch(Intent::Nexus(NexusIntent::Finish));
        wait_for(&mut backend, Duration::from_secs(5), |s| {
            s.snapshot.phase == "review" && !s.command_pending
        });

        backend.dispatch(Intent::Nexus(NexusIntent::Discard));
        wait_for(&mut backend, Duration::from_secs(5), |s| {
            s.snapshot.phase == "reset_required" && !s.command_pending
        });
    } else {
        // Backend does not advertise pause_step (e.g. stock Isaac Sim UCX):
        // Pause should be rejected gracefully while session remains alive & ready.
        backend.dispatch(Intent::Nexus(NexusIntent::Pause));
        wait_for(&mut backend, Duration::from_secs(5), |s| {
            !s.command_pending && s.snapshot.phase == "ready"
        });
    }

    // 5. Graceful Stop
    backend.dispatch(Intent::Nexus(NexusIntent::Stop));
    wait_for(&mut backend, Duration::from_secs(5), |s| !s.busy);
    let final_st = backend.nexus().unwrap();
    assert_eq!(final_st.snapshot.phase, "stopped");
    println!(
        "STUDIO_E2E_PASS: backend={expected_backend} final_phase={} ack={} positions={:?}",
        final_st.snapshot.phase, final_st.snapshot.ack, final_st.snapshot.positions
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

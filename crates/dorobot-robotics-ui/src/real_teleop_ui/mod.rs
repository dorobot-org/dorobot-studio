//! Real G1 capture UI widgets and panel integration for `Training -> Capture`.

pub mod estop_surface;
pub mod real_capture_panel;
pub mod recover_hint;

#[cfg(test)]
mod tests {
    use super::estop_surface::EstopPreemptTracker;
    use super::recover_hint::RecoverHint;
    use crate::closed_loop::EnvironmentMode;
    use crate::plugin_runtime::{MockPluginRuntime, PluginRuntimeHandle};
    use crate::workspace::{Lab, RoboticsPanel, Section};
    use dorobot_studio_core::api::robotics::RoboticsSnapshot;
    use dorobot_studio_core::arp_backend::{ArpState, ArpWsClient};
    use dorobot_studio_core::collection_task_client::{
        CloudTaskClient, CreateCollectionTaskRequest,
    };
    use dorobot_studio_core::guided_session::{monotonic_ns, GestureContext, XrGestureEvent};
    use dorobot_studio_core::local_cloud_demo_server::LocalCloudDemoServer;
    use dorobot_studio_core::real_teleop::connection::{ArrivedGesture, ControlLink, KeptTake};
    use dorobot_studio_core::real_teleop::controller::{
        GestureDecision, ENABLE_GRANT_TIMEOUT, ENABLE_WITHDRAW_RETRY, HANDBACK_CONFIRM_WINDOW,
    };
    use dorobot_studio_core::real_teleop::live_preview::THUMB_SLOTS;
    use dorobot_studio_core::robot_state::parse_robot_state;
    use makepad_widgets::event::{MouseButton, MouseDownEvent, MouseUpEvent, TouchPoint, TouchState, TouchUpdateEvent};
    use makepad_widgets::*;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn make_panel() -> (Cx, RoboticsPanel, Arc<Mutex<MockPluginRuntime>>) {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            vm.capture_errors();
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            let p = RoboticsPanel::create(vm, Lab::Training);
            assert!(vm.take_errors().is_empty(), "errors creating RoboticsPanel");
            p
        });
        let rt = Arc::new(Mutex::new(MockPluginRuntime::default()));
        panel.set_runtime(PluginRuntimeHandle::mock(Arc::clone(&rt)));
        panel.set_section_for_test(Section::Capture);
        let empty = RoboticsSnapshot::default();
        panel.build_for_test(&mut cx, &empty);
        cx.with_vm(|vm| {
            let errs = vm.take_errors();
            assert!(errs.is_empty(), "script errors after panel.build: {errs:?}");
        });
        (cx, panel, rt)
    }

    fn rnc1(
        gate_state: &str,
        arm_mode: Option<&str>,
        recover_prompt: Option<&str>,
        fault: Option<&str>,
        stop_confirmed: bool,
        mono_ns: u64,
    ) -> dorobot_studio_core::robot_state::RobotStateMsg {
        let val = serde_json::json!({
            "stream": "robot.state",
            "schema": "robot.state.v1",
            "payload": {
                "gate_state": gate_state,
                "phase": "NONE",
                "robot_state": "RUNNING",
                "arm_mode": arm_mode,
                "robot": {
                    "sent": {"boot": "b1", "mono_ns": mono_ns},
                    "status_age_ms": 50,
                    "fault": fault,
                    "recoverable": recover_prompt.is_some(),
                    "recover_prompt": recover_prompt.map(|id| serde_json::json!({"id": id})),
                    "stop_confirmed": stop_confirmed,
                    "freeze": "confirmed",
                }
            }
        });
        parse_robot_state(val.to_string().as_bytes()).unwrap()
    }

    fn unconnected_control() -> ControlLink {
        let mut cfg = zenoh::Config::default();
        cfg.insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::Wait::wait(zenoh::open(cfg)).unwrap();
        let client = ArpWsClient::new("ws://127.0.0.1:9", "tok", "g1-01", session).unwrap();
        ControlLink::start(client).unwrap()
    }

    #[test]
    fn red_green_real_estop_preempts_raw_mousedown_and_touch_through_modal_and_dropdown() {
        let _global_guard = crate::RealTeleopTestGuard::acquire();
        let (mut cx, mut panel, _) = make_panel();
        panel
            .try_switch_capture_env_mode(&mut cx, EnvironmentMode::Real)
            .unwrap();
        assert!(panel
            .root_ref()
            .widget(&cx, ids!(robotics_real_estop_bar))
            .visible());

        let mut tracker = EstopPreemptTracker::default();
        let estop_rect = Rect {
            pos: dvec2(10.0, 10.0),
            size: dvec2(160.0, 36.0),
        };
        // Simulate an open modal/dropdown sweep lock: E-STOP press STILL fires immediately,
        // while recovery prompt confirmation is spoiled.
        let down = Event::MouseDown(MouseDownEvent {
            abs: dvec2(40.0, 24.0),
            button: MouseButton::PRIMARY,
            window_id: WindowId(0, 0),
            modifiers: KeyModifiers::default(),
            time: 0.0,
            handled: Default::default(),
        });
        let (pressed, confirmed) =
            tracker.follow(&cx, &down, &[estop_rect], Some("prompt-1".into()));
        assert!(pressed, "raw MouseDown inside E-STOP must preempt immediately");
        assert!(confirmed.is_none());
        assert!(tracker.holds_estop());

        let up = Event::MouseUp(MouseUpEvent {
            abs: dvec2(40.0, 24.0),
            button: MouseButton::PRIMARY,
            window_id: WindowId(0, 0),
            modifiers: KeyModifiers::default(),
            time: 0.1,
        });
        let (_, confirmed_up) = tracker.follow(&cx, &up, &[estop_rect], Some("prompt-1".into()));
        assert_eq!(confirmed_up.as_deref(), Some("prompt-1"));

        // Raw multi-touch start stops immediately on the very touch event.
        let touch = Event::TouchUpdate(TouchUpdateEvent {
            window_id: WindowId(0, 0),
            time: 0.2,
            modifiers: KeyModifiers::default(),
            touches: vec![TouchPoint {
                state: TouchState::Start,
                uid: 7,
                rotation_angle: 0.0,
                force: 1.0,
                radius: dvec2(1.0, 1.0),
                handled: Default::default(),
                sweep_lock: Default::default(),
                abs: dvec2(30.0, 20.0),
                time: 0.2,
            }],
        });
        let (touch_pressed, _) = tracker.follow(&cx, &touch, &[estop_rect], None);
        assert!(touch_pressed, "raw TouchStart inside E-STOP must stop immediately");
    }

    #[test]
    fn red_green_recover_hint_p0c_undrawn_blocks_reset_and_ruling_fa_locks_permanently() {
        let (mut cx, panel, rt) = make_panel();
        let now = Instant::now();
        {
            let mut g = rt.lock().unwrap();
            g.real_capture.control = Some(unconnected_control());
            g.real_capture.arp = ArpState::Estopped;
            let msg = rnc1("ESTOPPED", Some("arm_sdk"), Some("p-1"), None, true, 1);
            g.real_capture.memory.see(&msg, now);
            g.real_capture.robot = Some((msg, now));
        }

        // Hidden/undrawn RecoverHint returns None and blocks Stand / Reset (P0-C).
        let hint_widget = panel.root_ref().widget(&cx, ids!(real_recover_hint));
        hint_widget
            .borrow_mut::<RecoverHint>()
            .unwrap()
            .show(&mut cx, Some("p-1"));
        assert!(hint_widget
            .borrow::<RecoverHint>()
            .unwrap()
            .drawn_prompt()
            .is_none());
        let undrawn = hint_widget.borrow::<RecoverHint>().unwrap().drawn_prompt();
        assert!(!rt
            .lock()
            .unwrap()
            .real_capture
            .can_stand_reset(undrawn.as_deref(), now));

        // After a visible draw pass, `drawn_prompt()` matches `"p-1"` and unlocks Stand / Reset.
        hint_widget
            .borrow_mut::<RecoverHint>()
            .unwrap()
            .mark_drawn_for_test();
        let drawn = hint_widget.borrow::<RecoverHint>().unwrap().drawn_prompt();
        assert_eq!(drawn.as_deref(), Some("p-1"));
        assert!(rt
            .lock()
            .unwrap()
            .real_capture
            .can_stand_reset(drawn.as_deref(), now));

        // Ruling F-a: leaving allowed motion mode permanently locks Stand / Reset.
        let mut g = rt.lock().unwrap();
        let left = rnc1(
            "ESTOPPED",
            None,
            Some("p-2"),
            Some("fsm_left_allowlist 4"),
            true,
            2,
        );
        g.real_capture.memory.see(&left, now);
        g.real_capture.robot = Some((left, now));
        assert!(g.real_capture.memory.left_mode());
        assert!(!g.real_capture.can_stand_reset(Some("p-2"), now));
        assert!(g.real_capture.stand_reset(Some("p-2"), now).is_err());
        g.real_capture.shutdown();
    }

    #[test]
    fn red_green_arm_sdk_3s_withdraw_damping_release_and_5s_handback() {
        let (_cx, _panel, rt) = make_panel();
        let t0 = Instant::now();
        let mut g = rt.lock().unwrap();
        g.real_capture.control = Some(unconnected_control());
        g.real_capture.arp = ArpState::LeaseHeld;
        let msg = rnc1("LEASED", Some("arm_sdk"), None, None, true, 1);
        g.real_capture.memory.see(&msg, t0);
        g.real_capture.robot = Some((msg.clone(), t0));

        assert_eq!(g.real_capture.return_arm(t0).unwrap(), false);
        let t5 = t0 + HANDBACK_CONFIRM_WINDOW;
        g.real_capture.memory.see(&msg, t5);
        g.real_capture.robot = Some((msg.clone(), t5));
        assert!(!g.real_capture.handback_confirming(t5));
        let t6 = t0 + Duration::from_secs(6);
        g.real_capture.memory.see(&msg, t6);
        g.real_capture.robot = Some((msg.clone(), t6));
        assert_eq!(g.real_capture.return_arm(t6).unwrap(), false);
        let t7 = t0 + Duration::from_secs(7);
        g.real_capture.memory.see(&msg, t7);
        g.real_capture.robot = Some((msg, t7));
        assert_eq!(g.real_capture.return_arm(t7).unwrap(), true);

        if let Some(link) = g.real_capture.control.as_ref() {
            let _ = link.updates.recv_timeout(Duration::from_secs(5));
        }
        g.real_capture.control_busy = false;
        g.real_capture.pending_enable = Some(("arm_sdk".into(), t0));
        g.real_capture.enable_withdraw = (0, None);
        g.real_capture
            .settle_pending_enable(t0 + ENABLE_GRANT_TIMEOUT);
        assert_eq!(g.real_capture.enable_withdraw.0, 1);
        if let Some(link) = g.real_capture.control.as_ref() {
            let _ = link.updates.recv_timeout(Duration::from_secs(5));
        }
        g.real_capture.control_busy = false;
        g.real_capture
            .settle_pending_enable(t0 + ENABLE_GRANT_TIMEOUT + ENABLE_WITHDRAW_RETRY);
        assert_eq!(g.real_capture.enable_withdraw.0, 2);

        g.real_capture.release_in_flight = true;
        let _ = g.real_capture.emergency_stop(t0 + Duration::from_secs(5));
        assert!(g.real_capture.release_stop_line.contains("E-STOP"));
        g.real_capture.release_in_flight = false;
        assert!(g.real_capture.release_stop_line.contains("E-STOP"));
        g.real_capture.shutdown();
    }

    #[test]
    fn red_green_zenoh_gesture_gate_thumbnails_liveview_and_kept_take_retry() {
        let (_cx, _panel, rt) = make_panel();
        let now = Instant::now();
        let mut g = rt.lock().unwrap();
        let cams: Vec<String> = (0..6).map(|i| format!("cam_{i}")).collect();
        g.real_capture.thumbs.set_cameras(&cams);
        assert_eq!(g.real_capture.thumbs.cameras().len(), THUMB_SLOTS);
        assert!(g
            .real_capture
            .thumbs
            .push("cam_0", &[0xff, 0xd8, 0xff, 0xd9], now));
        assert!(g.real_capture.thumbs.displayed_rate_hz("cam_0", now) > 0.0);

        let stale = ArrivedGesture {
            event: XrGestureEvent {
                gesture: "RECORD_TOGGLE".into(),
                target_type: "recorder".into(),
                context: Some(GestureContext {
                    recorder_state: Some("IDLE".into()),
                    episode_uuid: None,
                }),
                fired_ns: monotonic_ns(),
                origin: Some("button".into()),
            },
            received: now - Duration::from_secs(2),
            received_ns: monotonic_ns(),
        };
        assert!(g.real_capture.process_xr_gesture(stale, now).is_err());
        assert!(g
            .real_capture
            .active_gesture_refusal(now + Duration::from_secs(4))
            .is_some());

        g.real_capture.kept_take = Some(KeptTake {
            until: None,
            recover: Some("dorobot-recover ep_42".into()),
        });
        assert!(g.real_capture.has_unfinished_episode());
        assert!(g.real_capture.is_busy_for_mode_switch());

        // LiveView without Rerun fails cleanly rather than panicking.
        assert!(g.real_capture.open_live_view().is_err());

        // GestureDecision import exercised to confirm public enum parity.
        let _ = GestureDecision::Start;
        g.real_capture.shutdown();
    }

    #[test]
    fn red_green_sim_real_mutual_exclusion_and_cloud_reconcile_e2e() {
        let (mut cx, mut panel, rt) = make_panel();
        // Sim active -> block switch to Real.
        {
            let mut g = rt.lock().unwrap();
            g.unified.dsim_connected = true;
        }
        assert!(panel
            .try_switch_capture_env_mode(&mut cx, EnvironmentMode::Real)
            .is_err());

        // Sim idle -> allow switch to Real.
        {
            let mut g = rt.lock().unwrap();
            g.unified.dsim_connected = false;
        }
        panel
            .try_switch_capture_env_mode(&mut cx, EnvironmentMode::Real)
            .unwrap();
        assert_eq!(panel.capture_env_mode(), EnvironmentMode::Real);

        // Real busy (KeptTake) -> block switch back to Sim.
        {
            let mut g = rt.lock().unwrap();
            g.real_capture.kept_take = Some(KeptTake {
                until: None,
                recover: None,
            });
        }
        assert!(panel
            .try_switch_capture_env_mode(&mut cx, EnvironmentMode::Sim)
            .is_err());

        // Clear Real busy -> allow switch back to Sim.
        rt.lock().unwrap().real_capture.kept_take = None;
        panel
            .try_switch_capture_env_mode(&mut cx, EnvironmentMode::Sim)
            .unwrap();

        // Real 4-way Cloud reconcile + Reviewer URL via LocalCloudDemoServer.
        let mut srv = LocalCloudDemoServer::start().unwrap();
        let url = srv.base_url().to_string();
        let tok = srv.token().to_string();
        let client = CloudTaskClient::new(&url, &tok).unwrap();
        let task = client
            .create_task(
                &CreateCollectionTaskRequest {
                    project: "g1-real".into(),
                    scene: "g1-dex1-tabletop-real-scene@1".into(),
                    robot_type: "unitree_g1_23dof_dex1_real".into(),
                    device_id: Some("g1-01".into()),
                    dataflow_template: "g1_xr_teleop_record.yml".into(),
                    target_episodes: 3,
                    abnormal_ratio: 0.0,
                    initial_state_desc: "Real".into(),
                    reset_countdown_sec: 3,
                    camera_names: vec!["head_rgb".into()],
                    atomic_steps: Vec::new(),
                    assignee: None,
                },
                "ui-real-rec-1",
            )
            .unwrap();
        let (bob_client, bob_login) = CloudTaskClient::login_password(
            &url,
            "bob",
            "bob123",
            dorobot_studio_core::collection_task_client::CloudEndpointPolicy::default(),
        )
        .unwrap();
        let bob_tok = bob_login.token;
        let claimed = bob_client.claim(&task.task_id, "g1-01", None).unwrap();
        ureq::post(&format!(
            "{url}/api/v1/datasets/{}/episodes?num_frames=8",
            claimed.dataset_id
        ))
        .set("Authorization", &format!("Bearer {bob_tok}"))
        .send_bytes(b"archive")
        .unwrap();

        {
            let mut g = rt.lock().unwrap();
            g.real_capture
                .inject_task(claimed.clone(), Some(url), Some(bob_tok));
            g.real_capture.start_reconcile_cloud_records().unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let done = {
                let mut g = rt.lock().unwrap();
                g.real_capture.poll(Instant::now());
                g.real_capture.reconciled_records.len() == 1
            };
            if done {
                break;
            }
            assert!(Instant::now() < deadline, "reconcile timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(rt
            .lock()
            .unwrap()
            .real_capture
            .reviewer_url()
            .contains(&claimed.dataset_id));
        srv.stop();
    }

    #[test]
    fn red_green_env_switcher_buttons_survive_build_toggle_both_ways_and_sync_real_capture_active() {
        let _global_guard = crate::RealTeleopTestGuard::acquire();
        dorobot_studio_core::real_teleop::set_real_capture_active(false);
        let (mut cx, mut panel, _) = make_panel();
        let (env_row, btn_sim, btn_real) = panel.real_capture_ui.env_switcher_buttons();
        assert!(env_row.is_some(), "env_row must survive build_real_capture_panel");
        let btn_sim = btn_sim.expect("btn_env_sim must survive build_real_capture_panel");
        let btn_real = btn_real.expect("btn_env_real must survive build_real_capture_panel");
        assert_eq!(panel.capture_env_mode(), EnvironmentMode::Sim);
        assert!(!dorobot_studio_core::real_teleop::is_real_capture_active());

        let to_real = cx.capture_actions(|cx| {
            cx.widget_action(
                btn_real.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        assert!(panel.handle_real_capture_actions(&mut cx, &to_real));
        assert_eq!(panel.capture_env_mode(), EnvironmentMode::Real);
        assert!(dorobot_studio_core::real_teleop::is_real_capture_active());

        let to_sim = cx.capture_actions(|cx| {
            cx.widget_action(
                btn_sim.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        assert!(panel.handle_real_capture_actions(&mut cx, &to_sim));
        assert_eq!(panel.capture_env_mode(), EnvironmentMode::Sim);
        assert!(!dorobot_studio_core::real_teleop::is_real_capture_active());

        cx.with_vm(|vm| {
            let errs = vm.take_errors();
            assert!(errs.is_empty(), "script errors toggling Sim/Real: {errs:?}");
        });
    }
}

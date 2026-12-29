//! Standalone launcher for the DoRobot Web Virtual VR Simulator & ARP/Zenoh loopback host.
//!
//! Usage:
//!   cargo run --locked -p dorobot-studio-core --no-default-features --example web_vr_sim -- --port 18420

use dorobot_robotics_ui::unified_orchestration::{UnifiedOrchIntent, UnifiedOrchService};
use dorobot_studio_core::arp_backend::ArpState;
use std::{
    env,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

fn main() {
    let mut port: u16 = 18420;
    let mut output_root = env::temp_dir().join("dorobot-web-vr-sim");
    let mut profile_id = String::from("unitree_g1_23dof_dex1");
    let mut device_id = String::from("g1-sim-01");
    let mut dsim_endpoint: Option<String> = None;

    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    port = v.parse::<u16>().unwrap_or_else(|_| {
                        eprintln!("Invalid --port value: {v}");
                        std::process::exit(2);
                    });
                }
            }
            "--output" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    output_root = PathBuf::from(v);
                }
            }
            "--profile" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    profile_id = v.clone();
                }
            }
            "--device" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    device_id = v.clone();
                }
            }
            "--dsim" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    dsim_endpoint = Some(v.clone());
                }
            }
            "--help" | "-h" => {
                println!(
                    "Usage: web_vr_sim [--port 18420] [--dsim 127.0.0.1:18510,18511] [--output <dir>] [--profile <id>] [--device <id>]"
                );
                return;
            }
            other => {
                eprintln!("Unknown argument: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::SelectProfile {
        profile_id: profile_id.clone(),
        device_id: device_id.clone(),
    });
    svc.dispatch(UnifiedOrchIntent::SetWebVrPort(port));
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: output_root.clone(),
        task_title: "web-vr-pick-place".into(),
        steps: vec![
            "reach_target".into(),
            "grasp_object".into(),
            "place_and_release".into(),
        ],
        target_episodes: 3,
    });

    let deadline = Instant::now() + Duration::from_secs(15);
    let url = loop {
        svc.poll();
        let snap = svc.state();
        if snap.sim_loopback_active
            && snap.arp_state == ArpState::TeleopEnabled
            && snap.web_vr_url.is_some()
        {
            break snap.web_vr_url.clone().unwrap();
        }
        if let Some(err) = &snap.last_error {
            eprintln!("Failed to start Web VR simulator: {err}");
            std::process::exit(1);
        }
        if Instant::now() >= deadline {
            eprintln!("Timed out waiting for Sim-VR loopback to become ready");
            std::process::exit(1);
        }
        thread::sleep(Duration::from_millis(50));
    };

    if let Some(ep) = &dsim_endpoint {
        svc.dispatch(UnifiedOrchIntent::ConnectExternal {
            dsim_endpoint: Some(ep.clone()),
            arp_ws_url: None,
            arp_token: None,
            zenoh_endpoint: None,
            robot_id: device_id.clone(),
        });
        let dsim_deadline = Instant::now() + Duration::from_secs(10);
        loop {
            svc.poll();
            let snap = svc.state();
            if snap.dsim_connected {
                break;
            }
            if let Some(err) = &snap.last_error {
                eprintln!("Failed to connect DSIM backend {ep}: {err}");
                std::process::exit(1);
            }
            if Instant::now() >= dsim_deadline {
                eprintln!("Timed out connecting to DSIM backend {ep}");
                std::process::exit(1);
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    println!("============================================================");
    println!(" DoRobot Web Virtual VR Simulator is running");
    println!(" URL:        {url}");
    println!(" Profile:    {profile_id} (device: {device_id})");
    if let Some(ep) = &dsim_endpoint {
        println!(" DSIM:       {ep} (MuJoCo dynamics connected)");
    }
    println!(" Output dir: {}", output_root.display());
    println!("------------------------------------------------------------");
    println!(" Virtual PICO 4 / Quest 3 Controller Mapping:");
    println!("   Left Grip / Right Grip : Grip enable (hold to move arm, release stops)");
    println!("   Left / Right Trigger   : Gripper 0%..100%");
    println!("   Right A                : RECORD_TOGGLE (开始 / 停止 / 采纳)");
    println!("   Right B (HOLD 1s)      : Controller Discard (ReviewReady 静置 2s 后)");
    println!("   Left X                 : E-STOP (急停锁存)");
    println!("   Left Y                 : HOME (回 Home 中立姿态)");
    println!("   Right Stick R3         : NEXT_EPISODE (下一条)");
    println!(" Keyboard Shortcuts:");
    println!("   W/A/S/D/Q/E = Move hand (+X/-Y/-X/+Y/+Z/-Z) | G = Toggle Grip");
    println!("   T = Pinch | O = OpenPalm | R = Right A | H = Home | N = Next");
    println!("   P = Stop | Enter = Accept | Backspace = Discard | Space = E-STOP");
    println!(" Press Ctrl+C to stop.");
    println!("============================================================");

    let mut last_line = String::new();
    loop {
        svc.poll();
        let snap = svc.state();
        let line = format!(
            "[{}] guided={:?} arp={} ep={} src={} grasp={} success={} status={}",
            snap.profile_id,
            snap.guided_state,
            snap.arp_state_label(),
            snap.completed_episodes,
            snap.last_action_source.as_deref().unwrap_or("-"),
            snap.sim_workspace.grasped_by.as_deref().unwrap_or("none"),
            snap.sim_workspace.task_success,
            snap.status,
        );
        if line != last_line {
            println!("{line}");
            last_line = line;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

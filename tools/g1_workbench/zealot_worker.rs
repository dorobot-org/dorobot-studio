//! Owned JSON transport around the pinned Zealot environment and actor.
//! This binary performs no training and never resets after termination implicitly.
#[path = "../biped/biped_env_nexus.rs"]
mod biped_env_nexus;

use biped_env_nexus::{BipedNexusBatchEnv, default_mjcf_path};
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};
use zealot_env::robots::{NUM_JOINTS, RobotSpec};
use zealot_rl::ActorCritic;

const PREFIX: &str = "DOROBOT_ZEALOT ";
const MAX_REQUEST: u64 = 65536;

fn emit(value: Value) {
    println!("{PREFIX}{value}");
    io::stdout().flush().expect("flush response");
}

fn main() {
    let checkpoint = std::env::args().nth(1).expect("supply original Zealot checkpoint");
    let actor = ActorCritic::load(&checkpoint).expect("load original actor");
    assert_eq!(actor.actor.dims[0], 395, "unsupported actor observations");
    assert_eq!(*actor.actor.dims.last().unwrap(), NUM_JOINTS, "unsupported actor actions");
    assert_eq!(std::env::var("BIPED_GPU_OBS").as_deref(), Ok("0"), "host observations required");
    let command: Vec<f32> = std::env::var("BIPED_EVAL_CMD").expect("explicit command required")
        .split(',').map(|v| v.parse().expect("invalid command")).collect();
    assert!(command.len() == 3 && command.iter().all(|v| v.is_finite() && v.abs() <= 1.));
    let xml = std::fs::read_to_string(default_mjcf_path()).expect("read locked robot");
    pollster::block_on(async {
        let seed = std::env::var("BIPED_DRIVE_SEED").unwrap().parse().expect("seed");
        let mut env = BipedNexusBatchEnv::new(&xml, 1, 1, seed).await;
        assert_eq!(env.obs_dim(), 395, "environment differs from model");
        let (mut observation, mut critic) = env.reset_env_to_default_template(0).await;
        let (names, _, _) = env.skeleton();
        let joint_names: Vec<_> = RobotSpec::from_env().joints.iter().map(|j| j.name).collect();
        let mut sequence = 0u64;
        let mut epoch = 1u64;
        let mut terminal = false;
        let mut fell = false;
        let mut reward = 0f32;
        let mut action = [0f32; NUM_JOINTS];
        emit(json!({"protocol":"dorobot.zealot-worker.v1","kind":"ready","pid":std::process::id(),
            "observation_dim":395,"action_dim":NUM_JOINTS,"dt":0.02}));
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        loop {
            let mut bytes = Vec::new();
            let size = reader.by_ref().take(MAX_REQUEST + 1).read_until(b'\n', &mut bytes).expect("read request");
            if size == 0 { break; }
            if size as u64 > MAX_REQUEST || bytes.last() != Some(&b'\n') {
                emit(json!({"kind":"error","error":"request exceeds framing limit"}));
                break;
            }
            let request: Value = match serde_json::from_slice(&bytes) {
                Ok(request) => request,
                Err(_) => { emit(json!({"kind":"error","error":"invalid JSON request"})); break; }
            };
            let id = request["id"].as_u64().filter(|id| *id > 0).expect("positive request id");
            match request["op"].as_str() {
                Some("shutdown") => { emit(json!({"kind":"closed","id":id})); break; }
                Some("reset") => {
                    (observation, critic) = env.reset_env_to_default_template(0).await;
                    sequence = 0; epoch += 1; terminal = false; fell = false; reward = 0.;
                    action = [0.; NUM_JOINTS];
                }
                Some("step") => {
                    if terminal {
                        emit(json!({"kind":"error","id":id,"error":"terminal session requires explicit reset"}));
                        continue;
                    }
                    let mean = actor.mean(&observation);
                    action.copy_from_slice(&mean[..NUM_JOINTS]);
                    if !action.iter().all(|v| v.is_finite()) {
                        emit(json!({"kind":"error","id":id,"error":"nonfinite policy action"}));
                        break;
                    }
                    let out = env.step(&[action]).await.remove(0);
                    observation = out.obs; critic = out.critic_obs;
                    terminal = out.done; fell = out.fell; reward = out.reward;
                    sequence += 1;
                }
                Some("state") => {}
                _ => { emit(json!({"kind":"error","id":id,"error":"unsupported operation"})); continue; }
            }
            let poses = env.snapshot().await;
            let (position, rotation) = env.base_pose_for(0, &poses);
            let joints = env.joint_angles_for(0, &poses);
            let positions = env.body_positions_for(0, &poses);
            let rotations = env.body_rotations_for(0, &poses);
            if !observation.iter().chain(critic.iter()).chain(joints.iter()).all(|v| v.is_finite())
                || !positions.iter().flatten().chain(rotations.iter().flatten()).all(|v| v.is_finite()) {
                emit(json!({"kind":"error","id":id,"error":"nonfinite physical state"})); break;
            }
            emit(json!({"kind":"state","id":id,"epoch":epoch,"sequence":sequence,
                "sim_time":sequence as f64 * 0.02,"terminal":terminal,"fell":fell,"reward":reward,
                "base_position":position,"base_rotation_xyzw":rotation,
                "joint_names":joint_names,"joint_positions":joints.to_vec(),
                "body_names":names,"body_positions":positions,"body_rotations_xyzw":rotations,
                "observation":observation,"critic_observation":critic,"policy_action":action.to_vec(),
                "command":command,"terminal_pose_retained":true}));
        }
    });
}

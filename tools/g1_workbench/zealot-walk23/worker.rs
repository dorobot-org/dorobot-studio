//! Owned JSON transport around the pinned Zealot environment and actor.
//! This binary performs no training and never resets after termination implicitly.
#[path = "../biped/biped_env_nexus.rs"]
mod biped_env_nexus;
#[path = "../biped/checkpoint_contract.rs"]
mod checkpoint_contract;

use biped_env_nexus::{BipedNexusBatchEnv, default_mjcf_path};
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};
use zealot_env::robots::NUM_JOINTS;


const PREFIX: &str = "DOROBOT_ZEALOT ";
const MAX_REQUEST: u64 = 65536;

fn emit(value: Value) {
    println!("{PREFIX}{value}");
    io::stdout().flush().expect("flush response");
}

fn main() {
    let checkpoint = std::env::args().nth(1).expect("supply original Zealot checkpoint");
    biped_env_nexus::assert_walk_profile();
    assert_eq!(std::env::var("DOROBOT_23_HELDOUT").as_deref(), Ok("1"));
    let actor = checkpoint_contract::load_walk_checkpoint(&checkpoint).expect("load walk23 actor");
    assert_eq!(actor.actor.dims[0], 79, "unsupported actor observations");
    assert_eq!(*actor.actor.dims.last().unwrap(), NUM_JOINTS, "unsupported actor actions");
    assert_eq!(std::env::var("BIPED_GPU_OBS").as_deref(), Ok("0"), "host observations required");
    let command: Vec<f32> = std::env::var("BIPED_EVAL_CMD").expect("explicit command required")
        .split(',').map(|v| v.parse().expect("invalid command")).collect();
    assert_eq!(command, [0.3,0.,0.]);
    let xml = std::fs::read_to_string(default_mjcf_path()).expect("read locked robot");
    pollster::block_on(async {
        let seed = std::env::var("BIPED_DRIVE_SEED").unwrap().parse().expect("seed");
        let mut env = BipedNexusBatchEnv::new(&xml, 1, 1, seed).await;
        assert_eq!(env.obs_dim(), 79, "environment differs from model");
        let (mut obs_all, mut critic_all) = env.walk_reset_all().await;
        let (mut observation, mut critic) = (obs_all.remove(0), critic_all.remove(0));
        env.verified_sphere_geometry().await;
        let (names, _, _) = env.skeleton();
        let joint_names = env.walk_joint_names().to_vec();
        let mut sequence = 0u64;
        let mut epoch = 1u64;
        let mut terminal = false;
        let mut fell = false;
        let mut reward = 0f32;
        let mut action = [0f32; NUM_JOINTS];
        emit(json!({"protocol":"dorobot.zealot-walk23-worker.v2","kind":"ready","pid":std::process::id(),
            "checkpoint_tag":checkpoint_contract::PACKAGE_ID,"body_count":24,"physical_joints":23,"critic_observation_dim":90,"observation_dim":79,"action_dim":NUM_JOINTS,"dt":0.02}));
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
                    let (mut obs_all, mut critic_all) = env.walk_reset_all().await;
                    (observation, critic) = (obs_all.remove(0), critic_all.remove(0));
                    env.verified_sphere_geometry().await;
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
            let joints = env.walk_full_joint_angles(&poses);
            let legs = env.joint_angles_for(0, &poses);
            assert!(joints[..12].iter().zip(&legs).all(|(a,b)|(a-b).abs()<0.00001));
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
                "observation":observation,"critic_observation":critic,"policy_action":action.to_vec(),"applied_residual":action.map(|v|v.clamp(-3.,3.)),
                "foot_force_native_n":env.walk_force().0,"seed":seed,
                "command":command,"terminal_pose_retained":true}));
        }
    });
}

//! Private, finite reference-23 evaluation. Checkpoint inference and zero-residual
//! controller qualification are separately named; only inference can pass the model gate.
#[path = "../biped/biped_env_nexus.rs"]
mod biped_env_nexus;
#[path = "../biped/checkpoint_contract.rs"]
mod checkpoint_contract;
use biped_env_nexus::{BipedNexusBatchEnv,default_mjcf_path};
use serde_json::json;

fn main(){
    let args:Vec<_>=std::env::args().collect();
    assert_eq!(args.len(),3);
    let seed:u64=args[2].parse().unwrap();
    if args[1]=="cpu-scene" {
        let xml=std::fs::read_to_string(default_mjcf_path()).unwrap();
        println!("{}",serde_json::json!({"scene":biped_env_nexus::verify_cpu_sphere_scene(&xml,seed),
            "actuators":biped_env_nexus::verify_torque_contract(),
            "feedback":biped_env_nexus::check_walk_feedback(&xml,seed)}));return;
    }
    biped_env_nexus::assert_walk_profile();
    if args[1]=="gpu-feedback" {
        assert!(std::env::var("DOROBOT_23_BATCH_AUDIT").as_deref()==Ok("1"));
        let xml=std::fs::read_to_string(default_mjcf_path()).unwrap();
        let result=pollster::block_on(async {
            let mut env=BipedNexusBatchEnv::new(&xml,3,3,seed).await;
            env.check_gpu_feedback().await
        });
        println!("GPU_FEEDBACK {result}");
        return;
    }
    let actor=if args[1]=="zero-residual"{None}else{Some(checkpoint_contract::load_walk_checkpoint(&args[1]).unwrap())};
    let xml=std::fs::read_to_string(default_mjcf_path()).unwrap();
    pollster::block_on(async{
        let mut env=BipedNexusBatchEnv::new(&xml,1,1,seed).await;
        let (mut all,mut all_critic)=env.walk_reset_all().await;
        let mut critic=all_critic.remove(0);
        let mut obs=all.remove(0);
        let geometry=env.verified_sphere_geometry().await;
        println!("SPHERE {}",geometry);
        assert_eq!(obs.len(),79);
        let (names,_,_)=env.skeleton();
        let max_steps=if std::env::var("DOROBOT_23_TORQUE_TASK").as_deref()==Ok("static"){50}else{500};
        for seq in 0..=max_steps{
            let mut done=false;let mut fell=false;let mut reward=0.;
            let mut action=[0.;12];let mut body_velocity=None;
            let mut commanded=None;
            if seq>0{
                if let Some(net)=&actor{
                    assert_eq!(net.actor.dims[0],79);
                    action.copy_from_slice(&net.mean(&obs));
                }
                commanded=Some(env.walk_phase_targets(&action));
                let result=env.step(&[action]).await.remove(0);
                let applied=action.map(|v| v.clamp(-3.,3.));
                assert_eq!(result.obs[..12],applied);
                assert_eq!(result.critic_obs[..12],applied);
                critic=result.critic_obs.clone();obs=result.obs;done=result.done;fell=result.fell;reward=result.reward;
                body_velocity=Some([&result.critic_obs[82..85],&result.critic_obs[79..82]].concat());
            }
            let poses=env.snapshot().await;
            let (base,rot)=env.base_pose_for(0,&poses);
            let body_positions=env.body_positions_for(0,&poses);
            let rotations=env.body_rotations_for(0,&poses);
            let (sensed,threshold)=env.walk_force();
            let initial_vel=if seq==0{
                Some(env.dbg_mb_dof_state_and_lu().await.0[..29].to_vec())
            }else{None};
            let row=json!({"sequence":seq,"seed":seed,"sim_time":seq as f32*0.02,"reset_count":0,
                "source":if actor.is_some(){"closed-loop-actor"}else{"inverse-dynamics-physical-zero-residual"},
                "critic_observation":critic,"observation":obs,"action":if seq>0{Some(action)}else{None},"next_phase_position_reference_only":commanded,
                "initial_native_root_and_joint_vel":initial_vel,"reward":reward,"terminal":done,"fell":fell,
                "body_velocity":body_velocity,"base_position":base,"base_rotation_xyzw":rot,
                "joint_positions":env.walk_full_joint_angles(&poses),"foot_force_native_n":if seq>0{Some(sensed)}else{None},"torque_controller_hz":200,
                "native_foot_threshold_n":threshold,"body_names":names,"body_positions":body_positions,"body_rotations_xyzw":rotations});
            if seq>0{
                println!("CONTACT {}",env.sphere_contact_readback().await);
            }
            println!("TRACE {row}");
            if done{break;}
        }
    });
}

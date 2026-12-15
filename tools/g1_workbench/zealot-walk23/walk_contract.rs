// Shared by the real transition and the CPU-only contract checks.
const WALK_DT: f32 = 0.02;
const LEG_COUNT: usize = 12;

pub fn assert_walk_profile() {
    let p: serde_json::Value=serde_json::from_str(include_str!("profile.json")).unwrap();
    for (key,v) in p["profile"].as_object().unwrap() {
        if matches!(key.as_str(),"DOROBOT_23_EFFORT_TRACE"|"DOROBOT_23_TORQUE_TASK"|"BIPED_EVAL_CMD") {continue;}
        assert_eq!(std::env::var(key).ok().as_deref(),v.as_str(),"frozen runtime option {key}");
    }
    let mode=std::env::var("DOROBOT_23_TORQUE_TASK").unwrap();
    assert!(mode=="walk" || mode=="static");
    let command = eval_cmd_override().expect("fixed velocity command");
    assert_eq!(command.obs(), [if mode=="static"{0.}else{0.3},0.,0.,0.]);
    assert_eq!(std::fs::read(default_mjcf_path()).unwrap().as_slice(),include_bytes!("g1-23-zealot.xml"));
}

fn walk_action(raw: &[f32; LEG_COUNT]) -> [f32; LEG_COUNT] {
    assert!(raw.iter().all(|a| a.is_finite()), "nonfinite residual action");
    raw.map(|a| a.clamp(-3.0, 3.0))
}

fn record_walk_action(action: &[f32; LEG_COUNT], actor: &mut [f32], critic: &mut [f32]) {
    actor[..LEG_COUNT].copy_from_slice(action);
    critic[..LEG_COUNT].copy_from_slice(action);
}

fn walk_action_delta(action: &[f32; LEG_COUNT], previous: &[f32; LEG_COUNT]) -> f32 {
    action.iter().zip(previous).map(|(a, b)| (a-b).powi(2)).sum::<f32>() / LEG_COUNT as f32
}

fn walk_joint_angles(idx: &LinkIndices, poses: &[NexusPose]) -> [f32; LEG_COUNT] {
    std::array::from_fn(|k| {
        let parent = poses[idx.actuated_parent_links[k] as usize].rotation;
        let child = poses[idx.actuated[k].0 as usize].rotation;
        let rel = idx.actuated_rest_quat[k].conjugate() * parent.conjugate() * child;
        2.0 * rel.z.atan2(rel.w)
    })
}

fn seed_walk_history(
    env: usize, template: &[NexusPose], idx: &LinkIndices,
    previous: &mut [NexusPose], previous_q: &mut [[f32; LEG_COUNT]],
    pose_valid: &mut [bool], joint_valid: &mut [bool],
) {
    let stride = idx.colliders_per_batch as usize;
    assert_eq!(template.len(), stride);
    previous[env*stride..(env+1)*stride].copy_from_slice(template);
    previous_q[env] = walk_joint_angles(idx, template);
    pose_valid[env] = true;
    joint_valid[env] = true;
}

fn reference_shape_errors(phase: usize, seed_heading: Rotation, current: &[NexusPose],
                          previous: &[NexusPose], stationary: bool) -> (f32, f32) {
    // The root translates freely. Compare relative motion in the original episode heading.
    // Match the measured 20 ms velocity window, including across the periodic boundary.
    let points = &WALK.bodies[phase];
    let past = &WALK.bodies[if stationary { phase } else { (phase+160-4)%160 }];
    let root = current[0].translation;
    let old_root = previous[0].translation;
    let r0 = Vec3::from_array(points[0]);
    let old_r0 = Vec3::from_array(past[0]);
    let mut pos_error = 0.0;
    let mut vel_error = 0.0;
    for k in 1..points.len() {
        let p = current[k].translation - root;
        let p0 = previous[k].translation - old_root;
        let target = seed_heading * (Vec3::from_array(points[k])-r0);
        let old_target = seed_heading * (Vec3::from_array(past[k])-old_r0);
        pos_error += (p-target).length_squared();
        vel_error += ((p-p0-target+old_target)/WALK_DT).length_squared();
    }
    let n = (points.len()-1) as f32;
    (pos_error/n, vel_error/n)
}

fn command_errors(critic: &[f32], command: &VelocityCommand) -> (f32, f32) {
    // These are the same clean body-frame channels consumed by eval.rs/measured_quality.
    let planar = (critic[79]-command.vx).powi(2) + (critic[80]-command.vy).powi(2);
    let yaw = (critic[84]-command.yaw_rate).powi(2);
    (planar, yaw)
}

// Each sample uses capped torque and the input qdot used by that same 200 Hz motor tick.
// Sum per-axis magnitudes within one simultaneous sample; never sum per-axis peaks.
#[derive(Clone, Copy, Debug, Default)]
struct WalkMotorWindow {
    total_w: f32,
    joint_w: f32,
    joint_index: usize,
    joint_qd: f32,
    envelope_violation: bool,
}

impl WalkMotorWindow {
    fn collect(&mut self, sample: &[(f32, f32); LEG_COUNT], robot: &RobotSpec, envelope: f32) {
        let mut total_w = 0.0;
        for (i, &(capped_tau, qd)) in sample.iter().enumerate() {
            let signed_w = capped_tau * qd;
            assert!(signed_w.is_finite(), "nonfinite measured motor power");
            let power = signed_w.abs();
            total_w += power;
            if power > self.joint_w {
                self.joint_w = power;
                self.joint_index = i;
                self.joint_qd = qd;
            }
            if envelope > 0.0 && signed_w > 0.0 {
                let drive = &robot.joints[i];
                let available = drive.effort_limit * (1.0-qd.abs()/(envelope*drive.vel_limit)).max(0.0);
                self.envelope_violation |= capped_tau.abs() > available;
            }
        }
        self.total_w = self.total_w.max(total_w);
    }
    fn power_fault(self, total_limit: f32, joint_limit: f32) -> bool {
        (total_limit > 0.0 && self.total_w > total_limit) ||
        (joint_limit > 0.0 && self.joint_w > joint_limit)
    }
}

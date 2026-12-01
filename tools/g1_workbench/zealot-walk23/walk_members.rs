// Only compiled into the official-23 bare-body reference-walking experiment.
use std::sync::LazyLock;
use serde_json::Value as WalkJson;

struct WalkReference {
    q: Vec<[f32;23]>, qd: Vec<[f32;23]>, root: Vec<[f32;3]>, root_v: Vec<[f32;3]>,
    bodies:Vec<Vec<[f32;3]>>, body_v:Vec<Vec<[f32;3]>>, support:Vec<[bool;2]>,
    names:Vec<String>, body_names:Vec<String>,
}

static WALK:LazyLock<WalkReference>=LazyLock::new(||{
    let v:WalkJson=serde_json::from_str(include_str!("walk23-reference.json")).unwrap();
    assert_eq!(v["fps"],200);assert_eq!(v["q"].as_array().unwrap().len(),160);
    macro_rules! read { ($key:literal) => { serde_json::from_value(v[$key].clone()).unwrap() }; }
    WalkReference{q:read!("q"),qd:read!("qd"),root:read!("root"),root_v:read!("root_v"),
        bodies:read!("bodies"),body_v:read!("body_v"),support:read!("support"),
        names:read!("joint_names"),body_names:read!("body_names")}
});

fn walk23_spec(mjcf:&[MjBody])->RobotSpec{
    let lock:WalkJson=serde_json::from_str(include_str!("g1-23-import.json")).unwrap();
    let mut spec=RobotSpec::from_env();
    assert_eq!(mjcf.len(),24);
    assert!(mjcf.iter().map(|b| &b.name).eq(WALK.body_names.iter()));
    assert!(mjcf.iter().filter_map(|b| b.joint.as_ref()).eq(WALK.names.iter()));
    spec.name="unitree_g1_23dof_bare_reference_walk";
    spec.mjcf_rel_path="g1-23-zealot.xml";
    spec.urdf_rel_path="data/robot_profiles/g1-23dof/g1_23dof_rev_1_0.urdf";
    spec.total_mass=lock["mass_kg"].as_f64().unwrap() as f32;
    spec.spawn_z=lock["spawn_root_z"].as_f64().unwrap() as f32;
    spec.base_height=WALK.root[0][2];
    for j in &mut spec.joints {
        let b=mjcf.iter().find(|b|b.joint.as_deref()==Some(j.name)).unwrap();
        j.pos_limit=b.joint_range.unwrap();
        j.effort_limit=lock["source_effort_nm"][j.name].as_f64().unwrap() as f32;
        j.vel_limit=lock["source_velocity_rads"][j.name].as_f64().unwrap() as f32;
    }
    spec
}
fn walk_address(steps:u32)->usize{if torque_static(){0}else{(steps as usize % 40)*4}}
impl BipedNexusBatchEnv{
    pub fn walk_phase_targets(&self, action:&[f32;12])->([f32;12],[f32;23]){
        (self.walk_targets(0,action), WALK.q[walk_address(self.step_count[0] as u32+1)])
    }
    pub fn walk_force(&self)->([f32;2],f32){(self.sensed_force[0],self.contact_force_n)}
    fn walk_index(&self,k:usize)->usize {
        // XML order was validated against the reference at construction. Leg
        // policy order is independently defined by the Zealot RobotSpec.
        self.idx.actuated[k].0 as usize - 1
    }
    fn walk_targets(&self,e:usize,action:&[f32;12])->[f32;12] {
        let phase=walk_address(self.step_count[e] as u32+1);
        std::array::from_fn(|k|{
            let j=self.robot.joints[k];
            (WALK.q[phase][self.walk_index(k)]+0.30*action[k].clamp(-3.,3.)).clamp(j.pos_limit.0,j.pos_limit.1)
        })
    }
    fn walk_stage_held(&mut self){
        let nh=self.idx.held.len();
        assert_eq!(nh,11);
        self.prev_arm_staged.copy_from_slice(&self.arm_staged);
        for e in 0..self.n{
            let phase=walk_address(self.step_count[e] as u32+1);
            for (i,h) in self.idx.held.iter().enumerate(){
                let q=WALK.q[phase][h.link as usize-1].clamp(h.range.0,h.range.1);
                self.arm_staged[e*nh+i]=q;
                if self.use_held_scatter{self.held_targets_row[i*self.n+e]=q;}
                else{self.state.multibodies_mut().stage_motor_position(e as u32,h.link,JointAxis::AngZ,q);}
            }
        }
        self.held_dirty=true;
    }
    fn walk_observe(&self,step:u32,o:&mut[f32],c:&mut[f32]){
        assert_eq!(o.len(),79);assert_eq!(c.len(),90);
        let phase=walk_address(step);
        let angle=std::f32::consts::TAU*phase as f32/160.;
        o[43]=angle.sin();o[44]=angle.cos();
        for k in 0..12 {
            let j=self.walk_index(k);
            o[53+k]=WALK.q[phase][j];
            o[65+k]=WALK.qd[phase][j]*0.1;
        }
        o[77]=WALK.support[phase][0] as u8 as f32;
        o[78]=WALK.support[phase][1] as u8 as f32;
        c[43..45].copy_from_slice(&o[43..45]);c[53..79].copy_from_slice(&o[53..79]);
    }
    fn walk_initial_vel(&self,template:usize)->Vec<f32>{
        let mut v=vec![0.;29];if torque_static(){return v;}
        let yaw=self.template_dr[template].spawn_yaw;
        let root=Rotation::from_rotation_z(yaw)*Vec3::from_array(WALK.root_v[0]);
        v[0..3].copy_from_slice(&root.to_array());
        for i in 0..12 {
            v[self.idx.joint_dof_offset[i] as usize]=WALK.qd[0][self.walk_index(i)];
        }
        for h in &self.idx.held{v[6+h.link as usize-1]=WALK.qd[0][h.link as usize-1];}
        v
    }
    pub async fn walk_reset_all(&mut self)->(Vec<Vec<f32>>,Vec<Vec<f32>>){
        let _=self.initial_obs().await;
        let ids:Vec<_>=(0..self.n).collect();
        self.reset_envs(&ids).await.into_iter().unzip()
    }
    fn walk_reset_observe(&self,e:usize,t:usize,o:&mut[f32],c:&mut[f32]){
        let vel=self.walk_initial_vel(t);
        // Both initial observations present the physical, seeded joint rates.
        for k in 0..12{
            o[28+k]=vel[self.idx.joint_dof_offset[k] as usize];
            c[28+k]=o[28+k];
        }
        // The reset is seeded from the measured world linear velocity and a
        // yaw-adjusted initial attitude. The critic's velocity is body-frame.
        let r=Rotation::from_rotation_z(self.template_dr[t].spawn_yaw)
            *Rotation::from_rotation_y(self.template_dr[t].spawn_pitch)
            *Rotation::from_rotation_x(self.template_dr[t].spawn_roll);
        let local=r.conjugate()*Vec3::new(vel[0],vel[1],vel[2]);
        c[79..82].copy_from_slice(&local.to_array());
        self.walk_observe(self.step_count[e] as u32,o,c);
    }
    fn walk_score(&self,e:usize,poses:&[NexusPose],action:&[f32;12],critic:&[f32])->([f32;32],bool){
        let phase=walk_address(self.step_count[e] as u32);
        let stride=self.idx.colliders_per_batch as usize;
        let lanes=e*stride..(e+1)*stride;
        assert!(self.has_prev_pose[e]);
        let root=poses[lanes.start].translation;
        let (ep,ev)=reference_shape_errors(phase,self.walk_spawn_heading[e],
            &poses[lanes.clone()],&self.prev_body_poses[lanes],torque_static());
        let actual=self.joint_angles_for(e,poses);
        let eq=(0..12).map(|k|(actual[k]-WALK.q[phase][self.walk_index(k)]).powi(2)).sum::<f32>()/12.;
        let (_,rot)=self.base_pose_for(e,poses);
        let att=Rotation::from_array(rot);
        let up=(att*Vec3::Z).z;
        let (velocity_error,yaw_error)=command_errors(critic,&self.cmd[e]);
        let support=(0..2).filter(|&k|(self.sensed_force[e][k]>=self.contact_force_n)==WALK.support[phase][k]).count() as f32/2.;
        let smooth=walk_action_delta(action,&self.last_action[e]);
        let mut components=[0.;32];
        let progress=((self.global_step as f32*self.n as f32)/1_000_000.).min(1.);
        let tolerance=1.5-0.5*progress;
        let terms=[2.*(-ep/(0.015*tolerance)).exp(),(-ev/(0.70*tolerance)).exp(),
            1.5*(-eq/(0.16*tolerance)).exp(),2.*(-velocity_error/0.10).exp(),
            1.5*(-yaw_error/0.12).exp(),support,up,-0.025*smooth];
        for (slot,value) in components.iter_mut().zip(terms){*slot=0.02*value;}
        let failed=up<0.75 || root.z<0.50 || ep>0.10 || (root.z-WALK.root[phase][2]).abs()>0.25;
        (components,failed)
    }
}

impl BipedNexusBatchEnv {
    /// Full 23-hinge state in source order. MJCF expresses each revolute joint
    /// about local +Z after a constant parent-to-child rest rotation.
    pub fn walk_full_joint_angles(&self, poses: &[NexusPose]) -> Vec<f32> {
        self.mjcf.iter().enumerate().skip(1).map(|(i, b)| {
            let parent = poses[b.parent.expect("non-root joint parent")].rotation;
            let relative = b.local_quat.conjugate() * parent.conjugate() * poses[i].rotation;
            2.0 * relative.z.atan2(relative.w)
        }).collect()
    }
    pub fn walk_joint_names(&self) -> &[String] { &WALK.names }
}

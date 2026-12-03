struct TorqueReference{
    joint_names:Vec<String>, kp:[f32;23],kd:[f32;23],effort:[f32;23],position_limits:[[f32;2];23],
    tau_walk:Vec<[f32;23]>,tau_static:[f32;23]
}
static TORQUE_REF:LazyLock<TorqueReference>=LazyLock::new(||{
    let v:serde_json::Value=serde_json::from_str(include_str!("torque-contract.json")).unwrap();
    macro_rules! get {($key:literal)=>{serde_json::from_value(v[$key].clone()).unwrap()};}
    let r=TorqueReference{joint_names:get!("joint_names"),kp:get!("kp"),kd:get!("kd"),effort:get!("effort"),
        position_limits:get!("position_limits"),tau_walk:get!("tau_walk"),tau_static:get!("tau_static")};
    assert_eq!(r.joint_names,WALK.names);assert_eq!(r.tau_walk.len(),160);
    r
});
fn torque_static()->bool{
    static FLAG:LazyLock<bool>=LazyLock::new(||std::env::var("DOROBOT_23_TORQUE_TASK").as_deref()==Ok("static"));
    *FLAG
}
fn torque_command(j:usize,phase:usize,action:f32,q:f32,qd:f32,stationary:bool)->[f32;5]{
    let tr=&*TORQUE_REF;let idx=if stationary{0}else{phase};
    let delta=if j<12{0.30*action.clamp(-3.,3.)}else{0.};
    let target=(WALK.q[idx][j]+delta).clamp(tr.position_limits[j][0],tr.position_limits[j][1]);
    let target_v=if stationary{0.}else{WALK.qd[idx][j]};
    let ff=if stationary{tr.tau_static[j]}else{tr.tau_walk[idx][j]};
    let uncapped=ff+tr.kp[j]*(target-q)+tr.kd[j]*(target_v-qd);
    [target,target_v,ff,uncapped,uncapped.clamp(-tr.effort[j],tr.effort[j])]
}
pub fn verify_torque_contract()->serde_json::Value{
    let mut neutral=0.0f32;let mut saturations=0;let mut clipped_actions=0;let mut held_immune=0;
    for stationary in [true,false]{
        for i in 0..160{
            let phase=if stationary{0}else{i};
            for j in 0..23{
                let q=WALK.q[phase][j];let v=if stationary{0.}else{WALK.qd[phase][j]};
                let zero=torque_command(j,phase,0.,q,v,stationary);
                neutral=neutral.max((zero[4]-zero[2]).abs());
                for sign in [-1.,1.]{
                    let impulse=torque_command(j,phase,100.*sign,q-100.*sign,v,stationary);
                    let clipped=torque_command(j,phase,3.*sign,q-100.*sign,v,stationary);
                    assert_eq!(impulse,clipped);clipped_actions+=1;
                    assert!(impulse[0]>=TORQUE_REF.position_limits[j][0] && impulse[0]<=TORQUE_REF.position_limits[j][1]);
                    assert_eq!(impulse[4],TORQUE_REF.effort[j]*sign);saturations+=1;
                    if j>=12{assert_eq!(impulse[0],zero[0]);held_immune+=1;}
                }
            }
        }
    }
    assert!(neutral<1e-5);
    serde_json::json!({"nominal_max_torque_error_nm":neutral,"saturation_cases":saturations,"action_clip_cases":clipped_actions,
        "held_joint_residual_immunity_cases":held_immune,"root_force":"six unactuated zeros, asserted during every physical update"})
}
impl BipedNexusBatchEnv {
    async fn apply_torque_substep(&mut self,actions:&[[f32;12]],sub:u32){
        use nexus3d::rbd::shaders::dynamics::{WS_COORDS,WS_QUADS};
        let n=self.n;let stride=self.state.multibodies().dofs_per_batch();
        assert_eq!(stride,29);
        let vbuf=self.state.multibodies().dof_state().buffer();
        let mut vel=vec![0.;vbuf.len()];self.gpu.slow_read_buffer(vbuf,&mut vel).await.unwrap();
        let qbuf=self.state.multibodies().links_workspace_buffer().buffer();
        let mut ws=vec![glamx::Vec4::ZERO;qbuf.len()];self.gpu.slow_read_buffer(qbuf,&mut ws).await.unwrap();
        let mut batch=vec![0.0f32;stride as usize*n];
        let debug=n==1 && self.torque_trace;
        let mut records=Vec::new();
        for (e,action) in actions.iter().enumerate(){
            let phase=if torque_static(){0}else{(walk_address(self.step_count[e] as u32)+sub as usize)%160};
            let mut measured_legs=[(0.0,0.0);12];
            let mut leg=[0.;23];
            for (k,a) in action.iter().enumerate(){leg[self.walk_index(k)]=*a;}
            for j in 0..23{
                let k=j+1;let q=ws[(k*WS_QUADS as usize+WS_COORDS as usize+1)*n+e].y;
                let v=vel[(6+j)*n+e];
                let parts=torque_command(j,phase,leg[j],q,v,torque_static());
                let limit=TORQUE_REF.effort[j];
                assert!(parts.iter().all(|x| x.is_finite()) && q.is_finite() && v.is_finite());
                assert_eq!(parts[4], parts[3].clamp(-limit, limit));
                if j < 12 { measured_legs[j]=(parts[4],v); }
                batch[(6+j)*n+e]=parts[4];
                if debug{records.push([q,v,parts[0],parts[1],parts[2],parts[3],parts[4]]);}
            }
            let policy_order = std::array::from_fn(|k| measured_legs[self.walk_index(k)]);
            self.walk_motor_window[e].collect(&policy_order, &self.robot, self.knobs.env_term);
        }
        assert!(batch[..6*n].iter().all(|x|*x==0.));
        self.state.multibodies_mut().upload_walk_motor_efforts(&self.gpu,&batch).unwrap();
        let audit=if debug && (self.step_count[0]<2 || (self.step_count[0] as usize)%20==0) {
            Some(self.trace_begin().await)
        } else {None};
        self.pipeline.step(&self.gpu,&mut self.state,None).expect("torque physics substep");
        if self.walk_batch_audit {
            let measured=self.gpu.slow_read_vec(self.state.multibodies().walk_motor_efforts().buffer()).await.unwrap();
            for e in 0..n {
                for d in 0..6 {assert_eq!(measured[d*n+e],0.0);}
                let phase=(walk_address(self.step_count[e] as u32)+sub as usize)%160;
                for (j,name) in TORQUE_REF.joint_names.iter().enumerate() {
                    let k=self.robot.joints.iter().position(|spec|spec.name==name);
                    let residual=k.map_or(0.0,|k| actions[e][k].clamp(-3.0,3.0));
                    let target=(WALK.q[phase][j]+0.30*residual).clamp(TORQUE_REF.position_limits[j][0],TORQUE_REF.position_limits[j][1]);
                    let q=ws[((j+1)*WS_QUADS as usize+WS_COORDS as usize+1)*n+e].y;
                    let qd=vel[(6+j)*n+e];
                    let raw=TORQUE_REF.tau_walk[phase][j]+TORQUE_REF.kp[j]*(target-q)+TORQUE_REF.kd[j]*(WALK.qd[phase][j]-qd);
                    assert!((measured[(6+j)*n+e]-raw.clamp(-TORQUE_REF.effort[j],TORQUE_REF.effort[j])).abs()<0.0002);
                }
            }
        }
        if debug{
            let buf=self.state.multibodies().walk_motor_efforts().buffer();
            let mut measured=vec![0.;buf.len()];self.gpu.slow_read_buffer(buf,&mut measured).await.unwrap();
            assert_eq!(measured,batch);
            let recovered=if let Some(before)=audit{Some(self.inferred_torque(before).await)}else{None};
            if let Some(tau)=&recovered{
                assert!(tau.iter().zip(&measured).all(|(x,y)|(x-f64::from(*y)).abs()<0.002));
            }
            println!("EFFORT {}",serde_json::json!({"step":self.step_count[0],"substep":sub,"q_qd_target_q_target_qd_ff_raw_capped":records,
                "applied_generalized_effort_gpu":measured,"reconstructed_from_dynamics":recovered}));
        }
    }
}

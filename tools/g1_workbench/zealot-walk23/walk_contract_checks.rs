pub fn check_walk_feedback(xml: &str, seed: u64) -> serde_json::Value {
    let mjcf = parse_mjcf(xml);
    let spec = walk23_spec(&mjcf);
    let (scene, idx) = build_env_scene(&mjcf, &spec, &DrParams::default(), 0.005, None);
    let stride = idx.colliders_per_batch as usize;
    let mut template = vec![NexusPose::default(); stride];
    for (handle, rb) in scene.bodies.iter() {
        let i = handle.into_raw_parts().0 as usize;
        template[i].translation = rb.position().translation;
        template[i].rotation = rb.position().rotation;
    }
    let mut previous = vec![NexusPose::default(); stride*3];
    let mut joint_history = [[-9.;12];3];
    let mut valid_p = [true,false,true];
    let mut valid_q = valid_p;
    previous[0].translation.x = 17.0;
    previous[stride*2].translation.y = -12.0;
    seed_walk_history(1,&template,&idx,&mut previous,&mut joint_history,&mut valid_p,&mut valid_q);
    assert_eq!((valid_p,valid_q),([true;3],[true;3]));
    assert_eq!(previous[0].translation.x,17.0);
    assert_eq!(previous[stride*2].translation.y,-12.0);
    assert_eq!(joint_history[0],[-9.;12]);
    assert_eq!(joint_history[2],[-9.;12]);
    let mut impulse_cases = 0;
    for k in 0..12 {
        let j = idx.actuated[k].0 as usize-1;
        assert_eq!(spec.joints[k].name, WALK.names[j]);
        assert!((joint_history[1][k]-WALK.q[0][j]).abs()<2e-5);
        for sign in [-1.0,1.0] {
            let mut raw=[0.;12]; raw[k]=5.0*sign;
            let applied=walk_action(&raw);
            let mut a=[0.;79]; let mut c=[0.;90];
            record_walk_action(&applied,&mut a,&mut c);
            assert_eq!(a[..12],c[..12]);
            assert_eq!(a[k],3.0*sign);
            assert!((walk_action_delta(&applied,&[0.;12])-0.75).abs()<1e-7);
            let q=WALK.q[0][j];
            let parts=torque_command(j,0,applied[k],q,WALK.qd[0][j],false);
            let lim=TORQUE_REF.position_limits[j];
            assert!((parts[0]-(q+0.9*sign).clamp(lim[0],lim[1])).abs()<2e-6);
            let link=idx.actuated[k].0 as usize;
            let mut next=template.clone();
            let parent=next[idx.actuated_parent_links[k] as usize].rotation;
            next[link].rotation=parent*idx.actuated_rest_quat[k]*Rotation::from_rotation_z(q+0.01*sign);
            let qd=(walk_joint_angles(&idx,&next)[k]-joint_history[1][k])/WALK_DT;
            assert!((qd-0.5*sign).abs()<2e-4);
            impulse_cases+=1;
        }
    }
    let mut c=[0.;90];
    let cmd=VelocityCommand{vx:0.3,vy:0.0,yaw_rate:0.0};
    c[79]=0.4; c[80]=0.2; c[81]=1.7; c[82]=-1.9; c[83]=2.2; c[84]=-0.3;
    let (planar,yaw)=command_errors(&c,&cmd);
    assert!((planar-0.05).abs()<1e-6 && (yaw-0.09).abs()<1e-6);
    let heading=Rotation::from_rotation_z(0.47);
    let mut max_shape_error=0.0f32;
    let mut planar_mse=0.0;
    for t in 0..500 {
        let past=(t*4)%160;
        let phase=(past+4)%160;
        let snapshot=|i:usize, shift:Vec3| -> Vec<NexusPose> {
            WALK.bodies[i].iter().map(|p| {
                let mut out=NexusPose::default();
                out.translation=heading*Vec3::from_array(*p)+shift;
                out
            }).collect()
        };
        let prev=snapshot(past, Vec3::new(0.8,-0.2,0.1));
        let cur=snapshot(phase, Vec3::new(0.85,-0.28,0.2));
        let (ep,ev)=reference_shape_errors(phase,heading,&cur,&prev,false);
        max_shape_error=max_shape_error.max(ep).max(ev);
        let stride_x=if phase == 0 {0.24} else {0.0};
        let v=(Vec3::from_array(WALK.root[phase])-Vec3::from_array(WALK.root[past])+Vec3::new(stride_x,0.0,0.0))/WALK_DT;
        c[79..82].copy_from_slice(&v.to_array());
        planar_mse+=command_errors(&c,&cmd).0 as f64/500.0;
    }
    assert!(max_shape_error<1e-8);
    let nominal=planar_mse.sqrt(); assert!((nominal-0.1774874).abs()<2e-6);

    let mut windows=[WalkMotorWindow::default();2];
    // Hip 0 is selected via the actual action/link map. Demand torque beyond the source limit.
    let physical=idx.actuated[0].0 as usize-1;
    let saturated=torque_command(physical,0,3.0,-100.,0.,false);
    let cap=TORQUE_REF.effort[physical];
    assert!(saturated[3]>cap && saturated[4]==cap);
    let mut instant=[(0.,0.);12];
    instant[0]=(saturated[4],-2.0); instant[1]=(10.,3.0);
    windows[1].collect(&instant,&spec,1.0);
    assert_eq!(windows[1].total_w,cap*2.0+30.0);
    assert_eq!(windows[1].joint_w,cap*2.0);
    assert!(!windows[1].envelope_violation);
    instant.fill((0.,0.)); instant[1]=(20.,10.);
    windows[1].collect(&instant,&spec,0.0);
    assert_eq!(windows[1].total_w,(cap*2.0+30.0).max(200.0));
    assert_eq!(windows[1].joint_w,(cap*2.0).max(200.0));
    assert!(!windows[1].power_fault(windows[1].total_w,windows[1].joint_w));
    assert!(windows[1].power_fault(windows[1].total_w-1.,0.0));
    instant.fill((0.,0.)); instant[0]=(cap,spec.joints[0].vel_limit);
    windows[0].collect(&instant,&spec,1.0);
    assert!(windows[0].envelope_violation);
    windows[1]=WalkMotorWindow::default();
    assert!(windows[0].envelope_violation && !windows[1].envelope_violation);
    serde_json::json!({"seed":seed, "physical_scene_without_gpu":true,"native_action_pulse_cases":impulse_cases,
        "isolated_reset_env":1,"first_interval_joint_pulse_rad_s":0.5,"body_planar_fixture_mse":planar,
        "body_yaw_fixture_mse":yaw,"nominal_500_step_command_planar_rmse":nominal,
        "seed_yaw_and_translation_invariant_shape_max_mse":max_shape_error,
        "motor_power":"same-tick capped effort times native joint rate, both signs, no temporal averaging"})
}

impl BipedNexusBatchEnv {
    // Explicitly invoked only by the private GPU qualification entry point.
    pub async fn check_gpu_feedback(&mut self) -> serde_json::Value {
        assert_eq!(self.n,3);
        let _ = self.walk_reset_all().await;
        let mut maximum=0.0f32;
        let mut first_speed=0.0f32;
        for tick in 0..4 {
            if tick==2 {
                let before=self.snapshot().await;
                let stride=self.idx.colliders_per_batch as usize;
                let (saved0,saved2)=(self.last_action[0],self.last_action[2]);
                let (savedp0,savedp2)=(self.step_count[0],self.step_count[2]);
                let (obs,critic)=self.reset_env(1).await;
                assert_eq!(obs[..12],[0.;12]); assert_eq!(critic[..12],[0.;12]);
                assert_eq!((self.last_action[0],self.last_action[2]),(saved0,saved2));
                assert_eq!((self.step_count[0],self.step_count[2]),(savedp0,savedp2));
                let after=self.snapshot().await;
                for lane in [0,2] {
                    for j in lane*stride..(lane+1)*stride {
                        assert_eq!(before[j].translation,after[j].translation);
                        assert_eq!(before[j].rotation,after[j].rotation);
                    }
                }
            }
            let before=self.snapshot().await;
            let mut input=[[0.;12];3];
            for e in 0..3 {input[e][tick*3+e]=if e==1 {-0.04} else {0.04};}
            let outs=self.step(&input).await;
            let after=self.snapshot().await;
            for e in 0..3 {
                let stride=self.idx.colliders_per_batch as usize;
                let k=e*stride;
                let r=after[k].rotation;
                let linear=r.conjugate()*((after[k].translation-before[k].translation)/WALK_DT);
                let dq=r*before[k].rotation.conjugate();
                let angular=r.conjugate()*Vec3::new(dq.x,dq.y,dq.z)*(2.*dq.w.signum()/WALK_DT);
                let obs=&outs[e].obs;
                let critic=&outs[e].critic_obs;
                assert!(!outs[e].done && obs[..12]==input[e] && critic[..12]==input[e]);
                for a in 0..3 {
                    maximum=maximum.max((linear[a]-critic[79+a]).abs());
                    maximum=maximum.max((angular[a]-obs[45+a]).abs());
                    maximum=maximum.max((angular[a]-critic[82+a]).abs());
                }
                let q=self.joint_angles_for(e,&after);
                let q0=self.joint_angles_for(e,&before);
                for a in 0..12 {maximum=maximum.max(((q[a]-q0[a])/WALK_DT-obs[28+a]).abs());}
                if tick==0 || (tick==2 && e==1) {
                    assert!(linear.length()>0.05,"first moving control interval must carry measured speed");
                    first_speed=first_speed.max(linear.length());
                }
            }
        }
        assert!(maximum<1e-4,"per-environment velocity mismatch {maximum}");
        serde_json::json!({"batches":3,"ticks":4,"different_single_axis_inputs":12,
            "reset_one_environment_at_tick":2,"max_pose_observation_difference":maximum,
            "largest_first_window_measured_speed":first_speed})
    }
}

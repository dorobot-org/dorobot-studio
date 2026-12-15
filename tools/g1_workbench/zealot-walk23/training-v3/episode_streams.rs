impl BipedNexusBatchEnv {
    pub fn walk_streams(&self) -> crate::continuation::EnvStreams {
        assert!(self.terrain.is_none());
        let states=|rng:&[Lcg]|rng.iter().map(|r|r.0).collect::<Vec<_>>();
        crate::continuation::EnvStreams{global_step:self.global_step,command:states(&self.rng),
            motor_delay:states(&self.delay_rng),arm:states(&self.arm_rng)}
    }
    pub async fn walk_restart_episodes(&mut self, streams:&crate::continuation::EnvStreams)
            -> (Vec<Vec<f32>>,Vec<Vec<f32>>) {
        assert!(self.terrain.is_none());
        let copy=|to:&mut [Lcg], from:&[u64]| {
            assert_eq!(to.len(),from.len());
            for (slot,value) in to.iter_mut().zip(from){slot.0=*value;}
        };
        if self.template_spawn_obs.is_empty() { let _=self.initial_obs().await; }
        self.global_step=streams.global_step;
        copy(&mut self.rng,&streams.command);
        copy(&mut self.delay_rng,&streams.motor_delay);
        copy(&mut self.arm_rng,&streams.arm);
        let ids=(0..self.n).collect::<Vec<_>>();
        let results=self.reset_envs(&ids).await;
        assert!(self.step_count.iter().all(|s|*s==0) &&
                self.has_prev_pose.iter().all(|x|*x) && self.has_prev_joint_pos.iter().all(|x|*x));
        results.into_iter().unzip()
    }
}

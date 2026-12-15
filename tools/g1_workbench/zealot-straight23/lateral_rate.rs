/// One causal sample per observed physical pose, scoped to one episode in one environment.
#[derive(Clone, Copy, Default)]
pub struct LateralRate {
    sample: Option<(f64,f32)>,
    last_rate: f32,
    pub valid: bool,
}

impl LateralRate {
    pub fn reset(&mut self, time_s:f64, lateral_m:f32) -> f32 {
        assert!(time_s.is_finite() && time_s>=0.0 && lateral_m.is_finite());
        self.sample=Some((time_s,lateral_m));
        self.last_rate=0.0;
        self.valid=false;
        self.last_rate
    }

    pub fn observe(&mut self,time_s:f64,lateral_m:f32) -> f32 {
        let (previous_time,previous_y)=self.sample.expect("missing episode reset pose");
        assert!(time_s.is_finite() && time_s>=previous_time && lateral_m.is_finite());
        if time_s==previous_time {
            assert_eq!(lateral_m,previous_y,"different poses at the same physical time");
            return self.last_rate;
        }
        let rate=((f64::from(lateral_m)-f64::from(previous_y))/(time_s-previous_time)) as f32;
        assert!(rate.is_finite(),"invalid lateral pose derivative");
        self.sample=Some((time_s,lateral_m));
        self.last_rate=rate;
        self.valid=true;
        rate
    }
}

pub fn walk_completed_time_s(ticks:u32,decimation:u32,sim_dt:f32)->f64 {
    // Frozen native clock: preserve the exact 1/200 s nominal period represented by
    // the pipeline's f32. Expanding its binary approximation to f64 before summing
    // would turn the published 500th control timestamp into 9.999999776 s.
    assert_eq!(decimation,4);
    assert_eq!(sim_dt,1.0/200.0);
    f64::from(ticks)*f64::from(decimation)/f64::from(sim_dt.recip())
}

impl BipedNexusBatchEnv {
    pub fn walk_physical_time_s(&self,e:usize)->f64 {
        // step_count advances after all dispatched physics steps and the readback have completed.
        walk_completed_time_s(self.step_count[e],self.task.decimation,self.task.sim_dt)
    }

    pub fn walk_lateral_rate_valid(&self,e:usize)->bool {
        self.lateral_rates[e].valid
    }
}

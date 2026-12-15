const WALK_INIT_STD: f32 = 0.25;

fn walk_kl_component(old_mean:f32, new_mean:f32, old_log_std:f32, new_log_std:f32) -> f64 {
    // KL(N_old || N_new); use f64 to avoid cancellation close to identical policies.
    let delta=f64::from(new_mean)-f64::from(old_mean);
    let old=f64::from(old_log_std);
    let new=f64::from(new_log_std);
    new-old + 0.5*((2.0*old).exp()+delta*delta)*(-2.0*new).exp()-0.5
}

fn check_pilot_optimizer() -> serde_json::Value {
    let mut rng=Lcg::new(231129);
    let net=ActorCritic::new(&[79,256,256,128,12],&[90,512,256,128,1],
        WALK_INIT_STD,LR,&mut rng);
    assert!(net.log_std.iter().all(|s|(s.exp()-WALK_INIT_STD).abs()<1e-7));
    let mut max_mean=0.0f32;
    for offset in 0..40 {
        let f:Vec<_>=(0..79).map(|i|((i+offset) as f32*0.17).sin()).collect();
        let m=net.mean(&f);
        for &v in &m {max_mean=max_mean.max(v.abs());}
        assert!(net.logp(&m,&m).is_finite());
    }
    assert!(max_mean<0.03);
    let (adv,ret)=gae(&[1.0,2.0],&[0.0,0.0],&[true,false],3.0,GAMMA,LAM);
    assert_eq!(adv[0],1.0);
    assert!((ret[1]-(2.0+GAMMA*3.0)).abs()<1e-5);
    let dir=std::path::PathBuf::from(std::env::var_os("WALK_CPU_FIXTURE_DIR").expect("CPU fixture area"));
    let p=dir.join("tagged.safetensors");
    let raw=dir.join("upstream-untagged.safetensors");
    net.save(raw.to_str().unwrap()).unwrap();
    assert!(checkpoint_contract::load_walk_checkpoint(raw.to_str().unwrap()).is_err());
    checkpoint_contract::save_walk_checkpoint(&net,p.to_str().unwrap()).unwrap();
    let read=checkpoint_contract::load_walk_checkpoint(p.to_str().unwrap()).unwrap();
    let upstream=ActorCritic::load(p.to_str().unwrap()).unwrap();
    assert_eq!(read.actor.w,net.actor.w);
    assert_eq!(upstream.log_std,net.log_std);
    let logstd=WALK_INIT_STD.ln();
    assert!(walk_kl_component(0.0,0.0,logstd,logstd).abs()<1e-10);
    let kl=walk_kl_component(0.0,0.25,logstd,logstd);
    assert!((kl-0.5).abs()<1e-7);
    serde_json::json!({"gpu_created":false,"native":"zealot_rl::ActorCritic/gae",
        "actor_dims":net.actor.dims,"critic_dims":net.critic.dims,"initial_std":WALK_INIT_STD,
        "max_abs_initial_mean_on_40_cpu_fixtures":max_mean,"synthetic_gaussian_kl":kl,
        "terminal_advantage":adv[0],"nonterminal_bootstrap_return":ret[1]})
}

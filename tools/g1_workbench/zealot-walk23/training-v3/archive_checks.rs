use crate::continuation::{self, EnvStreams, Extra, Request};
use std::{fs, path::Path};
use zealot_rl::{ActorCritic, ppo::{PpoConfig,Sample}, rng::Lcg};

fn batch(obs:&ActorCritic,n:usize,seed:u64)->Vec<Sample> {
    let mut rng=Lcg::new(seed);
    (0..n).map(|_| {
        let x:Vec<_>=(0..79).map(|_|rng.unit()*2.-1.).collect();
        let y:Vec<_>=(0..90).map(|_|rng.unit()*2.-1.).collect();
        let mean=obs.mean(&x);
        let action:Vec<_>=mean.iter().map(|m|m+0.25*rng.gauss()).collect();
        let logp=obs.logp(&mean,&action);
        Sample{obs:x,critic_obs:y.clone(),value_old:obs.value(&y),action,mean_old:mean,logp_old:logp,
               adv:rng.unit()*2.-1.,ret:rng.unit()*0.5}
    }).collect()
}
fn advance(ac:&mut ActorCritic, samples:&[Sample],rng:&mut Lcg)->[u32;4] {
    let cfg=PpoConfig{epochs:1,minibatches:4,..PpoConfig::default()};
    let stats=ac.update(&mut samples.to_vec(),&cfg);
    for s in samples {ac.obs_norm.update(&s.obs);ac.critic_norm.update(&s.critic_obs);}
    [stats.kl.to_bits(),stats.value_loss.to_bits(),stats.surrogate.to_bits(),rng.gauss().to_bits()]
}
fn save_fixture(dir:&Path,ac:&ActorCritic,rng:&Lcg,iteration:u64,req:&Request)->std::path::PathBuf {
    let (ts,m,v)=ac.walk23_probe_state(iteration);
    let state=Extra{adaptive_lr:ac.lr,log_std_adam_m:m.try_into().unwrap(),log_std_adam_v:v.try_into().unwrap(),
        exploration_lcg:rng.0,env:EnvStreams{global_step:iteration*24,command:(0..256).map(|i|u64::MAX-i).collect(),
                                            motor_delay:(0..256).collect(),arm:(2000..2256).collect()}};
    continuation::save_for(dir,req,ac,&ts,&state,"zealot-fixed-batch-cpu-fixture").unwrap()
}
pub fn run()->serde_json::Value {
    let root=std::path::PathBuf::from(std::env::var_os("WALK_CPU_FIXTURE_DIR").expect("CPU fixture directory"));
    let req=Request{warm_start_lr:None,mode:"fresh".into(),seed:231129,horizon:3,updates:3,source:None,source_sha256:None};
    let mut rng=Lcg::new(231129);
    let mut ac=ActorCritic::new(&[79,256,256,128,12],&[90,512,256,128,1],0.25,0.001,&mut rng);
    let samples=(0..3).map(|i|batch(&ac,12,0x6542+i)).collect::<Vec<_>>();
    advance(&mut ac,&samples[0],&mut rng);
    let boundary=save_fixture(&root.join("continuous"),&ac,&rng,1,&req);
    assert!(continuation::load(&boundary).is_err());
    let fixture_load=|p:&Path|continuation::load_for(p,"zealot-fixed-batch-cpu-fixture");
    let loaded=fixture_load(&boundary).unwrap();
    let mut restored=loaded.policy;
    restored.walk23_probe_restore(&loaded.optimizer,&loaded.extra.log_std_adam_m,&loaded.extra.log_std_adam_v);
    let mut next_rng=Lcg(loaded.extra.exploration_lcg);
    assert_eq!(loaded.extra.env.command[0],u64::MAX);
    let mut results=vec![];
    for s in &samples[1..] {
        let expected=advance(&mut ac,s,&mut rng);
        let actual=advance(&mut restored,s,&mut next_rng);
        assert_eq!(expected,actual);
        results.push(actual);
    }
    let end=save_fixture(&root.join("continuous"),&ac,&rng,3,&req);
    let restart=save_fixture(&root.join("restart"),&restored,&next_rng,3,&req);
    let a=fixture_load(&end).unwrap();
    let b=fixture_load(&restart).unwrap();
    assert_eq!(a.manifest.files,b.manifest.files);
    // Exercise the actual native loader against one corrupt byte and one missing required field.
    let fixture=root.join("damaged");fs::create_dir(&fixture).unwrap();
    for entry in fs::read_dir(&end).unwrap() {
        let p=entry.unwrap().path();fs::copy(&p,fixture.join(p.file_name().unwrap())).unwrap();
    }
    let path=fixture.join("optimizer.safetensors");
    let mut corrupt=fs::read(&path).unwrap();corrupt[128]^=1;fs::write(&path,corrupt).unwrap();
    assert!(fixture_load(&fixture).is_err());
    fs::copy(end.join("optimizer.safetensors"),&path).unwrap();
    let path=fixture.join("manifest.json");
    let mut doc:serde_json::Value=serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    doc.as_object_mut().unwrap().remove("schedule_horizon");fs::write(path,doc.to_string()).unwrap();
    assert!(fixture_load(&fixture).is_err());
    serde_json::json!({"backend":"zealot_rl::ActorCritic::update on fixed CPU batches","gpu_created":false,
        "batches":3,"minibatches_per_update":4,"normalizer_count":ac.obs_norm.state().2,
        "optimizer_steps":a.optimizer.gstep,"next_update_loss_and_rng_bits":results,
        "identical_final_files":a.manifest.files,"corrupt_tensor_rejected":true,"missing_field_rejected":true,"fixture_rejected_for_gpu_resume":true})
}

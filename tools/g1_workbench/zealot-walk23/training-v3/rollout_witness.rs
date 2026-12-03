//! Full learner inputs retained only for an explicitly requested short qualification.
use serde_json::{json, Value};
use sha2::{Digest,Sha256};
use std::{fs, io::Write, path::{Path,PathBuf}};
use zealot_rl::{ActorCritic,ppo::Sample,trainstate::TrainState};
use super::continuation::{Extra,Request};

fn write_new(path:&Path, bytes:&[u8]) {
    fs::OpenOptions::new().create_new(true).write(true).open(path).unwrap().write_all(bytes).unwrap();
}
fn put(dir:&Path, name:&str, bytes:Vec<u8>, dtype:&str, shape:&[usize]) -> Value {
    assert_eq!(bytes.len(),shape.iter().product::<usize>() * if dtype=="<f4" {4} else {1});
    let hash=format!("{:x}",Sha256::digest(&bytes));
    write_new(&dir.join(format!("{name}.bin")),&bytes);
    json!({"shape":shape,"dtype":dtype,"sha256":hash})
}
fn floats(dir:&Path, name:&str, values:impl Iterator<Item=f32>, shape:&[usize]) -> Value {
    let bytes=values.flat_map(|value|{
        assert!(value.is_finite(),"nonfinite {name} capture");
        value.to_le_bytes()
    }).collect();
    put(dir,name,bytes,"<f4",shape)
}
pub fn input(dir:&Path, ac:&ActorCritic, ts:&TrainState, extra:&Extra, request:&Request, gc:&[Vec<f32>], gcc:&[Vec<f32>]) {
    fs::create_dir(dir).unwrap();
    super::checkpoint_contract::save_walk_checkpoint(ac,dir.join("policy.safetensors").to_str().unwrap()).unwrap();
    ts.save(dir.join("optimizer.safetensors").to_str().unwrap()).unwrap();
    write_new(&dir.join("continuation.json"), &serde_json::to_vec(extra).unwrap());
    let observations=floats(dir,"reset_obs",gc.iter().flatten().copied(),&[gc.len(),79]);
    let privileged=floats(dir,"reset_critic",gcc.iter().flatten().copied(),&[gcc.len(),90]);
    write_new(&dir.join("input.json"),&serde_json::to_vec_pretty(&json!({
        "recipe_sha256":env!("WALK23_TRAIN_RECIPE_SHA256"),"task_identity":env!("WALK23_TASK_IDENTITY"),
        "source_sha256":request.source_sha256,"seed":request.seed,"mode":request.mode,"schedule_horizon":request.horizon,
        "completed_updates":ts.iter_done,"optimizer_step":ts.gstep,"reset_obs":observations,"reset_critic":privileged
    })).unwrap());
    if let Some(root)=reference() {
        let other=root.join("diagnostics").join(dir.file_name().unwrap());
        for file in ["policy.safetensors","optimizer.safetensors","continuation.json","reset_obs.bin","reset_critic.bin"] {
            let a=Sha256::digest(fs::read(dir.join(file)).unwrap());
            let b=Sha256::digest(fs::read(other.join(file)).unwrap());
            assert_eq!(a,b,"restart update input differs in {file}");
        }
    }
}
fn reference()->Option<PathBuf> {std::env::var_os("WALK23_COMPARE_REFERENCE").map(PathBuf::from)}
pub fn verify_archive(archive:&Path){
    if let Some(reference)=reference() {
        let completed=archive.file_name().unwrap();
        let read=|dir:&Path| ->Value {serde_json::from_slice(&fs::read(dir.join("manifest.json")).unwrap()).unwrap()};
        assert_eq!(read(archive)["files"],read(&reference.join("archives").join(completed))["files"],
                   "restart archive differs at {completed:?}");
    }
}
pub fn emit(root:&Path, completed:usize, batch:&[Sample], raw_gae:&[f32], rewards:&[Vec<f32>], dones:&[Vec<bool>], bootstrap:&[f32]) {
    let name=format!("update-{completed:06}");
    let dir=root.join("diagnostics").join(&name);
    fs::create_dir(&dir).unwrap();
    let n=rewards.len();
    let t=rewards[0].len();
    assert_eq!(n*t,batch.len());
    let mut files=serde_json::Map::new();
    macro_rules! vector {($key:literal,$field:ident,$width:expr) => {
        files.insert($key.into(),floats(&dir,$key,batch.iter().flat_map(|s|s.$field.iter().copied()),&[n,t,$width]));
    }}
    macro_rules! scalar {($key:literal,$field:ident) => {
        files.insert($key.into(),floats(&dir,$key,batch.iter().map(|s|s.$field),&[n,t]));
    }}
    vector!("actor_obs",obs,79);
    vector!("critic_obs",critic_obs,90);
    vector!("actions",action,12);
    vector!("old_mean",mean_old,12);
    scalar!("old_logp",logp_old);
    scalar!("value",value_old);
    scalar!("normalized_advantage",adv);
    scalar!("returns",ret);
    files.insert("raw_gae".into(),floats(&dir,"raw_gae",raw_gae.iter().copied(),&[n,t]));
    files.insert("reward".into(),floats(&dir,"reward",rewards.iter().flatten().copied(),&[n,t]));
    files.insert("done".into(),put(&dir,"done",dones.iter().flatten().map(|d|*d as u8).collect(),"|u1",&[n,t]));
    files.insert("bootstrap".into(),floats(&dir,"bootstrap",bootstrap.iter().copied(),&[n]));
    let record=json!({"absolute_iteration":completed,"samples":batch.len(),"files":files});
    write_new(&dir.join("batch.json"),&serde_json::to_vec_pretty(&record).unwrap());
    println!("WALK23_ROLLOUT {record}");
    if let Some(reference)=reference() {
        let previous:Value=serde_json::from_slice(&fs::read(reference.join("diagnostics").join(name).join("batch.json")).unwrap()).unwrap();
        for key in ["actor_obs","critic_obs","old_mean","actions","old_logp","value","reward","done","bootstrap","raw_gae","returns","normalized_advantage"] {
            assert_eq!(record["files"][key],previous["files"][key],"restart rollout first mismatching field {key} at update {completed}");
        }
    }
}

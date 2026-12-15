//! Update-boundary state for the 23-axis learner. Every resumed lane starts a new episode.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io, path::{Path, PathBuf}};
use zealot_rl::{ActorCritic, trainstate::TrainState};

pub const RECIPE: &str = "dorobot.zealot-walk23-ppo.v3";
pub const MODES: [&str; 3] = ["fresh", "warm_start", "optimizer_resume_new_episodes"];
const FILES: [&str; 3] = ["policy.safetensors", "optimizer.safetensors", "continuation.json"];
const MAX_FILE: u64 = 16*1024*1024;

fn valid(ok:bool, message:&str) -> io::Result<()> {
    if ok { Ok(()) } else { Err(io::Error::new(io::ErrorKind::InvalidData,message)) }
}
fn sha(bytes:&[u8]) -> String { format!("{:x}",Sha256::digest(bytes)) }
fn read_file(path:&Path) -> io::Result<Vec<u8>> {
    let meta=fs::symlink_metadata(path)?;
    valid(meta.is_file() && meta.len()<=MAX_FILE,"invalid archive member type or size")?;
    fs::read(path)
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EnvStreams {
    pub global_step:u64,
    pub command:Vec<u64>,
    pub motor_delay:Vec<u64>,
    pub arm:Vec<u64>,
}
impl EnvStreams {
    pub fn verify(&self, n:usize, completed:usize) -> io::Result<()> {
        valid(self.global_step==completed as u64*24 && self.command.len()==n &&
              self.motor_delay.len()==n && self.arm.len()==n,"invalid per-lane RNGs or rollout counters")
    }
}
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Extra {
    pub adaptive_lr:f32,
    pub log_std_adam_m:[f32;12],
    pub log_std_adam_v:[f32;12],
    pub exploration_lcg:u64,
    pub env: EnvStreams,
}
impl Extra {
    fn verify(&self,n:usize,completed:usize) -> io::Result<()> {
        valid(self.adaptive_lr.is_finite() && self.adaptive_lr>0.0 &&
              self.log_std_adam_m.iter().all(|x|x.is_finite()) &&
              self.log_std_adam_v.iter().all(|x|x.is_finite() && *x>=0.0),"invalid learner scalars")?;
        self.env.verify(n,completed)
    }
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema:String,
    pub recipe:String,
    pub recipe_sha256:String,
    pub task_identity:String,
    pub contracts:BTreeMap<String,String>,
    pub seed:u32,
    pub completed_updates:usize,
    pub optimizer_step:u64,
    pub schedule_horizon:usize,
    pub run_mode:String,
    pub optimizer_backend:String,
    pub source_sha256:Option<String>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub warm_start_lr:Option<f64>,
    pub new_episodes_on_restore:bool,
    pub files:BTreeMap<String,String>,
}
fn contracts() -> BTreeMap<String,String> { serde_json::from_str(env!("WALK23_CONTRACTS_JSON")).unwrap() }
impl Manifest {
    fn verify(&self, backend:&str) -> io::Result<()> {
        let prior=self.recipe_sha256==env!("WALK23_PRIOR_RECIPE_SHA256");
        let valid_lr=if !prior && self.run_mode=="warm_start" {self.warm_start_lr.is_some_and(|r|(1e-5..=1e-2).contains(&r))} else {self.warm_start_lr.is_none()};
        valid(valid_lr && self.schema=="dorobot.zealot-walk23-archive.v1" && self.recipe==RECIPE &&
              (prior || self.recipe_sha256==env!("WALK23_TRAIN_RECIPE_SHA256")) &&
              self.task_identity==env!("WALK23_TASK_IDENTITY") && self.contracts==contracts() &&
              MODES.contains(&self.run_mode.as_str()) && self.new_episodes_on_restore && self.optimizer_backend==backend &&
              ((self.run_mode=="fresh" && self.source_sha256.is_none()) ||
               (self.run_mode!="fresh" && self.source_sha256.as_ref().is_some_and(|s|s.len()==64 && s.bytes().all(|b|b.is_ascii_hexdigit())))) &&
              (1..=500).contains(&self.schedule_horizon) && (1..=self.schedule_horizon).contains(&self.completed_updates) &&
              self.optimizer_step>=4*self.completed_updates as u64 && self.optimizer_step<=20*self.completed_updates as u64 &&
              self.optimizer_step%4==0 && self.files.len()==FILES.len() &&
              FILES.iter().all(|k|self.files.contains_key(*k)), "archive recipe, bounds or tensor members differ")
    }
}
pub fn check_network(ac:&ActorCritic)->io::Result<()> {
    valid(ac.actor.dims==[79,256,256,128,12] && ac.critic.dims==[90,512,256,128,1] &&
          ac.log_std.len()==12 && ac.log_std.iter().all(|v|v.is_finite()) &&
          ac.lr.is_finite() && ac.lr>0.0,"invalid walk23 policy")?;
    for net in [&ac.actor,&ac.critic] {
        valid(net.w.iter().chain(&net.b).flatten().all(|x|x.is_finite()),"nonfinite weights")?;
    }
    for (norm,width) in [(&ac.obs_norm,79),(&ac.critic_norm,90)] {
        let (mean,m2,count)=norm.state();
        valid(mean.len()==width && m2.len()==width && count.is_finite() && count>0.0 &&
              mean.iter().all(|x|x.is_finite()) && m2.iter().all(|x|x.is_finite() && *x>=0.0),
              "invalid Welford normalization")?;
    }
    Ok(())
}
fn check_optimizer(ts:&TrainState, ac:&ActorCritic, manifest:&Manifest)->io::Result<()> {
    valid(ts.matches(&ac.actor.dims,&ac.critic.dims) && ts.gstep==manifest.optimizer_step &&
          ts.iter_done==manifest.completed_updates as u64 && ts.rew_ema.is_finite() && ts.best_ema.is_finite() &&
          ts.terrain.is_empty(),"optimizer shape/counter/curriculum mismatch")?;
    for net in [&ts.actor,&ts.critic] {
        valid(net.mw.iter().chain(&net.mb).flatten().all(|x|x.is_finite()) &&
              net.vw.iter().chain(&net.vb).flatten().all(|x|x.is_finite() && *x>=0.0),"invalid native Adam moments")?;
    }
    Ok(())
}

pub struct Loaded { pub manifest:Manifest, pub policy:ActorCritic, pub optimizer:TrainState, pub extra:Extra }
pub fn load(dir:&Path)->io::Result<Loaded> {
    load_for(dir,"zealot-native-gpu-ppo")
}
pub(super) fn load_for(dir:&Path,backend:&str)->io::Result<Loaded> {
    valid(dir.is_dir(),"optimizer resume requires a v3 committed archive; policies support warm_start")?;
    let mut entries=fs::read_dir(dir)?.collect::<Result<Vec<_>,_>>()?;
    valid(entries.len()==4 && entries.iter_mut().all(|e|e.file_type().is_ok_and(|k|k.is_file())),
          "archive must contain exactly four ordinary files")?;
    let header=read_file(&dir.join("manifest.json"))?;
    let fields:serde_json::Value=serde_json::from_slice(&header)?;
    valid(fields.get("source_sha256").is_some(),"missing source identity field")?;
    let m:Manifest=serde_json::from_slice(&header)?;
    valid(fields.get("warm_start_lr").is_some()==m.warm_start_lr.is_some(),"invalid optional warm-start rate field")?;
    m.verify(backend)?;
    let mut contents=Vec::new();
    for name in FILES {
        let bytes=read_file(&dir.join(name))?;
        valid(sha(&bytes)==m.files[name],"archive member SHA-256 mismatch")?;
        contents.push(bytes);
    }
    let ac=super::checkpoint_contract::load_walk_bytes(&contents[0])?;
    check_network(&ac)?;
    let ts=TrainState::from_bytes(&contents[1])?;
    check_optimizer(&ts,&ac,&m)?;
    let extra:Extra=serde_json::from_slice(&contents[2])?;
    extra.verify(256,m.completed_updates)?;
    valid(ac.lr.to_bits()==extra.adaptive_lr.to_bits(),"weight and sidecar adaptive LR disagree")?;
    Ok(Loaded{manifest:m,policy:ac,optimizer:ts,extra})
}
pub struct Request {
    pub warm_start_lr:Option<f64>,
    pub mode:String, pub seed:u32, pub horizon:usize, pub updates:usize, pub source:Option<PathBuf>,
    pub source_sha256:Option<String>,
}
impl Request {
    pub fn parse(updates:usize) -> Self {
        assert_eq!(std::env::var("WALK23_TRAIN_RECIPE_SHA256").as_deref(),Ok(env!("WALK23_TRAIN_RECIPE_SHA256")));
        assert_eq!(std::env::var("WALK23_TASK_IDENTITY").as_deref(),Ok(env!("WALK23_TASK_IDENTITY")));
        let mode=std::env::var("WALK23_TRAIN_MODE").unwrap();
        let seed=std::env::var("DOROBOT_TRAIN_SEED").unwrap().parse::<u32>().unwrap();
        let horizon=std::env::var("WALK23_SCHEDULE_HORIZON").unwrap().parse::<usize>().unwrap();
        let source=std::env::var_os("WALK23_TRAIN_SOURCE").map(PathBuf::from);
        assert!(MODES.contains(&mode.as_str()) && (1..=500).contains(&horizon) && (1..=horizon).contains(&updates));
        assert_eq!(source.is_none(),mode=="fresh");
        let source_sha256=source.as_ref().map(|p| {
            let file=if mode==MODES[2] {p.join("manifest.json")} else {p.clone()};
            sha(&read_file(&file).expect("unreadable training source"))
        });
        let warm_start_lr=std::env::var_os("WALK23_WARM_START_LR").map(|s|s.into_string().unwrap().parse::<f64>().unwrap());
        assert_eq!(warm_start_lr.is_some(),mode=="warm_start");
        assert!(warm_start_lr.is_none_or(|r|(1e-5..=1e-2).contains(&r)));
        Self{mode,seed,horizon,updates,source,source_sha256,warm_start_lr}
    }
    pub fn warm_policy(&self)->io::Result<ActorCritic> {
        let bytes=read_file(self.source.as_ref().unwrap())?;
        valid(self.source_sha256.as_ref()==Some(&sha(&bytes)),"warm-start policy changed before loading")?;
        super::checkpoint_contract::load_walk_bytes(&bytes)
    }
    pub fn restore(&self)->io::Result<Option<Loaded>> {
        if self.mode!=MODES[2] {return Ok(None);}
        let archive=load(self.source.as_ref().unwrap())?;
        valid(self.source_sha256.as_ref()==Some(&sha(&read_file(&self.source.as_ref().unwrap().join("manifest.json"))?)),
              "resume manifest changed before loading")?;
        valid(archive.manifest.seed==self.seed && archive.manifest.schedule_horizon==self.horizon &&
              archive.manifest.completed_updates+self.updates<=self.horizon,"resume changes seed or schedule horizon")?;
        Ok(Some(archive))
    }
}

pub fn save(dir:&Path, request:&Request, ac:&ActorCritic, ts:&TrainState, extra:&Extra)->io::Result<PathBuf> {
    save_for(dir,request,ac,ts,extra,"zealot-native-gpu-ppo")
}
pub(super) fn save_for(dir:&Path, request:&Request, ac:&ActorCritic, ts:&TrainState, extra:&Extra, backend:&str)->io::Result<PathBuf> {
    let completed=ts.iter_done as usize;
    let name=format!("update-{completed:06}");
    let destination=dir.join(&name);
    fs::create_dir_all(dir)?;
    valid(!destination.exists(),"completed archive already exists")?;
    // Same-parent staging inherits ordinary project ACLs. The rename publishes all four files together.
    let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let stage=dir.join(format!(".{name}-{}-{nonce}.partial",std::process::id()));
    fs::create_dir(&stage)?;
    let mut m=Manifest{schema:"dorobot.zealot-walk23-archive.v1".into(),recipe:RECIPE.into(),
        recipe_sha256:env!("WALK23_TRAIN_RECIPE_SHA256").into(),task_identity:env!("WALK23_TASK_IDENTITY").into(),
        contracts:contracts(),seed:request.seed,completed_updates:completed,optimizer_step:ts.gstep,
        schedule_horizon:request.horizon,run_mode:request.mode.clone(),new_episodes_on_restore:true,files:BTreeMap::new(),
        optimizer_backend:backend.into(),source_sha256:request.source_sha256.clone(),warm_start_lr:request.warm_start_lr};
    let result=(|| {
        check_network(ac)?;check_optimizer(ts,ac,&m)?;extra.verify(256,completed)?;
        valid(ac.lr.to_bits()==extra.adaptive_lr.to_bits(),"adaptive LR differs before save")?;
        super::checkpoint_contract::save_walk_checkpoint(ac,stage.join(FILES[0]).to_str().unwrap())?;
        ts.save(stage.join(FILES[1]).to_str().unwrap())?;
        fs::write(stage.join(FILES[2]),serde_json::to_vec(extra)?)?;
        for name in FILES {m.files.insert(name.into(),sha(&read_file(&stage.join(name))?));}
        m.verify(backend)?;
        fs::write(stage.join("manifest.json"),serde_json::to_vec_pretty(&m)?)?;
        for name in FILES.iter().copied().chain(["manifest.json"]) {
            fs::OpenOptions::new().write(true).open(stage.join(name))?.sync_all()?;
        }
        fs::rename(&stage,&destination)?;
        #[cfg(unix)] fs::File::open(dir)?.sync_all()?;
        Ok(destination)
    })();
    if result.is_err(){let _=fs::remove_dir_all(&stage);}
    result
}

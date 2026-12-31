use super::{
    worker::{Supervisor, WorkerCommand, WorkerEvent, WorkerPayload, WorkerRequest},
    *,
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub struct RoboticsService {
    pub state: RoboticsSnapshot,
    commands: mpsc::Sender<RoboticsIntent>,
    updates: mpsc::Receiver<RoboticsSnapshot>,
    shutdown: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pending_config: Option<RuntimeConfig>,
    activated: AtomicBool,
}
impl Default for RoboticsService {
    fn default() -> Self {
        Self::deferred(RuntimeConfig::default())
    }
}
impl RoboticsService {
    /// Existing Studio backends do not start this service until a robotics page
    /// reads its snapshot or submits an explicit request.
    fn deferred(config: RuntimeConfig) -> Self {
        let (commands, _) = mpsc::channel();
        let (_, updates) = mpsc::channel();
        Self {
            state: RoboticsSnapshot {
                data_root: config.data_root.clone(),
                status: "Loading Studio robotics resources".into(),
                ..Default::default()
            },
            commands,
            updates,
            shutdown: Arc::new(AtomicBool::new(false)),
            thread: None,
            pending_config: Some(config),
            activated: AtomicBool::new(false),
        }
    }

    pub fn request_start(&self) {
        self.activated.store(true, Ordering::Release);
    }

    fn start_if_requested(&mut self) {
        if !self.shutdown.load(Ordering::Acquire) && self.activated.load(Ordering::Acquire) {
            if let Some(config) = self.pending_config.take() {
                *self = Self::new(config);
            }
        }
    }

    pub fn new(config: RuntimeConfig) -> Self {
        let (commands, incoming) = mpsc::channel();
        let (outgoing, updates) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let state = RoboticsSnapshot {
            data_root: config.data_root.clone(),
            status: "Loading Studio robotics resources".into(),
            ..Default::default()
        };
        let initial = state.clone();
        let thread =
            std::thread::spawn(move || run_service(config, initial, incoming, outgoing, stop));
        Self {
            state,
            commands,
            updates,
            shutdown,
            thread: Some(thread),
            pending_config: None,
            activated: AtomicBool::new(true),
        }
    }
    pub fn dispatch(&mut self, intent: RoboticsIntent) {
        self.request_start();
        self.start_if_requested();
        if !self.state.data_root.is_absolute() && !matches!(intent, RoboticsIntent::Refresh) {
            self.state.status = "Choose a project workspace and configure DOROBOT_ROBOTICS_DATA_ROOT before saving or executing robotics workflows".into();
            return;
        }
        if self.commands.send(intent).is_err() {
            self.state.status = "Studio robotics service stopped".into();
        }
    }
    pub fn poll(&mut self) {
        self.start_if_requested();
        while let Ok(snapshot) = self.updates.try_recv() {
            self.state = snapshot;
        }
    }
    pub fn shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.pending_config = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.poll();
    }
}
impl Drop for RoboticsService {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
    }
}

pub(super) fn validate_meta(meta: &ResourceMeta) -> Result<(), String> {
    if meta.reference.id.is_empty() || meta.reference.version == 0 || meta.name.trim().is_empty() {
        return Err("Resource needs an ID, positive version and name".into());
    }
    if !meta
        .reference
        .id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        return Err("Resource ID contains unsupported characters".into());
    }
    Ok(())
}
fn insert<T: Serialize>(
    map: &mut BTreeMap<String, T>,
    meta: &ResourceMeta,
    value: T,
) -> Result<(), String> {
    validate_meta(meta)?;
    let key = meta.reference.key();
    if let Some(existing) = map.get(&key) {
        if serde_json::to_value(existing).map_err(|e| e.to_string())?
            == serde_json::to_value(&value).map_err(|e| e.to_string())?
        {
            return Ok(());
        }
        return Err(format!("Version {key} is immutable; create a new version"));
    }
    map.insert(key, value);
    Ok(())
}
fn conditions_valid(conditions: &SuccessConditions) -> bool {
    [
        conditions.timeout_sim_s,
        conditions.xy_tolerance_mm,
        conditions.minimum_lift_mm,
        conditions.continuous_stable_s,
        conditions.maximum_penetration_mm,
    ]
    .iter()
    .all(|x| x.is_finite() && *x > 0.0)
}

const MODEL_METADATA_LIMIT: u64 = 1024 * 1024;

fn model_metadata(path: &std::path::Path) -> Result<Option<Value>, String> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "Cannot read model metadata {}: {error}",
                path.display()
            ))
        }
    };
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > MODEL_METADATA_LIMIT {
        return Err(format!(
            "Model metadata {} must be a regular JSON file at most 1 MiB",
            path.display()
        ));
    }
    let mut bytes = Vec::new();
    file.take(MODEL_METADATA_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MODEL_METADATA_LIMIT {
        return Err(format!("Model metadata {} exceeds 1 MiB", path.display()));
    }
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Invalid model metadata {}: {e}", path.display()))?;
    if !value.is_object() {
        return Err(format!(
            "Model metadata {} must be a JSON object",
            path.display()
        ));
    }
    Ok(Some(value))
}

/// Metadata inspection runs on the service thread and never reads model weights.
/// Recognition does not establish runtime compatibility, readiness or quality.
fn imported_model_metadata(mut model: ModelRecord) -> Result<ModelRecord, String> {
    let policy_manifest = model_metadata(&model.path.join("policy-contract.json"))?;
    let smolvla_manifest = model_metadata(&model.path.join("g1-contract.json"))?;
    let manifest = model_metadata(&model.path.join("act-contract.json"))?;
    let config = model_metadata(&model.path.join("config.json"))?;
    let mut provenance = match &model.provenance {
        Value::Object(value) => value.clone(),
        Value::Null => serde_json::Map::new(),
        _ => return Err("Imported model provenance must be a JSON object".into()),
    };
    if manifest.is_none() {
        if let (Some(pm), Some(cfg)) = (&policy_manifest, &config) {
            if pm.get("schema").and_then(Value::as_str) == Some("dorobot.studio-policy.v1") {
                let provider = pm
                    .get("provider")
                    .and_then(Value::as_str)
                    .or_else(|| cfg.get("type").and_then(Value::as_str))
                    .unwrap_or("policy")
                    .to_ascii_lowercase();
                let recipe = pm.get("training_recipe");
                let chunk = recipe
                    .and_then(|r| r.get("chunk_size"))
                    .and_then(Value::as_u64)
                    .or_else(|| cfg.get("horizon").and_then(Value::as_u64))
                    .or_else(|| cfg.get("action_chunk_size").and_then(Value::as_u64))
                    .unwrap_or(1);
                let horizon = recipe
                    .and_then(|r| r.get("n_action_steps"))
                    .and_then(Value::as_u64)
                    .or_else(|| cfg.get("n_action_steps").and_then(Value::as_u64))
                    .unwrap_or(chunk);
                if let Some(step) = pm.get("training_step").and_then(Value::as_u64) {
                    model.training_step = Some(step);
                }
                let mut execution = match provenance.get("execution") {
                    Some(Value::Object(value)) => value.clone(),
                    _ => serde_json::Map::new(),
                };
                execution.insert("chunk_size".into(), Value::Number(chunk.into()));
                execution.insert("source_n_action_steps".into(), Value::Number(horizon.into()));
                provenance.insert("provider".into(), Value::String(provider));
                provenance.insert(
                    "diagnostic_only".into(),
                    Value::Bool(pm.get("diagnostic_only").and_then(Value::as_bool).unwrap_or(false)),
                );
                provenance.insert("execution".into(), Value::Object(execution));
                model.provenance = Value::Object(provenance);
                return Ok(model);
            }
        }
        if let Some(sm) = &smolvla_manifest {
            if sm.get("schema").and_then(Value::as_str) == Some("dorobot.g1-smolvla.v1") {
                let chunk = config
                    .as_ref()
                    .and_then(|c| c.get("chunk_size"))
                    .and_then(Value::as_u64)
                    .unwrap_or(10);
                let horizon = config
                    .as_ref()
                    .and_then(|c| c.get("n_action_steps"))
                    .and_then(Value::as_u64)
                    .unwrap_or(chunk);
                if let Some(step) = sm.get("training_step").and_then(Value::as_u64) {
                    model.training_step = Some(step);
                }
                let mut execution = match provenance.get("execution") {
                    Some(Value::Object(value)) => value.clone(),
                    _ => serde_json::Map::new(),
                };
                execution.insert("chunk_size".into(), Value::Number(chunk.into()));
                execution.insert("source_n_action_steps".into(), Value::Number(horizon.into()));
                provenance.insert("provider".into(), Value::String("smolvla".into()));
                provenance.insert("diagnostic_only".into(), Value::Bool(false));
                provenance.insert("execution".into(), Value::Object(execution));
                model.provenance = Value::Object(provenance);
                return Ok(model);
            }
        }
    }
    let configured_act = config
        .as_ref()
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
        == Some("act");
    if manifest.is_none() && !configured_act {
        provenance.insert("provider".into(), Value::String("unknown".into()));
        model.provenance = Value::Object(provenance);
        return Ok(model);
    }
    let manifest =
        manifest.ok_or("ACT config requires act-contract.json; model metadata is incomplete")?;
    let config = config.ok_or("ACT manifest requires config.json; model metadata is incomplete")?;
    if !configured_act
        || !matches!(
            manifest.get("schema").and_then(Value::as_str),
            Some("dorobot.studio-act.v1" | "dorobot.g1-act-baseline.v1")
        )
    {
        return Err(
            "Unsupported ACT manifest schema or config.type; metadata cannot be classified as ACT"
                .into(),
        );
    }
    let diagnostic = match manifest.get("diagnostic_only") {
        None => false,
        Some(Value::Bool(value)) => *value,
        _ => return Err("ACT diagnostic_only must be boolean".into()),
    };
    let scope = match manifest.get("sampling_scope") {
        None if !diagnostic => serde_json::json!({"kind":"unknown","episode_ids":[]}),
        Some(Value::Object(value)) => Value::Object(value.clone()),
        _ => return Err("Diagnostic ACT metadata requires a structured sampling_scope".into()),
    };
    let kind = scope
        .get("kind")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or("ACT sampling_scope.kind must be nonempty text")?;
    let episodes = scope
        .get("episode_ids")
        .and_then(Value::as_array)
        .ok_or("ACT sampling_scope.episode_ids must be a list of actual episode IDs")?;
    let mut ids = std::collections::BTreeSet::new();
    for episode in episodes {
        let id = episode
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("ACT sampling_scope episode IDs must be nonempty strings")?;
        if !ids.insert(id) {
            return Err("ACT sampling_scope episode IDs must be unique".into());
        }
    }
    if (kind == "single-training-episode-overfit" || episodes.len() == 1) && !diagnostic {
        return Err("Single-episode ACT sampling scope must retain diagnostic_only=true".into());
    }
    if (diagnostic && episodes.is_empty())
        || (kind == "single-training-episode-overfit" && episodes.len() != 1)
    {
        return Err(
            "Diagnostic ACT sampling scope must retain its actual source episode IDs".into(),
        );
    }
    let chunk = config
        .get("chunk_size")
        .and_then(Value::as_u64)
        .filter(|v| *v > 0)
        .ok_or("ACT config.chunk_size must be a positive integer")?;
    let horizon = config
        .get("n_action_steps")
        .and_then(Value::as_u64)
        .filter(|v| *v > 0 && *v <= chunk)
        .ok_or("ACT config.n_action_steps must be a positive integer within chunk_size")?;
    if let Some(step) = manifest.get("training_step") {
        model.training_step = Some(
            step.as_u64()
                .ok_or("ACT training_step must be a nonnegative integer")?,
        );
    }
    let mut execution = match provenance.get("execution") {
        Some(Value::Object(value)) => value.clone(),
        None => serde_json::Map::new(),
        _ => return Err("Imported model provenance.execution must be a JSON object".into()),
    };
    execution.insert("chunk_size".into(), chunk.into());
    execution.insert("source_n_action_steps".into(), horizon.into());
    provenance.insert("execution".into(), Value::Object(execution));
    provenance.insert("provider".into(), "act".into());
    provenance.insert("diagnostic_only".into(), diagnostic.into());
    provenance.insert("sampling_scope".into(), scope);
    model.provenance = Value::Object(provenance);
    Ok(model)
}

fn save_resource(store: &mut ResourceStore, intent: RoboticsIntent) -> Result<(), String> {
    match intent {
        RoboticsIntent::SaveDevice(value) => {
            robot_assets::validate_device(store, &value)?;
            insert(&mut store.devices, &value.meta.clone(), value)
        }
        RoboticsIntent::ConfigureRobot(request) => {
            let (device, scene) = robot_assets::configure(store, request)?;
            let mut candidate = store.clone();
            save_resource(&mut candidate, RoboticsIntent::SaveDevice(device))?;
            if let Some(scene) = scene {
                save_resource(&mut candidate, RoboticsIntent::SaveScene(scene))?;
            }
            *store = candidate;
            Ok(())
        }
        RoboticsIntent::SaveScene(value) => {
            let device = store
                .devices
                .get(&value.principal_device.key())
                .ok_or("Scene device version does not exist")?;
            require_compatible(&value.contract, &device.contract)?;
            insert(&mut store.scenes, &value.meta.clone(), value)
        }
        RoboticsIntent::SaveTask(value) => {
            let scene = store
                .scenes
                .get(&value.scene.key())
                .ok_or("Task scene version does not exist")?;
            require_compatible_for_whole_body(&value.contract, &scene.contract)?;
            if !value.call_schema.is_object() || !conditions_valid(&value.conditions) {
                return Err(
                    "Task needs an object call schema and positive finite observable thresholds"
                        .into(),
                );
            }
            let skill = SkillDefinition {
                meta: ResourceMeta {
                    reference: ResourceRef {
                        id: format!("task.{}", value.meta.reference.id),
                        version: value.meta.reference.version,
                    },
                    name: value.meta.name.clone(),
                    description: value.meta.description.clone(),
                },
                task: value.meta.reference.clone(),
                call_schema: value.call_schema.clone(),
                contract: value.contract.clone(),
            };
            // Validate both before replacing the store, preserving atomic task/skill creation.
            let mut candidate = store.clone();
            insert(&mut candidate.tasks, &value.meta.clone(), value)?;
            insert(&mut candidate.skill_definitions, &skill.meta.clone(), skill)?;
            *store = candidate;
            Ok(())
        }
        RoboticsIntent::SaveSkill(value) => {
            if store.removed_skill_ids.contains(&value.meta.reference.id) {
                return Err("Skill instance ID was removed; create a new instance ID".into());
            }
            let skill = store
                .skill_definitions
                .get(&value.definition.key())
                .ok_or("Skill definition version does not exist")?;
            let device = store
                .devices
                .get(&value.device.key())
                .ok_or("Skill device version does not exist")?;
            let task = store
                .tasks
                .get(&skill.task.key())
                .ok_or("Skill task version does not exist")?;
            let scene = store
                .scenes
                .get(&task.scene.key())
                .ok_or("Skill task scene version does not exist")?;
            if value.device != scene.principal_device {
                return Err("Skill must use its task scene's single principal device version / 能力必须绑定任务场景的唯一主机器人版本".into());
            }
            require_compatible_for_whole_body(&skill.contract, &device.contract)?;
            if let Some(model) = &value.model {
                require_compatible(
                    &skill.contract,
                    &store
                        .models
                        .get(&model.key())
                        .ok_or("Skill model version does not exist")?
                        .contract,
                )?;
            }
            let id = value.meta.reference.id.clone();
            let initial = store.skill_activation.get(&id).copied().unwrap_or_else(|| {
                store
                    .skill_instances
                    .values()
                    .filter(|skill| skill.meta.reference.id == id)
                    .max_by_key(|skill| skill.meta.reference.version)
                    .map(|skill| skill.enabled)
                    .unwrap_or(value.enabled)
            });
            insert(&mut store.skill_instances, &value.meta.clone(), value)?;
            store.skill_activation.entry(id).or_insert(initial);
            store.initialize_skill_activation();
            Ok(())
        }
        RoboticsIntent::ImportDataset(value) => {
            let task = store
                .tasks
                .get(&value.task.key())
                .ok_or("Dataset task version does not exist")?;
            require_compatible(&value.contract, &task.contract)?;
            if !value.path.is_absolute() {
                return Err("Dataset path must be absolute".into());
            }
            insert(&mut store.datasets, &value.meta.clone(), value)
        }
        RoboticsIntent::ImportModel(value) => {
            if !value.path.is_absolute() {
                return Err("Model path must be absolute".into());
            }
            let value = imported_model_metadata(value)?;
            insert(&mut store.models, &value.meta.clone(), value)
        }
        RoboticsIntent::SaveOrchestration(value) => {
            for step in &value.steps {
                if store.removed_skill_ids.contains(&step.skill.id) {
                    return Err(format!("Removed skill instance {}", step.skill.key()));
                }
                if !store.skill_instances.contains_key(&step.skill.key()) {
                    return Err(format!("Unknown skill instance {}", step.skill.key()));
                }
            }
            insert(&mut store.orchestrations, &value.meta.clone(), value)
        }
        RoboticsIntent::SaveAgent(value) => {
            for skill in &value.skills {
                if store.removed_skill_ids.contains(&skill.id) {
                    return Err(format!("Removed Agent skill instance {}", skill.key()));
                }
                if !store.skill_instances.contains_key(&skill.key()) {
                    return Err(format!("Unknown Agent skill instance {}", skill.key()));
                }
            }
            if value.provider.trim().is_empty() || value.model.trim().is_empty() {
                return Err("Agent needs a provider and model".into());
            }
            insert(&mut store.agents, &value.meta.clone(), value)
        }
        _ => Err("Expected a resource mutation".into()),
    }
}
fn set_skill_enabled(
    state: &mut RoboticsSnapshot,
    skill_id: &str,
    enabled: bool,
) -> Result<(), String> {
    if state.resources.removed_skill_ids.contains(skill_id) {
        return Err(format!("Skill instance ID {skill_id} was removed"));
    }
    if !state
        .resources
        .skill_instances
        .values()
        .any(|skill| skill.meta.reference.id == skill_id)
    {
        return Err(format!("Unknown skill instance ID {skill_id}"));
    }
    if !enabled {
        if let Some(job) = state.skill_disable_blocker(skill_id) {
            return Err(format!("Skill {skill_id} is used by job {} ({:?}); stop or cancel the job and wait for it to finish before disabling",job.id,job.phase));
        }
    }
    state.resources.initialize_skill_activation();
    state
        .resources
        .skill_activation
        .insert(skill_id.into(), enabled);
    Ok(())
}
fn delete_robot_asset(state: &mut RoboticsSnapshot, asset: &ResourceRef) -> Result<(), String> {
    let key = asset.key();
    if !state.resources.robot_assets.contains_key(&key) {
        return Err(format!("Unknown robot version {key}"));
    }
    let mut blockers = Vec::new();
    let mut dev_keys = std::collections::BTreeSet::new();
    for dev in state.resources.devices.values() {
        let refs_asset = dev
            .configuration
            .get("robot_asset")
            .and_then(|v| serde_json::from_value::<ResourceRef>(v.clone()).ok())
            .is_some_and(|r| r == *asset);
        if refs_asset {
            dev_keys.insert(dev.meta.reference.key());
            blockers.push(format!("device {}", dev.meta.reference.key()));
        }
    }
    let mut scene_keys = std::collections::BTreeSet::new();
    for sc in state.resources.scenes.values() {
        if dev_keys.contains(&sc.principal_device.key()) {
            scene_keys.insert(sc.meta.reference.key());
            blockers.push(format!("scene {}", sc.meta.reference.key()));
        }
    }
    for task in state.resources.tasks.values() {
        if scene_keys.contains(&task.scene.key()) {
            blockers.push(format!("task {}", task.meta.reference.key()));
        }
    }
    if !blockers.is_empty() {
        return Err(format!(
            "Cannot delete robot {key} (referenced by: {}). Archive it instead / 本体已被引用（{}），请改用归档",
            blockers.join(", "),
            blockers.join("、")
        ));
    }
    state.resources.robot_assets.remove(&key);
    state.resources.archived_robot_assets.remove(&key);
    Ok(())
}
fn update_robot_asset_meta(
    state: &mut RoboticsSnapshot,
    asset: &ResourceRef,
    name: String,
    profile_id: Option<String>,
) -> Result<(), String> {
    let key = asset.key();
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Robot display name cannot be empty / 本体名称不能为空".into());
    }
    let entry = state
        .resources
        .robot_assets
        .get_mut(&key)
        .ok_or_else(|| format!("Unknown robot version {key}"))?;
    let mut_asset = std::sync::Arc::make_mut(entry);
    mut_asset.meta.name = trimmed.to_string();
    mut_asset.mapped_profile_id = profile_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(())
}
fn rename_scene(
    state: &mut RoboticsSnapshot,
    scene: &ResourceRef,
    name: String,
) -> Result<(), String> {
    let key = scene.key();
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Scene display name cannot be empty / 场景名称不能为空".into());
    }
    let entry = state
        .resources
        .scenes
        .get_mut(&key)
        .ok_or_else(|| format!("Unknown scene version {key}"))?;
    entry.meta.name = trimmed.to_string();
    Ok(())
}
fn delete_scene(state: &mut RoboticsSnapshot, scene: &ResourceRef) -> Result<(), String> {
    let key = scene.key();
    if !state.resources.scenes.contains_key(&key) {
        return Err(format!("Unknown scene version {key}"));
    }
    let mut blockers = Vec::new();
    for task in state.resources.tasks.values().filter(|t| t.scene == *scene) {
        blockers.push(format!("task {}", task.meta.reference.key()));
    }
    for job in state.jobs.values().filter(|j| !j.phase.terminal()) {
        if job.request.scene.as_ref() == Some(scene) {
            blockers.push(format!("active job {}", job.id));
        }
    }
    for project in state
        .resources
        .assembly_projects
        .values()
        .filter(|p| p.scene == *scene)
    {
        blockers.push(format!("assembly project {}", project.meta.reference.key()));
    }
    if !blockers.is_empty() {
        return Err(format!(
            "Cannot delete scene {key} (referenced by: {}). Archive it instead / 场景已被引用（{}），请改用归档",
            blockers.join(", "),
            blockers.join("、")
        ));
    }
    state.resources.scenes.remove(&key);
    state.resources.archived_scenes.remove(&key);
    Ok(())
}
fn delete_task(state: &mut RoboticsSnapshot, task: &ResourceRef) -> Result<(), String> {
    let key = task.key();
    if !state.resources.tasks.contains_key(&key) {
        return Err(format!("Unknown task version {key}"));
    }
    let mut blockers = Vec::new();
    for ds in state
        .resources
        .datasets
        .values()
        .filter(|d| d.task == *task)
    {
        blockers.push(format!("dataset {}", ds.meta.reference.key()));
    }
    let auto_skill_def_id = format!("task.{}", task.id);
    for inst in state.resources.skill_instances.values() {
        let points_to_task = state
            .resources
            .skill_definitions
            .get(&inst.definition.key())
            .is_some_and(|sd| sd.task == *task)
            || (inst.definition.id == auto_skill_def_id
                && inst.definition.version == task.version);
        if points_to_task {
            blockers.push(format!("skill {}", inst.meta.reference.key()));
        }
    }
    for model in state.resources.models.values() {
        let refs_task = model
            .provenance
            .get("task")
            .and_then(|v| serde_json::from_value::<ResourceRef>(v.clone()).ok())
            .is_some_and(|r| r == *task);
        if refs_task {
            blockers.push(format!("model {}", model.meta.reference.key()));
        }
    }
    for job in state.jobs.values().filter(|j| !j.phase.terminal()) {
        let req_refs = serde_json::to_value(&job.request)
            .ok()
            .and_then(|v| v.get("task").cloned())
            .and_then(|v| serde_json::from_value::<ResourceRef>(v).ok())
            .is_some_and(|r| r == *task);
        if req_refs {
            blockers.push(format!("active job {}", job.id));
        }
    }
    if !blockers.is_empty() {
        let bullets = blockers
            .iter()
            .map(|b| format!("• {b}"))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!(
            "Cannot delete task {key}（请改用归档或先解除以下关联资源）:\n{bullets}"
        ));
    }
    state.resources.tasks.remove(&key);
    state.resources.archived_tasks.remove(&key);
    let skill_def_key = format!("task.{}@{}", task.id, task.version);
    if !state
        .resources
        .skill_instances
        .values()
        .any(|inst| inst.definition.key() == skill_def_key)
    {
        state.resources.skill_definitions.remove(&skill_def_key);
    }
    Ok(())
}
fn remove_skill(state: &mut RoboticsSnapshot, skill_id: &str) -> Result<(), String> {
    if !state
        .resources
        .skill_instances
        .values()
        .any(|skill| skill.meta.reference.id == skill_id)
    {
        return Err(format!("Unknown skill instance ID {skill_id}"));
    }
    if state.resources.removed_skill_ids.contains(skill_id) {
        return Err(format!("Skill instance ID {skill_id} was already removed"));
    }
    let blockers = state.skill_removal_blockers(skill_id);
    if !blockers.is_empty() {
        return Err(format!("Cannot remove skill {skill_id}: {}. Stop jobs, unload all versions, disable the instance, and revise current dependencies before removal", blockers.join("; ")));
    }
    state.resources.removed_skill_ids.insert(skill_id.into());
    Ok(())
}
fn require_compatible(left: &RobotContract, right: &RobotContract) -> Result<(), String> {
    let differences = left.incompatibilities(right);
    if differences.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Incompatible contracts: {}",
            differences.join(", ")
        ))
    }
}

fn require_compatible_for_whole_body(
    left: &RobotContract,
    right: &RobotContract,
) -> Result<(), String> {
    if crate::whole_body::contracts_compatible_for_whole_body(left, right) {
        return Ok(());
    }
    require_compatible(left, right)
}

fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn enforce_whole_body_handoff(
    store: &ResourceStore,
    request: &JobRequest,
    guard: &mut crate::whole_body::CapabilityHandoffGuard,
    now_ns: u64,
) -> Result<(), String> {
    use JobOperation::*;
    if !matches!(request.operation, InvokeSkill | RunOrchestration | TestAgent) {
        return Ok(());
    }
    if crate::whole_body::is_host_estop_latched() {
        return Err(format!(
            "Host E-STOP latched ({}): confirm safety and rearm before starting motion",
            crate::whole_body::host_estop_reason()
        ));
    }
    if request.operation == InvokeSkill {
        if let Some(skill_ref) = &request.skill {
            let inst = store
                .skill_instances
                .get(&skill_ref.key())
                .ok_or("Unknown skill instance version")?;
            let def = store
                .skill_definitions
                .get(&inst.definition.key())
                .ok_or("Unknown skill definition version")?;
            let slot = crate::whole_body::CapabilitySlot::infer_from_profile_or_name(
                &def.contract.robot_profile,
                &inst.meta.name,
            );
            let samples: Vec<crate::whole_body::StillnessSample> = request
                .parameters
                .get("stillness_samples")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| format!("Invalid stillness_samples: {e}"))?
                .unwrap_or_default();
            let expected_joints = request
                .parameters
                .get("expected_joint_count")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .or_else(|| {
                    store
                        .devices
                        .get(&inst.device.key())
                        .and_then(|d| d.configuration.get("joint_names"))
                        .and_then(Value::as_array)
                        .filter(|arr| !arr.is_empty())
                        .map(Vec::len)
                });
            if request
                .parameters
                .get("require_stillness_check")
                .and_then(Value::as_bool)
                == Some(true)
            {
                crate::whole_body::check_stillness_samples_with_expected_joints(
                    &samples,
                    now_ns,
                    None,
                    expected_joints,
                )
                .map_err(|e| e.to_string())?;
            }
            guard
                .acquire_slot_with_expected_joints(slot, &samples, now_ns, expected_joints)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
/// Contract equality does not identify a scene or a particular configured robot.
/// Validate only the skills actually used by this composite operation; offline
/// definition validation without a target scene and text/stub-only flows stay valid.
fn composite_scene_bindings(store: &ResourceStore, request: &JobRequest) -> Result<(), String> {
    use JobOperation::*;
    let skills: Vec<&ResourceRef> = match request.operation {
        ValidateAgent | TestAgent => store
            .agents
            .get(
                &request
                    .agent
                    .as_ref()
                    .ok_or("Choose an Agent definition version")?
                    .key(),
            )
            .ok_or("Unknown Agent definition version")?
            .skills
            .iter()
            .collect(),
        ValidateOrchestration | RunOrchestration => store
            .orchestrations
            .get(
                &request
                    .orchestration
                    .as_ref()
                    .ok_or("Choose an orchestration version")?
                    .key(),
            )
            .ok_or("Unknown orchestration version")?
            .steps
            .iter()
            .filter(|step| !step.simulation_stub)
            .map(|step| &step.skill)
            .collect(),
        _ => return Ok(()),
    };
    if skills.is_empty() {
        return Ok(());
    }
    let target = request.scene.as_ref().or_else(|| {
        request
            .task
            .as_ref()
            .and_then(|reference| store.tasks.get(&reference.key()))
            .map(|task| &task.scene)
    });
    let Some(target) = target else {
        return if matches!(request.operation, TestAgent | RunOrchestration) {
            Err("Choose the single target scene before executing robot skills".into())
        } else {
            Ok(())
        };
    };
    let scene = store
        .scenes
        .get(&target.key())
        .ok_or("Unknown target scene version")?;
    for reference in skills {
        let instance = store
            .skill_instances
            .get(&reference.key())
            .ok_or("Unknown composite skill instance version")?;
        let definition = store
            .skill_definitions
            .get(&instance.definition.key())
            .ok_or("Unknown composite skill definition version")?;
        let task = store
            .tasks
            .get(&definition.task.key())
            .ok_or("Unknown composite skill task version")?;
        if &task.scene != target {
            return Err(format!(
                "Skill {} is bound to task scene {}; requested scene is {}",
                reference.key(),
                task.scene.key(),
                target.key()
            ));
        }
        if instance.device != scene.principal_device {
            return Err(format!(
                "Skill {} uses device {}; scene {} requires principal device {}",
                reference.key(),
                instance.device.key(),
                target.key(),
                scene.principal_device.key()
            ));
        }
        require_compatible_for_whole_body(&scene.contract, &definition.contract)?;
    }
    Ok(())
}

fn preflight(store: &ResourceStore, request: &JobRequest) -> Result<(), String> {
    use JobOperation::*;
    if let Some(task) = request
        .task
        .as_ref()
        .and_then(|r| store.tasks.get(&r.key()))
    {
        if request.scene.as_ref().is_some_and(|r| r != &task.scene) {
            return Err("Task has exactly one scene and principal robot; choose its saved scene / 任务只能使用已绑定场景和唯一机器人".into());
        }
    }
    let scene = request
        .scene
        .as_ref()
        .and_then(|r| store.scenes.get(&r.key()))
        .or_else(|| {
            request
                .task
                .as_ref()
                .and_then(|r| store.tasks.get(&r.key()))
                .and_then(|t| store.scenes.get(&t.scene.key()))
        });
    if let Some(scene) = scene {
        if request
            .robot_id
            .as_ref()
            .is_some_and(|id| id != &scene.principal_device.id)
        {
            return Err("Task/scene permits one principal robot; selected robot differs / 所选机器人与任务唯一主机器人不符".into());
        }
    }
    for reference in store.request_skill_refs(request) {
        if store.removed_skill_ids.contains(&reference.id) {
            return Err(format!("Skill instance {} was removed", reference.key()));
        }
    }
    match request.operation {
        LoadScene if request.scene.is_none() => {
            return Err("Choose a scene version before loading".into())
        }
        LoadModel | UnloadModel | TestModel | RunModel if request.model.is_none() => {
            return Err("Choose a model version".into())
        }
        Collect | TrainRl if request.task.is_none() => return Err("Choose a task version".into()),
        TrainAct | ValidateDataset | CleanDataset | PublishDataset if request.dataset.is_none() => {
            return Err("Choose a dataset version".into())
        }
        LoadSkill | UnloadSkill | InvokeSkill if request.skill.is_none() => {
            return Err("Choose a skill instance version".into())
        }
        ValidateAgent | TestAgent if request.agent.is_none() => {
            return Err("Choose an Agent definition version".into())
        }
        ValidateOrchestration | RunOrchestration if request.orchestration.is_none() => {
            return Err("Choose an orchestration version".into())
        }
        _ => {}
    }
    let mut contracts = Vec::new();
    let mut task_contract = None;
    let mut model_contract = None;
    let mut dataset_contract = None;
    let mut skill_contract = None;
    if let Some(r) = &request.task {
        let c = &store
            .tasks
            .get(&r.key())
            .ok_or("Unknown task version")?
            .contract;
        task_contract = Some(c);
        contracts.push(c);
    }
    if let Some(r) = &request.scene {
        contracts.push(
            &store
                .scenes
                .get(&r.key())
                .ok_or("Unknown scene version")?
                .contract,
        );
    }
    if let Some(r) = &request.model {
        let c = &store
            .models
            .get(&r.key())
            .ok_or("Unknown model version")?
            .contract;
        model_contract = Some(c);
        contracts.push(c);
    }
    if let Some(r) = &request.dataset {
        let c = &store
            .datasets
            .get(&r.key())
            .ok_or("Unknown dataset version")?
            .contract;
        dataset_contract = Some(c);
        contracts.push(c);
    }
    if let Some(r) = &request.skill {
        let skill = store
            .skill_instances
            .get(&r.key())
            .ok_or("Unknown skill instance version")?;
        if request.operation != JobOperation::UnloadSkill && !store.skill_is_enabled(r) {
            return Err("Skill instance is disabled".into());
        }
        let c = &store
            .skill_definitions
            .get(&skill.definition.key())
            .ok_or("Unknown skill definition version")?
            .contract;
        skill_contract = Some(c);
        contracts.push(c);
    }
    if let Some(r) = &request.orchestration {
        let orchestration = store
            .orchestrations
            .get(&r.key())
            .ok_or("Unknown orchestration version")?;
        for step in &orchestration.steps {
            if step.simulation_stub {
                continue;
            }
            let skill = store
                .skill_instances
                .get(&step.skill.key())
                .ok_or("Unknown orchestration skill")?;
            if !store.skill_is_enabled(&step.skill) {
                return Err("Orchestration contains a disabled skill".into());
            }
            contracts.push(
                &store
                    .skill_definitions
                    .get(&skill.definition.key())
                    .ok_or("Unknown orchestration skill definition")?
                    .contract,
            );
        }
    }
    if let Some(r) = &request.agent {
        if !store.agents.contains_key(&r.key()) {
            return Err("Unknown Agent definition version".into());
        }
    }
    composite_scene_bindings(store, request)?;
    if request.operation != UnloadSkill {
        for reference in store.request_skill_refs(request) {
            if !store.skill_is_enabled(&reference) {
                return Err(format!("Skill instance {} is disabled", reference.key()));
            }
        }
    }
    if let (Some(d), Some(t)) = (dataset_contract, task_contract) {
        require_compatible(d, t)?;
    }
    if let (Some(m), Some(t)) = (model_contract, task_contract) {
        require_compatible(m, t)?;
    }
    if let (Some(m), Some(s)) = (model_contract, skill_contract) {
        require_compatible(m, s)?;
    }
    let allow_whole_body_composition = matches!(
        request.operation,
        LoadScene
            | LoadSkill
            | UnloadSkill
            | InvokeSkill
            | ValidateAgent
            | TestAgent
            | ValidateOrchestration
            | RunOrchestration
            | TrainRl
    );
    if let Some(first) = contracts.first() {
        for contract in contracts.iter().skip(1) {
            if allow_whole_body_composition {
                require_compatible_for_whole_body(first, contract)?;
            } else {
                require_compatible(first, contract)?;
            }
        }
    }
    if contracts
        .iter()
        .any(|c| c.robot_profile.starts_with("imported:"))
    {
        return Err("Imported robot is available for description/preview only; physics, capture and training adapters are not qualified / 导入本体仅可查看和预览，尚未完成仿真、采集和训练适配".into());
    }
    validate_execution_target(request)?;
    Ok(())
}

pub fn validate_execution_target(request: &JobRequest) -> Result<(), String> {
    if let Some(raw_target) = request.parameters.get("execution_target") {
        let target: PolicyExecutionTarget = serde_json::from_value(raw_target.clone())
            .map_err(|e| format!("E_EXEC_TARGET_INVALID: {e}"))?;
        target.validate_gate_c()?;
    } else if request
        .parameters
        .get("real_hardware")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Err("E_EXEC_TARGET_REQUIRED: Real hardware execution requires an explicit ArpLiveRobot target with C3 sign-off and active ARP lease".into());
    }
    Ok(())
}

/// Frozen rule document shared by validation and execution; unrelated library edits do not invalidate it.
pub fn validation_context(
    store: &ResourceStore,
    kind: ValidationKind,
    subject: &ResourceRef,
) -> Result<ValidationContext, String> {
    use sha2::{Digest, Sha256};
    let (definition, refs) = match kind {
        ValidationKind::Agent => {
            let agent = store
                .agents
                .get(&subject.key())
                .ok_or("Unknown Agent version")?;
            (
                serde_json::to_value(agent).map_err(|e| e.to_string())?,
                agent.skills.clone(),
            )
        }
        ValidationKind::Orchestration => {
            let sequence = store
                .orchestrations
                .get(&subject.key())
                .ok_or("Unknown orchestration version")?;
            (
                serde_json::to_value(sequence).map_err(|e| e.to_string())?,
                sequence.steps.iter().map(|s| s.skill.clone()).collect(),
            )
        }
    };
    let mut dependencies = BTreeMap::new();
    for reference in refs {
        let instance = store
            .skill_instances
            .get(&reference.key())
            .ok_or("Unknown skill instance version")?;
        let skill = store
            .skill_definitions
            .get(&instance.definition.key())
            .ok_or("Unknown skill definition version")?;
        let device = store
            .devices
            .get(&instance.device.key())
            .ok_or("Unknown device version")?;
        let task = store
            .tasks
            .get(&skill.task.key())
            .ok_or("Unknown task version")?;
        let scene = store
            .scenes
            .get(&task.scene.key())
            .ok_or("Unknown scene version")?;
        let model = instance
            .model
            .as_ref()
            .map(|r| store.models.get(&r.key()).ok_or("Unknown model version"))
            .transpose()?;
        dependencies.insert(reference.key(), serde_json::json!({"instance":instance,"definition":skill,"device":device,"task":task,"scene":scene,"model":model}));
    }
    let document = serde_json::json!({"protocol_version":PROTOCOL_VERSION,"kind":kind,"subject":definition,"dependencies":dependencies});
    let fingerprint = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&document).map_err(|e| e.to_string())?)
    );
    Ok(ValidationContext {
        kind,
        subject: subject.clone(),
        fingerprint,
        document,
    })
}
fn request_validation(
    store: &ResourceStore,
    request: &JobRequest,
) -> Result<Option<ValidationContext>, String> {
    match request.operation {
        JobOperation::ValidateAgent | JobOperation::TestAgent => validation_context(
            store,
            ValidationKind::Agent,
            request.agent.as_ref().ok_or("Choose an Agent version")?,
        )
        .map(Some),
        JobOperation::ValidateOrchestration | JobOperation::RunOrchestration => validation_context(
            store,
            ValidationKind::Orchestration,
            request
                .orchestration
                .as_ref()
                .ok_or("Choose an orchestration version")?,
        )
        .map(Some),
        _ => Ok(None),
    }
}
fn require_validation(
    state: &RoboticsSnapshot,
    request: &JobRequest,
) -> Result<Option<ValidationContext>, String> {
    if matches!(
        request.operation,
        JobOperation::ValidateOrchestration | JobOperation::RunOrchestration
    ) {
        let sequence = request
            .orchestration
            .as_ref()
            .and_then(|r| state.resources.orchestrations.get(&r.key()))
            .ok_or("Choose an orchestration version")?;
        let mut supplied = request.parameters.as_object().cloned().unwrap_or_default();
        supplied.remove("validation_id");
        let frozen = sequence.parameters.as_object().cloned().unwrap_or_default();
        if supplied != frozen {
            return Err(
                "Orchestration bindings, retry and timeout must match the saved frozen version"
                    .into(),
            );
        }
    }
    let context = request_validation(&state.resources, request)?;
    if matches!(
        request.operation,
        JobOperation::TestAgent | JobOperation::RunOrchestration
    ) {
        let id = request
            .parameters
            .get("validation_id")
            .and_then(Value::as_str)
            .ok_or("Validate this frozen configuration before execution")?;
        let receipt = state
            .validations
            .get(id)
            .ok_or("Validation receipt does not exist")?;
        let frozen = context.as_ref().ok_or("Validation subject missing")?;
        if !receipt.valid
            || receipt.kind != frozen.kind
            || receipt.subject != frozen.subject
            || receipt.subject_fingerprint != frozen.fingerprint
        {
            return Err(
                "Validation is invalid or belongs to a different frozen configuration".into(),
            );
        }
    }
    Ok(context)
}

fn execution_ready(state: &RoboticsSnapshot, request: &JobRequest) -> Result<(), String> {
    use JobOperation::*;
    if let Some(owner) = state.controller_owners.values().find(|owner| {
        state
            .jobs
            .get(*owner)
            .is_some_and(|job| job.evidence["stop_confirmed"] == false)
    }) {
        return Err(format!("Owner stop remains unconfirmed for {owner}; restart the Studio runtime after confirming the prior controller has stopped"));
    }
    if request.operation != UnloadSkill {
        for reference in state.resources.request_skill_refs(request) {
            if !state.resources.skill_is_enabled(&reference) {
                return Err(format!("Skill instance {} is disabled", reference.key()));
            }
        }
    }
    let offline_native_op = request.operation == NativeOperation
        && matches!(
            request.parameters.get("operation").and_then(Value::as_str),
            Some("calibrate_physics" | "export_edge_onnx")
        );
    if !offline_native_op
        && matches!(
            request.operation,
            Collect
                | LoadSkill
                | InvokeSkill
                | RunModel
                | TestAgent
                | RunOrchestration
                | NativeOperation
        )
    {
        let loaded = state
            .loaded_scene
            .as_ref()
            .ok_or("Load a compatible scene before execution")?;
        let required_scene = request.scene.as_ref().or_else(|| {
            request
                .task
                .as_ref()
                .and_then(|r| state.resources.tasks.get(&r.key()).map(|t| &t.scene))
        });
        if required_scene.is_some_and(|scene| scene != loaded) {
            return Err("The selected scene version is not loaded".into());
        }
        let resident = state
            .resources
            .scenes
            .get(&loaded.key())
            .ok_or("Loaded scene metadata is missing")?;
        if let Some(skill) = request
            .skill
            .as_ref()
            .and_then(|r| state.resources.skill_instances.get(&r.key()))
        {
            let definition = state
                .resources
                .skill_definitions
                .get(&skill.definition.key())
                .ok_or("Skill definition missing")?;
            require_compatible_for_whole_body(&resident.contract, &definition.contract)?;
            let task = state
                .resources
                .tasks
                .get(&definition.task.key())
                .ok_or("Skill task missing")?;
            if &task.scene != loaded {
                return Err("The skill's frozen task scene is not loaded".into());
            }
            if request.operation == LoadSkill
                && skill
                    .model
                    .as_ref()
                    .is_some_and(|model| !state.loaded_models.contains(model))
            {
                let is_slotted_or_builtin_sample = skill
                    .arguments
                    .get("builtin_sample")
                    .and_then(Value::as_bool)
                    == Some(true)
                    || skill
                        .arguments
                        .get("capability_slot")
                        .and_then(Value::as_str)
                        .is_some()
                    || skill.model.as_ref().is_some_and(|m| {
                        state
                            .resources
                            .models
                            .get(&m.key())
                            .and_then(|rec| rec.provenance.get("builtin_sample"))
                            .and_then(Value::as_bool)
                            == Some(true)
                    });
                if !is_slotted_or_builtin_sample {
                    return Err(
                        "Load the skill's selected model before loading the skill instance".into(),
                    );
                }
            }
        }
    }
    if request.operation == RunModel
        && request
            .model
            .as_ref()
            .is_none_or(|model| !state.loaded_models.contains(model))
    {
        return Err("Load the selected model before running it".into());
    }
    let mut required_skills = Vec::new();
    if request.operation == InvokeSkill {
        if let Some(skill) = &request.skill {
            required_skills.push(skill);
        }
    }
    if request.operation == TestAgent {
        if let Some(agent) = request
            .agent
            .as_ref()
            .and_then(|r| state.resources.agents.get(&r.key()))
        {
            required_skills.extend(agent.skills.iter());
        }
    }
    if request.operation == RunOrchestration {
        if let Some(sequence) = request
            .orchestration
            .as_ref()
            .and_then(|r| state.resources.orchestrations.get(&r.key()))
        {
            required_skills.extend(
                sequence
                    .steps
                    .iter()
                    .filter(|step| !step.simulation_stub)
                    .map(|step| &step.skill),
            );
        }
    }
    for skill in required_skills {
        if !state.loaded_skills.contains_key(&skill.key()) {
            return Err(format!(
                "Load skill instance {} before execution",
                skill.key()
            ));
        }
    }
    Ok(())
}

fn controller_keys(store: &ResourceStore, request: &JobRequest) -> Vec<String> {
    if matches!(
        request.operation,
        JobOperation::ValidateDataset
            | JobOperation::CleanDataset
            | JobOperation::PublishDataset
            | JobOperation::LoadModel
            | JobOperation::UnloadModel
            | JobOperation::TrainAct
            | JobOperation::ValidateAgent
            | JobOperation::ValidateOrchestration
    ) {
        return Vec::new();
    }
    let mut owners = std::collections::BTreeSet::new();
    if let Some(skill) = request
        .skill
        .as_ref()
        .and_then(|r| store.skill_instances.get(&r.key()))
    {
        owners.insert(skill.device.id.clone());
    }
    let scene = request.scene.as_ref().or_else(|| {
        request
            .task
            .as_ref()
            .and_then(|r| store.tasks.get(&r.key()).map(|t| &t.scene))
    });
    if let Some(scene) = scene.and_then(|r| store.scenes.get(&r.key())) {
        owners.insert(scene.principal_device.id.clone());
    }
    let mut skills = Vec::new();
    if let Some(sequence) = request
        .orchestration
        .as_ref()
        .and_then(|r| store.orchestrations.get(&r.key()))
    {
        skills.extend(sequence.steps.iter().map(|step| &step.skill));
    }
    if let Some(agent) = request
        .agent
        .as_ref()
        .and_then(|r| store.agents.get(&r.key()))
    {
        skills.extend(agent.skills.iter());
    }
    for reference in skills {
        if let Some(skill) = store.skill_instances.get(&reference.key()) {
            owners.insert(skill.device.id.clone());
        }
    }
    // A UI supplied alias cannot bypass ownership of an already identified resource.
    if owners.is_empty() {
        if let Some(id) = &request.robot_id {
            owners.insert(id.clone());
        }
    }
    owners.into_iter().collect()
}

fn persist(config: &RuntimeConfig, state: &RoboticsSnapshot) -> Result<(), String> {
    if !config.data_root.is_absolute() {
        return Err("A project workspace with an absolute robotics data root is required".into());
    }
    std::fs::create_dir_all(&config.data_root).map_err(|e| e.to_string())?;
    let temporary = config.data_root.join("state.pending.json");
    let final_path = config.data_root.join("state.json");
    std::fs::write(
        &temporary,
        serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    std::fs::rename(temporary, final_path).map_err(|e| e.to_string())
}
fn apply_event(state: &mut RoboticsSnapshot, event: WorkerEvent) -> Result<(), String> {
    if event.protocol_version != PROTOCOL_VERSION {
        return Err("Unsupported worker protocol".into());
    }
    let Some(job) = state.jobs.get_mut(&event.job_id) else {
        return Ok(());
    };
    if job.generation != event.generation {
        return Ok(());
    }
    if let WorkerPayload::ControlRejected { message } = &event.payload {
        // A rejected control reports its own request ID. It says nothing about
        // the original execution, which may still own a live robot or learner.
        state.status = format!("Control {} rejected: {message}", event.request_id);
        return Ok(());
    }
    if matches!(
        event.payload,
        WorkerPayload::Completed { .. }
            | WorkerPayload::Failed { .. }
            | WorkerPayload::Cancelled { .. }
    ) && event.request_id != job.id
    {
        return Err("Terminal worker event does not match the original execution request".into());
    }
    let session_update = matches!(
        event.payload,
        WorkerPayload::Frame { .. }
            | WorkerPayload::SceneLoaded { .. }
            | WorkerPayload::ModelLoaded { .. }
            | WorkerPayload::SkillLoaded { .. }
            | WorkerPayload::SkillUnloaded { .. }
            | WorkerPayload::Unloaded { .. }
    );
    if job.phase.terminal() && !session_update {
        return Ok(());
    }
    match event.payload {
        WorkerPayload::Started { message } => {
            job.phase = JobPhase::Running;
            job.message = message;
        }
        WorkerPayload::Progress { progress, message } => {
            job.progress = progress
                .filter(|p| p.is_finite())
                .map(|p| p.clamp(0.0, 1.0));
            job.message = message;
        }
        WorkerPayload::ControlRejected { .. } => unreachable!("handled before job state changes"),
        WorkerPayload::Frame { frame } => {
            if frame.job_id == job.id
                && frame.generation == job.generation
                && frame.generation >= state.scene_generation
            {
                state.scene_generation = frame.generation;
                state.latest_frame = Some(frame);
            }
        }
        WorkerPayload::Model { model } => {
            insert(&mut state.resources.models, &model.meta.clone(), model)?
        }
        WorkerPayload::Dataset { dataset } => insert(
            &mut state.resources.datasets,
            &dataset.meta.clone(),
            dataset,
        )?,
        WorkerPayload::SceneLoaded { scene } => {
            if job.generation >= state.scene_generation
                && state.resources.scenes.contains_key(&scene.key())
            {
                state.scene_generation = job.generation;
                state.loaded_skills.clear();
                state.loaded_scene = Some(scene);
            }
        }
        WorkerPayload::ModelLoaded { model } => {
            if state.resources.models.contains_key(&model.key())
                && accept_resource_event(
                    &mut state.resource_generations,
                    "model",
                    &model,
                    job.generation,
                )
                && !state.loaded_models.contains(&model)
            {
                state.loaded_models.push(model);
            }
        }
        WorkerPayload::SkillLoaded { skill, model } => {
            if state.resources.skill_instances.contains_key(&skill.key())
                && accept_resource_event(
                    &mut state.resource_generations,
                    "skill",
                    &skill,
                    job.generation,
                )
            {
                state.loaded_skills.insert(
                    skill.key(),
                    LoadedSkill {
                        skill,
                        model,
                        generation: job.generation,
                        job_id: job.id.clone(),
                    },
                );
            }
        }
        WorkerPayload::SkillUnloaded { skill } => {
            if accept_resource_event(
                &mut state.resource_generations,
                "skill",
                &skill,
                job.generation,
            ) {
                state.loaded_skills.remove(&skill.key());
            }
        }
        WorkerPayload::Validated { receipt } => {
            let expected = request_validation(&state.resources, &job.request)?
                .ok_or("Unexpected validation receipt")?;
            if receipt.subject != expected.subject
                || receipt.kind != expected.kind
                || receipt.subject_fingerprint != expected.fingerprint
            {
                return Err("Worker validation receipt does not match frozen request".into());
            }
            state.validations.insert(receipt.id.clone(), receipt);
        }
        WorkerPayload::Unloaded { scene, model } => {
            if scene && job.generation >= state.scene_generation {
                state.loaded_scene = None;
                state.latest_frame = None;
                state.loaded_skills.clear();
            }
            if let Some(model) = model {
                if accept_resource_event(
                    &mut state.resource_generations,
                    "model",
                    &model,
                    job.generation,
                ) {
                    state.loaded_models.retain(|r| r != &model);
                    state
                        .loaded_skills
                        .retain(|_, skill| skill.model.as_ref() != Some(&model));
                }
            }
        }
        WorkerPayload::Completed {
            success,
            evidence,
            message,
        } => {
            job.phase = JobPhase::Completed;
            job.success = success;
            job.evidence = evidence;
            job.message = message;
        }
        WorkerPayload::Failed { message, evidence } => {
            job.phase = JobPhase::Failed;
            job.message = message;
            job.success = None;
            job.evidence = evidence;
        }
        WorkerPayload::Cancelled { message, evidence } => {
            job.phase = JobPhase::Cancelled;
            job.message = message;
            job.success = None;
            job.evidence = evidence;
        }
    }
    if job.phase.terminal()
        && job.evidence.get("stop_confirmed").and_then(Value::as_bool) == Some(false)
    {
        job.message.push_str(
            "; Owner stop remains unconfirmed; restart the Studio runtime before another operation",
        );
    } else if job.phase.terminal() {
        state
            .controller_owners
            .retain(|_, owner| owner != &event.job_id);
    }
    Ok(())
}

fn accept_resource_event(
    generations: &mut BTreeMap<String, u64>,
    kind: &str,
    reference: &ResourceRef,
    generation: u64,
) -> bool {
    let current = generations
        .entry(format!("{kind}:{}", reference.key()))
        .or_default();
    if generation < *current {
        false
    } else {
        *current = generation;
        true
    }
}

/// Idempotently seed pure-metadata (`readiness: "unloaded"`) 25-DoF G1 Dex1 defaults on a
/// brand-new empty store. Allocates zero subprocesses, ports, or network connections.
pub fn seed_default_g1_dex1_resources(store: &mut ResourceStore) -> bool {
    if store.seed_version > 0
        || !store.devices.is_empty()
        || !store.scenes.is_empty()
        || !store.tasks.is_empty()
    {
        return false;
    }
    let cameras = serde_json::json!(["head_rgb", "left_wrist_rgb", "right_wrist_rgb"]);
    let sim_contract = RobotContract {
        robot_profile: "unitree_g1_23dof_dex1".into(),
        base_mode: BaseMode::Fixed,
        action_schema: "dorobot.g1-23dof-dex1.pos25.v1".into(),
        observation_schema: "dorobot.g1-23dof-dex1.qpos25-rgb3.v1".into(),
        physics_profile: "mujoco.g1-dex1.sim.v1".into(),
        sensor_profile: "dorobot.g1-3cam-rgb.v1".into(),
    };
    let real_contract = RobotContract {
        robot_profile: "unitree_g1_23dof_dex1_real".into(),
        base_mode: BaseMode::Fixed,
        action_schema: "dorobot.g1-23dof-dex1.pos25.v1".into(),
        observation_schema: "dorobot.g1-23dof-dex1.qpos25-rgb3.v1".into(),
        physics_profile: "real.g1-dex1.arm-sdk.v1".into(),
        sensor_profile: "dorobot.g1-3cam-rgb.v1".into(),
    };
    let sim_dev_ref = ResourceRef {
        id: "g1-dex1-sim-device".into(),
        version: 1,
    };
    let real_dev_ref = ResourceRef {
        id: "g1-dex1-real-device".into(),
        version: 1,
    };
    let sim_scene_ref = ResourceRef {
        id: "g1-dex1-tabletop-sim-scene".into(),
        version: 1,
    };
    let real_scene_ref = ResourceRef {
        id: "g1-dex1-tabletop-real-scene".into(),
        version: 1,
    };
    let sample_task_ref = ResourceRef {
        id: "g1-dex1-sample-pick-task".into(),
        version: 1,
    };

    store.devices.insert(
        sim_dev_ref.key(),
        DeviceDefinition {
            meta: ResourceMeta {
                reference: sim_dev_ref.clone(),
                name: "Unitree G1 23-DoF + Dex1 (Sim)".into(),
                description: "Default simulation metadata; requires explicit launch.".into(),
            },
            contract: sim_contract.clone(),
            configuration: serde_json::json!({
                "cameras": cameras,
                "physical_device_id": "g1-sim-01"
            }),
            readiness: "unloaded".into(),
        },
    );
    store.devices.insert(
        real_dev_ref.key(),
        DeviceDefinition {
            meta: ResourceMeta {
                reference: real_dev_ref.clone(),
                name: "Unitree G1 23-DoF + Dex1 (Real)".into(),
                description: "Default hardware metadata; zero network traffic until connected."
                    .into(),
            },
            contract: real_contract.clone(),
            configuration: serde_json::json!({
                "cameras": cameras,
                "physical_device_id": "g1-01",
                "arp_ws_url": "ws://192.168.123.164:8090/ws",
                "zenoh_endpoint": "tcp/192.168.123.164:7447"
            }),
            readiness: "unloaded".into(),
        },
    );
    store.scenes.insert(
        sim_scene_ref.key(),
        SceneDefinition {
            meta: ResourceMeta {
                reference: sim_scene_ref.clone(),
                name: "G1 Dex1 桌面工作台（仿真）".into(),
                description: "Standard 25-DoF G1 Dex1 3-camera simulation tabletop scene.".into(),
            },
            principal_device: sim_dev_ref.clone(),
            contract: sim_contract.clone(),
            layout: serde_json::json!({"environment_id": "g1-dex1-tabletop", "instances": []}),
            props: serde_json::json!({
                "cameras": cameras,
                "source": "builtin_seed"
            }),
            simulator: SimulatorBackend::Mujoco,
            robot_initial_pose: RobotInitialPose::default(),
            builtin_sample: true,
        },
    );
    store.scenes.insert(
        real_scene_ref.key(),
        SceneDefinition {
            meta: ResourceMeta {
                reference: real_scene_ref.clone(),
                name: "G1 Dex1 桌面工作台（实机）".into(),
                description: "Standard 25-DoF G1 Dex1 3-camera real hardware tabletop scene."
                    .into(),
            },
            principal_device: real_dev_ref.clone(),
            contract: real_contract,
            simulator: SimulatorBackend::Mujoco,
            layout: serde_json::json!({"environment_id": "g1-dex1-tabletop", "instances": []}),
            props: serde_json::json!({
                "cameras": cameras,
                "source": "builtin_seed"
            }),
            robot_initial_pose: RobotInitialPose::default(),
            builtin_sample: true,
        },
    );
    store.tasks.insert(
        sample_task_ref.key(),
        TaskDefinition {
            meta: ResourceMeta {
                reference: sample_task_ref,
                name: "G1 Dex1 Tabletop Starter Task".into(),
                description: "G1 23-DoF + Dex1 tabletop starter task".into(),
            },
            scene: sim_scene_ref,
            contract: sim_contract,
            call_schema: serde_json::json!({"type":"object","properties":{},"additionalProperties":false}),
            conditions: SuccessConditions {
                observables: serde_json::json!({"all":[{"source":"task_observation","path":"assessment.success","operator":"eq","value":true}]}),
                ..SuccessConditions::default()
            },
            configuration: serde_json::json!({
                "dorobot_task_spec": {
                    "schema_version": "dorobot.task.spec/v2",
                    "lifecycle_state": "draft",
                    "provenance_mode": "sim",
                    "canonical_profile_id": "unitree_g1_23dof_dex1",
                    "principal_device_ref": sim_dev_ref.key(),
                    "target_episodes": 20,
                    "project": "local",
                    "dataflow_template": "g1_sim_vr_collect.yml",
                    "abnormal_ratio": 0.0,
                    "initial_state_desc": "G1 23-DoF + Dex1 tabletop starter task",
                    "reset_countdown_sec": 3,
                    "atomic_steps": [],
                    "raw_dataset_roots": [],
                    "archived": false,
                    "source": {"kind": "local"}
                }
            }),
        },
    );
    store.seed_version = 1;
    true
}

fn save_assembly_project(
    store: &mut ResourceStore,
    mut project: AssemblyProject,
) -> Result<(), String> {
    validate_meta(&project.meta)?;
    project.llm.validate_gate_c()?;
    if !store.scenes.contains_key(&project.scene.key()) {
        return Err(format!(
            "Assembly project scene version {} does not exist",
            project.scene.key()
        ));
    }
    match &project.robot {
        AssemblyRobotBinding::SimDevice { device } => {
            if !store.devices.contains_key(&device.key()) {
                return Err(format!(
                    "Assembly project device version {} does not exist",
                    device.key()
                ));
            }
        }
        AssemblyRobotBinding::PhysicalFleet {
            robot_id,
            fallback_device,
        } => {
            if robot_id.trim().is_empty() {
                return Err("Assembly project physical robot_id must not be empty".into());
            }
            if !store.devices.contains_key(&fallback_device.key()) {
                return Err(format!(
                    "Assembly project fallback device version {} does not exist",
                    fallback_device.key()
                ));
            }
        }
    }
    let mut skills: Vec<ResourceRef> = Vec::new();
    for slot_bind in &project.skill_slots {
        if !store.skill_instances.contains_key(&slot_bind.skill.key()) {
            return Err(format!(
                "Assembly project skill instance {} does not exist",
                slot_bind.skill.key()
            ));
        }
        if !skills.contains(&slot_bind.skill) {
            skills.push(slot_bind.skill.clone());
        }
    }
    for extra in &project.extra_skills {
        if !store.skill_instances.contains_key(&extra.key()) {
            return Err(format!(
                "Assembly project extra skill instance {} does not exist",
                extra.key()
            ));
        }
        if !skills.contains(extra) {
            skills.push(extra.clone());
        }
    }
    let agent_ref = project.backing_agent.clone().unwrap_or_else(|| ResourceRef {
        id: format!("agent.{}", project.meta.reference.id),
        version: project.meta.reference.version,
    });
    let api_key_env_val = project
        .llm
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| Value::String(s.to_string()))
        .unwrap_or(Value::Null);
    let agent_def = AgentDefinition {
        meta: ResourceMeta {
            reference: agent_ref.clone(),
            name: format!("{} Agent", project.meta.name),
            description: project.meta.description.clone(),
        },
        provider: project.llm.provider.clone(),
        endpoint: project.llm.base_url.clone(),
        model: project.llm.model.clone(),
        system_prompt: project.llm.system_prompt.clone(),
        skills,
        parameters: serde_json::json!({
            "allowed_safety_tier": project.llm.allowed_safety_tier,
            "maximum_tool_rounds": project.llm.maximum_tool_rounds,
            "timeout_seconds": project.llm.timeout_seconds,
            "timeout_sim_s": 30.0,
            "rules": {
                "all": [{
                    "source": "task_observation",
                    "path": "assessment.success",
                    "operator": "eq",
                    "value": true
                }]
            },
            "enable_readonly_sensors": project.sensor_bus.enable_readonly_sensors,
            "sensor_bus": project.sensor_bus,
            "assembly_project": project.meta.reference.key(),
            "api_key_env": api_key_env_val,
        }),
    };
    project.backing_agent = Some(agent_ref.clone());
    store.agents.insert(agent_ref.key(), agent_def);
    store
        .assembly_projects
        .insert(project.meta.reference.key(), project);
    Ok(())
}

fn delete_assembly_project(
    store: &mut ResourceStore,
    project: &ResourceRef,
) -> Result<(), String> {
    let key = project.key();
    if store.assembly_projects.remove(&key).is_none() {
        return Err(format!("Unknown assembly project {key}"));
    }
    store.archived_assembly_projects.remove(&key);
    Ok(())
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in bytes {
        s1 = (s1 + b as u32) % MOD_ADLER;
        s2 = (s2 + s1) % MOD_ADLER;
    }
    (s2 << 16) | s1
}

fn push_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(payload);
    let mut crc_buf = Vec::with_capacity(4 + payload.len());
    crc_buf.extend_from_slice(tag);
    crc_buf.extend_from_slice(payload);
    out.extend_from_slice(&crc32_ieee(&crc_buf).to_be_bytes());
}

fn encode_rgb_png_stored(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let stride = (width * 3) as usize;
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0); // filter type None
        let start = y * stride;
        raw.extend_from_slice(&rgb[start..start + stride]);
    }
    let mut zlib = Vec::with_capacity(raw.len() + 32);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65535);
        let bfinal = u8::from(offset + chunk_len == raw.len());
        zlib.push(bfinal);
        let len_u16 = chunk_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn render_builtin_sample_cam_png(cam_idx: usize, ep: u64, frame: usize, total: usize) -> Vec<u8> {
    let w = 96u32;
    let h = 72u32;
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    let t = frame as f32 / (total.saturating_sub(1)).max(1) as f32;
    let phase = (t * std::f32::consts::PI * 2.0).sin();
    let cube_cx = match cam_idx {
        0 => 48.0 + phase * 18.0 + (ep as f32 - 1.0) * 6.0,
        1 => 42.0 + (0.5 - t) * 26.0,
        _ => 54.0 + (t - 0.5) * 26.0,
    } as i32;
    let cube_cy = match cam_idx {
        0 => 42.0 - (t * std::f32::consts::PI).sin() * 14.0,
        1 => 38.0 - (t * std::f32::consts::PI).sin() * 10.0,
        _ => 40.0 - (t * std::f32::consts::PI).sin() * 12.0,
    } as i32;
    let (bg_top, bg_bot) = match cam_idx {
        0 => ([224u8, 232, 242], [186u8, 174, 152]),
        1 => ([218u8, 236, 228], [176u8, 168, 148]),
        _ => ([234u8, 226, 238], [182u8, 166, 152]),
    };
    let horizon = 28i32;
    let bar_w = ((frame + 1) as f32 / total.max(1) as f32 * w as f32) as u32;
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let mut px = if y < 6 {
                // Top progress bar strip marking builtin sample frame progression.
                if (x as u32) < bar_w {
                    [37u8, 87, 167]
                } else {
                    [44u8, 52, 64]
                }
            } else if y < horizon {
                bg_top
            } else {
                // Tabletop surface with subtle perspective grid.
                let grid = ((x + 12) % 16 == 0) || ((y - horizon) % 10 == 0);
                if grid {
                    [bg_bot[0].saturating_sub(24), bg_bot[1].saturating_sub(24), bg_bot[2].saturating_sub(24)]
                } else {
                    bg_bot
                }
            };
            // Target basket on right side.
            if (68..=86).contains(&x) && (36..=56).contains(&y) {
                let border = x == 68 || x == 86 || y == 36 || y == 56;
                px = if border { [46, 118, 82] } else { [92, 168, 128] };
            }
            // Moving red target cube.
            if (x - cube_cx).abs() <= 6 && (y - cube_cy).abs() <= 6 {
                px = if (y - cube_cy) < -3 { [238, 92, 92] } else { [204, 48, 52] };
            }
            // Stylized left/right gripper arms approaching the cube.
            let left_x = cube_cx - 10 + ((t * std::f32::consts::PI).sin() * 4.0) as i32;
            let right_x = cube_cx + 10 - ((t * std::f32::consts::PI).sin() * 4.0) as i32;
            if (y - cube_cy).abs() <= 2 && ((left_x - 3)..=(left_x + 2)).contains(&x) {
                px = [48, 62, 82];
            }
            if (y - cube_cy).abs() <= 2 && ((right_x - 2)..=(right_x + 3)).contains(&x) {
                px = [48, 62, 82];
            }
            let idx = ((y as u32 * w + x as u32) * 3) as usize;
            rgb[idx..idx + 3].copy_from_slice(&px);
        }
    }
    encode_rgb_png_stored(w, h, &rgb)
}

fn sha256_hex(label: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(label.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn write_builtin_sample_dataset(ds_root: &std::path::Path) -> Result<(), String> {
    use arrow_array::builder::{FixedSizeListBuilder, Float32Builder};
    use arrow_array::{Float64Array, Int64Array, RecordBatch};
    use arrow_schema::{DataType, Field, Schema};
    use parquet::arrow::ArrowWriter;

    if ds_root.join("meta/info.json").is_file() {
        return Ok(());
    }
    const DIM: i32 = 25;
    const EPISODES: u64 = 3;
    const FRAMES_PER_EP: usize = 45;
    const FPS: f64 = 30.0;
    const JOINT_NAMES: [&str; 25] = [
        "left_hip_pitch", "left_hip_roll", "left_hip_yaw", "left_knee", "left_ankle_pitch", "left_ankle_roll",
        "right_hip_pitch", "right_hip_roll", "right_hip_yaw", "right_knee", "right_ankle_pitch", "right_ankle_roll",
        "waist_yaw",
        "left_shoulder_pitch", "left_shoulder_roll", "left_shoulder_yaw", "left_elbow", "left_wrist_roll",
        "right_shoulder_pitch", "right_shoulder_roll", "right_shoulder_yaw", "right_elbow", "right_wrist_roll",
        "left_dex1_gripper", "right_dex1_gripper",
    ];
    const CAMS: [&str; 3] = [
        "observation.images.head_rgb",
        "observation.images.left_wrist_rgb",
        "observation.images.right_wrist_rgb",
    ];

    let meta_dir = ds_root.join("meta");
    let chunk_dir = ds_root.join("data/chunk-000");
    std::fs::create_dir_all(&meta_dir).map_err(|e| format!("create sample meta dir: {e}"))?;
    std::fs::create_dir_all(&chunk_dir).map_err(|e| format!("create sample data dir: {e}"))?;

    let mut features = serde_json::json!({
        "observation.state": {"dtype": "float32", "shape": [25], "names": JOINT_NAMES},
        "action": {"dtype": "float32", "shape": [25], "names": JOINT_NAMES},
    });
    for cam in CAMS {
        features[cam] = serde_json::json!({"dtype": "image", "shape": [72, 96, 3]});
    }
    let info = serde_json::json!({
        "codebase_version": "v2.1",
        "robot_type": "unitree_g1_23dof_dex1",
        "total_episodes": EPISODES,
        "total_frames": EPISODES * FRAMES_PER_EP as u64,
        "total_tasks": 1,
        "total_chunks": 1,
        "chunks_size": 1000,
        "fps": FPS,
        "video": false,
        "provenance": "builtin_sample",
        "evidence_tier": "OFFLINE_MOCK",
        "data_path": "data/chunk-{episode_chunk:03d}/episode_{episode_index:06d}.parquet",
        "features": features,
    });
    std::fs::write(
        meta_dir.join("info.json"),
        serde_json::to_vec_pretty(&info).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("write sample info.json: {e}"))?;
    std::fs::write(
        meta_dir.join("tasks.jsonl"),
        "{\"task_index\":0,\"task\":\"g1-dex1-sample-pick\"}\n",
    )
    .map_err(|e| format!("write sample tasks.jsonl: {e}"))?;
    let mut episodes_jsonl = String::new();
    for ep in 0..EPISODES {
        episodes_jsonl.push_str(&format!(
            "{{\"episode_index\":{ep},\"tasks\":[\"g1-dex1-sample-pick\"],\"length\":{FRAMES_PER_EP}}}\n"
        ));
    }
    std::fs::write(meta_dir.join("episodes.jsonl"), episodes_jsonl)
        .map_err(|e| format!("write sample episodes.jsonl: {e}"))?;

    let vec_field = |name: &str| {
        Field::new(
            name,
            DataType::FixedSizeList(Arc::new(Field::new("item", DataType::Float32, true)), DIM),
            false,
        )
    };
    let schema = Arc::new(Schema::new(vec![
        vec_field("observation.state"),
        vec_field("action"),
        Field::new("timestamp", DataType::Float64, false),
        Field::new("frame_index", DataType::Int64, false),
        Field::new("episode_index", DataType::Int64, false),
        Field::new("index", DataType::Int64, false),
        Field::new("task_index", DataType::Int64, false),
    ]));

    let mut global_idx = 0i64;
    for ep in 0..EPISODES {
        let mut state_b = FixedSizeListBuilder::new(Float32Builder::new(), DIM);
        let mut action_b = FixedSizeListBuilder::new(Float32Builder::new(), DIM);
        let mut ts_v = Vec::with_capacity(FRAMES_PER_EP);
        let mut fi_v = Vec::with_capacity(FRAMES_PER_EP);
        let mut ei_v = Vec::with_capacity(FRAMES_PER_EP);
        let mut gi_v = Vec::with_capacity(FRAMES_PER_EP);
        let mut ti_v = Vec::with_capacity(FRAMES_PER_EP);
        let ep_bias = (ep as f32 - 1.0) * 0.08;
        for f in 0..FRAMES_PER_EP {
            let u = f as f32 / (FRAMES_PER_EP - 1) as f32;
            let wave = (u * std::f32::consts::PI).sin();
            let sweep = (u * std::f32::consts::PI * 2.0).sin();
            let mut q = [0.0f32; 25];
            // Gentle torso sway + smooth dual-arm reach, grasp, lift, return.
            q[12] = sweep * 0.12 + ep_bias * 0.5;
            q[13] = -0.35 - 0.55 * wave; // left shoulder pitch
            q[14] = 0.18 + 0.16 * wave; // left shoulder roll
            q[16] = 0.55 + 0.45 * wave; // left elbow
            q[18] = -0.30 - 0.60 * wave; // right shoulder pitch
            q[19] = -0.18 - 0.14 * wave; // right shoulder roll
            q[21] = 0.50 + 0.42 * wave; // right elbow
            q[23] = (wave * 0.9).clamp(0.0, 1.0); // left gripper
            q[24] = (wave * 0.85).clamp(0.0, 1.0); // right gripper
            let mut act = q;
            act[13] -= 0.02 * sweep;
            act[18] += 0.02 * sweep;
            state_b.values().append_slice(&q);
            state_b.append(true);
            action_b.values().append_slice(&act);
            action_b.append(true);
            ts_v.push(f as f64 / FPS);
            fi_v.push(f as i64);
            ei_v.push(ep as i64);
            gi_v.push(global_idx);
            ti_v.push(0i64);
            global_idx += 1;
        }
        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(state_b.finish()),
                Arc::new(action_b.finish()),
                Arc::new(Float64Array::from(ts_v)),
                Arc::new(Int64Array::from(fi_v)),
                Arc::new(Int64Array::from(ei_v)),
                Arc::new(Int64Array::from(gi_v)),
                Arc::new(Int64Array::from(ti_v)),
            ],
        )
        .map_err(|e| format!("build sample parquet batch: {e}"))?;
        let pq_path = chunk_dir.join(format!("episode_{ep:06}.parquet"));
        let file = std::fs::File::create(&pq_path)
            .map_err(|e| format!("create sample parquet: {e}"))?;
        let mut writer = ArrowWriter::try_new(file, schema.clone(), None)
            .map_err(|e| format!("init sample ArrowWriter: {e}"))?;
        writer
            .write(&batch)
            .map_err(|e| format!("write sample parquet: {e}"))?;
        writer
            .close()
            .map_err(|e| format!("close sample parquet: {e}"))?;

        for (cam_idx, cam) in CAMS.iter().enumerate() {
            let img_dir = ds_root
                .join("images")
                .join(cam)
                .join(format!("episode_{ep:06}"));
            std::fs::create_dir_all(&img_dir)
                .map_err(|e| format!("create sample image dir: {e}"))?;
            for f in 0..FRAMES_PER_EP {
                let png = render_builtin_sample_cam_png(cam_idx, ep, f, FRAMES_PER_EP);
                std::fs::write(img_dir.join(format!("frame_{f:06}.png")), png)
                    .map_err(|e| format!("write sample frame: {e}"))?;
            }
        }
    }
    Ok(())
}

fn default_task_observables() -> Value {
    serde_json::json!({"all":[{"source":"task_observation","path":"assessment.success","operator":"eq","value":true}]})
}

fn loco_skill_call_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "vx_mps": {"type": "number"},
            "vy_mps": {"type": "number"},
            "wz_radps": {"type": "number"},
            "duration_s": {"type": "number"}
        },
        "additionalProperties": false
    })
}

fn nav_skill_call_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "waypoint": {"type": "string"},
            "goal_xy_yaw": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3},
            "x": {"type": "number"},
            "y": {"type": "number"},
            "yaw": {"type": "number"}
        },
        "additionalProperties": false
    })
}

fn grasp_skill_call_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "target_object": {"type": "string"},
            "place_target": {"type": "string"}
        },
        "additionalProperties": false
    })
}

/// Idempotently repair previously seeded v2 whole-body sample records (G59) without overwriting
/// user-modified resources or bumping `seed_version`.
fn repair_seeded_v2_wholebody_samples(store: &mut ResourceStore) -> bool {
    let mut changed = false;
    let default_obs = default_task_observables();

    for (scene_key, replacements) in [
        (
            "g1-warehouse-nav-pick@1",
            &[
                ("table_pick", "table-pick"),
                ("red_cube", "red-cube"),
                ("drop_basket", "drop-basket"),
            ][..],
        ),
        ("g1-isaac-factory-line@1", &[("part_a", "part-a")][..]),
        ("adora-nexus-corridor@1", &[("marker_post", "marker-post")][..]),
    ] {
        if let Some(scene) = store.scenes.get_mut(scene_key) {
            if scene.builtin_sample {
                if let Some(objs) = scene
                    .props
                    .get_mut("objects")
                    .and_then(Value::as_array_mut)
                {
                    for obj in objs {
                        if let Some(id_val) = obj.get_mut("id") {
                            let replacement = id_val.as_str().and_then(|s| {
                                replacements
                                    .iter()
                                    .find(|(from, _)| *from == s)
                                    .map(|(_, to)| *to)
                            });
                            if let Some(to) = replacement {
                                *id_val = Value::String(to.to_string());
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
    }

    for (task_key, def_key, schema) in [
        (
            "g1-locomotion-stand-walk@1",
            "task.g1-locomotion-stand-walk@1",
            loco_skill_call_schema(),
        ),
        (
            "g1-walk-and-place-box@1",
            "task.g1-walk-and-place-box@1",
            nav_skill_call_schema(),
        ),
        (
            "g1-dex1-sample-pick-task@1",
            "task.g1-dex1-sample-pick-task@1",
            grasp_skill_call_schema(),
        ),
    ] {
        let is_builtin = store.tasks.get(task_key).is_some_and(|t| {
            task_key == "g1-dex1-sample-pick-task@1"
                || t.configuration
                    .get("dorobot_task_spec")
                    .and_then(|sp| sp.get("builtin_sample"))
                    .and_then(Value::as_bool)
                    == Some(true)
        });
        if !is_builtin {
            continue;
        }
        if let Some(task) = store.tasks.get_mut(task_key) {
            if task.conditions.observables.is_null() {
                task.conditions.observables = default_obs.clone();
                changed = true;
            }
            if task.call_schema != schema {
                task.call_schema = schema.clone();
                changed = true;
            }
        }
        if let Some(def) = store.skill_definitions.get_mut(def_key) {
            if def.call_schema != schema {
                def.call_schema = schema;
                changed = true;
            }
        }
    }

    let warehouse_scene_ref = ResourceRef {
        id: "g1-warehouse-nav-pick".into(),
        version: 1,
    };
    let g1_dev_ref = ResourceRef {
        id: "g1-dex1-sim-device".into(),
        version: 1,
    };
    let warehouse_grasp_task_ref = ResourceRef {
        id: "g1-warehouse-grasp-cube".into(),
        version: 1,
    };
    let warehouse_grasp_def_ref = ResourceRef {
        id: format!("task.{}", warehouse_grasp_task_ref.id),
        version: 1,
    };
    let warehouse_grasp_skill_ref = ResourceRef {
        id: "skill-g1-warehouse-grasp".into(),
        version: 1,
    };
    if store.scenes.contains_key(&warehouse_scene_ref.key())
        && store.devices.contains_key(&g1_dev_ref.key())
    {
        let g1_sim_contract = store.scenes[&warehouse_scene_ref.key()].contract.clone();
        if !store.tasks.contains_key(&warehouse_grasp_task_ref.key()) {
            let desc = "[内置示例] 在仓储场景 pick_zone 抓取红色方块并放入 drop_basket。";
            let td = TaskDefinition {
                meta: ResourceMeta {
                    reference: warehouse_grasp_task_ref.clone(),
                    name: "G1 仓储红方块抓取".into(),
                    description: desc.into(),
                },
                scene: warehouse_scene_ref.clone(),
                contract: g1_sim_contract.clone(),
                call_schema: grasp_skill_call_schema(),
                conditions: SuccessConditions {
                    observables: default_obs,
                    ..SuccessConditions::default()
                },
                configuration: serde_json::json!({
                    "dorobot_task_spec": {
                        "schema_version": "dorobot.task.spec/v2",
                        "lifecycle_state": "draft",
                        "provenance_mode": "sim",
                        "canonical_profile_id": g1_sim_contract.robot_profile,
                        "principal_device_ref": g1_dev_ref.key(),
                        "target_episodes": 20,
                        "project": "local",
                        "dataflow_template": "g1_sim_vr_collect.yml",
                        "abnormal_ratio": 0.0,
                        "initial_state_desc": desc,
                        "reset_countdown_sec": 3,
                        "atomic_steps": [],
                        "raw_dataset_roots": [],
                        "archived": false,
                        "builtin_sample": true,
                        "source": {"kind": "local"}
                    }
                }),
            };
            if save_resource(store, RoboticsIntent::SaveTask(td)).is_ok() {
                changed = true;
            }
        }
        if store
            .skill_definitions
            .contains_key(&warehouse_grasp_def_ref.key())
            && !store
                .skill_instances
                .contains_key(&warehouse_grasp_skill_ref.key())
        {
            let model_ref = ResourceRef {
                id: "g1-act-cube-grasp-ckpt".into(),
                version: 1,
            };
            store.skill_instances.insert(
                warehouse_grasp_skill_ref.key(),
                SkillInstance {
                    meta: ResourceMeta {
                        reference: warehouse_grasp_skill_ref.clone(),
                        name: "G1 仓储双臂抓取技能".into(),
                        description: "[内置示例] 能力槽位: manipulation · Profile: unitree_g1_23dof_dex1".into(),
                    },
                    definition: warehouse_grasp_def_ref,
                    device: g1_dev_ref,
                    model: store
                        .models
                        .contains_key(&model_ref.key())
                        .then_some(model_ref),
                    enabled: true,
                    arguments: serde_json::json!({
                        "capability_slot": "manipulation",
                        "robot_profile": "unitree_g1_23dof_dex1",
                        "builtin_sample": true
                    }),
                },
            );
            store
                .skill_activation
                .entry(warehouse_grasp_skill_ref.id.clone())
                .or_insert(true);
            changed = true;
        }
    }

    if store
        .skill_instances
        .contains_key(&warehouse_grasp_skill_ref.key())
    {
        if let Some(mut proj) = store
            .assembly_projects
            .get("g1-wholebody-warehouse-octos@1")
            .cloned()
        {
            if proj.builtin_sample {
                let mut updated = false;
                for bind in &mut proj.skill_slots {
                    if bind.slot == crate::whole_body::CapabilitySlot::Manipulation
                        && bind.skill.id == "skill-g1-grasp"
                    {
                        bind.skill = warehouse_grasp_skill_ref.clone();
                        bind.task = Some(warehouse_grasp_task_ref.clone());
                        updated = true;
                    }
                }
                if updated && save_assembly_project(store, proj).is_ok() {
                    changed = true;
                }
            }
        }
    }

    // Seed SO-101 Nexus tabletop scene & sample task idempotently without bumping seed_version past 2.
    let so101_dev_ref = ResourceRef {
        id: "so101-sim-device".into(),
        version: 1,
    };
    let so101_scene_ref = ResourceRef {
        id: "so101-nexus-tabletop".into(),
        version: 1,
    };
    let so101_task_ref = ResourceRef {
        id: "so101-nexus-cube-task".into(),
        version: 1,
    };
    if store.devices.contains_key(&so101_dev_ref.key()) {
        let so101_contract = RobotContract {
            robot_profile: "so101_follower".into(),
            base_mode: BaseMode::Fixed,
            action_schema: "dorobot.so101.pos6.v1".into(),
            observation_schema: "dorobot.so101.qpos6-rgb1.v1".into(),
            physics_profile: "nexus.so101.sim.v1".into(),
            sensor_profile: "dorobot.so101-1cam.v1".into(),
        };
        if !store.scenes.contains_key(&so101_scene_ref.key()) {
            store.scenes.insert(
                so101_scene_ref.key(),
                SceneDefinition {
                    meta: ResourceMeta {
                        reference: so101_scene_ref.clone(),
                        name: "SO-101 桌面方块抓放场景 (Nexus)".into(),
                        description: "[内置示例] DoRobot Nexus 六自由度 SO-101 桌面抓放场景。".into(),
                    },
                    principal_device: so101_dev_ref.clone(),
                    contract: so101_contract.clone(),
                    simulator: SimulatorBackend::Nexus,
                    layout: serde_json::json!({
                        "environment_id": "cube-to-plate",
                        "nexus_scene_json": "data/so101/cube-to-plate.json",
                        "instances": []
                    }),
                    props: serde_json::json!({
                        "cameras": ["front_rgb"],
                        "source": "builtin_sample",
                        "objects": [
                            {"id":"red-cube","name":"Red Cube","primitive":"box","position":[0.22,0.0,0.03],"rpy_rad":[0.0,0.0,0.0],"scale":[0.04,0.04,0.04],"color_rgba":[0.90,0.22,0.24,1.0]},
                            {"id":"target-plate","name":"Plate","primitive":"cylinder","position":[0.22,0.16,0.01],"rpy_rad":[0.0,0.0,0.0],"scale":[0.12,0.12,0.02],"color_rgba":[0.24,0.62,0.86,1.0]}
                        ]
                    }),
                    robot_initial_pose: RobotInitialPose::default(),
                    builtin_sample: true,
                },
            );
            changed = true;
        }
        if store.scenes.contains_key(&so101_scene_ref.key())
            && !store.tasks.contains_key(&so101_task_ref.key())
        {
            let desc = "[内置示例] 使用 SO-101 在 Nexus 仿真中将红色方块抓取并放入目标盘。";
            let td = TaskDefinition {
                meta: ResourceMeta {
                    reference: so101_task_ref.clone(),
                    name: "SO-101 方块抓放 (Nexus)".into(),
                    description: desc.into(),
                },
                scene: so101_scene_ref.clone(),
                contract: so101_contract.clone(),
                call_schema: grasp_skill_call_schema(),
                conditions: SuccessConditions {
                    observables: default_task_observables(),
                    ..SuccessConditions::default()
                },
                configuration: serde_json::json!({
                    "dorobot_task_spec": {
                        "schema_version": "dorobot.task.spec/v2",
                        "lifecycle_state": "draft",
                        "provenance_mode": "sim",
                        "canonical_profile_id": so101_contract.robot_profile,
                        "principal_device_ref": so101_dev_ref.key(),
                        "target_episodes": 10,
                        "project": "local",
                        "dataflow_template": "so101_nexus_collect.yml",
                        "abnormal_ratio": 0.0,
                        "initial_state_desc": desc,
                        "reset_countdown_sec": 3,
                        "atomic_steps": [],
                        "raw_dataset_roots": [],
                        "archived": false,
                        "builtin_sample": true,
                        "source": {"kind": "local"}
                    }
                }),
            };
            if save_resource(store, RoboticsIntent::SaveTask(td)).is_ok() {
                changed = true;
            }
        }
    }
    changed
}

/// Idempotently upgrade a store (empty or `seed_version == 1`) to `seed_version == 2`,
/// filling missing sample robots, scenes (all 3 simulators), tasks, playable dataset,
/// models, skills, and assembly projects without overwriting any user records.
pub fn migrate_and_seed_v2(store: &mut ResourceStore, data_root: &std::path::Path) -> bool {
    if store.seed_version >= 2 {
        return repair_seeded_v2_wholebody_samples(store);
    }
    if store.seed_version == 0
        && store.devices.is_empty()
        && store.scenes.is_empty()
        && store.tasks.is_empty()
    {
        seed_default_g1_dex1_resources(store);
    }
    for key in [
        "g1-dex1-tabletop-sim-scene@1",
        "g1-dex1-tabletop-real-scene@1",
    ] {
        if let Some(sc) = store.scenes.get_mut(key) {
            sc.builtin_sample = true;
        }
    }
    let cameras_g1 = serde_json::json!(["head_rgb", "left_wrist_rgb", "right_wrist_rgb"]);
    let g1_sim_contract = RobotContract {
        robot_profile: "unitree_g1_23dof_dex1".into(),
        base_mode: BaseMode::Fixed,
        action_schema: "dorobot.g1-23dof-dex1.pos25.v1".into(),
        observation_schema: "dorobot.g1-23dof-dex1.qpos25-rgb3.v1".into(),
        physics_profile: "mujoco.g1-dex1.sim.v1".into(),
        sensor_profile: "dorobot.g1-3cam-rgb.v1".into(),
    };
    let g1_walk_contract = RobotContract {
        robot_profile: "zealot-g1-walk23".into(),
        base_mode: BaseMode::Floating,
        action_schema: "dorobot.g1-walk23.cmdvel3.v1".into(),
        observation_schema: "dorobot.g1-walk23.proprio.v1".into(),
        physics_profile: "mujoco.g1-walk23.sim.v1".into(),
        sensor_profile: "dorobot.g1-imu-odom.v1".into(),
    };
    let adora_contract = RobotContract {
        robot_profile: "adora_nano".into(),
        base_mode: BaseMode::Floating,
        action_schema: "dorobot.adora-nano.bimanual.v1".into(),
        observation_schema: "dorobot.adora-nano.rgb2.v1".into(),
        physics_profile: "nexus.adora-nano.sim.v1".into(),
        sensor_profile: "dorobot.adora-2cam-rgb.v1".into(),
    };
    let so101_contract = RobotContract {
        robot_profile: "so101_follower".into(),
        base_mode: BaseMode::Fixed,
        action_schema: "dorobot.so101.pos6.v1".into(),
        observation_schema: "dorobot.so101.qpos6-rgb1.v1".into(),
        physics_profile: "nexus.so101.sim.v1".into(),
        sensor_profile: "dorobot.so101-1cam.v1".into(),
    };

    let g1_dev_ref = ResourceRef {
        id: "g1-dex1-sim-device".into(),
        version: 1,
    };
    let adora_dev_ref = ResourceRef {
        id: "adora-nano-sim-device".into(),
        version: 1,
    };
    let so101_dev_ref = ResourceRef {
        id: "so101-sim-device".into(),
        version: 1,
    };

    store
        .devices
        .entry(g1_dev_ref.key())
        .or_insert_with(|| DeviceDefinition {
            meta: ResourceMeta {
                reference: g1_dev_ref.clone(),
                name: "Unitree G1 23-DoF + Dex1 (Sim)".into(),
                description: "Default simulation metadata; requires explicit launch.".into(),
            },
            contract: g1_sim_contract.clone(),
            configuration: serde_json::json!({
                "cameras": cameras_g1,
                "physical_device_id": "g1-sim-01",
                "builtin_sample": true
            }),
            readiness: "unloaded".into(),
        });
    store
        .devices
        .entry(adora_dev_ref.key())
        .or_insert_with(|| DeviceDefinition {
            meta: ResourceMeta {
                reference: adora_dev_ref.clone(),
                name: "Adora Nano 移动双臂 (Sim)".into(),
                description: "[内置示例] Adora Nano 仿真本体元数据。".into(),
            },
            contract: adora_contract.clone(),
            configuration: serde_json::json!({
                "cameras": ["head_rgb", "wrist_rgb"],
                "physical_device_id": "adora-nano-sim-01",
                "builtin_sample": true
            }),
            readiness: "unloaded".into(),
        });
            store
                .devices
                .entry(so101_dev_ref.key())
                .or_insert_with(|| DeviceDefinition {
                    meta: ResourceMeta {
                        reference: so101_dev_ref.clone(),
                        name: "SO-101 桌面机械臂 (Sim)".into(),
                        description: "[内置示例] SO-101 六自由度桌面仿真本体。".into(),
                    },
                    contract: so101_contract.clone(),
                    configuration: serde_json::json!({
                        "cameras": ["front_rgb"],
                        "physical_device_id": "so101-sim-01",
                        "builtin_sample": true
                    }),
                    readiness: "unloaded".into(),
                });

    let tabletop_scene_ref = ResourceRef {
        id: "g1-dex1-tabletop-sim-scene".into(),
        version: 1,
    };
    let warehouse_scene_ref = ResourceRef {
        id: "g1-warehouse-nav-pick".into(),
        version: 1,
    };
    let isaac_scene_ref = ResourceRef {
        id: "g1-isaac-factory-line".into(),
        version: 1,
    };
    let nexus_scene_ref = ResourceRef {
        id: "adora-nexus-corridor".into(),
        version: 1,
    };
    let so101_scene_ref = ResourceRef {
        id: "so101-nexus-tabletop".into(),
        version: 1,
    };

    store
        .scenes
        .entry(warehouse_scene_ref.key())
        .or_insert_with(|| SceneDefinition {
            meta: ResourceMeta {
                reference: warehouse_scene_ref.clone(),
                name: "G1 仓储走位抓取场景".into(),
                description: "[内置示例] 含 pick_zone / drop_zone 航点的 MuJoCo 全身场景。".into(),
            },
            principal_device: g1_dev_ref.clone(),
            contract: g1_sim_contract.clone(),
            simulator: SimulatorBackend::Mujoco,
            layout: serde_json::json!({
                "environment_id": "g1-warehouse-nav-pick",
                "waypoints": {
                    "home": [0.0, 0.0, 0.0],
                    "pick_zone": [1.2, 0.35, 0.0],
                    "drop_zone": [1.2, -0.55, 0.0]
                },
                "instances": []
            }),
            props: serde_json::json!({
                "cameras": cameras_g1,
                "source": "builtin_sample",
                "objects": [
                    {"id":"table-pick","name":"Pick Table","primitive":"table","position":[1.55,0.35,0.38],"rpy_rad":[0.0,0.0,0.0],"scale":[0.6,0.9,0.76],"color_rgba":[0.62,0.48,0.34,1.0]},
                    {"id":"red-cube","name":"Red Cube","primitive":"box","position":[1.48,0.32,0.82],"rpy_rad":[0.0,0.0,0.2],"scale":[0.08,0.08,0.08],"color_rgba":[0.90,0.22,0.24,1.0]},
                    {"id":"drop-basket","name":"Drop Basket","primitive":"box","position":[1.52,-0.55,0.42],"rpy_rad":[0.0,0.0,0.0],"scale":[0.28,0.28,0.16],"color_rgba":[0.24,0.62,0.42,1.0]}
                ]
            }),
            robot_initial_pose: RobotInitialPose::default(),
            builtin_sample: true,
        });
    store
        .scenes
        .entry(isaac_scene_ref.key())
        .or_insert_with(|| SceneDefinition {
            meta: ResourceMeta {
                reference: isaac_scene_ref.clone(),
                name: "G1 产线分拣场景 (DSIM)".into(),
                description: "[内置示例] DSIM / Isaac Sim 产线分拣示例场景。".into(),
            },
            principal_device: g1_dev_ref.clone(),
            contract: g1_sim_contract.clone(),
            simulator: SimulatorBackend::DsimIsaac,
            layout: serde_json::json!({"environment_id": "g1-isaac-factory-line", "instances": []}),
            props: serde_json::json!({
                "cameras": cameras_g1,
                "source": "builtin_sample",
                "objects": [
                    {"id":"conveyor","name":"Conveyor","primitive":"table","position":[0.9,0.0,0.38],"rpy_rad":[0.0,0.0,0.0],"scale":[0.7,1.4,0.76],"color_rgba":[0.34,0.40,0.48,1.0]},
                    {"id":"part-a","name":"Part A","primitive":"cylinder","position":[0.82,0.18,0.82],"rpy_rad":[0.0,0.0,0.0],"scale":[0.07,0.07,0.10],"color_rgba":[0.22,0.52,0.92,1.0]}
                ]
            }),
            robot_initial_pose: RobotInitialPose::default(),
            builtin_sample: true,
        });
    store
        .scenes
        .entry(nexus_scene_ref.key())
        .or_insert_with(|| SceneDefinition {
            meta: ResourceMeta {
                reference: nexus_scene_ref.clone(),
                name: "Adora 走廊巡检场景 (Nexus)".into(),
                description: "[内置示例] DoRobot Nexus 走廊巡检示例场景。".into(),
            },
            principal_device: adora_dev_ref.clone(),
            contract: adora_contract,
            simulator: SimulatorBackend::Nexus,
            layout: serde_json::json!({"environment_id": "adora-nexus-corridor", "instances": []}),
            props: serde_json::json!({
                "cameras": ["head_rgb", "wrist_rgb"],
                "source": "builtin_sample",
                "objects": [
                    {"id":"marker-post","name":"Waypoint Post","primitive":"cylinder","position":[1.8,0.4,0.5],"rpy_rad":[0.0,0.0,0.0],"scale":[0.12,0.12,1.0],"color_rgba":[0.25,0.68,0.88,1.0]}
                ]
            }),
            robot_initial_pose: RobotInitialPose::default(),
            builtin_sample: true,
        });
    store
        .scenes
        .entry(so101_scene_ref.key())
        .or_insert_with(|| SceneDefinition {
            meta: ResourceMeta {
                reference: so101_scene_ref.clone(),
                name: "SO-101 桌面方块抓放场景 (Nexus)".into(),
                description: "[内置示例] DoRobot Nexus 六自由度 SO-101 桌面抓放场景。".into(),
            },
            principal_device: so101_dev_ref.clone(),
            contract: so101_contract.clone(),
            simulator: SimulatorBackend::Nexus,
            layout: serde_json::json!({
                "environment_id": "cube-to-plate",
                "nexus_scene_json": "data/so101/cube-to-plate.json",
                "instances": []
            }),
            props: serde_json::json!({
                "cameras": ["front_rgb"],
                "source": "builtin_sample",
                "objects": [
                    {"id":"red-cube","name":"Red Cube","primitive":"box","position":[0.22,0.0,0.03],"rpy_rad":[0.0,0.0,0.0],"scale":[0.04,0.04,0.04],"color_rgba":[0.90,0.22,0.24,1.0]},
                    {"id":"target-plate","name":"Plate","primitive":"cylinder","position":[0.22,0.16,0.01],"rpy_rad":[0.0,0.0,0.0],"scale":[0.12,0.12,0.02],"color_rgba":[0.24,0.62,0.86,1.0]}
                ]
            }),
            robot_initial_pose: RobotInitialPose::default(),
            builtin_sample: true,
        });

    let pick_task_ref = ResourceRef {
        id: "g1-dex1-sample-pick-task".into(),
        version: 1,
    };
    let warehouse_grasp_task_ref = ResourceRef {
        id: "g1-warehouse-grasp-cube".into(),
        version: 1,
    };
    let walk_place_task_ref = ResourceRef {
        id: "g1-walk-and-place-box".into(),
        version: 1,
    };
    let loco_task_ref = ResourceRef {
        id: "g1-locomotion-stand-walk".into(),
        version: 1,
    };
    let so101_task_ref = ResourceRef {
        id: "so101-nexus-cube-task".into(),
        version: 1,
    };
    let default_obs = default_task_observables();

    for (tref, name, desc, scene_ref, contract, template, call_schema) in [
        (
            walk_place_task_ref.clone(),
            "G1 仓储走位与双臂放置",
            "[内置示例] 导航走位至 pick_zone 并完成双臂箱体抓取放置。",
            warehouse_scene_ref.clone(),
            g1_sim_contract.clone(),
            "g1_sim_vr_collect.yml",
            nav_skill_call_schema(),
        ),
        (
            loco_task_ref.clone(),
            "G1 23-DoF 站立与稳态行走 (RL)",
            "[内置示例] 浮动基座行走策略强化学习示例任务。",
            warehouse_scene_ref.clone(),
            g1_walk_contract.clone(),
            "g1_walk23_rl.yml",
            loco_skill_call_schema(),
        ),
        (
            warehouse_grasp_task_ref.clone(),
            "G1 仓储红方块抓取",
            "[内置示例] 在仓储场景 pick_zone 抓取红色方块并放入 drop_basket。",
            warehouse_scene_ref.clone(),
            g1_sim_contract.clone(),
            "g1_sim_vr_collect.yml",
            grasp_skill_call_schema(),
        ),
    ] {
        if !store.tasks.contains_key(&tref.key()) {
            let td = TaskDefinition {
                meta: ResourceMeta {
                    reference: tref.clone(),
                    name: name.into(),
                    description: desc.into(),
                },
                scene: scene_ref,
                contract: contract.clone(),
                call_schema,
                conditions: SuccessConditions {
                    observables: default_obs.clone(),
                    ..SuccessConditions::default()
                },
                configuration: serde_json::json!({
                    "dorobot_task_spec": {
                        "schema_version": "dorobot.task.spec/v2",
                        "lifecycle_state": "draft",
                        "provenance_mode": "sim",
                        "canonical_profile_id": contract.robot_profile,
                        "principal_device_ref": g1_dev_ref.key(),
                        "target_episodes": 20,
                        "project": "local",
                        "dataflow_template": template,
                        "abnormal_ratio": 0.0,
                        "initial_state_desc": desc,
                        "reset_countdown_sec": 3,
                        "atomic_steps": [],
                        "raw_dataset_roots": [],
                        "archived": false,
                        "builtin_sample": true,
                        "source": {"kind": "local"}
                    }
                }),
            };
            let _ = save_resource(store, RoboticsIntent::SaveTask(td));
        }
    }

    let _ = so101_task_ref;
    // Also ensure SO-101 Nexus sample task exists bound to so101-sim-device@1.
    if !store.tasks.contains_key("so101-nexus-cube-task@1")
        && store.scenes.contains_key(&so101_scene_ref.key())
    {
        let desc = "[内置示例] 使用 SO-101 在 Nexus 仿真中将红色方块抓取并放入目标盘。";
        let td = TaskDefinition {
            meta: ResourceMeta {
                reference: ResourceRef {
                    id: "so101-nexus-cube-task".into(),
                    version: 1,
                },
                name: "SO-101 方块抓放 (Nexus)".into(),
                description: desc.into(),
            },
            scene: so101_scene_ref.clone(),
            contract: so101_contract.clone(),
            call_schema: grasp_skill_call_schema(),
            conditions: SuccessConditions {
                observables: default_obs.clone(),
                ..SuccessConditions::default()
            },
            configuration: serde_json::json!({
                "dorobot_task_spec": {
                    "schema_version": "dorobot.task.spec/v2",
                    "lifecycle_state": "draft",
                    "provenance_mode": "sim",
                    "canonical_profile_id": so101_contract.robot_profile,
                    "principal_device_ref": so101_dev_ref.key(),
                    "target_episodes": 10,
                    "project": "local",
                    "dataflow_template": "so101_nexus_collect.yml",
                    "abnormal_ratio": 0.0,
                    "initial_state_desc": desc,
                    "reset_countdown_sec": 3,
                    "atomic_steps": [],
                    "raw_dataset_roots": [],
                    "archived": false,
                    "builtin_sample": true,
                    "source": {"kind": "local"}
                }
            }),
        };
        let _ = save_resource(store, RoboticsIntent::SaveTask(td));
    }

    // Ensure auto skill_definition exists for g1-dex1-sample-pick-task@1 too.
    let pick_skill_def_ref = ResourceRef {
        id: format!("task.{}", pick_task_ref.id),
        version: pick_task_ref.version,
    };
    if store.tasks.contains_key(&pick_task_ref.key())
        && !store.skill_definitions.contains_key(&pick_skill_def_ref.key())
    {
        store.skill_definitions.insert(
            pick_skill_def_ref.key(),
            SkillDefinition {
                meta: ResourceMeta {
                    reference: pick_skill_def_ref.clone(),
                    name: "G1 Dex1 桌面抓取定义".into(),
                    description: "[内置示例] 桌面抓取任务能力定义。".into(),
                },
                task: pick_task_ref.clone(),
                call_schema: grasp_skill_call_schema(),
                contract: g1_sim_contract.clone(),
            },
        );
    }

    // Playable builtin sample dataset (3 episodes x 45 frames x 3 RGB cameras + 25-DoF parquet).
    if data_root.is_absolute() {
        let ds_ref = ResourceRef {
            id: "g1-cube-grasp-sample-ds".into(),
            version: 1,
        };
        let ds_root = data_root.join("builtin_samples").join("g1-cube-grasp-sample-ds");
        if write_builtin_sample_dataset(&ds_root).is_ok() {
            store
                .datasets
                .entry(ds_ref.key())
                .or_insert_with(|| DatasetRecord {
                    meta: ResourceMeta {
                        reference: ds_ref.clone(),
                        name: "G1 桌面抓取示例数据集 (3ep/135f)".into(),
                        description: "[内置示例 · OFFLINE_MOCK] 合成多视角 PNG + 平滑 25 维关节轨迹，开箱即可拖拽回放。".into(),
                    },
                    task: pick_task_ref.clone(),
                    contract: g1_sim_contract.clone(),
                    path: ds_root,
                    episodes: 3,
                    validation: "builtin_sample".into(),
                });
        }
    }

    // Sample models & capability-slotted skill instances.
    let model_specs = [
        (
            "g1-act-cube-grasp-ckpt",
            "ACT 桌面抓放示例模型",
            pick_task_ref.clone(),
            g1_sim_contract.clone(),
            "act",
            serde_json::json!({
                "builtin_sample": true,
                "provenance": "builtin_sample",
                "evidence_tier": "OFFLINE_MOCK",
                "provider": "act",
                "task": pick_task_ref,
                "final_loss": 0.0412,
                "sha256": sha256_hex("dorobot:builtin_sample:g1-act-cube-grasp-ckpt@1")
            }),
            Some(5000u64),
        ),
        (
            "g1-walk23-ppo-policy",
            "G1 Walk23 走路 RL 示例策略",
            loco_task_ref.clone(),
            g1_walk_contract.clone(),
            "rl_ppo",
            serde_json::json!({
                "builtin_sample": true,
                "provenance": "builtin_sample",
                "evidence_tier": "OFFLINE_MOCK",
                "provider": "zealot-g1-walk23",
                "task": loco_task_ref,
                "reward_mean": 18.6,
                "sha256": sha256_hex("dorobot:builtin_sample:g1-walk23-ppo-policy@1")
            }),
            Some(2000u64),
        ),
        (
            "g1-nav-waypoint-ctrl",
            "G1 定位导航控制器示例",
            walk_place_task_ref.clone(),
            g1_sim_contract.clone(),
            "navigation",
            serde_json::json!({
                "builtin_sample": true,
                "provenance": "builtin_sample",
                "evidence_tier": "OFFLINE_MOCK",
                "provider": "g1_nav_v2",
                "task": walk_place_task_ref,
                "sha256": sha256_hex("dorobot:builtin_sample:g1-nav-waypoint-ctrl@1")
            }),
            None,
        ),
    ];
    for (mid, mname, _tref, contract, arch, prov, step) in model_specs {
        let mref = ResourceRef {
            id: mid.into(),
            version: 1,
        };
        let model_path = if data_root.is_absolute() {
            data_root.join("builtin_samples/models").join(mid)
        } else {
            PathBuf::from(format!("builtin_samples/models/{mid}"))
        };
        store
            .models
            .entry(mref.key())
            .or_insert_with(|| ModelRecord {
                meta: ResourceMeta {
                    reference: mref,
                    name: mname.into(),
                    description: format!("[内置示例 · OFFLINE_MOCK] {arch} 示例模型元数据。"),
                },
                contract,
                path: model_path,
                source_job: Some("builtin_sample_seed".into()),
                training_step: step,
                provenance: prov,
            });
    }

    let skill_defs_and_insts = [
        (
            "skill-g1-walk23",
            "G1 走路 RL 技能",
            ResourceRef {
                id: format!("task.{}", loco_task_ref.id),
                version: 1,
            },
            ResourceRef {
                id: "g1-walk23-ppo-policy".into(),
                version: 1,
            },
            "locomotion",
            "zealot-g1-walk23",
        ),
        (
            "skill-g1-nav",
            "G1 定位导航技能",
            ResourceRef {
                id: format!("task.{}", walk_place_task_ref.id),
                version: 1,
            },
            ResourceRef {
                id: "g1-nav-waypoint-ctrl".into(),
                version: 1,
            },
            "navigation",
            "g1_nav_v2",
        ),
        (
            "skill-g1-grasp",
            "G1 双臂抓取技能",
            pick_skill_def_ref,
            ResourceRef {
                id: "g1-act-cube-grasp-ckpt".into(),
                version: 1,
            },
            "manipulation",
            "unitree_g1_23dof_dex1",
        ),
        (
            "skill-g1-warehouse-grasp",
            "G1 仓储双臂抓取技能",
            ResourceRef {
                id: format!("task.{}", warehouse_grasp_task_ref.id),
                version: 1,
            },
            ResourceRef {
                id: "g1-act-cube-grasp-ckpt".into(),
                version: 1,
            },
            "manipulation",
            "unitree_g1_23dof_dex1",
        ),
    ];
    for (sid, sname, def_ref, model_ref, slot_name, profile) in skill_defs_and_insts {
        let sref = ResourceRef {
            id: sid.into(),
            version: 1,
        };
        if store.skill_definitions.contains_key(&def_ref.key()) {
            store
                .skill_instances
                .entry(sref.key())
                .or_insert_with(|| SkillInstance {
                    meta: ResourceMeta {
                        reference: sref.clone(),
                        name: sname.into(),
                        description: format!("[内置示例] 能力槽位: {slot_name} · Profile: {profile}"),
                    },
                    definition: def_ref,
                    device: g1_dev_ref.clone(),
                    model: store.models.contains_key(&model_ref.key()).then_some(model_ref),
                    enabled: true,
                    arguments: serde_json::json!({
                        "capability_slot": slot_name,
                        "robot_profile": profile,
                        "builtin_sample": true
                    }),
                });
            store.skill_activation.entry(sid.into()).or_insert(true);
        }
    }

    // Sample Assembly Projects (auto-materializing backing AgentDefinitions).
    let ap_warehouse_ref = ResourceRef {
        id: "g1-wholebody-warehouse-octos".into(),
        version: 1,
    };
    if !store.assembly_projects.contains_key(&ap_warehouse_ref.key())
        && store.scenes.contains_key(&warehouse_scene_ref.key())
    {
        let mut slots = Vec::new();
        for (slot, sid, tref, mref) in [
            (
                crate::whole_body::CapabilitySlot::Locomotion,
                "skill-g1-walk23",
                Some(loco_task_ref.clone()),
                Some(ResourceRef { id: "g1-walk23-ppo-policy".into(), version: 1 }),
            ),
            (
                crate::whole_body::CapabilitySlot::Navigation,
                "skill-g1-nav",
                Some(walk_place_task_ref.clone()),
                Some(ResourceRef { id: "g1-nav-waypoint-ctrl".into(), version: 1 }),
            ),
            (
                crate::whole_body::CapabilitySlot::Manipulation,
                "skill-g1-warehouse-grasp",
                Some(warehouse_grasp_task_ref),
                Some(ResourceRef { id: "g1-act-cube-grasp-ckpt".into(), version: 1 }),
            ),
        ] {
            let sr = ResourceRef { id: sid.into(), version: 1 };
            if store.skill_instances.contains_key(&sr.key()) {
                slots.push(AssemblySkillSlotBinding {
                    slot,
                    skill: sr,
                    task: tref,
                    model: mref,
                });
            }
        }
        let proj = AssemblyProject {
            meta: ResourceMeta {
                reference: ap_warehouse_ref,
                name: "G1 仓储全身协作 (Octos + 本地小模型)".into(),
                description: "[内置示例] 预绑走路 RL / 定位导航 / 双臂抓取三槽位与全部 5 项只读传感器。".into(),
            },
            robot: AssemblyRobotBinding::SimDevice {
                device: g1_dev_ref.clone(),
            },
            scene: warehouse_scene_ref,
            skill_slots: slots,
            extra_skills: Vec::new(),
            llm: AssemblyLlmConfig {
                provider: "local".into(),
                base_url: "http://127.0.0.1:11434/v1".into(),
                model: "qwen2.5:3b-instruct".into(),
                api_key_env: None,
                maximum_tool_rounds: 8,
                timeout_seconds: 60,
                allowed_safety_tier: "safe_motion".into(),
                system_prompt: "你是 G1 机器人装配调度助手。请先使用只读传感器查询当前位姿和航点，再按顺序调用导航、确认静止后调用抓取技能。".into(),
            },
            sensor_bus: AssemblySensorBusConfig::default(),
            backing_agent: None,
            default_prompt: "先读取当前位姿与场景航点，导航走到 pick_zone，确认静止后抓取红色方块".into(),
            builtin_sample: true,
        };
        let _ = save_assembly_project(store, proj);
    }

    let ap_tabletop_ref = ResourceRef {
        id: "g1-tabletop-pick-inspect".into(),
        version: 1,
    };
    if !store.assembly_projects.contains_key(&ap_tabletop_ref.key())
        && store.scenes.contains_key(&tabletop_scene_ref.key())
    {
        let mut slots = Vec::new();
        let grasp_ref = ResourceRef {
            id: "skill-g1-grasp".into(),
            version: 1,
        };
        if store.skill_instances.contains_key(&grasp_ref.key()) {
            slots.push(AssemblySkillSlotBinding {
                slot: crate::whole_body::CapabilitySlot::Manipulation,
                skill: grasp_ref,
                task: Some(pick_task_ref),
                model: Some(ResourceRef {
                    id: "g1-act-cube-grasp-ckpt".into(),
                    version: 1,
                }),
            });
        }
        let proj = AssemblyProject {
            meta: ResourceMeta {
                reference: ap_tabletop_ref,
                name: "G1 桌面巡检与抓取".into(),
                description: "[内置示例] 桌面场景 + 多相机只读感知 + 双臂抓取技能装配项目。".into(),
            },
            robot: AssemblyRobotBinding::SimDevice {
                device: g1_dev_ref,
            },
            scene: tabletop_scene_ref,
            skill_slots: slots,
            extra_skills: Vec::new(),
            llm: AssemblyLlmConfig {
                provider: "local".into(),
                base_url: "http://127.0.0.1:11434/v1".into(),
                model: "qwen2.5:3b-instruct".into(),
                api_key_env: None,
                maximum_tool_rounds: 6,
                timeout_seconds: 60,
                allowed_safety_tier: "safe_motion".into(),
                system_prompt: "检查桌面相机关键帧与夹爪状态，再规划执行红方块抓取。".into(),
            },
            sensor_bus: AssemblySensorBusConfig::default(),
            backing_agent: None,
            default_prompt: "检查桌面相机关键帧与夹爪状态，规划并执行桌面红方块抓取".into(),
            builtin_sample: true,
        };
        let _ = save_assembly_project(store, proj);
    }

    store.seed_version = 2;
    true
}

fn run_service(
    config: RuntimeConfig,
    mut state: RoboticsSnapshot,
    incoming: mpsc::Receiver<RoboticsIntent>,
    outgoing: mpsc::Sender<RoboticsSnapshot>,
    shutdown: Arc<AtomicBool>,
) {
    let state_path = config.data_root.join("state.json");
    let fresh_cold_start = config.data_root.is_absolute() && !state_path.exists();
    if let Ok(bytes) = if config.data_root.is_absolute() {
        std::fs::read(&state_path)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "No project workspace selected",
        ))
    } {
        match serde_json::from_slice::<RoboticsSnapshot>(&bytes) {
            Ok(mut restored) => {
                for job in restored.jobs.values_mut().filter(|j| !j.phase.terminal()) {
                    job.phase = JobPhase::Failed;
                    job.success = None;
                    job.message = "Studio restarted; previous worker was interrupted".into();
                }
                // Restarting the UI cannot acknowledge an uncertain Owner stop.
                restored.controller_owners.retain(|_, owner| {
                    restored
                        .jobs
                        .get(owner)
                        .is_some_and(|job| job.evidence["stop_confirmed"] == false)
                });
                if let Some(import) = &mut restored.robot_import {
                    if import.phase == "validating" {
                        import.phase = "failed".into();
                        import.message =
                            "Studio restarted before import completion / Studio重启，导入未完成"
                                .into();
                    }
                }
                restored.latest_frame = None;
                restored.loaded_scene = None;
                restored.loaded_models.clear();
                restored.loaded_skills.clear();
                restored.resource_generations.clear();
                restored.validations.clear();
                state = restored;
            }
            Err(error) => state.status = format!("Cannot read robotics resource store: {error}"),
        }
    }
    let _ = fresh_cold_start;
    if config.data_root.is_absolute()
        && migrate_and_seed_v2(&mut state.resources, &config.data_root)
    {
        if let Err(error) = persist(&config, &state) {
            state.status = format!("Cannot persist seed v2 default resources: {error}");
        }
    }
    let before_activation = state.resources.skill_activation.clone();
    state.resources.initialize_skill_activation();
    if state.resources.skill_activation != before_activation {
        if let Err(error) = persist(&config, &state) {
            state.status = format!("Cannot persist migrated skill activation: {error}");
        }
    }
    state.data_root = config.data_root.clone();
    state.worker_available = worker_configured(&config);
    if !config.data_root.is_absolute() {
        state.status = "Choose a project workspace and configure DOROBOT_ROBOTICS_DATA_ROOT; robotics execution and persistence are unavailable".into();
    }
    if state.status.is_empty() || state.status == "Loading Studio robotics resources" {
        state.status = if state.worker_available {
            "Studio simulation worker configured"
        } else {
            "Simulation worker unavailable; configure the Studio runtime before execution"
        }
        .into();
    }
    let _ = outgoing.send(state.clone());
    let mut supervisor: Option<Supervisor> = None;
    let mut handoff_guard = crate::whole_body::CapabilityHandoffGuard::default();
    let (asset_tx, asset_rx) = mpsc::channel::<Result<RobotAsset, String>>();
    let mut asset_thread: Option<std::thread::JoinHandle<()>> = None;
    let mut generation = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|x| x.as_millis() as u64)
        .unwrap_or(1);
    while !shutdown.load(Ordering::Acquire) {
        let mut changed = false;
        if let Ok(result) = asset_rx.try_recv() {
            if let Some(thread) = asset_thread.take() {
                let _ = thread.join();
            }
            let result = result.and_then(|asset| {
                insert(
                    &mut state.resources.robot_assets,
                    &asset.meta.clone(),
                    Arc::new(asset),
                )
            });
            let message = match result { Ok(()) => "Robot imported; description and compatibility diagnostics saved / 机器人已导入，描述与兼容诊断已保存".to_string(), Err(e) => e };
            if let Some(import) = &mut state.robot_import {
                import.phase = if state
                    .resources
                    .robot_assets
                    .contains_key(&import.reference.key())
                {
                    "completed"
                } else {
                    "failed"
                }
                .into();
                import.message = message.clone();
            }
            state.status = message;
            changed = true;
        }
        if let Some(runtime) = &mut supervisor {
            match runtime.poll() {
                Ok((events, exit)) => {
                    for event in events {
                        let event_job_id = event.job_id.clone();
                        if let Err(error) = apply_event(&mut state, event) {
                            state.status = error;
                        } else if state
                            .jobs
                            .get(&event_job_id)
                            .is_some_and(|j| j.phase.terminal())
                        {
                            handoff_guard.release_slot(now_unix_ns());
                        }
                        changed = true;
                    }
                    if let Some(reason) = exit {
                        runtime_stopped(&mut state, &reason, runtime.shutdown_confirmed());
                        handoff_guard.release_slot(now_unix_ns());
                        supervisor = None;
                        changed = true;
                    }
                }
                Err(error) => {
                    let (events, close_error) = runtime.close();
                    for event in events {
                        let event_job_id = event.job_id.clone();
                        if let Err(reason) = apply_event(&mut state, event) {
                            state.status = reason;
                        } else if state
                            .jobs
                            .get(&event_job_id)
                            .is_some_and(|j| j.phase.terminal())
                        {
                            handoff_guard.release_slot(now_unix_ns());
                        }
                    }
                    let confirmed = runtime.shutdown_confirmed();
                    runtime_stopped(
                        &mut state,
                        close_error.as_deref().unwrap_or(&error),
                        confirmed,
                    );
                    handoff_guard.release_slot(now_unix_ns());
                    if confirmed {
                        supervisor = None;
                    }
                    changed = true;
                }
            }
        }
        match incoming.recv_timeout(std::time::Duration::from_millis(20)) {
            Ok(intent) => {
                changed = true;
                let result = match intent {
                    RoboticsIntent::ImportRobot(request) => {
                        if asset_thread.is_some() { Err("A robot import is already running / 已有机器人正在导入".into()) }
                        else if state.resources.robot_assets.contains_key(&request.meta.reference.key()) { Err("Robot version is immutable; choose a new version / 机器人版本不可覆盖，请新建版本".into()) }
                        else {
                            state.robot_import = Some(RobotImportState {generation:state.revision+1,reference:request.meta.reference.clone(),phase:"validating".into(),message:"Checking URDF, resources and preview meshes off the UI thread / 后台检查URDF、资源和预览网格".into()});
                            let root=config.data_root.clone(); let tx=asset_tx.clone();
                            asset_thread=Some(std::thread::spawn(move || { let result=std::panic::catch_unwind(||robot_assets::import(&root,request)).unwrap_or_else(|_|Err("Robot import parser stopped unexpectedly / 机器人导入解析异常终止".into())); let _=tx.send(result); }));
                            state.status="Robot import queued / 机器人已提交导入".into(); Ok(())
                        }
                    }
                    RoboticsIntent::SetTaskArchived { task, archived } => {
                        let key = task.key();
                        if !state.resources.tasks.contains_key(&key) {
                            Err(format!("Unknown task version {key}"))
                        } else {
                            if archived {
                                state.resources.archived_tasks.insert(key.clone());
                            } else {
                                state.resources.archived_tasks.remove(&key);
                            }
                            state.status = if archived {
                                format!("Task {key} archived / 任务已归档")
                            } else {
                                format!("Task {key} restored / 任务已恢复")
                            };
                            Ok(())
                        }
                    }
                    RoboticsIntent::DeleteTask { task } => {
                        delete_task(&mut state, &task).map(|()| {
                            state.status = format!("Task {} deleted / 任务已删除", task.key());
                        })
                    }
                    RoboticsIntent::SetRobotArchived {asset,archived} => {
                        if !state.resources.robot_assets.contains_key(&asset.key()){Err("Unknown robot version".into())}
                        else {if archived{state.resources.archived_robot_assets.insert(asset.key());}else{state.resources.archived_robot_assets.remove(&asset.key());}
                            state.status=if archived{"Robot version archived; all files, configurations and historical task references retained / 机器人版本已归档，文件、配置及历史引用全部保留"}else{"Robot version restored / 机器人版本已恢复"}.into();Ok(())}
                    }
                    RoboticsIntent::DeleteRobotAsset { asset } => {
                        delete_robot_asset(&mut state, &asset).map(|()| {
                            state.status = format!("Robot {} deleted / 本体版本已删除", asset.key());
                        })
                    }
                    RoboticsIntent::UpdateRobotAssetMeta { asset, name, profile_id } => {
                        update_robot_asset_meta(&mut state, &asset, name, profile_id).map(|()| {
                            state.status = format!("Robot {} metadata updated / 本体元信息已更新", asset.key());
                        })
                    }
                    RoboticsIntent::RenameScene { scene, name } => {
                        rename_scene(&mut state, &scene, name).map(|()| {
                            state.status = format!("Scene {} renamed / 场景已重命名", scene.key());
                        })
                    }
                    RoboticsIntent::SetSceneArchived { scene, archived } => {
                        let key = scene.key();
                        if !state.resources.scenes.contains_key(&key) {
                            Err(format!("Unknown scene version {key}"))
                        } else {
                            if archived {
                                state.resources.archived_scenes.insert(key.clone());
                            } else {
                                state.resources.archived_scenes.remove(&key);
                            }
                            state.status = if archived {
                                format!("Scene {key} archived / 场景已归档")
                            } else {
                                format!("Scene {key} restored / 场景已恢复")
                            };
                            Ok(())
                        }
                    }
                    RoboticsIntent::DeleteScene { scene } => {
                        delete_scene(&mut state, &scene).map(|()| {
                            state.status = format!("Scene {} deleted / 场景已删除", scene.key());
                        })
                    }
                    RoboticsIntent::SaveAssemblyProject(project) => {
                        let key = project.meta.reference.key();
                        save_assembly_project(&mut state.resources, project).map(|()| {
                            state.status = format!("Assembly project {key} saved / 装配项目已保存");
                        })
                    }
                    RoboticsIntent::SetAssemblyProjectArchived { project, archived } => {
                        let key = project.key();
                        if !state.resources.assembly_projects.contains_key(&key) {
                            Err(format!("Unknown assembly project {key}"))
                        } else {
                            if archived {
                                state.resources.archived_assembly_projects.insert(key.clone());
                            } else {
                                state.resources.archived_assembly_projects.remove(&key);
                            }
                            state.status = if archived {
                                format!("Assembly project {key} archived / 装配项目已归档")
                            } else {
                                format!("Assembly project {key} restored / 装配项目已恢复")
                            };
                            Ok(())
                        }
                    }
                    RoboticsIntent::DeleteAssemblyProject { project } => {
                        delete_assembly_project(&mut state.resources, &project).map(|()| {
                            state.status = format!(
                                "Assembly project {} deleted / 装配项目已删除",
                                project.key()
                            );
                        })
                    }
                    RoboticsIntent::Refresh => {
                        state.worker_available = worker_configured(&config);
                        state.status = if state.worker_available { "Studio robotics resource snapshot refreshed; worker executable configured" } else { "Studio robotics resource snapshot refreshed; worker executable unavailable" }.into();
                        Ok(())
                    }
                    RoboticsIntent::StopJob(id) => {
                        handoff_guard.release_slot(now_unix_ns());
                        send_control(&mut supervisor, &mut state, &id, JobControl::Cancel)
                    }
                    RoboticsIntent::ControlJob { job_id, control } => {
                        send_control(&mut supervisor, &mut state, &job_id, control)
                    }
                    RoboticsIntent::SetSkillEnabled { skill_id, enabled } => {
                        set_skill_enabled(&mut state, &skill_id, enabled).map(|()| {
                            state.status = format!(
                                "Skill {skill_id} {}",
                                if enabled { "enabled" } else { "disabled" }
                            )
                        })
                    }
                    RoboticsIntent::RemoveSkill { skill_id } => {
                        remove_skill(&mut state, &skill_id).map(|()| {
                            state.status = format!("Skill {skill_id} removed; configuration revisions, history and files retained");
                        })
                    }
                    RoboticsIntent::SubmitJob(request) => {
                        match preflight(&state.resources, &request)
                            .and_then(|()| execution_ready(&state, &request))
                            .and_then(|()| require_validation(&state, &request))
                        {
                            Err(error) => Err(error),
                            Ok(validation) => {
                                generation += 1;
                                let id = format!("robotics-{generation}");
                                let owner_keys = controller_keys(&state.resources, &request);
                                let conflict = owner_keys
                                    .iter()
                                    .find_map(|robot| state.controller_owners.get(robot));
                                if let Some(owner) = conflict {
                                    Err(format!("Robot controller is owned by {owner}"))
                                } else if let Err(error) = enforce_whole_body_handoff(
                                    &state.resources,
                                    &request,
                                    &mut handoff_guard,
                                    now_unix_ns(),
                                ) {
                                    Err(error)
                                } else {
                                    let available = state.worker_available;
                                    let job = JobRecord {
                                        id: id.clone(),
                                        generation,
                                        request: request.clone(),
                                        phase: if available {
                                            JobPhase::Starting
                                        } else {
                                            JobPhase::Unavailable
                                        },
                                        progress: None,
                                        message: if available {
                                            "Waiting for worker start"
                                        } else {
                                            "Studio simulation worker is not configured"
                                        }
                                        .into(),
                                        log_path: Some(config.data_root.join("logs/runtime.log")),
                                        success: None,
                                        evidence: Value::Null,
                                    };
                                    state.jobs.insert(id.clone(), job);
                                    if available {
                                        if request.operation == JobOperation::LoadScene {
                                            state.scene_generation = generation;
                                        }
                                        if matches!(
                                            request.operation,
                                            JobOperation::LoadModel | JobOperation::UnloadModel
                                        ) {
                                            if let Some(reference) = &request.model {
                                                accept_resource_event(
                                                    &mut state.resource_generations,
                                                    "model",
                                                    reference,
                                                    generation,
                                                );
                                            }
                                        }
                                        if matches!(
                                            request.operation,
                                            JobOperation::LoadSkill | JobOperation::UnloadSkill
                                        ) {
                                            if let Some(reference) = &request.skill {
                                                accept_resource_event(
                                                    &mut state.resource_generations,
                                                    "skill",
                                                    reference,
                                                    generation,
                                                );
                                            }
                                        }
                                        for robot in owner_keys {
                                            state.controller_owners.insert(robot, id.clone());
                                        }
                                        let worker_request = WorkerRequest {
                                            protocol_version: PROTOCOL_VERSION,
                                            runtime_version: config.runtime_version.clone(),
                                            request_id: id.clone(),
                                            job_id: id.clone(),
                                            generation,
                                            data_root: config.data_root.clone(),
                                            request,
                                            resources: state.resources.worker_resources(),
                                            validation,
                                        };
                                        let sent = (|| {
                                            preflight(&state.resources, &worker_request.request)?;
                                            execution_ready(&state, &worker_request.request)?;
                                            if supervisor.is_none() {
                                                supervisor = Some(Supervisor::start(&config)?);
                                            }
                                            supervisor.as_mut().unwrap().send(
                                                &WorkerCommand::Submit {
                                                    request: worker_request,
                                                },
                                            )
                                        })();
                                        if let Err(error) = sent {
                                            if let Some(job) = state.jobs.get_mut(&id) {
                                                job.phase = JobPhase::Failed;
                                                job.message = error;
                                            }
                                            state.controller_owners.retain(|_, owner| owner != &id);
                                            handoff_guard.release_slot(now_unix_ns());
                                        }
                                    }
                                    state.status =
                                        "Execution request recorded; inspect the job outcome"
                                            .into();
                                    Ok(())
                                }
                            }
                        }
                    }
                    resource => save_resource(&mut state.resources, resource)
                        .map(|()| state.status = "Resource version saved".into()),
                };
                if let Err(error) = result {
                    state.status = error;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if changed {
            state.revision += 1;
            if let Err(error) = persist(&config, &state) {
                state.status = format!("Store write failed: {error}");
            }
            if outgoing.send(state.clone()).is_err() {
                break;
            }
        }
    }
    if let Some(mut runtime) = supervisor.take() {
        let (events, error) = runtime.close();
        for event in events {
            if let Err(error) = apply_event(&mut state, event) {
                state.status = error;
            }
        }
        runtime_stopped(
            &mut state,
            error
                .as_deref()
                .unwrap_or("Studio runtime shut down; unfinished jobs have no completion receipt"),
            runtime.shutdown_confirmed(),
        );
        state.revision += 1;
        if let Err(error) = persist(&config, &state) {
            state.status = format!("Shutdown state write failed: {error}");
        }
        let _ = outgoing.send(state.clone());
    }
    // Stop the robot controller first; asset copy/CPU parsing never delays Owner.close.
    if let Some(thread) = asset_thread.take() {
        let _ = thread.join();
        if let Ok(result) = asset_rx.try_recv() {
            let result = result.and_then(|asset| {
                insert(
                    &mut state.resources.robot_assets,
                    &asset.meta.clone(),
                    Arc::new(asset),
                )
            });
            if let Some(import) = &mut state.robot_import {
                import.phase = if result.is_ok() {
                    "completed"
                } else {
                    "failed"
                }
                .into();
                import.message = result.err().unwrap_or_else(|| "Robot imported".into());
            }
            state.revision += 1;
            let _ = persist(&config, &state);
            let _ = outgoing.send(state.clone());
        }
    }
}

fn worker_configured(config: &RuntimeConfig) -> bool {
    config.data_root.is_absolute()
        && config.worker_root.is_absolute()
        && config.worker_root.is_dir()
        && config
            .worker_program
            .as_ref()
            .is_some_and(|p| p.is_absolute() && p.is_file())
}

fn runtime_stopped(state: &mut RoboticsSnapshot, reason: &str, shutdown_confirmed: bool) {
    state.status = reason.into();
    state.loaded_scene = None;
    state.loaded_models.clear();
    state.loaded_skills.clear();
    state.resource_generations.clear();
    state.validations.clear();
    state.latest_frame = None;
    for job in state.jobs.values_mut().filter(|j| !j.phase.terminal()) {
        job.phase = JobPhase::Failed;
        job.success = None;
        job.message = reason.into();
    }
    if shutdown_confirmed {
        state.controller_owners.clear();
    } else {
        state.status.push_str("; Owner shutdown remains unconfirmed; restart the Studio runtime after confirming the prior controller has stopped");
    }
}

fn send_control(
    supervisor: &mut Option<Supervisor>,
    state: &mut RoboticsSnapshot,
    id: &str,
    control: JobControl,
) -> Result<(), String> {
    let job = state.jobs.get_mut(id).ok_or("Unknown job")?;
    let runtime = supervisor
        .as_mut()
        .ok_or("No active Studio simulation runtime")?;
    runtime.send(&WorkerCommand::Control {
        protocol_version: PROTOCOL_VERSION,
        request_id: format!("{}-control-{}", id, state.revision),
        job_id: id.into(),
        generation: job.generation,
        control,
    })?;
    // Sending a command is not engine acknowledgement. Preserve the observed
    // phase until the original execution emits a terminal event; a rejection
    // must not leave an otherwise running job labelled Cancelling.
    state.status = "Control request sent; waiting for runtime observation".into();
    Ok(())
}

#[cfg(test)]
#[path = "service_real_worker_tests.rs"]
mod real_worker_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn unopened_robotics_pages_do_not_start_or_write_a_service() {
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tmp/robotics-verification/lazy-service");
        fs::create_dir_all(&scratch).unwrap();
        let directory = tempfile::Builder::new().prefix("lazy-").tempdir_in(scratch).unwrap();
        let root = directory.path().join("unopened-robotics");
        let config = RuntimeConfig {
            data_root: root.clone(),
            ..Default::default()
        };
        let mut service = RoboticsService::deferred(config);
        service.poll();
        assert!(service.thread.is_none());
        assert!(!root.exists());
        service.request_start();
        service.poll();
        assert!(service.thread.is_some());
        service.shutdown();
        assert!(service.thread.is_none());
        assert!(service.pending_config.is_none());
        service.poll();
        assert!(
            service.thread.is_none(),
            "shutdown must not restart the service"
        );
    }
    fn meta(id: &str) -> ResourceMeta {
        ResourceMeta {
            reference: ResourceRef {
                id: id.into(),
                version: 1,
            },
            name: id.into(),
            description: "example".into(),
        }
    }
    fn contract() -> RobotContract {
        RobotContract {
            robot_profile: "g1-historical-29-fixed".into(),
            base_mode: BaseMode::Fixed,
            action_schema: "arm-16-v1".into(),
            observation_schema: "3cam-v1".into(),
            physics_profile: "fixed-v1".into(),
            sensor_profile: "3cam-v1".into(),
        }
    }
    fn store() -> ResourceStore {
        let mut store = ResourceStore::default();
        save_resource(
            &mut store,
            RoboticsIntent::SaveDevice(DeviceDefinition {
                meta: meta("g1"),
                contract: contract(),
                configuration: Value::Null,
                readiness: "simulation".into(),
            }),
        )
        .unwrap();
        save_resource(
            &mut store,
            RoboticsIntent::SaveScene(SceneDefinition {
                meta: meta("table"),
                principal_device: meta("g1").reference,
                contract: contract(),
                simulator: SimulatorBackend::Mujoco,
                layout: Value::Null,
                props: Value::Null,
                robot_initial_pose: RobotInitialPose::default(),
                builtin_sample: false,
            }),
        )
        .unwrap();
        store
    }
    fn task() -> TaskDefinition {
        TaskDefinition {
            meta: meta("pick"),
            scene: meta("table").reference,
            contract: contract(),
            call_schema: serde_json::json!({"type":"object"}),
            conditions: SuccessConditions::default(),
            configuration: Value::Null,
        }
    }
    fn request() -> JobRequest {
        JobRequest {
            operation: JobOperation::LoadScene,
            task: None,
            scene: Some(meta("table").reference),
            model: None,
            dataset: None,
            skill: None,
            orchestration: None,
            robot_id: None,
            agent: None,
            parameters: Value::Null,
        }
    }
    fn model_fixture(
        manifest: Option<Value>,
        config: Option<Value>,
    ) -> (tempfile::TempDir, ModelRecord) {
        let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tmp/robotics-verification/model-metadata-tests");
        std::fs::create_dir_all(&scratch).unwrap();
        let directory = tempfile::tempdir_in(scratch).unwrap();
        for (name, value) in [("act-contract.json", manifest), ("config.json", config)] {
            if let Some(value) = value {
                std::fs::write(
                    directory.path().join(name),
                    serde_json::to_vec(&value).unwrap(),
                )
                .unwrap();
            }
        }
        let record = ModelRecord {
            meta: meta("imported"),
            contract: contract(),
            path: directory.path().to_path_buf(),
            source_job: None,
            training_step: None,
            provenance: serde_json::json!({"task":{"id":"pick","version":1},"imported":true,
                "execution":{"user_note":"retain"}}),
        };
        (directory, record)
    }
    fn diagnostic_manifest() -> Value {
        serde_json::json!({"schema":"dorobot.g1-act-baseline.v1","diagnostic_only":true,
            "sampling_scope":{"kind":"single-training-episode-overfit","episode_ids":["actual-episode-123"],"frame_count":123},
            "training_step":4000})
    }
    fn act_config() -> Value {
        serde_json::json!({"type":"act","chunk_size":100,"n_action_steps":2})
    }
    #[test]
    fn imported_act_metadata_retains_actual_diagnostic_scope_without_loading_or_altering_source() {
        let (directory, record) = model_fixture(Some(diagnostic_manifest()), Some(act_config()));
        let source = std::fs::read(directory.path().join("act-contract.json")).unwrap();
        // A directory here also proves inspection does not attempt to open weights.
        std::fs::create_dir(directory.path().join("model.safetensors")).unwrap();
        let mut store = ResourceStore::default();
        save_resource(&mut store, RoboticsIntent::ImportModel(record)).unwrap();
        let saved = &store.models["imported@1"];
        assert_eq!(saved.training_step, Some(4000));
        assert_eq!(saved.provenance["provider"], "act");
        assert_eq!(saved.provenance["diagnostic_only"], true);
        assert_eq!(
            saved.provenance["sampling_scope"]["episode_ids"],
            serde_json::json!(["actual-episode-123"])
        );
        assert_eq!(saved.provenance["sampling_scope"]["frame_count"], 123);
        assert_eq!(saved.provenance["execution"]["chunk_size"], 100);
        assert_eq!(saved.provenance["execution"]["source_n_action_steps"], 2);
        assert_eq!(saved.provenance["execution"]["user_note"], "retain");
        assert_eq!(saved.provenance["task"]["id"], "pick");
        assert!(saved.provenance.get("ready").is_none());
        assert_eq!(
            std::fs::read(directory.path().join("act-contract.json")).unwrap(),
            source
        );
    }
    #[test]
    fn malformed_or_missing_act_metadata_never_creates_a_model_record() {
        let valid = diagnostic_manifest();
        let mut cases = vec![(None, Some(act_config())), (Some(valid.clone()), None)];
        for (field, value) in [
            ("diagnostic_only", Value::Null),
            ("diagnostic_only", false.into()),
            ("diagnostic_only", "true".into()),
            ("training_step", (-1).into()),
            (
                "sampling_scope",
                serde_json::json!({"kind":"single-training-episode-overfit","episode_ids":[42]}),
            ),
            (
                "sampling_scope",
                serde_json::json!({"kind":"single-training-episode-overfit","episode_ids":[]}),
            ),
        ] {
            let mut manifest = valid.clone();
            manifest[field] = value;
            cases.push((Some(manifest), Some(act_config())));
        }
        let mut missing_flag = valid.clone();
        missing_flag
            .as_object_mut()
            .unwrap()
            .remove("diagnostic_only");
        cases.push((Some(missing_flag), Some(act_config())));
        for (field, value) in [
            ("chunk_size", true.into()),
            ("n_action_steps", 101.into()),
            ("n_action_steps", "2".into()),
            ("chunk_size", 0.into()),
            ("type", "smolvla".into()),
        ] {
            let mut config = act_config();
            config[field] = value;
            cases.push((Some(valid.clone()), Some(config)));
        }
        for (manifest, config) in cases {
            let (_directory, record) = model_fixture(manifest, config);
            let mut store = ResourceStore::default();
            assert!(save_resource(&mut store, RoboticsIntent::ImportModel(record)).is_err());
            assert!(store.models.is_empty());
        }
    }
    #[test]
    fn import_metadata_is_bounded_and_unknown_sources_are_not_classified_as_act() {
        for config in [None, Some(serde_json::json!({"type":"smolvla"}))] {
            let (_directory, record) = model_fixture(None, config);
            let saved = imported_model_metadata(record).unwrap();
            assert_eq!(saved.provenance["provider"], "unknown");
            assert!(saved.provenance.get("diagnostic_only").is_none());
        }
        for name in ["act-contract.json", "config.json"] {
            let (directory, record) =
                model_fixture(Some(diagnostic_manifest()), Some(act_config()));
            std::fs::write(
                directory.path().join(name),
                vec![b' '; MODEL_METADATA_LIMIT as usize + 1],
            )
            .unwrap();
            assert!(imported_model_metadata(record)
                .unwrap_err()
                .contains("1 MiB"));
        }
        let (directory, record) = model_fixture(Some(diagnostic_manifest()), Some(act_config()));
        std::fs::write(directory.path().join("act-contract.json"), b"{broken").unwrap();
        assert!(imported_model_metadata(record)
            .unwrap_err()
            .contains("Invalid model metadata"));
    }
    #[test]
    fn task_save_creates_same_version_skill_atomically_and_versions_are_immutable() {
        let mut store = store();
        save_resource(&mut store, RoboticsIntent::SaveTask(task())).unwrap();
        assert_eq!(
            store.skill_definitions["task.pick@1"].task,
            meta("pick").reference
        );
        let mut changed = task();
        changed.meta.description = "Changed".into();
        assert!(save_resource(&mut store, RoboticsIntent::SaveTask(changed)).is_err());
        assert_eq!(store.tasks["pick@1"].meta.description, "example");
        assert_eq!(
            store.skill_definitions["task.pick@1"].meta.description,
            "example"
        );
    }
    #[test]
    fn incompatible_fixed_and_floating_contracts_are_rejected() {
        let mut store = store();
        let mut task = task();
        task.contract.base_mode = BaseMode::Floating;
        let error = save_resource(&mut store, RoboticsIntent::SaveTask(task)).unwrap_err();
        assert!(error.contains("base_mode"));
        assert!(store.tasks.is_empty());
        assert!(store.skill_definitions.is_empty());
    }
    #[test]
    fn thresholds_require_observable_positive_values_and_preserve_approved_defaults() {
        let mut store = store();
        let mut task = task();
        assert_eq!(task.conditions.timeout_sim_s, 30.0);
        assert_eq!(task.conditions.xy_tolerance_mm, 30.0);
        assert_eq!(task.conditions.minimum_lift_mm, 35.0);
        assert_eq!(task.conditions.continuous_stable_s, 0.3);
        assert_eq!(task.conditions.maximum_penetration_mm, 2.0);
        task.conditions.timeout_sim_s = f64::NAN;
        assert!(save_resource(&mut store, RoboticsIntent::SaveTask(task)).is_err());
    }
    fn snapshot() -> RoboticsSnapshot {
        let mut state = RoboticsSnapshot {
            resources: store(),
            ..Default::default()
        };
        state.jobs.insert(
            "job".into(),
            JobRecord {
                id: "job".into(),
                generation: 2,
                request: request(),
                phase: JobPhase::Starting,
                progress: None,
                message: String::new(),
                log_path: None,
                success: None,
                evidence: Value::Null,
            },
        );
        state.controller_owners.insert("g1@1".into(), "job".into());
        state
    }
    fn event(generation: u64, payload: WorkerPayload) -> WorkerEvent {
        WorkerEvent {
            protocol_version: PROTOCOL_VERSION,
            request_id: "job".into(),
            job_id: "job".into(),
            generation,
            payload,
        }
    }
    #[test]
    fn terminal_stop_uncertainty_keeps_evidence_and_lock_until_owner_shutdown() {
        for kind in ["failed", "cancelled"] {
            let mut state = snapshot();
            let evidence = serde_json::json!({"stop_confirmed":false,"trace":[{"result":{"success":false}}],
                "session_path":"fixture/session.json","transport_evidence_dir":"fixture/trace"});
            let receipt: WorkerEvent = serde_json::from_value(serde_json::json!({
                "protocol_version":1,"request_id":"job","job_id":"job","generation":2,
                "event":kind,"message":"CPU fixture stop error","evidence":evidence
            }))
            .unwrap();
            apply_event(&mut state, receipt).unwrap();
            assert!(state.jobs["job"].phase.terminal());
            assert_eq!(state.jobs["job"].evidence, evidence);
            assert_eq!(
                state.controller_owners.get("g1@1").map(String::as_str),
                Some("job")
            );
            assert!(state.jobs["job"]
                .message
                .contains("restart the Studio runtime"));
            assert!(execution_ready(&state, &request())
                .unwrap_err()
                .contains("Owner stop remains unconfirmed"));
            // A duplicate terminal receipt cannot replace uncertainty or unlock it.
            apply_event(
                &mut state,
                event(
                    2,
                    WorkerPayload::Completed {
                        success: None,
                        evidence: serde_json::json!({"stop_confirmed":true}),
                        message: "late".into(),
                    },
                ),
            )
            .unwrap();
            runtime_stopped(
                &mut state,
                "Parent exited without Owner close receipt",
                false,
            );
            assert!(!state.controller_owners.is_empty());
            assert_eq!(state.jobs["job"].evidence, evidence);
            runtime_stopped(&mut state, "Owner shutdown confirmed", true);
            assert!(state.controller_owners.is_empty());
        }
    }
    #[test]
    fn old_failed_json_and_confirmed_stop_keep_existing_release_behavior() {
        for evidence in [
            None,
            Some(serde_json::json!({})),
            Some(serde_json::json!({"stop_confirmed":true})),
        ] {
            let mut state = snapshot();
            let mut encoded = serde_json::json!({"protocol_version":1,"request_id":"job","job_id":"job",
                "generation":2,"event":"failed","message":"CPU fixture failed"});
            if let Some(evidence) = evidence {
                encoded["evidence"] = evidence;
            }
            let event: WorkerEvent = serde_json::from_value(encoded).unwrap();
            apply_event(&mut state, event).unwrap();
            assert_eq!(state.jobs["job"].phase, JobPhase::Failed);
            assert!(state.controller_owners.is_empty());
        }
    }
    #[test]
    fn ack_and_completion_do_not_imply_load_or_business_success_and_stale_updates_drop() {
        let mut state = snapshot();
        apply_event(
            &mut state,
            event(
                1,
                WorkerPayload::Completed {
                    success: Some(true),
                    evidence: Value::Null,
                    message: "stale".into(),
                },
            ),
        )
        .unwrap();
        assert_eq!(state.jobs["job"].phase, JobPhase::Starting);
        apply_event(
            &mut state,
            event(
                2,
                WorkerPayload::Started {
                    message: "accepted".into(),
                },
            ),
        )
        .unwrap();
        assert_eq!(state.jobs["job"].success, None);
        assert!(state.loaded_scene.is_none());
        apply_event(
            &mut state,
            event(
                2,
                WorkerPayload::Completed {
                    success: None,
                    evidence: Value::Null,
                    message: "finished".into(),
                },
            ),
        )
        .unwrap();
        assert_eq!(state.jobs["job"].success, None);
        assert!(state.loaded_scene.is_none());
        assert!(state.controller_owners.is_empty());
        apply_event(
            &mut state,
            event(
                2,
                WorkerPayload::SceneLoaded {
                    scene: meta("table").reference,
                },
            ),
        )
        .unwrap();
        assert!(state.loaded_scene.is_some());
    }
    #[test]
    fn rejected_control_preserves_live_execution_and_original_completion_is_still_required() {
        let mut state = snapshot();
        state.jobs.get_mut("job").unwrap().phase = JobPhase::Running;
        state.jobs.get_mut("job").unwrap().message = "Training is active".into();
        state.jobs.get_mut("job").unwrap().evidence = serde_json::json!({"checkpoint_saved":true});
        state.loaded_scene = Some(meta("table").reference);
        let before = serde_json::to_value(&state.jobs["job"]).unwrap();
        let owners = state.controller_owners.clone();
        let mut rejected = event(
            2,
            WorkerPayload::ControlRejected {
                message: "No resident engine supports Home during offline training".into(),
            },
        );
        rejected.request_id = "job-control-7".into();
        apply_event(&mut state, rejected).unwrap();
        assert_eq!(serde_json::to_value(&state.jobs["job"]).unwrap(), before);
        assert_eq!(state.controller_owners, owners);
        assert!(state.loaded_scene.is_some());
        assert!(state.status.contains("job-control-7"));
        apply_event(
            &mut state,
            event(
                2,
                WorkerPayload::Completed {
                    success: None,
                    evidence: serde_json::json!({"checkpoint_saved":true,"training_step":2}),
                    message: "Training finished".into(),
                },
            ),
        )
        .unwrap();
        assert_eq!(state.jobs["job"].phase, JobPhase::Completed);
        assert_eq!(state.jobs["job"].success, None);
        assert!(state.controller_owners.is_empty());
    }
    #[test]
    fn rejected_controls_require_same_job_generation_and_do_not_rewrite_finished_results() {
        let mut state = snapshot();
        state.status = "Current operation".into();
        apply_event(
            &mut state,
            event(
                1,
                WorkerPayload::ControlRejected {
                    message: "Stale cancellation".into(),
                },
            ),
        )
        .unwrap();
        assert_eq!(state.status, "Current operation");
        apply_event(
            &mut state,
            event(
                2,
                WorkerPayload::Completed {
                    success: Some(true),
                    evidence: serde_json::json!({"measured":true}),
                    message: "Done".into(),
                },
            ),
        )
        .unwrap();
        let before = serde_json::to_value(&state.jobs["job"]).unwrap();
        let mut rejected = event(
            2,
            WorkerPayload::ControlRejected {
                message: "Already finished".into(),
            },
        );
        rejected.request_id = "job-control-8".into();
        apply_event(&mut state, rejected).unwrap();
        assert_eq!(serde_json::to_value(&state.jobs["job"]).unwrap(), before);
        assert!(state.status.contains("Already finished"));
    }
    #[test]
    fn control_request_cannot_fail_or_complete_the_original_execution() {
        let mut state = snapshot();
        state.jobs.get_mut("job").unwrap().phase = JobPhase::Running;
        for payload in [
            WorkerPayload::Failed {
                message: "Control failed".into(),
                evidence: Value::Null,
            },
            WorkerPayload::Cancelled {
                message: "Control rejected".into(),
                evidence: Value::Null,
            },
            WorkerPayload::Completed {
                success: Some(true),
                evidence: Value::Null,
                message: "Control accepted".into(),
            },
        ] {
            let mut wrong_request = event(2, payload);
            wrong_request.request_id = "job-control-9".into();
            assert!(apply_event(&mut state, wrong_request).is_err());
            assert_eq!(state.jobs["job"].phase, JobPhase::Running);
            assert!(!state.controller_owners.is_empty());
        }
        apply_event(
            &mut state,
            event(
                2,
                WorkerPayload::Failed {
                    message: "Actual worker failed".into(),
                    evidence: Value::Null,
                },
            ),
        )
        .unwrap();
        assert_eq!(state.jobs["job"].phase, JobPhase::Failed);
        assert!(state.controller_owners.is_empty());
        let encoded = serde_json::json!({"protocol_version":1,"request_id":"job-control-9", "job_id":"job", "generation":2,
            "event":"control_rejected","message":"No active operation"});
        let decoded: WorkerEvent = serde_json::from_value(encoded).unwrap();
        assert!(matches!(
            decoded.payload,
            WorkerPayload::ControlRejected { .. }
        ));
    }
    #[test]
    fn canonical_robot_owner_is_inferred_without_ui_supplied_owner() {
        assert_eq!(
            controller_keys(&store(), &request()),
            vec!["g1".to_string()]
        );
        let mut aliased = request();
        aliased.robot_id = Some("another-alias".into());
        assert_eq!(controller_keys(&store(), &aliased), vec!["g1".to_string()]);
        let mut invalid = request();
        invalid.scene = None;
        assert!(preflight(&store(), &invalid).is_err());
    }
    #[test]
    fn worker_json_round_trip_preserves_tagged_stream_contract() {
        let command = WorkerCommand::Control {
            protocol_version: 1,
            request_id: "request".into(),
            job_id: "job".into(),
            generation: 7,
            control: JobControl::CaptureDiscard,
        };
        let value = serde_json::to_value(&command).unwrap();
        assert_eq!(value["command"], "control");
        assert_eq!(value["control"], "capture_discard");
        assert!(serde_json::from_value::<WorkerCommand>(value).is_ok());
    }
    #[test]
    fn execution_requires_receipt_for_the_same_frozen_agent_and_dependencies() {
        let mut state = snapshot();
        save_resource(&mut state.resources, RoboticsIntent::SaveTask(task())).unwrap();
        let instance = SkillInstance {
            meta: meta("native-home"),
            definition: ResourceRef {
                id: "task.pick".into(),
                version: 1,
            },
            device: meta("g1").reference,
            model: None,
            enabled: true,
            arguments: serde_json::json!({"operation":"home"}),
        };
        save_resource(&mut state.resources, RoboticsIntent::SaveSkill(instance)).unwrap();
        let agent = AgentDefinition {
            meta: meta("agent"),
            provider: "openai-compatible".into(),
            endpoint: "http://localhost:1234/v1".into(),
            model: "configured-model".into(),
            system_prompt: "Use allowed skills".into(),
            skills: vec![meta("native-home").reference],
            parameters: Value::Null,
        };
        save_resource(
            &mut state.resources,
            RoboticsIntent::SaveAgent(agent.clone()),
        )
        .unwrap();
        let frozen = validation_context(
            &state.resources,
            ValidationKind::Agent,
            &agent.meta.reference,
        )
        .unwrap();
        let mut execute = request();
        execute.operation = JobOperation::TestAgent;
        execute.agent = Some(agent.meta.reference.clone());
        assert!(require_validation(&state, &execute).is_err());
        state.validations.insert(
            "validation".into(),
            ValidationReceipt {
                id: "validation".into(),
                kind: ValidationKind::Agent,
                subject: agent.meta.reference.clone(),
                subject_fingerprint: frozen.fingerprint,
                valid: true,
                message: "checked".into(),
                issues: Vec::new(),
            },
        );
        execute.parameters = serde_json::json!({"validation_id":"validation"});
        assert!(require_validation(&state, &execute).is_ok());
        let mut revised = agent;
        revised.meta.reference.version = 2;
        revised.system_prompt = "Revised instruction".into();
        save_resource(
            &mut state.resources,
            RoboticsIntent::SaveAgent(revised.clone()),
        )
        .unwrap();
        execute.agent = Some(revised.meta.reference);
        assert!(require_validation(&state, &execute)
            .unwrap_err()
            .contains("different frozen"));
    }
    fn skill_lifecycle_fixture() -> (RoboticsSnapshot, Vec<JobRequest>) {
        let mut state = RoboticsSnapshot {
            resources: store(),
            ..Default::default()
        };
        save_resource(&mut state.resources, RoboticsIntent::SaveTask(task())).unwrap();
        let skill = SkillInstance {
            meta: meta("home"),
            definition: meta("task.pick").reference,
            device: meta("g1").reference,
            model: None,
            enabled: true,
            arguments: serde_json::json!({"operation":"home"}),
        };
        save_resource(
            &mut state.resources,
            RoboticsIntent::SaveSkill(skill.clone()),
        )
        .unwrap();
        state.loaded_scene = Some(meta("table").reference);
        state.loaded_skills.insert(
            "home@1".into(),
            LoadedSkill {
                skill: skill.meta.reference.clone(),
                generation: 1,
                job_id: "fixture-load".into(),
                model: None,
            },
        );
        save_resource(
            &mut state.resources,
            RoboticsIntent::SaveAgent(AgentDefinition {
                meta: meta("agent"),
                provider: "fixture".into(),
                endpoint: "unused".into(),
                model: "fixture".into(),
                system_prompt: String::new(),
                skills: vec![skill.meta.reference.clone()],
                parameters: serde_json::json!({}),
            }),
        )
        .unwrap();
        save_resource(
            &mut state.resources,
            RoboticsIntent::SaveOrchestration(OrchestrationDefinition {
                meta: meta("sequence"),
                steps: vec![OrchestrationStep {
                    skill: skill.meta.reference.clone(),
                    arguments: serde_json::json!({}),
                    simulation_stub: false,
                }],
                parameters: serde_json::json!({}),
            }),
        )
        .unwrap();
        let mut direct = request();
        direct.operation = JobOperation::InvokeSkill;
        direct.skill = Some(skill.meta.reference);
        let mut requests = vec![direct];
        for (kind, subject, operation) in [
            (
                ValidationKind::Agent,
                meta("agent").reference,
                JobOperation::TestAgent,
            ),
            (
                ValidationKind::Orchestration,
                meta("sequence").reference,
                JobOperation::RunOrchestration,
            ),
        ] {
            let context = validation_context(&state.resources, kind, &subject).unwrap();
            let id = subject.key();
            state.validations.insert(
                id.clone(),
                ValidationReceipt {
                    id: id.clone(),
                    kind,
                    subject: subject.clone(),
                    subject_fingerprint: context.fingerprint,
                    valid: true,
                    message: "CPU fixture".into(),
                    issues: vec![],
                },
            );
            let mut execute = request();
            execute.operation = operation;
            execute.parameters = serde_json::json!({"validation_id":id});
            if kind == ValidationKind::Agent {
                execute.agent = Some(subject);
            } else {
                execute.orchestration = Some(subject);
            }
            requests.push(execute);
        }
        (state, requests)
    }
    #[test]
    fn removal_requires_stopped_unloaded_disabled_and_latest_dependency_revisions() {
        let (mut state, requests) = skill_lifecycle_fixture();
        let blockers = state.skill_removal_blockers("home").join("; ");
        for reason in [
            "Unload skill home@1",
            "Disable skill home",
            "Agent agent@1",
            "orchestration sequence@1",
        ] {
            assert!(blockers.contains(reason), "{blockers}");
        }
        assert!(remove_skill(&mut state, "home").is_err());
        state.loaded_skills.clear();
        set_skill_enabled(&mut state, "home", false).unwrap();
        let mut agent = state.resources.agents["agent@1"].clone();
        agent.meta.reference.version = 2;
        agent.skills.clear();
        save_resource(&mut state.resources, RoboticsIntent::SaveAgent(agent)).unwrap();
        let mut sequence = state.resources.orchestrations["sequence@1"].clone();
        sequence.meta.reference.version = 2;
        sequence.steps.clear();
        save_resource(
            &mut state.resources,
            RoboticsIntent::SaveOrchestration(sequence),
        )
        .unwrap();
        assert!(state.skill_removal_blockers("home").is_empty());
        // An active job still protects the historical Agent/sequence version it actually uses.
        for request in requests {
            for phase in [
                JobPhase::Queued,
                JobPhase::Starting,
                JobPhase::Running,
                JobPhase::Cancelling,
            ] {
                state.jobs.insert(
                    "old-config".into(),
                    JobRecord {
                        id: "old-config".into(),
                        generation: 1,
                        request: request.clone(),
                        phase,
                        progress: None,
                        message: String::new(),
                        log_path: None,
                        success: None,
                        evidence: Value::Null,
                    },
                );
                assert!(remove_skill(&mut state, "home")
                    .unwrap_err()
                    .contains("old-config"));
            }
        }
        state.jobs.get_mut("old-config").unwrap().phase = JobPhase::Cancelled;
        remove_skill(&mut state, "home").unwrap();
        assert!(state.resources.removed_skill_ids.contains("home"));
        assert!(state.resources.agents.contains_key("agent@1"));
        assert!(state.resources.orchestrations.contains_key("sequence@1"));
        assert!(state.jobs.contains_key("old-config"));
    }
    #[test]
    fn removed_ids_cannot_revive_and_leave_files_and_immutable_records_intact() {
        let (mut state, requests) = skill_lifecycle_fixture();
        state.loaded_skills.clear();
        state.resources.agents.clear();
        state.resources.orchestrations.clear();
        set_skill_enabled(&mut state, "home", false).unwrap();
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tmp/robotics-verification/skill-removal");
        fs::create_dir_all(&directory).unwrap();
        let weights = directory.join("weights.fixture");
        let data = directory.join("dataset.fixture");
        fs::write(&weights, b"original model").unwrap();
        fs::write(&data, b"original data").unwrap();
        let records = serde_json::to_value(&state.resources.skill_instances).unwrap();
        remove_skill(&mut state, "home").unwrap();
        assert_eq!(fs::read(weights).unwrap(), b"original model");
        assert_eq!(fs::read(data).unwrap(), b"original data");
        assert_eq!(
            serde_json::to_value(&state.resources.skill_instances).unwrap(),
            records
        );
        assert!(!state.resources.skill_is_enabled(&meta("home").reference));
        assert!(set_skill_enabled(&mut state, "home", true)
            .unwrap_err()
            .contains("removed"));
        let mut revision = state.resources.skill_instances["home@1"].clone();
        revision.meta.reference.version = 2;
        revision.enabled = true;
        assert!(
            save_resource(&mut state.resources, RoboticsIntent::SaveSkill(revision))
                .unwrap_err()
                .contains("removed")
        );
        for operation in [
            JobOperation::LoadSkill,
            JobOperation::InvokeSkill,
            JobOperation::UnloadSkill,
        ] {
            let mut request = requests[0].clone();
            request.operation = operation;
            assert!(preflight(&state.resources, &request)
                .unwrap_err()
                .contains("removed"));
        }
        let (prior, nested_requests) = skill_lifecycle_fixture();
        for intent in [
            RoboticsIntent::SaveAgent(prior.resources.agents["agent@1"].clone()),
            RoboticsIntent::SaveOrchestration(prior.resources.orchestrations["sequence@1"].clone()),
        ] {
            assert!(save_resource(&mut state.resources, intent)
                .unwrap_err()
                .contains("Removed"));
        }
        state.resources.agents = prior.resources.agents;
        state.resources.orchestrations = prior.resources.orchestrations;
        for request in nested_requests {
            assert!(preflight(&state.resources, &request)
                .unwrap_err()
                .contains("removed"));
        }
        let encoded = serde_json::to_value(&state.resources).unwrap();
        let restored: ResourceStore = serde_json::from_value(encoded).unwrap();
        assert!(restored.removed_skill_ids.contains("home"));
    }
    #[test]
    fn legacy_resources_without_removal_field_are_compatible() {
        let (state, _) = skill_lifecycle_fixture();
        let mut encoded = serde_json::to_value(&state.resources).unwrap();
        encoded.as_object_mut().unwrap().remove("removed_skill_ids");
        let restored: ResourceStore = serde_json::from_value(encoded).unwrap();
        assert!(restored.removed_skill_ids.is_empty());
        assert!(restored.skill_is_enabled(&meta("home").reference));
    }
    #[test]
    fn activation_blocks_old_loaded_references_and_validated_agent_and_sequence() {
        let (mut state, requests) = skill_lifecycle_fixture();
        for request in &requests {
            preflight(&state.resources, request).unwrap();
            execution_ready(&state, request).unwrap();
            require_validation(&state, request).unwrap();
        }
        let immutable = serde_json::to_value(&state.resources.skill_instances).unwrap();
        let loaded = serde_json::to_value(&state.loaded_skills).unwrap();
        set_skill_enabled(&mut state, "home", false).unwrap();
        for request in &requests {
            assert!(preflight(&state.resources, request).is_err());
            assert!(execution_ready(&state, request)
                .unwrap_err()
                .contains("disabled"));
            // A receipt still proves the frozen configuration, never current permission.
            require_validation(&state, request).unwrap();
        }
        assert_eq!(
            serde_json::to_value(&state.resources.skill_instances).unwrap(),
            immutable
        );
        assert_eq!(serde_json::to_value(&state.loaded_skills).unwrap(), loaded);
        set_skill_enabled(&mut state, "home", true).unwrap();
        assert!(state.jobs.is_empty());
        assert_eq!(serde_json::to_value(&state.loaded_skills).unwrap(), loaded);
        for request in &requests {
            execution_ready(&state, request).unwrap();
        }
    }
    fn composite_binding_requests(
        store: &mut ResourceStore,
        skills: Vec<ResourceRef>,
    ) -> Vec<JobRequest> {
        save_resource(
            store,
            RoboticsIntent::SaveAgent(AgentDefinition {
                meta: meta("binding-agent"),
                provider: "fixture".into(),
                endpoint: "unused".into(),
                model: "fixture".into(),
                system_prompt: String::new(),
                skills: skills.clone(),
                parameters: Value::Null,
            }),
        )
        .unwrap();
        save_resource(
            store,
            RoboticsIntent::SaveOrchestration(OrchestrationDefinition {
                meta: meta("binding-sequence"),
                steps: skills
                    .into_iter()
                    .map(|skill| OrchestrationStep {
                        skill,
                        arguments: serde_json::json!({}),
                        simulation_stub: false,
                    })
                    .collect(),
                parameters: serde_json::json!({}),
            }),
        )
        .unwrap();
        [
            JobOperation::ValidateAgent,
            JobOperation::TestAgent,
            JobOperation::ValidateOrchestration,
            JobOperation::RunOrchestration,
        ]
        .into_iter()
        .map(|operation| {
            let mut value = request();
            value.operation = operation;
            value.robot_id = Some("g1".into());
            if matches!(
                operation,
                JobOperation::ValidateAgent | JobOperation::TestAgent
            ) {
                value.agent = Some(meta("binding-agent").reference);
            } else {
                value.orchestration = Some(meta("binding-sequence").reference);
            }
            value
        })
        .collect()
    }
    #[test]
    fn composite_bindings_reject_same_contract_other_robot_scene_and_scene_revision() {
        for separate_robot in [true, false] {
            let (mut state, _) = skill_lifecycle_fixture();
            let mut scene = state.resources.scenes["table@1"].clone();
            if separate_robot {
                let mut device = state.resources.devices["g1@1"].clone();
                device.meta = meta("other-robot");
                save_resource(&mut state.resources, RoboticsIntent::SaveDevice(device)).unwrap();
                scene.meta = meta("other-table");
                scene.principal_device = meta("other-robot").reference;
            } else {
                scene.meta.reference.version = 2;
            }
            let target = scene.meta.reference.clone();
            save_resource(
                &mut state.resources,
                RoboticsIntent::SaveScene(scene.clone()),
            )
            .unwrap();
            let mut other_task = task();
            other_task.meta = meta("other-task");
            other_task.scene = target.clone();
            save_resource(&mut state.resources, RoboticsIntent::SaveTask(other_task)).unwrap();
            save_resource(
                &mut state.resources,
                RoboticsIntent::SaveSkill(SkillInstance {
                    meta: meta("other-home"),
                    definition: meta("task.other-task").reference,
                    device: scene.principal_device.clone(),
                    model: None,
                    enabled: true,
                    arguments: serde_json::json!({"operation":"home"}),
                }),
            )
            .unwrap();
            assert!(state.resources.scenes["table@1"]
                .contract
                .incompatibilities(&scene.contract)
                .is_empty());
            let requests = composite_binding_requests(
                &mut state.resources,
                vec![meta("home").reference, meta("other-home").reference],
            );
            for mut value in requests {
                let error = preflight(&state.resources, &value).unwrap_err();
                assert!(
                    error.contains("other-home@1") && error.contains(&target.key()),
                    "{error}"
                );
                // Switching the request to B cannot hide the first A skill either.
                value.scene = Some(target.clone());
                value.robot_id = Some(scene.principal_device.id.clone());
                let error = preflight(&state.resources, &value).unwrap_err();
                assert!(
                    error.contains("home@1") && error.contains("task scene table@1"),
                    "{error}"
                );
            }
        }
    }
    #[test]
    fn composite_bindings_accept_same_scene_and_reject_legacy_device_revision_mismatch() {
        let (mut state, _) = skill_lifecycle_fixture();
        let mut second = state.resources.skill_instances["home@1"].clone();
        second.meta = meta("second-home");
        save_resource(&mut state.resources, RoboticsIntent::SaveSkill(second)).unwrap();
        let requests = composite_binding_requests(
            &mut state.resources,
            vec![meta("home").reference, meta("second-home").reference],
        );
        for value in &requests {
            preflight(&state.resources, value).unwrap();
        }
        let mut device = state.resources.devices["g1@1"].clone();
        device.meta.reference.version = 2;
        save_resource(&mut state.resources, RoboticsIntent::SaveDevice(device)).unwrap();
        // A legacy or externally edited store may predate SaveSkill's exact binding guard.
        state
            .resources
            .skill_instances
            .get_mut("second-home@1")
            .unwrap()
            .device
            .version = 2;
        for value in requests {
            let error = preflight(&state.resources, &value).unwrap_err();
            assert!(
                error.contains("second-home@1")
                    && error.contains("device g1@2")
                    && error.contains("principal device g1@1"),
                "{error}"
            );
        }
    }
    #[test]
    fn composite_scene_check_preserves_offline_validation_task_fallback_and_nonphysical_flows() {
        let (mut state, _) = skill_lifecycle_fixture();
        let requests =
            composite_binding_requests(&mut state.resources, vec![meta("home").reference]);
        for mut value in requests {
            value.scene = None;
            value.robot_id = None;
            if matches!(
                value.operation,
                JobOperation::TestAgent | JobOperation::RunOrchestration
            ) {
                assert!(preflight(&state.resources, &value)
                    .unwrap_err()
                    .contains("target scene"));
                value.task = Some(meta("pick").reference); // Existing request.task.scene fallback remains supported.
            }
            preflight(&state.resources, &value).unwrap();
        }
        let mut empty = state.resources.agents["binding-agent@1"].clone();
        empty.meta = meta("text-agent");
        empty.skills.clear();
        save_resource(&mut state.resources, RoboticsIntent::SaveAgent(empty)).unwrap();
        let mut value = request();
        value.operation = JobOperation::TestAgent;
        value.agent = Some(meta("text-agent").reference);
        value.scene = None;
        preflight(&state.resources, &value).unwrap();
        save_resource(
            &mut state.resources,
            RoboticsIntent::SaveOrchestration(OrchestrationDefinition {
                meta: meta("stub-sequence"),
                steps: vec![OrchestrationStep {
                    skill: meta("home").reference,
                    arguments: Value::Null,
                    simulation_stub: true,
                }],
                parameters: serde_json::json!({}),
            }),
        )
        .unwrap();
        value.operation = JobOperation::RunOrchestration;
        value.agent = None;
        value.orchestration = Some(meta("stub-sequence").reference);
        preflight(&state.resources, &value).unwrap();
    }
    #[test]
    fn disable_rejects_each_unfinished_dependency_until_terminal_cancel_receipt() {
        let (state, requests) = skill_lifecycle_fixture();
        for request in requests {
            for phase in [
                JobPhase::Queued,
                JobPhase::Starting,
                JobPhase::Running,
                JobPhase::Cancelling,
            ] {
                let mut active = state.clone();
                active.jobs.insert(
                    "active".into(),
                    JobRecord {
                        id: "active".into(),
                        generation: 2,
                        request: request.clone(),
                        phase,
                        progress: None,
                        message: "fixture".into(),
                        log_path: None,
                        success: None,
                        evidence: Value::Null,
                    },
                );
                active
                    .controller_owners
                    .insert("g1".into(), "active".into());
                let before = serde_json::to_value(&active).unwrap();
                let error = set_skill_enabled(&mut active, "home", false).unwrap_err();
                assert!(error.contains("active") && error.contains("cancel"));
                assert_eq!(serde_json::to_value(&active).unwrap(), before);
                active.jobs.get_mut("active").unwrap().phase = JobPhase::Cancelled;
                set_skill_enabled(&mut active, "home", false).unwrap();
                assert!(!active.resources.skill_is_enabled(&meta("home").reference));
            }
        }
    }
    #[test]
    fn disabled_instances_remain_unloadable_and_unknown_activation_is_rejected() {
        let (mut state, requests) = skill_lifecycle_fixture();
        set_skill_enabled(&mut state, "home", false).unwrap();
        let mut unload = requests[0].clone();
        unload.operation = JobOperation::UnloadSkill;
        preflight(&state.resources, &unload).unwrap();
        execution_ready(&state, &unload).unwrap();
        let before = serde_json::to_value(&state).unwrap();
        assert!(set_skill_enabled(&mut state, "missing", true)
            .unwrap_err()
            .contains("Unknown"));
        assert_eq!(serde_json::to_value(&state).unwrap(), before);
        state.jobs.insert(
            "job".into(),
            JobRecord {
                id: "job".into(),
                generation: 2,
                request: unload,
                phase: JobPhase::Running,
                progress: None,
                message: String::new(),
                log_path: None,
                success: None,
                evidence: Value::Null,
            },
        );
        apply_event(
            &mut state,
            event(
                2,
                WorkerPayload::SkillUnloaded {
                    skill: meta("home").reference,
                },
            ),
        )
        .unwrap();
        assert!(state.loaded_skills.is_empty());
        set_skill_enabled(&mut state, "home", true).unwrap();
        assert!(state.loaded_skills.is_empty());
        assert_eq!(state.jobs["job"].phase, JobPhase::Running);
    }
    #[test]
    fn legacy_activation_migrates_numeric_latest_and_config_save_cannot_toggle_it() {
        let (mut state, _) = skill_lifecycle_fixture();
        let mut legacy = state.resources.skill_instances["home@1"].clone();
        legacy.meta.reference.version = 2;
        legacy.enabled = true;
        state
            .resources
            .skill_instances
            .insert(legacy.meta.reference.key(), legacy.clone());
        legacy.meta.reference.version = 10;
        legacy.enabled = false;
        state
            .resources
            .skill_instances
            .insert(legacy.meta.reference.key(), legacy.clone());
        state.resources.skill_activation.clear();
        let mut encoded = serde_json::to_value(&state.resources).unwrap();
        encoded.as_object_mut().unwrap().remove("skill_activation");
        let mut restored: ResourceStore = serde_json::from_value(encoded).unwrap();
        assert!(!restored.skill_is_enabled(&meta("home").reference));
        restored.initialize_skill_activation();
        assert_eq!(restored.skill_activation["home"], false);
        // First save also freezes the pre-existing effective gate before inserting v11.
        state.resources.skill_activation.clear();
        legacy.meta.reference.version = 11;
        legacy.enabled = true;
        save_resource(&mut state.resources, RoboticsIntent::SaveSkill(legacy)).unwrap();
        assert_eq!(state.resources.skill_activation["home"], false);
        assert!(!state.resources.skill_is_enabled(&meta("home").reference));
        assert!(state.resources.skill_instances["home@11"].enabled);
        set_skill_enabled(&mut state, "home", true).unwrap();
        assert!(state.resources.skill_is_enabled(&meta("home").reference));
        assert!(!state.resources.skill_instances["home@10"].enabled);
    }
    #[test]
    fn stale_scene_frames_do_not_replace_newer_requested_scene() {
        let mut state = snapshot();
        state.scene_generation = 5;
        let frame = FrameDescriptor {
            generation: 2,
            job_id: "job".into(),
            frame_index: 1,
            simulated_s: 0.1,
            source: "native".into(),
            cameras: BTreeMap::new(),
            joints: BTreeMap::new(),
            scene: Value::Null,
        };
        apply_event(&mut state, event(2, WorkerPayload::Frame { frame })).unwrap();
        apply_event(
            &mut state,
            event(
                2,
                WorkerPayload::SceneLoaded {
                    scene: meta("table").reference,
                },
            ),
        )
        .unwrap();
        assert!(state.latest_frame.is_none());
        assert!(state.loaded_scene.is_none());
    }
    #[test]
    fn run_requires_observed_resident_scene_and_model() {
        let mut state = snapshot();
        let mut request = request();
        request.operation = JobOperation::RunModel;
        request.model = Some(meta("model").reference);
        assert!(execution_ready(&state, &request)
            .unwrap_err()
            .contains("scene"));
        state.loaded_scene = Some(meta("table").reference);
        assert!(execution_ready(&state, &request)
            .unwrap_err()
            .contains("model"));
        state.loaded_models.push(meta("model").reference);
        assert!(execution_ready(&state, &request).is_ok());
    }
    #[test]
    fn shutdown_keeps_checkpoint_receipts_and_never_invents_interrupted_job_success() {
        let mut state = snapshot();
        apply_event(
            &mut state,
            event(
                2,
                WorkerPayload::Cancelled {
                    message: "Saved checkpoint before shutdown".into(),
                    evidence: serde_json::json!({"checkpoint_saved":true,"step":8}),
                },
            ),
        )
        .unwrap();
        runtime_stopped(&mut state, "Runtime stopped", true);
        assert_eq!(state.jobs["job"].phase, JobPhase::Cancelled);
        assert_eq!(state.jobs["job"].evidence["checkpoint_saved"], true);
        assert_eq!(state.jobs["job"].success, None);
        let mut interrupted = snapshot();
        runtime_stopped(&mut interrupted, "Shutdown grace exceeded", false);
        assert_eq!(interrupted.jobs["job"].phase, JobPhase::Failed);
        assert_eq!(interrupted.jobs["job"].success, None);
    }
    #[test]
    fn missing_workspace_cannot_persist_to_a_relative_or_implicit_user_directory() {
        let config = RuntimeConfig {
            data_root: PathBuf::new(),
            ..RuntimeConfig::default()
        };
        assert!(!worker_configured(&config));
        assert!(persist(&config, &RoboticsSnapshot::default())
            .unwrap_err()
            .contains("absolute robotics data root"));
    }
    #[test]
    fn imported_model_metadata_recognizes_multi_policy_and_smolvla_contracts() {
        let root = std::env::temp_dir().join(format!(
            "dorobot-multi-policy-meta-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        for (provider, chunk, horizon) in [("diffusion", 16u64, 8u64), ("vqbet", 10, 10), ("hil_serl", 1, 1)] {
            let dir = root.join(provider);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("policy-contract.json"),
                serde_json::json!({
                    "schema": "dorobot.studio-policy.v1",
                    "provider": provider,
                    "training_step": 2500,
                    "diagnostic_only": false,
                    "training_recipe": {"chunk_size": chunk, "n_action_steps": horizon}
                })
                .to_string(),
            )
            .unwrap();
            std::fs::write(
                dir.join("config.json"),
                serde_json::json!({"type": provider}).to_string(),
            )
            .unwrap();
            let rec = ModelRecord {
                meta: meta(provider),
                path: dir,
                contract: contract(),
                source_job: None,
                training_step: None,
                provenance: Value::Null,
            };
            let parsed = imported_model_metadata(rec).unwrap();
            assert_eq!(parsed.provenance["provider"], provider);
            assert_eq!(parsed.provenance["execution"]["chunk_size"], chunk);
            assert_eq!(parsed.provenance["execution"]["source_n_action_steps"], horizon);
            assert_eq!(parsed.training_step, Some(2500));
        }
        let vla_dir = root.join("smolvla");
        std::fs::create_dir_all(&vla_dir).unwrap();
        std::fs::write(
            vla_dir.join("g1-contract.json"),
            serde_json::json!({"schema": "dorobot.g1-smolvla.v1", "training_step": 1500}).to_string(),
        )
        .unwrap();
        std::fs::write(
            vla_dir.join("config.json"),
            serde_json::json!({"type": "smolvla", "chunk_size": 10, "n_action_steps": 10}).to_string(),
        )
        .unwrap();
        let vla_rec = ModelRecord {
            meta: meta("smolvla"),
            path: vla_dir,
            contract: contract(),
            source_job: None,
            training_step: None,
            provenance: Value::Null,
        };
        let parsed_vla = imported_model_metadata(vla_rec).unwrap();
        assert_eq!(parsed_vla.provenance["provider"], "smolvla");
        assert_eq!(parsed_vla.provenance["execution"]["chunk_size"], 10);
        assert_eq!(parsed_vla.provenance["execution"]["source_n_action_steps"], 10);
        assert_eq!(parsed_vla.training_step, Some(1500));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cold_start_seeds_unloaded_g1_dex1_defaults_idempotently_without_readding_deleted_task() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = RuntimeConfig::default();
        cfg.data_root = dir.path().to_path_buf();
        cfg.worker_program = None;

        // First cold start on empty directory upgrades idempotently to seed_version = 2.
        let mut svc = RoboticsService::new(cfg.clone());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while svc.state.resources.seed_version < 2 && std::time::Instant::now() < deadline {
            svc.poll();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(svc.state.resources.seed_version, 2);
        assert!(svc.state.resources.devices.len() >= 4);
        assert!(svc.state.resources.scenes.len() >= 5);
        assert!(svc.state.resources.tasks.len() >= 3);
        assert!(svc.state.resources.datasets.len() >= 1);
        assert!(svc.state.resources.models.len() >= 3);
        assert!(svc.state.resources.assembly_projects.len() >= 2);
        assert!(svc
            .state
            .resources
            .devices
            .values()
            .all(|d| d.readiness == "unloaded"));
        assert!(svc.state.resources.scenes.contains_key("g1-dex1-tabletop-sim-scene@1"));
        assert!(svc.state.resources.scenes.contains_key("g1-dex1-tabletop-real-scene@1"));
        assert!(svc.state.resources.tasks.contains_key("g1-dex1-sample-pick-task@1"));
        svc.shutdown();

        // Simulate user deleting the starter task and persisting state.json.
        let state_path = dir.path().join("state.json");
        let mut saved: RoboticsSnapshot =
            serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
        saved.resources.tasks.remove("g1-dex1-sample-pick-task@1");
        std::fs::write(&state_path, serde_json::to_vec_pretty(&saved).unwrap()).unwrap();

        // Restart must NOT re-inject the deleted task.
        let mut restarted = RoboticsService::new(cfg);
        let deadline2 = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while restarted.state.resources.seed_version < 2 && std::time::Instant::now() < deadline2 {
            restarted.poll();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(restarted.state.resources.seed_version, 2);
        assert!(!restarted.state.resources.tasks.contains_key("g1-dex1-sample-pick-task@1"));
        assert!(!migrate_and_seed_v2(&mut restarted.state.resources, dir.path()));
        restarted.shutdown();
    }

    #[test]
    fn red_green_m1_simulator_compat_seed_v2_and_assembly_project_gate_c() {
        // Legacy SceneDefinition JSON without `simulator` defaults to Mujoco.
        let legacy_json = serde_json::json!({
            "meta": {"reference": {"id": "old-scene", "version": 1}, "name": "Old", "description": ""},
            "principal_device": {"id": "g1", "version": 1},
            "contract": {
                "robot_profile": "unitree_g1_23dof_dex1",
                "base_mode": "fixed",
                "action_schema": "a",
                "observation_schema": "o",
                "physics_profile": "p",
                "sensor_profile": "s"
            },
            "layout": {},
            "props": {}
        });
        let legacy: SceneDefinition = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(legacy.simulator, SimulatorBackend::Mujoco);
        assert!(!legacy.builtin_sample);

        // Migrate a v1 store containing a custom user task -> preserves user task and seeds all 6 lists.
        let dir = tempfile::tempdir().unwrap();
        let mut store = ResourceStore::default();
        assert!(seed_default_g1_dex1_resources(&mut store));
        let custom_ref = ResourceRef { id: "user-custom-task".into(), version: 1 };
        store.tasks.insert(
            custom_ref.key(),
            TaskDefinition {
                meta: ResourceMeta {
                    reference: custom_ref.clone(),
                    name: "User Custom".into(),
                    description: String::new(),
                },
                scene: ResourceRef { id: "g1-dex1-tabletop-sim-scene".into(), version: 1 },
                contract: store.scenes["g1-dex1-tabletop-sim-scene@1"].contract.clone(),
                call_schema: serde_json::json!({"type":"object"}),
                conditions: SuccessConditions::default(),
                configuration: Value::Null,
            },
        );
        assert!(migrate_and_seed_v2(&mut store, dir.path()));
        assert_eq!(store.seed_version, 2);
        assert!(store.tasks.contains_key(&custom_ref.key()));
        assert_eq!(
            store.scenes["g1-isaac-factory-line@1"].simulator,
            SimulatorBackend::DsimIsaac
        );
        assert_eq!(
            store.scenes["adora-nexus-corridor@1"].simulator,
            SimulatorBackend::Nexus
        );
        assert!(store.scenes["g1-warehouse-nav-pick@1"].builtin_sample);
        assert!(store.assembly_projects.contains_key("g1-wholebody-warehouse-octos@1"));
        assert!(store.agents.contains_key("agent.g1-wholebody-warehouse-octos@1"));

        // Playable builtin dataset loads cleanly through LeRobotDataset + contains valid PNG frames.
        let ds_rec = &store.datasets["g1-cube-grasp-sample-ds@1"];
        let ds = crate::data::LeRobotDataset::open(&ds_rec.path).unwrap();
        assert_eq!(ds.info.total_episodes, 3);
        let ep0 = ds.load_episode(0).unwrap();
        assert_eq!(ep0.frames.len(), 45);
        assert_eq!(ep0.frames[0].state.len(), 25);
        let png = std::fs::read(
            ds_rec
                .path
                .join("images/observation.images.head_rgb/episode_000000/frame_000000.png"),
        )
        .unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

        // Gate C validation for AssemblyLlmConfig.
        let mut llm = store.assembly_projects["g1-wholebody-warehouse-octos@1"].llm.clone();
        assert!(llm.validate_gate_c().is_ok()); // loopback http://127.0.0.1:11434/v1 + None
        llm.base_url = "https://api.example.com/v1".into();
        llm.api_key_env = Some("DOROBOT_VLM_API_KEY".into());
        assert!(llm.validate_gate_c().is_ok());
        llm.base_url = "http://192.168.1.50:11434/v1".into();
        assert!(llm.validate_gate_c().is_err());
        llm.base_url = "https://api.example.com/v1".into();
        llm.api_key_env = Some("AWS_SECRET_ACCESS_KEY".into());
        assert!(llm.validate_gate_c().is_err());
    }

    #[test]
    fn g15_delete_task_blocks_when_referenced_and_deletes_unreferenced_cleanly() {
        let mut state = RoboticsSnapshot {
            resources: store(),
            ..Default::default()
        };
        let t = task();
        let tref = t.meta.reference.clone();
        save_resource(&mut state.resources, RoboticsIntent::SaveTask(t)).unwrap();
        assert!(state.resources.skill_definitions.contains_key("task.pick@1"));

        // Referenced by dataset -> blocked with actionable message
        state.resources.datasets.insert(
            "ds@1".into(),
            DatasetRecord {
                meta: meta("ds"),
                task: tref.clone(),
                contract: contract(),
                path: PathBuf::from("ds"),
                episodes: 1,
                validation: "ok".into(),
            },
        );
        let err = delete_task(&mut state, &tref).unwrap_err();
        assert!(err.contains("dataset ds@1"), "got: {err}");
        assert!(err.contains("归档"));

        // Remove dataset -> delete succeeds and removes orphaned auto skill_definition
        state.resources.datasets.clear();
        delete_task(&mut state, &tref).unwrap();
        assert!(!state.resources.tasks.contains_key(&tref.key()));
        assert!(!state.resources.skill_definitions.contains_key("task.pick@1"));
    }

    #[test]
    fn g04_g09_robot_and_scene_safe_delete_and_meta_update() {
        let mut state = RoboticsSnapshot {
            resources: store(),
            ..Default::default()
        };
        let scene_ref = meta("table").reference;
        let t = task();
        save_resource(&mut state.resources, RoboticsIntent::SaveTask(t)).unwrap();
        // Scene referenced by task -> blocked
        let err = delete_scene(&mut state, &scene_ref).unwrap_err();
        assert!(err.contains("task pick@1"), "got: {err}");
        // Removing task allows scene delete unless an assembly project still references it
        delete_task(&mut state, &meta("pick").reference).unwrap();
        let proj_ref = ResourceRef {
            id: "asm-blocks-scene".into(),
            version: 1,
        };
        let dev_ref = state.resources.devices.values().next().unwrap().meta.reference.clone();
        state.resources.assembly_projects.insert(
            proj_ref.key(),
            AssemblyProject {
                meta: ResourceMeta {
                    reference: proj_ref.clone(),
                    name: "Asm Blocker".into(),
                    description: String::new(),
                },
                scene: scene_ref.clone(),
                robot: AssemblyRobotBinding::SimDevice { device: dev_ref },
                skill_slots: vec![],
                extra_skills: vec![],
                llm: AssemblyLlmConfig {
                    provider: "local".into(),
                    base_url: "http://127.0.0.1:11434/v1".into(),
                    model: "qwen2.5:3b-instruct".into(),
                    api_key_env: None,
                    maximum_tool_rounds: 4,
                    timeout_seconds: 30,
                    allowed_safety_tier: "tier0".into(),
                    system_prompt: String::new(),
                },
                sensor_bus: AssemblySensorBusConfig::default(),
                backing_agent: None,
                default_prompt: String::new(),
                builtin_sample: false,
            },
        );
        let err = delete_scene(&mut state, &scene_ref).unwrap_err();
        assert!(err.contains("assembly project asm-blocks-scene@1"), "got: {err}");
        state.resources.assembly_projects.remove(&proj_ref.key());
        delete_scene(&mut state, &scene_ref).unwrap();
        assert!(!state.resources.scenes.contains_key(&scene_ref.key()));

        // Robot asset metadata edit & referenced delete block
        let rref = ResourceRef { id: "custom-arm".into(), version: 1 };
        let r_asset = RobotAsset {
            schema: "dorobot.robot-asset.v1".into(),
            format: mjcf_loader::RobotModelFormat::Urdf,
            meta: ResourceMeta { reference: rref.clone(), name: "Arm v1".into(), description: String::new() },
            content_sha256: "abc".into(),
            archive: PathBuf::new(),
            urdf: "arm.urdf".into(),
            srdf: None,
            category: "fixed_arm".into(),
            source: "local".into(),
            license: "MIT".into(),
            mapped_profile_id: None,
            files: vec![],
            robot_name: "arm".into(),
            root_link: "base".into(),
            links: vec![],
            joints: vec![],
            sensors: vec![],
            control_interfaces: vec![],
            semantic_groups: vec![],
            import: robot_assets::Compatibility::default(),
            preview: robot_assets::Compatibility::default(),
            simulation: robot_assets::Compatibility::default(),
            training: robot_assets::Compatibility::default(),
        };
        state.resources.robot_assets.insert(rref.key(), std::sync::Arc::new(r_asset));
        update_robot_asset_meta(&mut state, &rref, "Arm Renamed".into(), Some("rebot_b601_rs".into())).unwrap();
        let updated = state.resources.robot_assets.get(&rref.key()).unwrap();
        assert_eq!(updated.meta.name, "Arm Renamed");
        assert_eq!(updated.mapped_profile_id.as_deref(), Some("rebot_b601_rs"));
        assert!(update_robot_asset_meta(&mut state, &rref, "  ".into(), None).is_err());

        // Add referencing device -> delete blocked
        state.resources.devices.insert(
            "dev-arm@1".into(),
            DeviceDefinition {
                meta: meta("dev-arm"),
                contract: contract(),
                configuration: serde_json::json!({"robot_asset": rref}),
                readiness: "unloaded".into(),
            },
        );
        let rerr = delete_robot_asset(&mut state, &rref).unwrap_err();
        assert!(rerr.contains("device dev-arm@1"), "got: {rerr}");
        state.resources.devices.remove("dev-arm@1");
        delete_robot_asset(&mut state, &rref).unwrap();
        assert!(!state.resources.robot_assets.contains_key(&rref.key()));
    }

    #[test]
    fn red_green_pr142_fu_rename_scene_updates_display_name_in_place_and_rejects_empty() {
        let mut state = RoboticsSnapshot::default();
        let sc_ref = ResourceRef {
            id: "scene-rename-1".into(),
            version: 1,
        };
        let scene = SceneDefinition {
            meta: ResourceMeta {
                reference: sc_ref.clone(),
                name: "Old Name".into(),
                description: String::new(),
            },
            principal_device: ResourceRef {
                id: "dev-1".into(),
                version: 1,
            },
            contract: contract(),
            simulator: SimulatorBackend::Mujoco,
            builtin_sample: false,
            layout: serde_json::json!({}),
            props: serde_json::json!({}),
            robot_initial_pose: RobotInitialPose::default(),
        };
        state.resources.scenes.insert(sc_ref.key(), scene);
        let err = rename_scene(&mut state, &sc_ref, "   ".into()).unwrap_err();
        assert!(err.contains("empty"));
        rename_scene(&mut state, &sc_ref, "  New Display Name  ".into()).unwrap();
        assert_eq!(
            state.resources.scenes.get(&sc_ref.key()).unwrap().meta.name,
            "New Display Name"
        );
    }

    #[test]
    fn g22_require_compatible_allows_g1_whole_body_and_blocks_cross_family() {
        let walk = RobotContract {
            robot_profile: "zealot-g1-walk23".into(),
            base_mode: BaseMode::Floating,
            action_schema: "v1".into(),
            observation_schema: "v1".into(),
            physics_profile: "default".into(),
            sensor_profile: "default".into(),
        };
        let nav = RobotContract {
            robot_profile: "g1_nav_v2".into(),
            base_mode: BaseMode::Floating,
            ..walk.clone()
        };
        let grasp = RobotContract {
            robot_profile: "unitree_g1_23dof_dex1".into(),
            base_mode: BaseMode::Fixed,
            ..walk.clone()
        };
        let ur3 = RobotContract {
            robot_profile: "ur3_hand_e".into(),
            base_mode: BaseMode::Fixed,
            ..walk.clone()
        };
        let g1_action_v2 = RobotContract {
            action_schema: "v2".into(),
            ..grasp.clone()
        };
        assert!(require_compatible(&grasp, &g1_action_v2)
            .unwrap_err()
            .contains("action_schema"));
        assert!(require_compatible(&walk, &grasp).is_err());
        assert!(require_compatible_for_whole_body(&walk, &grasp).is_ok());
        assert!(require_compatible_for_whole_body(&nav, &grasp).is_ok());
        assert!(require_compatible_for_whole_body(&grasp, &g1_action_v2)
            .unwrap_err()
            .contains("action_schema"));
        assert!(require_compatible_for_whole_body(&walk, &ur3).is_err());
    }

    #[test]
    fn red_green_pr140_strict_skill_model_and_dataset_import_reject_schema_mismatch() {
        let mut store = ResourceStore::default();
        let g1_v1 = RobotContract {
            robot_profile: "unitree_g1_23dof_dex1".into(),
            base_mode: BaseMode::Fixed,
            action_schema: "v1".into(),
            observation_schema: "v1".into(),
            physics_profile: "default".into(),
            sensor_profile: "default".into(),
        };
        let g1_action_v2 = RobotContract {
            action_schema: "v2".into(),
            ..g1_v1.clone()
        };
        let g1_obs_v2 = RobotContract {
            observation_schema: "v2".into(),
            ..g1_v1.clone()
        };
        let walk = RobotContract {
            robot_profile: "zealot-g1-walk23".into(),
            base_mode: BaseMode::Floating,
            ..g1_v1.clone()
        };

        let dev_ref = meta("dev-g1").reference;
        let scene_ref = meta("scene-g1").reference;
        let task_ref = meta("task-grasp").reference;
        let task_walk_ref = meta("task-walk").reference;
        let model_v2_ref = meta("model-v2").reference;
        let model_grasp_ref = meta("model-grasp").reference;

        store.devices.insert(
            dev_ref.key(),
            DeviceDefinition {
                meta: meta("dev-g1"),
                contract: g1_v1.clone(),
                configuration: serde_json::json!({}),
                readiness: "ready".into(),
            },
        );
        save_resource(
            &mut store,
            RoboticsIntent::SaveScene(SceneDefinition {
                meta: meta("scene-g1"),
                principal_device: dev_ref.clone(),
                contract: g1_v1.clone(),
                simulator: SimulatorBackend::Mujoco,
                layout: serde_json::json!({}),
                props: serde_json::json!({}),
                robot_initial_pose: RobotInitialPose::default(),
                builtin_sample: false,
            }),
        )
        .unwrap();
        save_resource(
            &mut store,
            RoboticsIntent::SaveTask(TaskDefinition {
                meta: meta("task-grasp"),
                scene: scene_ref.clone(),
                contract: g1_v1.clone(),
                call_schema: serde_json::json!({"type": "object"}),
                conditions: SuccessConditions::default(),
                configuration: serde_json::json!({}),
            }),
        )
        .unwrap();
        save_resource(
            &mut store,
            RoboticsIntent::SaveTask(TaskDefinition {
                meta: meta("task-walk"),
                scene: scene_ref,
                contract: walk.clone(),
                call_schema: serde_json::json!({"type": "object"}),
                conditions: SuccessConditions::default(),
                configuration: serde_json::json!({}),
            }),
        )
        .unwrap();
        store.models.insert(
            model_v2_ref.key(),
            ModelRecord {
                meta: meta("model-v2"),
                contract: g1_action_v2,
                path: PathBuf::from("/tmp/model-v2"),
                source_job: None,
                training_step: None,
                provenance: serde_json::json!({}),
            },
        );
        store.models.insert(
            model_grasp_ref.key(),
            ModelRecord {
                meta: meta("model-grasp"),
                contract: g1_v1,
                path: PathBuf::from("/tmp/model-grasp"),
                source_job: None,
                training_step: None,
                provenance: serde_json::json!({}),
            },
        );

        let err_schema = save_resource(
            &mut store,
            RoboticsIntent::SaveSkill(SkillInstance {
                meta: meta("skill-bad-schema"),
                definition: ResourceRef {
                    id: "task.task-grasp".into(),
                    version: 1,
                },
                device: dev_ref.clone(),
                model: Some(model_v2_ref),
                enabled: true,
                arguments: serde_json::json!({}),
            }),
        )
        .unwrap_err();
        assert!(err_schema.contains("action_schema"), "got: {err_schema}");

        let err_cross_slot = save_resource(
            &mut store,
            RoboticsIntent::SaveSkill(SkillInstance {
                meta: meta("skill-bad-slot"),
                definition: ResourceRef {
                    id: "task.task-walk".into(),
                    version: 1,
                },
                device: dev_ref,
                model: Some(model_grasp_ref),
                enabled: true,
                arguments: serde_json::json!({}),
            }),
        )
        .unwrap_err();
        assert!(
            err_cross_slot.contains("Incompatible contracts"),
            "got: {err_cross_slot}"
        );

        let _ = task_walk_ref;
        let err_ds = save_resource(
            &mut store,
            RoboticsIntent::ImportDataset(DatasetRecord {
                meta: meta("ds-bad-obs"),
                task: task_ref,
                contract: g1_obs_v2,
                path: if cfg!(windows) {
                    PathBuf::from("C:\\tmp\\ds-bad-obs")
                } else {
                    PathBuf::from("/tmp/ds-bad-obs")
                },
                episodes: 1,
                validation: "ok".into(),
            }),
        )
        .unwrap_err();
        assert!(err_ds.contains("observation_schema"), "got: {err_ds}");
    }

    #[test]
    fn red_green_pr140_handoff_rejects_empty_joint_vectors_and_wrong_dimension() {
        let mut store = ResourceStore::default();
        let walk_def_ref = ResourceRef { id: "walk-def".into(), version: 1 };
        let grasp_def_ref = ResourceRef { id: "grasp-def".into(), version: 1 };
        let walk_ref = ResourceRef { id: "walk-skill".into(), version: 1 };
        let grasp_ref = ResourceRef { id: "grasp-skill".into(), version: 1 };
        let walk_contract = RobotContract {
            robot_profile: "zealot-g1-walk23".into(),
            base_mode: BaseMode::Floating,
            action_schema: "v1".into(),
            observation_schema: "v1".into(),
            physics_profile: "default".into(),
            sensor_profile: "default".into(),
        };
        let grasp_contract = RobotContract {
            robot_profile: "unitree_g1_23dof_dex1".into(),
            base_mode: BaseMode::Fixed,
            ..walk_contract.clone()
        };
        store.skill_definitions.insert(
            walk_def_ref.key(),
            SkillDefinition {
                meta: ResourceMeta { reference: walk_def_ref.clone(), name: "Walk".into(), description: String::new() },
                task: meta("t-walk").reference,
                contract: walk_contract,
                call_schema: serde_json::json!({"type":"object"}),
            },
        );
        store.skill_definitions.insert(
            grasp_def_ref.key(),
            SkillDefinition {
                meta: ResourceMeta { reference: grasp_def_ref.clone(), name: "Grasp".into(), description: String::new() },
                task: meta("t-grasp").reference,
                contract: grasp_contract,
                call_schema: serde_json::json!({"type":"object"}),
            },
        );
        store.skill_instances.insert(
            walk_ref.key(),
            SkillInstance {
                meta: ResourceMeta { reference: walk_ref.clone(), name: "walk_locomotion".into(), description: String::new() },
                definition: walk_def_ref,
                model: Some(meta("m-walk").reference),
                device: meta("g1").reference,
                enabled: true,
                arguments: serde_json::json!({}),
            },
        );
        store.skill_instances.insert(
            grasp_ref.key(),
            SkillInstance {
                meta: ResourceMeta { reference: grasp_ref.clone(), name: "dex1_grasp".into(), description: String::new() },
                definition: grasp_def_ref,
                model: Some(meta("m-grasp").reference),
                device: meta("g1").reference,
                enabled: true,
                arguments: serde_json::json!({}),
            },
        );

        let t0 = 1_000_000_000u64;
        let req_walk = JobRequest {
            operation: JobOperation::InvokeSkill,
            task: None,
            scene: None,
            model: None,
            dataset: None,
            skill: Some(walk_ref),
            orchestration: None,
            robot_id: None,
            parameters: serde_json::json!({}),
            agent: None,
        };
        let mut req_grasp = JobRequest {
            operation: JobOperation::InvokeSkill,
            task: None,
            scene: None,
            model: None,
            dataset: None,
            skill: Some(grasp_ref),
            orchestration: None,
            robot_id: None,
            parameters: serde_json::json!({}),
            agent: None,
        };

        let mut guard = crate::whole_body::CapabilityHandoffGuard::default();
        enforce_whole_body_handoff(&store, &req_walk, &mut guard, t0).unwrap();
        guard.release_slot(t0 + 10_000_000);

        let empty_samples: Vec<_> = (0..12)
            .map(|i| crate::whole_body::StillnessSample {
                timestamp_ns: t0 + 30_000_000 + i * 20_000_000,
                joint_positions: vec![],
            })
            .collect();
        req_grasp.parameters = serde_json::json!({ "stillness_samples": empty_samples });
        let err_empty = enforce_whole_body_handoff(&store, &req_grasp, &mut guard, t0 + 250_000_000).unwrap_err();
        assert!(err_empty.contains("STOP_UNVERIFIED"), "got: {err_empty}");

        let two_samples: Vec<_> = (0..12)
            .map(|i| crate::whole_body::StillnessSample {
                timestamp_ns: t0 + 30_000_000 + i * 20_000_000,
                joint_positions: vec![0.0, 0.1],
            })
            .collect();
        req_grasp.parameters = serde_json::json!({
            "expected_joint_count": 23,
            "stillness_samples": two_samples,
        });
        let err_dim = enforce_whole_body_handoff(&store, &req_grasp, &mut guard, t0 + 250_000_000).unwrap_err();
        assert!(err_dim.contains("STOP_UNVERIFIED"), "got: {err_dim}");

        let valid_23: Vec<_> = (0..12)
            .map(|i| crate::whole_body::StillnessSample {
                timestamp_ns: t0 + 30_000_000 + i * 20_000_000,
                joint_positions: vec![0.0; 23],
            })
            .collect();
        req_grasp.parameters = serde_json::json!({
            "expected_joint_count": 23,
            "stillness_samples": valid_23,
        });
        enforce_whole_body_handoff(&store, &req_grasp, &mut guard, t0 + 250_000_000).unwrap();
    }

    #[test]
    fn g22_handoff_guard_blocks_cross_domain_without_stillness() {
        let mut store = ResourceStore::default();
        let walk_def_ref = ResourceRef { id: "walk-def".into(), version: 1 };
        let grasp_def_ref = ResourceRef { id: "grasp-def".into(), version: 1 };
        let walk_ref = ResourceRef { id: "walk-skill".into(), version: 1 };
        let grasp_ref = ResourceRef { id: "grasp-skill".into(), version: 1 };
        let walk_contract = RobotContract {
            robot_profile: "zealot-g1-walk23".into(),
            base_mode: BaseMode::Floating,
            action_schema: "v1".into(),
            observation_schema: "v1".into(),
            physics_profile: "default".into(),
            sensor_profile: "default".into(),
        };
        let grasp_contract = RobotContract {
            robot_profile: "unitree_g1_23dof_dex1".into(),
            base_mode: BaseMode::Fixed,
            ..walk_contract.clone()
        };
        store.skill_definitions.insert(
            walk_def_ref.key(),
            SkillDefinition {
                meta: ResourceMeta { reference: walk_def_ref.clone(), name: "Walk".into(), description: String::new() },
                task: meta("t-walk").reference,
                contract: walk_contract,
                call_schema: serde_json::json!({"type":"object"}),
            },
        );
        store.skill_definitions.insert(
            grasp_def_ref.key(),
            SkillDefinition {
                meta: ResourceMeta { reference: grasp_def_ref.clone(), name: "Grasp".into(), description: String::new() },
                task: meta("t-grasp").reference,
                contract: grasp_contract,
                call_schema: serde_json::json!({"type":"object"}),
            },
        );
        store.skill_instances.insert(
            walk_ref.key(),
            SkillInstance {
                meta: ResourceMeta { reference: walk_ref.clone(), name: "walk_locomotion".into(), description: String::new() },
                definition: walk_def_ref,
                model: Some(meta("m-walk").reference),
                device: meta("g1").reference,
                enabled: true,
                arguments: serde_json::json!({}),
            },
        );
        store.skill_instances.insert(
            grasp_ref.key(),
            SkillInstance {
                meta: ResourceMeta { reference: grasp_ref.clone(), name: "dex1_grasp".into(), description: String::new() },
                definition: grasp_def_ref,
                model: Some(meta("m-grasp").reference),
                device: meta("g1").reference,
                enabled: true,
                arguments: serde_json::json!({}),
            },
        );

        let mut guard = crate::whole_body::CapabilityHandoffGuard::default();
        let req_walk = JobRequest {
            operation: JobOperation::InvokeSkill,
            task: None,
            scene: None,
            model: None,
            dataset: None,
            skill: Some(walk_ref),
            orchestration: None,
            robot_id: None,
            parameters: serde_json::json!({}),
            agent: None,
        };
        let mut req_grasp = JobRequest {
            operation: JobOperation::InvokeSkill,
            task: None,
            scene: None,
            model: None,
            dataset: None,
            skill: Some(grasp_ref),
            orchestration: None,
            robot_id: None,
            parameters: serde_json::json!({}),
            agent: None,
        };

        let t0 = 1_000_000_000u64;
        enforce_whole_body_handoff(&store, &req_walk, &mut guard, t0).unwrap();
        // Hot-swap forbidden while walk holds lease.
        let hot = enforce_whole_body_handoff(&store, &req_grasp, &mut guard, t0 + 1_000).unwrap_err();
        assert!(hot.contains("Hot-swap forbidden"), "got: {hot}");

        // Release lease without post-stop stillness samples -> STOP_UNVERIFIED.
        guard.release_slot(t0 + 10_000_000);
        let unverified = enforce_whole_body_handoff(&store, &req_grasp, &mut guard, t0 + 250_000_000).unwrap_err();
        assert!(unverified.contains("STOP_UNVERIFIED"), "got: {unverified}");

        // Valid 220ms stationary window allows handoff to manipulation.
        let samples: Vec<_> = (0..12)
            .map(|i| crate::whole_body::StillnessSample {
                timestamp_ns: t0 + 30_000_000 + i * 20_000_000,
                joint_positions: vec![0.0, 0.1],
            })
            .collect();
        req_grasp.parameters = serde_json::json!({ "stillness_samples": samples });
        enforce_whole_body_handoff(&store, &req_grasp, &mut guard, t0 + 260_000_000).unwrap();
    }

    #[test]
    fn red_green_g59_seeded_warehouse_project_all_skills_share_scene_and_pass_preflight_and_load_skill() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = RoboticsSnapshot::default();
        assert!(migrate_and_seed_v2(&mut state.resources, dir.path()));
        let proj = state
            .resources
            .assembly_projects
            .get("g1-wholebody-warehouse-octos@1")
            .expect("warehouse project")
            .clone();
        let agent_ref = proj.backing_agent.clone().expect("backing agent");
        let agent = state
            .resources
            .agents
            .get(&agent_ref.key())
            .expect("backing agent def")
            .clone();
        assert_eq!(agent.skills.len(), 3);
        let scene = state
            .resources
            .scenes
            .get(&proj.scene.key())
            .expect("warehouse scene");
        assert!(scene.props["objects"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| !o["id"].as_str().unwrap().contains('_')));

        // Every bound skill shares warehouse scene and has non-null observables.
        for sk_ref in &agent.skills {
            let sk = &state.resources.skill_instances[&sk_ref.key()];
            let def = &state.resources.skill_definitions[&sk.definition.key()];
            let task = &state.resources.tasks[&def.task.key()];
            assert_eq!(task.scene, proj.scene, "skill {} scene mismatch", sk_ref.key());
            assert!(
                !task.conditions.observables.is_null(),
                "task {} missing observables",
                task.meta.reference.key()
            );
        }

        // Preflight & execution_ready pass sequentially: LoadScene -> 3x LoadSkill -> ValidateAgent.
        let load_scene = JobRequest {
            operation: JobOperation::LoadScene,
            task: None,
            scene: Some(proj.scene.clone()),
            model: None,
            dataset: None,
            skill: None,
            orchestration: None,
            robot_id: Some("g1-dex1-sim-device".into()),
            parameters: serde_json::json!({}),
            agent: None,
        };
        preflight(&state.resources, &load_scene).unwrap();
        execution_ready(&state, &load_scene).unwrap();
        state.loaded_scene = Some(proj.scene.clone());

        for bind in &proj.skill_slots {
            let req = JobRequest {
                operation: JobOperation::LoadSkill,
                task: bind.task.clone(),
                scene: Some(proj.scene.clone()),
                model: bind.model.clone(),
                dataset: None,
                skill: Some(bind.skill.clone()),
                orchestration: None,
                robot_id: Some("g1-dex1-sim-device".into()),
                parameters: serde_json::json!({"capability_slot": bind.slot.as_source_kind()}),
                agent: None,
            };
            preflight(&state.resources, &req).unwrap();
            execution_ready(&state, &req).unwrap();
        }
        let val_req = JobRequest {
            operation: JobOperation::ValidateAgent,
            task: proj.skill_slots[0].task.clone(),
            scene: Some(proj.scene.clone()),
            model: None,
            dataset: None,
            skill: None,
            orchestration: None,
            robot_id: Some("g1-dex1-sim-device".into()),
            parameters: serde_json::json!({}),
            agent: Some(agent_ref),
        };
        preflight(&state.resources, &val_req).unwrap();
        execution_ready(&state, &val_req).unwrap();

        // Repair path upgrades legacy v2 seeded records idempotently.
        state.resources.tasks.get_mut("g1-walk-and-place-box@1").unwrap().conditions.observables = Value::Null;
        state.resources.scenes.get_mut("g1-warehouse-nav-pick@1").unwrap().props["objects"][0]["id"] =
            Value::String("table_pick".into());
        assert!(migrate_and_seed_v2(&mut state.resources, dir.path()));
        assert!(!migrate_and_seed_v2(&mut state.resources, dir.path()));
        assert!(!state.resources.tasks["g1-walk-and-place-box@1"].conditions.observables.is_null());
        assert_eq!(
            state.resources.scenes["g1-warehouse-nav-pick@1"].props["objects"][0]["id"],
            "table-pick"
        );
    }
}

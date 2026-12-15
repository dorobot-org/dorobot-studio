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
            require_compatible(&value.contract, &scene.contract)?;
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
            require_compatible(&skill.contract, &device.contract)?;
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
        require_compatible(&scene.contract, &definition.contract)?;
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
    if let Some(r) = &request.task {
        contracts.push(
            &store
                .tasks
                .get(&r.key())
                .ok_or("Unknown task version")?
                .contract,
        );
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
        contracts.push(
            &store
                .models
                .get(&r.key())
                .ok_or("Unknown model version")?
                .contract,
        );
    }
    if let Some(r) = &request.dataset {
        contracts.push(
            &store
                .datasets
                .get(&r.key())
                .ok_or("Unknown dataset version")?
                .contract,
        );
    }
    if let Some(r) = &request.skill {
        let skill = store
            .skill_instances
            .get(&r.key())
            .ok_or("Unknown skill instance version")?;
        if request.operation != JobOperation::UnloadSkill && !store.skill_is_enabled(r) {
            return Err("Skill instance is disabled".into());
        }
        contracts.push(
            &store
                .skill_definitions
                .get(&skill.definition.key())
                .ok_or("Unknown skill definition version")?
                .contract,
        );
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
    if let Some(first) = contracts.first() {
        for contract in contracts.iter().skip(1) {
            require_compatible(first, contract)?;
        }
    }
    if contracts
        .iter()
        .any(|c| c.robot_profile.starts_with("imported:"))
    {
        return Err("Imported robot is available for description/preview only; physics, capture and training adapters are not qualified / 导入本体仅可查看和预览，尚未完成仿真、采集和训练适配".into());
    }
    if request
        .parameters
        .get("real_hardware")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Err("This service supports simulation only".into());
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
            require_compatible(&resident.contract, &definition.contract)?;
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
                return Err(
                    "Load the skill's selected model before loading the skill instance".into(),
                );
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

fn run_service(
    config: RuntimeConfig,
    mut state: RoboticsSnapshot,
    incoming: mpsc::Receiver<RoboticsIntent>,
    outgoing: mpsc::Sender<RoboticsSnapshot>,
    shutdown: Arc<AtomicBool>,
) {
    if let Ok(bytes) = if config.data_root.is_absolute() {
        std::fs::read(config.data_root.join("state.json"))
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
                        if let Err(error) = apply_event(&mut state, event) {
                            state.status = error;
                        }
                        changed = true;
                    }
                    if let Some(reason) = exit {
                        runtime_stopped(&mut state, &reason, runtime.shutdown_confirmed());
                        supervisor = None;
                        changed = true;
                    }
                }
                Err(error) => {
                    let (events, close_error) = runtime.close();
                    for event in events {
                        if let Err(reason) = apply_event(&mut state, event) {
                            state.status = reason;
                        }
                    }
                    let confirmed = runtime.shutdown_confirmed();
                    runtime_stopped(
                        &mut state,
                        close_error.as_deref().unwrap_or(&error),
                        confirmed,
                    );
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
                    RoboticsIntent::SetRobotArchived {asset,archived} => {
                        if !state.resources.robot_assets.contains_key(&asset.key()){Err("Unknown robot version".into())}
                        else {if archived{state.resources.archived_robot_assets.insert(asset.key());}else{state.resources.archived_robot_assets.remove(&asset.key());}
                            state.status=if archived{"Robot version archived; all files, configurations and historical task references retained / 机器人版本已归档，文件、配置及历史引用全部保留"}else{"Robot version restored / 机器人版本已恢复"}.into();Ok(())}
                    }
                    RoboticsIntent::Refresh => {
                        state.worker_available = worker_configured(&config);
                        state.status = if state.worker_available { "Studio robotics resource snapshot refreshed; worker executable configured" } else { "Studio robotics resource snapshot refreshed; worker executable unavailable" }.into();
                        Ok(())
                    }
                    RoboticsIntent::StopJob(id) => {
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
                layout: Value::Null,
                props: Value::Null,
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
}

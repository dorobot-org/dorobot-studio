use eyre::{Context, Result, bail, eyre};
use octos_agent::permissions::SafetyTier;
use octos_agent::progress::{ProgressEvent, ProgressEventEnvelope, ProgressReporter};
use octos_agent::tools::dora_bridge::{
    BridgeConfig, DoraToolBridge, DoraToolMapping, load_bridges,
};
use octos_agent::tools::policy::ToolPolicy;
use octos_agent::tools::{ConcurrencyClass, Tool, ToolContext, ToolRegistry, ToolResult};
use octos_agent::{
    Agent, AgentConfig, ConversationResponse, FailedConversationProgress, IncompleteResponseError,
};
use octos_core::{AgentId, Message};
use octos_llm::{LlmProvider, openai::OpenAIProvider};
use octos_memory::EpisodeStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    future::Future,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio_util::sync::CancellationToken;

const REVISION: &str = "e47c2dc38c247d937a2ad8a5651e92976e61ff13";
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MAX_SESSION_BYTES: u64 = 64 * 1024 * 1024;
const CANCEL_GRACE: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    protocol_version: u32,
    run_id: String,
    session_id: String,
    request: Request,
    tools: Vec<SkillTool>,
    bridge_base_url: String,
    session_path: PathBuf,
    resource_revision: Value,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    message: String,
    system_prompt: String,
    provider: String,
    model: String,
    base_url: String,
    #[serde(default)]
    api_key_env: Option<String>,
    #[serde(default = "default_iterations")]
    max_iterations: u32,
    #[serde(default = "default_timeout")]
    timeout_seconds: u64,
    #[serde(default = "default_safety_tier")]
    allowed_safety_tier: SafetyTier,
}
fn default_iterations() -> u32 {
    8
}
fn default_timeout() -> u64 {
    120
}
fn default_safety_tier() -> SafetyTier {
    SafetyTier::SafeMotion
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillTool {
    name: String,
    description: String,
    input_schema: Value,
    skill_ref: Value,
    safety_tier: SafetyTier,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel {
    #[serde(rename = "type")]
    kind: String,
    run_id: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Session {
    protocol_version: u32,
    upstream_revision: String,
    session_id: String,
    resource_revision: Value,
    messages: Vec<Message>,
}

/// One writer serializes all stdout frames. No upstream logger writes here.
struct Wire {
    run_id: String,
    secret: String,
    bridge_url: String,
    output: Mutex<io::Stdout>,
    broken: AtomicBool,
}
impl Wire {
    fn new(run_id: String, secret: String) -> Self {
        Self {
            run_id,
            secret,
            bridge_url: String::new(),
            output: Mutex::new(io::stdout()),
            broken: AtomicBool::new(false),
        }
    }
    fn redact(&self, mut encoded: String) -> Result<String> {
        let mut value: Value = serde_json::from_str(&encoded)?;
        self.redact_value(&mut value);
        encoded = serde_json::to_string(&value)?;
        Ok(encoded)
    }
    fn redact_value(&self, value: &mut Value) {
        match value {
            Value::String(text) => {
                if !self.secret.is_empty() {
                    *text = text.replace(&self.secret, "[redacted]");
                }
                if !self.bridge_url.is_empty() {
                    *text = text.replace(&self.bridge_url, "[redacted-job-bridge]");
                }
            }
            Value::Array(values) => {
                for value in values {
                    self.redact_value(value);
                }
            }
            Value::Object(values) => {
                for value in values.values_mut() {
                    self.redact_value(value);
                }
            }
            _ => {}
        }
    }
    fn emit(&self, kind: &str, mut frame: Value) -> Result<()> {
        let object = frame
            .as_object_mut()
            .ok_or_else(|| eyre!("wire payload must be an object"))?;
        object.insert("protocol_version".into(), json!(1));
        object.insert("run_id".into(), json!(self.run_id));
        object.insert("type".into(), json!(kind));
        let encoded = self.redact(serde_json::to_string(&frame)?)?;
        if encoded.len() + 1 > MAX_FRAME_BYTES {
            bail!("outbound frame exceeds 1 MiB");
        }
        let mut output = self
            .output
            .lock()
            .map_err(|_| eyre!("stdout lock failed"))?;
        if let Err(error) = writeln!(output, "{encoded}").and_then(|_| output.flush()) {
            self.broken.store(true, Ordering::Release);
            return Err(error.into());
        }
        Ok(())
    }
}
impl ProgressReporter for Wire {
    fn report(&self, event: ProgressEvent) {
        if self
            .emit(
                "progress",
                json!({"event": ProgressEventEnvelope::wrap(event)}),
            )
            .is_err()
            && !self.broken.load(Ordering::Acquire)
        {
            let _ = self.emit("progress", json!({"event":{"schema":"dorobot.octos.progress.v1","event":{"kind":"oversize_omitted"}}}));
        }
    }
}

async fn read_frame(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Vec<u8>>> {
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if frame.is_empty() {
                return Ok(None);
            }
            bail!("stdin ended before a complete JSONL frame");
        }
        let take = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index + 1);
        if frame.len() + take > MAX_FRAME_BYTES {
            bail!("stdin frame exceeds 1 MiB");
        }
        let complete = available[take - 1] == b'\n';
        frame.extend_from_slice(&available[..take]);
        reader.consume(take);
        if complete {
            return Ok(Some(frame));
        }
    }
}

fn validate(start: &Start) -> Result<()> {
    if start.protocol_version != 1 {
        bail!("unsupported protocol_version");
    }
    for (name, value) in [("run_id", &start.run_id), ("session_id", &start.session_id)] {
        if value.is_empty() || value.len() > 256 {
            bail!("invalid {name}");
        }
    }
    if start.request.message.is_empty() {
        bail!("message is empty");
    }
    if start.request.model.is_empty() || start.request.base_url.is_empty() {
        bail!("model and base_url must be explicit");
    }
    if ![
        "openai",
        "openai_compatible",
        "openai-compatible",
        "custom",
        "local",
    ]
    .contains(&start.request.provider.as_str())
    {
        bail!("only the explicit OpenAI-compatible provider is supported");
    }
    if !(1..=16).contains(&start.request.max_iterations) {
        bail!("max_iterations must be between 1 and 16");
    }
    if !(1..=1800).contains(&start.request.timeout_seconds) {
        bail!("timeout_seconds must be between 1 and 1800");
    }
    if start.tools.len() > 128 {
        bail!("too many tools");
    }
    let mut seen = HashSet::new();
    for tool in &start.tools {
        if tool.name.is_empty()
            || tool.name.len() > 64
            || !tool
                .name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            bail!("invalid tool name");
        }
        if !seen.insert(&tool.name) {
            bail!("duplicate tool name");
        }
        if tool.skill_ref.is_null() || !tool.input_schema.is_object() {
            bail!("tool requires skill_ref and object schema");
        }
        if tool.safety_tier > start.request.allowed_safety_tier {
            bail!("tool requires a higher robot safety tier than this run grants");
        }
    }
    Ok(())
}

/// Preserve Octos' model-call identity without changing the skill's schema
/// or reimplementing the official HTTP transport. Owner deduplicates this ID.
struct ResidentBridge {
    bridge: DoraToolBridge,
}

fn call_verb(name: &str, call_id: &str) -> Result<String> {
    if call_id.is_empty() || call_id.len() > 128 {
        bail!("missing or oversized Octos tool_call_id");
    }
    let encoded = call_id
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(format!("{name}/{encoded}"))
}

#[async_trait::async_trait]
impl Tool for ResidentBridge {
    fn name(&self) -> &str {
        self.bridge.name()
    }
    fn description(&self) -> &str {
        self.bridge.description()
    }
    fn input_schema(&self) -> Value {
        self.bridge.input_schema()
    }
    fn tags(&self) -> &[&str] {
        &["robot", "dora-bridge"]
    }
    fn concurrency_class(&self) -> ConcurrencyClass {
        ConcurrencyClass::Exclusive
    }
    async fn execute(&self, _args: &Value) -> Result<ToolResult> {
        bail!("resident robot tools require an Octos ToolContext");
    }
    async fn execute_with_context(&self, ctx: &ToolContext, args: &Value) -> Result<ToolResult> {
        if ctx
            .turn_cancel
            .as_ref()
            .is_some_and(|token| token.is_cancelled())
        {
            bail!("turn cancelled before robot dispatch");
        }
        let mut mapping = self.bridge.mapping().clone();
        mapping.verb_path = Some(call_verb(self.name(), &ctx.tool_id)?);
        DoraToolBridge::new(mapping)?.execute(args).await
    }
}

fn registry(start: &Start) -> Result<ToolRegistry> {
    let config = BridgeConfig {
        description: "Studio job-owned Dora bridge".into(),
        mappings: start
            .tools
            .iter()
            .map(|tool| DoraToolMapping {
                tool_name: tool.name.clone(),
                description: tool.description.clone(),
                bridge_base_url: start.bridge_base_url.clone(),
                safety_tier: tool.safety_tier,
                concurrency_class: Some(ConcurrencyClass::Exclusive),
                input_schema: Some(tool.input_schema.clone()),
                timeout_secs: start.request.timeout_seconds,
                ..Default::default()
            })
            .collect(),
    };
    let mut registry = ToolRegistry::new();
    // This official constructor also enrolls tiers in RobotToolRegistry.
    for bridge in load_bridges(&config)? {
        registry.register(ResidentBridge { bridge });
    }
    registry.set_tool_timeout_secs(start.request.timeout_seconds);
    registry.set_provider_policy(ToolPolicy {
        allow: vec![format!(
            "group:robot:{}",
            start.request.allowed_safety_tier.label()
        )],
        require_tags: vec!["robot".into()],
        ..Default::default()
    });
    Ok(registry)
}

fn session_path(path: &Path, root: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        bail!("session_path must be absolute");
    }
    let parent = path
        .parent()
        .ok_or_else(|| eyre!("session_path has no parent"))?
        .canonicalize()
        .wrap_err("session parent must already exist")?;
    let root = root.canonicalize()?;
    if !parent.starts_with(&root) {
        bail!("session_path must stay inside the project working directory");
    }
    let resolved = parent.join(
        path.file_name()
            .ok_or_else(|| eyre!("invalid session filename"))?,
    );
    if let Ok(metadata) = std::fs::symlink_metadata(&resolved) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            bail!("session_path must be a regular file");
        }
    }
    Ok(resolved)
}

fn load_session(path: &Path, start: &Start) -> Result<Vec<Message>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    if std::fs::metadata(path)?.len() > MAX_SESSION_BYTES {
        bail!("session exceeds 64 MiB");
    }
    let session: Session =
        serde_json::from_reader(std::fs::File::open(path)?).wrap_err("invalid session codec")?;
    if session.protocol_version != 1
        || session.upstream_revision != REVISION
        || session.session_id != start.session_id
    {
        bail!("session identity or upstream revision does not match");
    }
    if session.resource_revision != start.resource_revision {
        bail!("session resource revision does not match");
    }
    if session
        .messages
        .iter()
        .any(|message| !message.media.is_empty())
    {
        bail!("this skill-only runtime cannot restore media-bearing messages");
    }
    Ok(session.messages)
}

fn save_session(path: &Path, start: &Start, history: Vec<Message>, wire: &Wire) -> Result<()> {
    let session = Session {
        protocol_version: 1,
        upstream_revision: REVISION.into(),
        session_id: start.session_id.clone(),
        resource_revision: start.resource_revision.clone(),
        messages: history,
    };
    let encoded = wire.redact(serde_json::to_string(&session)?)?.into_bytes();
    if encoded.len() as u64 > MAX_SESSION_BYTES {
        bail!("session exceeds 64 MiB");
    }
    // Already confined destination, same-filesystem atomic write. Never follow
    // a preexisting temporary-file link or overwrite one from a previous run.
    let temporary = path.with_file_name(format!(
        ".{}.{}.partial",
        path.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    file.write_all(&encoded)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, path).wrap_err("committing session")?;
    Ok(())
}

fn terminal(
    wire: &Wire,
    start: &Start,
    path: &Path,
    status: &str,
    response: Option<&ConversationResponse>,
    error: Option<&str>,
    provider_metadata: &octos_llm::ProviderMetadata,
) -> Result<()> {
    let mut payload = json!({"status":status, "reply":response.map(|reply|reply.content.as_str()).unwrap_or(""),
        "messages":response.map(|reply|&reply.messages), "provider_metadata":response.and_then(|reply|reply.provider_metadata.as_ref()).unwrap_or(provider_metadata),
        "token_usage":response.map(|reply|&reply.token_usage), "session_path":path, "session_id":start.session_id,
        "resource_revision":start.resource_revision, "physical_outcome":"unassessed", "error":error});
    if status == "interrupted" || status == "timed_out" {
        payload["reply"] =
            json!("Agent interrupted; the Studio owner must confirm that robot controls stopped.");
    }
    if serde_json::to_vec(&payload)?.len() + 1024 > MAX_FRAME_BYTES {
        payload["messages"] = Value::Null;
        payload["messages_in_session"] = json!(true);
        if let Some(reply) = payload["reply"]
            .as_str()
            .filter(|value| value.len() > 32_768)
        {
            let end = reply
                .char_indices()
                .map(|(index, _)| index)
                .take_while(|index| *index <= 32_768)
                .last()
                .unwrap_or(0);
            payload["reply"] = json!(&reply[..end]);
            payload["reply_in_session"] = json!(true);
        }
    }
    wire.emit("terminal", payload)
}

async fn drive_turn(
    processing: impl Future<Output = Result<ConversationResponse>>,
    reader: &mut (impl AsyncBufRead + Unpin),
    run_id: &str,
    cancellation: &CancellationToken,
    shutdown: &AtomicBool,
    timeout: Duration,
) -> (
    &'static str,
    Option<Result<ConversationResponse>>,
    Option<eyre::Report>,
) {
    let mut processing = Box::pin(processing);
    let interrupt = async {
        match read_frame(reader).await {
            Ok(Some(frame)) => {
                let cancel: Cancel =
                    serde_json::from_slice(&frame).wrap_err("invalid cancel frame")?;
                if cancel.kind != "cancel" || cancel.run_id != run_id {
                    bail!("cancel frame does not match active run");
                }
                Ok::<_, eyre::Report>(())
            }
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        }
    };
    tokio::select! {
        result = &mut processing => ("completed", Some(result), None),
        cancelled = interrupt => {
            cancellation.cancel(); shutdown.store(true, Ordering::Release);
            ("interrupted", tokio::time::timeout(CANCEL_GRACE, &mut processing).await.ok(), cancelled.err())
        },
        _ = tokio::time::sleep(timeout) => {
            cancellation.cancel(); shutdown.store(true, Ordering::Release);
            ("timed_out", tokio::time::timeout(CANCEL_GRACE, &mut processing).await.ok(), None)
        },
    }
}

async fn run(
    start: &Start,
    wire: Arc<Wire>,
    reader: &mut (impl AsyncBufRead + Unpin),
) -> Result<()> {
    validate(start)?;
    let path = session_path(&start.session_path, &std::env::current_dir()?)?;
    let mut history = load_session(&path, start)?;
    let mut tools = registry(start)?;
    tools.set_workspace_root(path.parent().unwrap().to_path_buf());
    let provider: Arc<dyn LlmProvider> = Arc::new(
        OpenAIProvider::new(wire.secret.clone(), &start.request.model)
            .with_base_url(&start.request.base_url)
            .with_provider_label(&start.request.provider)
            .with_http_timeout(
                start.request.timeout_seconds,
                start.request.timeout_seconds.min(10),
            ),
    );
    let metadata = provider.provider_metadata();
    let cancellation = CancellationToken::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let timeout = Duration::from_secs(start.request.timeout_seconds);
    let agent = Agent::new(
        AgentId::new(&start.run_id),
        provider,
        tools,
        Arc::new(EpisodeStore::in_memory()?),
    )
    .with_system_prompt(start.request.system_prompt.clone())
    .with_config(AgentConfig {
        max_iterations: start.request.max_iterations,
        max_timeout: Some(timeout),
        tool_timeout_secs: start.request.timeout_seconds,
        default_interactive_tool_timeout_secs: start.request.timeout_seconds,
        save_episodes: false,
        suppress_auto_send_files: true,
        llm_first_token_grace: timeout,
        llm_stream_idle: timeout,
        llm_call_max: timeout,
        ..Default::default()
    })
    .with_turn_cancel(cancellation.clone())
    .with_shutdown(shutdown.clone())
    .with_reporter(wire.clone());
    agent.set_session_id(&start.session_id);
    wire.emit("ready", json!({"engine":"octos","upstream_revision":REVISION,"provider_metadata":metadata,"tool_names":start.tools.iter().map(|tool|&tool.name).collect::<Vec<_>>()}))?;
    let (status, result, cancel_error) = drive_turn(
        agent.process_message(&start.request.message, &history, Vec::new()),
        reader,
        &start.run_id,
        &cancellation,
        &shutdown,
        timeout,
    )
    .await;
    let mut failure = cancel_error.map(|error| error.to_string());
    let mut final_status = status;
    let response = match result {
        Some(Ok(response)) => Some(response),
        Some(Err(error)) => {
            if status == "completed" {
                final_status = "error";
            }
            failure = Some(error.to_string());
            error
                .downcast_ref::<FailedConversationProgress>()
                .map(|progress| progress.partial.clone())
                .or_else(|| {
                    error
                        .downcast_ref::<IncompleteResponseError>()
                        .map(|error| error.partial.clone())
                })
        }
        None => None,
    };
    if let Some(response) = &response {
        history.extend(response.messages.clone());
    }
    if let Err(error) = save_session(&path, start, history, &wire) {
        failure = Some(error.to_string());
        if final_status == "completed" {
            final_status = "error";
        }
    }
    terminal(
        &wire,
        start,
        &path,
        final_status,
        response.as_ref(),
        failure.as_deref(),
        &metadata,
    )
}

#[tokio::main]
async fn main() {
    // No CLI/config/auth/plugin initialization or global tracing subscriber.
    let mut reader = BufReader::new(tokio::io::stdin());
    let frame = match read_frame(&mut reader).await {
        Ok(Some(frame)) => frame,
        Ok(None) => return,
        Err(error) => {
            let _ = Wire::new(String::new(), String::new()).emit(
                "terminal",
                json!({"status":"error","error":error.to_string()}),
            );
            return;
        }
    };
    let start: Start = match serde_json::from_slice(&frame) {
        Ok(start) => start,
        Err(_) => {
            let _ = Wire::new(String::new(), String::new()).emit(
                "terminal",
                json!({"status":"error","error":"invalid startup frame"}),
            );
            return;
        }
    };
    let key = match start.request.api_key_env.as_deref() {
        Some(name) if !name.is_empty() => match std::env::var(name) {
            Ok(key) => key,
            Err(_) => {
                let _ = Wire::new(start.run_id, String::new()).emit(
                    "terminal",
                    json!({"status":"error","error":"explicit api_key_env is unavailable"}),
                );
                return;
            }
        },
        Some(_) => {
            let _ = Wire::new(start.run_id, String::new()).emit(
                "terminal",
                json!({"status":"error","error":"api_key_env must not be empty"}),
            );
            return;
        }
        None => String::new(),
    };
    let mut writer = Wire::new(start.run_id.clone(), key);
    writer.bridge_url = start.bridge_base_url.clone();
    let wire = Arc::new(writer);
    if let Err(error) = run(&start, wire.clone(), &mut reader).await {
        let _ = wire.emit(
            "terminal",
            json!({"status":"error","error":error.to_string()}),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct ScriptProvider {
        calls: AtomicUsize,
        request_tool: bool,
    }
    #[async_trait::async_trait]
    impl LlmProvider for ScriptProvider {
        async fn chat(
            &self,
            messages: &[Message],
            tools: &[octos_llm::ToolSpec],
            _config: &octos_llm::ChatConfig,
        ) -> Result<octos_llm::ChatResponse> {
            let turn = self.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0].name, "offline_skill");
            let tool_calls = if self.request_tool && turn == 0 {
                vec![serde_json::from_value(json!({"id":"call_actual-model-call","name":"offline_skill","arguments":{"value":7}})).unwrap()]
            } else {
                assert!(
                    messages
                        .iter()
                        .any(|message| message.role == octos_core::MessageRole::Tool
                            && message.tool_call_id.as_deref() == Some("call_actual-model-call"))
                );
                Vec::new()
            };
            let has_tools = !tool_calls.is_empty();
            Ok(octos_llm::ChatResponse {
                content: if has_tools {
                    None
                } else {
                    Some("Measured result received".into())
                },
                reasoning_content: None,
                tool_calls,
                stop_reason: if has_tools {
                    octos_llm::StopReason::ToolUse
                } else {
                    octos_llm::StopReason::EndTurn
                },
                usage: Default::default(),
                provider_index: None,
            })
        }
        fn model_id(&self) -> &str {
            "offline-test-model"
        }
        fn provider_name(&self) -> &str {
            "offline-test"
        }
    }
    struct CountingTool {
        seen: Arc<Mutex<Vec<String>>>,
    }
    #[async_trait::async_trait]
    impl Tool for CountingTool {
        fn name(&self) -> &str {
            "offline_skill"
        }
        fn description(&self) -> &str {
            "offline fixture"
        }
        fn input_schema(&self) -> Value {
            json!({"type":"object"})
        }
        fn concurrency_class(&self) -> ConcurrencyClass {
            ConcurrencyClass::Exclusive
        }
        async fn execute(&self, _args: &Value) -> Result<ToolResult> {
            bail!("typed context required")
        }
        async fn execute_with_context(
            &self,
            ctx: &ToolContext,
            args: &Value,
        ) -> Result<ToolResult> {
            assert_eq!(args["value"], 7);
            self.seen.lock().unwrap().push(ctx.tool_id.clone());
            Ok(ToolResult {
                success: true,
                output: "{\"measured\":true}".into(),
                ..Default::default()
            })
        }
    }
    fn offline_agent(provider: Arc<ScriptProvider>, seen: Arc<Mutex<Vec<String>>>) -> Agent {
        let mut tools = ToolRegistry::new();
        tools.register(CountingTool { seen });
        Agent::new(
            AgentId::new("offline-test"),
            provider,
            tools,
            Arc::new(EpisodeStore::in_memory().unwrap()),
        )
        .with_system_prompt("Use only fixture tool".into())
        .with_config(AgentConfig {
            max_iterations: 3,
            save_episodes: false,
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn upstream_kernel_runs_tool_feedback_round_with_typed_call_identity() {
        let provider = Arc::new(ScriptProvider {
            calls: AtomicUsize::new(0),
            request_tool: true,
        });
        let seen = Arc::new(Mutex::new(Vec::new()));
        let response = offline_agent(provider.clone(), seen.clone())
            .process_message("Use the fixture", &[], Vec::new())
            .await
            .unwrap();
        assert_eq!(*seen.lock().unwrap(), vec!["call_actual-model-call"]);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
        assert_eq!(response.content, "Measured result received");
        assert!(
            response
                .messages
                .iter()
                .any(|message| message.tool_call_id.as_deref() == Some("call_actual-model-call"))
        );
    }
    #[tokio::test]
    async fn restored_tool_history_is_context_and_never_replays_an_action() {
        let provider = Arc::new(ScriptProvider {
            calls: AtomicUsize::new(0),
            request_tool: false,
        });
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut assistant = Message::assistant("");
        assistant.tool_calls = Some(vec![
            serde_json::from_value(
                json!({"id":"call_actual-model-call","name":"offline_skill","arguments":{"value":7}}),
            )
            .unwrap(),
        ]);
        let mut result = Message::assistant("{\"measured\":true}");
        result.role = octos_core::MessageRole::Tool;
        result.tool_call_id = Some("call_actual-model-call".into());
        offline_agent(provider.clone(), seen.clone())
            .process_message(
                "Summarize previous evidence",
                &[Message::user("Previous request"), assistant, result],
                Vec::new(),
            )
            .await
            .unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert!(seen.lock().unwrap().is_empty());
    }
    fn startup() -> Start {
        serde_json::from_value(json!({"protocol_version":1,"run_id":"test-run","session_id":"test-session",
            "request":{"message":"Inspect","system_prompt":"Use resident skills only","provider":"local","model":"test","base_url":"https://llm.example.invalid/v1","max_iterations":8,"timeout_seconds":10},
            "tools":[{"name":"studio_invoke_0","description":"Inspect scene","input_schema":{"type":"object"},"skill_ref":{"id":"fixture"},"safety_tier":"observe"}],
            "bridge_base_url":"http://127.0.0.1:12345/job-secret","session_path":"unused","resource_revision":"revision-1"})).unwrap()
    }
    #[test]
    fn registry_contains_only_job_tools_and_enforces_robot_tier() {
        let start = startup();
        validate(&start).unwrap();
        let registry = registry(&start).unwrap();
        let names = registry
            .specs()
            .iter()
            .map(|spec| spec.name.clone())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["studio_invoke_0"]);
        for name in ["shell", "read_file", "spawn_agent"] {
            assert!(registry.get(name).is_none());
        }
        assert_eq!(
            registry.get("studio_invoke_0").unwrap().concurrency_class(),
            ConcurrencyClass::Exclusive
        );
        assert!(registry.provider_policy_permits("studio_invoke_0"));
        assert!(!registry.provider_policy_permits("unregistered_control"));
        assert!(
            octos_agent::tools::robot_groups::snapshot()
                .tier_of("studio_invoke_0")
                .is_some()
        );
    }
    #[test]
    fn rejects_unsafe_catalog_and_unbounded_configuration() {
        let mut start = startup();
        start.tools[0].safety_tier = SafetyTier::FullActuation;
        assert!(validate(&start).is_err());
        start.tools[0].safety_tier = SafetyTier::Observe;
        start.request.max_iterations = 0;
        assert!(validate(&start).is_err());
        start.request.max_iterations = 8;
        start.bridge_base_url = "http://localhost:12345".into();
        assert!(registry(&start).is_err());
    }
    #[tokio::test]
    async fn bounded_frames_reject_oversize_and_incomplete_input() {
        let bytes = vec![b'x'; MAX_FRAME_BYTES + 1];
        assert!(
            read_frame(&mut BufReader::new(bytes.as_slice()))
                .await
                .is_err()
        );
        assert!(
            read_frame(&mut BufReader::new(b"{}".as_slice()))
                .await
                .is_err()
        );
        assert_eq!(
            read_frame(&mut BufReader::new(b"{}\n".as_slice()))
                .await
                .unwrap()
                .unwrap(),
            b"{}\n"
        );
    }
    #[tokio::test]
    async fn cancellation_sets_both_signals_and_bounds_a_stalled_llm_future() {
        let cancel = CancellationToken::new();
        let shutdown = AtomicBool::new(false);
        let mut reader =
            BufReader::new(b"{\"type\":\"cancel\",\"run_id\":\"test-run\"}\n".as_slice());
        let before = std::time::Instant::now();
        let (status, result, error) = drive_turn(
            std::future::pending(),
            &mut reader,
            "test-run",
            &cancel,
            &shutdown,
            Duration::from_secs(60),
        )
        .await;
        assert_eq!(status, "interrupted");
        assert!(result.is_none() && error.is_none());
        assert!(cancel.is_cancelled() && shutdown.load(Ordering::Acquire));
        assert!(before.elapsed() < Duration::from_secs(4));
    }
    #[test]
    fn model_call_identity_is_stable_and_not_deduplicated_by_arguments() {
        assert_eq!(
            call_verb("skill_0", "call-1").unwrap(),
            "skill_0/63616c6c2d31"
        );
        assert_eq!(
            call_verb("skill_0", "call-1").unwrap(),
            call_verb("skill_0", "call-1").unwrap()
        );
        assert_ne!(
            call_verb("skill_0", "call-1").unwrap(),
            call_verb("skill_0", "call-2").unwrap()
        );
        assert!(call_verb("skill_0", "").is_err());
    }
    #[tokio::test]
    async fn cancelled_resident_call_never_dispatches_http() {
        let start = startup();
        let registry = registry(&start).unwrap();
        let mut context = ToolContext::zero();
        context.tool_id = "call-1".into();
        let cancel = CancellationToken::new();
        cancel.cancel();
        context.turn_cancel = Some(cancel);
        let error = registry
            .get("studio_invoke_0")
            .unwrap()
            .execute_with_context(&context, &json!({}))
            .await
            .err()
            .expect("cancelled bridge must fail");
        assert!(
            error
                .to_string()
                .contains("cancelled before robot dispatch")
        );
    }
    #[test]
    fn protocol_scrubbing_preserves_json_and_removes_secrets() {
        let mut wire = Wire::new("test-run".into(), "secret-with-quote\"\\".into());
        wire.bridge_url = "http://127.0.0.1:12345/capability-secret".into();
        let payload = json!({"nested":[format!("provider said {} then {}",wire.secret,wire.bridge_url)],"name":"tool"});
        let encoded = wire.redact(payload.to_string()).unwrap();
        assert!(!encoded.contains("capability-secret") && !encoded.contains("secret-with-quote"));
        let decoded: Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded["name"], "tool");
        assert!(
            decoded["nested"][0]
                .as_str()
                .unwrap()
                .contains("[redacted]")
        );
    }
    #[test]
    fn session_roundtrip_preserves_native_tool_transcript() {
        let mut start = startup();
        let root =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/octos/test-fixtures");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(format!("session-{}.json", std::process::id()));
        start.session_path = path.clone();
        let mut assistant = Message::assistant("");
        assistant.tool_calls = Some(vec![
            serde_json::from_value(
                json!({"id":"call-1","name":"studio_invoke_0","arguments":{"value":7}}),
            )
            .unwrap(),
        ]);
        let mut tool = Message::assistant("{\"success\":true}");
        tool.role = octos_core::MessageRole::Tool;
        tool.tool_call_id = Some("call-1".into());
        let messages = vec![
            Message::user("Inspect"),
            assistant,
            tool,
            Message::assistant("Measured"),
        ];
        let expected = serde_json::to_value(&messages).unwrap();
        save_session(
            &path,
            &start,
            messages,
            &Wire::new("test-run".into(), String::new()),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(load_session(&path, &start).unwrap()).unwrap(),
            expected
        );
        start.resource_revision = json!("other");
        assert!(load_session(&path, &start).is_err());
        std::fs::remove_file(path).unwrap();
    }
}

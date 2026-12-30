//! Assembly-only workflow. Resource state and results always come from Core receipts.
use super::*;
const AGENT_TIERS: [&str; 4] = [
    "observe",
    "safe_motion",
    "full_actuation",
    "emergency_override",
];
const AGENT_PROVIDERS: [&str; 3] = ["openai_compatible", "local", "custom"];

pub(crate) fn validate_agent_gate_c(endpoint: &str, credential_env: &str) -> Result<(), String> {
    let env_name = credential_env.trim();
    if !env_name.is_empty()
        && env_name != "DOROBOT_ROBOTICS_LLM_API_KEY"
        && !env_name.starts_with("DOROBOT_VLM_")
    {
        return Err(
            "Gate C: 凭据环境变量名必须以 DOROBOT_VLM_ 开头或使用 DOROBOT_ROBOTICS_LLM_API_KEY（严禁填写密钥）。"
                .into(),
        );
    }
    let ep = endpoint.trim();
    if !ep.is_empty() {
        let parsed = url::Url::parse(ep)
            .map_err(|e| format!("Gate C: LLM endpoint URL 无效: {e}"))?;
        let scheme = parsed.scheme();
        if scheme != "http" && scheme != "https" {
            return Err("Gate C: LLM endpoint 仅支持 http/https 协议。".into());
        }
        let host = parsed.host_str().unwrap_or("").trim_matches(['[', ']']);
        let is_loopback = host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if !is_loopback && scheme != "https" {
            return Err("Gate C: 非本机回环 LLM endpoint 必须使用 HTTPS。".into());
        }
    }
    Ok(())
}

pub(crate) fn clean_assistant_markdown_for_plain_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next) = chars.peek() {
                if matches!(next, '_' | '*' | '[' | ']' | '`') {
                    out.push(next);
                    chars.next();
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

pub(crate) fn localize_capability_slot_tag(slot: &str, en: bool) -> &str {
    if en {
        return slot;
    }
    match slot {
        "locomotion" => "行走RL",
        "navigation" => "定位导航",
        "manipulation" => "双臂操作",
        other => other,
    }
}

pub(crate) fn localize_tool_receipt_message(msg: &str, en: bool) -> String {
    if en || msg.is_empty() {
        return msg.to_string();
    }
    let trimmed = msg.trim();
    if trimmed == "Read-only sensor snapshot" {
        return "只读传感器快照已返回".into();
    }
    if trimmed == "Call already dispatched" {
        return "调用已下发".into();
    }
    if trimmed == "Skill is disabled by its canonical activation gate" {
        return "技能已被启用门禁禁用".into();
    }
    if trimmed == "Skill is no longer loaded" {
        return "技能当前未加载".into();
    }
    if trimmed == "Only simulation operations are supported" {
        return "当前仅支持仿真操作".into();
    }
    if trimmed == "pose ok" {
        return "位姿读取正常".into();
    }
    if trimmed == "arrived" {
        return "已到达目标点".into();
    }
    if trimmed == "running" {
        return "运行中".into();
    }
    if trimmed == "Octos execution finished" {
        return "Octos 指令执行完成".into();
    }
    if let Some(rest) = trimmed.strip_prefix("Cross-domain handoff ") {
        return format!("跨域控制权切换受阻：{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("Navigated to ") {
        return format!("已导航至 {rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("Manipulation completed for ") {
        return format!("已完成仿真抓取操作：{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("Grasped ") {
        return format!("已抓取 {rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("Placed ") {
        return format!("已放置 {rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("Moved to ") {
        return format!("已移动至 {rest}");
    }
    if let Some(inner) = trimmed
        .strip_prefix("[READ] ")
        .and_then(|s| s.strip_suffix(" snapshot returned"))
    {
        return format!("[只读] {inner} 快照已返回");
    }
    if let Some(inner) = trimmed.strip_suffix(" snapshot returned") {
        return format!("{inner} 快照已返回");
    }
    msg.to_string()
}

pub(crate) fn format_agent_trace_receipts(job: &JobRecord, en: bool) -> String {
    let Some(trace) = job.evidence.get("trace").and_then(Value::as_array) else {
        return String::new();
    };
    if trace.is_empty() {
        return String::new();
    }
    trace
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let name = item
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let slot = item
                .get("capability_slot")
                .and_then(Value::as_str)
                .map(|s| format!(" [{}]", localize_capability_slot_tag(s, en)))
                .unwrap_or_default();
            let res = item.get("result");
            let badge = if res.and_then(|r| r.get("readonly")).and_then(Value::as_bool) == Some(true)
            {
                if en { "[READ]" } else { "[只读]" }
            } else {
                match res.and_then(|r| r.get("success")).and_then(Value::as_bool) {
                    Some(true) => "[✓]",
                    Some(false) => "[✕]",
                    None => "[○]",
                }
            };
            let raw_msg = res
                .and_then(|r| r.get("message").or_else(|| r.get("error")))
                .and_then(Value::as_str)
                .unwrap_or("");
            let msg = localize_tool_receipt_message(raw_msg, en);
            format!("{}. {badge} {name}{slot} {msg}", i + 1)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn format_assembly_wizard_banner(
    mode: crate::closed_loop::EnvironmentMode,
    scene: Option<&SceneDefinition>,
    fleet: &dorobot_studio_core::fleet_registry::RobotFleetRegistry,
    en: bool,
) -> String {
    match mode {
        crate::closed_loop::EnvironmentMode::Sim => match scene {
            Some(sc) => {
                let p = sc.robot_initial_pose.position;
                let r = sc.robot_initial_pose.rpy_rad;
                if en {
                    format!(
                        "Sim Mode · Scene: {} | robot_initial_pose: pos=[{:.2}, {:.2}, {:.2}]m rpy=[{:.2}, {:.2}, {:.2}]rad",
                        sc.meta.reference.key(), p[0], p[1], p[2], r[0], r[1], r[2]
                    )
                } else {
                    format!(
                        "仿真模式 · 场景：{} | 初始位姿：pos=[{:.2}, {:.2}, {:.2}]m rpy=[{:.2}, {:.2}, {:.2}]rad",
                        sc.meta.reference.key(), p[0], p[1], p[2], r[0], r[1], r[2]
                    )
                }
            }
            None => {
                if en {
                    "Sim Mode · Select a scene with robot_initial_pose (configure in Scene Editor)."
                        .into()
                } else {
                    "仿真模式 · 请选择含机器人初始位姿的场景（可在场景管理中调整）。".into()
                }
            }
        },
        crate::closed_loop::EnvironmentMode::Real => {
            let r1_robot = fleet
                .default_robot_id
                .as_deref()
                .and_then(|id| fleet.robots.iter().find(|r| r.robot_id == id))
                .filter(|r| r.confirmed_mac.is_some())
                .or_else(|| fleet.robots.iter().find(|r| r.confirmed_mac.is_some()));
            match r1_robot {
                Some(rec) => {
                    let ep = dorobot_studio_core::fleet_registry::effective_zenoh_endpoint(rec)
                        .unwrap_or_else(|_| "invalid".into());
                    if en {
                        format!(
                            "Real Mode · R1 Verified: {} ({}) @ {ep} · live link requires WAIT_DEVICE check",
                            rec.display_name, rec.robot_id
                        )
                    } else {
                        format!(
                            "实机模式 · 已通过 R1 核验：{} ({}) @ {ep} · 下发前须确认在线（WAIT_DEVICE 诚实门禁）",
                            rec.display_name, rec.robot_id
                        )
                    }
                }
                None => {
                    if en {
                        "WAIT_DEVICE · Real Mode requires an R1 MAC-verified robot in Robot Manager → Physical."
                            .into()
                    } else {
                        "WAIT_DEVICE · 实机模式必选已在「机器人管理 → 实体机器人」完成 R1 物理 MAC 核验的设备。"
                            .into()
                    }
                }
            }
        }
    }
}
fn agent_limits(timeout: f64, rounds: u64, tier: &str) -> Result<Value, String> {
    if !timeout.is_finite() || !(1.0..=3600.0).contains(&timeout) {
        return Err(
            "Agent wall timeout must be finite and in 1..3600 seconds / Agent墙钟超时须为1–3600秒"
                .into(),
        );
    }
    if !(1..=16).contains(&rounds) {
        return Err(
            "Agent maximum_tool_rounds must be an integer in 1..16 / 工具轮数须为1–16的整数".into(),
        );
    }
    if !AGENT_TIERS.contains(&tier) {
        return Err(
            "Choose an existing Agent allowed_safety_tier / 请选择已有的动作授权等级".into(),
        );
    }
    Ok(json!({"timeout_seconds":timeout,"maximum_tool_rounds":rounds,"allowed_safety_tier":tier}))
}

#[derive(Clone, Debug, PartialEq)]
pub enum CallSchemaFieldKind {
    Enum(Vec<String>),
    Vec3Number,
    Bool,
    Number,
    Text,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CallSchemaFieldSpec {
    pub key: String,
    pub title: String,
    pub kind: CallSchemaFieldKind,
    pub default_value: Value,
}

pub fn parse_call_schema_fields(schema: &Value) -> Vec<CallSchemaFieldSpec> {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, prop) in props {
        let title = prop
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(key.as_str())
            .to_string();
        let default_opt = prop.get("default").cloned();
        let kind = if let Some(arr) = prop.get("enum").and_then(Value::as_array) {
            let options: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if !options.is_empty() {
                CallSchemaFieldKind::Enum(options)
            } else {
                CallSchemaFieldKind::Text
            }
        } else {
            let ty = prop.get("type").and_then(Value::as_str).unwrap_or("");
            let is_vec3_schema = ty == "array"
                && (prop.get("minItems").and_then(Value::as_u64) == Some(3)
                    || prop.get("maxItems").and_then(Value::as_u64) == Some(3)
                    || default_opt
                        .as_ref()
                        .and_then(Value::as_array)
                        .is_some_and(|a| a.len() == 3 && a.iter().all(Value::is_number)));
            if is_vec3_schema {
                CallSchemaFieldKind::Vec3Number
            } else if ty == "boolean" {
                CallSchemaFieldKind::Bool
            } else if ty == "number" || ty == "integer" {
                CallSchemaFieldKind::Number
            } else {
                CallSchemaFieldKind::Text
            }
        };
        let default_value = default_opt.unwrap_or_else(|| match &kind {
            CallSchemaFieldKind::Enum(opts) => {
                json!(opts.first().cloned().unwrap_or_default())
            }
            CallSchemaFieldKind::Vec3Number => json!([0.0, 0.0, 0.0]),
            CallSchemaFieldKind::Bool => json!(false),
            CallSchemaFieldKind::Number => json!(0.0),
            CallSchemaFieldKind::Text => json!(""),
        });
        out.push(CallSchemaFieldSpec {
            key: key.clone(),
            title,
            kind,
            default_value,
        });
    }
    out
}

/// Strictly distinguishes logical simulation stubs from measured outcomes.
pub fn format_sequence_receipt_line(
    receipt: &crate::unified_orchestration::SequenceStepReceipt,
    en: bool,
) -> String {
    let sec = receipt.elapsed_ms as f64 / 1000.0;
    let step_no = receipt.index + 1;
    if receipt.simulation_stub {
        return if en {
            format!(
                "[STUB] #{step_no} {} · {sec:.2}s · Logical stub only (not physical arrival evidence) — {}",
                receipt.label, receipt.message
            )
        } else {
            format!(
                "[模拟桩 STUB] 第{step_no}步 {} · 耗时 {sec:.2}s · 仅逻辑桩 · 不构成物理到位证据 — {}",
                receipt.label, receipt.message
            )
        };
    }
    match receipt.observed_success {
        Some(true) => {
            if en {
                format!(
                    "[✓] #{step_no} {} · {sec:.2}s · Measured pass — {}",
                    receipt.label, receipt.message
                )
            } else {
                format!(
                    "[✓] 第{step_no}步 {} · 耗时 {sec:.2}s · 实测通过 — {}",
                    receipt.label, receipt.message
                )
            }
        }
        Some(false) => {
            if en {
                format!(
                    "[✕] #{step_no} {} · {sec:.2}s · Measured fail — {}",
                    receipt.label, receipt.message
                )
            } else {
                format!(
                    "[✕] 第{step_no}步 {} · 耗时 {sec:.2}s · 实测失败 — {}",
                    receipt.label, receipt.message
                )
            }
        }
        None => {
            if en {
                format!(
                    "[○] #{step_no} {} · {sec:.2}s · Unassessed — {}",
                    receipt.label, receipt.message
                )
            } else {
                format!(
                    "[○] 第{step_no}步 {} · 耗时 {sec:.2}s · 未评估 — {}",
                    receipt.label, receipt.message
                )
            }
        }
    }
}

enum VisualFieldBinding {
    Enum {
        step_index: usize,
        key: String,
        options: Vec<String>,
        widget: WidgetRef,
    },
    Vec3 {
        step_index: usize,
        key: String,
        widgets: [WidgetRef; 3],
    },
    Bool {
        step_index: usize,
        key: String,
        widget: WidgetRef,
    },
    Number {
        step_index: usize,
        key: String,
        widget: WidgetRef,
    },
    Text {
        step_index: usize,
        key: String,
        widget: WidgetRef,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum AssemblyViewMode {
    #[default]
    ProjectList,
    ProjectWorkspace {
        project: ResourceRef,
    },
}

pub(super) fn probe_openai_compatible_models(
    base_url: &str,
    api_key_env: Option<&str>,
) -> Result<String, String> {
    let url_trimmed = base_url.trim();
    if url_trimmed.is_empty() {
        return Err("Gate C: LLM base_url 不能为空。".into());
    }
    let env_trimmed = api_key_env.map(str::trim).unwrap_or("");
    validate_agent_gate_c(url_trimmed, env_trimmed)?;
    let models_url = format!("{}/models", url_trimmed.trim_end_matches('/'));
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(4))
        .build();
    let mut req = agent.get(&models_url);
    if !env_trimmed.is_empty() {
        if let Ok(token) = std::env::var(env_trimmed) {
            let t = token.trim();
            if !t.is_empty() {
                req = req.set("Authorization", &format!("Bearer {t}"));
            }
        }
    }
    let resp = req
        .call()
        .map_err(|e| format!("LLM endpoint 不可达 ({models_url}): {e}"))?;
    let raw = resp
        .into_string()
        .map_err(|e| format!("LLM /models 读取响应失败: {e}"))?;
    let body: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("LLM /models 响应非有效 JSON: {e}"))?;
    let ids: Vec<String> = body
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("id").and_then(Value::as_str))
                .map(str::to_string)
                .take(6)
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        Ok(format!("已连通 {models_url}（未返回模型 ID 列表）"))
    } else {
        Ok(format!("已连通: {}", ids.join(", ")))
    }
}

fn a_btn(cx: &mut Cx, label: &str, primary: bool) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = if primary {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Primary{width:Fit height:28 min_height:28 padding:Inset{left:12 right:12 top:0 bottom:0}}
            })
        } else {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Action{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
            })
        };
        WidgetRef::script_from_value(vm, v)
    });
    w.set_text(cx, label);
    w
}

fn a_ghost_btn(cx: &mut Cx, label: &str) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Ghost{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
        });
        WidgetRef::script_from_value(vm, v)
    });
    w.set_text(cx, label);
    w
}

fn a_soft_danger_btn(cx: &mut Cx, label: &str) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.SoftDanger{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
        });
        WidgetRef::script_from_value(vm, v)
    });
    w.set_text(cx, label);
    w
}

fn a_estop_btn(cx: &mut Cx, label: &str) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Action{
                width:Fit height:28 min_height:28
                padding:Inset{left:12 right:12 top:0 bottom:0}
                draw_bg +:{pixel:fn(){
                    let sdf=Sdf2d.viewport(self.pos*self.rect_size)
                    sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
                    sdf.fill_keep(mix(#xB91C1C,#x991B1B,self.hover))
                    sdf.stroke(#x7F1D1D,1.0)
                    return sdf.result
                }}
                draw_text +:{get_color:fn(){return #xFFFFFF}}
                text:""
            }
        });
        WidgetRef::script_from_value(vm, v)
    });
    w.set_text(cx, label);
    w
}

fn a_card(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Card{
                width:Fill height:Fit flow:Down spacing:8
                padding:Inset{left:16 right:16 top:14 bottom:14}
            }
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn a_wrap_row(cx: &mut Cx, spacing: f64) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:Fill height:Fit flow:Right{wrap:true} spacing:#(spacing) align:Align{y:0.5}}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn a_input(cx: &mut Cx, placeholder: &str, height: f64, multiline: bool) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = if multiline {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Input{width:Fill height:#(height) is_multiline:true}
            })
        } else {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Input{width:Fill height:#(height)}
            })
        };
        WidgetRef::script_from_value(vm, v)
    });
    w.as_text_input().set_empty_text(cx, placeholder.to_string());
    w
}

fn a_lbl(cx: &mut Cx, text: &str, caption: bool) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = if caption {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Caption{width:Fill max_lines:16 text:""}
            })
        } else {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Body{width:Fill max_lines:16 text:""}
            })
        };
        WidgetRef::script_from_value(vm, v)
    });
    w.set_text(cx, text);
    w
}

fn a_append_lbl(cx: &mut Cx, parent: &WidgetRef, id: &str, text: &str, caption: bool) {
    let w = a_lbl(cx, text, caption);
    RoboticsPanel::append(cx, parent, id, w);
}

fn a_clicked(slot: &Option<WidgetRef>, actions: &Actions) -> bool {
    slot.as_ref().is_some_and(|w| w.as_button().clicked(actions))
}

#[derive(Default)]
pub(super) struct AssemblyVisualState {
    raw_open: BTreeMap<usize, bool>,
    raw_toggles: Vec<(usize, WidgetRef, WidgetRef)>,
    visual_controls: Vec<VisualFieldBinding>,
    dirty_banner: Option<WidgetRef>,
    agent_skill_slot_sig: String,
    agent_skill_slot_toggles: Vec<(ResourceRef, WidgetRef)>,
    // G57: AssemblyProject Master-Detail Hub + Octos Workspace
    pub(super) project_view_mode: AssemblyViewMode,
    pub(super) legacy_advanced_mode: bool,
    btn_back_from_legacy: Option<WidgetRef>,
    proj_list_view: Option<WidgetRef>,
    proj_ws_view: Option<WidgetRef>,
    proj_cards_inner: Option<WidgetRef>,
    proj_search_input: Option<WidgetRef>,
    btn_proj_new: Option<WidgetRef>,
    btn_proj_legacy_list: Option<WidgetRef>,
    pub(super) proj_list_sig: String,
    pub(super) inspected_project: Option<ResourceRef>,
    proj_inspector: Option<WidgetRef>,
    proj_insp_close_btn: Option<WidgetRef>,
    proj_insp_open_btn: Option<WidgetRef>,
    proj_insp_clone_btn: Option<WidgetRef>,
    pub(super) proj_insp_del_btn: Option<WidgetRef>,
    proj_insp_sig: String,
    proj_inspect_btns: Vec<(WidgetRef, ResourceRef)>,
    proj_open_btns: Vec<(WidgetRef, ResourceRef)>,
    proj_clone_btns: Vec<(WidgetRef, ResourceRef)>,
    proj_arch_btns: Vec<(WidgetRef, ResourceRef)>,
    proj_del_btns: Vec<(WidgetRef, ResourceRef)>,
    pub(super) editing_project: Option<AssemblyProject>,
    pub(super) editing_project_key: Option<String>,
    ws_opts_sig: String,
    ws_slots_sig: String,
    ws_title_lbl: Option<WidgetRef>,
    ws_octos_status_lbl: Option<WidgetRef>,
    ws_robot_pick: Option<WidgetRef>,
    ws_robot_options: Vec<AssemblyRobotBinding>,
    ws_robot_hint_lbl: Option<WidgetRef>,
    ws_scene_pick: Option<WidgetRef>,
    ws_scene_options: Vec<ResourceRef>,
    ws_scene_hint_lbl: Option<WidgetRef>,
    ws_slot_picks: [Option<WidgetRef>; 3],
    ws_slot_options: [Vec<Option<ResourceRef>>; 3],
    ws_endpoint_input: Option<WidgetRef>,
    ws_model_input: Option<WidgetRef>,
    ws_apikey_env_input: Option<WidgetRef>,
    ws_llm_probe_lbl: Option<WidgetRef>,
    ws_sensor_checks: [Option<WidgetRef>; 5],
    ws_prompt_input: Option<WidgetRef>,
    ws_btn_back: Option<WidgetRef>,
    ws_btn_save: Option<WidgetRef>,
    ws_btn_activate_skills: Option<WidgetRef>,
    ws_btn_probe_llm: Option<WidgetRef>,
    ws_btn_run_nl: Option<WidgetRef>,
    ws_btn_cancel: Option<WidgetRef>,
    ws_btn_estop: Option<WidgetRef>,
    ws_btn_advanced: Option<WidgetRef>,
    ws_trace_lbl: Option<WidgetRef>,
    ws_receipts_lbl: Option<WidgetRef>,
    ws_control_bus_lbl: Option<WidgetRef>,
    ws_pipeline_strip: Option<WidgetRef>,
    ws_pipeline_sig: String,
    ws_status_strip: Option<WidgetRef>,
    ws_status_strip_sig: String,
    ledger_tab_btns: [Option<WidgetRef>; 3],
    llm_probe_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    llm_probe_status: String,
    llm_probe_error: bool,
    ws_active_job_id: Option<String>,
    pub(super) ws_banner_msg: String,
    pub(super) ws_banner_error: bool,
    // G59: Sequential activation queue (LoadScene -> LoadSkill* -> ValidateAgent -> optional TestAgent)
    ws_activation_queue: std::collections::VecDeque<JobRequest>,
    ws_activation_in_flight_op: Option<JobOperation>,
    ws_activation_project_key: Option<String>,
    ws_activation_waiting_gen: u64,
    ws_activation_last_status_rev: u64,
    ws_activation_total: usize,
    ws_activation_done: usize,
    ws_auto_run_nl_after_activation: bool,
    ws_pending_nl_gen: Option<u64>,
    ws_pending_nl_status_rev: u64,
}

impl AssemblyVisualState {
    pub(super) fn invalidate_activation(&mut self) {
        self.ws_activation_queue.clear();
        self.ws_activation_in_flight_op = None;
        self.ws_activation_project_key = None;
        self.ws_auto_run_nl_after_activation = false;
    }
    pub(super) fn editing_project_ref(&self) -> Option<ResourceRef> {
        self.editing_project.as_ref().map(|p| p.meta.reference.clone())
    }
    fn clear_hub_widgets(&mut self) {
        self.proj_list_view = None;
        self.proj_ws_view = None;
        self.proj_cards_inner = None;
        self.proj_search_input = None;
        self.btn_proj_new = None;
        self.btn_proj_legacy_list = None;
        self.proj_list_sig.clear();
        self.proj_inspector = None;
        self.proj_insp_close_btn = None;
        self.proj_insp_open_btn = None;
        self.proj_insp_clone_btn = None;
        self.proj_insp_del_btn = None;
        self.proj_insp_sig.clear();
        self.proj_inspect_btns.clear();
        self.proj_open_btns.clear();
        self.proj_clone_btns.clear();
        self.proj_arch_btns.clear();
        self.proj_del_btns.clear();
        self.ws_opts_sig.clear();
        self.ws_slots_sig.clear();
        self.ws_title_lbl = None;
        self.ws_octos_status_lbl = None;
        self.ws_robot_pick = None;
        self.ws_robot_hint_lbl = None;
        self.ws_scene_pick = None;
        self.ws_scene_hint_lbl = None;
        self.ws_slot_picks = [None, None, None];
        self.ws_endpoint_input = None;
        self.ws_model_input = None;
        self.ws_apikey_env_input = None;
        self.ws_llm_probe_lbl = None;
        self.ws_sensor_checks = [None, None, None, None, None];
        self.ws_prompt_input = None;
        self.ws_btn_back = None;
        self.ws_btn_save = None;
        self.ws_btn_activate_skills = None;
        self.ws_btn_probe_llm = None;
        self.ws_btn_run_nl = None;
        self.ws_btn_cancel = None;
        self.ws_btn_estop = None;
        self.ws_btn_advanced = None;
        self.ws_trace_lbl = None;
        self.ws_receipts_lbl = None;
        self.ws_control_bus_lbl = None;
        self.ws_pipeline_strip = None;
        self.ws_pipeline_sig.clear();
        self.ws_status_strip = None;
        self.ws_status_strip_sig.clear();
    }
}

#[derive(Clone, Debug)]
pub(super) enum AssemblyAction {
    Append(ResourceRef),
    Move(usize, i32),
    Remove(usize),
    ApplyArguments(usize),
    ToggleStub(usize),
    RemoveAgentTool(ResourceRef),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(id: &str) -> ResourceRef {
        ResourceRef {
            id: id.into(),
            version: 1,
        }
    }
    fn meta(id: &str) -> ResourceMeta {
        ResourceMeta {
            reference: reference(id),
            name: id.into(),
            description: String::new(),
        }
    }
    fn fixture() -> RoboticsSnapshot {
        let mut s = RoboticsSnapshot::default();
        let contract = crate::presets::contract(ExampleProfile::Woodblock);
        s.worker_available = true;
        for suffix in ["a", "b"] {
            let body = format!("body-{suffix}");
            let scene = format!("scene-{suffix}");
            let task = format!("task-{suffix}");
            let definition = format!("definition-{suffix}");
            let skill = format!("skill-{suffix}");
            s.resources.devices.insert(
                reference(&body).key(),
                DeviceDefinition {
                    meta: meta(&body),
                    contract: contract.clone(),
                    configuration: json!({}),
                    readiness: "ready".into(),
                },
            );
            s.resources.scenes.insert(
                reference(&scene).key(),
                SceneDefinition {
                    meta: meta(&scene),
                    principal_device: reference(&body),
                    contract: contract.clone(),
                    simulator: SimulatorBackend::Mujoco,
                    layout: json!({}),
                    props: json!({}),
                    robot_initial_pose: RobotInitialPose::default(),
                    builtin_sample: false,
                },
            );
            s.resources.tasks.insert(
                reference(&task).key(),
                TaskDefinition {
                    meta: meta(&task),
                    scene: reference(&scene),
                    contract: contract.clone(),
                    call_schema: json!({"type":"object"}),
                    conditions: SuccessConditions::default(),
                    configuration: json!({"native_operation":"home"}),
                },
            );
            s.resources.skill_definitions.insert(
                reference(&definition).key(),
                SkillDefinition {
                    meta: meta(&definition),
                    task: reference(&task),
                    call_schema: json!({"type":"object"}),
                    contract: contract.clone(),
                },
            );
            s.resources.skill_instances.insert(
                reference(&skill).key(),
                SkillInstance {
                    meta: meta(&skill),
                    definition: reference(&definition),
                    device: reference(&body),
                    model: None,
                    enabled: true,
                    arguments: json!({}),
                },
            );
            s.loaded_skills.insert(
                reference(&skill).key(),
                LoadedSkill {
                    skill: reference(&skill),
                    generation: 1,
                    job_id: "load".into(),
                    model: None,
                },
            );
        }
        s
    }
    fn setup(section: Section) -> (Cx, RoboticsPanel, RoboticsSnapshot) {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            vm.capture_errors();
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            RoboticsPanel::create(vm, Lab::Assembly)
        });
        let snapshot = fixture();
        panel.section = section;
        panel.selections.insert(Kind::Scene, reference("scene-a"));
        panel.selections.insert(Kind::Device, reference("body-a"));
        panel.selections.insert(Kind::Task, reference("task-a"));
        panel.build(&mut cx, &snapshot);
        (cx, panel, snapshot)
    }
    fn step(id: &str) -> OrchestrationStep {
        OrchestrationStep {
            skill: reference(id),
            arguments: json!({}),
            simulation_stub: false,
        }
    }

    #[test]
    fn identical_contracts_do_not_allow_another_scene_or_body() {
        let s = fixture();
        assert!(skill_in_scene(
            &s,
            &s.resources.skill_instances["skill-a@1"],
            &reference("scene-a"),
            &reference("body-a")
        ));
        assert!(!skill_in_scene(
            &s,
            &s.resources.skill_instances["skill-b@1"],
            &reference("scene-a"),
            &reference("body-a")
        ));
        let mut wrong_body = s.resources.skill_instances["skill-a@1"].clone();
        wrong_body.device = reference("body-b");
        assert!(!skill_in_scene(
            &s,
            &wrong_body,
            &reference("scene-a"),
            &reference("body-a")
        ));
    }

    #[test]
    fn default_rules_only_accept_measured_task_assessments() {
        assert!(rules_valid(&measured_rules()));
        for invalid in [
            json!({"all":[]}),
            json!({"source":"llm","path":"reply","operator":"eq","value":true}),
            json!({"all":[{"source":"task_observation","path":"assessment.success","operator":"eq","value":false}]}),
        ] {
            assert!(!rules_valid(&invalid));
        }
    }

    #[test]
    fn g21_assembly_wizard_switches_sim_pose_and_real_r1_wait_device() {
        let s = fixture();
        let sc = s.resources.scenes.get(&reference("scene-a").key()).unwrap();
        let empty_fleet = dorobot_studio_core::fleet_registry::RobotFleetRegistry::default();
        let sim_msg = format_assembly_wizard_banner(
            crate::closed_loop::EnvironmentMode::Sim,
            Some(sc),
            &empty_fleet,
            false,
        );
        assert!(sim_msg.contains("scene-a@1"));
        assert!(sim_msg.contains("pos="));

        let real_empty = format_assembly_wizard_banner(
            crate::closed_loop::EnvironmentMode::Real,
            Some(sc),
            &empty_fleet,
            false,
        );
        assert!(real_empty.contains("WAIT_DEVICE"));

        let mut fleet = empty_fleet;
        fleet.robots.push(
            dorobot_studio_core::fleet_registry::PhysicalRobotRecord {
                robot_id: "g1-lab-01".into(),
                display_name: "G1 Lab".into(),
                profile_id: "unitree_g1_23dof_dex1_real".into(),
                transport:
                    dorobot_studio_core::fleet_registry::PhysicalRobotTransport::ExistingArpZenoh {
                        arp_ws_url: "wss://10.0.0.5:8765".into(),
                        zenoh_endpoint: "tcp/10.0.0.5:7447".into(),
                    },
                confirmed_mac: Some("AA:BB:CC:DD:EE:01".into()),
                device_binding_sha256: None,
                last_seen_utc: None,
                builtin_sample: false,
            },
        );
        let real_r1 = format_assembly_wizard_banner(
            crate::closed_loop::EnvironmentMode::Real,
            Some(sc),
            &fleet,
            false,
        );
        assert!(real_r1.contains("g1-lab-01"));
        assert!(real_r1.contains("tcp/10.0.0.5:7447"));
    }

    #[test]
    fn g23_g24_agent_visual_config_octos_probe_gate_c_and_trace_receipts() {
        assert!(validate_agent_gate_c("http://127.0.0.1:8080/v1", "DOROBOT_VLM_LOCAL").is_ok());
        assert!(validate_agent_gate_c("https://api.example.invalid/v1", "").is_ok());
        assert!(validate_agent_gate_c("http://api.example.invalid/v1", "").is_err());
        assert!(validate_agent_gate_c("https://api.example.invalid/v1", "OPENAI_API_KEY").is_err());

        let (mut cx, mut panel, mut s) = setup(Section::Agent);
        assert!(!panel
            .root
            .label(&cx, ids!(robotics_agent_octos_status))
            .text()
            .is_empty());
        assert!(panel
            .root
            .widget(&cx, ids!(robotics_agent_provider_pick))
            .area()
            .rect(&cx)
            .size
            .x >= 0.0);

        panel.set_field(&mut cx, "id", "agent-gc");
        panel.set_field(&mut cx, "endpoint", "http://public.invalid/v1");
        assert!(panel.assembly_check(&s).is_err());
        panel.set_field(&mut cx, "endpoint", "https://public.invalid/v1");
        panel.set_field(&mut cx, "credential_env", "RAW_LEAK_KEY");
        assert!(panel.assembly_check(&s).is_err());
        panel.set_field(&mut cx, "credential_env", "DOROBOT_VLM_API_KEY");
        panel.set_field(
            &mut cx,
            "tools",
            serde_json::to_string(&vec![reference("skill-a")]).unwrap(),
        );
        assert!(panel.assembly_check(&s).is_ok());

        let mut job = JobRecord {
            id: "j-trace".into(),
            generation: 1,
            request: panel.request(JobOperation::TestAgent),
            phase: JobPhase::Running,
            progress: None,
            message: "running".into(),
            evidence: json!({
                "trace": [
                    {
                        "tool_name": "sensor_get_pose",
                        "result": {"readonly": true, "success": true, "message": "pose ok"}
                    },
                    {
                        "tool_name": "skill_nav",
                        "capability_slot": "navigation",
                        "result": {"success": true, "message": "arrived"}
                    }
                ]
            }),
            log_path: None,
            success: None,
        };
        let trace = format_agent_trace_receipts(&job, false);
        assert!(trace.contains("[只读] sensor_get_pose"));
        assert!(trace.contains("[✓] skill_nav [定位导航]"));
        let trace_en = format_agent_trace_receipts(&job, true);
        assert!(trace_en.contains("[✓] skill_nav [navigation]"));

        job.phase = JobPhase::Completed;
        s.jobs.insert(job.id.clone(), job);
        let _ = s;
    }

    #[test]
    fn g22_rl_progress_stream_surfaces_reward_and_elapsed() {
        let (_cx, panel, _s) = setup(Section::Rl);
        let job = JobRecord {
            id: "rl-job".into(),
            generation: 1,
            request: panel.request(JobOperation::TrainRl),
            phase: JobPhase::Running,
            progress: Some(0.5),
            message: json!({"phase":"training","step":10,"total":20,"loss":0.1234,"reward":1.75,"elapsed_s":12.3}).to_string(),
            evidence: json!({}),
            log_path: None,
            success: None,
        };
        let msg = panel.active_job_message(&job);
        assert!(msg.contains("10/20"));
        assert!(msg.contains("loss 0.1234"));
        assert!(msg.contains("reward 1.750"));
        assert!(msg.contains("12.3s"));
    }
    #[test]
    fn agent_limits_controls_defaults_preservation_and_explicit_full_actuation_revision() {
        let (mut cx, mut panel, mut s) = setup(Section::Agent);
        panel.set_field(&mut cx, "id", "budget-agent");
        panel.set_field(&mut cx, "name", "Budget Agent");
        panel.set_field(&mut cx, "llm_model", "local-model");
        assert_eq!(
            panel.assembly_agent_limits().unwrap(),
            json!({"timeout_seconds":120.,"maximum_tool_rounds":8,"allowed_safety_tier":"safe_motion"})
        );
        let mut saved = match panel.save(&s).unwrap() {
            RoboticsIntent::SaveAgent(a) => a,
            _ => unreachable!(),
        };
        saved.parameters["timeout_seconds"] = json!(180);
        saved.parameters["maximum_tool_rounds"] = json!(4);
        saved.parameters["allowed_safety_tier"] = json!("full_actuation");
        saved.parameters["timeout_sim_s"] = json!(90);
        saved.parameters["retained_custom_setting"] = json!("unchanged");
        s.resources
            .agents
            .insert(saved.meta.reference.key(), saved.clone());
        panel
            .selections
            .insert(Kind::Agent, saved.meta.reference.clone());
        panel.inspect(&mut cx, &s);
        assert_eq!(panel.input("timeout_seconds"), "180");
        assert_eq!(panel.input("maximum_tool_rounds"), "4");
        assert_eq!(panel.input("allowed_safety_tier"), "full_actuation");
        assert_eq!(
            panel
                .root
                .drop_down(&mut cx, ids!(robotics_agent_safety_tier))
                .selected_item(),
            2
        );
        let revised = match panel.save(&s).unwrap() {
            RoboticsIntent::SaveAgent(a) => a,
            _ => unreachable!(),
        };
        assert_eq!(revised.meta.reference.version, 2);
        assert_eq!(revised.parameters["timeout_sim_s"], 90);
        assert_eq!(revised.parameters["retained_custom_setting"], "unchanged");
        assert_eq!(
            s.resources.agents[&saved.meta.reference.key()].parameters,
            saved.parameters
        );
        let pick = panel
            .root
            .drop_down(&mut cx, ids!(robotics_agent_safety_tier));
        let actions =
            cx.capture_actions(|cx| cx.widget_action(pick.widget_uid(), DropDownAction::Select(0)));
        assert!(panel.assembly_handle_actions(&mut cx, &actions));
        assert_eq!(panel.input("allowed_safety_tier"), "observe");
        let reason = panel
            .assembly_job_reason(&s, JobOperation::TestAgent)
            .unwrap();
        assert!(
            reason.contains("Save a new version") || reason.contains("保存新版本"),
            "{reason}"
        );
        cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{errors:?}");
        });
    }
    #[test]
    fn agent_limits_reject_invalid_ranges_types_and_tiers_before_saving() {
        let (mut cx, mut panel, s) = setup(Section::Agent);
        panel.set_field(&mut cx, "id", "invalid-agent");
        panel.set_field(&mut cx, "name", "Invalid Agent");
        panel.set_field(&mut cx, "llm_model", "local-model");
        for (key, invalid) in [
            ("timeout_seconds", "0"),
            ("timeout_seconds", "3601"),
            ("timeout_seconds", "NaN"),
            ("maximum_tool_rounds", "0"),
            ("maximum_tool_rounds", "17"),
            ("maximum_tool_rounds", "1.5"),
            ("maximum_tool_rounds", "true"),
            ("allowed_safety_tier", "arbitrary-tier"),
        ] {
            panel.set_field(&mut cx, "timeout_seconds", 120);
            panel.set_field(&mut cx, "maximum_tool_rounds", 8);
            panel.set_field(&mut cx, "allowed_safety_tier", "safe_motion");
            panel.set_field(&mut cx, key, invalid);
            assert!(panel.save(&s).is_err(), "{key}={invalid}");
            assert!(panel
                .assembly_job_reason(&s, JobOperation::ValidateAgent)
                .is_some());
        }
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }
    #[test]
    fn task_presets_remain_reachable_in_more_without_duplicate_actions() {
        let (mut cx, mut panel, s) = setup(Section::Task);
        for lab in [Lab::Assembly, Lab::Training] {
            panel.lab = lab;
            panel.build(&mut cx, &s);
            assert!(!panel
                .root
                .widget(&cx, ids!(robotics_more_toggle))
                .is_empty());
            assert!(!panel.root.widget(&cx, ids!(robotics_more)).visible());
            assert!(!panel
                .root
                .widget(&cx, ids!(robotics_field_row_id))
                .is_empty());
            let group = panel.root.widget(&cx, ids!(robotics_task_examples));
            assert_eq!(group.borrow::<View>().unwrap().children.len(), 6);
            assert_eq!(
                panel
                    .actions
                    .iter()
                    .filter(|a| matches!(a.command, Command::Example(_)))
                    .count(),
                3
            );
            assert!(!panel
                .root
                .button(&mut cx, ids!(robotics_load_scene))
                .is_empty());
        }
        cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{errors:?}");
        });
    }
    #[test]
    fn viewport_load_scene_routes_exact_reference_and_refuses_missing_or_unadapted_scene() {
        use dorobot_studio_core::api::{
            mock::MockBackend, EvalState, HardwareState, LibraryState, PlaybackState, RecordState,
            Screen,
        };
        struct Recorder {
            inner: MockBackend,
            state: RoboticsSnapshot,
            intents: Vec<Intent>,
        }
        impl Backend for Recorder {
            fn robotics(&self) -> Option<&RoboticsSnapshot> {
                Some(&self.state)
            }
            fn screen(&self) -> Screen {
                self.inner.screen()
            }
            fn library(&self) -> &LibraryState {
                self.inner.library()
            }
            fn hardware(&self) -> &HardwareState {
                self.inner.hardware()
            }
            fn record(&self) -> &RecordState {
                self.inner.record()
            }
            fn playback(&self) -> &PlaybackState {
                self.inner.playback()
            }
            fn eval(&self) -> &EvalState {
                self.inner.eval()
            }
            fn dispatch(&mut self, intent: Intent) {
                self.intents.push(intent);
            }
        }
        let (mut cx, mut panel, mut s) = setup(Section::Models);
        s.loaded_skills.clear();
        for lab in [Lab::Training, Lab::Assembly] {
            panel.lab = lab;
            panel.build(&mut cx, &s);
            assert!(panel.job_reason(&s, JobOperation::LoadScene).is_none());
            // G34: segmented execution target buttons must mount in both Training and Assembly Models.
            for btn_id in [
                ids!(exec_target_btn_local) as &[LiveId],
                ids!(exec_target_btn_remote_sim),
                ids!(exec_target_btn_real_vla),
            ] {
                assert!(
                    !panel.root.widget(&cx, btn_id).is_empty(),
                    "missing exec target button {btn_id:?} in {lab:?} Models"
                );
            }
            let mut backend = Recorder {
                inner: MockBackend::new(),
                state: s.clone(),
                intents: vec![],
            };
            let button = panel.root.button(&mut cx, ids!(robotics_load_scene));
            let actions = cx.capture_actions(|cx| {
                cx.widget_action(
                    button.widget_uid(),
                    ButtonAction::Clicked(KeyModifiers::default()),
                )
            });
            assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
            assert!(
                matches!(backend.intents.as_slice(),[Intent::Robotics(RoboticsIntent::SubmitJob(request))] if request.operation==JobOperation::LoadScene&&request.scene==Some(reference("scene-a"))&&request.robot_id.as_deref()==Some("body-a"))
            );
            backend.intents.clear();
            backend
                .state
                .resources
                .scenes
                .get_mut("scene-a@1")
                .unwrap()
                .contract
                .robot_profile = "imported:fixture".into();
            assert!(panel
                .job_reason(&backend.state, JobOperation::LoadScene)
                .is_some());
            panel.handle_actions(&mut cx, &actions, &mut backend);
            assert!(backend.intents.is_empty());
            panel.selections.remove(&Kind::Scene);
            assert!(panel.job_reason(&s, JobOperation::LoadScene).is_some());
            panel.selections.insert(Kind::Scene, reference("scene-a"));
        }
        cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{errors:?}");
        });
    }

    #[test]
    fn sequential_scope_rejects_branches_retries_and_invalid_timeouts_but_keeps_navigation_stubs() {
        let steps = [step("skill-a")];
        assert!(sequence_valid(&steps, &sequential_parameters(30.)).is_ok());
        for config in [
            json!({"retry_limit":1}),
            json!({"branches":[]}),
            json!({"cancel_propagates":false}),
            json!({"timeout_sim_s":0}),
            json!({"bindings":[{}]}),
        ] {
            assert!(sequence_valid(&steps, &config).is_err());
        }
        let mut stub = step("skill-a");
        stub.simulation_stub = true;
        assert!(sequence_valid(&[stub], &sequential_parameters(30.)).is_ok());
    }

    #[test]
    fn sequence_editor_preserves_order_arguments_and_rejects_unapplied_edits() {
        let (mut cx, mut panel, s) = setup(Section::Orchestration);
        panel.set_field(&mut cx, "id", "ordered");
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Append(reference("skill-a")))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        panel.set_field(&mut cx, "assembly_arguments_0", "{\"offset\":1}");
        assert!(panel.save(&s).unwrap_err().contains("尚未应用"));
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Append(reference("skill-a")))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Move(1, -1))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        let steps: Vec<OrchestrationStep> = panel.parse("steps").unwrap();
        assert_eq!(steps[0].arguments, json!({}));
        assert_eq!(steps[1].arguments, json!({"offset":1}));
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Remove(0))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        panel.set_field(&mut cx, "sequence_timeout", "42");
        let RoboticsIntent::SaveOrchestration(document) = panel.save(&s).unwrap() else {
            panic!()
        };
        assert_eq!(document.steps.len(), 1);
        assert_eq!(document.steps[0].arguments, json!({"offset":1}));
        assert_eq!(document.parameters["timeout_sim_s"], 42.);
        assert_eq!(document.parameters["retry_limit"], 0);
        assert_eq!(
            panel.request(JobOperation::RunOrchestration).parameters,
            document.parameters
        );
        panel.set_field(&mut cx, "sequence_timeout", "NaN");
        assert!(panel.save(&s).is_err());
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn enable_load_and_catalog_selection_do_not_run_a_skill() {
        let (mut cx, mut panel, mut s) = setup(Section::Orchestration);
        s.loaded_skills.clear();
        assert!(panel
            .assembly_action(&mut cx, &s, AssemblyAction::Append(reference("skill-a")))
            .is_err());
        assert!(s.jobs.is_empty());
        assert!(s.resources.skill_is_enabled(&reference("skill-a")));
        assert!(panel
            .assembly_action(
                &mut cx,
                &fixture(),
                AssemblyAction::Append(reference("skill-b"))
            )
            .is_err());
    }

    #[test]
    fn navigation_stub_stays_explicit_and_can_be_replaced_by_the_same_skill() {
        let (mut cx, mut panel, mut s) = setup(Section::Orchestration);
        panel.set_field(&mut cx, "id", "logical-navigation");
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Append(reference("skill-a")))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::ToggleStub(0))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        s.loaded_skills.clear();
        s.resources.skill_activation.insert("skill-a".into(), false);
        panel.selections.remove(&Kind::Scene);
        panel.selections.remove(&Kind::Device);
        let RoboticsIntent::SaveOrchestration(document) = panel.save(&s).unwrap() else {
            panic!()
        };
        assert!(document.steps[0].simulation_stub);
        assert_eq!(document.steps[0].skill, reference("skill-a"));
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::ToggleStub(0))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        assert!(panel.save(&s).is_err());
        assert!(s.jobs.is_empty());
    }

    #[test]
    fn readiness_changes_keep_unapplied_argument_text_for_correction() {
        let (mut cx, mut panel, mut s) = setup(Section::Orchestration);
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Append(reference("skill-a")))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        panel.set_field(&mut cx, "assembly_arguments_0", "{broken draft");
        s.loaded_skills.clear();
        panel.assembly_sync(&mut cx, &s);
        assert_eq!(panel.input("assembly_arguments_0"), "{broken draft");
        assert!(panel
            .assembly_action(&mut cx, &s, AssemblyAction::Remove(0))
            .is_err());
        assert_eq!(
            panel
                .parse::<Vec<OrchestrationStep>>("steps")
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn unavailable_selected_agent_tools_can_be_removed_without_editing_protocol_json() {
        let (mut cx, mut panel, mut s) = setup(Section::Agent);
        panel.set_field(
            &mut cx,
            "tools",
            serde_json::to_string(&vec![reference("skill-a"), reference("missing")]).unwrap(),
        );
        s.loaded_skills.clear();
        panel.assembly_sync(&mut cx, &s);
        assert_eq!(
            panel
                .actions
                .iter()
                .filter(|action| matches!(
                    action.command,
                    Command::Assembly(AssemblyAction::RemoveAgentTool(_))
                ))
                .count(),
            2
        );
        panel
            .assembly_action(
                &mut cx,
                &s,
                AssemblyAction::RemoveAgentTool(reference("missing")),
            )
            .unwrap();
        panel
            .assembly_action(
                &mut cx,
                &s,
                AssemblyAction::RemoveAgentTool(reference("skill-a")),
            )
            .unwrap();
        assert!(panel.parse::<Vec<ResourceRef>>("tools").unwrap().is_empty());
        assert!(s.jobs.is_empty());
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn agent_choices_and_saved_configuration_keep_exact_scene_and_user_endpoint() {
        let (mut cx, panel, mut s) = setup(Section::Agent);
        assert!(rules_valid(&panel.json("rules").unwrap()));
        panel.set_field(&mut cx, "id", "agent-user");
        panel.set_field(&mut cx, "endpoint", "https://llm.example.invalid/v1");
        panel.set_field(&mut cx, "credential_env", "DOROBOT_VLM_USER_KEY");
        panel.set_field(
            &mut cx,
            "tools",
            serde_json::to_string(&vec![reference("skill-a")]).unwrap(),
        );
        let RoboticsIntent::SaveAgent(document) = panel.save(&s).unwrap() else {
            panic!()
        };
        assert_eq!(document.endpoint, "https://llm.example.invalid/v1");
        assert_eq!(document.parameters["api_key_env"], "DOROBOT_VLM_USER_KEY");
        panel.set_field(
            &mut cx,
            "tools",
            serde_json::to_string(&vec![reference("skill-b")]).unwrap(),
        );
        assert!(panel.save(&s).is_err());
        panel.set_field(
            &mut cx,
            "tools",
            serde_json::to_string(&vec![reference("skill-a")]).unwrap(),
        );
        s.resources.skill_activation.insert("skill-a".into(), false);
        assert!(panel.save(&s).is_err());
        let tasks = RoboticsPanel::assembly_records(
            Lab::Assembly,
            Section::Agent,
            &panel.selections,
            Kind::Task,
            &s,
            Kind::Task.records(&s),
        );
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].reference, reference("task-a"));
    }

    #[test]
    fn reports_never_promote_ack_exit_cancel_or_failure_to_measured_success() {
        let (_, panel, _) = setup(Section::Agent);
        let mut job = JobRecord {
            id: "job".into(),
            generation: 1,
            request: panel.request(JobOperation::TestAgent),
            phase: JobPhase::Running,
            progress: None,
            message: "accepted".into(),
            log_path: None,
            success: None,
            evidence: json!({}),
        };
        assert!(outcome(&job, true).contains("no completion"));
        job.phase = JobPhase::Completed;
        assert!(outcome(&job, true).contains("unassessed"));
        job.success = Some(false);
        assert_eq!(outcome(&job, true), "Measured task not met");
        job.phase = JobPhase::Cancelling;
        assert!(outcome(&job, true).contains("awaiting confirmation"));
        job.phase = JobPhase::Failed;
        job.success = Some(true);
        assert_eq!(outcome(&job, true), "Execution failed");
    }

    #[test]
    fn bilingual_and_both_themes_build_sequence_without_a_window_or_script_errors() {
        let (mut cx, mut panel, s) = setup(Section::Orchestration);
        for en in [false, true] {
            panel.en = en;
            for section in [Section::Skill, Section::Agent, Section::Orchestration] {
                panel.section = section;
                panel.build(&mut cx, &s);
                panel.assembly_sync(&mut cx, &s);
                panel.sync_tools(&mut cx, &s);
                for light in [true, false] {
                    style::apply_theme(&mut cx, &panel.root, light);
                }
                cx.with_vm(|vm| assert!(vm.take_errors().is_empty(), "{section:?}, en={en}"));
            }
        }
    }

    #[test]
    fn p2_2_schema_form_roundtrips_into_arguments_and_flags_dirty_draft() {
        let (mut cx, mut panel, mut s) = setup(Section::Orchestration);
        s.resources
            .skill_definitions
            .get_mut("definition-a@1")
            .unwrap()
            .call_schema = json!({
            "type": "object",
            "properties": {
                "side": {"type": "string", "title": "Hand", "enum": ["left", "right"], "default": "left"},
                "offset": {"type": "array", "title": "Offset", "minItems": 3, "maxItems": 3, "default": [0.0, 0.0, 0.02]},
                "gentle": {"type": "boolean", "title": "Gentle", "default": true},
                "speed": {"type": "number", "title": "Speed", "default": 0.5}
            }
        });
        let fields = parse_call_schema_fields(&s.resources.skill_definitions["definition-a@1"].call_schema);
        assert!(fields.iter().any(|f| f.key == "side" && matches!(&f.kind, CallSchemaFieldKind::Enum(v) if v.len() == 2)));
        assert!(fields.iter().any(|f| f.key == "offset" && f.kind == CallSchemaFieldKind::Vec3Number));
        assert!(fields.iter().any(|f| f.key == "gentle" && f.kind == CallSchemaFieldKind::Bool));
        assert!(fields.iter().any(|f| f.key == "speed" && f.kind == CallSchemaFieldKind::Number));

        panel.assembly_action(&mut cx, &s, AssemblyAction::Append(reference("skill-a"))).unwrap();
        panel.assembly_sync(&mut cx, &s);
        // Raw JSON stays mounted in self.fields and default-collapsed.
        assert!(panel.fields.contains_key("assembly_arguments_0"));
        assert!(!panel.assembly_visual.raw_open.get(&0).copied().unwrap_or(false));
        assert!(panel.assembly_has_dirty_drafts().is_empty());

        // Simulate visual enum edit -> updates assembly_arguments_0 and flags dirty draft.
        let (enum_uid, enum_opt) = panel
            .assembly_visual
            .visual_controls
            .iter()
            .find_map(|b| match b {
                VisualFieldBinding::Enum { key, widget, options, .. } if key == "side" => {
                    Some((widget.widget_uid(), options[1].clone()))
                }
                _ => None,
            })
            .unwrap();
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(enum_uid, DropDownAction::Select(1));
        });
        assert!(panel.assembly_handle_actions(&mut cx, &actions));
        let updated: Value = serde_json::from_str(&panel.fields["assembly_arguments_0"].text()).unwrap();
        assert_eq!(updated["side"], json!(enum_opt));
        assert_eq!(panel.assembly_has_dirty_drafts(), vec![1]);
        let banner_txt = panel.assembly_visual.dirty_banner.as_ref().unwrap().text();
        assert!(banner_txt.contains("#1"), "unexpected dirty banner: {banner_txt}");
    }

    #[test]
    fn red_green_g57_assembly_project_list_workspace_and_gate_c_llm_probe() {
        use dorobot_studio_core::api::{
            mock::MockBackend, EvalState, HardwareState, LibraryState, PlaybackState, RecordState,
            Screen,
        };
        use std::io::{Read, Write};
        use std::net::TcpListener;

        struct Rec {
            inner: MockBackend,
            state: RoboticsSnapshot,
            intents: Vec<Intent>,
        }
        impl Backend for Rec {
            fn robotics(&self) -> Option<&RoboticsSnapshot> {
                Some(&self.state)
            }
            fn screen(&self) -> Screen {
                self.inner.screen()
            }
            fn library(&self) -> &LibraryState {
                self.inner.library()
            }
            fn hardware(&self) -> &HardwareState {
                self.inner.hardware()
            }
            fn record(&self) -> &RecordState {
                self.inner.record()
            }
            fn playback(&self) -> &PlaybackState {
                self.inner.playback()
            }
            fn eval(&self) -> &EvalState {
                self.inner.eval()
            }
            fn dispatch(&mut self, intent: Intent) {
                self.intents.push(intent);
            }
        }

        // 1. Seed v2 from a clean cold start gives 2 sample assembly projects.
        let mut s = RoboticsSnapshot::default();
        s.worker_available = true;
        dorobot_studio_core::api::robotics::migrate_and_seed_v2(
            &mut s.resources,
            std::path::Path::new("relative-no-fs"),
        );
        assert!(s
            .resources
            .assembly_projects
            .contains_key("g1-wholebody-warehouse-octos@1"));
        assert!(s
            .resources
            .assembly_projects
            .contains_key("g1-tabletop-pick-inspect@1"));

        // 2. Default Lab::Assembly + Section::Device mounts full-width Master List.
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            vm.capture_errors();
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            RoboticsPanel::create(vm, Lab::Assembly)
        });
        panel.section = Section::Device;
        panel.build(&mut cx, &s);
        panel.assembly_sync(&mut cx, &s);
        assert!(panel.is_master_list_mode());
        assert_eq!(panel.assembly_visual.proj_open_btns.len(), 2);

        // 3. Open seeded warehouse project workspace.
        let open_btn = panel
            .assembly_visual
            .proj_open_btns
            .iter()
            .find(|(_, r)| r.id == "g1-wholebody-warehouse-octos")
            .unwrap()
            .0
            .clone();
        let mut rec = Rec {
            inner: MockBackend::new(),
            state: s.clone(),
            intents: vec![],
        };
        let open_acts = cx.capture_actions(|cx| {
            cx.widget_action(
                open_btn.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        assert!(panel.handle_assembly_project_actions(&mut cx, &open_acts, &mut rec, &s));
        panel.assembly_sync(&mut cx, &s);
        assert!(matches!(
            panel.assembly_visual.project_view_mode,
            AssemblyViewMode::ProjectWorkspace { ref project } if project.id == "g1-wholebody-warehouse-octos"
        ));

        // 4. Gate C blocks non-loopback HTTP & unauthorized env names.
        assert!(probe_openai_compatible_models("http://192.168.1.50:11434/v1", None).is_err());
        assert!(
            probe_openai_compatible_models("http://127.0.0.1:11434/v1", Some("OPENAI_API_KEY"))
                .is_err()
        );

        // 5. Loopback mock OpenAI /v1/models endpoint succeeds cleanly.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let body = r#"{"data":[{"id":"qwen2.5:3b-instruct"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        });
        let ok_msg =
            probe_openai_compatible_models(&format!("http://127.0.0.1:{}/v1", addr.port()), None)
                .unwrap();
        handle.join().unwrap();
        assert!(ok_msg.contains("qwen2.5:3b-instruct"), "{ok_msg}");

        // 6a. Unvalidated Run starts sequential activation queue (SaveAssemblyProject + LoadScene first).
        let run_btn = panel.assembly_visual.ws_btn_run_nl.clone().unwrap();
        let run_acts = cx.capture_actions(|cx| {
            cx.widget_action(
                run_btn.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        rec.intents.clear();
        assert!(panel.handle_assembly_project_actions(&mut cx, &run_acts, &mut rec, &s));
        assert!(rec
            .intents
            .iter()
            .any(|i| matches!(i, Intent::Robotics(RoboticsIntent::SaveAssemblyProject(_)))));
        let submit_ops: Vec<_> = rec
            .intents
            .iter()
            .filter_map(|i| match i {
                Intent::Robotics(RoboticsIntent::SubmitJob(req)) => Some(req.operation),
                _ => None,
            })
            .collect();
        assert_eq!(submit_ops, vec![JobOperation::LoadScene]);

        // 6b. Once scene + all skills are loaded and a matching ValidationReceipt is present, Run dispatches TestAgent directly.
        let proj = panel.assembly_visual.editing_project.clone().unwrap();
        s.loaded_scene = Some(proj.scene.clone());
        for bind in &proj.skill_slots {
            s.loaded_skills.insert(
                bind.skill.key(),
                LoadedSkill {
                    skill: bind.skill.clone(),
                    model: bind.model.clone(),
                    generation: 1,
                    job_id: "j-skill".into(),
                },
            );
        }
        let backing_agent = RoboticsPanel::ws_backing_agent_ref(&proj);
        let ctx = validation_context(&s.resources, ValidationKind::Agent, &backing_agent).unwrap();
        s.validations.insert(
            "val-g57-ok".into(),
            ValidationReceipt {
                id: "val-g57-ok".into(),
                kind: ValidationKind::Agent,
                subject: backing_agent,
                subject_fingerprint: ctx.fingerprint,
                valid: true,
                message: "validated".into(),
                issues: vec![],
            },
        );
        panel.assembly_visual.ws_activation_queue.clear();
        panel.assembly_visual.ws_activation_in_flight_op = None;
        rec.intents.clear();
        assert!(panel.handle_assembly_project_actions(&mut cx, &run_acts, &mut rec, &s));
        assert!(rec.intents.iter().any(|i| matches!(
            i,
            Intent::Robotics(RoboticsIntent::SubmitJob(req))
                if req.operation == JobOperation::TestAgent
                    && req.parameters.get("validation_id").and_then(Value::as_str) == Some("val-g57-ok")
        )));

        cx.with_vm(|vm| {
            let errs = vm.take_errors();
            assert!(errs.is_empty(), "{errs:?}");
        });
    }

    #[test]
    fn red_green_g59_sequential_activation_queue_advances_and_surfaces_failures() {
        use dorobot_studio_core::api::{
            mock::MockBackend, EvalState, HardwareState, LibraryState, PlaybackState, RecordState,
            Screen,
        };
        struct Rec {
            inner: MockBackend,
            intents: Vec<Intent>,
        }
        impl Backend for Rec {
            fn screen(&self) -> Screen { self.inner.screen() }
            fn library(&self) -> &LibraryState { self.inner.library() }
            fn hardware(&self) -> &HardwareState { self.inner.hardware() }
            fn record(&self) -> &RecordState { self.inner.record() }
            fn playback(&self) -> &PlaybackState { self.inner.playback() }
            fn eval(&self) -> &EvalState { self.inner.eval() }
            fn dispatch(&mut self, intent: Intent) { self.intents.push(intent); }
        }

        let mut s = RoboticsSnapshot::default();
        s.worker_available = true;
        dorobot_studio_core::api::robotics::migrate_and_seed_v2(
            &mut s.resources,
            std::path::Path::new("relative-no-fs"),
        );
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            vm.capture_errors();
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            RoboticsPanel::create(vm, Lab::Assembly)
        });
        panel.section = Section::Device;
        panel.build(&mut cx, &s);
        panel.assembly_sync(&mut cx, &s);
        let open_btn = panel
            .assembly_visual
            .proj_open_btns
            .iter()
            .find(|(_, r)| r.id == "g1-wholebody-warehouse-octos")
            .unwrap()
            .0
            .clone();
        let mut rec = Rec { inner: MockBackend::new(), intents: vec![] };
        let open_acts = cx.capture_actions(|cx| {
            cx.widget_action(open_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(panel.handle_assembly_project_actions(&mut cx, &open_acts, &mut rec, &s));
        panel.assembly_sync(&mut cx, &s);

        // 1. Clicking Activate dispatches strictly 1 job (LoadScene) instead of 5 concurrent jobs.
        let act_btn = panel.assembly_visual.ws_btn_activate_skills.clone().unwrap();
        let act_acts = cx.capture_actions(|cx| {
            cx.widget_action(act_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
        });
        rec.intents.clear();
        assert!(panel.handle_assembly_project_actions(&mut cx, &act_acts, &mut rec, &s));
        let submits: Vec<_> = rec
            .intents
            .iter()
            .filter_map(|i| match i {
                Intent::Robotics(RoboticsIntent::SubmitJob(req)) => Some(req.operation),
                _ => None,
            })
            .collect();
        assert_eq!(submits, vec![JobOperation::LoadScene]);

        // 2. Completing LoadScene advances queue to LoadSkill (pushed via DrainTaskIntents).
        let proj = panel.assembly_visual.editing_project.clone().unwrap();
        s.revision += 1;
        s.loaded_scene = Some(proj.scene.clone());
        s.jobs.insert(
            "j1".into(),
            JobRecord {
                id: "j1".into(),
                generation: 1,
                request: JobRequest {
                    operation: JobOperation::LoadScene,
                    task: None,
                    scene: Some(proj.scene.clone()),
                    model: None,
                    dataset: None,
                    skill: None,
                    orchestration: None,
                    robot_id: Some("g1-dex1-sim-device".into()),
                    parameters: json!({}),
                    agent: None,
                },
                phase: JobPhase::Completed,
                progress: None,
                message: "Scene prepared".into(),
                log_path: None,
                success: Some(true),
                evidence: json!({}),
            },
        );
        panel.task_ui.pending_backend_intents.clear();
        panel.pump_assembly_activation_queue(&mut cx, &s);
        let next_ops: Vec<_> = panel
            .task_ui
            .pending_backend_intents
            .iter()
            .filter_map(|i| match i {
                Intent::Robotics(RoboticsIntent::SubmitJob(req)) => Some(req.operation),
                _ => None,
            })
            .collect();
        assert_eq!(next_ops, vec![JobOperation::LoadSkill]);

        // 3. Failing LoadSkill aborts queue and surfaces error in ws_banner_msg & ws_trace_lbl.
        s.revision += 1;
        s.jobs.insert(
            "j2".into(),
            JobRecord {
                id: "j2".into(),
                generation: 2,
                request: JobRequest {
                    operation: JobOperation::LoadSkill,
                    task: None,
                    scene: Some(proj.scene.clone()),
                    model: None,
                    dataset: None,
                    skill: Some(proj.skill_slots[0].skill.clone()),
                    orchestration: None,
                    robot_id: Some("g1-dex1-sim-device".into()),
                    parameters: json!({}),
                    agent: None,
                },
                phase: JobPhase::Failed,
                progress: None,
                message: "skill load boom".into(),
                log_path: None,
                success: Some(false),
                evidence: json!({}),
            },
        );
        panel.pump_assembly_activation_queue(&mut cx, &s);
        assert!(panel.assembly_visual.ws_banner_error);
        assert!(panel.assembly_visual.ws_banner_msg.contains("skill load boom"));
        assert!(panel.assembly_visual.ws_activation_in_flight_op.is_none());
        assert!(panel.assembly_visual.ws_activation_queue.is_empty());
        panel.assembly_sync(&mut cx, &s);
        let trace_txt = panel.assembly_visual.ws_trace_lbl.as_ref().unwrap().text();
        assert!(trace_txt.contains("skill load boom"), "got: {trace_txt}");

        // 4. SubmitJob rejection on empty status change also surfaces clearly.
        panel.assembly_visual.ws_activation_in_flight_op = Some(JobOperation::LoadScene);
        panel.assembly_visual.ws_activation_waiting_gen = 99;
        panel.assembly_visual.ws_activation_last_status_rev = s.revision;
        s.revision += 1;
        s.status = "Robot controller is owned by robotics-99".into();
        panel.pump_assembly_activation_queue(&mut cx, &s);
        assert!(panel.assembly_visual.ws_banner_error);
        assert!(panel.assembly_visual.ws_banner_msg.contains("owned by robotics-99"));
        assert!(panel.assembly_visual.ws_activation_in_flight_op.is_none());
    }

    #[test]
    fn red_green_r12_assembly_slot_dropdown_updates_after_skill_loaded() {
        let mut s = RoboticsSnapshot::default();
        s.worker_available = true;
        dorobot_studio_core::api::robotics::migrate_and_seed_v2(
            &mut s.resources,
            std::path::Path::new("relative-no-fs"),
        );
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            vm.capture_errors();
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            RoboticsPanel::create(vm, Lab::Assembly)
        });
        panel.section = Section::Device;
        panel.build(&mut cx, &s);
        panel.assembly_sync(&mut cx, &s);
        let open_btn = panel
            .assembly_visual
            .proj_open_btns
            .iter()
            .find(|(_, r)| r.id == "g1-wholebody-warehouse-octos")
            .unwrap()
            .0
            .clone();
        let mut backend = dorobot_studio_core::api::mock::MockBackend::new();
        let open_acts = cx.capture_actions(|cx| {
            cx.widget_action(open_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(panel.handle_assembly_project_actions(&mut cx, &open_acts, &mut backend, &s));
        panel.assembly_sync(&mut cx, &s);

        let before = panel.assembly_visual.ws_slot_picks[0]
            .as_ref()
            .unwrap()
            .as_drop_down()
            .selected_label();
        assert!(before.contains("未加载"), "expected unloaded before load, got: {before}");

        // Edit prompt to verify slot refresh does NOT clobber unsaved text edits.
        if let Some(inp) = &panel.assembly_visual.ws_prompt_input {
            inp.set_text(&mut cx, "KEEP MY UNSAVED PROMPT");
        }
        let proj = panel.assembly_visual.editing_project.clone().unwrap();
        let sk_ref = proj.skill_slots[0].skill.clone();
        s.loaded_skills.insert(
            sk_ref.key(),
            dorobot_studio_core::api::robotics::LoadedSkill {
                skill: sk_ref.clone(),
                generation: 1,
                job_id: "job-r12".into(),
                model: None,
            },
        );
        panel.assembly_sync(&mut cx, &s);

        let after = panel.assembly_visual.ws_slot_picks[0]
            .as_ref()
            .unwrap()
            .as_drop_down()
            .selected_label();
        assert!(after.contains("已加载"), "expected loaded badge after load, got: {after}");
        assert_eq!(
            panel.assembly_visual.ws_prompt_input.as_ref().unwrap().text(),
            "KEEP MY UNSAVED PROMPT",
            "slot badge refresh must not clobber unsaved prompt input"
        );
    }

    #[test]
    fn red_green_pr142_fu_assembly_nl_blocked_when_arp_estopped_even_without_host_latch() {
        let _estop_guard = crate::HostEstopTestGuard::acquire();
        let mut s = RoboticsSnapshot::default();
        s.worker_available = true;
        dorobot_studio_core::api::robotics::migrate_and_seed_v2(
            &mut s.resources,
            std::path::Path::new("relative-no-fs"),
        );
        let mock_rt = std::sync::Arc::new(std::sync::Mutex::new(
            crate::plugin_runtime::MockPluginRuntime::default(),
        ));
        mock_rt.lock().unwrap().unified.arp_state =
            dorobot_studio_core::arp_backend::ArpState::Estopped;
        let shared = crate::plugin_runtime::PluginRuntimeHandle::mock(mock_rt);
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            vm.capture_errors();
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            RoboticsPanel::create(vm, Lab::Assembly)
        });
        panel.set_runtime(shared);
        panel.section = Section::Device;
        panel.build(&mut cx, &s);
        panel.assembly_sync(&mut cx, &s);
        let open_btn = panel
            .assembly_visual
            .proj_open_btns
            .iter()
            .find(|(_, r)| r.id == "g1-wholebody-warehouse-octos")
            .unwrap()
            .0
            .clone();
        let mut backend = dorobot_studio_core::api::mock::MockBackend::new();
        let open_acts = cx.capture_actions(|cx| {
            cx.widget_action(open_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(panel.handle_assembly_project_actions(&mut cx, &open_acts, &mut backend, &s));
        panel.assembly_sync(&mut cx, &s);

        assert!(!dorobot_studio_core::whole_body::is_host_estop_latched());
        let run_btn = panel.assembly_visual.ws_btn_run_nl.as_ref().unwrap().clone();
        let run_acts = cx.capture_actions(|cx| {
            cx.widget_action(run_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(panel.handle_assembly_project_actions(&mut cx, &run_acts, &mut backend, &s));
        assert!(panel.assembly_visual.ws_banner_error);
        assert!(
            panel.assembly_visual.ws_banner_msg.contains("E_ESTOP_LATCHED"),
            "expected E_ESTOP_LATCHED banner, got: {}",
            panel.assembly_visual.ws_banner_msg
        );

        // Also verify mid-activation DSIM-only E-STOP aborts auto-run TestAgent without host latch.
        let mock_rt2 = std::sync::Arc::new(std::sync::Mutex::new(
            crate::plugin_runtime::MockPluginRuntime::default(),
        ));
        panel.set_runtime(crate::plugin_runtime::PluginRuntimeHandle::mock(mock_rt2.clone()));
        panel.assembly_visual.ws_activation_in_flight_op = Some(JobOperation::ValidateAgent);
        panel.assembly_visual.ws_auto_run_nl_after_activation = true;
        panel.assembly_visual.ws_activation_project_key =
            panel.assembly_visual.editing_project_key.clone();
        panel.task_ui.pending_backend_intents.clear();
        mock_rt2.lock().unwrap().unified.dsim_phase = "estopped".into();
        panel.pump_assembly_activation_queue(&mut cx, &s);
        assert!(panel.assembly_visual.ws_activation_in_flight_op.is_none());
        assert!(!panel.assembly_visual.ws_auto_run_nl_after_activation);
        assert!(panel.task_ui.pending_backend_intents.is_empty());
        assert!(panel.assembly_visual.ws_banner_error);
        assert!(panel.assembly_visual.ws_banner_msg.contains("E_ESTOP_LATCHED"));
    }
}

fn measured_rules() -> Value {
    json!({"all":[{"source":"task_observation","path":"assessment.success","operator":"eq","value":true}]})
}

fn sequential_parameters(timeout: f64) -> Value {
    json!({"bindings":[],"retry_limit":0,"timeout_sim_s":timeout,"cancel_propagates":true})
}

fn rules_valid(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.len() == 1 {
        for name in ["all", "any"] {
            if let Some(children) = value.get(name).and_then(Value::as_array) {
                return !children.is_empty() && children.iter().all(rules_valid);
            }
        }
    }
    object.len() == 4
        && value["source"] == "task_observation"
        && value["path"] == "assessment.success"
        && value["operator"] == "eq"
        && value["value"] == true
}

/// Exact resource references matter even for two bodies with identical contracts.
fn skill_in_scene(
    s: &RoboticsSnapshot,
    skill: &SkillInstance,
    scene: &ResourceRef,
    device: &ResourceRef,
) -> bool {
    let Some(scene_definition) = s.resources.scenes.get(&scene.key()) else {
        return false;
    };
    let Some(body) = s.resources.devices.get(&device.key()) else {
        return false;
    };
    let Some(definition) = s.resources.skill_definitions.get(&skill.definition.key()) else {
        return false;
    };
    let Some(task) = s.resources.tasks.get(&definition.task.key()) else {
        return false;
    };
    scene_definition.principal_device == *device
        && skill.device == *device
        && task.scene == *scene
        && [&body.contract, &task.contract, &definition.contract]
            .iter()
            .all(|contract| {
                scene_definition
                    .contract
                    .incompatibilities(contract)
                    .is_empty()
            })
        && skill.model.as_ref().is_none_or(|reference| {
            s.resources
                .models
                .get(&reference.key())
                .is_some_and(|model| {
                    scene_definition
                        .contract
                        .incompatibilities(&model.contract)
                        .is_empty()
                })
        })
}

fn sequence_valid(steps: &[OrchestrationStep], parameters: &Value) -> Result<(), &'static str> {
    if steps.is_empty() {
        return Err("请至少添加一个能力步骤。 / Add at least one skill step.");
    }
    if steps.iter().any(|step| !step.arguments.is_object()) {
        return Err("顺序步骤参数须为对象。 / Sequential step arguments must be objects.");
    }
    let Some(object) = parameters.as_object() else {
        return Err("编排配置必须为对象。 / Sequence settings must be an object.");
    };
    if object.keys().any(|key| {
        ![
            "bindings",
            "retry_limit",
            "timeout_sim_s",
            "cancel_propagates",
        ]
        .contains(&key.as_str())
    }) || parameters.get("retry_limit").is_some_and(|v| v != 0)
        || parameters
            .get("cancel_propagates")
            .is_some_and(|v| v != true)
        || parameters
            .get("bindings")
            .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
    {
        return Err("当前仅支持顺序执行、失败停止和取消；不支持分支、连线或重试。 / Only sequential execution, stop on failure and cancellation are supported.");
    }
    let timeout = parameters
        .get("timeout_sim_s")
        .and_then(Value::as_f64)
        .unwrap_or(30.);
    if !timeout.is_finite() || !(0. < timeout && timeout <= 3600.) {
        return Err(
            "模拟超时须大于 0 且不超过 3600 秒。 / Simulation timeout must be in (0, 3600].",
        );
    }
    Ok(())
}

fn move_step(steps: &mut [OrchestrationStep], index: usize, delta: i32) -> bool {
    let target = index as i64 + delta as i64;
    if index >= steps.len() || target < 0 || target >= steps.len() as i64 {
        return false;
    }
    steps.swap(index, target as usize);
    true
}

pub(super) fn outcome(job: &JobRecord, en: bool) -> &'static str {
    match job.phase {
        JobPhase::Failed | JobPhase::Unavailable => {
            if en {
                "Execution failed"
            } else {
                "执行失败"
            }
        }
        JobPhase::Cancelled => {
            if en {
                "Cancelled"
            } else {
                "已取消"
            }
        }
        JobPhase::Cancelling => {
            if en {
                "Cancellation requested; awaiting confirmation"
            } else {
                "已请求取消，等待确认"
            }
        }
        JobPhase::Completed => match job.success {
            Some(true) => {
                if en {
                    "Measured success"
                } else {
                    "实测成功"
                }
            }
            Some(false) => {
                if en {
                    "Measured task not met"
                } else {
                    "实测未达标"
                }
            }
            None => {
                if en {
                    "Finished; business outcome unassessed"
                } else {
                    "作业结束，业务结果未评估"
                }
            }
        },
        _ => {
            if en {
                "Accepted / executing; no completion yet"
            } else {
                "已受理 / 执行中，尚未完成"
            }
        }
    }
}

impl RoboticsPanel {
    fn agent_tier_labels(&self) -> Vec<String> {
        [
            self.tr("仅观察", "Observe only"),
            self.tr("安全动作", "Safe motion"),
            self.tr("完整动作（含抓取）", "Full actuation (including grasp)"),
            self.tr("紧急覆盖", "Emergency override"),
        ]
        .into_iter()
        .map(String::from)
        .collect()
    }
    fn sync_agent_tier(&self, cx: &mut Cx) {
        let pick = self.root.drop_down(cx, ids!(robotics_agent_safety_tier));
        if pick.is_empty() {
            return;
        }
        let mut labels = self.agent_tier_labels();
        let value = self.input("allowed_safety_tier");
        let index = AGENT_TIERS
            .iter()
            .position(|v| *v == value)
            .unwrap_or_else(|| {
                labels.push(
                    self.tr(
                        "无效保存值，请重新选择",
                        "Invalid saved value; choose a tier",
                    )
                    .into(),
                );
                4
            });
        pick.set_labels(cx, labels);
        pick.set_selected_item(cx, index);
    }
    fn assembly_agent_limits(&self) -> Result<Value, String> {
        let timeout = self.input("timeout_seconds").parse::<f64>().map_err(|_| {
            self.tr(
                "Agent墙钟超时须为数值。",
                "Agent wall timeout must be numeric.",
            )
            .to_string()
        })?;
        let rounds = self
            .input("maximum_tool_rounds")
            .parse::<u64>()
            .map_err(|_| {
                self.tr(
                    "工具轮数须为1–16的整数。",
                    "Maximum tool rounds must be an integer in 1–16.",
                )
                .to_string()
            })?;
        agent_limits(timeout, rounds, &self.input("allowed_safety_tier")).map_err(|message| {
            message
                .split_once(" / ")
                .map(|(en, zh)| self.tr(zh, en).to_string())
                .unwrap_or(message)
        })
    }
    pub(super) fn assembly_agent_parameters(
        &self,
        s: &RoboticsSnapshot,
        base: Value,
    ) -> Result<Value, String> {
        if self.lab != Lab::Assembly {
            return Ok(base);
        }
        let limits = self.assembly_agent_limits()?;
        let mut parameters = self
            .selected(Kind::Agent)
            .and_then(|r| s.resources.agents.get(&r.key()))
            .and_then(|a| a.parameters.as_object())
            .cloned()
            .unwrap_or_default();
        parameters.extend(
            base.as_object()
                .ok_or("Agent parameters must be an object")?
                .clone(),
        );
        parameters.extend(limits.as_object().unwrap().clone());
        parameters.insert(
            "enable_readonly_sensors".into(),
            json!(self.assembly_enable_readonly_sensors),
        );
        Ok(Value::Object(parameters))
    }
    fn write_step_arg_field(
        &self,
        cx: &mut Cx,
        step_index: usize,
        key: &str,
        value: Value,
    ) {
        let field_key = format!("assembly_arguments_{step_index}");
        let mut obj = self
            .fields
            .get(&field_key)
            .and_then(|w| serde_json::from_str::<Value>(&w.text()).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        if let Some(map) = obj.as_object_mut() {
            map.insert(key.to_string(), value);
        }
        if let Some(w) = self.fields.get(&field_key) {
            w.set_text(
                cx,
                &serde_json::to_string_pretty(&obj).unwrap_or_else(|_| "{}".into()),
            );
        }
    }

    pub(super) fn assembly_has_dirty_drafts(&self) -> Vec<usize> {
        if self.lab != Lab::Assembly || self.section != Section::Orchestration {
            return Vec::new();
        }
        let steps: Vec<OrchestrationStep> = self.parse("steps").unwrap_or_default();
        let mut dirty = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            if let Some(editor) = self.fields.get(&format!("assembly_arguments_{index}")) {
                let is_dirty = match serde_json::from_str::<Value>(&editor.text()) {
                    Ok(edited) => edited != step.arguments,
                    Err(_) => true,
                };
                if is_dirty {
                    dirty.push(index + 1);
                }
            }
        }
        dirty
    }

    pub(super) fn sync_assembly_dirty_banner(&self, cx: &mut Cx) {
        let Some(lbl) = &self.assembly_visual.dirty_banner else {
            return;
        };
        let dirty = self.assembly_has_dirty_drafts();
        if dirty.is_empty() {
            lbl.set_text(cx, "");
            lbl.set_visible(cx, false);
        } else {
            let nums = dirty
                .iter()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join(", ");
            let msg = if self.en {
                format!("⚠ Step {nums} draft arguments not applied — click Apply before save/run")
            } else {
                format!("⚠ 步骤 {nums} 参数草稿未应用 — 保存或执行前请先点击「应用步骤参数」")
            };
            lbl.set_text(cx, &msg);
            lbl.set_visible(cx, true);
        }
    }

    pub(super) fn assembly_handle_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        if self.lab == Lab::Assembly {
            if let Some(env_idx) = self
                .root
                .drop_down(cx, ids!(robotics_assembly_env_pick))
                .selected(actions)
            {
                self.assembly_env_mode = if env_idx == 1 {
                    crate::closed_loop::EnvironmentMode::Real
                } else {
                    crate::closed_loop::EnvironmentMode::Sim
                };
                return true;
            }
        }
        if self.lab == Lab::Assembly && self.section == Section::Agent {
            if let Some(index) = self
                .root
                .drop_down(cx, ids!(robotics_agent_provider_pick))
                .selected(actions)
            {
                if let Some(provider) = AGENT_PROVIDERS.get(index) {
                    self.set_field(cx, "provider", provider);
                }
                return true;
            }
            if let Some(checked) = self
                .root
                .check_box(cx, ids!(robotics_agent_readonly_sensors_chk))
                .changed(actions)
            {
                self.assembly_enable_readonly_sensors = checked;
                return true;
            }
            let toggles: Vec<(ResourceRef, WidgetRef)> =
                self.assembly_visual.agent_skill_slot_toggles.clone();
            for (skill_ref, chk) in toggles {
                if let Some(checked) = chk.as_check_box().changed(actions) {
                    let mut selected: Vec<ResourceRef> = self.parse("tools").unwrap_or_default();
                    if checked {
                        if !selected.iter().any(|r| r == &skill_ref) {
                            selected.push(skill_ref);
                        }
                    } else {
                        selected.retain(|r| r != &skill_ref);
                    }
                    self.set_field(
                        cx,
                        "tools",
                        serde_json::to_string(&selected).unwrap_or_else(|_| "[]".into()),
                    );
                    return true;
                }
            }
            if let Some(index) = self
                .root
                .drop_down(cx, ids!(robotics_agent_safety_tier))
                .selected(actions)
            {
                if let Some(tier) = AGENT_TIERS.get(index) {
                    self.set_field(cx, "allowed_safety_tier", tier);
                    self.notice=self.tr("动作授权草稿已修改；保存新版本后再校验执行。","Action authorization draft changed. Save a new version before validation and execution.").into();
                }
                return true;
            }
        }
        if self.lab == Lab::Assembly && self.section == Section::Orchestration {
            let toggles: Vec<(usize, WidgetRef, WidgetRef)> =
                self.assembly_visual.raw_toggles.clone();
            for (step_idx, toggle, body) in toggles {
                if toggle.as_button().clicked(actions) {
                    let next = !self
                        .assembly_visual
                        .raw_open
                        .get(&step_idx)
                        .copied()
                        .unwrap_or(false);
                    self.assembly_visual.raw_open.insert(step_idx, next);
                    body.set_visible(cx, next);
                    toggle.set_text(
                        cx,
                        if next {
                            self.tr("▾ 收起原始 JSON", "▾ Hide Raw JSON")
                        } else {
                            self.tr("▸ 查看/编辑原始 JSON", "▸ View / Edit Raw JSON")
                        },
                    );
                    return true;
                }
            }
            for i in 0..self.assembly_visual.visual_controls.len() {
                match &self.assembly_visual.visual_controls[i] {
                    VisualFieldBinding::Enum {
                        step_index,
                        key,
                        options,
                        widget,
                    } => {
                        if let Some(sel) = widget.as_drop_down().selected(actions) {
                            if let Some(opt) = options.get(sel).cloned() {
                                let (si, k) = (*step_index, key.clone());
                                self.write_step_arg_field(cx, si, &k, json!(opt));
                                self.sync_assembly_dirty_banner(cx);
                                return true;
                            }
                        }
                    }
                    VisualFieldBinding::Bool {
                        step_index,
                        key,
                        widget,
                    } => {
                        if let Some(val) = widget.as_check_box().changed(actions) {
                            let (si, k) = (*step_index, key.clone());
                            self.write_step_arg_field(cx, si, &k, json!(val));
                            self.sync_assembly_dirty_banner(cx);
                            return true;
                        }
                    }
                    VisualFieldBinding::Number {
                        step_index,
                        key,
                        widget,
                    } => {
                        let changed = widget.as_text_input().changed(actions);
                        let returned = widget
                            .as_text_input()
                            .returned(actions)
                            .map(|(t, _)| t);
                        if let Some(txt) = changed.or(returned) {
                            let (si, k) = (*step_index, key.clone());
                            let val = txt
                                .trim()
                                .parse::<f64>()
                                .ok()
                                .filter(|f| f.is_finite())
                                .map(|f| json!(f))
                                .unwrap_or_else(|| json!(txt));
                            self.write_step_arg_field(cx, si, &k, val);
                            self.sync_assembly_dirty_banner(cx);
                            return true;
                        }
                    }
                    VisualFieldBinding::Text {
                        step_index,
                        key,
                        widget,
                    } => {
                        let changed = widget.as_text_input().changed(actions);
                        let returned = widget
                            .as_text_input()
                            .returned(actions)
                            .map(|(t, _)| t);
                        if let Some(txt) = changed.or(returned) {
                            let (si, k) = (*step_index, key.clone());
                            self.write_step_arg_field(cx, si, &k, json!(txt));
                            self.sync_assembly_dirty_banner(cx);
                            return true;
                        }
                    }
                    VisualFieldBinding::Vec3 {
                        step_index,
                        key,
                        widgets,
                    } => {
                        let hit = widgets.iter().any(|w| {
                            w.as_text_input().changed(actions).is_some()
                                || w.as_text_input().returned(actions).is_some()
                        });
                        if hit {
                            let (si, k) = (*step_index, key.clone());
                            let vals: Vec<Value> = widgets
                                .iter()
                                .map(|w| {
                                    let t = w.text();
                                    t.trim()
                                        .parse::<f64>()
                                        .ok()
                                        .filter(|f| f.is_finite())
                                        .map(|f| json!(f))
                                        .unwrap_or_else(|| json!(t))
                                })
                                .collect();
                            self.write_step_arg_field(cx, si, &k, Value::Array(vals));
                            self.sync_assembly_dirty_banner(cx);
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
    fn assembly_label(cx: &mut Cx, parent: &WidgetRef, id: &str, text: &str, caption: bool) {
        let widget = cx.with_vm(|vm| {
            let value = if caption {
                script_eval!(vm, {use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Caption{width:Fill max_lines:12}})
            } else {
                script_eval!(vm, {use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Body{width:Fill max_lines:12}})
            };
            WidgetRef::script_from_value(vm, value)
        });
        widget.set_text(cx, text);
        Self::append(cx, parent, id, widget);
    }
    pub(super) fn assembly_fields(&self, fields: &mut Vec<Field>) {
        if self.lab != Lab::Assembly {
            return;
        }
        let draft = self.drafts.get(&self.section);
        if self.section == Section::Agent {
            for (key, zh, en, default) in [
                (
                    "timeout_seconds",
                    "Agent墙钟超时（1–3600秒）",
                    "Agent wall timeout (1–3600 seconds)",
                    "120",
                ),
                (
                    "maximum_tool_rounds",
                    "最多工具轮数（1–16）",
                    "Maximum tool rounds (1–16)",
                    "8",
                ),
                (
                    "allowed_safety_tier",
                    "动作授权等级",
                    "Allowed action safety tier",
                    "safe_motion",
                ),
            ] {
                fields.push(field(
                    key,
                    zh,
                    en,
                    draft
                        .and_then(|d| d.get(key))
                        .map(String::as_str)
                        .unwrap_or(default),
                ));
            }
        }
        for field in fields.iter_mut() {
            match (self.section, field.key) {
                (Section::Skill, "arguments") if draft.is_none() => field.initial = "{}".into(),
                (Section::Agent, "rules") if draft.is_none() => {
                    field.initial = serde_json::to_string_pretty(&measured_rules()).unwrap()
                }
                (Section::Agent, "instruction") => {
                    field.zh = "自然语言测试指令";
                    field.en = "Natural-language test instruction";
                }
                (Section::Agent, "endpoint") => {
                    field.zh = "本地 LLM endpoint（兼容 OpenAI，如 http://127.0.0.1:端口/v1）";
                    field.en =
                        "Local LLM endpoint (OpenAI compatible, e.g. http://127.0.0.1:port/v1)";
                }
                (Section::Orchestration, "bindings") => {
                    field.zh = "顺序执行配置";
                    field.en = "Sequential execution settings";
                    if draft.is_none() {
                        field.initial = serde_json::to_string(&sequential_parameters(30.)).unwrap()
                    }
                }
                _ => {}
            }
        }
        if self.section == Section::Orchestration {
            fields.push(field(
                "sequence_timeout",
                "总超时（模拟秒）",
                "Total timeout (simulation seconds)",
                draft
                    .and_then(|v| v.get("sequence_timeout"))
                    .cloned()
                    .unwrap_or_else(|| "30".into()),
            ));
        }
    }

    pub(super) fn assembly_hidden_field(&self, key: &str) -> bool {
        self.lab == Lab::Assembly
            && match self.section {
                Section::Agent => matches!(key, "tools" | "arguments" | "allowed_safety_tier"),
                Section::Orchestration => matches!(key, "steps" | "bindings"),
                _ => false,
            }
    }

    pub(super) fn assembly_build_ledger_top(
        &mut self,
        cx: &mut Cx,
        parent: &WidgetRef,
        s: &RoboticsSnapshot,
    ) {
        self.assembly_visual.btn_back_from_legacy = None;
        self.assembly_visual.ledger_tab_btns = [None, None, None];
        if self.lab != Lab::Assembly || !self.assembly_visual.legacy_advanced_mode {
            return;
        }
        let light = style::theme_key(cx, &self.root).0;
        let hdr_row = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill{max:1280.0} height:Fit flow:Right{wrap:true} spacing:8 padding:Inset{left:4 right:4 top:4 bottom:4} align:Align{y:0.5}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let back_btn = a_btn(
            cx,
            self.tr("← 返回装配项目中心", "← Back to Assembly Projects"),
            false,
        );
        Self::append(
            cx,
            &hdr_row,
            "robotics_assembly_back_to_projects",
            back_btn.clone(),
        );
        self.assembly_visual.btn_back_from_legacy = Some(back_btn);
        let rail = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.web.SegmentedRail{}
            });
            WidgetRef::script_from_value(vm, v)
        });
        for (idx, (sec, lbl)) in [
            (Section::Skill, self.tr("技能实例", "Skill Instances")),
            (Section::Orchestration, self.tr("固定编排", "Orchestrations")),
            (Section::Agent, self.tr("智能体定义", "Agent Definitions")),
        ]
        .into_iter()
        .enumerate()
        {
            let b = a_btn(cx, lbl, self.section == sec);
            Self::append(cx, &rail, &format!("assembly_ledger_tab_{idx}"), b.clone());
            self.assembly_visual.ledger_tab_btns[idx] = Some(b);
        }
        Self::append(cx, &hdr_row, "assembly_ledger_rail", rail);
        Self::append(cx, parent, "assembly_ledger_hdr", hdr_row);

        let mut tbl = style::make_web_subcard(cx, light);
        script_apply_eval!(cx, tbl, {
            width: mod.turtle.Fill{max: 1280.0}
            padding: mod.turtle.Inset{left: 16.0 right: 16.0 top: 10.0 bottom: 10.0}
            spacing: 0.0
        });
        let mk_col = |cx: &mut Cx, width: f64, align_x: f64| -> WidgetRef {
            cx.with_vm(|vm| {
                let v = if width <= 0.0 {
                    script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit align:Align{x:#(align_x) y:0.5}}
                    })
                } else {
                    script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:#(width) height:Fit align:Align{x:#(align_x) y:0.5}}
                    })
                };
                WidgetRef::script_from_value(vm, v)
            })
        };
        let mk_hdr_lbl = |cx: &mut Cx, text: &str| -> WidgetRef {
            let w = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.FieldLabel{width:Fit max_lines:1 text:""}
                });
                WidgetRef::script_from_value(vm, v)
            });
            w.set_text(cx, text);
            w
        };
        let col_hdr = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right spacing:8 padding:Inset{left:4 right:4 top:4 bottom:8} align:Align{y:0.5}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let h_id_col = mk_col(cx, 210.0, 0.0);
        let h0_lbl = mk_hdr_lbl(cx, self.tr("唯一 ID", "ID"));
        Self::append(cx, &h_id_col, "asm_tbl_h0", h0_lbl);
        let h_nm_col = mk_col(cx, 0.0, 0.0);
        let h1_lbl = mk_hdr_lbl(cx, self.tr("名称", "Name"));
        Self::append(cx, &h_nm_col, "asm_tbl_h1", h1_lbl);
        let h_kd_col = mk_col(cx, 110.0, 1.0);
        let h2_lbl = mk_hdr_lbl(cx, self.tr("类型", "Kind"));
        Self::append(cx, &h_kd_col, "asm_tbl_h2", h2_lbl);
        Self::append(cx, &col_hdr, "asm_tbl_hc0", h_id_col);
        Self::append(cx, &col_hdr, "asm_tbl_hc1", h_nm_col);
        Self::append(cx, &col_hdr, "asm_tbl_hc2", h_kd_col);
        Self::append(cx, &tbl, "asm_tbl_hdr", col_hdr);
        let hl0 = crate::web_kit::make_web_hairline(cx, light);
        Self::append(cx, &tbl, "asm_tbl_hl", hl0);
        let records = self.section.resource().records(s);
        let kind_lbl = self.section.title(self.en);
        for (i, meta) in records.iter().take(12).enumerate() {
            let row_wrap = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Down spacing:0}
                });
                WidgetRef::script_from_value(vm, v)
            });
            if i > 0 {
                let hl = crate::web_kit::make_web_hairline(cx, light);
                Self::append(cx, &row_wrap, &format!("asm_tr_hl_{i}"), hl);
            }
            let r = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit min_height:40 flow:Right spacing:8 padding:Inset{left:4 right:4 top:6 bottom:6} align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let id_col = mk_col(cx, 210.0, 0.0);
            let mc = crate::web_kit::make_mono_chip(cx, &meta.reference.key(), light);
            Self::append(cx, &id_col, &format!("asm_tr_id_{i}"), mc);
            let nm_col = mk_col(cx, 0.0, 0.0);
            a_append_lbl(cx, &nm_col, &format!("asm_tr_nm_{i}"), &meta.name, false);
            let kd_col = mk_col(cx, 110.0, 1.0);
            let ot = crate::web_kit::make_outline_tag(cx, kind_lbl, light);
            Self::append(cx, &kd_col, &format!("asm_tr_kd_{i}"), ot);
            Self::append(cx, &r, &format!("asm_tr_c0_{i}"), id_col);
            Self::append(cx, &r, &format!("asm_tr_c1_{i}"), nm_col);
            Self::append(cx, &r, &format!("asm_tr_c2_{i}"), kd_col);
            Self::append(cx, &row_wrap, &format!("asm_tr_row_{i}"), r);
            Self::append(cx, &tbl, &format!("asm_tr_{i}"), row_wrap);
        }
        Self::append(cx, parent, "assembly_ledger_table", tbl);
    }

    pub(super) fn assembly_build(&mut self, cx: &mut Cx, parent: &WidgetRef) {
        if self.lab != Lab::Assembly {
            return;
        }
        self.assembly_visual.clear_hub_widgets();
        if self.section == Section::Device && !self.assembly_visual.legacy_advanced_mode {
            self.build_assembly_project_hub(cx);
            return;
        }
        let env_pick = cx.with_vm(|vm| {
            let value = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:Fill}
            });
            WidgetRef::script_from_value(vm, value)
        });
        env_pick.as_drop_down().set_labels(
            cx,
            vec![
                self.tr(
                    "仿真 Sim（需选含初始位姿场景）",
                    "Sim (scene with robot_initial_pose)",
                )
                .into(),
                self.tr(
                    "实机 Real（需选 R1 核验实体机）",
                    "Real (R1-verified physical robot)",
                )
                .into(),
            ],
        );
        env_pick.as_drop_down().set_selected_item(
            cx,
            if self.assembly_env_mode == crate::closed_loop::EnvironmentMode::Real {
                1
            } else {
                0
            },
        );
        Self::append(cx, parent, "robotics_assembly_env_pick", env_pick);
        Self::assembly_label(cx, parent, "robotics_assembly_wizard", "", true);
        Self::assembly_label(cx, parent, "robotics_assembly_status", "", true);
        if self.section == Section::Agent {
            let octos_root = dorobot_studio_core::runtime::root();
            let octos = dorobot_studio_core::whole_body::probe_octos_runtime(&octos_root);
            let compact_bin =
                crate::style::compact_display_path(&octos.binary_path, &octos_root, self.en);
            let octos_text = if octos.available {
                format!(
                    "{}: {compact_bin}",
                    self.tr("Octos 运行时已就绪", "Octos runtime ready"),
                )
            } else {
                format!(
                    "{} ({compact_bin})\n{}: {}",
                    self.tr("Octos 运行时产物缺失", "Octos runtime binary missing"),
                    self.tr("构建命令", "Build command"),
                    octos.build_command
                )
            };
            Self::assembly_label(cx, parent, "robotics_agent_octos_status", &octos_text, true);
            Self::label(
                cx,
                parent,
                "robotics_agent_provider_label",
                self.tr("LLM 提供方", "LLM provider"),
                false,
            );
            let provider_pick = cx.with_vm(|vm| {
                let value = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Pick{width:Fill}
                });
                WidgetRef::script_from_value(vm, value)
            });
            provider_pick
                .as_drop_down()
                .set_labels(cx, AGENT_PROVIDERS.iter().map(|s| s.to_string()).collect());
            provider_pick.as_drop_down().set_selected_item(
                cx,
                AGENT_PROVIDERS
                    .iter()
                    .position(|p| *p == self.input("provider"))
                    .unwrap_or(0),
            );
            Self::append(cx, parent, "robotics_agent_provider_pick", provider_pick);
            let sensor_row = cx.with_vm(|vm| {
                let value = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.0}}
                });
                WidgetRef::script_from_value(vm, value)
            });
            let sensor_chk = cx.with_vm(|vm| {
                let value = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.CheckBox{width:Fit text:""}
                });
                WidgetRef::script_from_value(vm, value)
            });
            sensor_chk
                .as_check_box()
                .set_active(cx, self.assembly_enable_readonly_sensors, Animate::No);
            Self::append(
                cx,
                &sensor_row,
                "robotics_agent_readonly_sensors_chk",
                sensor_chk,
            );
            let sensor_lbl = cx.with_vm(|vm| {
                let value = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Body{width:Fill max_lines:3 text:""}
                });
                WidgetRef::script_from_value(vm, value)
            });
            sensor_lbl.set_text(
                cx,
                self.tr(
                    "启用统一只读传感器查询总线（位姿/航点/相机/视觉检测/关节）",
                    "Enable unified read-only sensor query bus (pose/waypoints/cameras/detections/joints)",
                ),
            );
            Self::append(cx, &sensor_row, "robotics_agent_readonly_sensors_lbl", sensor_lbl);
            Self::append(cx, parent, "robotics_agent_readonly_sensors_row", sensor_row);
            Self::label(
                cx,
                parent,
                "robotics_agent_skill_slots_label",
                self.tr(
                    "按能力槽位勾选可用技能（走路 RL / 定位导航 / 双臂抓取）",
                    "Select skills by capability slot (Locomotion / Navigation / Manipulation)",
                ),
                false,
            );
            let slots_view = cx.with_vm(|vm| {
                let value = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Down spacing:4}
                });
                WidgetRef::script_from_value(vm, value)
            });
            Self::append(cx, parent, "robotics_agent_skill_slots", slots_view);
            self.assembly_visual.agent_skill_slot_sig.clear();
            Self::label(
                cx,
                parent,
                "robotics_agent_tier_label",
                self.tr("本次允许的最高动作等级", "Highest permitted action tier"),
                false,
            );
            let picker=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Pick{width:Fill}});WidgetRef::script_from_value(vm,value)});
            picker
                .as_drop_down()
                .set_labels(cx, self.agent_tier_labels());
            picker.as_drop_down().set_selected_item(
                cx,
                AGENT_TIERS
                    .iter()
                    .position(|v| *v == self.input("allowed_safety_tier"))
                    .unwrap_or(1),
            );
            Self::append(cx, parent, "robotics_agent_safety_tier", picker);
            Self::label(cx,parent,"robotics_agent_tier_notice",self.tr("等级只授权本次已选工具；不改变工具自身等级或运行端门禁。抓取可明确选择完整动作授权。","This authorizes only selected tools; tool tiers and runtime gates remain unchanged. Grasping can explicitly request full actuation."),true);
            let view = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down spacing:6}});
                WidgetRef::script_from_value(vm, value)
            });
            Self::append(cx, parent, "robotics_assembly_unavailable_tools", view);
        }
        if self.section == Section::Orchestration {
            Self::assembly_label(cx, parent, "robotics_assembly_sequence_help", self.tr(
                "按顺序添加当前场景机器人的已就绪能力。每步可改参数或切换逻辑导航占位；占位不执行能力，也不证明到位。任一步失败即停止，取消需运行端确认。",
                "Append ready skills for this scene's robot. Edit arguments or mark a logical navigation stub; stubs execute no skill and never prove arrival. Failure stops the sequence; cancellation needs runtime confirmation."), true);
            let dirty_lbl = cx.with_vm(|vm| {
                let value = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Caption{width:Fill max_lines:2}
                });
                WidgetRef::script_from_value(vm, value)
            });
            dirty_lbl.set_visible(cx, false);
            Self::append(cx, parent, "robotics_assembly_dirty_banner", dirty_lbl.clone());
            self.assembly_visual.dirty_banner = Some(dirty_lbl);
            let view = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down spacing:6}});
                WidgetRef::script_from_value(vm, value)
            });
            Self::append(cx, parent, "robotics_assembly_sequence", view);
        } else {
            self.assembly_visual.dirty_banner = None;
        }
        Self::assembly_label(cx, parent, "robotics_assembly_report", "", true);
    }

    pub(super) fn assembly_tool_eligible(
        &self,
        s: &RoboticsSnapshot,
        skill: &SkillInstance,
    ) -> bool {
        if self.lab != Lab::Assembly {
            return true;
        }
        self.selected(Kind::Scene)
            .zip(self.selected(Kind::Device))
            .is_some_and(|(scene, device)| skill_in_scene(s, skill, &scene, &device))
    }

    pub(super) fn assembly_records(
        lab: Lab,
        section: Section,
        selections: &BTreeMap<Kind, ResourceRef>,
        kind: Kind,
        s: &RoboticsSnapshot,
        records: Vec<ResourceMeta>,
    ) -> Vec<ResourceMeta> {
        if lab != Lab::Assembly
            || !matches!(
                section,
                Section::Skill | Section::Agent | Section::Orchestration
            )
        {
            return records;
        }
        records
            .into_iter()
            .filter(|record| match kind {
                Kind::Task => s
                    .resources
                    .tasks
                    .get(&record.reference.key())
                    .is_some_and(|task| selections.get(&Kind::Scene) == Some(&task.scene)),
                Kind::Device => selections
                    .get(&Kind::Scene)
                    .and_then(|r| s.resources.scenes.get(&r.key()))
                    .is_some_and(|scene| scene.principal_device == record.reference),
                _ => true,
            })
            .collect()
    }

    fn assembly_context(&self, s: &RoboticsSnapshot) -> Result<(ResourceRef, ResourceRef), String> {
        let scene = self.required(Kind::Scene)?;
        let device = self.required(Kind::Device)?;
        let definition = s
            .resources
            .scenes
            .get(&scene.key())
            .ok_or("Missing scene")?;
        if definition.principal_device != device {
            return Err(self
                .tr(
                    "请使用场景的唯一主机器人。",
                    "Select the scene's single principal robot.",
                )
                .into());
        }
        Ok((scene, device))
    }

    /// Called for saved definitions and job submission, not for browsing the library.
    pub(super) fn assembly_check(&self, s: &RoboticsSnapshot) -> Result<(), String> {
        if self.lab != Lab::Assembly
            || !matches!(
                self.section,
                Section::Skill | Section::Agent | Section::Orchestration
            )
        {
            return Ok(());
        }
        if self.section == Section::Agent {
            self.assembly_agent_limits()?;
            validate_agent_gate_c(&self.input("endpoint"), &self.input("credential_env"))?;
        }
        if self.assembly_env_mode == crate::closed_loop::EnvironmentMode::Real {
            let fleet = dorobot_studio_core::fleet_registry::RobotFleetRegistry::load_default_cached();
            if !fleet.robots.iter().any(|r| r.confirmed_mac.is_some()) {
                return Err(self
                    .tr(
                        "WAIT_DEVICE: 实机装配前须先在「机器人管理 → 实体机器人」完成 R1 MAC 核验并确认在线。",
                        "WAIT_DEVICE: Real assembly requires an R1 MAC-verified robot in Robot Manager → Physical.",
                    )
                    .into());
            }
        }
        let references: Vec<ResourceRef> = match self.section {
            Section::Agent => self.parse("tools")?,
            Section::Orchestration => {
                let steps: Vec<OrchestrationStep> = self.parse("steps")?;
                for (index, step) in steps.iter().enumerate() {
                    if let Some(editor) = self.fields.get(&format!("assembly_arguments_{index}")) {
                        let edited: Value = serde_json::from_str(&editor.text())
                            .map_err(|e| format!("Step {}: {e}", index + 1))?;
                        if edited != step.arguments {
                            return Err(self.tr("步骤参数尚未应用，请先应用参数再保存或执行。", "Step arguments have unapplied edits. Apply them before saving or executing.").into());
                        }
                    }
                }
                sequence_valid(&steps, &self.assembly_sequence_parameters()?)
                    .map_err(str::to_owned)?;
                steps
                    .into_iter()
                    .filter(|step| !step.simulation_stub)
                    .map(|step| step.skill)
                    .collect()
            }
            _ => Vec::new(),
        };
        if references.is_empty() && self.section == Section::Orchestration {
            return Ok(());
        }
        let (scene, device) = self.assembly_context(s)?;
        if matches!(self.section, Section::Skill | Section::Agent) {
            let task = self.required(Kind::Task)?;
            if s.resources
                .tasks
                .get(&task.key())
                .is_none_or(|task| task.scene != scene)
            {
                return Err(self
                    .tr(
                        "任务必须属于当前场景。",
                        "The task must belong to the selected scene.",
                    )
                    .into());
            }
        }
        for reference in references {
            let skill = s
                .resources
                .skill_instances
                .get(&reference.key())
                .ok_or_else(|| format!("Missing skill {}", reference.key()))?;
            if !skill_in_scene(s, skill, &scene, &device) {
                return Err(format!(
                    "{} {}",
                    self.tr(
                        "能力不属于当前场景的主机器人：",
                        "Skill does not belong to the selected scene's principal robot:"
                    ),
                    reference.key()
                ));
            }
            if !s.resources.skill_is_enabled(&reference) {
                return Err(format!(
                    "{} {}",
                    self.tr("能力已停用或移除：", "Skill is disabled or removed:"),
                    reference.key()
                ));
            }
        }
        Ok(())
    }

    pub(super) fn assembly_sequence_parameters(&self) -> Result<Value, String> {
        let mut parameters = self.json("bindings")?;
        if self.lab != Lab::Assembly {
            return Ok(parameters);
        }
        let timeout = self.input("sequence_timeout").parse::<f64>().map_err(|_| {
            self.tr("模拟超时须为数字。", "Simulation timeout must be numeric.")
                .to_owned()
        })?;
        if !timeout.is_finite() || !(0. < timeout && timeout <= 3600.) {
            return Err(self
                .tr(
                    "模拟超时须大于 0 且不超过 3600 秒。",
                    "Simulation timeout must be in (0, 3600].",
                )
                .into());
        }
        if parameters.is_object() && parameters["timeout_sim_s"].as_f64() != Some(timeout) {
            parameters["timeout_sim_s"] = json!(timeout);
        }
        Ok(parameters)
    }

    pub(super) fn assembly_inspect(&mut self, cx: &mut Cx, record: &Value) {
        if self.lab == Lab::Assembly && self.section == Section::Agent {
            let p = &record["parameters"];
            self.set_field(
                cx,
                "timeout_seconds",
                p.get("timeout_seconds").cloned().unwrap_or(json!(120)),
            );
            self.set_field(
                cx,
                "maximum_tool_rounds",
                p.get("maximum_tool_rounds").cloned().unwrap_or(json!(8)),
            );
            self.set_field(
                cx,
                "allowed_safety_tier",
                p.get("allowed_safety_tier")
                    .and_then(Value::as_str)
                    .unwrap_or("safe_motion"),
            );
            self.sync_agent_tier(cx);
        }
        if self.lab == Lab::Assembly && self.section == Section::Orchestration {
            self.set_field(
                cx,
                "sequence_timeout",
                record["parameters"]["timeout_sim_s"]
                    .as_f64()
                    .unwrap_or(30.),
            );
            self.scene_signature.clear();
        }
    }

    pub(super) fn assembly_job_reason(
        &self,
        s: &RoboticsSnapshot,
        operation: JobOperation,
    ) -> Option<String> {
        if self.lab != Lab::Assembly
            || !matches!(
                operation,
                JobOperation::ValidateAgent
                    | JobOperation::TestAgent
                    | JobOperation::ValidateOrchestration
                    | JobOperation::RunOrchestration
            )
        {
            return None;
        }
        if let Err(reason) = self.assembly_check(s) {
            return Some(reason);
        }
        if self.section == Section::Agent {
            if let Some(saved) = self
                .selected(Kind::Agent)
                .and_then(|r| s.resources.agents.get(&r.key()))
            {
                let p = &saved.parameters;
                let frozen = agent_limits(
                    p.get("timeout_seconds")
                        .and_then(Value::as_f64)
                        .unwrap_or(120.),
                    p.get("maximum_tool_rounds")
                        .and_then(Value::as_u64)
                        .unwrap_or(8),
                    p.get("allowed_safety_tier")
                        .and_then(Value::as_str)
                        .unwrap_or("safe_motion"),
                );
                if self.assembly_agent_limits().ok() != frozen.ok() {
                    return Some(self.tr("Agent预算或动作授权已修改；请保存新版本后再校验和执行。","Agent budget or action authorization changed. Save a new version before validation and execution.").into());
                }
            }
        }
        if operation == JobOperation::TestAgent {
            if !self.json("rules").is_ok_and(|rules| rules_valid(&rules)) {
                return Some(self.tr("完成规则只能组合真实 task_observation.assessment.success == true。", "Completion rules must compose measured task_observation.assessment.success == true.").into());
            }
        }
        None
    }

    fn assembly_button(
        &mut self,
        cx: &mut Cx,
        parent: &WidgetRef,
        id: &str,
        label: &str,
        action: AssemblyAction,
    ) {
        let widget = cx.with_vm(|vm| {
            let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Action{width:Fill}});
            WidgetRef::script_from_value(vm, value)
        });
        widget.set_text(cx, label);
        Self::append(cx, parent, id, widget.clone());
        self.actions.push(Action {
            widget,
            command: Command::Assembly(action),
        });
    }

    pub(super) fn assembly_action(
        &mut self,
        cx: &mut Cx,
        s: &RoboticsSnapshot,
        action: AssemblyAction,
    ) -> Result<(), String> {
        if let AssemblyAction::RemoveAgentTool(reference) = action {
            let mut selected: Vec<ResourceRef> = self.parse("tools")?;
            selected.retain(|tool| tool != &reference);
            self.set_field(cx, "tools", serde_json::to_string(&selected).unwrap());
            self.tool_signature.clear();
            self.scene_signature.clear();
            self.notice = self
                .tr(
                    "工具选集已修改；请保存新版本再校验。",
                    "Tool selection changed. Save a new version before validation.",
                )
                .into();
            return Ok(());
        }
        let mut steps: Vec<OrchestrationStep> = self.parse("steps")?;
        // Retain all edited rows when appending, moving, removing or applying a
        // row. Invalid text leaves the entire draft untouched for correction.
        for (index, step) in steps.iter_mut().enumerate() {
            if self
                .fields
                .contains_key(&format!("assembly_arguments_{index}"))
            {
                let arguments: Value = self.parse(&format!("assembly_arguments_{index}"))?;
                if !arguments.is_object() {
                    return Err("Step arguments must be an object".into());
                }
                step.arguments = arguments;
            }
        }
        match action {
            AssemblyAction::Append(reference) => {
                let skill = s
                    .resources
                    .skill_instances
                    .get(&reference.key())
                    .ok_or("Missing skill")?;
                if !self.assembly_tool_eligible(s, skill)
                    || !s.resources.skill_is_enabled(&reference)
                    || !s.loaded_skills.contains_key(&reference.key())
                {
                    return Err(self
                        .tr(
                            "能力尚未就绪，请检查场景、启用和加载状态。",
                            "Skill is not ready. Check scene, enable and load states.",
                        )
                        .into());
                }
                steps.push(OrchestrationStep {
                    skill: reference,
                    arguments: skill.arguments.clone(),
                    simulation_stub: false,
                });
            }
            AssemblyAction::Move(index, delta) => {
                if !move_step(&mut steps, index, delta) {
                    return Err("Step cannot move outside the sequence".into());
                }
            }
            AssemblyAction::Remove(index) => {
                if index >= steps.len() {
                    return Err("Missing step".into());
                }
                steps.remove(index);
            }
            AssemblyAction::ApplyArguments(index) => {
                let arguments: Value = self.parse(&format!("assembly_arguments_{index}"))?;
                if !arguments.is_object() {
                    return Err("Step arguments must be an object".into());
                }
                steps.get_mut(index).ok_or("Missing step")?.arguments = arguments;
            }
            AssemblyAction::ToggleStub(index) => {
                let step = steps.get_mut(index).ok_or("Missing step")?;
                step.simulation_stub = !step.simulation_stub;
            }
            AssemblyAction::RemoveAgentTool(_) => unreachable!(),
        }
        self.set_field(cx, "steps", serde_json::to_string(&steps).unwrap());
        self.scene_signature.clear();
        self.notice = self
            .tr(
                "步骤草稿已修改；保存新版本后再校验执行。",
                "Step draft changed. Save a new version, then validate before execution.",
            )
            .into();
        Ok(())
    }

    /// Hidden inputs retain the existing frozen-document contract; visible rows edit them.
    pub(super) fn assembly_sync(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.lab != Lab::Assembly {
            return;
        }
        self.poll_llm_probe();
        if self.section == Section::Device && !self.assembly_visual.legacy_advanced_mode {
            self.sync_assembly_project_hub(cx, s);
            return;
        }
        if self.section == Section::Agent {
            self.sync_agent_tier(cx);
        }
        let scene = self.selected(Kind::Scene);
        let device = self.selected(Kind::Device);
        let scene_def = scene
            .as_ref()
            .and_then(|r| s.resources.scenes.get(&r.key()));
        let fleet = if self.assembly_env_mode == crate::closed_loop::EnvironmentMode::Real {
            dorobot_studio_core::fleet_registry::RobotFleetRegistry::load_default_cached()
        } else {
            dorobot_studio_core::fleet_registry::RobotFleetRegistry::default()
        };
        let wizard = format_assembly_wizard_banner(self.assembly_env_mode, scene_def, &fleet, self.en);
        self.root
            .label(cx, ids!(robotics_assembly_wizard))
            .set_text(cx, &wizard);
        let status = format!(
            "{}: {}\n{}: {}\n{}",
            self.tr("场景", "Scene"),
            scene
                .as_ref()
                .map(ResourceRef::key)
                .unwrap_or_else(|| "—".into()),
            self.tr("唯一主机器人", "Single principal robot"),
            device
                .as_ref()
                .map(ResourceRef::key)
                .unwrap_or_else(|| "—".into()),
            self.tr(
                "启用 ≠ 加载 ≠ 运行；收到指令不等于完成。",
                "Enabled ≠ loaded ≠ running. Accepting an instruction does not prove completion."
            )
        );
        self.root
            .label(cx, ids!(robotics_assembly_status))
            .set_text(cx, &status);
        let report = self
            .selected_job
            .as_ref()
            .and_then(|id| s.jobs.get(id))
            .map(|job| {
                let steps = job.evidence.get("steps").and_then(Value::as_array);
                let trace = job.evidence.get("trace").and_then(Value::as_array);
                let count = steps.or(trace).map_or(0, Vec::len);
                format!(
                    "{}: {}\n{}\n{}: {}",
                    self.tr("所选报告", "Selected report"),
                    outcome(job, self.en),
                    job.message,
                    self.tr("实际返回步骤 / 工具调用数", "Returned steps / tool calls"),
                    count
                )
            })
            .unwrap_or_default();
        self.root
            .label(cx, ids!(robotics_assembly_report))
            .set_text(cx, &report);
        if self.section == Section::Agent {
            self.assembly_sync_unavailable_tools(cx, s);
            self.assembly_sync_agent_skill_slots(cx, s);
        }
        if self.section != Section::Orchestration {
            return;
        }
        self.sync_assembly_dirty_banner(cx);
        let steps: Vec<OrchestrationStep> = self.parse("steps").unwrap_or_default();
        let ready: Vec<_> = s
            .resources
            .skill_instances
            .values()
            .filter(|skill| {
                self.assembly_tool_eligible(s, skill)
                    && s.resources.skill_is_enabled(&skill.meta.reference)
                    && s.loaded_skills.contains_key(&skill.meta.reference.key())
            })
            .cloned()
            .collect();
        let signature = format!(
            "{}|{:?}|{}",
            self.input("steps"),
            ready
                .iter()
                .map(|skill| &skill.meta.reference)
                .collect::<Vec<_>>(),
            self.en
        );
        if self.scene_signature == signature {
            return;
        }
        let unchanged_steps = self
            .scene_signature
            .starts_with(&format!("{}|", self.input("steps")));
        let argument_drafts: BTreeMap<usize, String> = if unchanged_steps {
            steps
                .iter()
                .enumerate()
                .filter_map(|(index, _)| {
                    self.fields
                        .get(&format!("assembly_arguments_{index}"))
                        .map(|editor| (index, editor.text()))
                })
                .collect()
        } else {
            BTreeMap::new()
        };
        self.scene_signature = signature;
        self.actions
            .retain(|action| !matches!(action.command, Command::Assembly(_)));
        self.fields
            .retain(|key, _| !key.starts_with("assembly_arguments_"));
        self.assembly_visual.raw_toggles.clear();
        self.assembly_visual.visual_controls.clear();
        let parent = self.root.widget(cx, ids!(robotics_assembly_sequence));
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.clear()
        }
        for (index, step) in steps.iter().enumerate() {
            let editor = self.column(cx);
            Self::append(
                cx,
                &parent,
                &format!("assembly_step_editor_{index}"),
                editor.clone(),
            );
            let parent = editor;
            let skill_opt = s.resources.skill_instances.get(&step.skill.key());
            let name = skill_opt
                .map(|skill| skill.meta.name.as_str())
                .unwrap_or("Missing skill");
            let role = if step.simulation_stub {
                self.tr(
                    "逻辑导航桩（未执行能力，未证明到位）",
                    "Logical navigation stub (no skill execution or arrival evidence)",
                )
            } else {
                self.tr("能力调用", "Skill invocation")
            };
            Self::assembly_label(
                cx,
                &parent,
                &format!("assembly_step_{index}"),
                &format!("{}. {} · {}\n{}", index + 1, name, step.skill.key(), role),
                false,
            );
            let call_schema = skill_opt
                .and_then(|inst| s.resources.skill_definitions.get(&inst.definition.key()))
                .map(|def| &def.call_schema);
            let schema_fields = call_schema.map(parse_call_schema_fields).unwrap_or_default();
            for spec in schema_fields {
                let current_val = step
                    .arguments
                    .get(&spec.key)
                    .cloned()
                    .unwrap_or_else(|| spec.default_value.clone());
                let frow = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right spacing:4 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let flbl = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.Caption{width:Fit max_lines:1}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                flbl.set_text(cx, &spec.title);
                let row_id = format!("assembly_vis_row_{index}_{}", spec.key);
                Self::append(cx, &frow, &format!("assembly_vis_lbl_{index}_{}", spec.key), flbl);
                match spec.kind {
                    CallSchemaFieldKind::Enum(options) => {
                        let pick = cx.with_vm(|vm| {
                            let v = script_eval!(vm, {
                                use mod.prelude.widgets.* use mod.widgets.*
                                mod.widgets.robotics.Pick{width:Fill}
                            });
                            WidgetRef::script_from_value(vm, v)
                        });
                        pick.as_drop_down().set_labels(cx, options.clone());
                        let sel = current_val
                            .as_str()
                            .and_then(|cur| options.iter().position(|o| o == cur))
                            .unwrap_or(0);
                        pick.as_drop_down().set_selected_item(cx, sel);
                        Self::append(cx, &frow, &format!("assembly_vis_enum_{index}_{}", spec.key), pick.clone());
                        self.assembly_visual.visual_controls.push(VisualFieldBinding::Enum {
                            step_index: index,
                            key: spec.key,
                            options,
                            widget: pick,
                        });
                    }
                    CallSchemaFieldKind::Vec3Number => {
                        let arr = current_val.as_array();
                        let make_num = |cx: &mut Cx, idx: usize| {
                            let inp = cx.with_vm(|vm| {
                                let v = script_eval!(vm, {
                                    use mod.prelude.widgets.* use mod.widgets.*
                                    mod.widgets.robotics.Input{width:Fill height:26}
                                });
                                WidgetRef::script_from_value(vm, v)
                            });
                            let val_s = arr
                                .and_then(|a| a.get(idx))
                                .and_then(Value::as_f64)
                                .map(|f| format!("{f}"))
                                .unwrap_or_else(|| "0".into());
                            inp.set_text(cx, &val_s);
                            inp
                        };
                        let w0 = make_num(cx, 0);
                        let w1 = make_num(cx, 1);
                        let w2 = make_num(cx, 2);
                        Self::append(cx, &frow, &format!("assembly_vis_v0_{index}_{}", spec.key), w0.clone());
                        Self::append(cx, &frow, &format!("assembly_vis_v1_{index}_{}", spec.key), w1.clone());
                        Self::append(cx, &frow, &format!("assembly_vis_v2_{index}_{}", spec.key), w2.clone());
                        self.assembly_visual.visual_controls.push(VisualFieldBinding::Vec3 {
                            step_index: index,
                            key: spec.key,
                            widgets: [w0, w1, w2],
                        });
                    }
                    CallSchemaFieldKind::Bool => {
                        let cb = cx.with_vm(|vm| {
                            let v = script_eval!(vm, {
                                use mod.prelude.widgets.* use mod.widgets.*
                                mod.widgets.robotics.CheckBox{width:Fit height:26}
                            });
                            WidgetRef::script_from_value(vm, v)
                        });
                        cb.as_check_box()
                            .set_active(cx, current_val.as_bool().unwrap_or(false), Animate::No);
                        Self::append(cx, &frow, &format!("assembly_vis_bool_{index}_{}", spec.key), cb.clone());
                        self.assembly_visual.visual_controls.push(VisualFieldBinding::Bool {
                            step_index: index,
                            key: spec.key,
                            widget: cb,
                        });
                    }
                    CallSchemaFieldKind::Number => {
                        let inp = cx.with_vm(|vm| {
                            let v = script_eval!(vm, {
                                use mod.prelude.widgets.* use mod.widgets.*
                                mod.widgets.robotics.Input{width:Fill height:26}
                            });
                            WidgetRef::script_from_value(vm, v)
                        });
                        let s_val = current_val
                            .as_f64()
                            .map(|f| format!("{f}"))
                            .unwrap_or_else(|| "0".into());
                        inp.set_text(cx, &s_val);
                        Self::append(cx, &frow, &format!("assembly_vis_num_{index}_{}", spec.key), inp.clone());
                        self.assembly_visual.visual_controls.push(VisualFieldBinding::Number {
                            step_index: index,
                            key: spec.key,
                            widget: inp,
                        });
                    }
                    CallSchemaFieldKind::Text => {
                        let inp = cx.with_vm(|vm| {
                            let v = script_eval!(vm, {
                                use mod.prelude.widgets.* use mod.widgets.*
                                mod.widgets.robotics.Input{width:Fill height:26}
                            });
                            WidgetRef::script_from_value(vm, v)
                        });
                        let s_val = current_val
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| current_val.to_string());
                        inp.set_text(cx, &s_val);
                        Self::append(cx, &frow, &format!("assembly_vis_txt_{index}_{}", spec.key), inp.clone());
                        self.assembly_visual.visual_controls.push(VisualFieldBinding::Text {
                            step_index: index,
                            key: spec.key,
                            widget: inp,
                        });
                    }
                }
                Self::append(cx, &parent, &row_id, frow);
            }
            let raw_open = self
                .assembly_visual
                .raw_open
                .get(&index)
                .copied()
                .unwrap_or(false);
            let raw_toggle = cx.with_vm(|vm| {
                let value = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Disclosure{width:Fill}
                });
                WidgetRef::script_from_value(vm, value)
            });
            raw_toggle.set_text(
                cx,
                if raw_open {
                    self.tr("▾ 收起原始 JSON", "▾ Hide Raw JSON")
                } else {
                    self.tr("▸ 查看/编辑原始 JSON", "▸ View / Edit Raw JSON")
                },
            );
            Self::append(cx, &parent, &format!("assembly_raw_toggle_{index}"), raw_toggle.clone());
            let raw_body = self.column(cx);
            raw_body.set_visible(cx, raw_open);
            Self::append(cx, &parent, &format!("assembly_raw_body_{index}"), raw_body.clone());
            let arguments = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Input{width:Fill height:72 is_multiline:true}});
                WidgetRef::script_from_value(vm, value)
            });
            arguments.set_text(
                cx,
                &argument_drafts.get(&index).cloned().unwrap_or_else(|| {
                    serde_json::to_string_pretty(&step.arguments).unwrap_or_default()
                }),
            );
            let key = format!("assembly_arguments_{index}");
            Self::append(cx, &raw_body, &key, arguments.clone());
            self.fields.insert(key, arguments);
            self.assembly_visual.raw_toggles.push((index, raw_toggle, raw_body));
            for (suffix, zh, en, action) in [
                (
                    "apply",
                    "应用步骤参数",
                    "Apply step arguments",
                    AssemblyAction::ApplyArguments(index),
                ),
                ("up", "上移", "Move up", AssemblyAction::Move(index, -1)),
                ("down", "下移", "Move down", AssemblyAction::Move(index, 1)),
                (
                    "remove",
                    "移除此步",
                    "Remove step",
                    AssemblyAction::Remove(index),
                ),
                (
                    "stub",
                    if step.simulation_stub {
                        "改为实际能力调用"
                    } else {
                        "改为逻辑导航桩"
                    },
                    if step.simulation_stub {
                        "Use actual skill invocation"
                    } else {
                        "Use logical navigation stub"
                    },
                    AssemblyAction::ToggleStub(index),
                ),
            ] {
                if suffix == "up" && index == 0 || suffix == "down" && index + 1 == steps.len() {
                    continue;
                }
                self.assembly_button(
                    cx,
                    &parent,
                    &format!("assembly_{suffix}_{index}"),
                    self.tr(zh, en),
                    action,
                );
            }
        }
        if steps.is_empty() {
            Self::assembly_label(
                cx,
                &parent,
                "assembly_no_steps",
                self.tr("尚无步骤；从下方添加能力。", "No steps. Add a skill below."),
                true,
            );
        }
        for (index, skill) in ready.iter().enumerate() {
            let label = format!(
                "{} {} · {}",
                self.tr("添加", "Add"),
                skill.meta.name,
                skill.meta.reference.key()
            );
            self.assembly_button(
                cx,
                &parent,
                &format!("assembly_append_{index}"),
                &label,
                AssemblyAction::Append(skill.meta.reference.clone()),
            );
        }
        if ready.is_empty() {
            Self::assembly_label(cx, &parent, "assembly_no_ready", self.tr("当前场景没有已启用且已加载的能力；请先在机器人能力页准备。", "No enabled and loaded skills for this scene. Prepare them in Robot skills first."), true);
        }
        self.sync_assembly_dirty_banner(cx);
        self.theme = None;
    }

    fn assembly_sync_unavailable_tools(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let selected: Vec<ResourceRef> = self.parse("tools").unwrap_or_default();
        let unavailable: Vec<_> = selected
            .into_iter()
            .filter(|reference| {
                s.resources
                    .skill_instances
                    .get(&reference.key())
                    .is_none_or(|skill| {
                        !self.assembly_tool_eligible(s, skill)
                            || !s.resources.skill_is_enabled(reference)
                            || !s.loaded_skills.contains_key(&reference.key())
                    })
            })
            .collect();
        let signature = format!("{unavailable:?}|{}", self.en);
        if self.scene_signature == signature {
            return;
        }
        self.scene_signature = signature;
        self.actions.retain(|action| {
            !matches!(
                action.command,
                Command::Assembly(AssemblyAction::RemoveAgentTool(_))
            )
        });
        let parent = self
            .root
            .widget(cx, ids!(robotics_assembly_unavailable_tools));
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.clear()
        }
        for (index, reference) in unavailable.into_iter().enumerate() {
            let label = format!(
                "{} {}",
                self.tr("从选集移除不可用工具", "Remove unavailable selected tool"),
                reference.key()
            );
            self.assembly_button(
                cx,
                &parent,
                &format!("assembly_remove_tool_{index}"),
                &label,
                AssemblyAction::RemoveAgentTool(reference),
            );
        }
        self.theme = None;
    }

    fn assembly_sync_agent_skill_slots(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        use dorobot_studio_core::whole_body::CapabilitySlot;
        let selected: Vec<ResourceRef> = self.parse("tools").unwrap_or_default();
        let mut eligible: Vec<(CapabilitySlot, SkillInstance)> = s
            .resources
            .skill_instances
            .values()
            .filter(|skill| self.assembly_tool_eligible(s, skill))
            .map(|skill| {
                let profile = s
                    .resources
                    .skill_definitions
                    .get(&skill.definition.key())
                    .map(|d| d.contract.robot_profile.as_str())
                    .unwrap_or("");
                let slot = CapabilitySlot::infer_from_profile_or_name(profile, &skill.meta.name);
                (slot, skill.clone())
            })
            .collect();
        eligible.sort_by_key(|(slot, skill)| (*slot, skill.meta.reference.key()));
        let sig = format!(
            "{:?}|{:?}|{}",
            selected,
            eligible
                .iter()
                .map(|(sl, sk)| (*sl, sk.meta.reference.key()))
                .collect::<Vec<_>>(),
            self.en
        );
        if sig == self.assembly_visual.agent_skill_slot_sig {
            return;
        }
        self.assembly_visual.agent_skill_slot_sig = sig;
        self.assembly_visual.agent_skill_slot_toggles.clear();
        let parent = self.root.widget(cx, ids!(robotics_agent_skill_slots));
        if let Some(mut v) = parent.borrow_mut::<View>() {
            v.children.clear();
        }
        for (i, (slot, skill)) in eligible.into_iter().enumerate() {
            let chk = cx.with_vm(|vm| {
                let value = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.CheckBox{text:""}
                });
                WidgetRef::script_from_value(vm, value)
            });
            let active = selected.iter().any(|r| r == &skill.meta.reference);
            chk.as_check_box().set_active(cx, active, Animate::No);
            chk.set_text(
                cx,
                &format!(
                    "[{}] {} ({})",
                    slot.label(!self.en),
                    skill.meta.name,
                    skill.meta.reference.key()
                ),
            );
            Self::append(cx, &parent, &format!("agent_slot_chk_{i}"), chk.clone());
            self.assembly_visual
                .agent_skill_slot_toggles
                .push((skill.meta.reference, chk));
        }
        self.theme = None;
    }

    fn poll_llm_probe(&mut self) {
        let Some(rx) = self.assembly_visual.llm_probe_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(msg)) => {
                self.assembly_visual.llm_probe_status = msg;
                self.assembly_visual.llm_probe_error = false;
                self.assembly_visual.llm_probe_rx = None;
            }
            Ok(Err(err)) => {
                self.assembly_visual.llm_probe_status = err;
                self.assembly_visual.llm_probe_error = true;
                self.assembly_visual.llm_probe_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.assembly_visual.llm_probe_status =
                    self.tr("连通性测试线程意外中断", "LLM probe worker disconnected").into();
                self.assembly_visual.llm_probe_error = true;
                self.assembly_visual.llm_probe_rx = None;
            }
        }
    }

    fn collect_ws_project_draft(&self, cx: &Cx, s: &RoboticsSnapshot) -> Option<AssemblyProject> {
        use dorobot_studio_core::whole_body::CapabilitySlot;
        let mut proj = self.assembly_visual.editing_project.clone()?;
        if let Some(pick) = &self.assembly_visual.ws_robot_pick {
            let idx = pick.as_drop_down().selected_item();
            if let Some(binding) = self.assembly_visual.ws_robot_options.get(idx) {
                proj.robot = binding.clone();
            }
        }
        if let Some(pick) = &self.assembly_visual.ws_scene_pick {
            let idx = pick.as_drop_down().selected_item();
            if let Some(scene_ref) = self.assembly_visual.ws_scene_options.get(idx) {
                proj.scene = scene_ref.clone();
            }
        }
        let slots = [
            CapabilitySlot::Locomotion,
            CapabilitySlot::Navigation,
            CapabilitySlot::Manipulation,
        ];
        let mut next_slots = Vec::new();
        for (i, slot) in slots.into_iter().enumerate() {
            let Some(pick) = &self.assembly_visual.ws_slot_picks[i] else {
                continue;
            };
            let idx = pick.as_drop_down().selected_item();
            if let Some(Some(skill_ref)) = self.assembly_visual.ws_slot_options[i].get(idx) {
                let task = s
                    .resources
                    .skill_instances
                    .get(&skill_ref.key())
                    .and_then(|sk| s.resources.skill_definitions.get(&sk.definition.key()))
                    .map(|def| def.task.clone());
                let model = s
                    .resources
                    .skill_instances
                    .get(&skill_ref.key())
                    .and_then(|sk| sk.model.clone());
                next_slots.push(AssemblySkillSlotBinding {
                    slot,
                    skill: skill_ref.clone(),
                    task,
                    model,
                });
            }
        }
        proj.skill_slots = next_slots;
        if let Some(inp) = &self.assembly_visual.ws_endpoint_input {
            proj.llm.base_url = inp.text().trim().to_string();
        }
        if let Some(inp) = &self.assembly_visual.ws_model_input {
            proj.llm.model = inp.text().trim().to_string();
        }
        if let Some(inp) = &self.assembly_visual.ws_apikey_env_input {
            let raw = inp.text().trim().to_string();
            proj.llm.api_key_env = if raw.is_empty() { None } else { Some(raw) };
        }
        let read_chk = |idx: usize, fallback: bool| {
            self.assembly_visual.ws_sensor_checks[idx]
                .as_ref()
                .map(|w| w.as_check_box().active(cx))
                .unwrap_or(fallback)
        };
        proj.sensor_bus.pose_odometry = read_chk(0, proj.sensor_bus.pose_odometry);
        proj.sensor_bus.map_waypoints = read_chk(1, proj.sensor_bus.map_waypoints);
        proj.sensor_bus.camera_keyframes = read_chk(2, proj.sensor_bus.camera_keyframes);
        proj.sensor_bus.object_detection = read_chk(3, proj.sensor_bus.object_detection);
        proj.sensor_bus.joint_gripper_stillness =
            read_chk(4, proj.sensor_bus.joint_gripper_stillness);
        proj.sensor_bus.enable_readonly_sensors = proj.sensor_bus.pose_odometry
            || proj.sensor_bus.map_waypoints
            || proj.sensor_bus.camera_keyframes
            || proj.sensor_bus.object_detection
            || proj.sensor_bus.joint_gripper_stillness;
        if let Some(inp) = &self.assembly_visual.ws_prompt_input {
            proj.default_prompt = inp.text().trim().to_string();
        }
        Some(proj)
    }

    fn ws_backing_agent_ref(proj: &AssemblyProject) -> ResourceRef {
        proj.backing_agent.clone().unwrap_or_else(|| ResourceRef {
            id: format!("agent.{}", proj.meta.reference.id),
            version: proj.meta.reference.version,
        })
    }

    fn ws_build_agent_job_request(
        &self,
        s: &RoboticsSnapshot,
        proj: &AssemblyProject,
        operation: JobOperation,
        validation_id: Option<&str>,
    ) -> JobRequest {
        let backing_agent = Self::ws_backing_agent_ref(proj);
        let device_ref = match &proj.robot {
            AssemblyRobotBinding::SimDevice { device } => device.clone(),
            AssemblyRobotBinding::PhysicalFleet {
                fallback_device, ..
            } => fallback_device.clone(),
        };
        let task_ref = proj
            .skill_slots
            .iter()
            .find_map(|b| b.task.clone())
            .or_else(|| {
                s.resources
                    .tasks
                    .values()
                    .find(|t| t.scene == proj.scene)
                    .map(|t| t.meta.reference.clone())
            })
            .or_else(|| self.selected(Kind::Task));
        let mut parameters = json!({
            "message": proj.default_prompt.trim(),
            "assembly_project": proj.meta.reference.key(),
            "provider": proj.llm.provider,
            "base_url": proj.llm.base_url,
            "model": proj.llm.model,
            "api_key_env": proj.llm.api_key_env,
            "allowed_safety_tier": proj.llm.allowed_safety_tier,
            "maximum_tool_rounds": proj.llm.maximum_tool_rounds,
            "timeout_seconds": proj.llm.timeout_seconds,
            "enable_readonly_sensors": proj.sensor_bus.enable_readonly_sensors,
            "sensor_bus": proj.sensor_bus,
        });
        if let Some(vid) = validation_id {
            parameters["validation_id"] = json!(vid);
        }
        JobRequest {
            operation,
            task: task_ref,
            scene: Some(proj.scene.clone()),
            model: None,
            dataset: None,
            skill: None,
            orchestration: None,
            robot_id: Some(device_ref.id),
            parameters,
            agent: Some(backing_agent),
        }
    }

    fn rebuild_assembly_project_inspector(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let Some(drawer) = self.assembly_visual.proj_inspector.clone() else {
            return;
        };
        let Some(pref) = self.assembly_visual.inspected_project.clone() else {
            drawer.set_visible(cx, false);
            self.assembly_visual.proj_insp_close_btn = None;
            self.assembly_visual.proj_insp_open_btn = None;
            self.assembly_visual.proj_insp_clone_btn = None;
            self.assembly_visual.proj_insp_del_btn = None;
            self.assembly_visual.proj_insp_sig.clear();
            return;
        };
        let Some(proj) = s.resources.assembly_projects.get(&pref.key()).cloned() else {
            self.assembly_visual.inspected_project = None;
            drawer.set_visible(cx, false);
            self.assembly_visual.proj_insp_sig.clear();
            return;
        };
        drawer.set_visible(cx, true);
        let light = style::theme_key(cx, &self.root).0;
        let archived = s
            .resources
            .archived_assembly_projects
            .contains(&pref.key());
        let sig = format!(
            "{}|{light}|{archived}|{}|{}|{}",
            pref.key(),
            self.en,
            proj.meta.name,
            proj.skill_slots.len()
        );
        if sig == self.assembly_visual.proj_insp_sig {
            return;
        }
        self.assembly_visual.proj_insp_sig = sig;
        style::clear_web_children(cx, &drawer);
        let (hdr, close_btn) = style::make_web_inspector_header(
            cx,
            if archived {
                self.tr("装配项目 · 已归档", "Project · Archived")
            } else {
                self.tr("装配项目", "Assembly Project")
            },
            if archived { 2 } else { 0 },
            &proj.meta.name,
            light,
        );
        Self::append(cx, &drawer, "assembly_insp_hdr", hdr);
        self.assembly_visual.proj_insp_close_btn = Some(close_btn);

        let robot_txt = match &proj.robot {
            AssemblyRobotBinding::SimDevice { device } => {
                format!("{} {}", self.tr("仿真", "Sim"), device.key())
            }
            AssemblyRobotBinding::PhysicalFleet { robot_id, .. } => {
                format!("{} {robot_id}", self.tr("实机", "Real"))
            }
        };
        let sim_lbl = s
            .resources
            .scenes
            .get(&proj.scene.key())
            .map(|sc| sc.simulator.label())
            .unwrap_or("?");
        let sensor_cnt = [
            proj.sensor_bus.pose_odometry,
            proj.sensor_bus.map_waypoints,
            proj.sensor_bus.camera_keyframes,
            proj.sensor_bus.object_detection,
            proj.sensor_bus.joint_gripper_stillness,
        ]
        .into_iter()
        .filter(|b| *b)
        .count();
        let sub = style::make_web_subcard(cx, light);
        for (i, (k, v)) in [
            (self.tr("唯一 ID / 版本", "ID / Version"), proj.meta.reference.key()),
            (self.tr("绑定机器人", "Robot"), robot_txt),
            (
                self.tr("绑定场景", "Scene"),
                format!("{} [{sim_lbl}]", proj.scene.key()),
            ),
            (
                self.tr("技能槽位", "Skill Slots"),
                format!("{}/3", proj.skill_slots.len()),
            ),
            (
                self.tr("LLM 配置", "LLM"),
                format!("{} @ {}", proj.llm.model, proj.llm.base_url),
            ),
            (
                self.tr("传感器总线", "Sensor Bus"),
                format!("{sensor_cnt}/5"),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let kv = style::make_web_kv_row(cx, k, &v);
            Self::append(
                cx,
                &sub,
                &format!("assembly_insp_kv_{i}"),
                kv,
            );
        }
        Self::append(cx, &drawer, "assembly_insp_kv_card", sub);

        let b_open = a_btn(cx, self.tr("打开全身工作台 →", "Open Workspace →"), true);
        let act_row = a_wrap_row(cx, 6.0);
        let b_clone = a_ghost_btn(cx, self.tr("克隆", "Clone"));
        let b_del = a_soft_danger_btn(cx, self.tr("删除", "Delete"));
        Self::append(cx, &drawer, "assembly_insp_open_btn", b_open.clone());
        Self::append(cx, &act_row, "assembly_insp_clone_btn", b_clone.clone());
        Self::append(cx, &act_row, "assembly_insp_del_btn", b_del.clone());
        Self::append(cx, &drawer, "assembly_insp_act_row", act_row);
        self.assembly_visual.proj_insp_open_btn = Some(b_open);
        self.assembly_visual.proj_insp_clone_btn = Some(b_clone);
        self.assembly_visual.proj_insp_del_btn = Some(b_del);
        style::apply_theme(cx, &drawer, light);
        drawer.redraw(cx);
    }

    fn build_assembly_project_hub(&mut self, cx: &mut Cx) {
        let master_body = self.root.widget(cx, ids!(robotics_master_list_body));
        if master_body.is_empty() {
            return;
        }
        let light = style::theme_key(cx, &self.root).0;
        // ---- Mode A: Full-width Assembly Project List ----
        let list_outer = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Right align:Align{x:0.5 y:0.0}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let list_view = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill{max:1280.0} height:Fill flow:Down spacing:12 padding:Inset{left:16 right:16 top:8 bottom:8}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let list_hdr = a_wrap_row(cx, 8.0);
        let h_title = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Title{width:Fit text:""}
            });
            WidgetRef::script_from_value(vm, v)
        });
        h_title.set_text(cx, self.tr("装配项目中心", "Assembly Projects"));
        Self::append(cx, &list_hdr, "assembly_hub_title", h_title);
        let mut search_inp = a_input(
            cx,
            self.tr("搜索装配项目 ID / 名称…", "Search project ID / name…"),
            34.0,
            false,
        );
        script_apply_eval!(cx, search_inp, { width: 280 });
        Self::append(cx, &list_hdr, "assembly_proj_search", search_inp.clone());
        let btn_new = a_btn(cx, self.tr("+ 新建装配项目", "+ New Project"), true);
        let btn_adv_list = a_btn(cx, self.tr("底层构件台账", "Component Ledger"), false);
        Self::append(cx, &list_hdr, "assembly_proj_btn_new", btn_new.clone());
        Self::append(cx, &list_hdr, "assembly_proj_btn_legacy", btn_adv_list.clone());
        Self::append(cx, &list_view, "assembly_hub_hdr_row", list_hdr);

        a_append_lbl(
            cx,
            &list_view,
            "assembly_hub_subtitle",
            self.tr(
                "每个装配项目绑定一台机器人（仿真或已核验实机）、一个场景、三类全身技能槽位（走路 RL / 定位导航 / 双臂抓取）、Octos + 本地小模型与只读传感器总线。",
                "Each Assembly Project binds a robot, a scene, 3 whole-body skill slots (Locomotion / Navigation / Manipulation), Octos + local small LLM, and the read-only sensor bus.",
            ),
            true,
        );

        let list_split = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Right spacing:14}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let cards_scroll = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                ScrollYView{width:Fill height:Fill flow:Down
                    assembly_proj_cards:=View{width:Fill height:Fit flow:Down spacing:10 padding:Inset{right:10}}
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        let cards_inner = cards_scroll.widget(cx, ids!(assembly_proj_cards));
        Self::append(cx, &list_split, "assembly_proj_scroll", cards_scroll);
        let proj_insp = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.InspectorDrawer{width:400 visible:false}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &list_split, "assembly_proj_inspector", proj_insp.clone());
        Self::append(cx, &list_view, "assembly_proj_split", list_split);
        Self::append(cx, &list_outer, "assembly_hub_frame", list_view);
        Self::append(cx, &master_body, "assembly_proj_list_view", list_outer.clone());

        self.assembly_visual.proj_list_view = Some(list_outer);
        self.assembly_visual.proj_cards_inner = Some(cards_inner);
        self.assembly_visual.proj_inspector = Some(proj_insp);
        self.assembly_visual.proj_search_input = Some(search_inp);
        self.assembly_visual.btn_proj_new = Some(btn_new);
        self.assembly_visual.btn_proj_legacy_list = Some(btn_adv_list);

        // ---- Mode B: Assembly Project Octos Workspace ----
        let ws_outer = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Right align:Align{x:0.5 y:0.0} visible:false}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let ws_view = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill{max:1440.0} height:Fill flow:Down spacing:12 padding:Inset{left:16 right:16 top:4 bottom:8}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let ws_bar = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.ContextBreadcrumbBar{flow:Right{wrap:true}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let ws_back = a_btn(cx, self.tr("← 返回装配项目列表", "← Back to Projects"), false);
        let ws_title = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Title{width:Fit text:""}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let mut ws_octos = a_lbl(cx, "", true);
        script_apply_eval!(cx, ws_octos, { width: mod.turtle.Fit max_lines: 2 });
        let ws_estop = a_estop_btn(cx, self.tr("■ 急停已锁存 · 解除急停", "■ E-STOP LATCHED · Rearm"));
        ws_estop.set_visible(cx, false);
        let ws_adv = a_btn(cx, self.tr("底层构件台账", "Component Ledger"), false);
        Self::append(cx, &ws_bar, "assembly_ws_btn_back", ws_back.clone());
        Self::append(cx, &ws_bar, "assembly_ws_title", ws_title.clone());
        Self::append(cx, &ws_bar, "assembly_ws_octos_status", ws_octos.clone());
        Self::append(cx, &ws_bar, "assembly_ws_btn_estop", ws_estop.clone());
        Self::append(cx, &ws_bar, "assembly_ws_btn_advanced", ws_adv.clone());
        Self::append(cx, &ws_view, "assembly_ws_top_bar", ws_bar);

        let pipeline_strip = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Down}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &ws_view, "assembly_ws_pipeline_strip", pipeline_strip.clone());

        let split = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Right spacing:16}
            });
            WidgetRef::script_from_value(vm, v)
        });

        // Left config column (48%, min 400px)
        let left_scroll = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                ScrollYView{width:Fill{weight:48.0} min_width:400.0 height:Fill flow:Down
                    assembly_ws_left_col:=View{width:Fill height:Fit flow:Down spacing:10 padding:Inset{right:8}}
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        let left = left_scroll.widget(cx, ids!(assembly_ws_left_col));

        // Card 1: Robot & Scene binding
        let bind_card = a_card(cx);
        a_append_lbl(
            cx,
            &bind_card,
            "assembly_ws_bind_hdr",
            self.tr("1. 机器人与场景绑定", "1. Robot & Scene Binding"),
            false,
        );
        a_append_lbl(cx, &bind_card, "assembly_ws_robot_lbl", self.tr("机器人", "Robot"), true);
        let robot_pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:Fill}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &bind_card, "assembly_ws_robot_pick", robot_pick.clone());
        let robot_hint = a_lbl(cx, "", true);
        Self::append(cx, &bind_card, "assembly_ws_robot_hint", robot_hint.clone());
        a_append_lbl(cx, &bind_card, "assembly_ws_scene_lbl", self.tr("场景与仿真后端", "Scene & Simulator"), true);
        let scene_pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:Fill}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &bind_card, "assembly_ws_scene_pick", scene_pick.clone());
        let scene_hint = a_lbl(cx, "", true);
        Self::append(cx, &bind_card, "assembly_ws_scene_hint", scene_hint.clone());
        Self::append(cx, &left, "assembly_ws_bind_card", bind_card);

        // Card 2: 3 Whole-body skill slots
        let slots_card = a_card(cx);
        a_append_lbl(
            cx,
            &slots_card,
            "assembly_ws_slots_hdr",
            self.tr("2. 全身三槽位技能", "2. Whole-Body Skill Slots"),
            false,
        );
        let slot_labels = [
            self.tr("走路 RL (Locomotion)", "Locomotion RL"),
            self.tr("定位导航 (Navigation)", "Navigation"),
            self.tr("双臂抓取 (Manipulation)", "Manipulation"),
        ];
        let mut slot_picks: [Option<WidgetRef>; 3] = [None, None, None];
        for (i, sl) in slot_labels.into_iter().enumerate() {
            a_append_lbl(cx, &slots_card, &format!("assembly_ws_slot_lbl_{i}"), sl, true);
            let sp = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Pick{width:Fill}
                });
                WidgetRef::script_from_value(vm, v)
            });
            Self::append(cx, &slots_card, &format!("assembly_ws_slot_pick_{i}"), sp.clone());
            slot_picks[i] = Some(sp);
        }
        let slot_btn_row = a_wrap_row(cx, 6.0);
        let btn_activate = a_btn(
            cx,
            self.tr("加载场景并激活技能", "Load Scene & Skills"),
            false,
        );
        let btn_save = a_btn(cx, self.tr("保存装配项目", "Save Project"), true);
        Self::append(cx, &slot_btn_row, "assembly_ws_btn_activate", btn_activate.clone());
        Self::append(cx, &slot_btn_row, "assembly_ws_btn_save", btn_save.clone());
        Self::append(cx, &slots_card, "assembly_ws_slot_btns", slot_btn_row);
        Self::append(cx, &left, "assembly_ws_slots_card", slots_card);

        // Card 3: Octos + local small LLM
        let llm_card = a_card(cx);
        a_append_lbl(
            cx,
            &llm_card,
            "assembly_ws_llm_hdr",
            self.tr("3. Octos + 本地小模型 (OpenAI 兼容)", "3. Octos + Local LLM (OpenAI-compat)"),
            false,
        );
        a_append_lbl(cx, &llm_card, "assembly_ws_ep_lbl", self.tr("模型服务端点 (Endpoint)", "Model Endpoint"), true);
        let ep_inp = a_input(cx, "http://127.0.0.1:11434/v1", 34.0, false);
        Self::append(cx, &llm_card, "assembly_ws_endpoint_input", ep_inp.clone());
        let llm_row = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right spacing:10 align:Align{y:0.0}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let model_col = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Down spacing:4}
            });
            WidgetRef::script_from_value(vm, v)
        });
        a_append_lbl(cx, &model_col, "assembly_ws_model_lbl", self.tr("模型 ID", "Model ID"), true);
        let model_inp = a_input(cx, "qwen2.5:3b-instruct", 34.0, false);
        Self::append(cx, &model_col, "assembly_ws_model_input", model_inp.clone());
        let env_col = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Down spacing:4}
            });
            WidgetRef::script_from_value(vm, v)
        });
        a_append_lbl(
            cx,
            &env_col,
            "assembly_ws_env_lbl",
            self.tr("凭据环境变量名（限 DOROBOT_VLM_*）", "API Key Env (DOROBOT_VLM_*)"),
            true,
        );
        let env_inp = a_input(cx, "DOROBOT_VLM_API_KEY", 34.0, false);
        Self::append(cx, &env_col, "assembly_ws_apikey_env_input", env_inp.clone());
        Self::append(cx, &llm_row, "assembly_ws_model_col", model_col);
        Self::append(cx, &llm_row, "assembly_ws_env_col", env_col);
        Self::append(cx, &llm_card, "assembly_ws_llm_row", llm_row);
        let probe_row = a_wrap_row(cx, 6.0);
        let btn_probe = a_btn(cx, self.tr("连通性测试", "Test Endpoint"), false);
        Self::append(cx, &probe_row, "assembly_ws_btn_probe_llm", btn_probe.clone());
        let probe_lbl = a_lbl(cx, "", true);
        Self::append(cx, &llm_card, "assembly_ws_probe_row", probe_row);
        Self::append(cx, &llm_card, "assembly_ws_llm_probe_lbl", probe_lbl.clone());
        Self::append(cx, &left, "assembly_ws_llm_card", llm_card);

        // Card 4: Read-only Sensor Bus (5 toggles)
        let sensor_card = a_card(cx);
        a_append_lbl(
            cx,
            &sensor_card,
            "assembly_ws_sensor_hdr",
            self.tr("4. 统一只读传感器总线", "4. Read-Only Sensor Bus"),
            false,
        );
        let sensor_names = [
            self.tr("位姿 / 里程计 (pose_odometry)", "Pose / Odometry"),
            self.tr("地图命名航点 (map_waypoints)", "Map Waypoints"),
            self.tr("多路相机关键帧 (camera_keyframes)", "Camera Keyframes"),
            self.tr("目标视觉检测 (object_detection)", "Object Detection"),
            self.tr("关节 / 夹爪 / 静止 (joint_gripper_stillness)", "Joints / Gripper / Stillness"),
        ];
        let mut sensor_checks: [Option<WidgetRef>; 5] = [None, None, None, None, None];
        let sensor_widgets: Vec<WidgetRef> = sensor_names
            .into_iter()
            .map(|sname| {
                let chk = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.CheckBox{width:Fill text:""}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                chk.set_text(cx, sname);
                chk.as_check_box().set_active(cx, true, Animate::No);
                chk
            })
            .collect();
        for (row_idx, chunk) in sensor_widgets.chunks(2).enumerate() {
            let row = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            for (offset, chk) in chunk.iter().enumerate() {
                let i = row_idx * 2 + offset;
                Self::append(cx, &row, &format!("assembly_ws_sensor_chk_{i}"), chk.clone());
                sensor_checks[i] = Some(chk.clone());
            }
            Self::append(cx, &sensor_card, &format!("assembly_ws_sensor_row_{row_idx}"), row);
        }
        Self::append(cx, &left, "assembly_ws_sensor_card", sensor_card);
        Self::append(cx, &split, "assembly_ws_left_scroll", left_scroll);

        // Right execution column (52%)
        let right = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill{weight:52.0} height:Fill flow:Down spacing:10}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let status_strip = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Down}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &right, "assembly_ws_status_strip", status_strip.clone());
        let run_card = a_card(cx);
        a_append_lbl(
            cx,
            &run_card,
            "assembly_ws_prompt_hdr",
            self.tr("自然语言调度指令", "Natural-Language Instruction"),
            false,
        );
        let prompt_inp = a_input(
            cx,
            self.tr(
                "例：先读取当前位姿与航点，导航到 pick_zone，确认静止后抓取红色方块",
                "e.g., query pose & waypoints, navigate to pick_zone, verify stillness, then grasp the red cube",
            ),
            108.0,
            true,
        );
        Self::append(cx, &run_card, "assembly_ws_prompt_input", prompt_inp.clone());
        let run_btns = a_wrap_row(cx, 8.0);
        let btn_run = a_btn(cx, self.tr("下发自然语言指令", "Run Instruction"), true);
        let btn_cancel = a_btn(cx, self.tr("中断当前回合", "Cancel Turn"), false);
        Self::append(cx, &run_btns, "assembly_ws_btn_run", btn_run.clone());
        Self::append(cx, &run_btns, "assembly_ws_btn_cancel", btn_cancel.clone());
        Self::append(cx, &run_card, "assembly_ws_run_btns", run_btns);
        let trace_lbl = a_lbl(cx, "", true);
        Self::append(cx, &run_card, "assembly_ws_trace_lbl", trace_lbl.clone());
        Self::append(cx, &right, "assembly_ws_run_card", run_card);

        let rec_scroll = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                ScrollYView{width:Fill height:Fill flow:Down
                    assembly_ws_rec_inner:=View{width:Fill height:Fit flow:Down spacing:10}
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        let rec_inner = rec_scroll.widget(cx, ids!(assembly_ws_rec_inner));
        let mut rec_card = a_card(cx);
        script_apply_eval!(cx, rec_card, { min_height: 240.0 });
        a_append_lbl(
            cx,
            &rec_card,
            "assembly_ws_rec_hdr",
            self.tr("规划与工具调用记录", "Plan & Tool Call Log"),
            false,
        );
        let receipts_lbl = a_lbl(cx, "", true);
        Self::append(cx, &rec_card, "assembly_ws_receipts_lbl", receipts_lbl.clone());
        Self::append(cx, &rec_inner, "assembly_ws_rec_card", rec_card);

        let bus_card = style::make_web_subcard(cx, light);
        a_append_lbl(
            cx,
            &bus_card,
            "assembly_ws_bus_hdr",
            self.tr("解耦控制总线 · RNC/1 & robot_gate", "Decoupled Control Bus · RNC/1 & robot_gate"),
            false,
        );
        let bus_lbl = a_lbl(cx, "", true);
        Self::append(cx, &bus_card, "assembly_ws_control_bus_lbl", bus_lbl.clone());
        Self::append(cx, &rec_inner, "assembly_ws_bus_card", bus_card);

        Self::append(cx, &right, "assembly_ws_rec_scroll", rec_scroll);
        Self::append(cx, &split, "assembly_ws_right_col", right);
        Self::append(cx, &ws_view, "assembly_ws_split", split);
        Self::append(cx, &ws_outer, "assembly_ws_frame", ws_view);
        Self::append(cx, &master_body, "assembly_proj_ws_view", ws_outer.clone());

        self.assembly_visual.proj_ws_view = Some(ws_outer);
        self.assembly_visual.ws_title_lbl = Some(ws_title);
        self.assembly_visual.ws_octos_status_lbl = Some(ws_octos);
        self.assembly_visual.ws_robot_pick = Some(robot_pick);
        self.assembly_visual.ws_robot_hint_lbl = Some(robot_hint);
        self.assembly_visual.ws_scene_pick = Some(scene_pick);
        self.assembly_visual.ws_scene_hint_lbl = Some(scene_hint);
        self.assembly_visual.ws_slot_picks = slot_picks;
        self.assembly_visual.ws_endpoint_input = Some(ep_inp);
        self.assembly_visual.ws_model_input = Some(model_inp);
        self.assembly_visual.ws_apikey_env_input = Some(env_inp);
        self.assembly_visual.ws_llm_probe_lbl = Some(probe_lbl);
        self.assembly_visual.ws_sensor_checks = sensor_checks;
        self.assembly_visual.ws_prompt_input = Some(prompt_inp);
        self.assembly_visual.ws_btn_back = Some(ws_back);
        self.assembly_visual.ws_btn_save = Some(btn_save);
        self.assembly_visual.ws_btn_activate_skills = Some(btn_activate);
        self.assembly_visual.ws_btn_probe_llm = Some(btn_probe);
        self.assembly_visual.ws_btn_run_nl = Some(btn_run);
        self.assembly_visual.ws_btn_cancel = Some(btn_cancel);
        self.assembly_visual.ws_btn_estop = Some(ws_estop);
        self.assembly_visual.ws_btn_advanced = Some(ws_adv);
        self.assembly_visual.ws_trace_lbl = Some(trace_lbl);
        self.assembly_visual.ws_receipts_lbl = Some(receipts_lbl);
        self.assembly_visual.ws_control_bus_lbl = Some(bus_lbl);
        self.assembly_visual.ws_pipeline_strip = Some(pipeline_strip);
        self.assembly_visual.ws_status_strip = Some(status_strip);
        self.theme = None;
    }

    pub(super) fn sync_assembly_project_hub(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        use dorobot_studio_core::whole_body::CapabilitySlot;
        let is_ws = matches!(
            self.assembly_visual.project_view_mode,
            AssemblyViewMode::ProjectWorkspace { .. }
        );
        if let Some(lv) = &self.assembly_visual.proj_list_view {
            lv.set_visible(cx, !is_ws);
        }
        if let Some(wv) = &self.assembly_visual.proj_ws_view {
            wv.set_visible(cx, is_ws);
        }

        if !is_ws {
            let query = self
                .assembly_visual
                .proj_search_input
                .as_ref()
                .map(|w| w.text().trim().to_ascii_lowercase())
                .unwrap_or_default();
            let mut entries: Vec<AssemblyProject> =
                s.resources.assembly_projects.values().cloned().collect();
            entries.sort_by_key(|p| {
                (
                    s.resources
                        .archived_assembly_projects
                        .contains(&p.meta.reference.key()),
                    !p.builtin_sample,
                    p.meta.reference.key(),
                )
            });
            if !query.is_empty() {
                entries.retain(|p| {
                    p.meta.reference.key().to_ascii_lowercase().contains(&query)
                        || p.meta.name.to_ascii_lowercase().contains(&query)
                        || p.meta.description.to_ascii_lowercase().contains(&query)
                });
            }
            let light = style::theme_key(cx, &self.root).0;
            let inspected_key = self.assembly_visual.inspected_project.as_ref().map(ResourceRef::key);
            let sig = format!(
                "{}|{}|{light}|{inspected_key:?}|{:?}|{}",
                self.en,
                query,
                entries
                    .iter()
                    .map(|p| (
                        p.meta.reference.key(),
                        p.meta.name.clone(),
                        p.skill_slots.len(),
                        p.llm.model.clone(),
                        p.llm.base_url.clone(),
                        s.resources
                            .archived_assembly_projects
                            .contains(&p.meta.reference.key()),
                    ))
                    .collect::<Vec<_>>(),
                s.resources.scenes.len()
            );
            if sig != self.assembly_visual.proj_list_sig {
                self.assembly_visual.proj_list_sig = sig;
                self.assembly_visual.proj_inspect_btns.clear();
                self.assembly_visual.proj_open_btns.clear();
                self.assembly_visual.proj_clone_btns.clear();
                self.assembly_visual.proj_arch_btns.clear();
                self.assembly_visual.proj_del_btns.clear();
                let Some(inner) = self.assembly_visual.proj_cards_inner.clone() else {
                    return;
                };
                style::clear_web_children(cx, &inner);
                if entries.is_empty() {
                    a_append_lbl(
                        cx,
                        &inner,
                        "assembly_proj_empty",
                        self.tr(
                            "暂无匹配的装配项目。点击右上角「+ 新建装配项目」。",
                            "No matching assembly projects. Click \"+ New Project\".",
                        ),
                        true,
                    );
                }
                let needs_fleet = entries
                    .iter()
                    .any(|p| matches!(p.robot, AssemblyRobotBinding::PhysicalFleet { .. }));
                let fleet = if needs_fleet {
                    dorobot_studio_core::fleet_registry::RobotFleetRegistry::load_default_cached()
                } else {
                    dorobot_studio_core::fleet_registry::RobotFleetRegistry::default()
                };
                let mut inspected_visible = false;
                let mut proj_cards: Vec<WidgetRef> = Vec::new();
                for (i, proj) in entries.into_iter().enumerate() {
                    let key = proj.meta.reference.key();
                    let archived = s.resources.archived_assembly_projects.contains(&key);
                    let is_insp = inspected_key.as_deref() == Some(key.as_str());
                    if is_insp {
                        inspected_visible = true;
                    }
                    let card = style::make_web_surface_card(cx, is_insp, light);
                    let hdr = cx.with_vm(|vm| {
                        let v = script_eval!(vm, {
                            use mod.prelude.widgets.* use mod.widgets.*
                            View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
                        });
                        WidgetRef::script_from_value(vm, v)
                    });
                    let title_lbl = cx.with_vm(|vm| {
                        let v = script_eval!(vm, {
                            use mod.prelude.widgets.* use mod.widgets.*
                            mod.widgets.robotics.Title{width:Fill max_lines:1 text_overflow:Ellipsis text:""}
                        });
                        WidgetRef::script_from_value(vm, v)
                    });
                    title_lbl.set_text(cx, &proj.meta.name);
                    let st_chip = cx.with_vm(|vm| {
                        let v = script_eval!(vm, {
                            use mod.prelude.widgets.* use mod.widgets.*
                            mod.widgets.robotics.StatusChip{}
                        });
                        WidgetRef::script_from_value(vm, v)
                    });
                    let (st_txt, st_tone) = if archived {
                        (self.tr("已归档", "Archived"), 0)
                    } else if proj.builtin_sample {
                        (self.tr("内置示例", "Sample"), 0)
                    } else {
                        (self.tr("就绪", "Ready"), 1)
                    };
                    style::set_chip_tone(cx, &st_chip, st_txt, light, st_tone);
                    Self::append(cx, &hdr, &format!("assembly_pc_title_{i}"), title_lbl);
                    Self::append(cx, &hdr, &format!("assembly_pc_chip_{i}"), st_chip);
                    Self::append(cx, &card, &format!("assembly_pc_hdr_{i}"), hdr);
                    let robot_str = match &proj.robot {
                        AssemblyRobotBinding::SimDevice { device } => {
                            format!("{} {}", self.tr("仿真", "Sim"), device.key())
                        }
                        AssemblyRobotBinding::PhysicalFleet { robot_id, .. } => {
                            let verified = fleet
                                .robots
                                .iter()
                                .find(|r| r.robot_id == *robot_id)
                                .is_some_and(|r| r.confirmed_mac.is_some());
                            if verified {
                                format!("{} {robot_id} (R1)", self.tr("实机", "Real"))
                            } else {
                                format!("{} {robot_id} (WAIT)", self.tr("实机", "Real"))
                            }
                        }
                    };
                    let sim_lbl = s
                        .resources
                        .scenes
                        .get(&proj.scene.key())
                        .map(|sc| sc.simulator.label())
                        .unwrap_or("?");
                    let sensor_cnt = [
                        proj.sensor_bus.pose_odometry,
                        proj.sensor_bus.map_waypoints,
                        proj.sensor_bus.camera_keyframes,
                        proj.sensor_bus.object_detection,
                        proj.sensor_bus.joint_gripper_stillness,
                    ]
                    .into_iter()
                    .filter(|b| *b)
                    .count();
                    let tags = cx.with_vm(|vm| {
                        let v = script_eval!(vm, {
                            use mod.prelude.widgets.* use mod.widgets.*
                            View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}}
                        });
                        WidgetRef::script_from_value(vm, v)
                    });
                    let mc = crate::web_kit::make_mono_chip(cx, &key, light);
                    let ot_sim = crate::web_kit::make_outline_tag(cx, sim_lbl, light);
                    let ot_slot = crate::web_kit::make_outline_tag(
                        cx,
                        &format!("{}: {}/3", self.tr("槽位", "Slots"), proj.skill_slots.len()),
                        light,
                    );
                    let ot_llm = crate::web_kit::make_outline_tag(cx, &proj.llm.model, light);
                    Self::append(cx, &tags, &format!("assembly_pc_id_{i}"), mc);
                    Self::append(cx, &tags, &format!("assembly_pc_sim_{i}"), ot_sim);
                    Self::append(cx, &tags, &format!("assembly_pc_slot_{i}"), ot_slot);
                    Self::append(cx, &tags, &format!("assembly_pc_llm_{i}"), ot_llm);
                    Self::append(cx, &card, &format!("assembly_pc_tags_{i}"), tags);
                    let summary = format!(
                        "{}: {robot_str}  ·  {}: {}  ·  {}: {sensor_cnt}/5",
                        self.tr("机器人", "Robot"),
                        self.tr("场景", "Scene"),
                        proj.scene.key(),
                        self.tr("传感器", "Sensors"),
                    );
                    a_append_lbl(
                        cx,
                        &card,
                        &format!("assembly_pc_meta_{i}"),
                        &summary,
                        true,
                    );
                    let hl = crate::web_kit::make_web_hairline(cx, light);
                    Self::append(cx, &card, &format!("assembly_pc_hl_{i}"), hl);
                    let row = a_wrap_row(cx, 6.0);
                    let b_open = a_btn(
                        cx,
                        self.tr("进入项目并执行", "Open & Run"),
                        true,
                    );
                    let b_insp = a_btn(cx, self.tr("查看详情", "Inspect"), false);
                    let b_clone = a_ghost_btn(cx, self.tr("克隆", "Clone"));
                    let b_arch = a_ghost_btn(
                        cx,
                        if archived {
                            self.tr("取消归档", "Unarchive")
                        } else {
                            self.tr("归档", "Archive")
                        },
                    );
                    let b_del = a_soft_danger_btn(cx, self.tr("删除", "Delete"));
                    Self::append(cx, &row, &format!("assembly_pc_open_{i}"), b_open.clone());
                    Self::append(cx, &row, &format!("assembly_pc_insp_{i}"), b_insp.clone());
                    Self::append(cx, &row, &format!("assembly_pc_clone_{i}"), b_clone.clone());
                    Self::append(cx, &row, &format!("assembly_pc_arch_{i}"), b_arch.clone());
                    Self::append(cx, &row, &format!("assembly_pc_del_{i}"), b_del.clone());
                    Self::append(cx, &card, &format!("assembly_pc_btns_{i}"), row);
                    proj_cards.push(card);

                    self.assembly_visual
                        .proj_inspect_btns
                        .push((b_insp, proj.meta.reference.clone()));
                    self.assembly_visual
                        .proj_open_btns
                        .push((b_open, proj.meta.reference.clone()));
                    self.assembly_visual
                        .proj_clone_btns
                        .push((b_clone, proj.meta.reference.clone()));
                    self.assembly_visual
                        .proj_arch_btns
                        .push((b_arch, proj.meta.reference.clone()));
                    self.assembly_visual
                        .proj_del_btns
                        .push((b_del, proj.meta.reference.clone()));
                }
                if !proj_cards.is_empty() {
                    crate::web_kit::rebuild_web_grid(cx, &inner, proj_cards, 2, 14.0);
                }
                if self.assembly_visual.inspected_project.is_some() && !inspected_visible {
                    self.assembly_visual.inspected_project = None;
                }
                self.rebuild_assembly_project_inspector(cx, s);
                self.theme = None;
            }
            return;
        }

        let AssemblyViewMode::ProjectWorkspace { project: proj_ref } =
            self.assembly_visual.project_view_mode.clone()
        else {
            return;
        };
        let proj_key = proj_ref.key();
        if self.assembly_visual.editing_project_key.as_deref() != Some(&proj_key) {
            self.assembly_visual.invalidate_activation();
            if let Some(found) = s.resources.assembly_projects.get(&proj_key).cloned() {
                self.assembly_visual.editing_project = Some(found);
                self.assembly_visual.editing_project_key = Some(proj_key.clone());
                self.assembly_visual.ws_opts_sig.clear();
            }
        }
        let Some(proj) = self.assembly_visual.editing_project.clone() else {
            return;
        };
        if let Some(tl) = &self.assembly_visual.ws_title_lbl {
            tl.set_text(
                cx,
                &format!("{} ({})", proj.meta.name, proj.meta.reference.key()),
            );
        }
        let octos_root = dorobot_studio_core::runtime::root();
        let octos = dorobot_studio_core::whole_body::probe_octos_runtime(&octos_root);
        if let Some(ol) = &self.assembly_visual.ws_octos_status_lbl {
            let compact_bin =
                crate::style::compact_display_path(&octos.binary_path, &octos_root, self.en);
            let txt = if octos.available {
                format!("Octos ✓ {compact_bin}")
            } else {
                format!(
                    "Octos {} ({compact_bin})",
                    self.tr("产物缺失", "missing"),
                )
            };
            ol.set_text(cx, &txt);
        }
        if let Some(estop_btn) = &self.assembly_visual.ws_btn_estop {
            // Canonical E-STOP lives exclusively in the fixed Tier-1 plugin header slot
            // (`robotics_global_estop`) and only appears while an active control session runs.
            estop_btn.set_visible(cx, false);
        }

        let fleet = dorobot_studio_core::fleet_registry::RobotFleetRegistry::load_default_cached();
        let opts_sig = format!(
            "{}|{}|{:?}|{:?}|{:?}|{:?}",
            proj_key,
            self.en,
            s.resources.devices.keys().collect::<Vec<_>>(),
            fleet
                .robots
                .iter()
                .map(|r| (&r.robot_id, r.confirmed_mac.is_some()))
                .collect::<Vec<_>>(),
            s.resources
                .scenes
                .iter()
                .map(|(k, sc)| (k, sc.simulator))
                .collect::<Vec<_>>(),
            s.resources.skill_instances.keys().collect::<Vec<_>>()
        );
        if opts_sig != self.assembly_visual.ws_opts_sig {
            self.assembly_visual.ws_opts_sig = opts_sig;
            let fallback_dev = s
                .resources
                .devices
                .values()
                .next()
                .map(|d| d.meta.reference.clone())
                .unwrap_or_else(|| ResourceRef {
                    id: "unitree_g1_23dof_dex1_sim".into(),
                    version: 1,
                });
            let mut r_opts = Vec::new();
            let mut r_labels = Vec::new();
            for dev in s.resources.devices.values() {
                r_opts.push(AssemblyRobotBinding::SimDevice {
                    device: dev.meta.reference.clone(),
                });
                r_labels.push(style::truncate_display_units(
                    &format!("[{}] {}", self.tr("仿真", "Sim"), dev.meta.name),
                    30,
                ));
            }
            for rec in &fleet.robots {
                let tag = if rec.confirmed_mac.is_some() {
                    "R1"
                } else {
                    "WAIT_DEVICE"
                };
                r_opts.push(AssemblyRobotBinding::PhysicalFleet {
                    robot_id: rec.robot_id.clone(),
                    fallback_device: fallback_dev.clone(),
                });
                r_labels.push(style::truncate_display_units(
                    &format!("[{}·{tag}] {}", self.tr("实机", "Real"), rec.display_name),
                    30,
                ));
            }
            let r_sel = r_opts.iter().position(|o| o == &proj.robot).unwrap_or(0);
            if let Some(pick) = &self.assembly_visual.ws_robot_pick {
                pick.as_drop_down().set_labels(cx, r_labels);
                pick.as_drop_down().set_selected_item(cx, r_sel);
            }
            self.assembly_visual.ws_robot_options = r_opts;

            let mut sc_opts = Vec::new();
            let mut sc_labels = Vec::new();
            for sc in s.resources.scenes.values() {
                sc_opts.push(sc.meta.reference.clone());
                sc_labels.push(style::truncate_display_units(
                    &format!("[{}] {}", sc.simulator.label(), sc.meta.name),
                    30,
                ));
            }
            let sc_sel = sc_opts.iter().position(|o| o == &proj.scene).unwrap_or(0);
            if let Some(pick) = &self.assembly_visual.ws_scene_pick {
                pick.as_drop_down().set_labels(cx, sc_labels);
                pick.as_drop_down().set_selected_item(cx, sc_sel);
            }
            self.assembly_visual.ws_scene_options = sc_opts;

            let slots = [
                CapabilitySlot::Locomotion,
                CapabilitySlot::Navigation,
                CapabilitySlot::Manipulation,
            ];
            for (i, slot) in slots.into_iter().enumerate() {
                let mut opts: Vec<Option<ResourceRef>> = vec![None];
                let mut labels: Vec<String> = vec![self.tr("（未绑定）", "(Unbound)").into()];
                let mut all_skills: Vec<&SkillInstance> =
                    s.resources.skill_instances.values().collect();
                all_skills.sort_by_key(|sk| {
                    let profile = s
                        .resources
                        .skill_definitions
                        .get(&sk.definition.key())
                        .map(|d| d.contract.robot_profile.as_str())
                        .unwrap_or("");
                    let inferred =
                        CapabilitySlot::infer_from_profile_or_name(profile, &sk.meta.name);
                    (inferred != slot, sk.meta.reference.key())
                });
                for sk in all_skills {
                    let loaded = s.loaded_skills.contains_key(&sk.meta.reference.key());
                    let state_tag = if loaded {
                        self.tr("已加载", "loaded")
                    } else if s.resources.skill_is_enabled(&sk.meta.reference) {
                        self.tr("未加载", "unloaded")
                    } else {
                        self.tr("已禁用", "disabled")
                    };
                    opts.push(Some(sk.meta.reference.clone()));
                    labels.push(style::truncate_display_units(
                        &format!("{} · {state_tag}", sk.meta.name),
                        30,
                    ));
                }
                let bound = proj
                    .skill_slots
                    .iter()
                    .find(|b| b.slot == slot)
                    .map(|b| &b.skill);
                let sel = bound
                    .and_then(|b| opts.iter().position(|o| o.as_ref() == Some(b)))
                    .unwrap_or(0);
                if let Some(pick) = &self.assembly_visual.ws_slot_picks[i] {
                    pick.as_drop_down().set_labels(cx, labels);
                    pick.as_drop_down().set_selected_item(cx, sel);
                }
                self.assembly_visual.ws_slot_options[i] = opts;
            }

            if let Some(inp) = &self.assembly_visual.ws_endpoint_input {
                inp.set_text(cx, &proj.llm.base_url);
            }
            if let Some(inp) = &self.assembly_visual.ws_model_input {
                inp.set_text(cx, &proj.llm.model);
            }
            if let Some(inp) = &self.assembly_visual.ws_apikey_env_input {
                inp.set_text(cx, proj.llm.api_key_env.as_deref().unwrap_or(""));
            }
            let flags = [
                proj.sensor_bus.pose_odometry,
                proj.sensor_bus.map_waypoints,
                proj.sensor_bus.camera_keyframes,
                proj.sensor_bus.object_detection,
                proj.sensor_bus.joint_gripper_stillness,
            ];
            for (i, f) in flags.into_iter().enumerate() {
                if let Some(chk) = &self.assembly_visual.ws_sensor_checks[i] {
                    chk.as_check_box().set_active(cx, f, Animate::No);
                }
            }
            if let Some(inp) = &self.assembly_visual.ws_prompt_input {
                inp.set_text(cx, &proj.default_prompt);
            }
            self.assembly_visual.ws_slots_sig.clear();
        }
        // R-12: refresh slot dropdown loaded/unloaded badges immediately when `s.loaded_skills` changes
        // without clobbering unsaved text inputs or robot/scene selections.
        let mut loaded_keys: Vec<&str> = s.loaded_skills.keys().map(String::as_str).collect();
        loaded_keys.sort_unstable();
        let slots_sig = format!(
            "{proj_key}|{}|{:?}|{:?}",
            self.en,
            s.resources.skill_instances.keys().collect::<Vec<_>>(),
            loaded_keys
        );
        if slots_sig != self.assembly_visual.ws_slots_sig {
            self.assembly_visual.ws_slots_sig = slots_sig;
            let slots = [
                CapabilitySlot::Locomotion,
                CapabilitySlot::Navigation,
                CapabilitySlot::Manipulation,
            ];
            for (i, slot) in slots.into_iter().enumerate() {
                let Some(pick) = &self.assembly_visual.ws_slot_picks[i] else {
                    continue;
                };
                let prev_idx = pick.as_drop_down().selected_item();
                let prev_ref = self.assembly_visual.ws_slot_options[i]
                    .get(prev_idx)
                    .cloned()
                    .flatten();
                let mut opts: Vec<Option<ResourceRef>> = vec![None];
                let mut labels: Vec<String> = vec![self.tr("（未绑定）", "(Unbound)").into()];
                let mut all_skills: Vec<&SkillInstance> =
                    s.resources.skill_instances.values().collect();
                all_skills.sort_by_key(|sk| {
                    let profile = s
                        .resources
                        .skill_definitions
                        .get(&sk.definition.key())
                        .map(|d| d.contract.robot_profile.as_str())
                        .unwrap_or("");
                    let inferred =
                        CapabilitySlot::infer_from_profile_or_name(profile, &sk.meta.name);
                    (inferred != slot, sk.meta.reference.key())
                });
                for sk in all_skills {
                    let loaded = s.loaded_skills.contains_key(&sk.meta.reference.key());
                    let state_tag = if loaded {
                        self.tr("已加载", "loaded")
                    } else if s.resources.skill_is_enabled(&sk.meta.reference) {
                        self.tr("未加载", "unloaded")
                    } else {
                        self.tr("已禁用", "disabled")
                    };
                    opts.push(Some(sk.meta.reference.clone()));
                    labels.push(style::truncate_display_units(
                        &format!("{} · {state_tag}", sk.meta.name),
                        30,
                    ));
                }
                let sel = prev_ref
                    .as_ref()
                    .or_else(|| {
                        proj.skill_slots
                            .iter()
                            .find(|b| b.slot == slot)
                            .map(|b| &b.skill)
                    })
                    .and_then(|b| opts.iter().position(|o| o.as_ref() == Some(b)))
                    .unwrap_or(0);
                pick.as_drop_down().set_labels(cx, labels);
                pick.as_drop_down().set_selected_item(cx, sel);
                self.assembly_visual.ws_slot_options[i] = opts;
            }
        }

        if let Some(rh) = &self.assembly_visual.ws_robot_hint_lbl {
            let txt = match &proj.robot {
                AssemblyRobotBinding::SimDevice { device } => format!(
                    "{}: {}",
                    self.tr("仿真本体", "Sim robot"),
                    device.key()
                ),
                AssemblyRobotBinding::PhysicalFleet { robot_id, .. } => {
                    let verified = fleet
                        .robots
                        .iter()
                        .find(|r| r.robot_id == *robot_id)
                        .is_some_and(|r| r.confirmed_mac.is_some());
                    if verified {
                        format!("R1 {}: {robot_id} (WAIT_DEVICE)", self.tr("已核验", "verified"))
                    } else {
                        format!(
                            "WAIT_DEVICE: {} {robot_id}",
                            self.tr("实体机尚未通过 R1 MAC 核验，禁止实机下发", "Physical robot lacks R1 MAC verification; dispatch blocked")
                        )
                    }
                }
            };
            rh.set_text(cx, &txt);
        }
        if let Some(sh) = &self.assembly_visual.ws_scene_hint_lbl {
            if let Some(sc) = s.resources.scenes.get(&proj.scene.key()) {
                let p = sc.robot_initial_pose.position;
                sh.set_text(
                    cx,
                    &format!(
                        "{}: {} · pose=[{:.2}, {:.2}, {:.2}]m",
                        self.tr("仿真后端", "Simulator"),
                        sc.simulator.label(),
                        p[0],
                        p[1],
                        p[2]
                    ),
                );
            } else {
                sh.set_text(cx, self.tr("场景引用缺失", "Missing scene reference"));
            }
        }
        if let Some(pl) = &self.assembly_visual.ws_llm_probe_lbl {
            let status_txt = if self.assembly_visual.llm_probe_status.is_empty() {
                self.tr("待测试（非回环地址强制 HTTPS，仅允许 DOROBOT_VLM_* 变量名）", "Not probed yet (non-loopback requires HTTPS; DOROBOT_VLM_* env names only)").to_string()
            } else {
                self.assembly_visual.llm_probe_status.clone()
            };
            pl.set_text(cx, &status_txt);
        }

        let agent_ref = Self::ws_backing_agent_ref(&proj);
        let candidate_req = self.ws_build_agent_job_request(s, &proj, JobOperation::TestAgent, None);
        let receipt_ready = super::validation_receipt(s, &candidate_req).is_some();
        let scene_loaded = s.loaded_scene.as_ref() == Some(&proj.scene);
        let loaded_cnt = proj
            .skill_slots
            .iter()
            .filter(|b| s.loaded_skills.contains_key(&b.skill.key()))
            .count();
        let total_slots = proj.skill_slots.len();
        let light = style::theme_key(cx, &self.root).0;
        let slot_loaded = |slot: CapabilitySlot| -> bool {
            proj.skill_slots
                .iter()
                .find(|b| b.slot == slot)
                .is_some_and(|b| s.loaded_skills.contains_key(&b.skill.key()))
        };
        let loco_ok = slot_loaded(CapabilitySlot::Locomotion);
        let nav_ok = slot_loaded(CapabilitySlot::Navigation);
        let manip_ok = slot_loaded(CapabilitySlot::Manipulation);
        let activating = self.assembly_visual.ws_activation_in_flight_op.is_some();
        let pipe_sig = format!("{light}|{}|{scene_loaded}|{loco_ok}|{nav_ok}|{manip_ok}|{receipt_ready}|{activating}", self.en);
        if pipe_sig != self.assembly_visual.ws_pipeline_sig {
            self.assembly_visual.ws_pipeline_sig = pipe_sig;
            if let Some(p_strip) = self.assembly_visual.ws_pipeline_strip.clone() {
                let steps = [
                    (self.tr("1. 加载三维场景", "1. Load Scene"), scene_loaded),
                    (self.tr("2. 挂载全身移动", "2. Locomotion"), loco_ok),
                    (self.tr("3. 挂载导航规划", "3. Navigation"), nav_ok),
                    (self.tr("4. 挂载精细抓取", "4. Manipulation"), manip_ok),
                    (self.tr("5. 校验并就绪 Octos", "5. Validate Octos"), receipt_ready),
                ];
                let mut step_cards = Vec::with_capacity(5);
                for (si, (label, done)) in steps.into_iter().enumerate() {
                    let card = style::make_web_surface_card(cx, done, light);
                    a_append_lbl(cx, &card, &format!("asm_pipe_lbl_{si}"), label, false);
                    let chip = cx.with_vm(|vm| {
                        let v = script_eval!(vm, {
                            use mod.prelude.widgets.* use mod.widgets.*
                            mod.widgets.robotics.StatusChip{}
                        });
                        WidgetRef::script_from_value(vm, v)
                    });
                    let (ctext, ctone) = if done {
                        (self.tr("已就绪", "Ready"), 1u8)
                    } else if activating {
                        (self.tr("激活中", "Activating"), 2u8)
                    } else {
                        (self.tr("待激活", "Pending"), 0u8)
                    };
                    style::set_chip_tone(cx, &chip, ctext, light, ctone);
                    Self::append(cx, &card, &format!("asm_pipe_chip_{si}"), chip);
                    step_cards.push(card);
                }
                crate::web_kit::rebuild_web_grid(cx, &p_strip, step_cards, 5, 10.0);
                style::apply_theme(cx, &p_strip, light);
            }
        }
        let status_sig = format!("{light}|{}|{scene_loaded}|{loaded_cnt}|{total_slots}|{receipt_ready}", self.en);
        if status_sig != self.assembly_visual.ws_status_strip_sig {
            self.assembly_visual.ws_status_strip_sig = status_sig;
            if let Some(st_strip) = self.assembly_visual.ws_status_strip.clone() {
                use crate::web_kit::{
                    make_kpi_card, rebuild_web_grid, ICON_BOX_3D, ICON_LAYERS, ICON_SHIELD_CHECK,
                };
                let kpis = vec![
                    make_kpi_card(
                        cx,
                        self.tr("场景状态", "Scene"),
                        if scene_loaded { self.tr("已加载", "Loaded") } else { self.tr("未加载", "Unloaded") },
                        ICON_BOX_3D,
                        if scene_loaded { 3 } else { 5 },
                        light,
                    ),
                    make_kpi_card(
                        cx,
                        self.tr("已激活技能", "Active Skills"),
                        &format!("{loaded_cnt}/{total_slots}"),
                        ICON_LAYERS,
                        if total_slots > 0 && loaded_cnt == total_slots { 3 } else { 2 },
                        light,
                    ),
                    make_kpi_card(
                        cx,
                        self.tr("校验结果", "Validation"),
                        if receipt_ready { self.tr("已通过", "Passed") } else { self.tr("待校验", "Pending") },
                        ICON_SHIELD_CHECK,
                        if receipt_ready { 3 } else { 5 },
                        light,
                    ),
                ];
                rebuild_web_grid(cx, &st_strip, kpis, 3, 10.0);
            }
        }
        let preflight = format!(
            "{}: {}  ·  {}: {loaded_cnt}/{total_slots}  ·  {}: {}",
            self.tr("场景", "Scene"),
            if scene_loaded {
                self.tr("已加载", "loaded")
            } else {
                self.tr("未加载", "unloaded")
            },
            self.tr("技能", "Skills"),
            self.tr("校验结果", "Validation"),
            if receipt_ready {
                self.tr("已通过", "ready")
            } else {
                self.tr("待校验", "pending")
            }
        );

        let job_opt = self
            .assembly_visual
            .ws_active_job_id
            .as_ref()
            .and_then(|id| s.jobs.get(id))
            .or_else(|| {
                s.jobs.values().rev().find(|j| {
                    j.request.operation == JobOperation::TestAgent
                        && j.request.agent.as_ref() == Some(&agent_ref)
                })
            });
        if let Some(tl) = &self.assembly_visual.ws_trace_lbl {
            let txt = match (self.assembly_visual.ws_banner_msg.is_empty(), job_opt) {
                (true, Some(j)) => {
                    format!("{}: {} ({})\n{preflight}", localize_job_phase(j.phase, self.en), outcome(j, self.en), j.id)
                }
                (true, None) => format!(
                    "{}\n{preflight}",
                    self.tr("就绪 · 请输入自然语言指令并点击下发", "Ready · Enter a natural-language instruction")
                ),
                (false, Some(j)) if j.phase == JobPhase::Running || j.phase == JobPhase::Failed => {
                    format!(
                        "{}\n{}: {} — {} ({})\n{preflight}",
                        self.assembly_visual.ws_banner_msg,
                        localize_job_phase(j.phase, self.en),
                        outcome(j, self.en),
                        j.message,
                        j.id
                    )
                }
                (false, _) => format!("{}\n{preflight}", self.assembly_visual.ws_banner_msg),
            };
            tl.set_text(cx, &txt);
        }
        if let Some(rl) = &self.assembly_visual.ws_receipts_lbl {
            let txt = match job_opt {
                Some(j) => {
                    let trace = format_agent_trace_receipts(j, self.en);
                    let reply = j
                        .evidence
                        .get("reply")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if !trace.is_empty() {
                        let mut out = trace;
                        if let Some(r) = reply {
                            out.push_str("\n\n");
                            out.push_str(self.tr("助手回复：", "Reply: "));
                            out.push_str(&clean_assistant_markdown_for_plain_label(r));
                        }
                        if j.phase == JobPhase::Failed && !j.message.trim().is_empty() {
                            out.push_str("\n");
                            out.push_str(self.tr("失败原因：", "Error: "));
                            out.push_str(&j.message);
                        }
                        out
                    } else if let Some(r) = reply {
                        let clean_r = clean_assistant_markdown_for_plain_label(r);
                        format!("{}: {}\n{clean_r}", outcome(j, self.en), j.message)
                    } else {
                        format!(
                            "{}: {}\n{}",
                            outcome(j, self.en),
                            j.message,
                            if octos.available { "" } else { &octos.build_command }
                        )
                    }
                }
                None => {
                    if octos.available {
                        self.tr("尚无工具调用记录。下发指令后将在此实时显示传感器查询与三槽位技能调用结果。", "No tool calls yet. Sensor queries and skill results will stream here after running an instruction.").into()
                    } else {
                        format!(
                            "{}\n{}: {}",
                            self.tr("Octos 运行时产物缺失（可先完成项目配置与 LLM 连通性测试）：", "Octos runtime binary missing (you can still configure and test LLM endpoint):"),
                            self.tr("构建命令", "Build command"),
                            octos.build_command
                        )
                    }
                }
            };
            rl.set_text(cx, &txt);
        }
        if let Some(bl) = &self.assembly_visual.ws_control_bus_lbl {
            let latched = self.is_any_estop_latched();
            let env_mode = if matches!(proj.robot, AssemblyRobotBinding::PhysicalFleet { .. }) {
                self.tr("实机 (ARP+Zenoh · WAIT_DEVICE)", "Real (ARP+Zenoh · WAIT_DEVICE)")
            } else {
                self.tr("仿真 (本地/DSIM)", "Sim (Local/DSIM)")
            };
            let latch_str = if latched {
                self.tr("急停锁存 RUN_LATCHED", "E-STOP RUN_LATCHED")
            } else {
                self.tr("单租约仲裁就绪（静止校验后原子切换）", "Single-lease arbiter ready (C3 stillness handoff)")
            };
            bl.set_text(
                cx,
                &format!("RNC/1 · robot_gate · {env_mode} · {latch_str}\n{preflight}"),
            );
        }
    }

    fn max_job_generation(s: &RoboticsSnapshot) -> u64 {
        s.jobs.values().map(|j| j.generation).max().unwrap_or(0)
    }

    fn is_benign_service_status(status: &str) -> bool {
        let t = status.trim();
        t.is_empty()
            || t.starts_with("Execution request recorded")
            || t.starts_with("Resource version saved")
            || t.starts_with("Skill ")
            || t.starts_with("Assembly project ")
            || t.starts_with("Studio robotics resource snapshot refreshed")
            || t.starts_with("Control request sent")
    }

    fn project_agent_config_matches(existing: &AssemblyProject, draft: &AssemblyProject) -> bool {
        existing.meta.name == draft.meta.name
            && existing.meta.description == draft.meta.description
            && existing.robot == draft.robot
            && existing.scene == draft.scene
            && existing.skill_slots == draft.skill_slots
            && existing.extra_skills == draft.extra_skills
            && existing.llm == draft.llm
            && existing.sensor_bus == draft.sensor_bus
    }

    fn start_assembly_activation_pipeline(
        &mut self,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
        proj: &AssemblyProject,
        auto_run_nl: bool,
    ) {
        if auto_run_nl && self.is_any_estop_latched() {
            self.assembly_visual.ws_banner_msg = self
                .tr(
                    "急停已锁存 (E_ESTOP_LATCHED)：请先完成复位确认再下发自然语言指令。",
                    "E-STOP is latched (E_ESTOP_LATCHED): confirm rearm before dispatching instructions.",
                )
                .into();
            self.assembly_visual.ws_banner_error = true;
            return;
        }
        let dev_id = match &proj.robot {
            AssemblyRobotBinding::SimDevice { device } => device.id.clone(),
            AssemblyRobotBinding::PhysicalFleet {
                fallback_device, ..
            } => fallback_device.id.clone(),
        };
        backend.dispatch(Intent::Robotics(RoboticsIntent::SaveAssemblyProject(
            proj.clone(),
        )));
        for bind in &proj.skill_slots {
            if !s.resources.skill_is_enabled(&bind.skill) {
                backend.dispatch(Intent::Robotics(RoboticsIntent::SetSkillEnabled {
                    skill_id: bind.skill.id.clone(),
                    enabled: true,
                }));
            }
        }
        let mut queue = std::collections::VecDeque::new();
        let need_scene = s.loaded_scene.as_ref() != Some(&proj.scene);
        if need_scene {
            queue.push_back(JobRequest {
                operation: JobOperation::LoadScene,
                task: None,
                scene: Some(proj.scene.clone()),
                model: None,
                dataset: None,
                skill: None,
                orchestration: None,
                robot_id: Some(dev_id.clone()),
                parameters: json!({}),
                agent: None,
            });
        }
        for bind in &proj.skill_slots {
            if need_scene || !s.loaded_skills.contains_key(&bind.skill.key()) {
                queue.push_back(JobRequest {
                    operation: JobOperation::LoadSkill,
                    task: bind.task.clone(),
                    scene: Some(proj.scene.clone()),
                    model: bind.model.clone(),
                    dataset: None,
                    skill: Some(bind.skill.clone()),
                    orchestration: None,
                    robot_id: Some(dev_id.clone()),
                    parameters: json!({"capability_slot": bind.slot.as_source_kind()}),
                    agent: None,
                });
            }
        }
        queue.push_back(self.ws_build_agent_job_request(
            s,
            proj,
            JobOperation::ValidateAgent,
            None,
        ));
        let total = queue.len();
        self.assembly_visual.ws_activation_queue = queue;
        self.assembly_visual.ws_activation_project_key = Some(proj.meta.reference.key());
        self.assembly_visual.ws_activation_total = total;
        self.assembly_visual.ws_activation_done = 0;
        self.assembly_visual.ws_activation_waiting_gen = Self::max_job_generation(s);
        self.assembly_visual.ws_activation_last_status_rev = s.revision;
        self.assembly_visual.ws_auto_run_nl_after_activation = auto_run_nl;
        if let Some(first) = self.assembly_visual.ws_activation_queue.pop_front() {
            let op = first.operation;
            self.assembly_visual.ws_activation_in_flight_op = Some(op);
            backend.dispatch(Intent::Robotics(RoboticsIntent::SubmitJob(first)));
            self.assembly_visual.ws_banner_msg = if self.en {
                format!("[1/{total}] Submitting {op:?}…")
            } else {
                format!("[1/{total}] 正在提交 {op:?}（场景/技能加载与配置校验）…")
            };
            self.assembly_visual.ws_banner_error = false;
        }
    }

    pub(super) fn pump_assembly_activation_queue(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if let Some(prev_gen) = self.assembly_visual.ws_pending_nl_gen {
            if let Some(job) = s
                .jobs
                .values()
                .filter(|j| {
                    j.generation > prev_gen && j.request.operation == JobOperation::TestAgent
                })
                .max_by_key(|j| j.generation)
            {
                self.assembly_visual.ws_active_job_id = Some(job.id.clone());
                self.assembly_visual.ws_pending_nl_gen = None;
                if job.phase == JobPhase::Failed {
                    let msg = format!(
                        "{}: {}",
                        self.tr("自然语言执行失败", "NL execution failed"),
                        job.message
                    );
                    self.assembly_visual.ws_banner_msg = msg.clone();
                    self.assembly_visual.ws_banner_error = true;
                    self.notice = msg;
                    self.notice_error = true;
                } else {
                    self.assembly_visual.ws_banner_msg.clear();
                    self.assembly_visual.ws_banner_error = false;
                }
            } else if s.revision > self.assembly_visual.ws_pending_nl_status_rev
                && !Self::is_benign_service_status(&s.status)
            {
                self.assembly_visual.ws_pending_nl_gen = None;
                let msg = format!(
                    "{}: {}",
                    self.tr("自然语言执行被拒绝", "NL execution rejected"),
                    s.status
                );
                self.assembly_visual.ws_banner_msg = msg.clone();
                self.assembly_visual.ws_banner_error = true;
                self.notice = msg;
                self.notice_error = true;
            }
        }

        let Some(op) = self.assembly_visual.ws_activation_in_flight_op else {
            return;
        };
        // Abort queued activation if user switched projects or any E-STOP (host/ARP/DSIM) latched.
        if self.is_any_estop_latched() {
            self.assembly_visual.invalidate_activation();
            let msg: String = self
                .tr(
                    "急停已锁存 (E_ESTOP_LATCHED)：已中止待执行的装配下发，请先完成复位确认。",
                    "E-STOP latched (E_ESTOP_LATCHED): aborted queued assembly dispatch; confirm rearm first.",
                )
                .into();
            self.assembly_visual.ws_banner_msg = msg.clone();
            self.assembly_visual.ws_banner_error = true;
            self.notice = msg;
            self.notice_error = true;
            return;
        }
        if self.assembly_visual.ws_activation_project_key.as_deref()
            != self.assembly_visual.editing_project_key.as_deref()
        {
            self.assembly_visual.invalidate_activation();
            return;
        }
        let found = s
            .jobs
            .values()
            .filter(|j| {
                j.generation > self.assembly_visual.ws_activation_waiting_gen
                    && j.request.operation == op
            })
            .max_by_key(|j| j.generation)
            .cloned();

        let Some(job) = found else {
            if s.revision > self.assembly_visual.ws_activation_last_status_rev
                && !Self::is_benign_service_status(&s.status)
            {
                self.assembly_visual.ws_activation_queue.clear();
                self.assembly_visual.ws_activation_in_flight_op = None;
                self.assembly_visual.ws_auto_run_nl_after_activation = false;
                let msg = format!(
                    "{} ({op:?}): {}",
                    self.tr("作业被拒绝", "Job rejected"),
                    s.status
                );
                self.assembly_visual.ws_banner_msg = msg.clone();
                self.assembly_visual.ws_banner_error = true;
                self.notice = msg;
                self.notice_error = true;
            }
            return;
        };

        let done = self.assembly_visual.ws_activation_done;
        let total = self.assembly_visual.ws_activation_total.max(1);
        if !job.phase.terminal() {
            self.assembly_visual.ws_banner_msg =
                format!("[{}/{total}] {op:?}: {}", done + 1, job.message);
            self.assembly_visual.ws_banner_error = false;
            return;
        }
        if matches!(
            job.phase,
            JobPhase::Failed | JobPhase::Cancelled | JobPhase::Unavailable
        ) {
            self.assembly_visual.ws_activation_queue.clear();
            self.assembly_visual.ws_activation_in_flight_op = None;
            self.assembly_visual.ws_auto_run_nl_after_activation = false;
            let msg = format!(
                "{} ({op:?}): {}",
                self.tr("激活失败", "Activation failed"),
                job.message
            );
            self.assembly_visual.ws_banner_msg = msg.clone();
            self.assembly_visual.ws_banner_error = true;
            self.notice = msg;
            self.notice_error = true;
            return;
        }
        // Completed
        if op == JobOperation::ValidateAgent
            && job
                .evidence
                .get("validation")
                .and_then(|v| v.get("valid"))
                .and_then(Value::as_bool)
                == Some(false)
        {
            let issues = job
                .evidence
                .get("validation")
                .and_then(|v| v.get("issues"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .filter(|txt| !txt.is_empty())
                .unwrap_or_else(|| job.message.clone());
            self.assembly_visual.ws_activation_queue.clear();
            self.assembly_visual.ws_activation_in_flight_op = None;
            self.assembly_visual.ws_auto_run_nl_after_activation = false;
            let msg = format!(
                "{}: {issues}",
                self.tr("配置校验未通过", "Validation failed")
            );
            self.assembly_visual.ws_banner_msg = msg.clone();
            self.assembly_visual.ws_banner_error = true;
            self.notice = msg;
            self.notice_error = true;
            return;
        }

        self.assembly_visual.ws_activation_done = done + 1;
        self.assembly_visual.ws_activation_waiting_gen = job.generation;
        self.assembly_visual.ws_activation_last_status_rev = s.revision;
        if let Some(next_req) = self.assembly_visual.ws_activation_queue.pop_front() {
            let next_op = next_req.operation;
            self.assembly_visual.ws_activation_in_flight_op = Some(next_op);
            self.task_ui
                .pending_backend_intents
                .push(Intent::Robotics(RoboticsIntent::SubmitJob(next_req)));
            cx.widget_action(
                self.root.widget_uid(),
                style::RoboticsPageAction::DrainTaskIntents,
            );
            self.assembly_visual.ws_banner_msg = if self.en {
                format!("[{}/{total}] Submitting {next_op:?}…", done + 2)
            } else {
                format!("[{}/{total}] 正在提交 {next_op:?}…", done + 2)
            };
            self.assembly_visual.ws_banner_error = false;
            return;
        }

        // Queue completed
        self.assembly_visual.ws_activation_in_flight_op = None;
        let bound_key = self.assembly_visual.ws_activation_project_key.take();
        let auto_run = std::mem::take(&mut self.assembly_visual.ws_auto_run_nl_after_activation);
        if auto_run
            && !self.is_any_estop_latched()
            && bound_key.as_deref() == self.assembly_visual.editing_project_key.as_deref()
        {
            if let Some(proj) = self.assembly_visual.editing_project.clone() {
                let candidate_req =
                    self.ws_build_agent_job_request(s, &proj, JobOperation::TestAgent, None);
                if let Some(receipt) = super::validation_receipt(s, &candidate_req) {
                    let run_req = self.ws_build_agent_job_request(
                        s,
                        &proj,
                        JobOperation::TestAgent,
                        Some(&receipt.id),
                    );
                    self.task_ui
                        .pending_backend_intents
                        .push(Intent::Robotics(RoboticsIntent::SubmitJob(run_req)));
                    cx.widget_action(
                        self.root.widget_uid(),
                        style::RoboticsPageAction::DrainTaskIntents,
                    );
                    self.assembly_visual.ws_pending_nl_gen = Some(Self::max_job_generation(s));
                    self.assembly_visual.ws_pending_nl_status_rev = s.revision;
                    self.assembly_visual.ws_banner_msg = self
                        .tr(
                            "已完成场景/技能加载与校验，正在执行自然语言指令…",
                            "Scene/skills loaded and validated; running natural-language instruction…",
                        )
                        .into();
                    self.assembly_visual.ws_banner_error = false;
                    return;
                }
            }
        }
        self.assembly_visual.ws_banner_msg = self
            .tr(
                "场景、技能与配置校验全部就绪，可直接下发自然语言指令。",
                "Scene, skills, and validation ready. You may dispatch an instruction.",
            )
            .into();
        self.assembly_visual.ws_banner_error = false;
    }

    pub(super) fn handle_assembly_project_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
    ) -> bool {
        if self.lab != Lab::Assembly {
            return false;
        }
        if a_clicked(&self.assembly_visual.btn_back_from_legacy, actions) {
            if let Some(reason) = self.active_control_reason(Some(s), Some(backend)) {
                self.pending_leave_assembly_tab = Some(0);
                self.open_leave_section_guard(cx, None, false, &reason);
                return true;
            }
            self.remember();
            self.apply_assembly_primary_tab(cx, s, 0);
            self.inspector_width = None;
            self.apply_layout(cx);
            return true;
        }
        if self.assembly_visual.legacy_advanced_mode {
            let secs = [Section::Skill, Section::Orchestration, Section::Agent];
            for (idx, sec) in secs.into_iter().enumerate() {
                if a_clicked(&self.assembly_visual.ledger_tab_btns[idx], actions) {
                    if self.section != sec {
                        if let Some(reason) = self.active_control_reason(Some(s), Some(backend)) {
                            self.open_leave_section_guard(cx, Some(sec), false, &reason);
                            return true;
                        }
                        self.remember();
                        self.section = sec;
                        self.inspector_width = None;
                        self.build(cx, s);
                        self.apply_layout(cx);
                    }
                    return true;
                }
            }
        }
        if self.section != Section::Device || self.assembly_visual.legacy_advanced_mode {
            return false;
        }
        // Global buttons
        if a_clicked(&self.assembly_visual.btn_proj_legacy_list, actions)
            || a_clicked(&self.assembly_visual.ws_btn_advanced, actions)
        {
            if let Some(reason) = self.active_control_reason(Some(s), Some(backend)) {
                self.pending_leave_assembly_tab = Some(2);
                self.open_leave_section_guard(cx, None, false, &reason);
                return true;
            }
            self.remember();
            self.apply_assembly_primary_tab(cx, s, 2);
            self.inspector_width = None;
            self.apply_layout(cx);
            return true;
        }
        if a_clicked(&self.assembly_visual.btn_proj_new, actions) {
            let scene_ref = s
                .resources
                .scenes
                .keys()
                .find(|k| k.starts_with("g1-warehouse-nav-pick@"))
                .and_then(|k| s.resources.scenes.get(k))
                .or_else(|| s.resources.scenes.values().next())
                .map(|sc| sc.meta.reference.clone());
            let dev_ref = scene_ref
                .as_ref()
                .and_then(|sr| s.resources.scenes.get(&sr.key()))
                .map(|sc| sc.principal_device.clone())
                .or_else(|| s.resources.devices.values().next().map(|d| d.meta.reference.clone()));
            let (Some(scene), Some(device)) = (scene_ref, dev_ref) else {
                self.notice = self.tr("请先创建至少一个场景和机器人。", "Create at least one scene and robot first.").into();
                self.notice_error = true;
                return true;
            };
            let id = format!("assembly-proj-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
            let pref = ResourceRef { id, version: 1 };
            let proj = AssemblyProject {
                meta: ResourceMeta {
                    reference: pref.clone(),
                    name: self.tr("新建装配项目", "New Assembly Project").into(),
                    description: String::new(),
                },
                robot: AssemblyRobotBinding::SimDevice { device },
                scene,
                skill_slots: Vec::new(),
                extra_skills: Vec::new(),
                llm: AssemblyLlmConfig {
                    provider: "local".into(),
                    base_url: "http://127.0.0.1:11434/v1".into(),
                    model: "qwen2.5:3b-instruct".into(),
                    api_key_env: None,
                    maximum_tool_rounds: 8,
                    timeout_seconds: 60,
                    allowed_safety_tier: "safe_motion".into(),
                    system_prompt: String::new(),
                },
                sensor_bus: AssemblySensorBusConfig::default(),
                backing_agent: None,
                default_prompt: String::new(),
                builtin_sample: false,
            };
            backend.dispatch(Intent::Robotics(RoboticsIntent::SaveAssemblyProject(proj.clone())));
            self.assembly_visual.editing_project = Some(proj);
            self.assembly_visual.editing_project_key = Some(pref.key());
            self.assembly_visual.project_view_mode = AssemblyViewMode::ProjectWorkspace { project: pref };
            self.assembly_visual.ws_opts_sig.clear();
            self.assembly_visual.ws_banner_msg.clear();
            self.restore_control_selection(cx);
            return true;
        }
        // List search changed
        if self
            .assembly_visual
            .proj_search_input
            .as_ref()
            .is_some_and(|w| w.as_text_input().changed(actions).is_some())
        {
            self.assembly_visual.proj_list_sig.clear();
            return true;
        }
        // Contextual project inspector drawer actions
        if self
            .assembly_visual
            .proj_insp_close_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.assembly_visual.inspected_project = None;
            self.assembly_visual.proj_list_sig.clear();
            self.sync_assembly_project_hub(cx, s);
            return true;
        }
        let insp_btns = self.assembly_visual.proj_inspect_btns.clone();
        for (btn, pref) in insp_btns {
            if btn.as_button().clicked(actions) {
                self.assembly_visual.inspected_project = Some(pref);
                self.assembly_visual.proj_list_sig.clear();
                self.sync_assembly_project_hub(cx, s);
                return true;
            }
        }
        if self
            .assembly_visual
            .proj_insp_open_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if let Some(pref) = self.assembly_visual.inspected_project.clone() {
                self.assembly_visual.project_view_mode =
                    AssemblyViewMode::ProjectWorkspace { project: pref.clone() };
                self.assembly_visual.editing_project =
                    s.resources.assembly_projects.get(&pref.key()).cloned();
                self.assembly_visual.editing_project_key = Some(pref.key());
                self.assembly_visual.ws_opts_sig.clear();
                self.assembly_visual.ws_banner_msg.clear();
                self.assembly_visual.ws_active_job_id = None;
                self.assembly_visual.llm_probe_status.clear();
                self.restore_control_selection(cx);
                return true;
            }
        }
        if self
            .assembly_visual
            .proj_insp_clone_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if let Some(pref) = self.assembly_visual.inspected_project.clone() {
                if let Some(mut cloned) = s.resources.assembly_projects.get(&pref.key()).cloned() {
                    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..6];
                    cloned.meta.reference = ResourceRef {
                        id: format!("{}-copy-{suffix}", pref.id),
                        version: 1,
                    };
                    cloned.meta.name = format!("{} ({})", cloned.meta.name, self.tr("副本", "Copy"));
                    cloned.backing_agent = None;
                    cloned.builtin_sample = false;
                    backend.dispatch(Intent::Robotics(RoboticsIntent::SaveAssemblyProject(cloned)));
                    self.assembly_visual.proj_list_sig.clear();
                }
                return true;
            }
        }
        if self
            .assembly_visual
            .proj_insp_del_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if let Some(pref) = self.assembly_visual.inspected_project.clone() {
                let key = pref.key();
                let msg = if self.en {
                    format!("Delete assembly project {key}?")
                } else {
                    format!("确定要删除装配项目 {key} 吗？")
                };
                self.open_resource_delete_confirm(
                    cx,
                    super::PendingResourceDelete::AssemblyProject(pref),
                    self.tr("确认删除装配项目", "Confirm Delete Project"),
                    &msg,
                );
                return true;
            }
        }
        // List card buttons
        let open_btns = self.assembly_visual.proj_open_btns.clone();
        for (btn, pref) in open_btns {
            if btn.as_button().clicked(actions) {
                self.assembly_visual.project_view_mode =
                    AssemblyViewMode::ProjectWorkspace { project: pref.clone() };
                self.assembly_visual.editing_project =
                    s.resources.assembly_projects.get(&pref.key()).cloned();
                self.assembly_visual.editing_project_key = Some(pref.key());
                self.assembly_visual.ws_opts_sig.clear();
                self.assembly_visual.ws_banner_msg.clear();
                self.assembly_visual.ws_active_job_id = None;
                self.assembly_visual.llm_probe_status.clear();
                self.restore_control_selection(cx);
                return true;
            }
        }
        let clone_btns = self.assembly_visual.proj_clone_btns.clone();
        for (btn, pref) in clone_btns {
            if btn.as_button().clicked(actions) {
                if let Some(mut cloned) = s.resources.assembly_projects.get(&pref.key()).cloned() {
                    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..6];
                    cloned.meta.reference = ResourceRef {
                        id: format!("{}-copy-{suffix}", pref.id),
                        version: 1,
                    };
                    cloned.meta.name = format!("{} ({})", cloned.meta.name, self.tr("副本", "Copy"));
                    cloned.backing_agent = None;
                    cloned.builtin_sample = false;
                    backend.dispatch(Intent::Robotics(RoboticsIntent::SaveAssemblyProject(cloned)));
                    self.assembly_visual.proj_list_sig.clear();
                }
                return true;
            }
        }
        let arch_btns = self.assembly_visual.proj_arch_btns.clone();
        for (btn, pref) in arch_btns {
            if btn.as_button().clicked(actions) {
                let currently_archived = s
                    .resources
                    .archived_assembly_projects
                    .contains(&pref.key());
                backend.dispatch(Intent::Robotics(RoboticsIntent::SetAssemblyProjectArchived {
                    project: pref,
                    archived: !currently_archived,
                }));
                self.assembly_visual.proj_list_sig.clear();
                return true;
            }
        }
        let del_btns = self.assembly_visual.proj_del_btns.clone();
        for (btn, pref) in del_btns {
            if btn.as_button().clicked(actions) {
                let key = pref.key();
                let msg = if self.en {
                    format!("Delete assembly project {key}?")
                } else {
                    format!("确定要删除装配项目 {key} 吗？")
                };
                self.open_resource_delete_confirm(
                    cx,
                    super::PendingResourceDelete::AssemblyProject(pref),
                    self.tr("确认删除装配项目", "Confirm Delete Project"),
                    &msg,
                );
                return true;
            }
        }
        // Workspace actions
        if a_clicked(&self.assembly_visual.ws_btn_back, actions) {
            if let Some(reason) = self.active_control_reason(Some(s), None) {
                self.open_leave_section_guard(cx, None, true, &reason);
                return true;
            }
            self.assembly_visual.project_view_mode = AssemblyViewMode::ProjectList;
            self.assembly_visual.proj_list_sig.clear();
            self.restore_control_selection(cx);
            return true;
        }
        if a_clicked(&self.assembly_visual.ws_btn_estop, actions) {
            // One-shot immediate stop only — NEVER toggle off or clear_host_estop() here.
            self.trigger_plugin_estop(cx, backend, Some(s));
            let msg = self
                .tr(
                    "已触发急停 E-STOP：控制输出已请求中止。",
                    "E-STOP triggered: control outputs halted.",
                )
                .to_string();
            self.assembly_visual.ws_banner_msg = msg.clone();
            self.assembly_visual.ws_banner_error = true;
            self.notice = msg;
            self.notice_error = true;
            return true;
        }
        if a_clicked(&self.assembly_visual.ws_btn_probe_llm, actions) {
            let base_url = self
                .assembly_visual
                .ws_endpoint_input
                .as_ref()
                .map(|w| w.text().trim().to_string())
                .unwrap_or_default();
            let env_name = self
                .assembly_visual
                .ws_apikey_env_input
                .as_ref()
                .map(|w| w.text().trim().to_string())
                .unwrap_or_default();
            if let Err(err) = validate_agent_gate_c(&base_url, &env_name) {
                self.assembly_visual.llm_probe_status = err;
                self.assembly_visual.llm_probe_error = true;
                return true;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            self.assembly_visual.llm_probe_rx = Some(rx);
            self.assembly_visual.llm_probe_status =
                self.tr("正在探测 /models…", "Probing /models…").into();
            self.assembly_visual.llm_probe_error = false;
            let env_opt = if env_name.is_empty() {
                None
            } else {
                Some(env_name)
            };
            std::thread::spawn(move || {
                let res = probe_openai_compatible_models(&base_url, env_opt.as_deref());
                let _ = tx.send(res);
            });
            return true;
        }
        if let Some(pick) = &self.assembly_visual.ws_robot_pick {
            if let Some(idx) = pick.as_drop_down().selected(actions) {
                if let Some(binding) = self.assembly_visual.ws_robot_options.get(idx).cloned() {
                    if let Some(proj) = self.assembly_visual.editing_project.as_mut() {
                        proj.robot = binding.clone();
                    }
                    if let AssemblyRobotBinding::SimDevice { device } = binding {
                        self.selections.insert(Kind::Device, device);
                    }
                }
                return true;
            }
        }
        if let Some(pick) = &self.assembly_visual.ws_scene_pick {
            if let Some(idx) = pick.as_drop_down().selected(actions) {
                if let Some(sc_ref) = self.assembly_visual.ws_scene_options.get(idx).cloned() {
                    if let Some(proj) = self.assembly_visual.editing_project.as_mut() {
                        proj.scene = sc_ref.clone();
                    }
                    self.selections.insert(Kind::Scene, sc_ref);
                }
                return true;
            }
        }
        if a_clicked(&self.assembly_visual.ws_btn_save, actions) {
            let Some(proj) = self.collect_ws_project_draft(cx, s) else {
                return true;
            };
            if let Err(err) = proj.llm.validate_gate_c() {
                self.assembly_visual.ws_banner_msg = err;
                self.assembly_visual.ws_banner_error = true;
                return true;
            }
            self.assembly_visual.editing_project = Some(proj.clone());
            self.assembly_visual.ws_banner_msg = self
                .tr("已保存装配项目配置", "Assembly project saved")
                .into();
            self.assembly_visual.ws_banner_error = false;
            backend.dispatch(Intent::Robotics(RoboticsIntent::SaveAssemblyProject(proj)));
            self.assembly_visual.proj_list_sig.clear();
            return true;
        }
        if a_clicked(&self.assembly_visual.ws_btn_activate_skills, actions) {
            let Some(proj) = self.collect_ws_project_draft(cx, s) else {
                return true;
            };
            if let Err(err) = proj.llm.validate_gate_c() {
                self.assembly_visual.ws_banner_msg = err;
                self.assembly_visual.ws_banner_error = true;
                return true;
            }
            self.assembly_visual.editing_project = Some(proj.clone());
            self.start_assembly_activation_pipeline(backend, s, &proj, false);
            return true;
        }
        if a_clicked(&self.assembly_visual.ws_btn_run_nl, actions) {
            let Some(proj) = self.collect_ws_project_draft(cx, s) else {
                return true;
            };
            if let Err(err) = proj.llm.validate_gate_c() {
                self.assembly_visual.ws_banner_msg = err;
                self.assembly_visual.ws_banner_error = true;
                return true;
            }
            if let AssemblyRobotBinding::PhysicalFleet { robot_id, .. } = &proj.robot {
                // Authoritative disk read for R1 safety gate (display paths use cached reads).
                let fleet = dorobot_studio_core::fleet_registry::RobotFleetRegistry::load_default();
                let r1_ok = fleet
                    .robots
                    .iter()
                    .find(|r| r.robot_id == *robot_id)
                    .is_some_and(|r| r.confirmed_mac.is_some());
                if !r1_ok {
                    self.assembly_visual.ws_banner_msg = format!(
                        "WAIT_DEVICE: {} ({robot_id})",
                        self.tr(
                            "实机尚未通过 R1 MAC 核验，禁止下发控制指令",
                            "Physical robot lacks R1 MAC verification; control dispatch blocked"
                        )
                    );
                    self.assembly_visual.ws_banner_error = true;
                    return true;
                }
            }
            if dorobot_studio_core::whole_body::is_host_estop_latched() {
                self.assembly_visual.ws_banner_msg = self
                    .tr(
                        "急停已锁存 (RUN_LATCHED)：请先解除急停再下发自然语言指令。",
                        "E-STOP latched (RUN_LATCHED): clear E-STOP before dispatching instructions.",
                    )
                    .into();
                self.assembly_visual.ws_banner_error = true;
                return true;
            }
            let orch_snap = self.runtime.orch_snapshot();
            if orch_snap.arp_state == dorobot_studio_core::arp_backend::ArpState::Estopped
                || orch_snap.dsim_phase == "estopped"
            {
                self.assembly_visual.ws_banner_msg = self
                    .tr(
                        "后端处于急停锁存态 (E_ESTOP_LATCHED)：请先完成复位确认再下发自然语言指令。",
                        "Backend E-STOP is latched (E_ESTOP_LATCHED): confirm rearm before dispatching instructions.",
                    )
                    .into();
                self.assembly_visual.ws_banner_error = true;
                return true;
            }
            let prompt = proj.default_prompt.trim().to_string();
            if prompt.is_empty() {
                self.assembly_visual.ws_banner_msg = self
                    .tr("请先输入自然语言指令。", "Enter a natural-language instruction first.")
                    .into();
                self.assembly_visual.ws_banner_error = true;
                return true;
            }
            self.assembly_visual.editing_project = Some(proj.clone());
            let backing_agent = Self::ws_backing_agent_ref(&proj);
            let device_ref = match &proj.robot {
                AssemblyRobotBinding::SimDevice { device } => device.clone(),
                AssemblyRobotBinding::PhysicalFleet {
                    fallback_device, ..
                } => fallback_device.clone(),
            };
            let candidate_req =
                self.ws_build_agent_job_request(s, &proj, JobOperation::TestAgent, None);
            let task_ref = candidate_req.task.clone();
            self.selections.insert(Kind::Scene, proj.scene.clone());
            self.selections.insert(Kind::Device, device_ref);
            self.selections.insert(Kind::Agent, backing_agent);
            if let Some(tr) = task_ref {
                self.selections.insert(Kind::Task, tr);
            }
            let existing = s.resources.assembly_projects.get(&proj.meta.reference.key());
            let config_matches = existing.is_some_and(|ex| Self::project_agent_config_matches(ex, &proj));
            let prompt_changed = existing.is_none_or(|ex| ex.default_prompt != proj.default_prompt);
            let scene_loaded = s.loaded_scene.as_ref() == Some(&proj.scene);
            let skills_loaded = proj
                .skill_slots
                .iter()
                .all(|b| s.loaded_skills.contains_key(&b.skill.key()));
            let receipt_opt = if config_matches {
                super::validation_receipt(s, &candidate_req).cloned()
            } else {
                None
            };
            if config_matches && scene_loaded && skills_loaded {
                if let Some(receipt) = receipt_opt {
                    if prompt_changed {
                        backend.dispatch(Intent::Robotics(RoboticsIntent::SaveAssemblyProject(
                            proj.clone(),
                        )));
                    }
                    let run_req = self.ws_build_agent_job_request(
                        s,
                        &proj,
                        JobOperation::TestAgent,
                        Some(&receipt.id),
                    );
                    self.assembly_visual.ws_pending_nl_gen = Some(Self::max_job_generation(s));
                    self.assembly_visual.ws_pending_nl_status_rev = s.revision;
                    backend.dispatch(Intent::Robotics(RoboticsIntent::SubmitJob(run_req)));
                    self.assembly_visual.ws_banner_msg = self
                        .tr(
                            "已通过校验并下发自然语言指令（等待 Octos 规划与回执）",
                            "Validated & dispatched instruction (awaiting Octos plan and receipts)",
                        )
                        .into();
                    self.assembly_visual.ws_banner_error = false;
                    return true;
                }
            }
            self.start_assembly_activation_pipeline(backend, s, &proj, true);
            return true;
        }
        if a_clicked(&self.assembly_visual.ws_btn_cancel, actions) {
            if let Some(proj) = &self.assembly_visual.editing_project {
                let agent_ref = Self::ws_backing_agent_ref(proj);
                if let Some(job) = s.jobs.values().rev().find(|j| {
                    !j.phase.terminal()
                        && j.request.operation == JobOperation::TestAgent
                        && j.request.agent.as_ref() == Some(&agent_ref)
                }) {
                    backend.dispatch(Intent::Robotics(RoboticsIntent::StopJob(job.id.clone())));
                    self.assembly_visual.ws_banner_msg = self
                        .tr("已请求中断当前回合", "Cancellation requested for active turn")
                        .into();
                } else {
                    self.assembly_visual.ws_banner_msg = self
                        .tr("当前无运行中的 Octos 回合", "No active Octos turn to cancel")
                        .into();
                }
            }
            return true;
        }
        false
    }
}

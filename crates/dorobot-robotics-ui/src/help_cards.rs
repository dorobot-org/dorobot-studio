//! Unified contextual `?` quick-help cards (7 topics, CN/EN, zero jargon).

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HelpTopic {
    #[default]
    Pico4Pair,
    ControllerMap,
    Gate10Cm,
    RecordLifecycle,
    QaSealRelease,
    C3SignOff,
    EstopAndRearm,
}

pub const ALL_HELP_TOPICS: [HelpTopic; 7] = [
    HelpTopic::Pico4Pair,
    HelpTopic::ControllerMap,
    HelpTopic::Gate10Cm,
    HelpTopic::RecordLifecycle,
    HelpTopic::QaSealRelease,
    HelpTopic::C3SignOff,
    HelpTopic::EstopAndRearm,
];

#[derive(Clone, Copy, Debug)]
pub struct HelpEntry {
    pub key_zh: &'static str,
    pub key_en: &'static str,
    pub action_zh: &'static str,
    pub action_en: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub struct HelpCard {
    pub topic: HelpTopic,
    pub title_zh: &'static str,
    pub title_en: &'static str,
    pub summary_zh: &'static str,
    pub summary_en: &'static str,
    pub entries: &'static [HelpEntry],
    pub tip_zh: &'static str,
    pub tip_en: &'static str,
}

const PICO4_PAIR_ENTRIES: &[HelpEntry] = &[
    HelpEntry {
        key_zh: "1. 短地址",
        key_en: "1. Short URL",
        action_zh: "头显浏览器输入卡片主推的 https://<IP>:8012（不含令牌，短且好输）",
        action_en: "Open the token-free https://<IP>:8012 short URL in the headset browser",
    },
    HelpEntry {
        key_zh: "2. 证书提示",
        key_en: "2. Cert prompt",
        action_zh: "首次自签证书点「高级 → 继续前往」进入配对页",
        action_en: "On first connect accept the local cert via Advanced -> Continue",
    },
    HelpEntry {
        key_zh: "3. 6 位 PIN",
        key_en: "3. 6-digit PIN",
        action_zh: "输入大号 6 位配对码并点「进入 VR」；令牌仅用于折叠调试区",
        action_en: "Enter the 6-digit PIN and tap Enter VR; token URLs stay collapsed",
    },
];

const CONTROLLER_MAP_ENTRIES: &[HelpEntry] = &[
    HelpEntry {
        key_zh: "左/右 Grip",
        key_en: "L/R Grip",
        action_zh: "握持使能（按住才动，松手即停）；按下瞬间以当前腕部位姿锚定零跳变",
        action_en: "Grip enable (hold to move, release stops); anchors at measured wrist pose",
    },
    HelpEntry {
        key_zh: "左/右 Trigger",
        key_en: "L/R Trigger",
        action_zh: "夹爪开合（仅同侧 Grip 握持使能按住时生效）",
        action_en: "Gripper open/close (active only while same-side Grip enable is held)",
    },
    HelpEntry {
        key_zh: "右 A（短按）",
        key_en: "Right A",
        action_zh: "开始录制 → 停止录制 → 审核采纳并回 Home 待发",
        action_en: "Start recording -> Stop -> Accept, home & return to ReadyToStart",
    },
    HelpEntry {
        key_zh: "右 B（长按 1s）",
        key_en: "Right B (1s)",
        action_zh: "审核静置 2s 后长按丢弃当前一条，自动回 Home 待发",
        action_en: "After 2s review settle, hold 1s to discard take and home",
    },
    HelpEntry {
        key_zh: "左 Y（短按）",
        key_en: "Left Y",
        action_zh: "录制中标步；待发/空闲且双 Grip 松开时重定 10cm 基准",
        action_en: "Mark step while recording; re-center 10cm baseline when idle & released",
    },
    HelpEntry {
        key_zh: "左 X",
        key_en: "Left X",
        action_zh: "立即锁存软件急停 E-STOP（真机仍以物理遥控器为准）",
        action_en: "Latch software E-STOP immediately (physical remote rules real hardware)",
    },
];

const GATE_10CM_ENTRIES: &[HelpEntry] = &[
    HelpEntry {
        key_zh: "① 已回 Home",
        key_en: "1. Homed",
        action_zh: "机器人已复位且手柄增量锚点已同步最新 home_seq",
        action_en: "Robot is homed and gesture anchor synced to latest home_seq",
    },
    HelpEntry {
        key_zh: "② 双键松开",
        key_en: "2. Released",
        action_zh: "左右 Grip（握持使能）与 Trigger 必须完全松开",
        action_en: "Both Grip enable triggers and gripper triggers must be released",
    },
    HelpEntry {
        key_zh: "③ 10 cm 圈内",
        key_en: "3. Within 10cm",
        action_zh: "双手相对头显位置偏差 ≤ 0.10 m；渐进震动会随靠近变缓并在入圈时轻咔确认",
        action_en: "Both hands within 0.10 m of headset baseline; haptic clicks when locked in",
    },
    HelpEntry {
        key_zh: "④ 跟踪正常",
        key_en: "4. Tracking OK",
        action_zh: "头显与双手跟踪有效且未处于急停状态",
        action_en: "Headset/hand tracking valid and E-STOP is not latched",
    },
];

const RECORD_LIFECYCLE_ENTRIES: &[HelpEntry] = &[
    HelpEntry {
        key_zh: "Space / 右 A",
        key_en: "Space / R-A",
        action_zh: "在「开始录制」与「停止录制」间切换（实时头显态需先通过 10cm 门禁）",
        action_en: "Toggle Start/Stop recording (live headset enforces the 10cm gate)",
    },
    HelpEntry {
        key_zh: "M / 左 Y",
        key_en: "M / L-Y",
        action_zh: "录制途中记录原子子步骤分界点（例如接近 → 抓取 → 放置）",
        action_en: "Mark atomic substep boundaries while recording (reach -> grasp -> place)",
    },
    HelpEntry {
        key_zh: "Enter / 采纳",
        key_en: "Enter / Save",
        action_zh: "审核态保存当前 LeRobot v3 片段，自动回 Home 并停在 ReadyToStart",
        action_en: "Save LeRobot v3 episode, auto-home, and pause at ReadyToStart",
    },
    HelpEntry {
        key_zh: "放弃 / 长按 B",
        key_en: "Discard / B",
        action_zh: "丢弃误录片段（防误触需静置 2s）并自动回 Home",
        action_en: "Discard bad take (after 2s settle guard) and auto-home",
    },
];

const QA_SEAL_ENTRIES: &[HelpEntry] = &[
    HelpEntry {
        key_zh: "非破坏编辑",
        key_en: "Non-destructive",
        action_zh: "禁用片段、Trim In/Out 裁切、标签与备注只写入筛选标记 JSON，原数据字节永不变",
        action_en: "Disable/trim/tags/notes live in a sidecar overlay JSON; raw bytes never change",
    },
    HelpEntry {
        key_zh: "9 项体检",
        key_en: "9-point QA",
        action_zh: "按真实机器人 Profile 核查条数、维度、NaN、丢帧率、相机完整性、限位、跳变与静止帧",
        action_en: "Checks episode count, dims, finite values, drops, cameras, limits, jumps & idle ratio",
    },
    HelpEntry {
        key_zh: "锁定发布版",
        key_en: "Materialize",
        action_zh: "仅导出启用片段的保留帧 [In, Out) 到纯净 LeRobot v3 新目录并生成 SHA-256 锁定发布版清单",
        action_en: "Exports kept [In, Out) frames into an immutable LeRobot v3 release + SHA-256 manifest",
    },
];

const C3_SIGNOFF_ENTRIES: &[HelpEntry] = &[
    HelpEntry {
        key_zh: "算力层 Pin",
        key_en: "Tier Pin",
        action_zh: "edge_5090 / 310P / 20T 必须分别绑定真实导出工件的 64 位 SHA-256，不可混用",
        action_en: "Each tier requires its own 64-hex exported artifact SHA-256 pin",
    },
    HelpEntry {
        key_zh: "C3 人工签核",
        key_en: "C3 Sign-off",
        action_zh: "真机部署前须登记签核人与验证证据引用，缺失任一项自动 Fail-Closed 阻断",
        action_en: "Real hardware deploy requires signer + evidence ref; missing fields fail closed",
    },
    HelpEntry {
        key_zh: "撤销签核",
        key_en: "Revoke",
        action_zh: "发现回归或更换权重后可立即撤销签核，门禁实时转红",
        action_en: "Revoke anytime on regression or new weights to block deployment immediately",
    },
];

const ESTOP_ENTRIES: &[HelpEntry] = &[
    HelpEntry {
        key_zh: "全局热键",
        key_en: "Global keys",
        action_zh: "Shift+Esc / F12 / 顶栏红钮 / 头显左 X 立即锁存急停（保留裸 Esc 给视角拖拽）",
        action_en: "Shift+Esc / F12 / red toolbar button / headset left X (bare Esc stays viewport cancel)",
    },
    HelpEntry {
        key_zh: "急停效果",
        key_en: "Behavior",
        action_zh: "立即冻结动作、中止活动序列并清空手柄握持使能锚点",
        action_en: "Freezes actuation, aborts active sequences, and clears grip enable anchors",
    },
    HelpEntry {
        key_zh: "解除急停",
        key_en: "Rearm",
        action_zh: "确认现场安全后点顶栏「解除急停」，系统自动清除旧急停红字提示并复位状态",
        action_en: "After clearing hazards, click Rearm; stale E-STOP notice clears automatically",
    },
];

static HELP_CARDS: [HelpCard; 7] = [
    HelpCard {
        topic: HelpTopic::Pico4Pair,
        title_zh: "PICO 4 免扫码配对",
        title_en: "PICO 4 Quick Pairing",
        summary_zh: "优先使用「短地址 + 6 位 PIN」，避免扫长二维码失败或暴露令牌。",
        summary_en: "Use the short URL + 6-digit PIN; keep QR and token URLs tucked away unless debugging.",
        entries: PICO4_PAIR_ENTRIES,
        tip_zh: "FRP 公网模式需填写 https:// 地址并独占整行输入框，点击「应用」立即重启配对服务。",
        tip_en: "FRP relay mode requires https:// in the full-width input; Apply restarts the server.",
    },
    HelpCard {
        topic: HelpTopic::ControllerMap,
        title_zh: "手柄按键与握持使能",
        title_en: "Controller Map & Grip Enable",
        summary_zh: "所有运动遵循「握持使能（松手即停）」与按下瞬间 FK 零跳变锚定。",
        summary_en: "All motion obeys grip enable (release stops) with zero-lunge FK clutch anchoring.",
        entries: CONTROLLER_MAP_ENTRIES,
        tip_zh: "切换回 Home 或重新连上仿真后，松开再重新握持即可从实际姿态平滑起步。",
        tip_en: "After homing or reconnecting, release and re-grip to move smoothly from the measured pose.",
    },
    HelpCard {
        topic: HelpTopic::Gate10Cm,
        title_zh: "10 cm 起步对齐门禁",
        title_en: "10cm Start Alignment Gate",
        summary_zh: "实时头显连接时，开录前必须同时满足 4 项安全条件防止起步甩臂。",
        summary_en: "When a headset is live, all 4 checks must pass before recording starts.",
        entries: GATE_10CM_ENTRIES,
        tip_zh: "若基准偏离舒适姿势，松开双 Grip 短按左 Y 即可就地重定 10cm 基准。",
        tip_en: "If the baseline feels awkward, release both Grips and tap Left Y to re-center.",
    },
    HelpCard {
        topic: HelpTopic::RecordLifecycle,
        title_zh: "单条录制生命周期",
        title_en: "Episode Recording Lifecycle",
        summary_zh: "空闲 → 录制 → 标步 → 停止 → 审核 → 采纳/放弃 → 自动回 Home 待发。",
        summary_en: "Idle -> Record -> Mark -> Stop -> Review -> Save/Discard -> Auto-home ReadyToStart.",
        entries: RECORD_LIFECYCLE_ENTRIES,
        tip_zh: "保存完成后不会强行直接开录下一条，确认双手入圈再开始下一条更安全。",
        tip_en: "Saving pauses at ReadyToStart rather than immediately recording the next take.",
    },
    HelpCard {
        topic: HelpTopic::QaSealRelease,
        title_zh: "数据体检与不可变锁定发布版",
        title_en: "QA Gate & Immutable Release",
        summary_zh: "在「数据」页完成非破坏性筛选、Trim 裁切与 9 项体检，再物化导出训练包。",
        summary_en: "Curate non-destructively and pass 9-point QA in Data before materializing a release.",
        entries: QA_SEAL_ENTRIES,
        tip_zh: "锁定发布版清单锁定全部文件 SHA-256，原采集目录保持 100% 原始未改写。",
        tip_en: "The manifest locks every file SHA-256 while keeping the raw capture directory untouched.",
    },
    HelpCard {
        topic: HelpTopic::C3SignOff,
        title_zh: "算力层 Pin 与 C3 签核",
        title_en: "Tier Pin & C3 Sign-off",
        summary_zh: "从本机训练到 5090 / 310P / 20T 真机部署，逐层核验权重血缘与人工签核。",
        summary_en: "Enforce artifact SHA-256 lineage and human sign-off from local train to edge hardware.",
        entries: C3_SIGNOFF_ENTRIES,
        tip_zh: "切勿用训练 checkpoint SHA 冒充端侧导出工件 SHA。",
        tip_en: "Never substitute a training checkpoint SHA for an exported edge artifact SHA.",
    },
    HelpCard {
        topic: HelpTopic::EstopAndRearm,
        title_zh: "急停 E-STOP 与安全解除",
        title_en: "E-STOP & Safe Rearm",
        summary_zh: "急停按钮常驻顶栏右侧，全页面零滚屏一键可达。",
        summary_en: "E-STOP is pinned at top-right on every section with zero scrolling required.",
        entries: ESTOP_ENTRIES,
        tip_zh: "急停与解除急停保持间距隔离；解除后右下角旧急停通知自动清空。",
        tip_en: "Rearm is spatially isolated from E-STOP and automatically clears the stale alert notice.",
    },
];

pub fn help_card(topic: HelpTopic) -> &'static HelpCard {
    HELP_CARDS
        .iter()
        .find(|c| c.topic == topic)
        .unwrap_or(&HELP_CARDS[0])
}

pub fn topic_tab_label(topic: HelpTopic, en: bool) -> &'static str {
    match (topic, en) {
        (HelpTopic::Pico4Pair, false) => "配对",
        (HelpTopic::Pico4Pair, true) => "Pair",
        (HelpTopic::ControllerMap, false) => "手柄",
        (HelpTopic::ControllerMap, true) => "Controls",
        (HelpTopic::Gate10Cm, false) => "10cm门禁",
        (HelpTopic::Gate10Cm, true) => "10cm Gate",
        (HelpTopic::RecordLifecycle, false) => "录制",
        (HelpTopic::RecordLifecycle, true) => "Record",
        (HelpTopic::QaSealRelease, false) => "锁定发布版",
        (HelpTopic::QaSealRelease, true) => "QA Seal",
        (HelpTopic::C3SignOff, false) => "C3签核",
        (HelpTopic::C3SignOff, true) => "C3 Gate",
        (HelpTopic::EstopAndRearm, false) => "急停",
        (HelpTopic::EstopAndRearm, true) => "E-STOP",
    }
}

pub fn default_topic_for_section_key(section_key: &str) -> HelpTopic {
    match section_key {
        "capture" => HelpTopic::ControllerMap,
        "data" => HelpTopic::QaSealRelease,
        "train" | "rl" | "models" => HelpTopic::C3SignOff,
        "orchestration" => HelpTopic::EstopAndRearm,
        _ => HelpTopic::Pico4Pair,
    }
}

pub fn format_help_card_body(topic: HelpTopic, en: bool) -> String {
    let c = help_card(topic);
    let summary = if en { c.summary_en } else { c.summary_zh };
    let tip = if en { c.tip_en } else { c.tip_zh };
    let mut out = String::from(summary);
    out.push('\n');
    for e in c.entries {
        out.push('\n');
        let k = if en { e.key_en } else { e.key_zh };
        let a = if en { e.action_en } else { e.action_zh };
        out.push_str(&format!("• {k}: {a}"));
    }
    out.push_str(&format!(
        "\n\n{}: {tip}",
        if en { "Tip" } else { "提示" }
    ));
    out
}

/// Concise CN/EN inline `?` explanation for `SuccessConditions` numeric fields
/// folded inside `▸ 高级评测与契约设置` (Track B.2).
pub fn condition_param_help(field_key: &str, en: bool) -> Option<(&'static str, &'static str)> {
    match field_key {
        "timeout_sim_s" => Some(if en {
            ("Timeout (s)", "Maximum simulated episode duration before failure. Unit: s. Default: 30 s.")
        } else {
            ("超时（模拟秒）", "单回合仿真最长允许时长，超时判失败。单位：s（秒）。默认值：30 s。")
        }),
        "xy_tolerance_mm" => Some(if en {
            ("XY Tolerance (mm)", "Allowed horizontal center error when placing target object. Unit: mm. Default: 30 mm.")
        } else {
            ("XY 容差（mm）", "目标物放置中心点允许的水平误差半径。单位：mm。默认值：30 mm。")
        }),
        "minimum_lift_mm" => Some(if en {
            ("Minimum Lift (mm)", "Minimum vertical height the object must clear above tabletop. Unit: mm. Default: 35 mm.")
        } else {
            ("最低抬升（mm）", "抓取过程中目标物相对桌面的最小抬离高度。单位：mm。默认值：35 mm。")
        }),
        "continuous_stable_s" => Some(if en {
            ("Continuous Stability (s)", "Time the object must remain within tolerance without slipping. Unit: s. Default: 0.3 s.")
        } else {
            ("持续稳定（s）", "目标物进入容差区后需持续静止不滑落的最短时间。单位：s。默认值：0.3 s。")
        }),
        "maximum_penetration_mm" => Some(if en {
            ("Maximum Penetration (mm)", "Maximum allowed physics interpenetration depth before flagging invalid contact. Unit: mm. Default: 2 mm.")
        } else {
            ("最大穿透（mm）", "允许的物理碰撞穿透深度上限，超出则判定接触失真。单位：mm。默认值：2 mm。")
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_seven_help_cards_are_populated_and_jargon_free() {
        assert_eq!(ALL_HELP_TOPICS.len(), 7);
        for topic in ALL_HELP_TOPICS {
            for en in [false, true] {
                let card = help_card(topic);
                let body = format_help_card_body(topic, en);
                assert!(!card.title_zh.is_empty() && !card.title_en.is_empty());
                assert!(!topic_tab_label(topic, en).is_empty());
                assert!(body.len() > 40, "help card {topic:?} too short");
                assert!(!body.contains("死人开关"), "legacy jargon in {topic:?}");
                assert!(!body.to_lowercase().contains("deadman"), "legacy jargon in {topic:?}");
            }
        }
        assert_eq!(default_topic_for_section_key("capture"), HelpTopic::ControllerMap);
        assert_eq!(default_topic_for_section_key("data"), HelpTopic::QaSealRelease);
        assert_eq!(default_topic_for_section_key("train"), HelpTopic::C3SignOff);
        assert_eq!(default_topic_for_section_key("orchestration"), HelpTopic::EstopAndRearm);
    }
}

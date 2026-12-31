//! Dual-workflow stepper model for DoRobot Studio (`SIM` vs `REAL / 20T`).
//!
//! Keeps the simulation closed loop and the real-hardware / 20T edge closed loop
//! visually distinct at the host shell level (`ST-21` source provenance and
//! `ST-17` supervised deployment guardrails) without duplicating plugin logic.

use dorobot_studio_core::api::Screen;
use dorobot_studio_core::i18n::Language;

/// Number of guided stages in each workflow track.
pub const STEP_COUNT: usize = 4;

/// Top-level execution track shown in the Studio host bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkflowTrack {
    /// Simulation closed loop (URDF import -> sim train -> policy eval -> 3D replay).
    Sim,
    /// Real robot / 20T edge closed loop (rig setup -> real capture -> policy train -> 20T live).
    Real,
}

/// Destination opened when a user clicks a workflow step pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkflowTarget {
    /// Open a plugin panel by its `PanelDescriptor::id`.
    Panel(&'static str),
    /// Navigate to a legacy screen and explicitly align the backend simulation flag.
    Screen { screen: Screen, simulation: bool },
}

/// Static definition of a single step inside a workflow track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkflowStepSpec {
    pub index: usize,
    pub label_en: &'static str,
    pub label_zh: &'static str,
    pub target: WorkflowTarget,
}

impl WorkflowStepSpec {
    pub fn label(&self, language: Language) -> &'static str {
        match language {
            Language::Chinese => self.label_zh,
            Language::English => self.label_en,
        }
    }
}

/// Ordered 4-step simulation closed loop.
pub const SIM_STEPS: [WorkflowStepSpec; STEP_COUNT] = [
    WorkflowStepSpec {
        index: 0,
        label_en: "1. Select Robot",
        label_zh: "① 选机器人",
        target: WorkflowTarget::Panel("robot_manager"),
    },
    WorkflowStepSpec {
        index: 1,
        label_en: "2. Sim Train",
        label_zh: "② 仿真训练",
        target: WorkflowTarget::Panel("robotics_training_lab"),
    },
    WorkflowStepSpec {
        index: 2,
        label_en: "3. Policy Test",
        label_zh: "③ 策略测试",
        target: WorkflowTarget::Panel("robotics_assembly_lab"),
    },
    WorkflowStepSpec {
        index: 3,
        label_en: "4. 3D Replay",
        label_zh: "④ 3D 回放",
        target: WorkflowTarget::Panel("dviz_view"),
    },
];

/// Ordered 4-step real hardware closed loop.
pub const REAL_STEPS: [WorkflowStepSpec; STEP_COUNT] = [
    WorkflowStepSpec {
        index: 0,
        label_en: "1. Connect Robot",
        label_zh: "① 连接真机",
        target: WorkflowTarget::Panel("robot_manager"),
    },
    WorkflowStepSpec {
        index: 1,
        label_en: "2. Capture Data",
        label_zh: "② 采集数据",
        target: WorkflowTarget::Panel("robotics_training_lab"),
    },
    WorkflowStepSpec {
        index: 2,
        label_en: "3. Train Policy",
        label_zh: "③ 训练模型",
        target: WorkflowTarget::Panel("robotics_training_lab"),
    },
    WorkflowStepSpec {
        index: 3,
        label_en: "4. Run on Robot",
        label_zh: "④ 真机运行",
        target: WorkflowTarget::Panel("node_status"),
    },
];

impl WorkflowTrack {
    /// Shader uniform value (`0.0` = SIM blue accent, `1.0` = REAL amber accent).
    pub fn accent(self) -> f64 {
        match self {
            WorkflowTrack::Sim => 0.0,
            WorkflowTrack::Real => 1.0,
        }
    }

    pub fn steps(self) -> &'static [WorkflowStepSpec; STEP_COUNT] {
        match self {
            WorkflowTrack::Sim => &SIM_STEPS,
            WorkflowTrack::Real => &REAL_STEPS,
        }
    }

    pub fn guide_prefix(language: Language) -> &'static str {
        match language {
            Language::Chinese => "操作引导",
            Language::English => "Guide",
        }
    }

    pub fn mode_label(self, language: Language) -> &'static str {
        match (self, language) {
            (WorkflowTrack::Sim, Language::Chinese) => "SIM 仿真",
            (WorkflowTrack::Sim, Language::English) => "SIM",
            (WorkflowTrack::Real, Language::Chinese) => "真机实操",
            (WorkflowTrack::Real, Language::English) => "Real Robot",
        }
    }

    /// Explicit source & safety guard badge text (`ST-21` + `ST-17`).
    ///
    /// Includes the active step counter (`第 k/4 步` / `Step k/4`) when on a mapped step.
    pub fn source_badge(self, active_step: Option<usize>, language: Language) -> String {
        let zh_step = active_step
            .map(|idx| format!(" · 第 {}/{} 步", idx + 1, STEP_COUNT))
            .unwrap_or_default();
        let en_step = active_step
            .map(|idx| format!(" · Step {}/{}", idx + 1, STEP_COUNT))
            .unwrap_or_default();
        match (self, language) {
            (WorkflowTrack::Sim, Language::Chinese) => {
                format!("仿真模式{zh_step} · 离线验证")
            }
            (WorkflowTrack::Sim, Language::English) => {
                format!("SIM{en_step} · Offline only")
            }
            (WorkflowTrack::Real, Language::Chinese) => {
                format!("真机模式{zh_step} · 低速监护")
            }
            (WorkflowTrack::Real, Language::English) => {
                format!("Real Robot{en_step} · Supervised")
            }
        }
    }
}

/// Resolve the active workflow track and step index from the currently visible
/// panel or legacy screen while preserving `preferred` on shared screens
/// (such as Data workspace / Replay / Diagnostics).
pub fn resolve(
    preferred: WorkflowTrack,
    selected_panel: Option<&str>,
    screen: Screen,
    workflow_simulation: bool,
) -> (WorkflowTrack, Option<usize>) {
    resolve_with_real_capture(preferred, selected_panel, screen, workflow_simulation, false)
}

/// Same as [`resolve`], but highlights `REAL_STEPS[1]` (`2. Real Capture`) when
/// `robotics_training_lab` is currently showing `Training -> Capture` in `Real` mode.
pub fn resolve_with_real_capture(
    preferred: WorkflowTrack,
    selected_panel: Option<&str>,
    screen: Screen,
    workflow_simulation: bool,
    real_capture_active: bool,
) -> (WorkflowTrack, Option<usize>) {
    if let Some(panel) = selected_panel {
        return match panel {
            "robot_manager" | "robotics_scene_lab" => (preferred, Some(0)),
            "robotics_training_lab" => {
                if real_capture_active {
                    (WorkflowTrack::Real, Some(1))
                } else {
                    match preferred {
                        WorkflowTrack::Real => (WorkflowTrack::Real, Some(2)),
                        WorkflowTrack::Sim => (WorkflowTrack::Sim, Some(1)),
                    }
                }
            }
            "aisle_task" | "aisle_scene" | "nexus_setup" => (WorkflowTrack::Sim, Some(1)),
            "robotics_assembly_lab" => (preferred, Some(2)),
            "aisle_run" => (WorkflowTrack::Sim, Some(2)),
            "dviz_view" | "dviz_nav" | "aisle_evidence" => (WorkflowTrack::Sim, Some(3)),
            "node_status" | "hardware_live_mirror" => (WorkflowTrack::Real, Some(3)),
            "slam_nav_console" => match preferred {
                WorkflowTrack::Real => (WorkflowTrack::Real, Some(3)),
                WorkflowTrack::Sim => (WorkflowTrack::Sim, None),
            },
            "nexus_train" | "nexus_rollout" => (preferred, Some(2)),
            "page_diagnostics" => (preferred, Some(3)),
            _ => (preferred, None),
        };
    }

    match screen {
        Screen::Hardware => {
            let track = if workflow_simulation {
                WorkflowTrack::Sim
            } else {
                WorkflowTrack::Real
            };
            (track, Some(0))
        }
        Screen::Record => {
            let track = if workflow_simulation {
                WorkflowTrack::Sim
            } else {
                WorkflowTrack::Real
            };
            (track, Some(1))
        }
        Screen::Eval => (preferred, Some(2)),
        Screen::Live => {
            if workflow_simulation {
                (WorkflowTrack::Sim, Some(2))
            } else {
                (WorkflowTrack::Real, Some(3))
            }
        }
        Screen::Play | Screen::Library => (preferred, Some(3)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sim_panels_resolve_to_sim_track_and_ordered_steps() {
        assert_eq!(
            resolve(WorkflowTrack::Real, Some("robot_manager"), Screen::Library, false),
            (WorkflowTrack::Real, Some(0))
        );
        assert_eq!(
            resolve(WorkflowTrack::Sim, Some("robot_manager"), Screen::Library, false),
            (WorkflowTrack::Sim, Some(0))
        );
        assert_eq!(
            resolve(
                WorkflowTrack::Sim,
                Some("robotics_training_lab"),
                Screen::Library,
                false
            ),
            (WorkflowTrack::Sim, Some(1))
        );
        assert_eq!(
            resolve(
                WorkflowTrack::Real,
                Some("robotics_assembly_lab"),
                Screen::Library,
                false
            ),
            (WorkflowTrack::Real, Some(2))
        );
        assert_eq!(
            resolve(
                WorkflowTrack::Sim,
                Some("robotics_assembly_lab"),
                Screen::Library,
                true
            ),
            (WorkflowTrack::Sim, Some(2))
        );
        assert_eq!(
            resolve(WorkflowTrack::Real, Some("dviz_view"), Screen::Library, false),
            (WorkflowTrack::Sim, Some(3))
        );
    }

    #[test]
    fn real_screens_and_node_status_resolve_to_real_track() {
        assert_eq!(
            resolve(WorkflowTrack::Sim, None, Screen::Hardware, false),
            (WorkflowTrack::Real, Some(0))
        );
        assert_eq!(
            resolve(WorkflowTrack::Sim, None, Screen::Record, false),
            (WorkflowTrack::Real, Some(1))
        );
        assert_eq!(
            resolve(
                WorkflowTrack::Real,
                Some("robotics_training_lab"),
                Screen::Library,
                false
            ),
            (WorkflowTrack::Real, Some(2))
        );
        assert_eq!(
            resolve(WorkflowTrack::Real, Some("nexus_train"), Screen::Library, false),
            (WorkflowTrack::Real, Some(2))
        );
        assert_eq!(
            resolve(WorkflowTrack::Sim, Some("node_status"), Screen::Library, true),
            (WorkflowTrack::Real, Some(3))
        );
    }

    #[test]
    fn shared_data_workspace_preserves_selected_track() {
        assert_eq!(
            resolve(WorkflowTrack::Sim, None, Screen::Library, true),
            (WorkflowTrack::Sim, Some(3))
        );
        assert_eq!(
            resolve(WorkflowTrack::Real, None, Screen::Play, false),
            (WorkflowTrack::Real, Some(3))
        );
    }

    #[test]
    fn badges_clearly_distinguish_sim_and_real_provenance() {
        let sim_zh = WorkflowTrack::Sim.source_badge(Some(1), Language::Chinese);
        assert!(sim_zh.contains("仿真模式") && sim_zh.contains("第 2/4 步") && sim_zh.contains("离线验证"));

        let real_zh = WorkflowTrack::Real.source_badge(Some(0), Language::Chinese);
        assert!(real_zh.contains("真机模式") && real_zh.contains("第 1/4 步") && real_zh.contains("低速监护"));

        let sim_en = WorkflowTrack::Sim.source_badge(Some(2), Language::English);
        assert!(sim_en.contains("SIM") && sim_en.contains("Step 3/4") && sim_en.contains("Offline only"));

        let real_en = WorkflowTrack::Real.source_badge(Some(3), Language::English);
        assert!(real_en.contains("Real Robot") && real_en.contains("Step 4/4") && real_en.contains("Supervised"));
    }

    #[test]
    fn real_step_targets_never_enable_simulation_fallback() {
        for step in REAL_STEPS {
            if let WorkflowTarget::Screen { simulation, .. } = step.target {
                assert!(!simulation, "real workflow step must explicitly set simulation=false");
            }
        }
        assert_eq!(
            REAL_STEPS[0].target,
            WorkflowTarget::Panel("robot_manager")
        );
        assert_eq!(
            REAL_STEPS[1].target,
            WorkflowTarget::Panel("robotics_training_lab")
        );
    }

    #[test]
    fn real_training_lab_highlights_step_1_when_real_capture_active() {
        assert_eq!(
            resolve_with_real_capture(
                WorkflowTrack::Real,
                Some("robotics_training_lab"),
                Screen::Library,
                false,
                true,
            ),
            (WorkflowTrack::Real, Some(1))
        );
        assert_eq!(
            resolve_with_real_capture(
                WorkflowTrack::Real,
                Some("robotics_training_lab"),
                Screen::Library,
                false,
                false,
            ),
            (WorkflowTrack::Real, Some(2))
        );
    }

    #[test]
    fn flow_bar_switches_to_real_and_back_when_capture_mode_toggles() {
        assert_eq!(
            resolve_with_real_capture(
                WorkflowTrack::Sim,
                Some("robotics_training_lab"),
                Screen::Library,
                true,
                true,
            ),
            (WorkflowTrack::Real, Some(1))
        );
        assert_eq!(
            resolve_with_real_capture(
                WorkflowTrack::Sim,
                Some("robotics_training_lab"),
                Screen::Library,
                true,
                false,
            ),
            (WorkflowTrack::Sim, Some(1))
        );
    }

    #[test]
    fn slam_nav_console_preserves_preferred_sim_track() {
        assert_eq!(
            resolve(
                WorkflowTrack::Sim,
                Some("slam_nav_console"),
                Screen::Library,
                true
            ),
            (WorkflowTrack::Sim, None)
        );
        assert_eq!(
            resolve(
                WorkflowTrack::Real,
                Some("slam_nav_console"),
                Screen::Library,
                false
            ),
            (WorkflowTrack::Real, Some(3))
        );
    }

    #[test]
    fn primary_labs_preserve_real_track_for_in_place_switching() {
        for panel in ["robot_manager", "robotics_scene_lab", "robotics_assembly_lab"] {
            let (track, _) = resolve(WorkflowTrack::Real, Some(panel), Screen::Library, false);
            assert_eq!(track, WorkflowTrack::Real, "{panel} must preserve Real track");
            let (sim_track, _) = resolve(WorkflowTrack::Sim, Some(panel), Screen::Library, true);
            assert_eq!(sim_track, WorkflowTrack::Sim, "{panel} must preserve Sim track");
        }
    }

    #[test]
    fn real_workflow_labels_and_badges_never_hardcode_20t() {
        for step in REAL_STEPS {
            assert!(!step.label_en.contains("20T"), "{}", step.label_en);
            assert!(!step.label_zh.contains("20T"), "{}", step.label_zh);
        }
        for lang in [Language::Chinese, Language::English] {
            assert!(!WorkflowTrack::Real.mode_label(lang).contains("20T"));
            assert!(!WorkflowTrack::Real.source_badge(Some(0), lang).contains("20T"));
            assert!(!WorkflowTrack::Real.source_badge(Some(3), lang).contains("20T"));
        }
    }
}

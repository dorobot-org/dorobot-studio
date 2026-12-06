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
        label_en: "1. Robot URDF",
        label_zh: "1. 仿真本体",
        target: WorkflowTarget::Panel("robot_manager"),
    },
    WorkflowStepSpec {
        index: 1,
        label_en: "2. Sim Train",
        label_zh: "2. 仿真训练",
        target: WorkflowTarget::Panel("robotics_training_lab"),
    },
    WorkflowStepSpec {
        index: 2,
        label_en: "3. Policy Eval",
        label_zh: "3. 策略预测",
        target: WorkflowTarget::Panel("robotics_assembly_lab"),
    },
    WorkflowStepSpec {
        index: 3,
        label_en: "4. 3D Replay",
        label_zh: "4. 3D 回放",
        target: WorkflowTarget::Panel("dviz_view"),
    },
];

/// Ordered 4-step real hardware / 20T edge closed loop.
pub const REAL_STEPS: [WorkflowStepSpec; STEP_COUNT] = [
    WorkflowStepSpec {
        index: 0,
        label_en: "1. Rig Setup",
        label_zh: "1. 实机接入",
        target: WorkflowTarget::Screen {
            screen: Screen::Hardware,
            simulation: false,
        },
    },
    WorkflowStepSpec {
        index: 1,
        label_en: "2. Real Capture",
        label_zh: "2. 实机采集",
        target: WorkflowTarget::Screen {
            screen: Screen::Record,
            simulation: false,
        },
    },
    WorkflowStepSpec {
        index: 2,
        label_en: "3. Policy Train",
        label_zh: "3. 实机训练",
        target: WorkflowTarget::Panel("nexus_train"),
    },
    WorkflowStepSpec {
        index: 3,
        label_en: "4. 20T Live",
        label_zh: "4. 20T 运行",
        target: WorkflowTarget::Panel("node_status"),
    },
];

impl WorkflowTrack {
    /// Shader uniform value (`0.0` = SIM blue accent, `1.0` = REAL emerald accent).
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

    pub fn mode_label(self, language: Language) -> &'static str {
        match (self, language) {
            (WorkflowTrack::Sim, Language::Chinese) => "SIM 仿真",
            (WorkflowTrack::Sim, Language::English) => "SIM Loop",
            (WorkflowTrack::Real, Language::Chinese) => "REAL 实机/20T",
            (WorkflowTrack::Real, Language::English) => "REAL / 20T",
        }
    }

    /// Explicit source & safety guard badge text (`ST-21` + `ST-17`).
    ///
    /// Includes the active step counter (`[k/4]`) when on a mapped step so users
    /// can read workflow, step index, and data provenance in one glance.
    pub fn source_badge(self, active_step: Option<usize>, language: Language) -> String {
        let step_tag = active_step
            .map(|idx| format!(" [{}/{}]", idx + 1, STEP_COUNT))
            .unwrap_or_default();
        match (self, language) {
            (WorkflowTrack::Sim, Language::Chinese) => {
                format!("SIM 仿真源{step_tag} · 产物不代表实机就绪")
            }
            (WorkflowTrack::Sim, Language::English) => {
                format!("SIM Source{step_tag} · Not hardware-qualified")
            }
            (WorkflowTrack::Real, Language::Chinese) => {
                format!("REAL 实机/20T{step_tag} · 低速受监督 · 禁仿真替代")
            }
            (WorkflowTrack::Real, Language::English) => {
                format!("REAL/20T{step_tag} · Supervised · No sim fallback")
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
    if let Some(panel) = selected_panel {
        return match panel {
            "robot_manager" => (WorkflowTrack::Sim, Some(0)),
            "robotics_training_lab" | "aisle_task" | "aisle_scene" | "nexus_setup" => {
                (WorkflowTrack::Sim, Some(1))
            }
            "robotics_assembly_lab" | "aisle_run" => (WorkflowTrack::Sim, Some(2)),
            "dviz_view" | "dviz_nav" | "aisle_evidence" => (WorkflowTrack::Sim, Some(3)),
            "node_status" | "hardware_live_mirror" | "slam_nav_console" => {
                (WorkflowTrack::Real, Some(3))
            }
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
            (WorkflowTrack::Sim, Some(0))
        );
        assert_eq!(
            resolve(
                WorkflowTrack::Real,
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
        assert!(sim_zh.contains("SIM") && sim_zh.contains("[2/4]") && sim_zh.contains("不代表实机就绪"));

        let real_zh = WorkflowTrack::Real.source_badge(Some(0), Language::Chinese);
        assert!(real_zh.contains("REAL") && real_zh.contains("[1/4]") && real_zh.contains("禁仿真替代"));

        let sim_en = WorkflowTrack::Sim.source_badge(Some(2), Language::English);
        assert!(sim_en.contains("SIM") && sim_en.contains("[3/4]") && sim_en.contains("Not hardware-qualified"));

        let real_en = WorkflowTrack::Real.source_badge(Some(3), Language::English);
        assert!(real_en.contains("REAL/20T") && real_en.contains("[4/4]") && real_en.contains("No sim fallback"));
    }

    #[test]
    fn real_step_targets_never_enable_simulation_fallback() {
        for step in REAL_STEPS {
            if let WorkflowTarget::Screen { simulation, .. } = step.target {
                assert!(!simulation, "real workflow step must explicitly set simulation=false");
            }
        }
    }
}

//! Track D Pt.2 — Multi-target Policy Rollout (`LocalWorkbenchSim`, `RemoteSimProtocol`, `ArpLiveRobot`)
//! with Gate C / C3 sign-off enforcement and E-STOP preemption.

use dorobot_studio_core::api::robotics::{
    ModelRecord, PolicyExecutionTarget, RemoteSimProtocolKind,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RolloutEvidenceGrade {
    LocalSim,
    SimCalibrated,
    BoardReal,
}

impl RolloutEvidenceGrade {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalSim => "PC_REAL",
            Self::SimCalibrated => "SIM_CALIBRATED",
            Self::BoardReal => "BOARD_REAL",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RolloutPlan {
    pub target: PolicyExecutionTarget,
    pub evidence_grade: RolloutEvidenceGrade,
    pub profile_id: String,
    pub model_key: String,
}

pub fn target_from_picker_index(idx: usize) -> &'static str {
    match idx {
        1 => "remote_sim_protocol",
        2 => "arp_live_robot",
        3 => "nexus_rollout",
        _ => "local_workbench_sim",
    }
}

pub fn validate_model_for_target(
    model: &ModelRecord,
    target: &PolicyExecutionTarget,
) -> Result<RolloutPlan, String> {
    if model.contract.robot_profile.starts_with("imported:") {
        return Err(
            "Imported robot is available for preview only; policy rollout is blocked.".into(),
        );
    }
    target.validate_gate_c()?;
    let evidence_grade = match target {
        PolicyExecutionTarget::LocalWorkbenchSim
        | PolicyExecutionTarget::NexusRollout { .. } => RolloutEvidenceGrade::LocalSim,
        PolicyExecutionTarget::RemoteSimProtocol { .. } => RolloutEvidenceGrade::SimCalibrated,
        PolicyExecutionTarget::ArpLiveRobot {
            c3_signoff_sha256, ..
        } => {
            if let Some(expected) = model
                .provenance
                .get("c3_signoff_sha256")
                .and_then(serde_json::Value::as_str)
            {
                if !expected.eq_ignore_ascii_case(c3_signoff_sha256.trim()) {
                    return Err(
                        "E_C3_SIGNOFF_MISMATCH: target c3_signoff_sha256 differs from model manifest"
                            .into(),
                    );
                }
            }
            RolloutEvidenceGrade::BoardReal
        }
    };
    Ok(RolloutPlan {
        target: target.clone(),
        evidence_grade,
        profile_id: model.contract.robot_profile.clone(),
        model_key: model.meta.reference.key(),
    })
}

/// Supervises live ARP VLA rollout safety invariants (lease, global E-STOP, inference timeout).
#[derive(Clone, Debug, Default)]
pub struct ArpLiveRolloutSupervisor {
    pub active: bool,
    pub estop_preempted: bool,
    pub last_reason: Option<String>,
}

impl ArpLiveRolloutSupervisor {
    pub fn check_tick(
        &mut self,
        global_estopped: bool,
        lease_alive: bool,
        predict_timed_out: bool,
    ) -> Result<(), String> {
        if global_estopped {
            self.active = false;
            self.estop_preempted = true;
            let msg = "E_ESTOP_PREEMPT: global E-STOP triggered during ArpLiveRobot rollout";
            self.last_reason = Some(msg.into());
            return Err(msg.into());
        }
        if !lease_alive {
            self.active = false;
            self.estop_preempted = true;
            let msg = "E_LEASE_LOST: ARP lease dropped; preempting into robot.estop";
            self.last_reason = Some(msg.into());
            return Err(msg.into());
        }
        if predict_timed_out {
            self.active = false;
            self.estop_preempted = true;
            let msg = "E_VLA_TIMEOUT: /predict_chunk timed out; preempting into robot.estop";
            self.last_reason = Some(msg.into());
            return Err(msg.into());
        }
        Ok(())
    }
}

pub fn describe_remote_sim_protocol(kind: RemoteSimProtocolKind) -> &'static str {
    match kind {
        RemoteSimProtocolKind::DsimTcp => "DSIM TCP",
        RemoteSimProtocolKind::SimControlV1 => "SimControlV1 HTTP",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_core::api::robotics::{BaseMode, ResourceMeta, ResourceRef, RobotContract};

    fn make_model(profile: &str, c3_sha: Option<&str>) -> ModelRecord {
        ModelRecord {
            meta: ResourceMeta {
                reference: ResourceRef {
                    id: "policy-demo".into(),
                    version: 1,
                },
                name: "Demo Policy".into(),
                description: String::new(),
            },
            contract: RobotContract {
                robot_profile: profile.into(),
                base_mode: BaseMode::Fixed,
                action_schema: "act".into(),
                observation_schema: "obs".into(),
                physics_profile: "sim".into(),
                sensor_profile: "cam3".into(),
            },
            path: std::path::PathBuf::from("ckpt"),
            source_job: Some("job-1".into()),
            training_step: Some(1000),
            provenance: match c3_sha {
                Some(h) => serde_json::json!({ "c3_signoff_sha256": h }),
                None => serde_json::json!({}),
            },
        }
    }

    #[test]
    fn policy_execution_target_dispatches_remote_sim_and_arp_live_with_s2_real_profiles() {
        let valid_sha = "a".repeat(64);
        // S2 traversal across real profiles in dorobot_profiles_snapshot.json
        let profile_ids = crate::unified_orchestration::all_snapshot_profile_ids();
        assert!(!profile_ids.is_empty());
        for must in [
            "g1_23dof_u1",
            "g1_29dof",
            "rebot_b601_rs",
            "dora_max",
            "unitree_g1_23dof_dex1",
            "unitree_g1_23dof_dex1_real",
        ] {
            assert!(
                profile_ids.iter().any(|p| p == must),
                "missing real profile {must} in snapshot"
            );
            let spec = crate::unified_orchestration::dynamic_profile_spec(must).unwrap();
            assert!(!spec.joint_names.is_empty());
            assert_eq!(spec.joint_names.len(), spec.units.len());

            // RemoteSimProtocol tags SIM_CALIBRATED for every real profile
            let m = make_model(must, Some(&valid_sha));
            let plan = validate_model_for_target(
                &m,
                &PolicyExecutionTarget::RemoteSimProtocol {
                    protocol: RemoteSimProtocolKind::DsimTcp,
                    control_endpoint: "http://127.0.0.1:18510".into(),
                    data_endpoint: Some("127.0.0.1:18511".into()),
                },
            )
            .unwrap();
            assert_eq!(plan.evidence_grade.as_str(), "SIM_CALIBRATED");
        }

        // imported:* always fails closed
        let imported = make_model("imported:deadbeef", Some(&valid_sha));
        assert!(validate_model_for_target(&imported, &PolicyExecutionTarget::LocalWorkbenchSim).is_err());

        // ArpLiveRobot requires HTTPS/WSS for non-loopback + 64-hex C3 sign-off
        let real_m = make_model("unitree_g1_23dof_dex1_real", Some(&valid_sha));
        assert!(validate_model_for_target(
            &real_m,
            &PolicyExecutionTarget::ArpLiveRobot {
                robot_id: "g1-01".into(),
                arp_ws_url: "ws://robot.example.com:8765".into(),
                zenoh_endpoint: "tcp/robot.example.com:7447".into(),
                vla_server_url: "https://vla.example.com".into(),
                c3_signoff_sha256: valid_sha.clone(),
            }
        )
        .is_err());
        assert!(validate_model_for_target(
            &real_m,
            &PolicyExecutionTarget::ArpLiveRobot {
                robot_id: "g1-01".into(),
                arp_ws_url: "wss://robot.example.com:8765".into(),
                zenoh_endpoint: "tcp/robot.example.com:7447".into(),
                vla_server_url: "https://vla.example.com".into(),
                c3_signoff_sha256: "short".into(),
            }
        )
        .is_err());
        let ok_live = validate_model_for_target(
            &real_m,
            &PolicyExecutionTarget::ArpLiveRobot {
                robot_id: "g1-01".into(),
                arp_ws_url: "wss://robot.example.com:8765".into(),
                zenoh_endpoint: "tcp/robot.example.com:7447".into(),
                vla_server_url: "https://vla.example.com".into(),
                c3_signoff_sha256: valid_sha,
            },
        )
        .unwrap();
        assert_eq!(ok_live.evidence_grade, RolloutEvidenceGrade::BoardReal);

        // E-STOP / lease loss / timeout preemption
        let mut sup = ArpLiveRolloutSupervisor {
            active: true,
            ..Default::default()
        };
        assert!(sup.check_tick(false, true, false).is_ok());
        assert!(sup.check_tick(false, false, false).is_err());
        assert!(sup.estop_preempted);
        assert!(sup.check_tick(false, true, true).unwrap_err().contains("E_VLA_TIMEOUT"));
        assert!(sup.check_tick(true, true, false).unwrap_err().contains("E_ESTOP_PREEMPT"));

        // Service-level legacy real_hardware=true without ArpLiveRobot returns E_EXEC_TARGET_REQUIRED
        let req = dorobot_studio_core::api::robotics::JobRequest {
            operation: dorobot_studio_core::api::robotics::JobOperation::RunModel,
            task: None,
            scene: None,
            model: None,
            dataset: None,
            skill: None,
            orchestration: None,
            robot_id: None,
            parameters: serde_json::json!({ "real_hardware": true }),
            agent: None,
        };
        let err = dorobot_studio_core::api::robotics::validate_execution_target(&req).unwrap_err();
        assert!(err.contains("E_EXEC_TARGET_REQUIRED"), "got: {err}");
    }

    #[test]
    fn nexus_rollout_gate_c_and_honest_evidence_grade() {
        assert_eq!(target_from_picker_index(3), "nexus_rollout");
        let m = make_model("so101_follower", None);
        let empty = PolicyExecutionTarget::NexusRollout {
            checkpoint: std::path::PathBuf::new(),
            rollout_steps: 300,
        };
        assert!(validate_model_for_target(&m, &empty)
            .unwrap_err()
            .contains("WAIT_CHECKPOINT"));
        let zero_steps = PolicyExecutionTarget::NexusRollout {
            checkpoint: std::path::PathBuf::from("ckpt/act"),
            rollout_steps: 0,
        };
        assert!(validate_model_for_target(&m, &zero_steps)
            .unwrap_err()
            .contains("E_INPUT_INVALID"));
        let ok = PolicyExecutionTarget::NexusRollout {
            checkpoint: std::path::PathBuf::from("ckpt/act"),
            rollout_steps: 300,
        };
        let plan = validate_model_for_target(&m, &ok).unwrap();
        assert_eq!(plan.evidence_grade, RolloutEvidenceGrade::LocalSim);
        assert_eq!(plan.evidence_grade.as_str(), "PC_REAL");
    }
}

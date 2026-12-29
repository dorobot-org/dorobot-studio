//! Release QA manifest, cloud record verification, and remote training contracts for DoRobot Studio.

pub mod compute_nodes;
pub mod release;
pub mod ssh_provision;
pub mod train_gateway;
pub mod training;

use dorobot_studio_core::i18n::Language;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub use compute_nodes::{
    ArtifactFileEntry, ComputeNodeConfig, ComputeNodeLiveSnapshot, ComputeNodeStore,
    DaemonSupervisorKind, JobArtifactsResponse, JobTelemetrySnapshot, LossCurvePoint, NodeAuthKind,
    NodeGpuTelemetry, NodeRuntimeSecret, NodeStatusResponse, NodeTransportMode,
};
pub use release::{QaMetrics, RecordingReleaseAdapter, ReleaseError, ReleaseManifest};
pub use ssh_provision::{
    download_and_verify_checkpoint, expand_remote_root_for_scp, expand_remote_root_for_sh,
    expand_remote_root_for_systemd, NodeProvisionManager, RemoteNodeProbeReport, SshTunnelHandle,
    SystemOpenSshRunner, VerifiedCheckpointImport, WORKER_ALLOWLIST_SCRIPTS,
};
pub use train_gateway::{
    InProcessTrainingClient, TrainingGatewayConfig, TrainingGatewayCore,
    TrainingGatewayHttpConfig, TrainingGatewayHttpServer, DAEMON_VERSION,
};
pub use training::{
    ClosedLoopService, HttpTrainingClient, RemoteTrainingSnapshot, RemoteTrainingWorker,
    TrainingError, TrainingJobPhase, TrainingJobRequest, TrainingTargetConfig, TrainingTransport,
    TrainingTransportClient,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentMode {
    #[default]
    Sim,
    Real,
}

impl EnvironmentMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sim => "sim",
            Self::Real => "real",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatasetFormat {
    #[default]
    WorkbenchBundle,
    #[serde(rename = "lerobot_v3")]
    LeRobotV3,
}

impl DatasetFormat {
    pub const fn label(self) -> &'static str {
        match self {
            Self::WorkbenchBundle => "workbench_bundle",
            Self::LeRobotV3 => "lerobot_v3",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudRecordRef {
    pub record_id: String,
    pub project: String,
    pub scene: String,
    pub device_id: String,
    pub task_id: String,
    pub closure_sha256: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeTier {
    #[serde(rename = "cloud_910b")]
    Cloud910B,
    #[default]
    #[serde(rename = "edge_5090")]
    Edge5090,
    #[serde(rename = "edge_310p")]
    Edge310P,
    DoraPai,
    #[serde(rename = "edge_20t")]
    Edge20T,
}

impl ComputeTier {
    pub const CANONICAL_ORDER: [Self; 5] = [
        Self::Cloud910B,
        Self::Edge5090,
        Self::Edge310P,
        Self::DoraPai,
        Self::Edge20T,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Cloud910B => "cloud_910b",
            Self::Edge5090 => "edge_5090",
            Self::Edge310P => "edge_310p",
            Self::DoraPai => "dora_pai",
            Self::Edge20T => "edge_20t",
        }
    }

    pub const fn default_enabled(self) -> bool {
        !matches!(self, Self::Cloud910B)
    }

    pub const fn status_note(self) -> &'static str {
        match self {
            Self::Cloud910B => "NOT_ONLINE",
            Self::Edge5090 => "edge_gpu_ready",
            Self::Edge310P => "edge_npu_target",
            Self::DoraPai => "edge_npu_target",
            Self::Edge20T => "board_preview",
        }
    }

    pub const fn target_soc(self) -> &'static str {
        match self {
            Self::Cloud910B => "Ascend910B",
            Self::Edge5090 => "RTX5090",
            Self::Edge310P => "Ascend310P3",
            Self::DoraPai => "Ascend310B1",
            Self::Edge20T => "Ascend310B1",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputeTierStatus {
    pub tier: ComputeTier,
    pub enabled: bool,
    pub status_note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierWeightPin {
    pub tier: ComputeTier,
    pub target_soc: String,
    #[serde(default)]
    pub profile_id: String,
    #[serde(default)]
    pub release_sha256: String,
    pub weights_sha256: String,
    #[serde(default)]
    pub artifact_kind: String,
    #[serde(default)]
    pub artifact_sha256: String,
    pub provenance: EnvironmentMode,
    pub sim_to_real_signed_off: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct C3SignOffRecord {
    pub release_sha256: String,
    pub checkpoint_sha256: String,
    pub artifact_sha256: String,
    pub profile_id: String,
    pub tier: ComputeTier,
    pub target_soc: String,
    pub signer: String,
    pub evidence_note: String,
    pub signed_at_utc: String,
}

impl C3SignOffRecord {
    pub fn matches_pin(&self, pin: &TierWeightPin) -> bool {
        self.tier == pin.tier
            && self.target_soc == pin.target_soc
            && self.profile_id == pin.profile_id
            && self.release_sha256 == pin.release_sha256
            && self.checkpoint_sha256 == pin.weights_sha256
            && self.artifact_sha256 == pin.artifact_sha256
            && !self.signer.trim().is_empty()
            && !self.evidence_note.trim().is_empty()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RobotProfileId {
    #[default]
    #[serde(rename = "unitree_g1_23dof_dex1")]
    UnitreeG1Dex1,
    #[serde(rename = "agibot_a2")]
    AgiBotA2,
    #[serde(rename = "agibot_a3")]
    AgiBotA3,
    #[serde(rename = "deeprobotics_dog")]
    DeepRoboticsDog,
    #[serde(rename = "q1")]
    Q1,
    #[serde(rename = "dora_max")]
    DoraMax,
    #[serde(rename = "rebot_b601_rs")]
    RebotB601Rs,
    #[serde(rename = "so101_follower")]
    So101Follower,
    #[serde(rename = "adora_nano")]
    AdoraNano,
}

impl RobotProfileId {
    /// Map exact real `dorobot/configs/robot_profiles/*.json` and calibration `robot_type` strings.
    pub fn from_profile_id(profile_id: &str) -> Option<Self> {
        match profile_id.trim() {
            "unitree_g1_23dof_dex1"
            | "unitree_g1_23dof_dex1_real"
            | "unitree_g1_23dof_dex1_real_r0"
            | "unitree_g1_23dof_dex1_real_bringup"
            | "unitree_g1_23dof_dex1_isaac_controllers"
            | "g1_23dof"
            | "g1_23dof_u1"
            | "g1_29dof" => Some(Self::UnitreeG1Dex1),
            "agibot_a2" => Some(Self::AgiBotA2),
            "agibot_a3" | "agibot_a3_vlm_nav" => Some(Self::AgiBotA3),
            "deeprobotics_dog" => Some(Self::DeepRoboticsDog),
            "q1" => Some(Self::Q1),
            "dora_max" => Some(Self::DoraMax),
            "rebot_b601_rs" => Some(Self::RebotB601Rs),
            "so101_follower" | "so101" | "so100" => Some(Self::So101Follower),
            "adora_nano" => Some(Self::AdoraNano),
            _ => None,
        }
    }

    pub const fn canonical_profile_id(self) -> &'static str {
        match self {
            Self::UnitreeG1Dex1 => "unitree_g1_23dof_dex1",
            Self::AgiBotA2 => "agibot_a2",
            Self::AgiBotA3 => "agibot_a3",
            Self::DeepRoboticsDog => "deeprobotics_dog",
            Self::Q1 => "q1",
            Self::DoraMax => "dora_max",
            Self::RebotB601Rs => "rebot_b601_rs",
            Self::So101Follower => "so101_follower",
            Self::AdoraNano => "adora_nano",
        }
    }

    pub const fn has_real_hands(self) -> bool {
        !matches!(self, Self::AgiBotA3 | Self::DeepRoboticsDog | Self::Q1)
    }

    pub fn capability_notice(self, lang: Language) -> Option<&'static str> {
        match (self, lang) {
            (Self::UnitreeG1Dex1, _)
            | (Self::RebotB601Rs, _)
            | (Self::So101Follower, _)
            | (Self::AdoraNano, _) => None,
            (Self::AgiBotA2, Language::Chinese) => {
                Some("A2 实机驱动主题契约待硬件停机检查门核实")
            }
            (Self::AgiBotA2, Language::English) => {
                Some("A2 driver contract awaits Hardware Stop Gate confirmation")
            }
            (Self::AgiBotA3, Language::Chinese) => {
                Some("A3 无真手，已降级为 VLM/Nav 能力门禁模式")
            }
            (Self::AgiBotA3, Language::English) => {
                Some("A3 has no real hands; capability-gated to VLM/Nav mode")
            }
            (Self::DeepRoboticsDog, Language::Chinese) => {
                Some("四足狗为纯速度底盘，无夹爪，已启用能力门禁")
            }
            (Self::DeepRoboticsDog, Language::English) => {
                Some("DeepRobotics quadruped is velocity-only without grippers; capability-gated")
            }
            (Self::Q1, Language::Chinese) => {
                Some("Q1 为纯速度模式，无夹爪，已启用能力门禁")
            }
            (Self::Q1, Language::English) => {
                Some("Q1 is velocity-only without grippers; capability-gated")
            }
            (Self::DoraMax, Language::Chinese) => {
                Some("DORA MAX 轮式双 RM65 臂 · 左右标定与底盘升降接口待现场核实")
            }
            (Self::DoraMax, Language::English) => {
                Some("DORA MAX wheeled dual RM65 · calibration & chassis/lift topics pending field check")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClosedLoopState {
    pub releases: Vec<ReleaseManifest>,
    pub remote_training: RemoteTrainingSnapshot,
    pub tier_statuses: Vec<ComputeTierStatus>,
    pub tier_pins: Vec<TierWeightPin>,
    pub last_release_has_real_hands: Option<bool>,
    pub last_capability_notice: Option<String>,
    #[serde(default)]
    pub c3_sign_offs: Vec<C3SignOffRecord>,
    #[serde(default)]
    pub last_deploy_check: Option<String>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_error_status: Option<u16>,
    #[serde(default)]
    pub last_error_code: Option<String>,
    #[serde(default)]
    pub last_error_recoverable: Option<bool>,
    #[serde(default)]
    pub local_training_service: crate::managed_services::ManagedServiceStatus,
    #[serde(default)]
    pub compute_nodes: Vec<ComputeNodeConfig>,
    #[serde(default)]
    pub selected_compute_node_id: Option<String>,
    #[serde(default)]
    pub compute_node_live: Option<ComputeNodeLiveSnapshot>,
    #[serde(default)]
    pub node_provision_status: Option<String>,
    #[serde(default)]
    pub active_telemetry: Option<JobTelemetrySnapshot>,
    #[serde(default)]
    pub last_imported_checkpoint_dir: Option<PathBuf>,
    #[serde(default)]
    pub last_imported_checkpoint_sha256: Option<String>,
    pub busy: bool,
}

impl ClosedLoopState {
    pub fn has_valid_sign_off(&self, pin: &TierWeightPin) -> bool {
        self.c3_sign_offs.iter().any(|rec| rec.matches_pin(pin))
    }
}

impl Default for ClosedLoopState {
    fn default() -> Self {
        let tier_statuses = ComputeTier::CANONICAL_ORDER
            .into_iter()
            .map(|tier| ComputeTierStatus {
                tier,
                enabled: tier.default_enabled(),
                status_note: tier.status_note().to_string(),
            })
            .collect();
        Self {
            releases: Vec::new(),
            remote_training: RemoteTrainingSnapshot::default(),
            tier_statuses,
            tier_pins: Vec::new(),
            last_release_has_real_hands: None,
            last_capability_notice: None,
            c3_sign_offs: Vec::new(),
            last_deploy_check: None,
            last_error: None,
            last_error_status: None,
            last_error_code: None,
            last_error_recoverable: None,
            local_training_service: crate::managed_services::ManagedServiceStatus::default(),
            compute_nodes: Vec::new(),
            selected_compute_node_id: None,
            compute_node_live: None,
            node_provision_status: None,
            active_telemetry: None,
            last_imported_checkpoint_dir: None,
            last_imported_checkpoint_sha256: None,
            busy: false,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ClosedLoopIntent {
    BuildRelease {
        dataset_root: PathBuf,
        release_id: String,
        robot: RobotProfileId,
        profile_id: String,
        provenance: EnvironmentMode,
        qa: QaMetrics,
    },
    BuildReleaseFromCloudRecord {
        dataset_root: PathBuf,
        release_id: String,
        profile_id: String,
        provenance: EnvironmentMode,
        qa: QaMetrics,
        record: dorobot_studio_core::collection_task_client::CloudRecord,
    },
    VerifyRelease {
        expected_root: PathBuf,
        manifest: ReleaseManifest,
    },
    RegisterVerifiedRelease {
        manifest: ReleaseManifest,
    },
    RegisterTierPin {
        pin: TierWeightPin,
    },
    SignOffSimToReal {
        tier: ComputeTier,
        signer: String,
        evidence_note: String,
    },
    RevokeSimToRealSignOff,
    ValidateTierDeploy {
        tier: ComputeTier,
        target_env: EnvironmentMode,
    },
    SubmitVerifiedReleaseTraining {
        config: TrainingTargetConfig,
        job_id: String,
        expected_root: PathBuf,
        manifest: ReleaseManifest,
        dataset_uri: String,
        policy_arch: String,
        epochs: u32,
    },
    CancelRemoteTraining,
    ProbeLocalTrainingEnvironment,
    SubmitManagedLocalTraining {
        job_id: String,
        expected_root: PathBuf,
        manifest: ReleaseManifest,
        policy_arch: String,
        epochs: u32,
        data_root: Option<PathBuf>,
    },
    StopManagedLocalTraining,
    LoadComputeNodes {
        data_root: PathBuf,
    },
    SaveComputeNode {
        data_root: PathBuf,
        node: ComputeNodeConfig,
    },
    ProvisionComputeNode {
        data_root: PathBuf,
        node_id: String,
    },
    DecommissionComputeNode {
        data_root: PathBuf,
        node_id: String,
        cancel_confirmed: bool,
        purge_work_history: bool,
    },
    RemoveComputeNode {
        data_root: PathBuf,
        node_id: String,
    },
    SelectComputeNode {
        node_id: Option<String>,
    },
    ProbeComputeNode {
        node_id: String,
        token: Option<String>,
        local_tunnel_url: Option<String>,
    },
    ImportCompletedCheckpoint {
        job_id: String,
        expected_ckpt_sha: String,
        expected_release_sha: String,
        models_root: PathBuf,
        model_id: String,
    },
    ClearError,
}

pub fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

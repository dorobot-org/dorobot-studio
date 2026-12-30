//! In-page Virtual VR simulator, unified ARP/Zenoh/DSIM protocol console,
//! and closed-loop QA-release -> remote-training controls.
//!
//! Mounted inside `Section::Capture`, `Section::Orchestration`, and `Section::Train`
//! without touching `plugins/orchestration` or disturbing existing `self.actions`/`self.fields`
//! test contracts.

use super::*;
use crate::{
    closed_loop::{
        is_valid_sha256_hex, ClosedLoopIntent, ComputeTier, EnvironmentMode,
        RecordingReleaseAdapter, RobotProfileId, TierWeightPin, TrainingJobPhase,
        TrainingTargetConfig, TrainingTransport,
    },
    managed_services::{ManagedServicePhase, ServiceOwnership},
    qr_code::encode_qr_matrix,
    unified_orchestration::{
        default_demo_sequence, default_leader_baud_rate, default_teleop_input_for_profile,
        pico4_controller_cheat_sheet, recommended_engine_for_simulator,
        validate_serial_leader_config, CaptureStage, ExecutionEngineKind, SerialLeaderConfig,
        SimVrGesture, SimVrPose, TeleopInputSource, UnifiedOrchIntent, UnifiedOrchSnapshot,
        UnifiedSequenceStep, VrInputSource, START_ALIGN_TOLERANCE_M,
    },
};
use dorobot_studio_core::{
    api::nexus::{NexusIntent, NexusKind, NexusSettings},
    collection_task_client::CloudRecord,
    guided_session::TrackingState,
};
use dorobot_ux::kit::SparkWidgetRefExt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TrainExecutionMode {
    /// Default for G1 closed-loop tests and locked-release training.
    #[default]
    LocalSealedLoop,
    /// Lightweight local LeRobot v3 ACT training directly through `api::nexus::Nexus`.
    LocalNexusAct,
    /// Remote SSH compute-node training cluster.
    RemoteSshCluster,
}

fn format_unicode_loss_sparkline(history: &[(u64, f64)]) -> String {
    if history.is_empty() {
        return "—".into();
    }
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let vals: Vec<f64> = history.iter().rev().take(16).rev().map(|(_, v)| *v).collect();
    let min_v = vals.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = (max_v - min_v).max(1e-9);
    vals.into_iter()
        .map(|v| {
            let norm = ((v - min_v) / span).clamp(0.0, 1.0);
            BARS[(norm * 7.0).round() as usize]
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct SimVrUi {
    // Fold-1 HUD chips & disclosure toggles
    hud_arp_chip: Option<WidgetRef>,
    hud_dsim_chip: Option<WidgetRef>,
    hud_xr_chip: Option<WidgetRef>,
    hud_rec_chip: Option<WidgetRef>,
    hud_gate_chip: Option<WidgetRef>,
    hud_c3_chip: Option<WidgetRef>,
    debug_vr_toggle: Option<WidgetRef>,
    debug_vr_body: Option<WidgetRef>,
    pico4_diag_toggle: Option<WidgetRef>,
    pico4_diag_body: Option<WidgetRef>,
    cloud_record_toggle: Option<WidgetRef>,
    cloud_record_body: Option<WidgetRef>,
    // Zero-CLI managed environment & PICO 4 pairing controls
    btn_start_sim_env: Option<WidgetRef>,
    sim_env_starting_row: Option<WidgetRef>,
    sim_env_starting_label: Option<WidgetRef>,
    btn_cancel_sim_env: Option<WidgetRef>,
    sim_env_err_banner: Option<WidgetRef>,
    sim_env_running_box: Option<WidgetRef>,
    btn_pair_pico4: Option<WidgetRef>,
    btn_stop_sim_env: Option<WidgetRef>,
    pico4_pair_card: Option<WidgetRef>,
    pico4_mode_pick: Option<WidgetRef>,
    pico4_lan_row: Option<WidgetRef>,
    pico4_lan_pick: Option<WidgetRef>,
    pico4_relay_row: Option<WidgetRef>,
    pico4_relay_input: Option<WidgetRef>,
    pico4_relay_url_preview: Option<WidgetRef>,
    btn_pico4_relay_apply: Option<WidgetRef>,
    pico4_qr_box: Option<WidgetRef>,
    pico4_qr_image: Option<WidgetRef>,
    pico4_qr_toggle: Option<WidgetRef>,
    pico4_qr_body: Option<WidgetRef>,
    pico4_short_url_label: Option<WidgetRef>,
    btn_pico4_copy_short_url: Option<WidgetRef>,
    pico4_pin_label: Option<WidgetRef>,
    btn_pico4_copy_url: Option<WidgetRef>,
    btn_pico4_rotate_pin: Option<WidgetRef>,
    pico4_guide_label: Option<WidgetRef>,
    btn_pico4_stop: Option<WidgetRef>,
    btn_help_pico4_pair: Option<WidgetRef>,
    btn_help_gate_10cm: Option<WidgetRef>,
    btn_help_record_lifecycle: Option<WidgetRef>,
    btn_help_qa_seal: Option<WidgetRef>,
    btn_help_c3_signoff: Option<WidgetRef>,
    adv_conn_toggle: Option<WidgetRef>,
    adv_conn_body: Option<WidgetRef>,
    // Adaptive recording primary slot
    btn_rec_primary: Option<WidgetRef>,
    btn_rec_mark_inline: Option<WidgetRef>,
    btn_rec_discard_inline: Option<WidgetRef>,
    start_gate_bar: Option<WidgetRef>,
    // Capture / Orchestration virtual VR controls
    safety_banner_label: Option<WidgetRef>,
    next_step_label: Option<WidgetRef>,
    atomic_steps_label: Option<WidgetRef>,
    pico4_status_label: Option<WidgetRef>,
    pico4_cheatsheet_label: Option<WidgetRef>,
    diag_detail_label: Option<WidgetRef>,
    status_label: Option<WidgetRef>,
    dsim_endpoint_input: Option<WidgetRef>,
    btn_start_loopback: Option<WidgetRef>,
    btn_disconnect: Option<WidgetRef>,
    btn_cycle_engine: Option<WidgetRef>,
    btn_cycle_vr_source: Option<WidgetRef>,
    btn_cycle_profile: Option<WidgetRef>,
    btn_calibrate_xr: Option<WidgetRef>,
    btn_toggle_grip: Option<WidgetRef>,
    btn_move_fwd: Option<WidgetRef>,
    btn_move_back: Option<WidgetRef>,
    btn_pinch: Option<WidgetRef>,
    btn_open_palm: Option<WidgetRef>,
    btn_tracking_lost: Option<WidgetRef>,
    btn_tracking_ok: Option<WidgetRef>,
    btn_rec_start: Option<WidgetRef>,
    btn_home: Option<WidgetRef>,
    btn_rec_mark: Option<WidgetRef>,
    btn_rec_stop: Option<WidgetRef>,
    btn_rec_save: Option<WidgetRef>,
    btn_rec_discard: Option<WidgetRef>,
    btn_next_episode: Option<WidgetRef>,
    btn_open_web_vr: Option<WidgetRef>,
    btn_estop: Option<WidgetRef>,
    btn_rearm: Option<WidgetRef>,
    btn_build_release: Option<WidgetRef>,
    btn_connect_dsim: Option<WidgetRef>,
    btn_dsim_step: Option<WidgetRef>,
    btn_run_unified_seq: Option<WidgetRef>,
    btn_cancel_unified_seq: Option<WidgetRef>,
    seq_receipts_label: Option<WidgetRef>,
    seq_failed_row: Option<WidgetRef>,
    btn_seq_home_and_rerun: Option<WidgetRef>,
    btn_seq_goto_data: Option<WidgetRef>,
    // Train / Models closed-loop remote training & 4-tier export controls
    btn_mode_nexus_act: Option<WidgetRef>,
    btn_mode_local_gpu: Option<WidgetRef>,
    btn_mode_remote_cluster: Option<WidgetRef>,
    cl_sealed_loop_box: Option<WidgetRef>,
    // Adapter 1 / 2 / 4: NexusSim capture, TeleopInputSource, local ACT & Nexus rollout controls
    capture_engine_pick: Option<WidgetRef>,
    capture_source_pick: Option<WidgetRef>,
    capture_serial_row: Option<WidgetRef>,
    capture_serial_leader_input: Option<WidgetRef>,
    capture_serial_calib_input: Option<WidgetRef>,
    capture_serial_check_btn: Option<WidgetRef>,
    capture_synthetic_hint: Option<WidgetRef>,
    nexus_capture_card: Option<WidgetRef>,
    nexus_cap_leader_input: Option<WidgetRef>,
    nexus_cap_calib_input: Option<WidgetRef>,
    nexus_cap_python_input: Option<WidgetRef>,
    nexus_cap_output_root_input: Option<WidgetRef>,
    nexus_cap_ep_input: Option<WidgetRef>,
    nexus_cap_synth_chk: Option<WidgetRef>,
    nexus_cap_seeded: bool,
    nexus_train_seeded: bool,
    nexus_rollout_seeded: bool,
    pending_use_open_ds_fill: bool,
    nexus_train_completed_ckpt: Option<String>,
    btn_nexus_cap_start: Option<WidgetRef>,
    btn_nexus_cap_stop: Option<WidgetRef>,
    btn_nexus_cap_reset: Option<WidgetRef>,
    btn_nexus_cap_pause: Option<WidgetRef>,
    btn_nexus_cap_step: Option<WidgetRef>,
    btn_nexus_cap_record: Option<WidgetRef>,
    btn_nexus_cap_finish: Option<WidgetRef>,
    btn_nexus_cap_save: Option<WidgetRef>,
    btn_nexus_cap_discard: Option<WidgetRef>,
    btn_nexus_cap_open_ds: Option<WidgetRef>,
    btn_nexus_cap_to_train: Option<WidgetRef>,
    nexus_cap_status_lbl: Option<WidgetRef>,
    nexus_cap_log_lbl: Option<WidgetRef>,
    nexus_local_act_card: Option<WidgetRef>,
    pub(crate) nexus_train_dataset_input: Option<WidgetRef>,
    btn_nexus_use_open_ds: Option<WidgetRef>,
    btn_nexus_use_raw_dir: Option<WidgetRef>,
    nexus_train_steps_input: Option<WidgetRef>,
    btn_nexus_train_start: Option<WidgetRef>,
    btn_nexus_train_stop: Option<WidgetRef>,
    nexus_train_status_lbl: Option<WidgetRef>,
    pub(crate) nexus_train_spark: Option<WidgetRef>,
    nexus_train_loss_lbl: Option<WidgetRef>,
    nexus_train_log_lbl: Option<WidgetRef>,
    btn_nexus_train_to_rollout: Option<WidgetRef>,
    nexus_rollout_card: Option<WidgetRef>,
    pub(crate) nexus_rollout_ckpt_input: Option<WidgetRef>,
    pub(crate) nexus_rollout_steps_input: Option<WidgetRef>,
    btn_nexus_rollout_start: Option<WidgetRef>,
    btn_nexus_rollout_stop: Option<WidgetRef>,
    btn_nexus_rollout_replay: Option<WidgetRef>,
    nexus_rollout_status_lbl: Option<WidgetRef>,
    nexus_rollout_log_lbl: Option<WidgetRef>,
    cl_local_gpu_banner: Option<WidgetRef>,
    cl_remote_url_row: Option<WidgetRef>,
    cl_train_token_row: Option<WidgetRef>,
    btn_cl_submit_local: Option<WidgetRef>,
    cl_status_label: Option<WidgetRef>,
    cl_ckpt_sha_label: Option<WidgetRef>,
    btn_cl_fill_ckpt_sha: Option<WidgetRef>,
    cl_deploy_gate_bar: Option<WidgetRef>,
    cl_url_input: Option<WidgetRef>,
    cl_token_input: Option<WidgetRef>,
    cl_arch_input: Option<WidgetRef>,
    cl_epochs_input: Option<WidgetRef>,
    cl_artifact_sha_input: Option<WidgetRef>,
    cl_signer_input: Option<WidgetRef>,
    cl_evidence_input: Option<WidgetRef>,
    cl_cloud_record_input: Option<WidgetRef>,
    // M4 SSH Compute Nodes & live telemetry
    cl_node_manage_toggle: Option<WidgetRef>,
    cl_node_manage_body: Option<WidgetRef>,
    cl_node_banner: Option<WidgetRef>,
    cl_node_id_input: Option<WidgetRef>,
    cl_node_user_input: Option<WidgetRef>,
    cl_node_host_input: Option<WidgetRef>,
    cl_node_port_input: Option<WidgetRef>,
    cl_node_key_path_input: Option<WidgetRef>,
    cl_node_python_input: Option<WidgetRef>,
    btn_cl_node_save: Option<WidgetRef>,
    btn_cl_node_provision: Option<WidgetRef>,
    btn_cl_node_probe: Option<WidgetRef>,
    pub(super) btn_cl_node_purge_toggle: Option<WidgetRef>,
    btn_cl_node_remove: Option<WidgetRef>,
    pub(super) cl_node_purge_work_history: bool,
    pub(super) pending_decommission: Option<(PathBuf, String, bool, bool)>,
    cl_telemetry_label: Option<WidgetRef>,
    btn_cl_import_ckpt: Option<WidgetRef>,
    btn_cl_register_skill: Option<WidgetRef>,
    cl_node_manage_open: bool,
    cl_c3_open: bool,
    cl_nodes_loaded: bool,
    cl_c3_toggle: Option<WidgetRef>,
    cl_c3_body: Option<WidgetRef>,
    btn_cl_cloud_verify: Option<WidgetRef>,
    btn_cl_submit: Option<WidgetRef>,
    btn_cl_cancel: Option<WidgetRef>,
    btn_cl_pin_5090: Option<WidgetRef>,
    btn_cl_pin_310p: Option<WidgetRef>,
    btn_cl_pin_20t: Option<WidgetRef>,
    btn_cl_signoff: Option<WidgetRef>,
    btn_cl_revoke_signoff: Option<WidgetRef>,
    btn_cl_validate_deploy: Option<WidgetRef>,
    // Local pose cursor & persistent UI flags preserved across rebuilds
    local_pose: SimVrPose,
    last_dataset_root: Option<PathBuf>,
    last_profile_id: String,
    last_auto_filled_edge_sha: Option<String>,
    adv_conn_open: bool,
    pico4_panel_open: bool,
    pico4_qr_open: bool,
    pico4_relay_mode: bool,
    pub(crate) train_mode: TrainExecutionMode,
    pub(crate) train_remote_mode: bool,
    pub(crate) provisioning_notice_node: Option<String>,
    last_auto_engine_scene_key: String,
    last_auto_train_task_key: String,
    local_probe_requested: bool,
    pico4_lan_ips: Vec<String>,
    last_qr_url: Option<String>,
    last_pico4_phase: ManagedServicePhase,
    last_synced_relay_mode: Option<bool>,
    pub(crate) sim_mode_container: Option<WidgetRef>,
}

impl SimVrUi {
    fn clear(&mut self) {
        self.sim_mode_container = None;
        self.pico4_lan_ips.clear();
        self.last_qr_url = None;
        self.last_synced_relay_mode = None;
        self.hud_arp_chip = None;
        self.hud_dsim_chip = None;
        self.hud_xr_chip = None;
        self.hud_rec_chip = None;
        self.hud_gate_chip = None;
        self.hud_c3_chip = None;
        self.debug_vr_toggle = None;
        self.debug_vr_body = None;
        self.pico4_diag_toggle = None;
        self.pico4_diag_body = None;
        self.cloud_record_toggle = None;
        self.cloud_record_body = None;
        self.btn_start_sim_env = None;
        self.sim_env_starting_row = None;
        self.sim_env_starting_label = None;
        self.btn_cancel_sim_env = None;
        self.sim_env_err_banner = None;
        self.sim_env_running_box = None;
        self.btn_pair_pico4 = None;
        self.btn_stop_sim_env = None;
        self.pico4_pair_card = None;
        self.pico4_mode_pick = None;
        self.pico4_lan_row = None;
        self.pico4_lan_pick = None;
        self.pico4_relay_row = None;
        self.pico4_relay_input = None;
        self.pico4_relay_url_preview = None;
        self.btn_pico4_relay_apply = None;
        self.pico4_qr_box = None;
        self.pico4_qr_image = None;
        self.pico4_qr_toggle = None;
        self.pico4_qr_body = None;
        self.pico4_short_url_label = None;
        self.btn_pico4_copy_short_url = None;
        self.pico4_pin_label = None;
        self.btn_pico4_copy_url = None;
        self.btn_pico4_rotate_pin = None;
        self.pico4_guide_label = None;
        self.btn_pico4_stop = None;
        self.btn_help_pico4_pair = None;
        self.btn_help_gate_10cm = None;
        self.btn_help_record_lifecycle = None;
        self.btn_help_qa_seal = None;
        self.btn_help_c3_signoff = None;
        self.adv_conn_toggle = None;
        self.adv_conn_body = None;
        self.btn_rec_primary = None;
        self.btn_rec_mark_inline = None;
        self.btn_rec_discard_inline = None;
        self.start_gate_bar = None;
        self.safety_banner_label = None;
        self.next_step_label = None;
        self.atomic_steps_label = None;
        self.pico4_status_label = None;
        self.pico4_cheatsheet_label = None;
        self.diag_detail_label = None;
        self.status_label = None;
        self.dsim_endpoint_input = None;
        self.btn_start_loopback = None;
        self.btn_disconnect = None;
        self.btn_cycle_engine = None;
        self.btn_cycle_vr_source = None;
        self.btn_cycle_profile = None;
        self.btn_calibrate_xr = None;
        self.btn_toggle_grip = None;
        self.btn_move_fwd = None;
        self.btn_move_back = None;
        self.btn_pinch = None;
        self.btn_open_palm = None;
        self.btn_tracking_lost = None;
        self.btn_tracking_ok = None;
        self.btn_rec_start = None;
        self.btn_home = None;
        self.btn_rec_mark = None;
        self.btn_rec_stop = None;
        self.btn_rec_save = None;
        self.btn_rec_discard = None;
        self.btn_next_episode = None;
        self.btn_open_web_vr = None;
        self.btn_estop = None;
        self.btn_rearm = None;
        self.btn_build_release = None;
        self.btn_connect_dsim = None;
        self.btn_dsim_step = None;
        self.btn_run_unified_seq = None;
        self.btn_cancel_unified_seq = None;
        self.seq_receipts_label = None;
        self.seq_failed_row = None;
        self.btn_seq_home_and_rerun = None;
        self.btn_seq_goto_data = None;
        self.btn_mode_nexus_act = None;
        self.btn_mode_local_gpu = None;
        self.btn_mode_remote_cluster = None;
        self.cl_sealed_loop_box = None;
        self.capture_engine_pick = None;
        self.capture_source_pick = None;
        self.capture_serial_row = None;
        self.capture_serial_leader_input = None;
        self.capture_serial_calib_input = None;
        self.capture_serial_check_btn = None;
        self.capture_synthetic_hint = None;
        self.nexus_capture_card = None;
        self.nexus_cap_leader_input = None;
        self.nexus_cap_calib_input = None;
        self.nexus_cap_python_input = None;
        self.nexus_cap_output_root_input = None;
        self.nexus_cap_ep_input = None;
        self.nexus_cap_synth_chk = None;
        self.nexus_cap_seeded = false;
        self.nexus_train_seeded = false;
        self.nexus_rollout_seeded = false;
        self.btn_nexus_cap_start = None;
        self.btn_nexus_cap_stop = None;
        self.btn_nexus_cap_reset = None;
        self.btn_nexus_cap_pause = None;
        self.btn_nexus_cap_step = None;
        self.btn_nexus_cap_record = None;
        self.btn_nexus_cap_finish = None;
        self.btn_nexus_cap_save = None;
        self.btn_nexus_cap_discard = None;
        self.btn_nexus_cap_open_ds = None;
        self.btn_nexus_cap_to_train = None;
        self.nexus_cap_status_lbl = None;
        self.nexus_cap_log_lbl = None;
        self.nexus_local_act_card = None;
        self.nexus_train_dataset_input = None;
        self.btn_nexus_use_open_ds = None;
        self.btn_nexus_use_raw_dir = None;
        self.nexus_train_steps_input = None;
        self.btn_nexus_train_start = None;
        self.btn_nexus_train_stop = None;
        self.nexus_train_status_lbl = None;
        self.nexus_train_spark = None;
        self.nexus_train_loss_lbl = None;
        self.nexus_train_log_lbl = None;
        self.btn_nexus_train_to_rollout = None;
        self.nexus_rollout_card = None;
        self.nexus_rollout_ckpt_input = None;
        self.nexus_rollout_steps_input = None;
        self.btn_nexus_rollout_start = None;
        self.btn_nexus_rollout_stop = None;
        self.btn_nexus_rollout_replay = None;
        self.nexus_rollout_status_lbl = None;
        self.nexus_rollout_log_lbl = None;
        self.cl_local_gpu_banner = None;
        self.cl_remote_url_row = None;
        self.cl_train_token_row = None;
        self.btn_cl_submit_local = None;
        self.cl_status_label = None;
        self.cl_ckpt_sha_label = None;
        self.btn_cl_fill_ckpt_sha = None;
        self.cl_deploy_gate_bar = None;
        self.cl_url_input = None;
        self.cl_token_input = None;
        self.cl_arch_input = None;
        self.cl_epochs_input = None;
        self.cl_artifact_sha_input = None;
        self.cl_signer_input = None;
        self.cl_evidence_input = None;
        self.cl_cloud_record_input = None;
        self.cl_node_manage_toggle = None;
        self.cl_node_manage_body = None;
        self.cl_c3_toggle = None;
        self.cl_c3_body = None;
        self.cl_node_banner = None;
        self.cl_node_id_input = None;
        self.cl_node_user_input = None;
        self.cl_node_host_input = None;
        self.cl_node_port_input = None;
        self.cl_node_key_path_input = None;
        self.cl_node_python_input = None;
        self.btn_cl_node_save = None;
        self.btn_cl_node_provision = None;
        self.btn_cl_node_probe = None;
        self.btn_cl_node_purge_toggle = None;
        self.btn_cl_node_remove = None;
        self.cl_telemetry_label = None;
        self.btn_cl_import_ckpt = None;
        self.btn_cl_register_skill = None;
        self.btn_cl_cloud_verify = None;
        self.btn_cl_submit = None;
        self.btn_cl_cancel = None;
        self.btn_cl_pin_5090 = None;
        self.btn_cl_pin_310p = None;
        self.btn_cl_pin_20t = None;
        self.btn_cl_signoff = None;
        self.btn_cl_revoke_signoff = None;
        self.btn_cl_validate_deploy = None;
    }
}

fn make_card(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Card{width:Fill height:Fit flow:Down padding:10 spacing:8}
        });
        WidgetRef::script_from_value(vm, value)
    })
}

fn make_wrap_row(cx: &mut Cx, spacing: f64) -> WidgetRef {
    cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:Fill height:Fit flow:Right{wrap:true} spacing:#(spacing) align:Align{y:0.5}}
        });
        WidgetRef::script_from_value(vm, value)
    })
}

fn make_fit_action_button(cx: &mut Cx, text: &str) -> WidgetRef {
    let button = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Action{width:Fit padding:Inset{left:10 right:10 top:0 bottom:0}}
        });
        WidgetRef::script_from_value(vm, value)
    });
    button.set_text(cx, text);
    button
}

fn make_secondary_accent_button(cx: &mut Cx, text: &str) -> WidgetRef {
    let button = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.SecondaryAccent{width:Fill}
        });
        WidgetRef::script_from_value(vm, value)
    });
    button.set_text(cx, text);
    button
}

fn make_multi_line_label(cx: &mut Cx, text: &str, muted: bool, lines: usize) -> WidgetRef {
    let lbl = cx.with_vm(|vm| {
        let value = if muted {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Caption{width:Fill max_lines:#(lines) text_overflow:Ellipsis}
            })
        } else {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Body{width:Fill max_lines:#(lines) text_overflow:Ellipsis}
            })
        };
        WidgetRef::script_from_value(vm, value)
    });
    lbl.set_text(cx, text);
    lbl
}

fn make_row(cx: &mut Cx, spacing: f64) -> WidgetRef {
    cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:Fill height:Fit flow:Right spacing:#(spacing) align:Align{y:0.5}}
        });
        WidgetRef::script_from_value(vm, value)
    })
}

fn make_spacer(cx: &mut Cx, width: f64) -> WidgetRef {
    cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:#(width) height:1}
        });
        WidgetRef::script_from_value(vm, value)
    })
}

fn make_chip(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.StatusChip{}
        });
        WidgetRef::script_from_value(vm, value)
    })
}

fn make_status_banner(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.StatusBanner{}
        });
        WidgetRef::script_from_value(vm, value)
    })
}

fn make_pick(cx: &mut Cx, labels: &[String]) -> WidgetRef {
    let pick = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Pick{width:Fill height:28}
        });
        WidgetRef::script_from_value(vm, value)
    });
    if !labels.is_empty() {
        pick.as_drop_down().set_labels(cx, labels.to_vec());
        pick.as_drop_down().set_selected_item(cx, 0);
    }
    pick
}

fn make_sub_card(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Card{width:Fill height:Fit flow:Down padding:6 spacing:6}
        });
        WidgetRef::script_from_value(vm, value)
    })
}

fn make_pair_highlight_card(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.PairHighlightCard{}
        });
        WidgetRef::script_from_value(vm, value)
    })
}

fn make_help_btn(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.HelpBtn{}
        });
        WidgetRef::script_from_value(vm, value)
    })
}

fn format_deploy_gate_banner(raw: &str, en: bool) -> String {
    if !raw.contains("DEPLOY_OK") {
        return raw.to_string();
    }
    let mut tier = "";
    let mut soc = "";
    let mut env = "";
    let mut sha = "";
    for tok in raw.split_whitespace() {
        if let Some(v) = tok.strip_prefix("tier=") {
            tier = v;
        } else if let Some(v) = tok.strip_prefix("soc=") {
            soc = v;
        } else if let Some(v) = tok.strip_prefix("env=") {
            env = v;
        } else if let Some(v) = tok.strip_prefix("sha=") {
            sha = v;
        }
    }
    let target = if !soc.is_empty() { soc } else { tier };
    let env_lower = env.to_ascii_lowercase();
    let env_label = match env_lower.as_str() {
        "sim" => if en { "Sim" } else { "仿真" },
        "real" => if en { "Real" } else { "实机" },
        other => other,
    };
    let sha_short = sha.get(..8).unwrap_or(sha);
    if en {
        format!("Deploy Gate OK · {target} ({env_label}) · {sha_short}")
    } else {
        format!("部署门禁通过 · {target} ({env_label}) · {sha_short}")
    }
}

fn make_disclosure(cx: &mut Cx, title: &str, open: bool) -> WidgetRef {
    let btn = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Disclosure{width:Fill}
        });
        WidgetRef::script_from_value(vm, value)
    });
    btn.set_text(cx, &format!("{} {title}", if open { "▾" } else { "▸" }));
    btn
}

fn make_single_line_label(cx: &mut Cx, text: &str, muted: bool) -> WidgetRef {
    let lbl = cx.with_vm(|vm| {
        let value = if muted {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Caption{width:Fill max_lines:1 text_overflow:Ellipsis}
            })
        } else {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Body{width:Fill max_lines:1 text_overflow:Ellipsis}
            })
        };
        WidgetRef::script_from_value(vm, value)
    });
    lbl.set_text(cx, text);
    lbl
}

fn make_action_button(cx: &mut Cx, text: &str) -> WidgetRef {
    let button = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Action{width:Fill}
        });
        WidgetRef::script_from_value(vm, value)
    });
    button.set_text(cx, text);
    button
}

fn make_soft_danger_button(cx: &mut Cx, text: &str) -> WidgetRef {
    let button = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.SoftDanger{width:Fit}
        });
        WidgetRef::script_from_value(vm, value)
    });
    button.set_text(cx, text);
    button
}

fn make_primary_button(cx: &mut Cx, text: &str) -> WidgetRef {
    let button = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Primary{width:Fill}
        });
        WidgetRef::script_from_value(vm, value)
    });
    button.set_text(cx, text);
    button
}

fn make_input(cx: &mut Cx, text: &str, empty: &str) -> WidgetRef {
    let input = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Input{width:Fill height:28}
        });
        WidgetRef::script_from_value(vm, value)
    });
    input.set_text(cx, text);
    if let Some(mut ti) = input.borrow_mut::<TextInput>() {
        ti.set_empty_text(cx, empty.into());
    }
    input
}

fn make_labeled_input(
    cx: &mut Cx,
    input_id: &str,
    label_text: &str,
    value: &str,
    empty: &str,
    label_w: f64,
) -> (WidgetRef, WidgetRef) {
    let row = make_row(cx, 6.0);
    let lbl = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.FieldLabel{width:#(label_w) max_lines:1 text_overflow:Ellipsis}
        });
        WidgetRef::script_from_value(vm, v)
    });
    lbl.set_text(cx, label_text);
    let input = make_input(cx, value, empty);
    RoboticsPanel::append(cx, &row, &format!("{input_id}_label"), lbl);
    RoboticsPanel::append(cx, &row, input_id, input.clone());
    (row, input)
}

fn format_start_gate_summary(snap: &UnifiedOrchSnapshot, en: bool) -> (String, u8) {
    let g = &snap.start_gate;
    let active = snap.is_start_gate_active();
    let has_err = g.left_err_m.is_some() || g.right_err_m.is_some();
    if !active && !has_err {
        return (
            if en {
                "Gate: Sim (PICO 4 10cm)".into()
            } else {
                "门禁: Sim (接 PICO 4 启用)".into()
            },
            0u8,
        );
    }
    let fmt_hand = |tag: &str, err: Option<f64>| match err {
        Some(v) if v.is_finite() => {
            let cm = (v * 100.0).round() as i64;
            let mark = if v <= START_ALIGN_TOLERANCE_M + 1e-6 {
                "✓"
            } else {
                "✗"
            };
            format!("{tag} {cm}cm{mark}")
        }
        _ => format!("{tag} —"),
    };
    let l_txt = fmt_hand("L", g.left_err_m);
    let r_txt = fmt_hand("R", g.right_err_m);
    if g.ready {
        if en {
            (format!("Gate: {l_txt} {r_txt} · READY"), 1u8)
        } else {
            (format!("门禁: {l_txt} {r_txt} · 就绪"), 1u8)
        }
    } else {
        let short_reason = match g.block_reason.as_deref() {
            Some("RIGHT_HAND_OUT_OF_RANGE") => if en { "R>10cm" } else { "右手超10cm" },
            Some("LEFT_HAND_OUT_OF_RANGE") => if en { "L>10cm" } else { "左手超10cm" },
            Some("BOTH_HANDS_OUT_OF_RANGE") => if en { "L/R>10cm" } else { "双手超10cm" },
            Some("TRACKING_NOT_OK") => if en { "LOST" } else { "追踪丢失" },
            Some("ROBOT_NOT_HOMED") => if en { "HOME" } else { "待回Home" },
            Some("RELEASE_GRIP") => if en { "REL GRIP" } else { "松开Grip" },
            Some("RELEASE_TRIGGER") => if en { "REL TRIG" } else { "松开Trigger" },
            Some("XR_NOT_CALIBRATED") => if en { "CAL" } else { "待标定" },
            Some("ESTOP_LATCHED") => if en { "E-STOP" } else { "急停中" },
            Some(other) => other,
            None => if en { "ALIGN" } else { "待对齐" },
        };
        if en {
            (format!("Gate: {l_txt} {r_txt} · {short_reason}"), 3u8)
        } else {
            (format!("门禁: {l_txt} {r_txt} · {short_reason}"), 3u8)
        }
    }
}

impl RoboticsPanel {
    pub(super) fn build_sim_vr_panel(&mut self, cx: &mut Cx, parent: &WidgetRef) {
        self.sim_vr_ui.clear();
        self.real_capture_ui.clear_widgets();
        if self.section == Section::Orchestration {
            self.sim_vr_ui.pico4_panel_open = false;
        }
        if matches!(self.section, Section::Capture | Section::Orchestration) {
            let panel = self.column(cx);
            Self::append(cx, parent, "robotics_sim_vr_panel", panel.clone());
            self.build_env_switcher(cx, &panel);
            let sim_box = self.column(cx);
            Self::append(cx, &panel, "sim_mode_container", sim_box.clone());
            self.sim_vr_ui.sim_mode_container = Some(sim_box.clone());

            // Compact semantic HUD bar (ARP / DSIM / XR / Rec / Gate / C3).
            let hud = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit padding:Inset{top:2 bottom:2} flow:Right{wrap:true} spacing:4 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            for (slot_id, field_idx) in [
                ("hud_arp", 0),
                ("hud_dsim", 1),
                ("hud_xr", 2),
                ("hud_rec", 3),
                ("hud_gate", 4),
                ("hud_c3", 5),
            ] {
                let chip = make_chip(cx);
                Self::append(cx, &hud, slot_id, chip.clone());
                match field_idx {
                    0 => self.sim_vr_ui.hud_arp_chip = Some(chip),
                    1 => self.sim_vr_ui.hud_dsim_chip = Some(chip),
                    2 => self.sim_vr_ui.hud_xr_chip = Some(chip),
                    3 => self.sim_vr_ui.hud_rec_chip = Some(chip),
                    4 => self.sim_vr_ui.hud_gate_chip = Some(chip),
                    _ => self.sim_vr_ui.hud_c3_chip = Some(chip),
                }
            }
            Self::append(cx, &sim_box, "sim_vr_hud", hud);

            // Adapter 1 & 2: Explicit Execution Engine + Teleop Input Source selectors
            if self.section == Section::Capture {
                let adapter_card = make_card(cx);
                let eng_row = make_row(cx, 6.0);
                let eng_lbl = make_single_line_label(cx, self.tr("仿真引擎", "Engine"), true);
                let eng_pick = make_pick(
                    cx,
                    &[
                        ExecutionEngineKind::NativeWorkbench.label(self.en).to_string(),
                        ExecutionEngineKind::SimProtocolDsim.label(self.en).to_string(),
                        ExecutionEngineKind::ArpZenohSim.label(self.en).to_string(),
                        ExecutionEngineKind::NexusSim.label(self.en).to_string(),
                    ],
                );
                Self::append(cx, &eng_row, "cap_eng_lbl", eng_lbl);
                Self::append(cx, &eng_row, "capture_engine_pick", eng_pick.clone());
                self.sim_vr_ui.capture_engine_pick = Some(eng_pick);
                Self::append(cx, &adapter_card, "cap_eng_row", eng_row);

                let src_row = make_row(cx, 6.0);
                let src_lbl = make_single_line_label(cx, self.tr("遥操输入", "Input"), true);
                let src_pick = make_pick(
                    cx,
                    &[
                        TeleopInputSource::PageSimulator.label(self.en).to_string(),
                        TeleopInputSource::LiveTelevuer.label(self.en).to_string(),
                        TeleopInputSource::SerialLeaderArm.label(self.en).to_string(),
                        TeleopInputSource::SyntheticLeader.label(self.en).to_string(),
                    ],
                );
                Self::append(cx, &src_row, "cap_src_lbl", src_lbl);
                Self::append(cx, &src_row, "capture_source_pick", src_pick.clone());
                self.sim_vr_ui.capture_source_pick = Some(src_pick);
                Self::append(cx, &adapter_card, "cap_src_row", src_row);

                let ser_row = self.column(cx);
                ser_row.set_visible(cx, false);
                let (_, ser_port) = make_labeled_input(
                    cx,
                    "cap_serial_leader",
                    self.tr("主臂串口", "Leader"),
                    "",
                    "COM4 / /dev/ttyACM1",
                    64.0,
                );
                self.sim_vr_ui.capture_serial_leader_input = Some(ser_port.clone());
                Self::append(cx, &ser_row, "cap_serial_leader_inp", ser_port);
                let (_, ser_calib) = make_labeled_input(
                    cx,
                    "cap_serial_calib",
                    self.tr("标定 JSON", "Calib"),
                    "",
                    "data/so101/calibration.json",
                    64.0,
                );
                self.sim_vr_ui.capture_serial_calib_input = Some(ser_calib.clone());
                Self::append(cx, &ser_row, "cap_serial_calib_inp", ser_calib);
                let chk_btn = make_fit_action_button(
                    cx,
                    self.tr("只读检测主臂串口", "Check Leader Port"),
                );
                Self::append(cx, &ser_row, "cap_serial_check", chk_btn.clone());
                self.sim_vr_ui.capture_serial_check_btn = Some(chk_btn);
                Self::append(cx, &adapter_card, "cap_serial_row", ser_row.clone());
                self.sim_vr_ui.capture_serial_row = Some(ser_row);

                let synth_hint = make_multi_line_label(
                    cx,
                    self.tr(
                        "内置合成测试轨迹 (Synthetic Leader · 无需物理主臂，仅用于仿真链路联调，标记 OFFLINE_MOCK / PC_REAL)",
                        "Synthetic Leader (no physical leader arm; OFFLINE_MOCK / PC_REAL)",
                    ),
                    true,
                    2,
                );
                synth_hint.set_visible(cx, false);
                Self::append(cx, &adapter_card, "cap_synth_hint", synth_hint.clone());
                self.sim_vr_ui.capture_synthetic_hint = Some(synth_hint);
                Self::append(cx, &sim_box, "sim_vr_adapter_card", adapter_card);
            }

            // Card 1: Zero-CLI Simulation & Headset Environment
            let conn_card = make_card(cx);
            Self::append(cx, &sim_box, "sim_vr_conn_card", conn_card.clone());
            let safety = make_multi_line_label(
                cx,
                self.tr("急停就绪 · 松开即停：关（现行规程）", "E-STOP ready · Release stop: OFF"),
                true,
                2,
            );
            Self::append(cx, &conn_card, "robotics_sim_vr_safety_banner", safety.clone());
            self.sim_vr_ui.safety_banner_label = Some(safety);

            let start_env_btn = make_primary_button(
                cx,
                self.tr("一键启动仿真环境", "Start Sim Environment"),
            );
            Self::append(cx, &conn_card, "sim_vr_start_sim_env", start_env_btn.clone());
            self.sim_vr_ui.btn_start_sim_env = Some(start_env_btn);

            let starting_row = make_row(cx, 6.0);
            let starting_lbl = make_single_line_label(
                cx,
                self.tr("正在启动仿真环境…", "Starting sim environment…"),
                true,
            );
            Self::append(cx, &starting_row, "sim_vr_starting_label", starting_lbl.clone());
            self.sim_vr_ui.sim_env_starting_label = Some(starting_lbl);
            let cancel_start = make_fit_action_button(cx, self.tr("取消", "Cancel"));
            Self::append(cx, &starting_row, "sim_vr_cancel_sim_env", cancel_start.clone());
            self.sim_vr_ui.btn_cancel_sim_env = Some(cancel_start);
            starting_row.set_visible(cx, false);
            Self::append(cx, &conn_card, "sim_vr_starting_row", starting_row.clone());
            self.sim_vr_ui.sim_env_starting_row = Some(starting_row);

            let env_err = make_status_banner(cx);
            env_err.set_visible(cx, false);
            Self::append(cx, &conn_card, "sim_vr_env_err_banner", env_err.clone());
            self.sim_vr_ui.sim_env_err_banner = Some(env_err);

            // Running secondary controls (0 Primary buttons inside Card 1 while running)
            let running_box = self.column(cx);
            running_box.set_visible(cx, false);
            let r_row1 = make_row(cx, 4.0);
            let btn = make_fit_action_button(cx, self.tr("网页 VR", "Web VR"));
            Self::append(cx, &r_row1, "sim_vr_open_web_vr", btn.clone());
            self.sim_vr_ui.btn_open_web_vr = Some(btn);
            let btn = make_action_button(cx, self.tr("配对 PICO 4", "Pair PICO 4"));
            Self::append(cx, &r_row1, "sim_vr_pair_pico4", btn.clone());
            self.sim_vr_ui.btn_pair_pico4 = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("归位", "Home"));
            Self::append(cx, &r_row1, "sim_vr_home", btn.clone());
            self.sim_vr_ui.btn_home = Some(btn);
            Self::append(cx, &running_box, "sim_vr_running_r1", r_row1);

            let r_row2 = make_row(cx, 4.0);
            let btn = make_action_button(cx, self.tr("标定头显", "Calibrate XR"));
            Self::append(cx, &r_row2, "sim_vr_calibrate", btn.clone());
            self.sim_vr_ui.btn_calibrate_xr = Some(btn);
            let btn = make_soft_danger_button(cx, self.tr("停止环境", "Stop Sim"));
            Self::append(cx, &r_row2, "sim_vr_stop_sim_env", btn.clone());
            self.sim_vr_ui.btn_stop_sim_env = Some(btn);
            Self::append(cx, &running_box, "sim_vr_running_r2", r_row2);
            Self::append(cx, &conn_card, "sim_vr_running_box", running_box.clone());
            self.sim_vr_ui.sim_env_running_box = Some(running_box);

            // PICO 4 Zero-CLI Pairing Sub-Card (prioritizes short URL + 18pt 6-digit PIN; QR/token collapsed)
            let p4_card = make_sub_card(cx);
            p4_card.set_visible(cx, false);
            let p4_hdr = make_row(cx, 6.0);
            let p4_title = make_single_line_label(
                cx,
                self.tr("PICO 4 免扫码配对", "PICO 4 Quick Pairing"),
                false,
            );
            Self::append(cx, &p4_hdr, "sim_vr_pico4_title", p4_title);
            let help_pair = make_help_btn(cx);
            Self::append(cx, &p4_hdr, "sim_vr_help_pico4_pair", help_pair.clone());
            self.sim_vr_ui.btn_help_pico4_pair = Some(help_pair);
            Self::append(cx, &p4_card, "sim_vr_pico4_header", p4_hdr);

            let mode_row = make_row(cx, 6.0);
            let mode_lbl = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.FieldLabel{width:60 max_lines:1 text_overflow:Ellipsis}
                });
                WidgetRef::script_from_value(vm, v)
            });
            mode_lbl.set_text(cx, self.tr("模式", "Mode"));
            let mode_pick = make_pick(
                cx,
                &[
                    self.tr("局域网直连", "LAN Direct").to_string(),
                    self.tr("公网隧道 / FRP", "Public Relay / FRP").to_string(),
                ],
            );
            mode_pick
                .as_drop_down()
                .set_selected_item(cx, if self.sim_vr_ui.pico4_relay_mode { 1 } else { 0 });
            Self::append(cx, &mode_row, "sim_vr_pico4_mode_lbl", mode_lbl);
            Self::append(cx, &mode_row, "sim_vr_pico4_mode_pick", mode_pick.clone());
            self.sim_vr_ui.pico4_mode_pick = Some(mode_pick);
            Self::append(cx, &p4_card, "sim_vr_pico4_mode_row", mode_row);

            let lan_row = make_row(cx, 6.0);
            let lan_lbl = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.FieldLabel{width:60 max_lines:1 text_overflow:Ellipsis}
                });
                WidgetRef::script_from_value(vm, v)
            });
            lan_lbl.set_text(cx, self.tr("网卡 IP", "LAN IP"));
            let lan_pick = make_pick(cx, &["127.0.0.1".to_string()]);
            Self::append(cx, &lan_row, "sim_vr_pico4_lan_lbl", lan_lbl);
            Self::append(cx, &lan_row, "sim_vr_pico4_lan_pick", lan_pick.clone());
            self.sim_vr_ui.pico4_lan_pick = Some(lan_pick);
            lan_row.set_visible(cx, !self.sim_vr_ui.pico4_relay_mode);
            Self::append(cx, &p4_card, "sim_vr_pico4_lan_row", lan_row.clone());
            self.sim_vr_ui.pico4_lan_row = Some(lan_row);

            // Micro-issue #2 fix: two-row FRP layout so the HTTPS input gets full card width (>= 240px).
            let relay_row = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Down spacing:4.0}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let relay_hdr = make_row(cx, 6.0);
            let relay_lbl = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.FieldLabel{width:Fill max_lines:1 text_overflow:Ellipsis}
                });
                WidgetRef::script_from_value(vm, v)
            });
            relay_lbl.set_text(cx, self.tr("公网 HTTPS", "Public HTTPS"));
            let relay_apply = make_fit_action_button(cx, self.tr("应用", "Apply"));
            Self::append(cx, &relay_hdr, "sim_vr_pico4_relay_label", relay_lbl);
            Self::append(cx, &relay_hdr, "sim_vr_pico4_relay_apply", relay_apply.clone());
            Self::append(cx, &relay_row, "sim_vr_pico4_relay_header", relay_hdr);
            let relay_inp = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Input{width:Fill height:32 empty_text:"https://vr.example.com"}
                });
                WidgetRef::script_from_value(vm, v)
            });
            Self::append(cx, &relay_row, "sim_vr_pico4_relay_input", relay_inp.clone());
            let relay_preview = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Caption{width:Fill}
                });
                WidgetRef::script_from_value(vm, v)
            });
            relay_preview.set_visible(cx, false);
            Self::append(
                cx,
                &relay_row,
                "sim_vr_pico4_relay_url_preview",
                relay_preview.clone(),
            );
            relay_row.set_visible(cx, self.sim_vr_ui.pico4_relay_mode);
            Self::append(cx, &p4_card, "sim_vr_pico4_relay_row", relay_row.clone());
            self.sim_vr_ui.pico4_relay_row = Some(relay_row);
            self.sim_vr_ui.pico4_relay_input = Some(relay_inp);
            self.sim_vr_ui.pico4_relay_url_preview = Some(relay_preview);
            self.sim_vr_ui.btn_pico4_relay_apply = Some(relay_apply);

            // Step 1: Primary Short URL (token-free)
            let short_box = make_pair_highlight_card(cx);
            let short_cap = make_single_line_label(
                cx,
                self.tr("① 头显浏览器输入短地址", "1. Open Short URL in Headset"),
                true,
            );
            Self::append(cx, &short_box, "sim_vr_pico4_short_cap", short_cap);
            let short_val = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.ShortUrlText{text:"https://<IP>:8012"}
                });
                WidgetRef::script_from_value(vm, v)
            });
            Self::append(cx, &short_box, "sim_vr_pico4_short_url", short_val.clone());
            self.sim_vr_ui.pico4_short_url_label = Some(short_val);
            let copy_short_btn = make_fit_action_button(cx, self.tr("复制短地址", "Copy Short URL"));
            Self::append(cx, &short_box, "sim_vr_pico4_copy_short_url", copy_short_btn.clone());
            self.sim_vr_ui.btn_pico4_copy_short_url = Some(copy_short_btn);
            Self::append(cx, &p4_card, "sim_vr_pico4_short_url_box", short_box);

            // Step 2: Prominent 18pt 6-digit PIN
            let pin_card = make_pair_highlight_card(cx);
            let pin_cap = make_single_line_label(
                cx,
                self.tr("② 输入 6 位配对码", "2. Enter 6-Digit PIN"),
                true,
            );
            Self::append(cx, &pin_card, "sim_vr_pico4_pin_cap", pin_cap);
            let pin_row = make_row(cx, 6.0);
            let pin_lbl = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.PinValue{width:Fill text:"—"}
                });
                WidgetRef::script_from_value(vm, v)
            });
            pin_lbl.set_text(cx, self.tr("配对码 —", "PIN —"));
            Self::append(cx, &pin_row, "sim_vr_pico4_pin_label", pin_lbl.clone());
            self.sim_vr_ui.pico4_pin_label = Some(pin_lbl);
            let rot_btn = make_fit_action_button(cx, self.tr("刷新配对码", "New PIN"));
            Self::append(cx, &pin_row, "sim_vr_pico4_rotate_pin", rot_btn.clone());
            self.sim_vr_ui.btn_pico4_rotate_pin = Some(rot_btn);
            Self::append(cx, &pin_card, "sim_vr_pico4_pin_inner", pin_row);
            Self::append(cx, &p4_card, "sim_vr_pico4_pin_row", pin_card);

            let guide_lbl = make_multi_line_label(
                cx,
                self.tr(
                    "1. 同局域网打开头显浏览器访问 https://<IP>:8012\n2. 证书提示点「高级 → 继续前往」\n3. 输入 6 位配对码并点击「进入 VR」",
                    "1. Open https://<IP>:8012 in headset browser\n2. On cert prompt click Advanced -> Continue\n3. Enter 6-digit PIN and press Enter VR",
                ),
                true,
                6,
            );
            Self::append(cx, &p4_card, "sim_vr_pico4_guide", guide_lbl.clone());
            self.sim_vr_ui.pico4_guide_label = Some(guide_lbl);

            // Optional default-collapsed disclosure for QR code & token-bearing debug URL.
            let qr_toggle = make_disclosure(
                cx,
                self.tr(
                    "二维码扫码 / 调试用含令牌长链接（可选）",
                    "QR Code / Debug Token URL (Optional)",
                ),
                self.sim_vr_ui.pico4_qr_open,
            );
            Self::append(cx, &p4_card, "sim_vr_pico4_qr_toggle", qr_toggle.clone());
            self.sim_vr_ui.pico4_qr_toggle = Some(qr_toggle);
            let qr_body = self.column(cx);
            qr_body.set_visible(cx, self.sim_vr_ui.pico4_qr_open);

            let qr_box = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.* use mod.widgets.ImageFit.*
                    View{
                        width:Fill height:Fit flow:Down align:Align{x:0.5 y:0.5}
                        padding:Inset{top:6 bottom:6 left:6 right:6}
                        View{
                            width:Fit height:Fit
                            padding:Inset{top:6 bottom:6 left:6 right:6}
                            show_bg:true draw_bg +:{color:#xFFFFFF}
                            sim_vr_pico4_qr := Image{width:140 height:140 fit:Smallest}
                        }
                    }
                });
                WidgetRef::script_from_value(vm, v)
            });
            let qr_img = qr_box.widget(cx, ids!(sim_vr_pico4_qr));
            qr_box.set_visible(cx, false);
            Self::append(cx, &qr_body, "sim_vr_pico4_qr_box", qr_box.clone());
            self.sim_vr_ui.pico4_qr_box = Some(qr_box);
            self.sim_vr_ui.pico4_qr_image = Some(qr_img);
            self.sim_vr_ui.last_qr_url = None;

            let copy_btn = make_fit_action_button(
                cx,
                self.tr("复制含令牌长链接", "Copy Token URL"),
            );
            Self::append(cx, &qr_body, "sim_vr_pico4_copy_url", copy_btn.clone());
            self.sim_vr_ui.btn_pico4_copy_url = Some(copy_btn);
            Self::append(cx, &p4_card, "sim_vr_pico4_qr_body", qr_body.clone());
            self.sim_vr_ui.pico4_qr_body = Some(qr_body);

            let stop_p4 = make_soft_danger_button(cx, self.tr("停止 PICO 4", "Stop PICO 4"));
            stop_p4.set_visible(cx, false);
            Self::append(cx, &p4_card, "sim_vr_pico4_stop", stop_p4.clone());
            self.sim_vr_ui.btn_pico4_stop = Some(stop_p4);
            Self::append(cx, &conn_card, "sim_vr_pico4_pair_card", p4_card.clone());
            self.sim_vr_ui.pico4_pair_card = Some(p4_card);

            // Collapsed Advanced Disclosure (keeps manual DSIM / Loopback / Drop mounted for tests & power users)
            let adv_toggle = make_disclosure(
                cx,
                self.tr("高级连接（外部仿真 / 纯回环）", "Advanced (External DSIM / Loopback)"),
                self.sim_vr_ui.adv_conn_open,
            );
            Self::append(cx, &conn_card, "sim_vr_adv_conn_toggle", adv_toggle.clone());
            let adv_body = self.column(cx);
            adv_body.set_visible(cx, self.sim_vr_ui.adv_conn_open);
            Self::append(cx, &conn_card, "sim_vr_adv_conn_body", adv_body.clone());
            self.sim_vr_ui.adv_conn_toggle = Some(adv_toggle);
            self.sim_vr_ui.adv_conn_body = Some(adv_body.clone());

            let (ep_row, ep) = make_labeled_input(
                cx,
                "sim_vr_dsim_endpoint",
                "DSIM",
                &self.last_dsim_endpoint,
                "127.0.0.1:18510,18511",
                52.0,
            );
            Self::append(cx, &adv_body, "sim_vr_dsim_endpoint_row", ep_row);
            self.sim_vr_ui.dsim_endpoint_input = Some(ep);

            let conn_btns = make_row(cx, 4.0);
            let btn = make_action_button(cx, self.tr("连接 DSIM", "Connect DSIM"));
            Self::append(cx, &conn_btns, "sim_vr_connect_dsim", btn.clone());
            self.sim_vr_ui.btn_connect_dsim = Some(btn);
            let btn = make_action_button(cx, self.tr("启动回环", "Loopback"));
            Self::append(cx, &conn_btns, "sim_vr_start_loopback", btn.clone());
            self.sim_vr_ui.btn_start_loopback = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("断开", "Drop"));
            Self::append(cx, &conn_btns, "sim_vr_disconnect", btn.clone());
            self.sim_vr_ui.btn_disconnect = Some(btn);
            Self::append(cx, &adv_body, "sim_vr_conn_btns", conn_btns);

            // Card 2: Capture primary adaptive slot + Build QA Release (hidden on Orchestration)
            let rec_card = make_card(cx);
            rec_card.set_visible(cx, self.section == Section::Capture);
            Self::append(cx, &sim_box, "sim_vr_rec_card", rec_card.clone());
            let next_step = make_multi_line_label(
                cx,
                self.tr("下一步：点击上方「一键启动仿真环境」", "Next: Click Start Sim Environment above"),
                false,
                4,
            );
            Self::append(cx, &rec_card, "robotics_sim_vr_next_step", next_step.clone());
            self.sim_vr_ui.next_step_label = Some(next_step);

            let rec_primary_row = make_row(cx, 6.0);
            let btn_primary = make_primary_button(cx, self.tr("请先启动上方仿真环境", "Start Sim Environment first"));
            style::set_button_enabled(cx, &btn_primary, false);
            Self::append(cx, &rec_primary_row, "sim_vr_rec_primary", btn_primary.clone());
            self.sim_vr_ui.btn_rec_primary = Some(btn_primary);

            let btn_mark = make_fit_action_button(cx, self.tr("标步 (M)", "Mark (M)"));
            btn_mark.set_visible(cx, false);
            Self::append(cx, &rec_primary_row, "sim_vr_rec_mark_inline", btn_mark.clone());
            self.sim_vr_ui.btn_rec_mark_inline = Some(btn_mark);

            let discard_spacer = make_spacer(cx, 2.0);
            Self::append(cx, &rec_primary_row, "sim_vr_discard_spacer", discard_spacer);
            let btn_disc = make_soft_danger_button(cx, self.tr("放弃", "Discard"));
            btn_disc.set_visible(cx, false);
            Self::append(cx, &rec_primary_row, "sim_vr_rec_discard_inline", btn_disc.clone());
            self.sim_vr_ui.btn_rec_discard_inline = Some(btn_disc);
            let help_rec = make_help_btn(cx);
            Self::append(cx, &rec_primary_row, "sim_vr_help_rec_lifecycle", help_rec.clone());
            self.sim_vr_ui.btn_help_record_lifecycle = Some(help_rec);
            Self::append(cx, &rec_card, "sim_vr_rec_primary_row", rec_primary_row);

            let gate_row = make_row(cx, 4.0);
            let gate_bar = make_status_banner(cx);
            Self::append(cx, &gate_row, "sim_vr_start_gate_bar", gate_bar.clone());
            self.sim_vr_ui.start_gate_bar = Some(gate_bar);
            let help_gate = make_help_btn(cx);
            Self::append(cx, &gate_row, "sim_vr_help_gate_10cm", help_gate.clone());
            self.sim_vr_ui.btn_help_gate_10cm = Some(help_gate);
            Self::append(cx, &rec_card, "sim_vr_start_gate_row", gate_row);

            let status = make_multi_line_label(
                cx,
                self.tr("未启动仿真环境", "Sim environment stopped"),
                true,
                2,
            );
            Self::append(cx, &rec_card, "robotics_sim_vr_status", status.clone());
            self.sim_vr_ui.status_label = Some(status);

            let qa_row = make_row(cx, 4.0);
            let btn = make_secondary_accent_button(
                cx,
                self.tr("生成训练数据包（锁定发布版）", "Build Training Bundle (QA)"),
            );
            Self::append(cx, &qa_row, "sim_vr_build_release", btn.clone());
            self.sim_vr_ui.btn_build_release = Some(btn);
            let help_qa = make_help_btn(cx);
            Self::append(cx, &qa_row, "sim_vr_help_qa_seal", help_qa.clone());
            self.sim_vr_ui.btn_help_qa_seal = Some(help_qa);
            Self::append(cx, &rec_card, "sim_vr_build_release_row", qa_row);

            // Card 3: Unified Orchestration Sequence (mounted on Orchestration only, fold 1)
            if self.section == Section::Orchestration {
                let seq_card = make_card(cx);
                Self::append(cx, &sim_box, "sim_vr_seq_card", seq_card.clone());
                let atomic = make_multi_line_label(
                    cx,
                    self.tr("序列步骤：（未加载任务）", "Sequence steps: (no task loaded)"),
                    true,
                    2,
                );
                Self::append(cx, &seq_card, "robotics_sim_vr_atomic_steps", atomic.clone());
                self.sim_vr_ui.atomic_steps_label = Some(atomic);
                let seq_row = make_row(cx, 6.0);
                let btn = make_primary_button(
                    cx,
                    self.tr("执行技能序列", "Run Sequence"),
                );
                Self::append(cx, &seq_row, "sim_vr_run_unified_seq", btn.clone());
                self.sim_vr_ui.btn_run_unified_seq = Some(btn);
                let btn = make_fit_action_button(cx, self.tr("取消序列", "Cancel Seq"));
                Self::append(cx, &seq_row, "sim_vr_cancel_unified_seq", btn.clone());
                self.sim_vr_ui.btn_cancel_unified_seq = Some(btn);
                Self::append(cx, &seq_card, "sim_vr_seq_row", seq_row);
                let rc_lbl = make_multi_line_label(cx, "", true, 0);
                Self::append(cx, &seq_card, "sim_vr_seq_receipts", rc_lbl.clone());
                self.sim_vr_ui.seq_receipts_label = Some(rc_lbl);
                let failed_row = make_wrap_row(cx, 6.0);
                failed_row.set_visible(cx, false);
                let btn_rerun = make_primary_button(
                    cx,
                    self.tr("先回 Home 复位，再从头重跑", "Home & Rerun from Start"),
                );
                Self::append(cx, &failed_row, "sim_vr_seq_home_rerun", btn_rerun.clone());
                self.sim_vr_ui.btn_seq_home_and_rerun = Some(btn_rerun);
                let btn_data = make_fit_action_button(
                    cx,
                    self.tr("前往数据页补采", "Open Data for More Capture"),
                );
                Self::append(cx, &failed_row, "sim_vr_seq_goto_data", btn_data.clone());
                self.sim_vr_ui.btn_seq_goto_data = Some(btn_data);
                Self::append(cx, &seq_card, "sim_vr_seq_failed_row", failed_row.clone());
                self.sim_vr_ui.seq_failed_row = Some(failed_row);
            } else {
                let atomic = make_multi_line_label(
                    cx,
                    self.tr("原子步骤：（尚未加载任务）", "Atomic steps: (no task loaded)"),
                    true,
                    2,
                );
                Self::append(cx, &rec_card, "robotics_sim_vr_atomic_steps", atomic.clone());
                self.sim_vr_ui.atomic_steps_label = Some(atomic);
            }

            // Adapter 1: DoRobot Nexus Sim capture card (shown when engine == NexusSim)
            if self.section == Section::Capture {
                let ncard = make_card(cx);
                ncard.set_visible(cx, false);
                let ncap_title = make_single_line_label(
                    cx,
                    self.tr(
                        "DoRobot Nexus 仿真采集（SO-101 / LeRobot v3）",
                        "DoRobot Nexus Sim Capture (SO-101 / LeRobot v3)",
                    ),
                    false,
                );
                Self::append(cx, &ncard, "nexus_cap_title", ncap_title);
                let (lr_row, lr_inp) = make_labeled_input(
                    cx,
                    "nexus_cap_leader",
                    self.tr("Leader 串口", "Leader Port"),
                    "",
                    "COM4 / /dev/ttyACM1",
                    80.0,
                );
                Self::append(cx, &ncard, "nexus_cap_leader_row", lr_row);
                self.sim_vr_ui.nexus_cap_leader_input = Some(lr_inp);
                let (cr_row, cr_inp) = make_labeled_input(
                    cx,
                    "nexus_cap_calib",
                    self.tr("标定 JSON", "Calib Path"),
                    "",
                    "data/so101/calibration.json",
                    80.0,
                );
                Self::append(cx, &ncard, "nexus_cap_calib_row", cr_row);
                self.sim_vr_ui.nexus_cap_calib_input = Some(cr_inp);
                let (pr_row, pr_inp) = make_labeled_input(
                    cx,
                    "nexus_cap_python",
                    self.tr("Python 路径", "Python Bin"),
                    "",
                    "可选 /path/to/python",
                    80.0,
                );
                Self::append(cx, &ncard, "nexus_cap_python_row", pr_row);
                self.sim_vr_ui.nexus_cap_python_input = Some(pr_inp);
                let (or_row, or_inp) = make_labeled_input(
                    cx,
                    "nexus_cap_output_root",
                    self.tr("输出目录", "Output Root"),
                    "",
                    "可选 输出数据集根目录",
                    80.0,
                );
                Self::append(cx, &ncard, "nexus_cap_output_root_row", or_row);
                self.sim_vr_ui.nexus_cap_output_root_input = Some(or_inp);
                let (er_row, er_inp) = make_labeled_input(
                    cx,
                    "nexus_cap_ep",
                    self.tr("远端端点", "Remote EP"),
                    "",
                    "可选 host:control_port",
                    80.0,
                );
                Self::append(cx, &ncard, "nexus_cap_ep_row", er_row);
                self.sim_vr_ui.nexus_cap_ep_input = Some(er_inp);
                let syn_chk = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.CheckBox{width:Fill text:"使用内置合成轨迹 (Synthetic Leader)"}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                Self::append(cx, &ncard, "nexus_cap_synth_chk", syn_chk.clone());
                self.sim_vr_ui.nexus_cap_synth_chk = Some(syn_chk);

                let act_r1 = make_wrap_row(cx, 4.0);
                let b_start = make_primary_button(cx, self.tr("启动 Nexus 仿真会话", "Start Nexus Session"));
                Self::append(cx, &act_r1, "nexus_cap_start", b_start.clone());
                self.sim_vr_ui.btn_nexus_cap_start = Some(b_start);
                let b_stop = make_fit_action_button(cx, self.tr("停止会话", "Stop"));
                Self::append(cx, &act_r1, "nexus_cap_stop", b_stop.clone());
                self.sim_vr_ui.btn_nexus_cap_stop = Some(b_stop);
                Self::append(cx, &ncard, "nexus_cap_r1", act_r1);

                let act_r2 = make_wrap_row(cx, 4.0);
                let b_reset = make_fit_action_button(cx, self.tr("重置场景", "Reset"));
                Self::append(cx, &act_r2, "nexus_cap_reset", b_reset.clone());
                self.sim_vr_ui.btn_nexus_cap_reset = Some(b_reset);
                let b_pause = make_fit_action_button(cx, self.tr("暂停 / 继续", "Pause / Resume"));
                Self::append(cx, &act_r2, "nexus_cap_pause", b_pause.clone());
                self.sim_vr_ui.btn_nexus_cap_pause = Some(b_pause);
                let b_step = make_fit_action_button(cx, self.tr("单步", "Step"));
                Self::append(cx, &act_r2, "nexus_cap_step", b_step.clone());
                self.sim_vr_ui.btn_nexus_cap_step = Some(b_step);
                Self::append(cx, &ncard, "nexus_cap_r2", act_r2);

                let act_r3 = make_wrap_row(cx, 4.0);
                let b_rec = make_fit_action_button(cx, self.tr("● 开始录制片段", "● Record"));
                Self::append(cx, &act_r3, "nexus_cap_record", b_rec.clone());
                self.sim_vr_ui.btn_nexus_cap_record = Some(b_rec);
                let b_fin = make_fit_action_button(cx, self.tr("■ 结束当前片段", "■ Finish"));
                Self::append(cx, &act_r3, "nexus_cap_finish", b_fin.clone());
                self.sim_vr_ui.btn_nexus_cap_finish = Some(b_fin);
                let b_save = make_fit_action_button(cx, self.tr("✓ 保留写入 LeRobot v3", "✓ Save"));
                Self::append(cx, &act_r3, "nexus_cap_save", b_save.clone());
                self.sim_vr_ui.btn_nexus_cap_save = Some(b_save);
                let b_disc = make_fit_action_button(cx, self.tr("✕ 丢弃重录", "✕ Discard"));
                Self::append(cx, &act_r3, "nexus_cap_discard", b_disc.clone());
                self.sim_vr_ui.btn_nexus_cap_discard = Some(b_disc);
                Self::append(cx, &ncard, "nexus_cap_r3", act_r3);

                let act_r4 = make_wrap_row(cx, 4.0);
                let b_open = make_fit_action_button(cx, self.tr("在数据工作区打开", "Open in Data"));
                Self::append(cx, &act_r4, "nexus_cap_open_ds", b_open.clone());
                self.sim_vr_ui.btn_nexus_cap_open_ds = Some(b_open);
                let b_train = make_fit_action_button(cx, self.tr("直接用于本机 ACT 训练", "Train Local ACT"));
                Self::append(cx, &act_r4, "nexus_cap_to_train", b_train.clone());
                self.sim_vr_ui.btn_nexus_cap_to_train = Some(b_train);
                Self::append(cx, &ncard, "nexus_cap_r4", act_r4);

                let st_lbl = make_multi_line_label(
                    cx,
                    self.tr("状态：未连接 · 0 帧", "Status: stopped · 0 frames"),
                    true,
                    3,
                );
                Self::append(cx, &ncard, "nexus_cap_status", st_lbl.clone());
                self.sim_vr_ui.nexus_cap_status_lbl = Some(st_lbl);
                let log_lbl = make_multi_line_label(cx, "", true, 4);
                Self::append(cx, &ncard, "nexus_cap_log", log_lbl.clone());
                self.sim_vr_ui.nexus_cap_log_lbl = Some(log_lbl);
                Self::append(cx, &sim_box, "nexus_capture_card", ncard.clone());
                self.sim_vr_ui.nexus_capture_card = Some(ncard);
            }

            // Collapsed Disclosure: Virtual VR & Debug (wrapped Fit buttons so EN/ZH never clip)
            let dbg_toggle = make_disclosure(
                cx,
                self.tr("虚拟 VR 与调试", "Virtual VR & Debug"),
                self.debug_vr_open,
            );
            Self::append(cx, &sim_box, "sim_vr_debug_toggle", dbg_toggle.clone());
            let dbg_body = self.column(cx);
            dbg_body.set_visible(cx, self.debug_vr_open);
            Self::append(cx, &sim_box, "sim_vr_debug_body", dbg_body.clone());
            self.sim_vr_ui.debug_vr_toggle = Some(dbg_toggle);
            self.sim_vr_ui.debug_vr_body = Some(dbg_body.clone());

            let r1 = make_wrap_row(cx, 4.0);
            let btn = make_fit_action_button(cx, self.tr("切换引擎", "Cycle Engine"));
            Self::append(cx, &r1, "sim_vr_cycle_engine", btn.clone());
            self.sim_vr_ui.btn_cycle_engine = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("VR 源", "Cycle VR Source"));
            Self::append(cx, &r1, "sim_vr_cycle_vr_source", btn.clone());
            self.sim_vr_ui.btn_cycle_vr_source = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("Profile", "Cycle Profile"));
            Self::append(cx, &r1, "sim_vr_cycle_profile", btn.clone());
            self.sim_vr_ui.btn_cycle_profile = Some(btn);
            Self::append(cx, &dbg_body, "sim_vr_dbg_r1", r1);

            let r2 = make_wrap_row(cx, 4.0);
            let btn = make_fit_action_button(cx, self.tr("Grip 开关", "Toggle Grip"));
            Self::append(cx, &r2, "sim_vr_toggle_grip", btn.clone());
            self.sim_vr_ui.btn_toggle_grip = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("手 +X", "Hand +X"));
            Self::append(cx, &r2, "sim_vr_move_fwd", btn.clone());
            self.sim_vr_ui.btn_move_fwd = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("手 -X", "Hand -X"));
            Self::append(cx, &r2, "sim_vr_move_back", btn.clone());
            self.sim_vr_ui.btn_move_back = Some(btn);
            Self::append(cx, &dbg_body, "sim_vr_dbg_r2", r2);

            let r3 = make_wrap_row(cx, 4.0);
            let btn = make_fit_action_button(cx, self.tr("Pinch", "Pinch"));
            Self::append(cx, &r3, "sim_vr_pinch", btn.clone());
            self.sim_vr_ui.btn_pinch = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("OpenPalm", "OpenPalm"));
            Self::append(cx, &r3, "sim_vr_open_palm", btn.clone());
            self.sim_vr_ui.btn_open_palm = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("DSIM Step", "DSIM Step"));
            Self::append(cx, &r3, "sim_vr_dsim_step", btn.clone());
            self.sim_vr_ui.btn_dsim_step = Some(btn);
            Self::append(cx, &dbg_body, "sim_vr_dbg_r3", r3);

            let r4 = make_wrap_row(cx, 4.0);
            let btn = make_fit_action_button(cx, self.tr("跟踪 LOST", "Tracking LOST"));
            Self::append(cx, &r4, "sim_vr_tracking_lost", btn.clone());
            self.sim_vr_ui.btn_tracking_lost = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("跟踪 OK", "Tracking OK"));
            Self::append(cx, &r4, "sim_vr_tracking_ok", btn.clone());
            self.sim_vr_ui.btn_tracking_ok = Some(btn);
            Self::append(cx, &dbg_body, "sim_vr_dbg_r4", r4);

            // Legacy individual recording & safety buttons kept mounted inside Debug disclosure
            let r5 = make_wrap_row(cx, 4.0);
            let btn = make_fit_action_button(cx, self.tr("开始录制", "Start Episode"));
            Self::append(cx, &r5, "sim_vr_rec_start", btn.clone());
            self.sim_vr_ui.btn_rec_start = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("标记步骤", "Mark Step"));
            Self::append(cx, &r5, "sim_vr_rec_mark", btn.clone());
            self.sim_vr_ui.btn_rec_mark = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("停止录制", "Stop Episode"));
            Self::append(cx, &r5, "sim_vr_rec_stop", btn.clone());
            self.sim_vr_ui.btn_rec_stop = Some(btn);
            Self::append(cx, &dbg_body, "sim_vr_dbg_r5", r5);

            let r6 = make_wrap_row(cx, 4.0);
            let btn = make_fit_action_button(cx, self.tr("采纳保存", "Accept & Save"));
            Self::append(cx, &r6, "sim_vr_rec_save", btn.clone());
            self.sim_vr_ui.btn_rec_save = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("放弃片段", "Discard Episode"));
            Self::append(cx, &r6, "sim_vr_rec_discard", btn.clone());
            self.sim_vr_ui.btn_rec_discard = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("下一条", "Next Episode"));
            Self::append(cx, &r6, "sim_vr_next_episode", btn.clone());
            self.sim_vr_ui.btn_next_episode = Some(btn);
            Self::append(cx, &dbg_body, "sim_vr_dbg_r6", r6);

            let r7 = make_wrap_row(cx, 4.0);
            let btn = make_fit_action_button(cx, self.tr("■ 急停", "■ E-STOP"));
            btn.set_visible(cx, false);
            Self::append(cx, &r7, "sim_vr_estop", btn.clone());
            self.sim_vr_ui.btn_estop = Some(btn);
            let btn = make_fit_action_button(cx, self.tr("恢复待命", "Resume"));
            btn.set_visible(cx, false);
            Self::append(cx, &r7, "sim_vr_rearm", btn.clone());
            self.sim_vr_ui.btn_rearm = Some(btn);
            Self::append(cx, &dbg_body, "sim_vr_dbg_r7", r7);

            // Collapsed Disclosure: PICO 4 cheatsheet & detailed diagnostics
            let diag_toggle = make_disclosure(
                cx,
                self.tr("PICO 4 与诊断", "PICO 4 & Diagnostics"),
                self.pico4_diag_open,
            );
            Self::append(cx, &sim_box, "sim_vr_diag_toggle", diag_toggle.clone());
            let diag_body = self.column(cx);
            diag_body.set_visible(cx, self.pico4_diag_open);
            Self::append(cx, &sim_box, "sim_vr_diag_body", diag_body.clone());
            self.sim_vr_ui.pico4_diag_toggle = Some(diag_toggle);
            self.sim_vr_ui.pico4_diag_body = Some(diag_body.clone());

            let pico4 = Self::label(
                cx,
                &diag_body,
                "robotics_sim_vr_pico4_status",
                self.tr(
                    "PICO 4 WebXR：未启动（点击上方「启动配对服务」启用内置 HTTPS:8012）",
                    "PICO 4 WebXR: inactive (click Start Pairing to launch built-in HTTPS:8012)",
                ),
                true,
            );
            self.sim_vr_ui.pico4_status_label = Some(pico4);
            let detail = Self::label(
                cx,
                &diag_body,
                "robotics_sim_vr_diag_detail",
                self.tr("等待连接详情", "Waiting for diagnostic detail"),
                true,
            );
            self.sim_vr_ui.diag_detail_label = Some(detail);
            let cheat = Self::label(
                cx,
                &diag_body,
                "robotics_sim_vr_pico4_cheatsheet",
                pico4_controller_cheat_sheet(self.en),
                true,
            );
            self.sim_vr_ui.pico4_cheatsheet_label = Some(cheat);
            self.build_real_capture_panel(cx, &panel);
        }

        if matches!(self.section, Section::Train | Section::Models) {
            let panel = self.column(cx);
            Self::append(cx, parent, "robotics_closed_loop_panel", panel.clone());
            let light_cl = style::theme_key(cx, &self.root).0;
            let (train_left_col, train_right_col) = if self.section == Section::Train {
                let (outer, inner) = crate::web_kit::make_centered_frame(cx, 1280.0, 24.0);
                let split = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right spacing:20 align:Align{y:0.0}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let left = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill{weight:7.0} height:Fit flow:Down spacing:12}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let right = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill{weight:5.0} height:Fit flow:Down spacing:12}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                Self::append(cx, &split, "train_left_col", left.clone());
                Self::append(cx, &split, "train_right_col", right.clone());
                Self::append(cx, &inner, "train_main_split", split);
                Self::append(cx, &panel, "train_centered_frame", outer);
                (left, right)
            } else {
                (panel.clone(), panel.clone())
            };

            // 36 px HUD chips on Train/Models as well (C3 & Remote status glanceable).
            let hud = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:36 flow:Right{wrap:true} spacing:4 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let c3_chip = make_chip(cx);
            Self::append(cx, &hud, "hud_c3", c3_chip.clone());
            self.sim_vr_ui.hud_c3_chip = Some(c3_chip);
            let arp_chip = make_chip(cx);
            Self::append(cx, &hud, "hud_arp", arp_chip.clone());
            self.sim_vr_ui.hud_arp_chip = Some(arp_chip);
            Self::append(cx, &train_left_col, "cl_hud", hud);

            if self.section == Section::Train {
            let cl_snap = self.runtime.closed_loop_snapshot();
            let active_node = cl_snap
                .selected_compute_node_id
                .as_deref()
                .and_then(|id| cl_snap.compute_nodes.iter().find(|n| n.node_id == id))
                .or_else(|| cl_snap.compute_nodes.first());
            let init_remote_url = cl_snap
                .compute_node_live
                .as_ref()
                .filter(|l| l.reachable)
                .and_then(|l| l.tunnel_local_url.as_deref())
                .unwrap_or("https://192.168.1.50:8443");

            // Card 1: Dual-Mode Training (Local GPU default | Remote Cluster Fail-Closed)
            let mut train_card = make_card(cx);
            script_apply_eval!(cx, train_card, {
                padding: mod.turtle.Inset{left: 20.0 right: 20.0 top: 20.0 bottom: 20.0}
                spacing: 12.0
            });
            Self::append(cx, &train_left_col, "cl_train_card", train_card.clone());

            let mode_rail = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.web.SegmentedRail{}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let mode_row = make_wrap_row(cx, 4.0);
            let m_nexus = make_fit_action_button(cx, self.tr("本机直训", "Local ACT"));
            Self::append(cx, &mode_row, "cl_mode_nexus_act", m_nexus.clone());
            self.sim_vr_ui.btn_mode_nexus_act = Some(m_nexus);
            let m_local = make_fit_action_button(cx, self.tr("闭环训练", "Sealed Loop"));
            Self::append(cx, &mode_row, "cl_mode_local_gpu", m_local.clone());
            self.sim_vr_ui.btn_mode_local_gpu = Some(m_local);
            let m_remote = make_fit_action_button(cx, self.tr("远端集群", "Remote Cluster"));
            Self::append(cx, &mode_row, "cl_mode_remote_cluster", m_remote.clone());
            self.sim_vr_ui.btn_mode_remote_cluster = Some(m_remote);
            Self::append(cx, &mode_rail, "cl_mode_row", mode_row);
            Self::append(cx, &train_card, "cl_mode_rail", mode_rail);

            // Adapter 4: Lightweight local LeRobot v3 ACT training card
            let n_train = self.column(cx);
            n_train.set_visible(cx, self.sim_vr_ui.train_mode == TrainExecutionMode::LocalNexusAct);
            let (ds_row, ds_inp) = make_labeled_input(
                cx,
                "nexus_train_dataset",
                self.tr("数据集目录", "Dataset Dir"),
                "",
                self.tr("本地 LeRobot v3 数据集目录", "Local LeRobot v3 dataset dir"),
                96.0,
            );
            Self::append(cx, &n_train, "nexus_train_ds_row", ds_row);
            self.sim_vr_ui.nexus_train_dataset_input = Some(ds_inp);
            let ds_btns = make_wrap_row(cx, 6.0);
            let b_open_ds = make_fit_action_button(
                cx,
                self.tr("使用当前数据工作区数据集", "Use Open Dataset"),
            );
            Self::append(cx, &ds_btns, "nexus_use_open_ds", b_open_ds.clone());
            self.sim_vr_ui.btn_nexus_use_open_ds = Some(b_open_ds);
            let b_raw = make_fit_action_button(
                cx,
                self.tr("填入任务最新采集目录", "Use Task Raw Dir"),
            );
            Self::append(cx, &ds_btns, "nexus_use_raw_dir", b_raw.clone());
            self.sim_vr_ui.btn_nexus_use_raw_dir = Some(b_raw);
            Self::append(cx, &n_train, "nexus_train_ds_btns", ds_btns);
            let (st_row, st_inp) = make_labeled_input(
                cx,
                "nexus_train_steps",
                self.tr("训练步数", "Steps"),
                "1000",
                "1000",
                96.0,
            );
            Self::append(cx, &n_train, "nexus_train_steps_row", st_row);
            self.sim_vr_ui.nexus_train_steps_input = Some(st_inp);
            let t_btns = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right{wrap:true} spacing:8 align:Align{x:1.0 y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let b_tstop = make_fit_action_button(cx, self.tr("取消训练", "Stop"));
            Self::append(cx, &t_btns, "nexus_train_stop", b_tstop.clone());
            self.sim_vr_ui.btn_nexus_train_stop = Some(b_tstop);
            let b_tstart = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Primary{width:Fit min_width:148 height:34 min_height:34 padding:Inset{left:16 right:16 top:0 bottom:0}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            b_tstart.set_text(cx, self.tr("启动本机 ACT 训练", "Start Local ACT"));
            Self::append(cx, &t_btns, "nexus_train_start", b_tstart.clone());
            self.sim_vr_ui.btn_nexus_train_start = Some(b_tstart);
            Self::append(cx, &n_train, "nexus_train_btns", t_btns);
            let t_st = make_multi_line_label(cx, self.tr("状态：空闲", "Status: idle"), true, 2);
            Self::append(cx, &n_train, "nexus_train_status", t_st.clone());
            self.sim_vr_ui.nexus_train_status_lbl = Some(t_st);
            let spark_sub = style::make_web_subcard(cx, light_cl);
            let t_spark = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.Spark{width:Fill height:120}
                });
                WidgetRef::script_from_value(vm, v)
            });
            Self::append(cx, &spark_sub, "nexus_train_spark", t_spark.clone());
            self.sim_vr_ui.nexus_train_spark = Some(t_spark);
            let t_loss = make_multi_line_label(cx, self.tr("Loss 曲线：—", "Loss: —"), true, 2);
            Self::append(cx, &spark_sub, "nexus_train_loss", t_loss.clone());
            self.sim_vr_ui.nexus_train_loss_lbl = Some(t_loss);
            Self::append(cx, &n_train, "nexus_train_spark_card", spark_sub);
            let log_sub = style::make_web_subcard(cx, light_cl);
            let t_log = make_multi_line_label(cx, "", true, 6);
            Self::append(cx, &log_sub, "nexus_train_log", t_log.clone());
            self.sim_vr_ui.nexus_train_log_lbl = Some(t_log);
            Self::append(cx, &n_train, "nexus_train_log_card", log_sub);
            let b_to_roll = make_fit_action_button(
                cx,
                self.tr("在 Nexus 仿真中运行检查点 →", "Run Checkpoint in Nexus →"),
            );
            Self::append(cx, &n_train, "nexus_train_to_rollout", b_to_roll.clone());
            self.sim_vr_ui.btn_nexus_train_to_rollout = Some(b_to_roll);
            Self::append(cx, &train_card, "nexus_local_act_card", n_train.clone());
            self.sim_vr_ui.nexus_local_act_card = Some(n_train);

            let sealed_box = self.column(cx);
            sealed_box.set_visible(cx, self.sim_vr_ui.train_mode != TrainExecutionMode::LocalNexusAct);
            Self::append(cx, &train_card, "cl_sealed_loop_box", sealed_box.clone());
            self.sim_vr_ui.cl_sealed_loop_box = Some(sealed_box.clone());
            let train_card = sealed_box;

            let gpu_banner = make_status_banner(cx);
            Self::append(cx, &train_card, "cl_local_gpu_banner", gpu_banner.clone());
            self.sim_vr_ui.cl_local_gpu_banner = Some(gpu_banner);

            let rel_sub = style::make_web_subcard(cx, light_cl);
            let status = make_multi_line_label(
                cx,
                self.tr("尚无已校验锁定发布版", "No verified release yet"),
                true,
                7,
            );
            Self::append(cx, &rel_sub, "robotics_closed_loop_status", status.clone());
            Self::append(cx, &train_card, "cl_status_subcard", rel_sub);
            self.sim_vr_ui.cl_status_label = Some(status);

            let (url_row, url) = make_labeled_input(
                cx,
                "cl_remote_url",
                self.tr("集群 HTTPS", "Cluster URL"),
                init_remote_url,
                "https://192.168.x.x:8443",
                92.0,
            );
            url_row.set_visible(cx, self.sim_vr_ui.train_remote_mode);
            Self::append(cx, &train_card, "cl_remote_url_row", url_row.clone());
            self.sim_vr_ui.cl_remote_url_row = Some(url_row);
            self.sim_vr_ui.cl_url_input = Some(url);

            let (tok_row, token) = make_labeled_input(
                cx,
                "cl_train_token",
                "Token",
                "",
                self.tr("必填 Bearer Token", "Required Bearer Token"),
                92.0,
            );
            tok_row.set_visible(cx, self.sim_vr_ui.train_remote_mode);
            Self::append(cx, &train_card, "cl_train_token_row", tok_row.clone());
            self.sim_vr_ui.cl_train_token_row = Some(tok_row);
            self.sim_vr_ui.cl_token_input = Some(token);

            let ae_row = make_row(cx, 8.0);
            let arch_lbl = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.FieldLabel{width:76 max_lines:1 text_overflow:Ellipsis}
                });
                WidgetRef::script_from_value(vm, v)
            });
            arch_lbl.set_text(cx, self.tr("架构/轮数", "Arch / Ep"));
            // P1-6: LeRobot v3 backend supports ACT only.
            let arch = make_input(cx, "act", "act");
            let epochs = make_input(cx, "10", "10");
            Self::append(cx, &ae_row, "cl_ae_lbl", arch_lbl);
            Self::append(cx, &ae_row, "cl_policy_arch", arch.clone());
            Self::append(cx, &ae_row, "cl_epochs", epochs.clone());
            Self::append(cx, &train_card, "cl_ae_row", ae_row);
            self.sim_vr_ui.cl_arch_input = Some(arch);
            self.sim_vr_ui.cl_epochs_input = Some(epochs);

            let submit_row = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right{wrap:true} spacing:8 align:Align{x:1.0 y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let btn_cancel_r = make_fit_action_button(cx, self.tr("取消训练", "Cancel"));
            Self::append(cx, &submit_row, "cl_cancel_remote", btn_cancel_r.clone());
            self.sim_vr_ui.btn_cl_cancel = Some(btn_cancel_r);
            let btn_local = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Primary{width:Fit min_width:148 height:34 min_height:34 padding:Inset{left:16 right:16 top:0 bottom:0}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            btn_local.set_text(cx, self.tr("一键开始本机训练", "Start Local GPU Training"));
            btn_local.set_visible(cx, !self.sim_vr_ui.train_remote_mode);
            Self::append(cx, &submit_row, "cl_submit_local", btn_local.clone());
            self.sim_vr_ui.btn_cl_submit_local = Some(btn_local);
            let btn = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Primary{width:Fit min_width:148 height:34 min_height:34 padding:Inset{left:16 right:16 top:0 bottom:0}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            btn.set_text(cx, self.tr("提交远端集群训练", "Submit Remote Training"));
            btn.set_visible(cx, self.sim_vr_ui.train_remote_mode);
            Self::append(cx, &submit_row, "cl_submit_remote", btn.clone());
            self.sim_vr_ui.btn_cl_submit = Some(btn);
            Self::append(cx, &train_card, "cl_submit_row", submit_row);

            // Live training telemetry (step/epoch/loss sparkline/lr/ETA + log tail) & verified import
            let tel_lbl = make_multi_line_label(
                cx,
                self.tr("实时遥测：等待训练启动", "Telemetry: waiting for job"),
                true,
                5,
            );
            Self::append(cx, &train_card, "cl_telemetry_label", tel_lbl.clone());
            self.sim_vr_ui.cl_telemetry_label = Some(tel_lbl);
            let post_row = make_wrap_row(cx, 8.0);
            let btn_imp = make_fit_action_button(
                cx,
                self.tr("拉取校验权重入库", "Pull & Verify Checkpoint"),
            );
            btn_imp.as_button().set_enabled(cx, false);
            Self::append(cx, &post_row, "cl_import_ckpt", btn_imp.clone());
            self.sim_vr_ui.btn_cl_import_ckpt = Some(btn_imp);
            let btn_reg_skill = make_fit_action_button(
                cx,
                self.tr("一键注册为装配技能", "Register as Assembly Skill"),
            );
            btn_reg_skill.as_button().set_enabled(cx, false);
            Self::append(cx, &post_row, "cl_btn_register_skill", btn_reg_skill.clone());
            self.sim_vr_ui.btn_cl_register_skill = Some(btn_reg_skill);
            Self::append(cx, &train_card, "cl_post_action_row", post_row);

            // M4 SSH Compute Node Management (compact disclosure card in right column)
            let mut node_card = make_card(cx);
            script_apply_eval!(cx, node_card, {
                padding: mod.turtle.Inset{left: 14.0 right: 14.0 top: 14.0 bottom: 14.0}
                spacing: 8.0
            });
            let node_toggle = make_disclosure(
                cx,
                self.tr("⚙ 管理 SSH 算力节点", "⚙ Manage SSH Compute Nodes"),
                self.sim_vr_ui.cl_node_manage_open,
            );
            Self::append(cx, &node_card, "cl_node_manage_toggle", node_toggle.clone());
            let node_body = self.column(cx);
            node_body.set_visible(cx, self.sim_vr_ui.cl_node_manage_open);
            Self::append(cx, &node_card, "cl_node_manage_body", node_body.clone());
            Self::append(cx, &train_right_col, "cl_node_manage_card", node_card);
            self.sim_vr_ui.cl_node_manage_toggle = Some(node_toggle);
            self.sim_vr_ui.cl_node_manage_body = Some(node_body.clone());

            let node_banner = make_status_banner(cx);
            Self::append(cx, &node_body, "cl_node_banner", node_banner.clone());
            self.sim_vr_ui.cl_node_banner = Some(node_banner);
            let init_node_id = active_node
                .map(|n| n.node_id.as_str())
                .unwrap_or("node-lab-5090-01");
            let init_node_user = active_node
                .map(|n| n.ssh_user.as_str())
                .unwrap_or("ubuntu");
            let init_node_host = active_node
                .map(|n| n.ssh_host.as_str())
                .unwrap_or("192.168.1.50");
            let init_node_port = active_node
                .map(|n| n.ssh_port.to_string())
                .unwrap_or_else(|| "22".into());
            let init_node_key = active_node
                .map(|n| match &n.auth {
                    crate::closed_loop::NodeAuthKind::SshKeyFile { key_path } => {
                        key_path.to_string_lossy().into_owned()
                    }
                    _ => String::new(),
                })
                .unwrap_or_default();
            let init_node_python = active_node
                .and_then(|n| n.remote_python_override.as_deref())
                .unwrap_or("");
            let (nid_r, nid_i) = make_labeled_input(cx, "cl_node_id", self.tr("节点 ID", "Node ID"), init_node_id, "node-lab-5090-01", 92.0);
            Self::append(cx, &node_body, "cl_node_id_row", nid_r);
            self.sim_vr_ui.cl_node_id_input = Some(nid_i);
            let (nu_r, nu_i) = make_labeled_input(cx, "cl_node_user", self.tr("SSH 用户", "SSH User"), init_node_user, "ubuntu", 92.0);
            Self::append(cx, &node_body, "cl_node_user_row", nu_r);
            self.sim_vr_ui.cl_node_user_input = Some(nu_i);
            let (nh_r, nh_i) = make_labeled_input(cx, "cl_node_host", self.tr("主机 IP", "Host"), init_node_host, "192.168.x.x", 92.0);
            Self::append(cx, &node_body, "cl_node_host_row", nh_r);
            self.sim_vr_ui.cl_node_host_input = Some(nh_i);
            let (np_r, np_i) = make_labeled_input(cx, "cl_node_port", self.tr("SSH 端口", "SSH Port"), &init_node_port, "22", 92.0);
            Self::append(cx, &node_body, "cl_node_port_row", np_r);
            self.sim_vr_ui.cl_node_port_input = Some(np_i);
            let (nk_r, nk_i) = make_labeled_input(cx, "cl_node_key_path", self.tr("SSH 密钥", "SSH Key"), &init_node_key, self.tr("可选绝对路径，留空走 SSH Agent", "Optional abs key path (blank = ssh-agent)"), 92.0);
            Self::append(cx, &node_body, "cl_node_key_path_row", nk_r);
            self.sim_vr_ui.cl_node_key_path_input = Some(nk_i);
            let (npy_r, npy_i) = make_labeled_input(cx, "cl_node_python", self.tr("远端 Python", "Remote Python"), init_node_python, self.tr("可选，留空自动探测", "Optional (blank = auto-detect)"), 92.0);
            Self::append(cx, &node_body, "cl_node_python_row", npy_r);
            self.sim_vr_ui.cl_node_python_input = Some(npy_i);
            let nb_row = make_wrap_row(cx, 4.0);
            let b_save = make_fit_action_button(cx, self.tr("保存节点", "Save Node"));
            Self::append(cx, &nb_row, "cl_node_save", b_save.clone());
            self.sim_vr_ui.btn_cl_node_save = Some(b_save);
            let b_prov = make_primary_button(cx, self.tr("注入守护进程", "Provision Daemon"));
            Self::append(cx, &nb_row, "cl_node_provision", b_prov.clone());
            self.sim_vr_ui.btn_cl_node_provision = Some(b_prov);
            let b_probe = make_fit_action_button(cx, self.tr("探测心跳", "Probe"));
            Self::append(cx, &nb_row, "cl_node_probe", b_probe.clone());
            self.sim_vr_ui.btn_cl_node_probe = Some(b_probe);
            let purge_lbl = if self.sim_vr_ui.cl_node_purge_work_history {
                self.tr("同时清理远端历史", "Purge remote history")
            } else {
                self.tr("保留远端历史 (默认)", "Keep remote history (default)")
            };
            let b_purge = make_fit_action_button(cx, purge_lbl);
            Self::append(cx, &nb_row, "cl_node_purge_toggle", b_purge.clone());
            self.sim_vr_ui.btn_cl_node_purge_toggle = Some(b_purge);
            let b_rm = make_fit_action_button(cx, self.tr("卸载并移除", "Uninstall & Remove"));
            Self::append(cx, &nb_row, "cl_node_remove", b_rm.clone());
            self.sim_vr_ui.btn_cl_node_remove = Some(b_rm);
            Self::append(cx, &node_body, "cl_node_btn_row", nb_row);
            }

            // Card 2: Checkpoint SHA capsule + 3-col tier pins + C3 sign-off + 1-line deploy gate bar (compact disclosure card)
            let mut c3_wrap = make_card(cx);
            script_apply_eval!(cx, c3_wrap, {
                padding: mod.turtle.Inset{left: 14.0 right: 14.0 top: 14.0 bottom: 14.0}
                spacing: 8.0
            });
            let c3_toggle = make_disclosure(
                cx,
                self.tr("算力层 Pin 与 C3 签核", "Tier Pins & C3 Sign-off"),
                self.sim_vr_ui.cl_c3_open,
            );
            Self::append(cx, &c3_wrap, "cl_c3_toggle", c3_toggle.clone());
            self.sim_vr_ui.cl_c3_toggle = Some(c3_toggle);
            let c3_card = make_card(cx);
            c3_card.set_visible(cx, self.sim_vr_ui.cl_c3_open);
            Self::append(cx, &c3_wrap, "cl_c3_card", c3_card.clone());
            Self::append(cx, &train_right_col, "cl_c3_wrap_card", c3_wrap);
            self.sim_vr_ui.cl_c3_body = Some(c3_card.clone());

            let c3_hdr = make_row(cx, 6.0);
            let c3_title = make_single_line_label(
                cx,
                self.tr("算力层 Pin 与 C3 签核", "Tier Pins & C3 Sign-off"),
                false,
            );
            Self::append(cx, &c3_hdr, "cl_c3_title", c3_title);
            let help_c3 = make_help_btn(cx);
            Self::append(cx, &c3_hdr, "cl_help_c3_signoff", help_c3.clone());
            self.sim_vr_ui.btn_help_c3_signoff = Some(help_c3);
            Self::append(cx, &c3_card, "cl_c3_header", c3_hdr);

            let ckpt_row = make_row(cx, 6.0);
            let ckpt_lbl = make_single_line_label(cx, "Ckpt: —", true);
            Self::append(cx, &ckpt_row, "cl_ckpt_sha_label", ckpt_lbl.clone());
            self.sim_vr_ui.cl_ckpt_sha_label = Some(ckpt_lbl);
            let fill_btn = make_fit_action_button(
                cx,
                self.tr("仿真/5090校验", "Sim/5090 Gate"),
            );
            fill_btn.as_button().set_enabled(cx, false);
            Self::append(cx, &ckpt_row, "cl_fill_ckpt_sha", fill_btn.clone());
            self.sim_vr_ui.btn_cl_fill_ckpt_sha = Some(fill_btn);
            Self::append(cx, &c3_card, "cl_ckpt_row", ckpt_row);

            let pin_row = make_row(cx, 4.0);
            let btn = make_action_button(cx, "5090");
            Self::append(cx, &pin_row, "cl_pin_5090", btn.clone());
            self.sim_vr_ui.btn_cl_pin_5090 = Some(btn);
            let btn = make_action_button(cx, "310P");
            Self::append(cx, &pin_row, "cl_pin_310p", btn.clone());
            self.sim_vr_ui.btn_cl_pin_310p = Some(btn);
            let btn = make_action_button(cx, "20T");
            Self::append(cx, &pin_row, "cl_pin_20t", btn.clone());
            self.sim_vr_ui.btn_cl_pin_20t = Some(btn);
            Self::append(cx, &c3_card, "cl_pin_row", pin_row);

            let (art_row, artifact_sha) = make_labeled_input(
                cx,
                "cl_artifact_sha",
                self.tr("工件 SHA", "Artifact SHA"),
                "",
                self.tr("64 位 .om/.onnx SHA", "64-hex .om/.onnx SHA"),
                76.0,
            );
            Self::append(cx, &c3_card, "cl_artifact_sha_row", art_row);
            self.sim_vr_ui.cl_artifact_sha_input = Some(artifact_sha);

            let (sig_row, signer) = make_labeled_input(
                cx,
                "cl_signer",
                self.tr("C3 签核人", "C3 Signer"),
                "",
                self.tr("必填", "Required"),
                76.0,
            );
            Self::append(cx, &c3_card, "cl_signer_row", sig_row);
            self.sim_vr_ui.cl_signer_input = Some(signer);

            let (ev_row, evidence) = make_labeled_input(
                cx,
                "cl_evidence",
                self.tr("签核证据", "Evidence"),
                "",
                self.tr("实测证据说明（必填）", "Required evidence note"),
                76.0,
            );
            Self::append(cx, &c3_card, "cl_evidence_row", ev_row);
            self.sim_vr_ui.cl_evidence_input = Some(evidence);

            let c3_btns = make_row(cx, 6.0);
            let btn = make_secondary_accent_button(cx, self.tr("C3 签核", "Sign Off C3"));
            Self::append(cx, &c3_btns, "cl_signoff_c3", btn.clone());
            self.sim_vr_ui.btn_cl_signoff = Some(btn);
            let btn = make_action_button(cx, self.tr("撤销签核", "Revoke C3"));
            Self::append(cx, &c3_btns, "cl_revoke_c3", btn.clone());
            self.sim_vr_ui.btn_cl_revoke_signoff = Some(btn);
            Self::append(cx, &c3_card, "cl_c3_btns", c3_btns);

            let btn = make_action_button(
                cx,
                self.tr("校验实机部署门禁", "Validate REAL Deploy Gate"),
            );
            Self::append(cx, &c3_card, "cl_validate_deploy", btn.clone());
            self.sim_vr_ui.btn_cl_validate_deploy = Some(btn);

            let gate_bar = make_status_banner(cx);
            Self::append(cx, &c3_card, "cl_deploy_gate_bar", gate_bar.clone());
            self.sim_vr_ui.cl_deploy_gate_bar = Some(gate_bar);

            if self.section == Section::Train {
            // Collapsed Disclosure: optional CloudRecord JSON verification
            let mut cr_wrap = make_card(cx);
            script_apply_eval!(cx, cr_wrap, {
                padding: mod.turtle.Inset{left: 14.0 right: 14.0 top: 14.0 bottom: 14.0}
                spacing: 8.0
            });
            let cr_toggle = make_disclosure(
                cx,
                self.tr("CloudRecord JSON 校验", "CloudRecord JSON"),
                self.cloud_record_open,
            );
            Self::append(cx, &cr_wrap, "cl_cloud_record_toggle", cr_toggle.clone());
            let cr_body = self.column(cx);
            cr_body.set_visible(cx, self.cloud_record_open);
            Self::append(cx, &cr_wrap, "cl_cloud_record_body", cr_body.clone());
            Self::append(cx, &train_right_col, "cl_cloud_record_card", cr_wrap);
            self.sim_vr_ui.cloud_record_toggle = Some(cr_toggle);
            self.sim_vr_ui.cloud_record_body = Some(cr_body.clone());

            let (cr_row, cloud_rec) = make_labeled_input(
                cx,
                "cl_cloud_record",
                "CloudRecord",
                "",
                self.tr("粘贴 CloudRecord JSON", "Paste CloudRecord JSON"),
                76.0,
            );
            Self::append(cx, &cr_body, "cl_cloud_record_row", cr_row);
            self.sim_vr_ui.cl_cloud_record_input = Some(cloud_rec);
            let btn = make_action_button(
                cx,
                self.tr("校验 CloudRecord 锁定发布版", "Verify CloudRecord Release"),
            );
            Self::append(cx, &cr_body, "cl_cloud_verify", btn.clone());
            self.sim_vr_ui.btn_cl_cloud_verify = Some(btn);
            }
            if self.section == Section::Models {
                let rcard = make_card(cx);
                rcard.set_visible(cx, self.exec_target_index == 3);
                let nroll_title = make_single_line_label(
                    cx,
                    self.tr("Nexus 仿真推理 (PC_REAL)", "Nexus Sim Rollout (PC_REAL)"),
                    false,
                );
                Self::append(cx, &rcard, "nexus_roll_title", nroll_title);
                let (ck_row, ck_inp) = make_labeled_input(
                    cx,
                    "nexus_rollout_ckpt",
                    self.tr("检查点路径", "Checkpoint"),
                    "",
                    self.tr("本地 ACT 检查点目录", "Local ACT checkpoint dir"),
                    76.0,
                );
                Self::append(cx, &rcard, "nexus_rollout_ckpt_row", ck_row);
                self.sim_vr_ui.nexus_rollout_ckpt_input = Some(ck_inp);
                let (rs_row, rs_inp) = make_labeled_input(
                    cx,
                    "nexus_rollout_steps",
                    self.tr("推理步数", "Steps"),
                    "200",
                    "200",
                    76.0,
                );
                Self::append(cx, &rcard, "nexus_rollout_steps_row", rs_row);
                self.sim_vr_ui.nexus_rollout_steps_input = Some(rs_inp);
                let rr_btns = make_wrap_row(cx, 4.0);
                let b_rstart = make_primary_button(cx, self.tr("▶ 启动 Nexus 仿真推理", "▶ Start Rollout"));
                Self::append(cx, &rr_btns, "nexus_rollout_start", b_rstart.clone());
                self.sim_vr_ui.btn_nexus_rollout_start = Some(b_rstart);
                let b_rstop = make_fit_action_button(cx, self.tr("■ 停止推理", "■ Stop"));
                Self::append(cx, &rr_btns, "nexus_rollout_stop", b_rstop.clone());
                self.sim_vr_ui.btn_nexus_rollout_stop = Some(b_rstop);
                let b_rrep = make_fit_action_button(cx, self.tr("↻ 回放推理录像 (.mp4)", "↻ Replay Video"));
                Self::append(cx, &rr_btns, "nexus_rollout_replay", b_rrep.clone());
                self.sim_vr_ui.btn_nexus_rollout_replay = Some(b_rrep);
                Self::append(cx, &rcard, "nexus_rollout_btns", rr_btns);
                let r_st = make_multi_line_label(cx, self.tr("状态：空闲", "Status: idle"), true, 3);
                Self::append(cx, &rcard, "nexus_rollout_status", r_st.clone());
                self.sim_vr_ui.nexus_rollout_status_lbl = Some(r_st);
                let r_log = make_multi_line_label(cx, "", true, 4);
                Self::append(cx, &rcard, "nexus_rollout_log", r_log.clone());
                self.sim_vr_ui.nexus_rollout_log_lbl = Some(r_log);
                Self::append(cx, &panel, "nexus_rollout_card", rcard.clone());
                self.sim_vr_ui.nexus_rollout_card = Some(rcard);
            }
        }
    }

    pub(super) fn sync_sim_vr_panel(&mut self, cx: &mut Cx, _backend: &dyn Backend) {
        self.sync_real_capture_panel(cx, _backend);
        let light = style::theme_key(cx, &self.root).0;
        let _orch_snap = self.runtime.orch_snapshot();
        if let Some(snap) = Some(&_orch_snap) {
            self.sim_vr_ui.local_pose = snap.vr_pose.clone();
            self.sim_vr_ui.last_dataset_root = snap.last_saved_dataset_root.clone();
            self.sim_vr_ui.last_profile_id = snap.profile_id.clone();

            // Auto-select recommended execution engine & teleop input source when task/scene changes.
            if self.section == Section::Capture {
                if let Some(s) = _backend.robotics() {
                    if let Some(sc_ref) = self.selected(Kind::Scene) {
                        let sc_key = sc_ref.key();
                        if sc_key != self.sim_vr_ui.last_auto_engine_scene_key {
                            self.sim_vr_ui.last_auto_engine_scene_key = sc_key.clone();
                            if let Some(sc) = s.resources.scenes.get(&sc_key) {
                                let rec_eng = recommended_engine_for_simulator(
                                    sc.simulator,
                                    &sc.contract.robot_profile,
                                );
                                if rec_eng != snap.engine {
                                    self.runtime
                                        .dispatch_orch(UnifiedOrchIntent::SelectEngine(rec_eng));
                                }
                                let is_real = self.capture_env_mode() == EnvironmentMode::Real;
                                let rec_src = default_teleop_input_for_profile(
                                    &sc.contract.robot_profile,
                                    is_real,
                                    !snap.serial_leader.leader_port.trim().is_empty(),
                                );
                                if rec_src != snap.vr_source {
                                    self.runtime
                                        .dispatch_orch(UnifiedOrchIntent::SelectVrSource(rec_src));
                                }
                            }
                        }
                    }
                }
                if let Some(ep) = &self.sim_vr_ui.capture_engine_pick {
                    ep.as_drop_down()
                        .set_selected_item(cx, snap.engine.to_index());
                }
                if let Some(sp) = &self.sim_vr_ui.capture_source_pick {
                    sp.as_drop_down()
                        .set_selected_item(cx, snap.vr_source.to_index());
                }
                if let Some(sr) = &self.sim_vr_ui.capture_serial_row {
                    sr.set_visible(cx, snap.vr_source == TeleopInputSource::SerialLeaderArm);
                }
                if let Some(sh) = &self.sim_vr_ui.capture_synthetic_hint {
                    sh.set_visible(cx, snap.vr_source == TeleopInputSource::SyntheticLeader);
                }
                let is_nexus = snap.engine == ExecutionEngineKind::NexusSim;
                if let Some(nc) = &self.sim_vr_ui.nexus_capture_card {
                    nc.set_visible(cx, is_nexus);
                }
            }
            if let Some(nx) = _backend.nexus() {
                let tail4 = nx
                    .recent_log
                    .iter()
                    .rev()
                    .take(4)
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                let tail6 = nx
                    .recent_log
                    .iter()
                    .rev()
                    .take(6)
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                if self.section == Section::Capture {
                    if !self.sim_vr_ui.nexus_cap_seeded {
                        if let Some(w) = &self.sim_vr_ui.nexus_cap_leader_input {
                            if w.area() != cx.key_focus() {
                                w.set_text(cx, &nx.settings.leader_port);
                            }
                        }
                        if let Some(w) = &self.sim_vr_ui.nexus_cap_calib_input {
                            if w.area() != cx.key_focus() {
                                w.set_text(cx, &nx.settings.calibration_dir);
                            }
                        }
                        if let Some(w) = &self.sim_vr_ui.nexus_cap_python_input {
                            if w.area() != cx.key_focus() {
                                w.set_text(cx, &nx.settings.python);
                            }
                        }
                        if let Some(w) = &self.sim_vr_ui.nexus_cap_output_root_input {
                            if w.area() != cx.key_focus() {
                                w.set_text(cx, &nx.settings.output_root);
                            }
                        }
                        if let Some(w) = &self.sim_vr_ui.nexus_cap_ep_input {
                            if w.area() != cx.key_focus() {
                                w.set_text(
                                    cx,
                                    nx.settings.remote_endpoint.as_deref().unwrap_or(""),
                                );
                            }
                        }
                        if let Some(chk) = &self.sim_vr_ui.nexus_cap_synth_chk {
                            chk.as_check_box()
                                .set_active(cx, nx.settings.synthetic, Animate::No);
                        }
                        self.sim_vr_ui.nexus_cap_seeded = true;
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_cap_start {
                        style::set_button_enabled(cx, b, nx.allows(&NexusIntent::StartCapture));
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_cap_stop {
                        style::set_button_enabled(
                            cx,
                            b,
                            nx.allows(&NexusIntent::Stop)
                                && nx.kind == Some(NexusKind::Capture),
                        );
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_cap_reset {
                        style::set_button_enabled(cx, b, nx.allows(&NexusIntent::Reset));
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_cap_pause {
                        let is_paused = nx.snapshot.phase == "paused";
                        b.set_text(
                            cx,
                            if is_paused {
                                self.tr("继续", "Resume")
                            } else {
                                self.tr("暂停", "Pause")
                            },
                        );
                        style::set_button_enabled(
                            cx,
                            b,
                            nx.allows(&NexusIntent::Pause) || nx.allows(&NexusIntent::Resume),
                        );
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_cap_step {
                        style::set_button_enabled(cx, b, nx.allows(&NexusIntent::Step));
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_cap_record {
                        style::set_button_enabled(cx, b, nx.allows(&NexusIntent::Record));
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_cap_finish {
                        style::set_button_enabled(cx, b, nx.allows(&NexusIntent::Finish));
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_cap_save {
                        style::set_button_enabled(cx, b, nx.allows(&NexusIntent::Save));
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_cap_discard {
                        style::set_button_enabled(cx, b, nx.allows(&NexusIntent::Discard));
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_cap_open_ds {
                        style::set_button_enabled(cx, b, nx.allows(&NexusIntent::OpenSavedDataset));
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_cap_to_train {
                        style::set_button_enabled(cx, b, nx.snapshot.dataset.is_some());
                    }
                    if let Some(l) = &self.sim_vr_ui.nexus_cap_status_lbl {
                        l.set_text(
                            cx,
                            &format!(
                                "状态：{} · {} 帧\n{}",
                                nx.snapshot.phase, nx.snapshot.frames, nx.snapshot.message
                            ),
                        );
                    }
                    if let Some(l) = &self.sim_vr_ui.nexus_cap_log_lbl {
                        l.set_text(cx, &tail4);
                    }
                }
                if self.section == Section::Train {
                    if !self.sim_vr_ui.nexus_train_seeded {
                        if let Some(inp) = &self.sim_vr_ui.nexus_train_dataset_input {
                            if inp.area() != cx.key_focus() && inp.text().trim().is_empty() {
                                inp.set_text(cx, &nx.settings.dataset);
                            }
                        }
                        if let Some(inp) = &self.sim_vr_ui.nexus_train_steps_input {
                            if inp.area() != cx.key_focus() && !nx.settings.train_steps.trim().is_empty() {
                                inp.set_text(cx, &nx.settings.train_steps);
                            }
                        }
                        self.sim_vr_ui.nexus_train_seeded = true;
                    }
                    if self.sim_vr_ui.pending_use_open_ds_fill
                        && self.pending_nexus_intents.is_empty()
                    {
                        self.sim_vr_ui.pending_use_open_ds_fill = false;
                        if let Some(inp) = &self.sim_vr_ui.nexus_train_dataset_input {
                            inp.set_text(cx, &nx.settings.dataset);
                        }
                    }
                    if !nx.busy
                        && nx.kind == Some(NexusKind::Train)
                        && matches!(nx.snapshot.phase.as_str(), "completed" | "done" | "saved")
                    {
                        if let Some(p) = &nx.snapshot.checkpoint {
                            self.sim_vr_ui.nexus_train_completed_ckpt =
                                Some(p.display().to_string());
                        }
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_train_start {
                        style::set_button_enabled(cx, b, nx.allows(&NexusIntent::Train));
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_train_stop {
                        style::set_button_enabled(
                            cx,
                            b,
                            nx.busy && nx.kind == Some(NexusKind::Train),
                        );
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_train_to_rollout {
                        let completed_ckpt = self.sim_vr_ui.nexus_train_completed_ckpt.as_deref();
                        let hist_ckpt = nx.settings.checkpoint.trim();
                        let has_ckpt = completed_ckpt.is_some()
                            || (nx.kind == Some(NexusKind::Train)
                                && nx.snapshot.checkpoint.is_some())
                            || !hist_ckpt.is_empty();
                        style::set_button_enabled(cx, b, has_ckpt);
                        b.set_text(
                            cx,
                            if completed_ckpt.is_some() {
                                self.tr("带入本轮检查点至推理 →", "Use Trained Checkpoint →")
                            } else {
                                self.tr("带入历史检查点至推理 →", "Use Historical Checkpoint →")
                            },
                        );
                    }
                    if let Some(l) = &self.sim_vr_ui.nexus_train_status_lbl {
                        l.set_text(
                            cx,
                            &format!(
                                "Step {}/{} · 状态：{} · {}",
                                nx.snapshot.steps,
                                nx.snapshot.total_steps,
                                nx.snapshot.phase,
                                nx.snapshot.message
                            ),
                        );
                    }
                    if let Some(sp) = &self.sim_vr_ui.nexus_train_spark {
                        let vals: Vec<f64> = nx.loss_history.iter().map(|(_, v)| *v).collect();
                        sp.as_spark()
                            .set(cx, &vals, None, 3, if light { 1.0 } else { 0.0 });
                    }
                    if let Some(l) = &self.sim_vr_ui.nexus_train_loss_lbl {
                        let spark = format_unicode_loss_sparkline(&nx.loss_history);
                        let last_loss = nx
                            .loss_history
                            .last()
                            .map(|(_, v)| format!("{v:.4}"))
                            .unwrap_or_else(|| "—".into());
                        l.set_text(cx, &format!("Loss 曲线：{spark}  最新：{last_loss}"));
                    }
                    if let Some(l) = &self.sim_vr_ui.nexus_train_log_lbl {
                        l.set_text(cx, &tail6);
                    }
                }
                if self.section == Section::Models {
                    if !self.sim_vr_ui.nexus_rollout_seeded {
                        if let Some(inp) = &self.sim_vr_ui.nexus_rollout_ckpt_input {
                            if inp.area() != cx.key_focus() && inp.text().trim().is_empty() {
                                inp.set_text(cx, &nx.settings.checkpoint);
                            }
                        }
                        if let Some(inp) = &self.sim_vr_ui.nexus_rollout_steps_input {
                            if inp.area() != cx.key_focus() && !nx.settings.rollout_steps.trim().is_empty()
                            {
                                inp.set_text(cx, &nx.settings.rollout_steps);
                            }
                        }
                        self.sim_vr_ui.nexus_rollout_seeded = true;
                    }
                    if let Some(rc) = &self.sim_vr_ui.nexus_rollout_card {
                        rc.set_visible(cx, self.exec_target_index == 3);
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_rollout_start {
                        style::set_button_enabled(cx, b, nx.allows(&NexusIntent::Run));
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_rollout_stop {
                        style::set_button_enabled(
                            cx,
                            b,
                            nx.busy && nx.kind == Some(NexusKind::Rollout),
                        );
                    }
                    if let Some(b) = &self.sim_vr_ui.btn_nexus_rollout_replay {
                        let can_rep = nx.snapshot.video.is_some() && !nx.busy;
                        style::set_button_enabled(cx, b, can_rep);
                        b.set_text(
                            cx,
                            if self.nexus_rollout_replaying {
                                self.tr("■ 停止回放录像", "■ Stop Replay")
                            } else {
                                self.tr("↻ 回放推理录像 (.mp4)", "↻ Replay Video")
                            },
                        );
                    }
                    if let Some(l) = &self.sim_vr_ui.nexus_rollout_status_lbl {
                        let vid_s = nx
                            .snapshot
                            .video
                            .as_ref()
                            .map(|p| {
                                style::compact_display_path(
                                    p,
                                    &dorobot_studio_core::runtime::user_data(),
                                    self.en,
                                )
                            })
                            .unwrap_or_else(|| "—".into());
                        let outcome = match nx.snapshot.task_success {
                            Some(true) => self.tr("成功 (cube placed)", "Passed"),
                            Some(false) => self.tr("未完成 (not completed)", "Failed"),
                            None => self.tr("待定 (Unassessed)", "Unassessed"),
                        };
                        let msg_part = if nx.snapshot.message.trim().is_empty() {
                            String::new()
                        } else {
                            format!("\n{}", nx.snapshot.message.trim())
                        };
                        let err_part = self
                            .nexus_rollout_video_err
                            .as_deref()
                            .map(|e| format!("\n录像加载失败：{e}"))
                            .unwrap_or_default();
                        l.set_text(
                            cx,
                            &format!(
                                "状态：{} · 帧 {} · 结果：{outcome} · 录像：{vid_s}{msg_part}{err_part}",
                                nx.snapshot.phase, nx.snapshot.frames
                            ),
                        );
                    }
                    if let Some(l) = &self.sim_vr_ui.nexus_rollout_log_lbl {
                        l.set_text(cx, &tail4);
                    }
                }
            }

            let env_running = snap.dsim_connected && snap.sim_loopback_active;
            let env_starting = matches!(
                snap.dsim_service.phase,
                ManagedServicePhase::Starting | ManagedServicePhase::Probing
            );
            let env_failed = snap.dsim_service.phase == ManagedServicePhase::Failed && !env_running;
            if let Some(b) = &self.sim_vr_ui.btn_start_sim_env {
                b.set_visible(cx, !env_running && !env_starting);
            }
            if let Some(r) = &self.sim_vr_ui.sim_env_starting_row {
                r.set_visible(cx, env_starting);
            }
            if let Some(l) = &self.sim_vr_ui.sim_env_starting_label {
                let step = snap.sim_env_starting_step.as_deref().unwrap_or(self.tr(
                    "正在启动仿真环境…",
                    "Starting sim environment…",
                ));
                l.set_text(cx, step);
            }
            if let Some(err_b) = &self.sim_vr_ui.sim_env_err_banner {
                err_b.set_visible(cx, env_failed);
                if env_failed {
                    let msg = if self.en {
                        snap.dsim_service.error_en.as_deref().unwrap_or("Simulation failed to start")
                    } else {
                        snap.dsim_service.error_zh.as_deref().unwrap_or("仿真环境启动失败")
                    };
                    style::set_banner_tone(cx, err_b, msg, light, 3u8);
                }
            }
            if let Some(rb) = &self.sim_vr_ui.sim_env_running_box {
                rb.set_visible(cx, env_running);
            }
            if let Some(stop_b) = &self.sim_vr_ui.btn_stop_sim_env {
                let is_ext = snap.dsim_service.ownership == ServiceOwnership::External;
                stop_b.set_text(
                    cx,
                    if is_ext {
                        self.tr("断开连接", "Disconnect")
                    } else {
                        self.tr("停止环境", "Stop Sim")
                    },
                );
            }
            if snap.pico4_service.phase != self.sim_vr_ui.last_pico4_phase {
                self.sim_vr_ui.last_pico4_phase = snap.pico4_service.phase;
                if self.section == Section::Capture
                    && matches!(
                        snap.pico4_service.phase,
                        ManagedServicePhase::Starting
                            | ManagedServicePhase::Running
                            | ManagedServicePhase::Failed
                    )
                {
                    self.sim_vr_ui.pico4_panel_open = true;
                }
            }
            if snap.pico4_service.phase == ManagedServicePhase::Running
                && self.sim_vr_ui.last_synced_relay_mode != Some(snap.pico4_relay_mode)
            {
                self.sim_vr_ui.pico4_relay_mode = snap.pico4_relay_mode;
                self.sim_vr_ui.last_synced_relay_mode = Some(snap.pico4_relay_mode);
                if let (Some(url), Some(inp)) = (
                    snap.pico4_relay_url.as_deref(),
                    &self.sim_vr_ui.pico4_relay_input,
                ) {
                    if inp.text().trim().is_empty() && !url.trim().is_empty() {
                        inp.set_text(cx, url);
                    }
                }
            }
            let p4_visible = self.sim_vr_ui.pico4_panel_open;
            if let Some(btn) = &self.sim_vr_ui.btn_pair_pico4 {
                let txt = if p4_visible && snap.pico4_service.phase == ManagedServicePhase::Running {
                    self.tr("收起配对", "Hide Pair")
                } else if !p4_visible && snap.pico4_service.phase == ManagedServicePhase::Running {
                    self.tr("配对 PICO 4 ✓", "Pair PICO 4 ✓")
                } else {
                    self.tr("配对 PICO 4", "Pair PICO 4")
                };
                btn.set_text(cx, txt);
            }
            if let Some(card) = &self.sim_vr_ui.pico4_pair_card {
                card.set_visible(cx, p4_visible);
            }
            if p4_visible {
                if let Some(lan_row) = &self.sim_vr_ui.pico4_lan_row {
                    lan_row.set_visible(cx, !self.sim_vr_ui.pico4_relay_mode);
                }
                if let Some(relay_row) = &self.sim_vr_ui.pico4_relay_row {
                    relay_row.set_visible(cx, self.sim_vr_ui.pico4_relay_mode);
                }
                if let Some(preview) = &self.sim_vr_ui.pico4_relay_url_preview {
                    let typed = self
                        .sim_vr_ui
                        .pico4_relay_input
                        .as_ref()
                        .map(|w| w.text().trim().to_string())
                        .unwrap_or_default();
                    let applied = snap
                        .pico4_relay_url
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("");
                    let shown = if !typed.is_empty() { typed } else { applied.to_string() };
                    let visible = self.sim_vr_ui.pico4_relay_mode && !shown.is_empty();
                    preview.set_visible(cx, visible);
                    if visible {
                        preview.set_text(
                            cx,
                            &format!("{}: {shown}", self.tr("当前地址", "Current URL")),
                        );
                    }
                }
                if let Some(mode_pick) = &self.sim_vr_ui.pico4_mode_pick {
                    mode_pick
                        .as_drop_down()
                        .set_selected_item(cx, if self.sim_vr_ui.pico4_relay_mode { 1 } else { 0 });
                }
                let ips: Vec<String> = if snap.pico4_lan_candidates.is_empty() {
                    vec!["127.0.0.1".to_string()]
                } else {
                    snap.pico4_lan_candidates.iter().map(|c| c.ip.clone()).collect()
                };
                if ips != self.sim_vr_ui.pico4_lan_ips {
                    self.sim_vr_ui.pico4_lan_ips = ips.clone();
                    if let Some(pick) = &self.sim_vr_ui.pico4_lan_pick {
                        let labels: Vec<String> = if snap.pico4_lan_candidates.is_empty() {
                            vec!["127.0.0.1".to_string()]
                        } else {
                            snap.pico4_lan_candidates
                                .iter()
                                .map(|c| format!("{} ({})", c.ip, c.adapter))
                                .collect()
                        };
                        pick.as_drop_down().set_labels(cx, labels);
                    }
                }
                if let Some(pick) = &self.sim_vr_ui.pico4_lan_pick {
                    let sel_idx = snap
                        .pico4_selected_lan_ip
                        .as_deref()
                        .and_then(|sel| ips.iter().position(|x| x == sel))
                        .unwrap_or(0);
                    pick.as_drop_down().set_selected_item(cx, sel_idx);
                }
                if let Some(lbl) = &self.sim_vr_ui.pico4_short_url_label {
                    let short_txt = snap
                        .pico4_pairing_url
                        .as_deref()
                        .filter(|u| !u.trim().is_empty())
                        .unwrap_or("https://<IP>:8012");
                    lbl.set_text(cx, short_txt);
                }
                if let Some(btn) = &self.sim_vr_ui.btn_pico4_copy_short_url {
                    btn.as_button().set_enabled(
                        cx,
                        snap.pico4_pairing_url
                            .as_deref()
                            .is_some_and(|u| !u.trim().is_empty()),
                    );
                }
                if let Some(lbl) = &self.sim_vr_ui.pico4_pin_label {
                    let pin_txt = match snap.pico4_service.phase {
                        ManagedServicePhase::Starting => self.tr("启动中…", "Starting…").to_string(),
                        ManagedServicePhase::Running => {
                            let p = snap.pico4_pairing_pin.as_deref().unwrap_or("—");
                            p.to_string()
                        }
                        ManagedServicePhase::Failed => self.tr("启动失败", "Failed").to_string(),
                        _ => "—".to_string(),
                    };
                    lbl.set_text(cx, &pin_txt);
                }
                if let Some(body) = &self.sim_vr_ui.pico4_qr_body {
                    body.set_visible(cx, self.sim_vr_ui.pico4_qr_open);
                }
                if let Some(btn) = &self.sim_vr_ui.btn_pico4_copy_url {
                    btn.as_button().set_enabled(cx, snap.pico4_paired_full_url.is_some());
                }
                if let Some(btn) = &self.sim_vr_ui.btn_pico4_rotate_pin {
                    btn.as_button().set_enabled(
                        cx,
                        snap.pico4_service.phase == ManagedServicePhase::Running
                            && snap.pico4_service.ownership == ServiceOwnership::Managed,
                    );
                }
                if let Some(btn) = &self.sim_vr_ui.btn_pico4_stop {
                    btn.set_visible(
                        cx,
                        matches!(
                            snap.pico4_service.phase,
                            ManagedServicePhase::Starting | ManagedServicePhase::Running
                        ),
                    );
                }
                let mut qr_too_long = false;
                if let (Some(qr_box), Some(qr_img)) = (
                    self.sim_vr_ui.pico4_qr_box.clone(),
                    self.sim_vr_ui.pico4_qr_image.clone(),
                ) {
                    if let Some(url) = snap.pico4_pairing_url.as_deref().filter(|u| !u.trim().is_empty()) {
                        if self.sim_vr_ui.last_qr_url.as_deref() != Some(url) {
                            if let Ok(mat) = encode_qr_matrix(url.as_bytes()) {
                                let (px, bgra) = mat.to_bgra_u32(140, 4);
                                let tex = Texture::new_with_format(
                                    cx,
                                    TextureFormat::VecBGRAu8_32 {
                                        data: Some(bgra),
                                        width: px,
                                        height: px,
                                        updated: TextureUpdated::Full,
                                    },
                                );
                                qr_img.as_image().set_texture(cx, Some(tex));
                                self.sim_vr_ui.last_qr_url = Some(url.to_string());
                            } else {
                                qr_img.as_image().set_texture(cx, None);
                                self.sim_vr_ui.last_qr_url = None;
                                qr_too_long = true;
                            }
                        }
                        qr_box.set_visible(cx, self.sim_vr_ui.last_qr_url.is_some());
                    } else {
                        if self.sim_vr_ui.last_qr_url.is_some() {
                            qr_img.as_image().set_texture(cx, None);
                            self.sim_vr_ui.last_qr_url = None;
                        }
                        qr_box.set_visible(cx, false);
                    }
                }
                if let Some(guide) = &self.sim_vr_ui.pico4_guide_label {
                    let bare_url = snap
                        .pico4_pairing_url
                        .as_deref()
                        .unwrap_or("https://<IP>:8012");
                    let text = if snap.pico4_service.phase == ManagedServicePhase::Failed {
                        if self.en {
                            snap.pico4_service
                                .error_en
                                .as_deref()
                                .unwrap_or("PICO 4 server failed to start")
                                .to_string()
                        } else {
                            snap.pico4_service
                                .error_zh
                                .as_deref()
                                .unwrap_or("PICO 4 配对服务启动失败")
                                .to_string()
                        }
                    } else if qr_too_long
                        || snap
                            .pico4_pairing_url
                            .as_deref()
                            .is_some_and(|u| u.len() > 134)
                    {
                        if self.en {
                            format!(
                                "Pairing URL exceeds 134 bytes (QR V6-L limit); QR hidden. Shorten the relay URL or copy it directly:\n{bare_url}"
                            )
                        } else {
                            format!(
                                "配对地址超过 134 字节（QR V6-L 上限），已隐藏二维码；请缩短中继地址或直接复制：\n{bare_url}"
                            )
                        }
                    } else if self.en {
                        format!(
                            "1. Open {bare_url} in headset browser\n2. Cert warning: Advanced -> Continue\n3. Enter 6-digit PIN and click Enter VR"
                        )
                    } else {
                        format!(
                            "1. 头显浏览器访问 {bare_url}\n2. 证书提示点「高级 → 继续前往」\n3. 输入 6 位配对码并点「进入 VR」"
                        )
                    };
                    guide.set_text(cx, &text);
                }
            }

            let estopped = snap.arp_state == dorobot_studio_core::arp_backend::ArpState::Estopped
                || snap.dsim_phase == "estopped";
            if let Some(chip) = &self.sim_vr_ui.hud_arp_chip {
                let (txt, tone) = if estopped {
                    (self.tr("安全:急停", "ARP:E-STOP"), 3u8)
                } else if snap.heartbeat_ok {
                    (self.tr("安全:正常", "ARP:OK"), 1u8)
                } else {
                    (self.tr("安全:离线", "ARP:OFF"), 0u8)
                };
                style::set_chip_tone(cx, chip, txt, light, tone);
            }
            if let Some(chip) = &self.sim_vr_ui.hud_dsim_chip {
                let (txt, tone) = if snap.dsim_connected {
                    (self.tr("仿真:在线", "DSIM:LIVE"), 1u8)
                } else {
                    (self.tr("仿真:离线", "DSIM:OFF"), 0u8)
                };
                style::set_chip_tone(cx, chip, txt, light, tone);
            }
            if let Some(chip) = &self.sim_vr_ui.hud_xr_chip {
                let (txt, tone) = if snap.vr_pose.calibrated {
                    (self.tr("头显:已标", "XR:CAL"), 1u8)
                } else if snap.xr_headset_connected || snap.sim_loopback_active {
                    (self.tr("头显:待标", "XR:WAIT"), 2u8)
                } else {
                    (self.tr("头显:未连", "XR:OFF"), 0u8)
                };
                style::set_chip_tone(cx, chip, txt, light, tone);
            }
            if let Some(chip) = &self.sim_vr_ui.hud_rec_chip {
                let (txt, tone) = match snap.guided_state {
                    dorobot_studio_core::guided_session::GuidedState::Recording => {
                        (self.tr("录制:录中", "REC:ON"), 3u8)
                    }
                    dorobot_studio_core::guided_session::GuidedState::ReviewReady => {
                        (self.tr("录制:审核", "REC:REV"), 2u8)
                    }
                    _ if snap.capture_stage == CaptureStage::ReadyToStart => {
                        if snap.is_start_gate_active() && !snap.start_gate.ready {
                            (self.tr("录制:对位", "REC:ALIGN"), 2u8)
                        } else {
                            (self.tr("录制:就绪", "REC:READY"), 1u8)
                        }
                    }
                    dorobot_studio_core::guided_session::GuidedState::Uploaded => {
                        (self.tr("录制:已存", "REC:SAVED"), 1u8)
                    }
                    _ => (self.tr("录制:空闲", "REC:IDLE"), 0u8),
                };
                style::set_chip_tone(cx, chip, txt, light, tone);
            }
            if let Some(chip) = &self.sim_vr_ui.hud_gate_chip {
                let (txt, tone) = match snap.guided_state {
                    dorobot_studio_core::guided_session::GuidedState::Recording => {
                        (self.tr("门禁:录中", "GATE:REC"), 0u8)
                    }
                    dorobot_studio_core::guided_session::GuidedState::ReviewReady => {
                        (self.tr("门禁:审核", "GATE:REV"), 0u8)
                    }
                    _ if !snap.is_start_gate_active() => (self.tr("门禁:仿真", "GATE:SIM"), 0u8),
                    _ if snap.start_gate.ready => (self.tr("门禁:通过", "GATE:OK"), 1u8),
                    _ => (self.tr("门禁:对位", "GATE:ALIGN"), 3u8),
                };
                style::set_chip_tone(cx, chip, txt, light, tone);
            }
            if let Some(bar) = &self.sim_vr_ui.start_gate_bar {
                let show_bar = !matches!(
                    snap.guided_state,
                    dorobot_studio_core::guided_session::GuidedState::Recording
                        | dorobot_studio_core::guided_session::GuidedState::ReviewReady
                );
                bar.set_visible(cx, show_bar);
                if show_bar {
                    let (msg, tone) = format_start_gate_summary(snap, self.en);
                    style::set_banner_tone(cx, bar, &msg, light, tone);
                }
            }
            if let Some(btn) = &self.sim_vr_ui.btn_rec_primary {
                let connected = snap.sim_loopback_active || snap.dsim_connected;
                if !connected {
                    btn.set_text(
                        cx,
                        self.tr("请先启动上方仿真环境", "Start Sim Environment first"),
                    );
                    style::set_button_enabled(cx, btn, false);
                    if let Some(m) = &self.sim_vr_ui.btn_rec_mark_inline {
                        m.set_visible(cx, false);
                    }
                    if let Some(d) = &self.sim_vr_ui.btn_rec_discard_inline {
                        d.set_visible(cx, false);
                    }
                } else if snap.xr_headset_connected && !snap.vr_pose.calibrated {
                    btn.set_text(
                        cx,
                        self.tr("点击标定头显姿态", "Calibrate Headset Pose"),
                    );
                    style::set_button_enabled(cx, btn, !estopped);
                    if let Some(m) = &self.sim_vr_ui.btn_rec_mark_inline {
                        m.set_visible(cx, false);
                    }
                    if let Some(d) = &self.sim_vr_ui.btn_rec_discard_inline {
                        d.set_visible(cx, false);
                    }
                } else {
                    match snap.guided_state {
                        dorobot_studio_core::guided_session::GuidedState::Recording => {
                            btn.set_text(cx, self.tr("停止录制 (Space)", "Stop Recording (Space)"));
                            style::set_button_enabled(cx, btn, !estopped);
                            if let Some(m) = &self.sim_vr_ui.btn_rec_mark_inline {
                                m.set_visible(cx, true);
                                m.as_button().set_enabled(cx, !estopped);
                            }
                            if let Some(d) = &self.sim_vr_ui.btn_rec_discard_inline {
                                d.set_visible(cx, false);
                            }
                        }
                        dorobot_studio_core::guided_session::GuidedState::ReviewReady => {
                            btn.set_text(
                                cx,
                                self.tr(
                                    "采纳并归位 (Enter)",
                                    "Accept & Home (Enter)",
                                ),
                            );
                            style::set_button_enabled(cx, btn, !estopped);
                            if let Some(m) = &self.sim_vr_ui.btn_rec_mark_inline {
                                m.set_visible(cx, false);
                            }
                            if let Some(d) = &self.sim_vr_ui.btn_rec_discard_inline {
                                d.set_visible(cx, true);
                                d.as_button().set_enabled(cx, !estopped);
                            }
                        }
                        _ if snap.capture_stage == CaptureStage::ReadyToStart => {
                            let gate_blocked = snap.is_start_gate_active() && !snap.start_gate.ready;
                            if gate_blocked {
                                btn.set_text(
                                    cx,
                                    self.tr(
                                        "请将双手移入 10cm 圈内",
                                        "Move Hands into 10cm Ring",
                                    ),
                                );
                            } else {
                                btn.set_text(
                                    cx,
                                    self.tr(
                                        "开始录制 (Space)",
                                        "Start Recording (Space)",
                                    ),
                                );
                            }
                            style::set_button_enabled(cx, btn, !estopped && !gate_blocked);
                            if let Some(m) = &self.sim_vr_ui.btn_rec_mark_inline {
                                m.set_visible(cx, false);
                            }
                            if let Some(d) = &self.sim_vr_ui.btn_rec_discard_inline {
                                d.set_visible(cx, false);
                            }
                        }
                        _ => {
                            btn.set_text(cx, self.tr("开始录制 (Space)", "Start Recording (Space)"));
                            style::set_button_enabled(cx, btn, !estopped);
                            if let Some(m) = &self.sim_vr_ui.btn_rec_mark_inline {
                                m.set_visible(cx, false);
                            }
                            if let Some(d) = &self.sim_vr_ui.btn_rec_discard_inline {
                                d.set_visible(cx, false);
                            }
                        }
                    }
                }
            }

            if let Some(label) = &self.sim_vr_ui.safety_banner_label {
                let release_txt = if snap.release_stop_enabled {
                    self.tr("松开即停：开", "Release stop: ON")
                } else {
                    self.tr(
                        "松开即停：关（现行规程）",
                        "Release stop: OFF",
                    )
                };
                let estop_txt = if snap.arp_state == dorobot_studio_core::arp_backend::ArpState::Estopped {
                    self.tr("⏸ 已急停 · 现场数据已保留", "⏸ E-STOP · Data Preserved")
                } else {
                    self.tr("急停就绪", "E-STOP ready")
                };
                label.set_text(cx, &format!("{estop_txt} · {release_txt}"));
            }
            if let Some(label) = &self.sim_vr_ui.next_step_label {
                let g = snap.next_step_guidance(self.en);
                label.set_text(
                    cx,
                    &format!(
                        "[{}] {} — {}\n→ {}",
                        g.phase_badge, g.headline, g.detail, g.recommended_action
                    ),
                );
            }
            if let Some(label) = &self.sim_vr_ui.atomic_steps_label {
                label.set_text(cx, &snap.atomic_steps_summary(self.en));
            }
            if let Some(rc_lbl) = &self.sim_vr_ui.seq_receipts_label {
                if snap.sequence_run.receipts.is_empty()
                    && snap.sequence_run.phase == crate::unified_orchestration::SequenceRunPhase::Idle
                {
                    rc_lbl.set_text(cx, "");
                    rc_lbl.set_visible(cx, false);
                } else {
                    let seq_lbl = match snap.sequence_run.phase {
                        crate::unified_orchestration::SequenceRunPhase::Idle => self.tr("空闲", "Idle"),
                        crate::unified_orchestration::SequenceRunPhase::Running => self.tr("运行中", "Running"),
                        crate::unified_orchestration::SequenceRunPhase::Completed => self.tr("已完成", "Completed"),
                        crate::unified_orchestration::SequenceRunPhase::Failed => self.tr("已失败", "Failed"),
                        crate::unified_orchestration::SequenceRunPhase::Cancelled => self.tr("已取消", "Cancelled"),
                    };
                    let mut lines = vec![format!(
                        "{}: {seq_lbl} ({}/{})",
                        self.tr("序列执行状态", "Sequence status"),
                        snap.sequence_run.completed_steps,
                        snap.sequence_run.total_steps,
                    )];
                    for r in &snap.sequence_run.receipts {
                        lines.push(super::assembly::format_sequence_receipt_line(r, self.en));
                    }
                    if let Some(err) = &snap.sequence_run.error {
                        lines.push(format!("ERR: {err}"));
                    }
                    rc_lbl.set_text(cx, &lines.join("\n"));
                    rc_lbl.set_visible(cx, true);
                }
            }
            if let Some(row) = &self.sim_vr_ui.seq_failed_row {
                row.set_visible(
                    cx,
                    snap.sequence_run.phase == crate::unified_orchestration::SequenceRunPhase::Failed,
                );
            }
            if let Some(label) = &self.sim_vr_ui.pico4_status_label {
                let url_txt = snap.pico4_webxr_url.as_deref().unwrap_or(self.tr(
                    "未启动（内置 Rust HTTPS/WSS 服务）",
                    "inactive (built-in Rust HTTPS/WSS server)",
                ));
                let conn_txt = if snap.xr_headset_connected {
                    self.tr("已连接", "connected")
                } else {
                    self.tr("等待头显", "waiting")
                };
                let client_txt = snap
                    .xr_headset_client
                    .as_deref()
                    .map(|c| format!(" [{c}]"))
                    .unwrap_or_default();
                let xr_lbl = match snap.vr_pose.tracking_state {
                    dorobot_studio_core::guided_session::TrackingState::Ok => self.tr("正常", "OK"),
                    dorobot_studio_core::guided_session::TrackingState::Degraded => self.tr("降级", "Degraded"),
                    dorobot_studio_core::guided_session::TrackingState::Lost => self.tr("丢失", "Lost"),
                };
                label.set_text(
                    cx,
                    &format!(
                        "PICO 4 WebXR: {url_txt} · {conn_txt}{client_txt} · XR: {xr_lbl} {}={} (#{})",
                        self.tr("标定", "cal"),
                        snap.vr_pose.calibrated,
                        snap.vr_pose.calibration_seq
                    ),
                );
            }
            if let Some(label) = &self.sim_vr_ui.pico4_cheatsheet_label {
                label.set_text(cx, pico4_controller_cheat_sheet(self.en));
            }

            if let Some(label) = &self.sim_vr_ui.status_label {
                let rec_state = snap
                    .recorder_status
                    .as_ref()
                    .map(|r| {
                        let rs = match r.state {
                            dorobot_studio_core::guided_session::RecorderState::Idle => self.tr("空闲", "Idle"),
                            dorobot_studio_core::guided_session::RecorderState::Recording => self.tr("录制中", "Recording"),
                            dorobot_studio_core::guided_session::RecorderState::ReviewReady => self.tr("待审阅", "Review Ready"),
                            dorobot_studio_core::guided_session::RecorderState::Uploading => self.tr("保存中", "Saving"),
                            dorobot_studio_core::guided_session::RecorderState::Uploaded => self.tr("已保存", "Saved"),
                            dorobot_studio_core::guided_session::RecorderState::Error => self.tr("异常", "Error"),
                        };
                        format!("{rs} ({}f)", r.frame_count)
                    })
                    .unwrap_or_else(|| self.tr("未启动", "Idle").into());
                let saved = snap
                    .last_saved_dataset_root
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "—".into());
                let err_short = snap
                    .last_error
                    .as_deref()
                    .map(|e| format!("\nERR: {e}"))
                    .unwrap_or_default();
                let summary_txt = if self.en {
                    format!(
                        "Saved {} ep · {} · DSIM {} (tick={}){err_short}",
                        snap.completed_episodes,
                        if snap.xr_headset_connected { "WebXR live" } else { "Sim VR" },
                        snap.dsim_phase,
                        snap.dsim_sim_tick,
                    )
                } else {
                    format!(
                        "已存 {} 条 · {} · DSIM {} (tick={}){err_short}",
                        snap.completed_episodes,
                        if snap.xr_headset_connected { "WebXR 实时" } else { "页面 VR" },
                        snap.dsim_phase,
                        snap.dsim_sim_tick,
                    )
                };
                label.set_text(cx, &summary_txt);
                if let Some(detail_lbl) = &self.sim_vr_ui.diag_detail_label {
                    let web_vr = snap.web_vr_url.as_deref().unwrap_or("—");
                    let src = snap.last_action_source.as_deref().unwrap_or("—");
                    let grasp = snap.sim_workspace.grasped_by.as_deref().unwrap_or("none");
                    let log_tail_txt = if snap.dsim_service.log_tail.is_empty()
                        && snap.pico4_service.log_tail.is_empty()
                    {
                        String::new()
                    } else {
                        format!(
                            "\n--- logs ---\n{}\n{}",
                            snap.dsim_service.log_tail.join("\n"),
                            snap.pico4_service.log_tail.join("\n")
                        )
                    };
                    let xr_diag = match snap.vr_pose.tracking_state {
                        dorobot_studio_core::guided_session::TrackingState::Ok => self.tr("正常", "OK"),
                        dorobot_studio_core::guided_session::TrackingState::Degraded => self.tr("降级", "Degraded"),
                        dorobot_studio_core::guided_session::TrackingState::Lost => self.tr("丢失", "Lost"),
                    };
                    let seq_diag = match snap.sequence_run.phase {
                        crate::unified_orchestration::SequenceRunPhase::Idle => self.tr("空闲", "Idle"),
                        crate::unified_orchestration::SequenceRunPhase::Running => self.tr("运行中", "Running"),
                        crate::unified_orchestration::SequenceRunPhase::Completed => self.tr("已完成", "Completed"),
                        crate::unified_orchestration::SequenceRunPhase::Failed => self.tr("已失败", "Failed"),
                        crate::unified_orchestration::SequenceRunPhase::Cancelled => self.tr("已取消", "Cancelled"),
                    };
                    let full = format!(
                        "{} · {} · {}\nWeb VR: {web_vr} · src={src}\nARP: {} (hb={}) · DSIM: {} (tick={})\nXR: {xr_diag} cal={} grip={} · Rec: {} · settle={}ms\nCube: grasp={grasp} success={} · Episodes: {} · Seq: {seq_diag} ({}/{}) · Dataset: {saved}{err_short}{log_tail_txt}",
                        snap.engine.label(self.en),
                        snap.vr_source.label(self.en),
                        snap.profile_id,
                        snap.arp_state_label(),
                        snap.heartbeat_ok,
                        snap.dsim_phase,
                        snap.dsim_sim_tick,
                        snap.vr_pose.calibrated,
                        snap.vr_pose.grip_held(),
                        rec_state,
                        snap.review_settle_remaining_ms,
                        snap.sim_workspace.task_success,
                        snap.completed_episodes,
                        snap.sequence_run.completed_steps,
                        snap.sequence_run.total_steps,
                    );
                    detail_lbl.set_text(cx, &full);
                }
            }
            if let Some(btn) = &self.sim_vr_ui.btn_open_web_vr {
                let valid = snap
                    .web_vr_url
                    .as_deref()
                    .is_some_and(is_valid_loopback_http_url);
                btn.as_button().set_enabled(cx, valid);
            }
            if let Some(btn) = &self.sim_vr_ui.btn_build_release {
                btn.as_button().set_enabled(cx, snap.last_saved_dataset_root.is_some());
                let promote = if snap.completed_episodes > 0
                    && snap.guided_state != dorobot_studio_core::guided_session::GuidedState::Recording
                {
                    1.0f64
                } else {
                    0.0f64
                };
                let mut w = btn.clone();
                script_apply_eval!(cx, w, {draw_bg +:{on:#(promote)} draw_text +:{on:#(promote)}});
            }
        }

        let _cl_snap = self.runtime.closed_loop_snapshot();
        if let Some(cl) = Some(&_cl_snap) {
            let has_c3 = !cl.c3_sign_offs.is_empty();
            // Auto-select LocalNexusAct for SO-100/SO-101 tasks on first switch to that task.
            if self.section == Section::Train {
                if let Some(s) = _backend.robotics() {
                    if let Some(tref) = self.selected(Kind::Task) {
                        let tkey = tref.key();
                        if tkey != self.sim_vr_ui.last_auto_train_task_key {
                            self.sim_vr_ui.last_auto_train_task_key = tkey.clone();
                            if let Some(task) = s.resources.tasks.get(&tkey) {
                                let p = task.contract.robot_profile.to_ascii_lowercase();
                                if p.starts_with("so100") || p.starts_with("so101") {
                                    self.sim_vr_ui.train_mode = TrainExecutionMode::LocalNexusAct;
                                    self.sim_vr_ui.train_remote_mode = false;
                                }
                            }
                        }
                    }
                }
            }
            let nexus_act_mode = self.sim_vr_ui.train_mode == TrainExecutionMode::LocalNexusAct;
            let remote_mode = self.sim_vr_ui.train_mode == TrainExecutionMode::RemoteSshCluster;
            self.sim_vr_ui.train_remote_mode = remote_mode;
            if let Some(c) = &self.sim_vr_ui.nexus_local_act_card {
                c.set_visible(cx, nexus_act_mode);
            }
            if let Some(c) = &self.sim_vr_ui.cl_sealed_loop_box {
                c.set_visible(cx, !nexus_act_mode);
            }
            if let Some(btn) = &self.sim_vr_ui.btn_mode_nexus_act {
                let on = if nexus_act_mode { 1.0f64 } else { 0.0f64 };
                let mut w = btn.clone();
                script_apply_eval!(cx, w, {draw_bg +:{on:#(on)} draw_text +:{on:#(on)}});
            }
            if let Some(btn) = &self.sim_vr_ui.btn_mode_local_gpu {
                let on = if self.sim_vr_ui.train_mode == TrainExecutionMode::LocalSealedLoop {
                    1.0f64
                } else {
                    0.0f64
                };
                let mut w = btn.clone();
                script_apply_eval!(cx, w, {draw_bg +:{on:#(on)} draw_text +:{on:#(on)}});
            }
            if let Some(btn) = &self.sim_vr_ui.btn_mode_remote_cluster {
                let on = if remote_mode { 1.0f64 } else { 0.0f64 };
                let mut w = btn.clone();
                script_apply_eval!(cx, w, {draw_bg +:{on:#(on)} draw_text +:{on:#(on)}});
            }
            if let Some(r) = &self.sim_vr_ui.cl_remote_url_row {
                r.set_visible(cx, remote_mode);
            }
            if let Some(r) = &self.sim_vr_ui.cl_train_token_row {
                r.set_visible(cx, remote_mode);
            }
            if let Some(b) = &self.sim_vr_ui.btn_cl_submit_local {
                b.set_visible(cx, !remote_mode);
                b.as_button().set_enabled(cx, !cl.releases.is_empty() && !cl.busy);
            }
            if let Some(b) = &self.sim_vr_ui.btn_cl_submit {
                b.set_visible(cx, remote_mode);
            }
            if let Some(gb) = &self.sim_vr_ui.cl_local_gpu_banner {
                gb.set_visible(cx, !remote_mode);
                if !remote_mode {
                    let ls = &cl.local_training_service;
                    let (txt, tone) = if ls.phase == ManagedServicePhase::Failed {
                        let msg = if self.en {
                            ls.error_en.as_deref().unwrap_or("Local training env check failed")
                        } else {
                            ls.error_zh.as_deref().unwrap_or("本机训练依赖检查失败")
                        };
                        (msg.to_string(), 3u8)
                    } else if ls.cuda_available == Some(true) {
                        let dev = ls.device_label.as_deref().unwrap_or("CUDA");
                        (
                            if self.en {
                                format!("CUDA Ready · {dev} · auto-started on demand")
                            } else {
                                format!("本机 CUDA 就绪 · {dev} · 服务按需自动启动")
                            },
                            1u8,
                        )
                    } else if ls.cuda_available == Some(false) {
                        (
                            self.tr(
                                "当前仅 CPU，训练较慢（未检测到 CUDA GPU）",
                                "CPU only (no CUDA GPU detected; training is slower)",
                            )
                            .to_string(),
                            2u8,
                        )
                    } else if ls.phase == ManagedServicePhase::Probing {
                        (
                            self.tr("正在探测本机 GPU 与训练依赖…", "Probing local GPU & training deps…")
                                .to_string(),
                            0u8,
                        )
                    } else {
                        (
                            self.tr(
                                "本机训练 · 点击一键开始将自动探测 CUDA 并启动",
                                "Local training · auto-probes CUDA & starts on click",
                            )
                            .to_string(),
                            0u8,
                        )
                    };
                    style::set_banner_tone(cx, gb, &txt, light, tone);
                }
            }
            if let Some(tel_lbl) = &self.sim_vr_ui.cl_telemetry_label {
                let txt = if let Some(tel) = &cl.active_telemetry {
                    let spark = render_loss_sparkline(&tel.loss_curve);
                    let last = tel.loss_curve.last();
                    let step_str = last
                        .map(|p| format!("step={} ep={} loss={:.4} lr={:.2e}", p.step, p.epoch, p.loss, p.lr))
                        .unwrap_or_else(|| "step=—".into());
                    let eta = tel
                        .eta_s
                        .map(|e| format!("ETA {e:.0}s"))
                        .unwrap_or_else(|| "ETA —".into());
                    let tail = tel
                        .log_lines
                        .iter()
                        .rev()
                        .take(2)
                        .rev()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("\n");
                    if tail.is_empty() {
                        format!("{step_str} · {:.1}s / {eta}\n{spark}", tel.elapsed_s)
                    } else {
                        format!("{step_str} · {:.1}s / {eta}\n{spark}\n{tail}", tel.elapsed_s)
                    }
                } else {
                    self.tr("实时遥测：等待训练启动", "Telemetry: waiting for job")
                        .to_string()
                };
                tel_lbl.set_text(cx, &txt);
            }
            if let Some(imp_btn) = &self.sim_vr_ui.btn_cl_import_ckpt {
                imp_btn.as_button().set_enabled(
                    cx,
                    matches!(cl.remote_training.phase, TrainingJobPhase::Succeeded { .. }),
                );
            }
            if let Some(reg_btn) = &self.sim_vr_ui.btn_cl_register_skill {
                let has_model = self.selected(Kind::Model).is_some()
                    || matches!(cl.remote_training.phase, TrainingJobPhase::Succeeded { .. });
                reg_btn.as_button().set_enabled(cx, has_model);
            }
            if let Some(live) = &cl.compute_node_live {
                if live.reachable {
                    if let (Some(url_w), Some(tunnel_url)) = (
                        &self.sim_vr_ui.cl_url_input,
                        live.tunnel_local_url.as_deref(),
                    ) {
                        let cur = url_w.text();
                        let cur_t = cur.trim();
                        if cur_t != tunnel_url
                            && (cur_t.is_empty()
                                || cur_t == "https://192.168.1.50:8443"
                                || cur_t.starts_with("http://127.0.0.1:")
                                || cur_t.starts_with("http://localhost:"))
                        {
                            url_w.set_text(cx, tunnel_url);
                        }
                    }
                }
            }
            if let Some(nb) = &self.sim_vr_ui.cl_node_banner {
                if let Some(prov_node) = self.sim_vr_ui.provisioning_notice_node.clone() {
                    if cl.compute_node_live.as_ref().is_some_and(|l| l.node_id == prov_node && l.reachable && !cl.busy) {
                        self.sim_vr_ui.provisioning_notice_node = None;
                        self.notice = if self.en {
                            format!("Compute node {prov_node} daemon is Ready.")
                        } else {
                            format!("算力节点 {prov_node} 守护进程已就绪")
                        };
                        self.notice_error = false;
                    }
                }
                let prov_status = cl
                    .node_provision_status
                    .as_deref()
                    .filter(|s| !s.trim().is_empty());
                let (msg, tone) = if let Some(live) = &cl.compute_node_live {
                    if live.reachable {
                        let gpu = live
                            .gpus
                            .first()
                            .map(|g| format!("{} {}/{}MiB {}%", g.gpu_name, g.vram_used_mib, g.vram_total_mib, g.gpu_util_pct))
                            .unwrap_or_else(|| "CPU".into());
                        let rtt = live.heartbeat_rtt_ms.map(|m| format!("{m}ms")).unwrap_or_else(|| "—".into());
                        let extra = prov_status.map(|s| format!(" · {s}")).unwrap_or_default();
                        (format!("● {} · {rtt} · {gpu}{extra}", live.node_id), 1u8)
                    } else {
                        (
                            format!("○ {} · {}", live.node_id, live.last_error.as_deref().unwrap_or("unreachable")),
                            3u8,
                        )
                    }
                } else if let Some(status) = prov_status {
                    let tone = if cl.last_error.is_some() { 3u8 } else { 0u8 };
                    (status.to_string(), tone)
                } else if !cl.compute_nodes.is_empty() {
                    let count = cl.compute_nodes.len();
                    (
                        if self.en {
                            format!("{count} SSH compute node(s) configured (no secrets saved on disk)")
                        } else {
                            format!("已配置 {count} 台 SSH 算力节点（磁盘零明文凭据）")
                        },
                        0u8,
                    )
                } else {
                    (
                        self.tr(
                            "尚未添加远端算力节点（默认使用 SSH 回环隧道 + 256-bit Bearer Token）",
                            "No remote nodes yet (SSH loopback tunnel + 256-bit Bearer Token)",
                        )
                        .to_string(),
                        0u8,
                    )
                };
                style::set_banner_tone(cx, nb, &msg, light, tone);
            }
            if let Some(chip) = &self.sim_vr_ui.hud_c3_chip {
                let (txt, tone) = if has_c3 {
                    (self.tr("部署:就绪", "C3:SIGNED"), 1u8)
                } else {
                    (self.tr("部署:未就绪", "C3:UNSIGN"), 2u8)
                };
                style::set_chip_tone(cx, chip, txt, light, tone);
            }
            if let Some(label) = &self.sim_vr_ui.cl_status_label {
                let rel_line = cl
                    .releases
                    .last()
                    .map(|r| {
                        let sha = r.bundle_sha256.get(..8).unwrap_or(&r.bundle_sha256);
                        let id_short = r.release_id.get(..22).unwrap_or(&r.release_id);
                        format!(
                            "{} {id_short}\n{} · sha={sha}",
                            self.tr("锁定发布版", "Rel"),
                            r.profile_id,
                        )
                    })
                    .unwrap_or_else(|| self.tr("尚无已校验锁定发布版", "No verified release").into());
                let rt = &cl.remote_training;
                let has_ckpt = matches!(rt.phase, TrainingJobPhase::Succeeded { .. });
                let ckpt_full = match &rt.phase {
                    TrainingJobPhase::Succeeded {
                        checkpoint_sha256, ..
                    } => Some(checkpoint_sha256.as_str()),
                    _ => None,
                };
                let ckpt_short = ckpt_full
                    .map(|s| s.get(..12).unwrap_or(s))
                    .unwrap_or("—");
                let phase_line = match &rt.phase {
                    TrainingJobPhase::Idle => self.tr("训练: 空闲", "Train: Idle").to_string(),
                    TrainingJobPhase::Queued => self.tr("训练: 排队中", "Train: Queued").to_string(),
                    TrainingJobPhase::Preparing => {
                        self.tr("训练: 准备中", "Train: Preparing").to_string()
                    }
                    TrainingJobPhase::Running { epoch, total_epochs, loss, .. } => {
                        if self.en {
                            format!("Train: Running {epoch}/{total_epochs} loss={loss:.3}")
                        } else {
                            format!("训练: 运行中 {epoch}/{total_epochs} 损失={loss:.3}")
                        }
                    }
                    TrainingJobPhase::Evaluating => {
                        self.tr("训练: 评估中", "Train: Evaluating").to_string()
                    }
                    TrainingJobPhase::Succeeded { eval_summary, .. } => {
                        if self.en {
                            format!("Train: Succeeded ({eval_summary})")
                        } else {
                            format!("训练: 已完成 ({eval_summary})")
                        }
                    }
                    TrainingJobPhase::Failed { reason } => {
                        if self.en {
                            format!("Train: Failed — {reason}")
                        } else {
                            format!("训练: 失败 — {reason}")
                        }
                    }
                    TrainingJobPhase::Cancelled => self.tr("训练: 已取消", "Train: Cancelled").to_string(),
                };
                let text = if let Some(err) = cl.last_error.as_deref() {
                    format!("{rel_line}\nERR: {err}")
                } else {
                    format!("{rel_line}\n{phase_line}")
                };
                label.set_text(cx, &text);
                if let Some(ckpt_lbl) = &self.sim_vr_ui.cl_ckpt_sha_label {
                    let real_edge = cl
                        .tier_pins
                        .iter()
                        .rev()
                        .find(|p| p.artifact_kind == "edge_artifact" && is_valid_sha256_hex(&p.artifact_sha256));
                    if let Some(pin) = real_edge {
                        ckpt_lbl.set_text(
                            cx,
                            &format!(
                                "[Auto · edge_artifact ✓] {}",
                                pin.artifact_sha256.get(..12).unwrap_or(&pin.artifact_sha256)
                            ),
                        );
                        if let Some(inp) = &self.sim_vr_ui.cl_artifact_sha_input {
                            let cur = inp.text();
                            if cur.trim().is_empty()
                                || self.sim_vr_ui.last_auto_filled_edge_sha.as_deref()
                                    == Some(cur.trim())
                            {
                                inp.set_text(cx, &pin.artifact_sha256);
                                self.sim_vr_ui.last_auto_filled_edge_sha =
                                    Some(pin.artifact_sha256.clone());
                            }
                        }
                    } else {
                        ckpt_lbl.set_text(cx, &format!("Ckpt: {ckpt_short}"));
                    }
                }
                if let Some(btn) = &self.sim_vr_ui.btn_cl_fill_ckpt_sha {
                    btn.as_button().set_enabled(cx, has_ckpt);
                }
                if let Some(bar) = &self.sim_vr_ui.cl_deploy_gate_bar {
                    let (msg, tone) = if let Some(code) = cl.last_error_code.as_deref() {
                        let txt = match code {
                            "E_TIER_DISABLED" => self.tr("门禁阻断：算力层已禁用", "BLOCKED: tier disabled").to_string(),
                            "E_PIN_REQUIRED" => self.tr("门禁阻断：缺 SHA Pin", "BLOCKED: missing SHA pin").to_string(),
                            "E_INVALID_DIGEST" => self.tr("门禁阻断：SHA 格式无效", "BLOCKED: invalid SHA").to_string(),
                            "E_ARTIFACT_REQUIRED" => self.tr("门禁阻断：需导出工件 SHA", "BLOCKED: artifact SHA").to_string(),
                            "E_C3_SIGNOFF_REQUIRED" => self.tr("门禁阻断：需 C3 签核", "BLOCKED: C3 sign-off").to_string(),
                            "E_RELEASE_SHA_REQUIRED" => self.tr("门禁阻断：缺锁定发布版 SHA 绑定", "BLOCKED: release SHA").to_string(),
                            other => {
                                if self.en {
                                    format!("BLOCKED: {other}")
                                } else {
                                    format!("门禁阻断：{other}")
                                }
                            }
                        };
                        (txt, 3u8)
                    } else {
                        match cl.last_deploy_check.as_deref() {
                            Some(deploy_line)
                                if deploy_line.contains("DEPLOY_OK") || deploy_line.starts_with("OK") =>
                            {
                                (format_deploy_gate_banner(deploy_line, self.en), 1u8)
                            }
                            Some(deploy_line) if deploy_line != "—" => (deploy_line.to_string(), 3u8),
                            _ => (self.tr("门禁：未校验", "Gate: pending").to_string(), 0u8),
                        }
                    };
                    style::set_banner_tone(cx, bar, &msg, light, tone);
                }
                if let Some(btn) = &self.sim_vr_ui.btn_cl_submit {
                    btn.as_button().set_enabled(cx, !cl.releases.is_empty() && !cl.busy);
                }
                for slot in [
                    &self.sim_vr_ui.btn_cl_pin_5090,
                    &self.sim_vr_ui.btn_cl_pin_310p,
                    &self.sim_vr_ui.btn_cl_pin_20t,
                ] {
                    if let Some(btn) = slot {
                        btn.as_button().set_enabled(cx, has_ckpt);
                    }
                }
                if let Some(btn) = &self.sim_vr_ui.btn_cl_revoke_signoff {
                    btn.as_button().set_enabled(cx, has_c3);
                }
                if let Some(btn) = &self.sim_vr_ui.btn_cl_cancel {
                    btn.as_button()
                        .set_enabled(cx, cl.busy || self.runtime.has_detached_remote_job());
                }
            }
        }
    }

    fn build_compute_node_from_inputs(&self) -> crate::closed_loop::ComputeNodeConfig {
        let node_id = self
            .sim_vr_ui
            .cl_node_id_input
            .as_ref()
            .map(|w| w.text().trim().to_string())
            .unwrap_or_default();
        let ssh_user = self
            .sim_vr_ui
            .cl_node_user_input
            .as_ref()
            .map(|w| w.text().trim().to_string())
            .unwrap_or_default();
        let ssh_host = self
            .sim_vr_ui
            .cl_node_host_input
            .as_ref()
            .map(|w| w.text().trim().to_string())
            .unwrap_or_default();
        let ssh_port = self
            .sim_vr_ui
            .cl_node_port_input
            .as_ref()
            .and_then(|w| w.text().trim().parse::<u16>().ok())
            .unwrap_or(22);
        let key_path = self
            .sim_vr_ui
            .cl_node_key_path_input
            .as_ref()
            .map(|w| w.text().trim().to_string())
            .filter(|s| !s.is_empty());
        let auth = match key_path {
            Some(k) => crate::closed_loop::NodeAuthKind::SshKeyFile {
                key_path: PathBuf::from(k),
            },
            None => crate::closed_loop::NodeAuthKind::SshAgent,
        };
        let remote_python_override = self
            .sim_vr_ui
            .cl_node_python_input
            .as_ref()
            .map(|w| w.text().trim().to_string())
            .filter(|s| !s.is_empty());
        let transport_mode = crate::closed_loop::NodeTransportMode::SshLoopbackTunnel;
        crate::closed_loop::ComputeNodeConfig {
            node_id,
            display_name: format!("{ssh_user}@{ssh_host}"),
            ssh_user,
            ssh_host,
            ssh_port,
            auth,
            transport_mode,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override,
            supervisor: crate::closed_loop::DaemonSupervisorKind::SystemdUser,
            daemon_version: crate::closed_loop::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        }
    }

    pub(super) fn handle_sim_vr_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        backend: &mut dyn Backend,
    ) -> bool {
        let clicked = |slot: &Option<WidgetRef>| {
            slot.as_ref()
                .is_some_and(|w| w.as_button().clicked(actions))
        };

        if clicked(&self.sim_vr_ui.debug_vr_toggle) {
            self.debug_vr_open = !self.debug_vr_open;
            if let Some(body) = &self.sim_vr_ui.debug_vr_body {
                body.set_visible(cx, self.debug_vr_open);
            }
            if let Some(t) = &self.sim_vr_ui.debug_vr_toggle {
                t.set_text(
                    cx,
                    &format!(
                        "{} {}",
                        if self.debug_vr_open { "▾" } else { "▸" },
                        self.tr("虚拟 VR 与调试", "Virtual VR & Debug")
                    ),
                );
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.pico4_diag_toggle) {
            self.pico4_diag_open = !self.pico4_diag_open;
            if let Some(body) = &self.sim_vr_ui.pico4_diag_body {
                body.set_visible(cx, self.pico4_diag_open);
            }
            if let Some(t) = &self.sim_vr_ui.pico4_diag_toggle {
                t.set_text(
                    cx,
                    &format!(
                        "{} {}",
                        if self.pico4_diag_open { "▾" } else { "▸" },
                        self.tr("PICO 4 与诊断", "PICO 4 & Diagnostics")
                    ),
                );
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.cloud_record_toggle) {
            self.cloud_record_open = !self.cloud_record_open;
            if let Some(body) = &self.sim_vr_ui.cloud_record_body {
                body.set_visible(cx, self.cloud_record_open);
            }
            if let Some(t) = &self.sim_vr_ui.cloud_record_toggle {
                style::set_disclosure_open(
                    cx,
                    t,
                    self.cloud_record_open,
                    self.tr("CloudRecord JSON 校验", "CloudRecord JSON"),
                );
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.adv_conn_toggle) {
            self.sim_vr_ui.adv_conn_open = !self.sim_vr_ui.adv_conn_open;
            if let Some(body) = &self.sim_vr_ui.adv_conn_body {
                body.set_visible(cx, self.sim_vr_ui.adv_conn_open);
            }
            if let Some(t) = &self.sim_vr_ui.adv_conn_toggle {
                style::set_disclosure_open(
                    cx,
                    t,
                    self.sim_vr_ui.adv_conn_open,
                    self.tr("高级连接（外部仿真 / 纯回环）", "Advanced (External DSIM / Loopback)"),
                );
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_start_sim_env) {
            let output_root = backend
                .robotics()
                .map(|s| s.data_root.clone())
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| std::env::temp_dir().join("dorobot-sim-vr"));
            let (task_title, gate) = if let Some(s) = backend.robotics() {
                if self.selected(Kind::Task).is_none() {
                    if let Some(first_valid) = s.resources.tasks.values().find(|t| {
                        s.resources
                            .scenes
                            .get(&t.scene.key())
                            .is_some_and(|sc| s.resources.devices.contains_key(&sc.principal_device.key()))
                    }) {
                        self.select(Kind::Task, first_valid.meta.reference.clone(), s);
                    }
                }
                let (t, _, _, g) = self.active_task_capture_params(s);
                (t, g)
            } else {
                (
                    String::new(),
                    Err(self
                        .tr(
                            "请先选择场景并保存任务版本后再进入采集",
                            "Select a scene and save the task before entering capture",
                        )
                        .into()),
                )
            };
            if let Err(err) = gate {
                self.notice = err;
                self.notice_error = true;
                return true;
            }
            self.runtime.dispatch_orch(
                UnifiedOrchIntent::StartManagedSimEnvironment {
                    output_root,
                    task_title,
                },
            );
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cancel_sim_env)
            || clicked(&self.sim_vr_ui.btn_stop_sim_env)
        {
            self.runtime.dispatch_orch(
                UnifiedOrchIntent::StopManagedSimEnvironment,
            );
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_pair_pico4) {
            self.sim_vr_ui.pico4_panel_open = !self.sim_vr_ui.pico4_panel_open;
            if let Some(card) = &self.sim_vr_ui.pico4_pair_card {
                card.set_visible(cx, self.sim_vr_ui.pico4_panel_open);
            }
            if self.sim_vr_ui.pico4_panel_open {
                let needs_start = Some(self.runtime.orch_snapshot()).as_ref().is_some_and(|s| matches!(s.pico4_service.phase, ManagedServicePhase::Stopped | ManagedServicePhase::Failed));
                if needs_start {
                    if self.sim_vr_ui.pico4_relay_mode {
                        let relay = self
                            .sim_vr_ui
                            .pico4_relay_input
                            .as_ref()
                            .map(|w| w.text().trim().to_string())
                            .unwrap_or_default();
                        if !relay.starts_with("https://") {
                            self.notice = self
                                .tr(
                                    "公网隧道 / FRP 模式必须填写 https:// 开头的地址",
                                    "Public relay / FRP mode requires an https:// URL",
                                )
                                .into();
                            self.notice_error = true;
                        } else {
                            self.runtime.dispatch_orch(
                                UnifiedOrchIntent::StartManagedPico4Server {
                                    lan_ip: None,
                                    port: 8012,
                                    public_relay_url: Some(relay),
                                },
                            );
                        }
                    } else {
                        let lan_ip = self.runtime.orch_snapshot().pico4_selected_lan_ip.clone();
                        self.runtime.dispatch_orch(
                            UnifiedOrchIntent::StartManagedPico4Server {
                                lan_ip,
                                port: 8012,
                                public_relay_url: None,
                            },
                        );
                    }
                }
            }
            self.root.redraw(cx);
            return true;
        }
        let relay_submitted = clicked(&self.sim_vr_ui.btn_pico4_relay_apply)
            || self
                .sim_vr_ui
                .pico4_relay_input
                .as_ref()
                .is_some_and(|w| w.as_text_input().returned(actions).is_some());
        if relay_submitted {
            let relay = self
                .sim_vr_ui
                .pico4_relay_input
                .as_ref()
                .map(|w| w.text().trim().to_string())
                .unwrap_or_default();
            if !relay.starts_with("https://") {
                self.notice = self
                    .tr(
                        "公网隧道 / FRP 模式必须填写 https:// 开头的地址",
                        "Public relay / FRP mode requires an https:// URL",
                    )
                    .into();
                self.notice_error = true;
            } else {
                self.sim_vr_ui.pico4_panel_open = true;
                self.sim_vr_ui.pico4_relay_mode = true;
                self.runtime
                    .dispatch_orch(UnifiedOrchIntent::StartManagedPico4Server {
                        lan_ip: None,
                        port: 8012,
                        public_relay_url: Some(relay),
                    });
                self.notice_error = false;
            }
            self.root.redraw(cx);
            return true;
        }
        if let Some(pick) = &self.sim_vr_ui.pico4_mode_pick {
            if let Some(idx) = pick.as_drop_down().selected(actions) {
                self.sim_vr_ui.pico4_relay_mode = idx == 1;
                if let Some(lan_row) = &self.sim_vr_ui.pico4_lan_row {
                    lan_row.set_visible(cx, !self.sim_vr_ui.pico4_relay_mode);
                }
                if let Some(relay_row) = &self.sim_vr_ui.pico4_relay_row {
                    relay_row.set_visible(cx, self.sim_vr_ui.pico4_relay_mode);
                }
                if let Some(preview) = &self.sim_vr_ui.pico4_relay_url_preview {
                    let typed = self
                        .sim_vr_ui
                        .pico4_relay_input
                        .as_ref()
                        .map(|w| w.text().trim().to_string())
                        .unwrap_or_default();
                    let snap_local = self.runtime.orch_snapshot();
                    let applied = snap_local
                        .pico4_relay_url
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("");
                    let shown = if !typed.is_empty() { typed } else { applied.to_string() };
                    let visible = self.sim_vr_ui.pico4_relay_mode && !shown.is_empty();
                    preview.set_visible(cx, visible);
                    if visible {
                        preview.set_text(
                            cx,
                            &format!("{}: {shown}", self.tr("当前地址", "Current URL")),
                        );
                    }
                }
                if self.sim_vr_ui.pico4_relay_mode {
                    let relay = self
                        .sim_vr_ui
                        .pico4_relay_input
                        .as_ref()
                        .map(|w| w.text().trim().to_string())
                        .unwrap_or_default();
                    if relay.starts_with("https://") {
                        self.runtime.dispatch_orch(
                            UnifiedOrchIntent::StartManagedPico4Server {
                                lan_ip: None,
                                port: 8012,
                                public_relay_url: Some(relay),
                            },
                        );
                    }
                } else {
                    let snap_now = self.runtime.orch_snapshot();
                    if matches!(
                        snap_now.pico4_service.phase,
                        ManagedServicePhase::Starting | ManagedServicePhase::Running
                    ) {
                        let is_valid_lan = |ip: &str| {
                            snap_now.pico4_lan_candidates.iter().any(|c| c.ip == ip)
                                || ip.parse::<std::net::Ipv4Addr>().is_ok()
                        };
                        let lan_ip = snap_now
                            .pico4_selected_lan_ip
                            .clone()
                            .filter(|ip| is_valid_lan(ip))
                            .or_else(|| snap_now.pico4_lan_candidates.first().map(|c| c.ip.clone()))
                            .or_else(|| {
                                self.sim_vr_ui
                                    .pico4_lan_ips
                                    .iter()
                                    .find(|ip| is_valid_lan(ip))
                                    .cloned()
                            });
                        self.runtime.dispatch_orch(
                            UnifiedOrchIntent::StartManagedPico4Server {
                                lan_ip,
                                port: 8012,
                                public_relay_url: None,
                            },
                        );
                    }
                }
                self.root.redraw(cx);
                return true;
            }
        }
        if let Some(pick) = &self.sim_vr_ui.pico4_lan_pick {
            if let Some(idx) = pick.as_drop_down().selected(actions) {
                if !self.sim_vr_ui.pico4_relay_mode {
                    if let Some(ip) = self.sim_vr_ui.pico4_lan_ips.get(idx).cloned() {
                        self.runtime.dispatch_orch(
                            UnifiedOrchIntent::StartManagedPico4Server {
                                lan_ip: Some(ip),
                                port: 8012,
                                public_relay_url: None,
                            },
                        );
                        return true;
                    }
                }
            }
        }
        if clicked(&self.sim_vr_ui.btn_pico4_copy_short_url) {
            if let Some(short_url) = self.runtime.orch_snapshot().pico4_pairing_url.clone() {
                cx.copy_to_clipboard(&short_url);
                self.notice = self
                    .tr("已复制短地址（不含令牌）", "Copied token-free short URL")
                    .into();
                self.notice_error = false;
            }
            return true;
        }
        if clicked(&self.sim_vr_ui.pico4_qr_toggle) {
            self.sim_vr_ui.pico4_qr_open = !self.sim_vr_ui.pico4_qr_open;
            if let Some(body) = &self.sim_vr_ui.pico4_qr_body {
                body.set_visible(cx, self.sim_vr_ui.pico4_qr_open);
            }
            if let Some(t) = &self.sim_vr_ui.pico4_qr_toggle {
                t.set_text(
                    cx,
                    &format!(
                        "{} {}",
                        if self.sim_vr_ui.pico4_qr_open { "▾" } else { "▸" },
                        self.tr(
                            "二维码扫码 / 调试用含令牌长链接（可选）",
                            "QR Code / Debug Token URL (Optional)",
                        )
                    ),
                );
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_help_pico4_pair) {
            self.open_help_topic(cx, crate::help_cards::HelpTopic::Pico4Pair);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_help_gate_10cm) {
            self.open_help_topic(cx, crate::help_cards::HelpTopic::Gate10Cm);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_help_record_lifecycle) {
            self.open_help_topic(cx, crate::help_cards::HelpTopic::RecordLifecycle);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_help_qa_seal) {
            self.open_help_topic(cx, crate::help_cards::HelpTopic::QaSealRelease);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_help_c3_signoff) {
            self.open_help_topic(cx, crate::help_cards::HelpTopic::C3SignOff);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_pico4_copy_url) {
            if let Some(full_url) = self.runtime.orch_snapshot().pico4_paired_full_url.clone()
            {
                cx.copy_to_clipboard(&full_url);
                self.notice = self
                    .tr("已复制含令牌链接", "Copied paired URL with token")
                    .into();
                self.notice_error = false;
            }
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_pico4_rotate_pin) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::RotatePico4PairingPin);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_pico4_stop) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::StopManagedPico4Server);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_mode_nexus_act) {
            self.sim_vr_ui.train_mode = TrainExecutionMode::LocalNexusAct;
            self.sim_vr_ui.train_remote_mode = false;
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_mode_local_gpu) {
            self.sim_vr_ui.train_mode = TrainExecutionMode::LocalSealedLoop;
            self.sim_vr_ui.train_remote_mode = false;
            if !self.sim_vr_ui.local_probe_requested {
                self.sim_vr_ui.local_probe_requested = true;
                self.runtime.dispatch_closed_loop(
                    ClosedLoopIntent::ProbeLocalTrainingEnvironment,
                );
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_mode_remote_cluster) {
            self.sim_vr_ui.train_mode = TrainExecutionMode::RemoteSshCluster;
            self.sim_vr_ui.train_remote_mode = true;
            self.root.redraw(cx);
            return true;
        }
        if let Some(idx) = self
            .sim_vr_ui
            .capture_engine_pick
            .as_ref()
            .and_then(|w| w.as_drop_down().selected(actions))
        {
            let next = ExecutionEngineKind::from_index(idx);
            self.runtime.dispatch_orch(UnifiedOrchIntent::SelectEngine(next));
            self.root.redraw(cx);
            return true;
        }
        if let Some(idx) = self
            .sim_vr_ui
            .capture_source_pick
            .as_ref()
            .and_then(|w| w.as_drop_down().selected(actions))
        {
            let next = TeleopInputSource::from_index(idx);
            self.runtime.dispatch_orch(UnifiedOrchIntent::SelectVrSource(next));
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.capture_serial_check_btn) {
            let cfg = SerialLeaderConfig {
                leader_port: self
                    .sim_vr_ui
                    .capture_serial_leader_input
                    .as_ref()
                    .map(|w| w.text())
                    .unwrap_or_default(),
                calibration_dir: self
                    .sim_vr_ui
                    .capture_serial_calib_input
                    .as_ref()
                    .map(|w| w.text())
                    .unwrap_or_default(),
                baud_rate: default_leader_baud_rate(),
            };
            self.runtime
                .dispatch_orch(UnifiedOrchIntent::SetSerialLeaderConfig(cfg.clone()));
            match validate_serial_leader_config(&cfg) {
                Ok(()) => {
                    self.notice = format!("READY · 主臂串口 {} 就绪", cfg.leader_port.trim());
                    self.notice_error = false;
                }
                Err(err) => {
                    self.notice = err;
                    self.notice_error = true;
                }
            }
            return true;
        }
        // Nexus Capture card buttons
        if clicked(&self.sim_vr_ui.btn_nexus_cap_start) {
            let mut settings = backend
                .nexus()
                .map(|n| n.settings.clone())
                .unwrap_or_else(NexusSettings::default);
            if let Some(w) = &self.sim_vr_ui.nexus_cap_leader_input {
                settings.leader_port = w.text().trim().to_string();
            }
            if let Some(w) = &self.sim_vr_ui.nexus_cap_calib_input {
                settings.calibration_dir = w.text().trim().to_string();
            }
            if let Some(w) = &self.sim_vr_ui.nexus_cap_python_input {
                settings.python = w.text().trim().to_string();
            }
            if let Some(w) = &self.sim_vr_ui.nexus_cap_output_root_input {
                let out_dir = w.text().trim().to_string();
                if !out_dir.is_empty() {
                    settings.output_root = out_dir;
                }
            }
            if let Some(w) = &self.sim_vr_ui.nexus_cap_ep_input {
                let ep = w.text().trim().to_string();
                settings.remote_endpoint = (!ep.is_empty()).then_some(ep);
            }
            if let Some(chk) = &self.sim_vr_ui.nexus_cap_synth_chk {
                settings.synthetic = chk.as_check_box().active(cx);
            } else if self.runtime.orch_snapshot().vr_source == TeleopInputSource::SyntheticLeader {
                settings.synthetic = true;
            }
            self.pending_nexus_intents
                .push(NexusIntent::Configure(settings));
            self.pending_nexus_intents.push(NexusIntent::StartCapture);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_cap_stop) {
            self.pending_nexus_intents.push(NexusIntent::Stop);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_cap_reset) {
            self.pending_nexus_intents.push(NexusIntent::Reset);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_cap_pause) {
            let is_paused = backend
                .nexus()
                .is_some_and(|n| n.snapshot.phase == "paused");
            self.pending_nexus_intents.push(if is_paused {
                NexusIntent::Resume
            } else {
                NexusIntent::Pause
            });
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_cap_step) {
            self.pending_nexus_intents.push(NexusIntent::Step);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_cap_record) {
            self.pending_nexus_intents.push(NexusIntent::Record);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_cap_finish) {
            self.pending_nexus_intents.push(NexusIntent::Finish);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_cap_save) {
            self.pending_nexus_intents.push(NexusIntent::Save);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_cap_discard) {
            self.pending_nexus_intents.push(NexusIntent::Discard);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_cap_open_ds) {
            dorobot_studio_core::real_teleop::request_open_data_workspace();
            self.pending_nexus_intents
                .push(NexusIntent::OpenSavedDataset);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_cap_to_train) {
            let captured_ds = backend
                .nexus()
                .and_then(|n| n.snapshot.dataset.as_ref())
                .map(|p| p.display().to_string());
            if let Some(ds_path) = captured_ds {
                let mut settings = backend
                    .nexus()
                    .map(|n| n.settings.clone())
                    .unwrap_or_else(NexusSettings::default);
                settings.dataset = ds_path.clone();
                self.pending_nexus_intents
                    .push(NexusIntent::Configure(settings));
                self.sim_vr_ui.train_mode = TrainExecutionMode::LocalNexusAct;
                self.sim_vr_ui.train_remote_mode = false;
                if let Some(s) = backend.robotics().cloned() {
                    self.switch(cx, &s, Section::Train);
                }
                if let Some(inp) = &self.sim_vr_ui.nexus_train_dataset_input {
                    inp.set_text(cx, &ds_path);
                }
            } else {
                self.pending_nexus_intents.push(NexusIntent::UseOpenDataset);
                self.sim_vr_ui.pending_use_open_ds_fill = true;
                self.sim_vr_ui.train_mode = TrainExecutionMode::LocalNexusAct;
                self.sim_vr_ui.train_remote_mode = false;
                if let Some(s) = backend.robotics().cloned() {
                    self.switch(cx, &s, Section::Train);
                }
            }
            return true;
        }
        // Nexus Local ACT Train card buttons
        if clicked(&self.sim_vr_ui.btn_nexus_use_open_ds) {
            self.pending_nexus_intents.push(NexusIntent::UseOpenDataset);
            self.sim_vr_ui.pending_use_open_ds_fill = true;
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_use_raw_dir) {
            if let Some(s) = backend.robotics() {
                if let Some(tref) = self.selected(Kind::Task) {
                    if let Some(task) = s.resources.tasks.get(&tref.key()) {
                        let raw_opt = task
                            .configuration
                            .get("dorobot_task_spec")
                            .and_then(|sp| sp.get("raw_dataset_roots"))
                            .and_then(Value::as_array)
                            .and_then(|a| a.last())
                            .and_then(Value::as_str);
                        if let Some(raw_dir) = raw_opt {
                            if let Some(inp) = &self.sim_vr_ui.nexus_train_dataset_input {
                                inp.set_text(cx, raw_dir);
                            }
                        } else {
                            self.notice = self
                                .tr("当前任务尚无采集目录", "No raw dataset directory on active task")
                                .into();
                            self.notice_error = true;
                        }
                    }
                }
            }
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_train_start) {
            let mut settings = backend
                .nexus()
                .map(|n| n.settings.clone())
                .unwrap_or_else(NexusSettings::default);
            if let Some(inp) = &self.sim_vr_ui.nexus_train_dataset_input {
                settings.dataset = inp.text().trim().to_string();
            }
            if let Some(inp) = &self.sim_vr_ui.nexus_train_steps_input {
                let txt = inp.text().trim().to_string();
                if !txt.is_empty() {
                    settings.train_steps = txt;
                }
            }
            self.pending_nexus_intents
                .push(NexusIntent::Configure(settings));
            self.pending_nexus_intents.push(NexusIntent::Train);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_train_stop) {
            self.pending_nexus_intents.push(NexusIntent::Stop);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_train_to_rollout) {
            let ckpt = self
                .sim_vr_ui
                .nexus_train_completed_ckpt
                .clone()
                .or_else(|| {
                    backend.nexus().and_then(|n| {
                        n.snapshot
                            .checkpoint
                            .as_ref()
                            .filter(|_| n.kind == Some(NexusKind::Train))
                            .map(|p| p.display().to_string())
                            .or_else(|| {
                                (!n.settings.checkpoint.trim().is_empty())
                                    .then(|| n.settings.checkpoint.clone())
                            })
                    })
                })
                .unwrap_or_default();
            self.exec_target_index = 3;
            if let Some(s) = backend.robotics().cloned() {
                self.switch(cx, &s, Section::Models);
            }
            if let Some(inp) = &self.sim_vr_ui.nexus_rollout_ckpt_input {
                inp.set_text(cx, &ckpt);
            }
            return true;
        }
        // Nexus Rollout card buttons
        if clicked(&self.sim_vr_ui.btn_nexus_rollout_start) {
            let mut settings = backend
                .nexus()
                .map(|n| n.settings.clone())
                .unwrap_or_else(NexusSettings::default);
            if let Some(inp) = &self.sim_vr_ui.nexus_rollout_ckpt_input {
                settings.checkpoint = inp.text().trim().to_string();
            }
            if let Some(inp) = &self.sim_vr_ui.nexus_rollout_steps_input {
                let txt = inp.text().trim().to_string();
                if !txt.is_empty() {
                    settings.rollout_steps = txt;
                }
            }
            self.nexus_rollout_replaying = false;
            self.nexus_rollout_video = None;
            self.nexus_rollout_playback_start = None;
            self.nexus_rollout_playback_frame = 0;
            self.nexus_rollout_video_err = None;
            self.pending_nexus_intents
                .push(NexusIntent::Configure(settings));
            self.pending_nexus_intents.push(NexusIntent::Run);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_rollout_stop) {
            self.pending_nexus_intents.push(NexusIntent::Stop);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_nexus_rollout_replay) {
            if self.nexus_rollout_replaying || self.nexus_rollout_video.is_some() {
                self.nexus_rollout_replaying = false;
                self.nexus_rollout_video = None;
                self.nexus_rollout_playback_start = None;
                self.nexus_rollout_playback_frame = 0;
                self.nexus_rollout_video_err = None;
            } else if let Some(snapshot) = backend.nexus().map(|s| &s.snapshot) {
                if let Some(path) = &snapshot.video {
                    let stage = self.root.widget(cx, ids!(nexus_stage_view));
                    let player = dorobot_studio_core::widgets::video_player::VideoPlayerWidgetRefExt::video_player(&stage, cx, ids!(camera));
                    player.set_frame_info(cx, 0, snapshot.frames);
                    match player.load_video(cx, &path.to_string_lossy()) {
                        Ok(()) => {
                            self.nexus_rollout_replaying = true;
                            self.nexus_rollout_video = Some(path.clone());
                            self.nexus_rollout_playback_start = Some(std::time::Instant::now());
                            self.nexus_rollout_playback_frame = 0;
                            self.nexus_rollout_video_err = None;
                        }
                        Err(err) => {
                            self.nexus_rollout_replaying = false;
                            self.nexus_rollout_video = None;
                            self.nexus_rollout_playback_start = None;
                            self.nexus_rollout_video_err = Some(err);
                        }
                    }
                }
            }
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_submit_local) {
            if let Some(release) = self.runtime.closed_loop_snapshot().releases.last().cloned()
            {
                let epochs = self
                    .sim_vr_ui
                    .cl_epochs_input
                    .as_ref()
                    .and_then(|w| w.text().trim().parse::<u32>().ok())
                    .unwrap_or(10)
                    .max(1);
                let ts_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                let slug: String = release
                    .release_id
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                            c
                        } else {
                            '-'
                        }
                    })
                    .take(80)
                    .collect();
                let slug = slug.trim_matches('.');
                let slug = if slug.is_empty() { "release" } else { slug };
                let job_id = format!("train-{slug}-{ts_ms}");
                let data_root = backend
                    .robotics()
                    .map(|s| s.data_root.clone())
                    .filter(|p| p.is_absolute());
                self.runtime.dispatch_closed_loop(
                    ClosedLoopIntent::SubmitManagedLocalTraining {
                        job_id,
                        expected_root: release.dataset_root.clone(),
                        manifest: release,
                        policy_arch: "act".into(),
                        epochs,
                        data_root,
                    },
                );
                self.notice = self
                    .tr(
                        "已启动本机 GPU 训练任务",
                        "Started managed local GPU training job",
                    )
                    .into();
                self.notice_error = false;
            }
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_rec_primary) {
            let (state, need_cal) = { let s = self.runtime.orch_snapshot(); (s.guided_state, s.xr_headset_connected && !s.vr_pose.calibrated) };
            let gesture = if need_cal {
                SimVrGesture::CalibrateXr
            } else {
                match state {
                    dorobot_studio_core::guided_session::GuidedState::Recording => {
                        SimVrGesture::StopEpisode
                    }
                    dorobot_studio_core::guided_session::GuidedState::ReviewReady => {
                        SimVrGesture::KeepAndSave
                    }
                    _ => SimVrGesture::StartEpisode,
                }
            };
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(
                gesture,
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_rec_mark_inline) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(
                SimVrGesture::MarkStep,
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_rec_discard_inline) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(
                SimVrGesture::DiscardEpisode,
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_fill_ckpt_sha) {
            let _cl_snap = self.runtime.closed_loop_snapshot();
        if let Some(cl) = Some(&_cl_snap) {
                if let TrainingJobPhase::Succeeded {
                    checkpoint_sha256,
                    dataset_release_sha256,
                    provenance,
                    ..
                } = &cl.remote_training.phase
                {
                    if is_valid_sha256_hex(checkpoint_sha256) {
                        let Some(matched_rel) = cl
                            .releases
                            .iter()
                            .find(|r| r.bundle_sha256 == *dataset_release_sha256)
                        else {
                            self.notice = format!(
                                "Cannot validate Sim/5090 gate: release SHA {} not found in loaded releases",
                                &dataset_release_sha256[..dataset_release_sha256.len().min(12)]
                            );
                            self.notice_error = true;
                            return true;
                        };
                        let profile_id = matched_rel.profile_id.clone();
                        self.runtime.dispatch_closed_loop(ClosedLoopIntent::RegisterTierPin {
                            pin: TierWeightPin {
                                tier: ComputeTier::Edge5090,
                                target_soc: ComputeTier::Edge5090.target_soc().into(),
                                profile_id,
                                release_sha256: dataset_release_sha256.clone(),
                                weights_sha256: checkpoint_sha256.clone(),
                                artifact_kind: "checkpoint_sim_only".into(),
                                artifact_sha256: String::new(),
                                provenance: *provenance,
                                sim_to_real_signed_off: false,
                            },
                        });
                        self.runtime.dispatch_closed_loop(ClosedLoopIntent::ValidateTierDeploy {
                            tier: ComputeTier::Edge5090,
                            target_env: EnvironmentMode::Sim,
                        });
                        let _cl_after = self.runtime.closed_loop_snapshot();
        if let Some(cl_after) = Some(&_cl_after) {
                            if let Some(err) = cl_after.last_error.as_deref() {
                                self.notice = err.to_string();
                                self.notice_error = true;
                            } else if let Some(ok_msg) = cl_after.last_deploy_check.as_deref() {
                                self.notice = format_deploy_gate_banner(ok_msg, self.en);
                                self.notice_error = false;
                            } else {
                                self.notice = self
                                    .tr(
                                        "已登记 5090 仿真 Pin 并校验 Sim 部署门禁（未写入实机 .om 工件 SHA）",
                                        "Registered 5090 Sim pin and validated Sim gate (REAL .om SHA untouched)",
                                    )
                                    .into();
                                self.notice_error = false;
                            }
                        }
                    }
                }
            }
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_start_loopback) {
            let output_root = backend
                .robotics()
                .map(|s| s.data_root.clone())
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| std::env::temp_dir().join("dorobot-sim-vr"));
            let (task_title, steps, target_episodes, gate) = if let Some(s) = backend.robotics() {
                if self.selected(Kind::Task).is_none() {
                    if let Some(first_valid) = s.resources.tasks.values().find(|t| {
                        s.resources
                            .scenes
                            .get(&t.scene.key())
                            .is_some_and(|sc| s.resources.devices.contains_key(&sc.principal_device.key()))
                    }) {
                        self.select(Kind::Task, first_valid.meta.reference.clone(), s);
                    }
                }
                self.active_task_capture_params(s)
            } else {
                (
                    String::new(),
                    Vec::new(),
                    0,
                    Err(self
                        .tr(
                            "请先选择场景并保存任务版本后再进入采集",
                            "Select a scene and save the task before entering capture",
                        )
                        .into()),
                )
            };
            if let Err(err) = gate {
                self.notice = err;
                self.notice_error = true;
                return true;
            }
            self.runtime.dispatch_orch(UnifiedOrchIntent::StartSimLoopback {
                output_root,
                task_title,
                steps,
                target_episodes,
            });
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_disconnect) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::Disconnect);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cycle_engine) {
            let next = match Some(self.runtime.orch_snapshot().engine) {
                Some(ExecutionEngineKind::ArpZenohSim) => ExecutionEngineKind::SimProtocolDsim,
                Some(ExecutionEngineKind::SimProtocolDsim) => ExecutionEngineKind::NativeWorkbench,
                Some(ExecutionEngineKind::NativeWorkbench) => ExecutionEngineKind::NexusSim,
                _ => ExecutionEngineKind::ArpZenohSim,
            };
            self.runtime.dispatch_orch(UnifiedOrchIntent::SelectEngine(next));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cycle_vr_source) {
            let next = match Some(self.runtime.orch_snapshot().vr_source) {
                Some(VrInputSource::PageSimulator) => VrInputSource::LiveTelevuer,
                Some(VrInputSource::LiveTelevuer) => VrInputSource::SerialLeaderArm,
                Some(VrInputSource::SerialLeaderArm) => VrInputSource::SyntheticLeader,
                _ => VrInputSource::PageSimulator,
            };
            self.runtime.dispatch_orch(UnifiedOrchIntent::SelectVrSource(next));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cycle_profile) {
            const CYCLE: &[(&str, &str)] = &[
                ("unitree_g1_23dof_dex1", "g1-sim-01"),
                ("rebot_b601_rs", "b601-sim-01"),
                ("dora_max", "dora-max-sim-01"),
                ("agibot_a3_vlm_nav", "a3-sim-01"),
            ];
            let _cur_orch = self.runtime.orch_snapshot();
            let current = _cur_orch.profile_id.as_str();
            let idx = CYCLE
                .iter()
                .position(|(p, _)| *p == current)
                .map(|i| (i + 1) % CYCLE.len())
                .unwrap_or(0);
            let (profile_id, device_id) = CYCLE[idx];
            self.runtime.dispatch_orch(UnifiedOrchIntent::SelectProfile {
                profile_id: profile_id.into(),
                device_id: device_id.into(),
            });
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_calibrate_xr) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(
                SimVrGesture::CalibrateXr,
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_toggle_grip) {
            let mut pose = self.sim_vr_ui.local_pose.clone();
            pose.left_grip_held = !pose.left_grip_held;
            self.sim_vr_ui.local_pose = pose.clone();
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrUpdatePose(pose));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_move_fwd) {
            let mut pose = self.sim_vr_ui.local_pose.clone();
            pose.left_xyz[0] = (pose.left_xyz[0] + 0.05).min(1.5);
            self.sim_vr_ui.local_pose = pose.clone();
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrUpdatePose(pose));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_move_back) {
            let mut pose = self.sim_vr_ui.local_pose.clone();
            pose.left_xyz[0] = (pose.left_xyz[0] - 0.05).max(-1.0);
            self.sim_vr_ui.local_pose = pose.clone();
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrUpdatePose(pose));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_pinch) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(
                SimVrGesture::Pinch,
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_open_palm) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(
                SimVrGesture::OpenPalm,
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_tracking_lost) {
            self.runtime.dispatch_orch(
                UnifiedOrchIntent::SimVrSetTrackingState(TrackingState::Lost),
            );
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_tracking_ok) {
            self.runtime.dispatch_orch(
                UnifiedOrchIntent::SimVrSetTrackingState(TrackingState::Ok),
            );
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_open_web_vr) {
            let _web_vr_url = self.runtime.orch_snapshot().web_vr_url;
            if let Some(url) = _web_vr_url.as_deref() {
                if is_valid_loopback_http_url(url) {
                    open_loopback_browser(url);
                    self.notice = format!("Web VR: {url}");
                    self.notice_error = false;
                } else {
                    self.notice = self
                        .tr("拒绝打开非本地回环 URL", "Refused non-loopback Web VR URL")
                        .into();
                    self.notice_error = true;
                }
            }
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_rec_start) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(
                SimVrGesture::StartEpisode,
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_home) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::HomeRobot);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_rec_mark) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(
                SimVrGesture::MarkStep,
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_rec_stop) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(
                SimVrGesture::StopEpisode,
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_rec_save) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(
                SimVrGesture::KeepAndSave,
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_rec_discard) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(
                SimVrGesture::DiscardEpisode,
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_next_episode) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::NextEpisode);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_estop) {
            let snap = backend.robotics().cloned();
            self.trigger_plugin_estop(cx, backend, snap.as_ref());
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_rearm) {
            self.request_host_rearm(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_build_release) {
            if let Some(s) = backend.robotics() {
                if let Some(task) = self
                    .selected(Kind::Task)
                    .and_then(|r| s.resources.tasks.get(&r.key()))
                {
                    let eff = self.effective_task_state(s, task);
                    if let Err(err) = crate::task_lifecycle::can_build_release(eff) {
                        self.notice = err;
                        self.notice_error = true;
                        return true;
                    }
                }
            }
            let root = self
                .sim_vr_ui
                .last_dataset_root
                .clone()
                .or_else(|| self.runtime.orch_snapshot().last_saved_dataset_root.clone());
            if let Some(dataset_root) = root {
                let fallback_profile = self.runtime.orch_snapshot().profile_id;
                let profile_id = read_dataset_robot_type(&dataset_root)
                    .unwrap_or(fallback_profile);
                let Some(robot) = RobotProfileId::from_profile_id(&profile_id) else {
                    self.notice = format!("Unsupported robot profile_id for release: {profile_id}");
                    self.notice_error = true;
                    return true;
                };
                let qa = match RecordingReleaseAdapter::compute_dataset_qa(&dataset_root, &profile_id) {
                    Ok(metrics) => metrics,
                    Err(err) => {
                        self.notice = format!("QA inspection failed: {err}");
                        self.notice_error = true;
                        return true;
                    }
                };
                let ts_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                self.runtime.dispatch_closed_loop(ClosedLoopIntent::BuildRelease {
                    dataset_root,
                    release_id: format!("sim-vr-rel-{}-{ts_ms}", qa.total_frames),
                    robot,
                    profile_id,
                    provenance: EnvironmentMode::Sim,
                    qa,
                });
                self.notice = self
                    .tr("已提交锁定发布版请求", "Submitted QA release request")
                    .into();
                self.notice_error = false;
            }
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_cloud_verify) {
            let raw = self
                .sim_vr_ui
                .cl_cloud_record_input
                .as_ref()
                .map(|w| w.text())
                .unwrap_or_default();
            let record: CloudRecord = match serde_json::from_str(raw.trim()) {
                Ok(r) => r,
                Err(err) => {
                    self.notice = format!("Invalid CloudRecord JSON: {err}");
                    self.notice_error = true;
                    return true;
                }
            };
            let root = self
                .sim_vr_ui
                .last_dataset_root
                .clone()
                .or_else(|| self.runtime.orch_snapshot().last_saved_dataset_root.clone());
            let Some(dataset_root) = root else {
                self.notice = self
                    .tr("尚无本地数据集目录可校验", "No dataset root available to verify")
                    .into();
                self.notice_error = true;
                return true;
            };
            let fallback_profile = self.runtime.orch_snapshot().profile_id;
            let profile_id = read_dataset_robot_type(&dataset_root).unwrap_or(fallback_profile);
            let qa = match RecordingReleaseAdapter::compute_dataset_qa(&dataset_root, &profile_id) {
                Ok(metrics) => metrics,
                Err(err) => {
                    self.notice = format!("QA inspection failed: {err}");
                    self.notice_error = true;
                    return true;
                }
            };
            let ts_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            self.runtime.dispatch_closed_loop(
                ClosedLoopIntent::BuildReleaseFromCloudRecord {
                    dataset_root,
                    release_id: format!("cloud-rel-{}-{ts_ms}", record.record_id),
                    profile_id,
                    provenance: EnvironmentMode::Sim,
                    qa,
                    record,
                },
            );
            self.notice = self
                .tr("已提交 CloudRecord 锁定发布版校验", "Submitted CloudRecord release verification")
                .into();
            self.notice_error = false;
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_connect_dsim) {
            let endpoint = self
                .sim_vr_ui
                .dsim_endpoint_input
                .as_ref()
                .map(|w| w.text())
                .unwrap_or_default();
            if !endpoint.trim().is_empty() {
                self.last_dsim_endpoint = endpoint.trim().to_string();
            }
            let robot_id = self.runtime.orch_snapshot().device_id;
            let (arp_ws_url, arp_token, zenoh_endpoint) = backend
                .robotics()
                .map(|s| self.resolved_real_endpoints(s))
                .unwrap_or((None, None, None));
            self.runtime.dispatch_orch(UnifiedOrchIntent::ConnectExternal {
                dsim_endpoint: Some(endpoint),
                arp_ws_url,
                arp_token,
                zenoh_endpoint,
                robot_id,
            });
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_dsim_step) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::SendDsimControl(
                "step".into(),
            ));
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_run_unified_seq)
            || clicked(&self.sim_vr_ui.btn_seq_home_and_rerun)
        {
            let home_first = clicked(&self.sim_vr_ui.btn_seq_home_and_rerun);
            let dirty = self.assembly_has_dirty_drafts();
            if !dirty.is_empty() {
                let nums = dirty.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(", ");
                self.notice = if self.en {
                    format!("Step {nums} draft arguments not applied. Apply before running.")
                } else {
                    format!("步骤 {nums} 参数草稿未应用，请先应用参数再执行。")
                };
                self.notice_error = true;
                return true;
            }
            let draft_steps: Vec<OrchestrationStep> = self.parse("steps").unwrap_or_default();
            let timeout_sim_s = self
                .input("sequence_timeout")
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v > 0.0 && *v <= 3600.0)
                .unwrap_or(30.0);
            let steps = if draft_steps.is_empty() {
                default_demo_sequence()
            } else {
                draft_steps
                    .into_iter()
                    .map(|step| {
                        let action_kind = if step.simulation_stub {
                            "navigation_stub"
                        } else if step.skill.id.contains("home") {
                            "home"
                        } else {
                            "skill_invoke"
                        };
                        UnifiedSequenceStep {
                            skill_id: step.skill.key(),
                            label: step.skill.id,
                            action_kind: action_kind.into(),
                            simulation_stub: step.simulation_stub,
                            arguments: step.arguments,
                        }
                    })
                    .collect()
            };
            let orch = self.runtime.orch_snapshot();
            let cl = self.runtime.closed_loop_snapshot();
            let empty_snap = RoboticsSnapshot::default();
            let snap_ref = backend.robotics().unwrap_or(&empty_snap);
            if let Err(err) = crate::unified_orchestration::validate_assembly_preflight(
                &orch,
                &cl,
                snap_ref,
                &steps,
                EnvironmentMode::Sim,
                ComputeTier::Edge5090,
            ) {
                self.notice = err;
                self.notice_error = true;
                return true;
            }
            let name = {
                let id = self.input("id");
                if id.trim().is_empty() {
                    "assembly-unified-seq".into()
                } else {
                    id.trim().to_string()
                }
            };
            if home_first {
                self.runtime.dispatch_orch(UnifiedOrchIntent::HomeRobot);
            }
            self.runtime.dispatch_orch(UnifiedOrchIntent::RunSkillSequence {
                name,
                steps,
                timeout_sim_s,
            });
            self.notice = self
                .tr(
                    "已按统一架构提交技能序列执行",
                    "Submitted skill sequence on unified architecture",
                )
                .into();
            self.notice_error = false;
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_seq_goto_data) {
            self.navigate(Lab::Training, Section::Data, self.selections.clone(), None, None);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cancel_unified_seq) {
            self.runtime.dispatch_orch(UnifiedOrchIntent::CancelSkillSequence);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_submit) {
            if let Some(release) = self.runtime.closed_loop_snapshot().releases.last().cloned()
            {
                let host_url = self
                    .sim_vr_ui
                    .cl_url_input
                    .as_ref()
                    .map(|w| w.text())
                    .unwrap_or_default();
                let policy_arch = self
                    .sim_vr_ui
                    .cl_arch_input
                    .as_ref()
                    .map(|w| w.text())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "act".into());
                let epochs = self
                    .sim_vr_ui
                    .cl_epochs_input
                    .as_ref()
                    .and_then(|w| w.text().trim().parse::<u32>().ok())
                    .unwrap_or(10)
                    .max(1);
                let bearer_token = self
                    .sim_vr_ui
                    .cl_token_input
                    .as_ref()
                    .map(|w| w.text().trim().to_string())
                    .filter(|s| !s.is_empty());
                let pinned_tls_cert_sha256 = None;
                let ts_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                let slug: String = release
                    .release_id
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                            c
                        } else {
                            '-'
                        }
                    })
                    .take(80)
                    .collect();
                let slug = slug.trim_matches('.');
                let slug = if slug.is_empty() { "release" } else { slug };
                let job_id = format!("train-{slug}-{ts_ms}");
                self.runtime.dispatch_closed_loop(
                    ClosedLoopIntent::SubmitVerifiedReleaseTraining {
                        config: TrainingTargetConfig {
                            host_url,
                            transport: TrainingTransport::Http,
                            bearer_token,
                            allow_local_fallback: false,
                            pinned_tls_cert_sha256,
                        },
                        job_id,
                        expected_root: release.dataset_root.clone(),
                        manifest: release,
                        dataset_uri: String::new(),
                        policy_arch,
                        epochs,
                    },
                );
                self.notice = self
                    .tr(
                        "已提交至远端训练队列",
                        "Submitted verified release to remote training",
                    )
                    .into();
                self.notice_error = false;
            }
            let _ = cx;
            return true;
        }
        if clicked(&self.sim_vr_ui.cl_node_manage_toggle) {
            self.sim_vr_ui.cl_node_manage_open = !self.sim_vr_ui.cl_node_manage_open;
            if let Some(body) = &self.sim_vr_ui.cl_node_manage_body {
                body.set_visible(cx, self.sim_vr_ui.cl_node_manage_open);
            }
            if let Some(t) = &self.sim_vr_ui.cl_node_manage_toggle {
                style::set_disclosure_open(
                    cx,
                    t,
                    self.sim_vr_ui.cl_node_manage_open,
                    self.tr("⚙ 管理 SSH 算力节点", "⚙ Manage SSH Compute Nodes"),
                );
            }
            if !self.sim_vr_ui.cl_nodes_loaded {
                if let Some(data_root) = backend.robotics().map(|s| s.data_root.clone()).filter(|p| p.is_absolute()) {
                    self.runtime.dispatch_closed_loop(ClosedLoopIntent::LoadComputeNodes { data_root });
                    self.sim_vr_ui.cl_nodes_loaded = true;
                }
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.cl_c3_toggle) {
            self.sim_vr_ui.cl_c3_open = !self.sim_vr_ui.cl_c3_open;
            if let Some(body) = &self.sim_vr_ui.cl_c3_body {
                body.set_visible(cx, self.sim_vr_ui.cl_c3_open);
            }
            if let Some(t) = &self.sim_vr_ui.cl_c3_toggle {
                style::set_disclosure_open(
                    cx,
                    t,
                    self.sim_vr_ui.cl_c3_open,
                    self.tr("算力层 Pin 与 C3 签核", "Tier Pins & C3 Sign-off"),
                );
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_node_save)
            || clicked(&self.sim_vr_ui.btn_cl_node_provision)
        {
            let do_provision = clicked(&self.sim_vr_ui.btn_cl_node_provision);
            let node = self.build_compute_node_from_inputs();
            let node_id = node.node_id.clone();
            let data_root = backend
                .robotics()
                .map(|s| s.data_root.clone())
                .filter(|p| p.is_absolute())
                .unwrap_or_else(dorobot_studio_core::runtime::user_data);
            self.runtime.dispatch_closed_loop(ClosedLoopIntent::SaveComputeNode {
                data_root: data_root.clone(),
                node,
            });
            let cl_after = self.runtime.closed_loop_snapshot();
            if let Some(err) = cl_after.last_error {
                self.notice = err;
                self.notice_error = true;
            } else if do_provision {
                self.runtime
                    .dispatch_closed_loop(ClosedLoopIntent::ProvisionComputeNode {
                        data_root,
                        node_id: node_id.clone(),
                    });
                self.sim_vr_ui.provisioning_notice_node = Some(node_id.clone());
                self.notice = if self.en {
                    format!("Provisioning daemon on {node_id} via SSH...")
                } else {
                    format!("正在通过 SSH 在节点 {node_id} 上部署训练守护进程…")
                };
                self.notice_error = false;
            } else {
                self.notice = if self.en {
                    format!("Saved compute node {node_id} (no credentials persisted)")
                } else {
                    format!("已保存算力节点 {node_id}（点击「探测节点」检查守护进程状态）")
                };
                self.notice_error = false;
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_node_probe) {
            let node_id = self.sim_vr_ui.cl_node_id_input.as_ref().map(|w| w.text().trim().to_string()).unwrap_or_default();
            let token = self.sim_vr_ui.cl_token_input.as_ref().map(|w| w.text().trim().to_string()).filter(|s| !s.is_empty());
            let cl = self.runtime.closed_loop_snapshot();
            let force_managed_tunnel = self.runtime.has_detached_remote_job_for_node(&node_id)
                || cl
                    .compute_node_live
                    .as_ref()
                    .is_some_and(|l| l.node_id == node_id && !l.reachable);
            let local_tunnel_url = if force_managed_tunnel {
                None
            } else {
                self.sim_vr_ui
                    .cl_url_input
                    .as_ref()
                    .map(|w| w.text().trim().to_string())
                    .filter(|s| !s.is_empty() && s != "https://192.168.1.50:8443")
            };
            self.runtime.dispatch_closed_loop(ClosedLoopIntent::ProbeComputeNode { node_id, token, local_tunnel_url });
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_node_purge_toggle) {
            self.sim_vr_ui.cl_node_purge_work_history = !self.sim_vr_ui.cl_node_purge_work_history;
            if let Some(btn) = &self.sim_vr_ui.btn_cl_node_purge_toggle {
                let lbl = if self.sim_vr_ui.cl_node_purge_work_history {
                    self.tr("同时清理远端历史", "Purge remote history")
                } else {
                    self.tr("保留远端历史 (默认)", "Keep remote history (default)")
                };
                btn.as_button().set_text(cx, lbl);
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_node_remove) {
            let node_id = self
                .sim_vr_ui
                .cl_node_id_input
                .as_ref()
                .map(|w| w.text().trim().to_string())
                .unwrap_or_default();
            let data_root = backend
                .robotics()
                .map(|s| s.data_root.clone())
                .filter(|p| p.is_absolute())
                .unwrap_or_else(dorobot_studio_core::runtime::user_data);
            let cl = self.runtime.closed_loop_snapshot();
            let has_active_job = cl
                .compute_node_live
                .as_ref()
                .filter(|l| l.node_id == node_id)
                .is_some_and(|l| l.active_job_id.is_some())
                || self.runtime.has_detached_remote_job_for_node(&node_id);
            let purge = self.sim_vr_ui.cl_node_purge_work_history;
            self.sim_vr_ui.pending_decommission =
                Some((data_root, node_id.clone(), has_active_job, purge));
            self.root
                .label(cx, ids!(robotics_confirm_title))
                .set_text(cx, self.tr("确认卸载算力节点", "Confirm Node Decommission"));
            let msg = if self.en {
                let active_note = if has_active_job {
                    " Best-effort cancel will be attempted for this node's active/detached remote job before uninstall."
                } else {
                    ""
                };
                let history_note = if purge {
                    " Remote work history WILL BE PURGED."
                } else {
                    " Remote work history will be retained."
                };
                format!("Uninstall daemon and remove compute node {node_id}?{active_note}{history_note}")
            } else {
                let active_note = if has_active_job {
                    "卸载前将尽力尝试取消该节点上的活动/已分离远端任务。"
                } else {
                    ""
                };
                let history_note = if purge {
                    "同时清理远端工作历史。"
                } else {
                    "保留远端工作历史。"
                };
                format!("确认卸载守护进程并移除算力节点 {node_id}？{active_note}{history_note}")
            };
            self.root
                .label(cx, ids!(robotics_confirm_message))
                .set_text(cx, &msg);
            self.root
                .widget(cx, ids!(robotics_confirm_accept))
                .set_visible(cx, true);
            self.root
                .button(cx, ids!(robotics_confirm_cancel))
                .set_text(cx, self.tr("取消", "Cancel"));
            self.root
                .button(cx, ids!(robotics_confirm_accept))
                .set_text(cx, self.tr("确认卸载", "Confirm Uninstall"));
            self.root.modal(cx, ids!(robotics_confirm)).open(cx);
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_import_ckpt) {
            let cl = self.runtime.closed_loop_snapshot();
            if let (
                Some(job_id),
                TrainingJobPhase::Succeeded {
                    checkpoint_sha256,
                    dataset_release_sha256,
                    provenance,
                    ..
                },
            ) = (cl.remote_training.job_id.clone(), cl.remote_training.phase.clone())
            {
                let data_root = backend
                    .robotics()
                    .map(|s| s.data_root.clone())
                    .filter(|p| p.is_absolute())
                    .unwrap_or_else(dorobot_studio_core::runtime::user_data);
                let models_root = data_root.join("models");
                let model_id = format!("act-{}", &checkpoint_sha256[..checkpoint_sha256.len().min(12)]);
                self.runtime.dispatch_closed_loop(ClosedLoopIntent::ImportCompletedCheckpoint {
                    job_id: job_id.clone(),
                    expected_ckpt_sha: checkpoint_sha256.clone(),
                    expected_release_sha: dataset_release_sha256.clone(),
                    models_root: models_root.clone(),
                    model_id: model_id.clone(),
                });
                let cl_after = self.runtime.closed_loop_snapshot();
                if let Some(err) = cl_after.last_error {
                    self.notice = err;
                    self.notice_error = true;
                } else if let Some(dir) = cl_after.last_imported_checkpoint_dir {
                    if let Some(s) = backend.robotics() {
                        let task_ref = self.selected(Kind::Task);
                        let contract = task_ref
                            .as_ref()
                            .and_then(|r| s.resources.tasks.get(&r.key()))
                            .map(|t| t.contract.clone())
                            .or_else(|| s.resources.scenes.values().next().map(|sc| sc.contract.clone()));
                        if let Some(contract) = contract {
                            let rel_opt = cl_after.releases.iter().find(|r| r.bundle_sha256 == dataset_release_sha256);
                            let curve_spark: Vec<f64> = cl_after
                                .active_telemetry
                                .as_ref()
                                .map(|t| t.loss_curve.iter().map(|p| p.loss).take(32).collect())
                                .unwrap_or_default();
                            let initial_loss = curve_spark.first().copied();
                            let final_loss = curve_spark.last().copied();
                            let min_loss = curve_spark.iter().copied().reduce(f64::min);
                            let prov_json = serde_json::json!({
                                "schema_version": "dorobot.model.registry_entry/v1",
                                "provider": "act",
                                "diagnostic_only": false,
                                "task_ref": task_ref.as_ref().map(ResourceRef::key).unwrap_or_default(),
                                "profile_id": rel_opt.map(|r| r.profile_id.clone()).unwrap_or_else(|| contract.robot_profile.clone()),
                                "environment_provenance": provenance.label(),
                                "dataset_lineage": {
                                    "release_id": rel_opt.map(|r| r.release_id.clone()).unwrap_or_default(),
                                    "dataset_release_sha256": dataset_release_sha256,
                                    "curation_overlay_sha256": "",
                                    "enabled_episodes": 0,
                                    "effective_frames": rel_opt.map(|r| r.qa.total_frames).unwrap_or(0)
                                },
                                "compute_lineage": {
                                    "job_id": job_id,
                                    "node_id": cl_after.selected_compute_node_id.clone().unwrap_or_else(|| "local-gpu".into()),
                                    "node_display": cl_after.remote_training.endpoint.clone(),
                                    "gpu_name": cl_after.compute_node_live.as_ref().and_then(|l| l.gpus.first()).map(|g| g.gpu_name.clone()).unwrap_or_else(|| "CUDA/CPU".into()),
                                    "duration_s": cl_after.active_telemetry.as_ref().map(|t| t.elapsed_s).unwrap_or(0.0)
                                },
                                "metrics": {
                                    "initial_loss": initial_loss,
                                    "final_loss": final_loss,
                                    "min_loss": min_loss,
                                    "loss_sparkline": curve_spark
                                },
                                "checkpoint_sha256": checkpoint_sha256
                            });
                            backend.dispatch(Intent::Robotics(RoboticsIntent::ImportModel(ModelRecord {
                                meta: ResourceMeta {
                                    reference: ResourceRef { id: model_id.clone(), version: 1 },
                                    name: model_id.clone(),
                                    description: "Verified checkpoint imported from training gateway".into(),
                                },
                                contract,
                                path: dir,
                                source_job: Some(job_id),
                                training_step: cl_after.active_telemetry.as_ref().and_then(|t| t.loss_curve.last()).map(|p| p.step),
                                provenance: prov_json,
                            })));
                        }
                    }
                    self.notice = self
                        .tr("权重已通过 SHA-256 复核并入库历史模型库", "Checkpoint SHA-256 verified & imported into Model Registry")
                        .into();
                    self.notice_error = false;
                }
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_register_skill) {
            if let Some(s) = backend.robotics().cloned() {
                let model_ref = self.selected(Kind::Model).or_else(|| {
                    let cl = self.runtime.closed_loop_snapshot();
                    if let TrainingJobPhase::Succeeded { checkpoint_sha256, .. } = &cl.remote_training.phase {
                        let id = format!("act-{}", &checkpoint_sha256[..checkpoint_sha256.len().min(12)]);
                        s.resources
                            .models
                            .values()
                            .find(|m| m.meta.reference.id == id)
                            .map(|m| m.meta.reference.clone())
                    } else {
                        None
                    }
                });
                if let Some(mref) = model_ref {
                    if let Err(err) = self.register_model_as_assembly_skill(
                        backend,
                        &s,
                        &mref,
                        self.selected(Kind::Task),
                    ) {
                        self.notice = err;
                        self.notice_error = true;
                    }
                } else {
                    self.notice = self
                        .tr(
                            "请先点击“拉取校验权重入库”生成固定模型版本",
                            "Pull & verify checkpoint into Model Registry first",
                        )
                        .into();
                    self.notice_error = true;
                }
            }
            self.root.redraw(cx);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_cancel) {
            self.runtime.dispatch_closed_loop(ClosedLoopIntent::CancelRemoteTraining);
            return true;
        }
        for (slot, tier) in [
            (&self.sim_vr_ui.btn_cl_pin_5090, ComputeTier::Edge5090),
            (&self.sim_vr_ui.btn_cl_pin_310p, ComputeTier::Edge310P),
            (&self.sim_vr_ui.btn_cl_pin_20t, ComputeTier::Edge20T),
        ] {
            if clicked(slot) {
                let _cl_snap = self.runtime.closed_loop_snapshot();
        if let Some(cl) = Some(&_cl_snap) {
                    if let TrainingJobPhase::Succeeded {
                        checkpoint_sha256,
                        dataset_release_sha256,
                        provenance,
                        ..
                    } = &cl.remote_training.phase
                    {
                        let artifact_sha = self
                            .sim_vr_ui
                            .cl_artifact_sha_input
                            .as_ref()
                            .map(|w| w.text().trim().to_string())
                            .unwrap_or_default();
                        // Never allow a raw training checkpoint SHA to pose as an exported edge `.om` artifact.
                        let artifact_kind = if is_valid_sha256_hex(&artifact_sha)
                            && !artifact_sha.eq_ignore_ascii_case(checkpoint_sha256)
                        {
                            "edge_artifact".into()
                        } else {
                            "checkpoint_sim_only".into()
                        };
                        let Some(matched_rel) = cl
                            .releases
                            .iter()
                            .find(|r| r.bundle_sha256 == *dataset_release_sha256)
                        else {
                            self.notice = format!(
                                "Cannot register pin: release SHA {} not found in loaded releases",
                                &dataset_release_sha256[..dataset_release_sha256.len().min(12)]
                            );
                            self.notice_error = true;
                            return true;
                        };
                        let profile_id = matched_rel.profile_id.clone();
                        self.runtime.dispatch_closed_loop(ClosedLoopIntent::RegisterTierPin {
                            pin: TierWeightPin {
                                tier,
                                target_soc: tier.target_soc().into(),
                                profile_id,
                                release_sha256: dataset_release_sha256.clone(),
                                weights_sha256: checkpoint_sha256.clone(),
                                artifact_kind,
                                artifact_sha256: artifact_sha,
                                provenance: *provenance,
                                sim_to_real_signed_off: false,
                            },
                        });
                        let _cl_after = self.runtime.closed_loop_snapshot();
        if let Some(cl_after) = Some(&_cl_after) {
                            if let Some(err) = cl_after.last_error.as_deref() {
                                self.notice = err.to_string();
                                self.notice_error = true;
                            } else {
                                self.notice = if self.en {
                                    format!("Registered weight pin for {}", tier.id())
                                } else {
                                    format!("已登记 {} 权重 Pin", tier.id())
                                };
                                self.notice_error = false;
                            }
                        }
                    }
                }
                return true;
            }
        }
        if clicked(&self.sim_vr_ui.btn_cl_signoff) {
            let signer = self
                .sim_vr_ui
                .cl_signer_input
                .as_ref()
                .map(|w| w.text().trim().to_string())
                .unwrap_or_default();
            let evidence_note = self
                .sim_vr_ui
                .cl_evidence_input
                .as_ref()
                .map(|w| w.text().trim().to_string())
                .unwrap_or_default();
            if signer.is_empty() || evidence_note.is_empty() {
                self.notice = self
                    .tr(
                        "C3 签核必须填写签核人与证据说明",
                        "C3 sign-off requires non-empty signer and evidence note",
                    )
                    .into();
                self.notice_error = true;
                return true;
            }
            let tier = self.runtime.closed_loop_snapshot().tier_pins.last().map(|p| p.tier).unwrap_or(ComputeTier::Edge310P);
            self.runtime.dispatch_closed_loop(ClosedLoopIntent::SignOffSimToReal {
                tier,
                signer,
                evidence_note,
            });
            let _cl_after = self.runtime.closed_loop_snapshot();
        if let Some(cl_after) = Some(&_cl_after) {
                if let Some(err) = cl_after.last_error.as_deref() {
                    self.notice = err.to_string();
                    self.notice_error = true;
                } else {
                    self.notice = if self.en {
                        format!("C3 sign-off recorded for {}", tier.id())
                    } else {
                        format!("{} C3 签核已登记", tier.id())
                    };
                    self.notice_error = false;
                }
            }
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_revoke_signoff) {
            self.runtime.dispatch_closed_loop(ClosedLoopIntent::RevokeSimToRealSignOff);
            return true;
        }
        if clicked(&self.sim_vr_ui.btn_cl_validate_deploy) {
            let tier = self.runtime.closed_loop_snapshot().tier_pins.last().map(|p| p.tier).unwrap_or(ComputeTier::Edge310P);
            self.runtime.dispatch_closed_loop(ClosedLoopIntent::ValidateTierDeploy {
                tier,
                target_env: EnvironmentMode::Real,
            });
            let _cl_after = self.runtime.closed_loop_snapshot();
        if let Some(cl_after) = Some(&_cl_after) {
                if let Some(err) = cl_after.last_error.as_deref() {
                    self.notice = err.to_string();
                    self.notice_error = true;
                } else if let Some(ok_msg) = cl_after.last_deploy_check.as_deref() {
                    self.notice = format_deploy_gate_banner(ok_msg, self.en);
                    self.notice_error = false;
                }
            }
            return true;
        }
        false
    }
}

fn render_loss_sparkline(points: &[crate::closed_loop::LossCurvePoint]) -> String {
    if points.is_empty() {
        return "Loss: —".into();
    }
    const BARS: &[char] = &['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let vals: Vec<f64> = points.iter().map(|p| p.loss).filter(|v| v.is_finite()).collect();
    if vals.is_empty() {
        return "Loss: —".into();
    }
    let min_v = vals.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = (max_v - min_v).max(1e-9);
    let stride = (vals.len() / 28).max(1);
    let s: String = vals
        .iter()
        .step_by(stride)
        .take(28)
        .map(|&v| {
            let idx = (((v - min_v) / span) * (BARS.len() - 1) as f64)
                .round()
                .clamp(0.0, (BARS.len() - 1) as f64) as usize;
            BARS[idx]
        })
        .collect();
    format!("Loss [{min_v:.3}..{max_v:.3}] {s}")
}

fn read_dataset_robot_type(dataset_root: &std::path::Path) -> Option<String> {
    let bytes = std::fs::read(dataset_root.join("meta").join("info.json")).ok()?;
    let doc: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    doc.get("robot_type")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn is_valid_loopback_http_url(url: &str) -> bool {
    let Some(port_str) = url.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    !port_str.is_empty()
        && port_str.bytes().all(|b| b.is_ascii_digit())
        && port_str.parse::<u16>().is_ok_and(|p| p > 0)
}

fn open_loopback_browser(url: &str) {
    debug_assert!(is_valid_loopback_http_url(url));
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_core::api::{
        mock::MockBackend, EvalState, HardwareState, LibraryState, PlaybackState, RecordState,
        Screen,
    };
    use crate::closed_loop::{C3SignOffRecord, QaMetrics};
    use std::fs;

    struct TestBackend {
        inner: MockBackend,
        robotics: RoboticsSnapshot,
        runtime: std::sync::Arc<std::sync::Mutex<crate::plugin_runtime::MockPluginRuntime>>,
        intents: Vec<Intent>,
    }

    impl TestBackend {
        fn pop_orch_intent(&mut self) -> Option<UnifiedOrchIntent> {
            self.runtime.lock().unwrap().orch_intents.pop()
        }
        fn pop_cl_intent(&mut self) -> Option<ClosedLoopIntent> {
            self.runtime.lock().unwrap().closed_loop_intents.pop()
        }
        fn no_plugin_intents(&self) -> bool {
            let g = self.runtime.lock().unwrap();
            g.orch_intents.is_empty() && g.closed_loop_intents.is_empty()
        }
    }

    impl Backend for TestBackend {
        fn robotics(&self) -> Option<&RoboticsSnapshot> {
            Some(&self.robotics)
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

    fn setup(lab: Lab, section: Section) -> (Cx, RoboticsPanel, TestBackend) {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            vm.capture_errors();
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            RoboticsPanel::create(vm, lab)
        });
        let runtime = std::sync::Arc::new(std::sync::Mutex::new(crate::plugin_runtime::MockPluginRuntime::default()));
        panel.set_runtime(crate::plugin_runtime::PluginRuntimeHandle::mock(std::sync::Arc::clone(&runtime)));
        let backend = TestBackend {
            inner: MockBackend::new(),
            robotics: RoboticsSnapshot::default(),
            runtime,
            intents: Vec::new(),
        };
        panel.section = section;
        panel.build(&mut cx, &backend.robotics);
        (cx, panel, backend)
    }

    fn click(cx: &mut Cx, panel: &mut RoboticsPanel, backend: &mut TestBackend, w: &WidgetRef) {
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(
                w.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        assert!(panel.handle_actions(cx, &actions, backend));
    }

    #[test]
    fn sim_vr_and_closed_loop_render_cleanly_in_both_languages_and_themes() {
        let _global_guard = crate::RealTeleopTestGuard::acquire();
        for (lab, section) in [
            (Lab::Training, Section::Capture),
            (Lab::Assembly, Section::Orchestration),
            (Lab::Training, Section::Train),
            (Lab::Training, Section::Models),
        ] {
            let (mut cx, mut panel, backend) = setup(lab, section);
            for en in [false, true] {
                for light in [true, false] {
                    panel.en = en;
                    panel.build(&mut cx, &backend.robotics);
                    panel.sync_sim_vr_panel(&mut cx, &backend);
                    style::apply_theme(&mut cx, &panel.root, light);
                    cx.with_vm(|vm| {
                        let errs = vm.take_errors();
                        assert!(errs.is_empty(), "{lab:?} {section:?} en={en} light={light}: {errs:?}");
                    });
                }
            }
        }
    }

    #[test]
    fn sim_vr_and_closed_loop_buttons_dispatch_real_intents() {
        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Capture);
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(
            &mut backend.robotics.resources,
        );
        let ds_dir = std::env::temp_dir().join(format!(
            "dorobot-ui-cl-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&ds_dir);
        fs::create_dir_all(ds_dir.join("meta")).unwrap();
        fs::write(ds_dir.join("meta/info.json"), br#"{"codebase_version":"v3.0"}"#).unwrap();
        backend.runtime.lock().unwrap().unified.last_saved_dataset_root = Some(ds_dir.clone());
        panel.sync_sim_vr_panel(&mut cx, &backend);

        let w = panel.sim_vr_ui.btn_start_loopback.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(backend.pop_orch_intent(), Some(UnifiedOrchIntent::StartSimLoopback { .. })));

        let w = panel.sim_vr_ui.btn_cycle_engine.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(backend.pop_orch_intent(), Some(UnifiedOrchIntent::SelectEngine(
                ExecutionEngineKind::SimProtocolDsim
            ))));

        let w = panel.sim_vr_ui.btn_cycle_vr_source.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(backend.pop_orch_intent(), Some(UnifiedOrchIntent::SelectVrSource(
                VrInputSource::LiveTelevuer
            ))));

        let w = panel.sim_vr_ui.btn_cycle_profile.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(backend.pop_orch_intent(), Some(UnifiedOrchIntent::SelectProfile { .. })));

        let w = panel.sim_vr_ui.btn_calibrate_xr.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(backend.pop_orch_intent(), Some(UnifiedOrchIntent::SimVrTriggerGesture(
                SimVrGesture::CalibrateXr
            ))));

        let w = panel.sim_vr_ui.btn_home.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(backend.pop_orch_intent(), Some(UnifiedOrchIntent::HomeRobot)));

        let w = panel.sim_vr_ui.btn_next_episode.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(backend.pop_orch_intent(), Some(UnifiedOrchIntent::NextEpisode)));

        assert!(!is_valid_loopback_http_url("https://evil.example/x"));
        assert!(!is_valid_loopback_http_url("http://127.0.0.1:8080&calc"));
        assert!(!is_valid_loopback_http_url("http://127.0.0.1:0"));
        assert!(is_valid_loopback_http_url("http://127.0.0.1:18420"));

        let w = panel.sim_vr_ui.btn_estop.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(backend.pop_orch_intent(), Some(UnifiedOrchIntent::TriggerEstop)));
        assert!(
            backend.intents.iter().any(|i| matches!(i, Intent::RecordStop))
                && backend
                    .intents
                    .iter()
                    .any(|i| matches!(i, Intent::DisconnectNanoBase))
                && backend
                    .intents
                    .iter()
                    .any(|i| matches!(i, Intent::StopSimulation)),
            "v1.8-W1: btn_estop must fan out stops to all backend control channels"
        );
        backend.intents.clear();

        // Missing Parquet episodes fail closed instead of fabricating QA metrics.
        let w = panel.sim_vr_ui.btn_build_release.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(panel.notice_error);
        assert!(backend.no_plugin_intents() && backend.intents.is_empty());

        // Closed-loop train submit & cancel wiring
        let manifest = RecordingReleaseAdapter::build_release_for_profile(
            &ds_dir,
            "ui-test-rel",
            RobotProfileId::UnitreeG1Dex1,
            "unitree_g1_23dof_dex1",
            EnvironmentMode::Sim,
            QaMetrics {
                total_frames: 4,
                dropped_frames: 0,
                missing_camera_frames: 0,
                actual_hz: 20.0,
                target_hz: 20.0,
            },
        )
        .unwrap();
        let rel_sha = manifest.bundle_sha256.clone();
        backend.runtime.lock().unwrap().closed_loop.releases.push(manifest);
        panel.section = Section::Train;
        panel.build(&mut cx, &backend.robotics);
        panel.sync_sim_vr_panel(&mut cx, &backend);

        // Local GPU mode (default) dispatches SubmitManagedLocalTraining with arch="act".
        let local_btn = panel.sim_vr_ui.btn_cl_submit_local.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &local_btn);
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::SubmitManagedLocalTraining { policy_arch, .. })
                if policy_arch == "act"
        ));

        // Switch to Remote Cluster mode -> dispatches SubmitVerifiedReleaseTraining.
        let remote_mode_btn = panel.sim_vr_ui.btn_mode_remote_cluster.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &remote_mode_btn);
        panel.sync_sim_vr_panel(&mut cx, &backend);
        panel
            .sim_vr_ui
            .cl_token_input
            .as_ref()
            .unwrap()
            .set_text(&mut cx, "tok-ui-test");
        let w = panel.sim_vr_ui.btn_cl_submit.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        match backend.pop_cl_intent() {
            Some(ClosedLoopIntent::SubmitVerifiedReleaseTraining {
                config,
                job_id,
                dataset_uri,
                ..
            }) => {
                assert!(dataset_uri.is_empty(), "UI must trigger verified tar upload");
                assert_eq!(config.bearer_token.as_deref(), Some("tok-ui-test"));
                assert!(
                    job_id.starts_with("train-") && job_id.len() <= 128,
                    "unexpected job_id: {job_id}"
                );
            }
            other => panic!("expected SubmitVerifiedReleaseTraining, got {other:?}"),
        }

        let w = panel.sim_vr_ui.btn_cl_cancel.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::CancelRemoteTraining)
        ));

        // 4-tier pin / C3 sign-off / REAL deploy gate buttons
        const CKPT_SHA: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
        // Missing matching release SHA MUST fail closed without falling back to releases.last().
        backend.runtime.lock().unwrap().closed_loop.remote_training.phase = TrainingJobPhase::Succeeded {
            checkpoint_sha256: CKPT_SHA.into(),
            dataset_release_sha256: "0".repeat(64),
            provenance: EnvironmentMode::Sim,
            eval_summary: "ok".into(),
        };
        panel.sync_sim_vr_panel(&mut cx, &backend);
        let p5090 = panel.sim_vr_ui.btn_cl_pin_5090.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &p5090);
        assert!(panel.notice_error);
        assert!(backend.no_plugin_intents() && backend.intents.is_empty());

        backend.runtime.lock().unwrap().closed_loop.remote_training.phase = TrainingJobPhase::Succeeded {
            checkpoint_sha256: CKPT_SHA.into(),
            dataset_release_sha256: rel_sha.clone(),
            provenance: EnvironmentMode::Sim,
            eval_summary: "ok".into(),
        };
        panel.sync_sim_vr_panel(&mut cx, &backend);

        // P2-10: Sim/5090 Gate button registers checkpoint_sim_only pin + validates Sim env
        // WITHOUT polluting the exported REAL `.om/.onnx` artifact SHA input.
        let fill = panel.sim_vr_ui.btn_cl_fill_ckpt_sha.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &fill);
        assert!(
            panel.sim_vr_ui.cl_artifact_sha_input.as_ref().unwrap().text().is_empty(),
            "Sim/5090 gate must not copy .safetensors SHA into REAL artifact input"
        );
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::ValidateTierDeploy {
                tier: ComputeTier::Edge5090,
                target_env: EnvironmentMode::Sim,
            })
        ));
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::RegisterTierPin { pin })
                if pin.tier == ComputeTier::Edge5090
                    && pin.weights_sha256 == CKPT_SHA
                    && pin.artifact_kind == "checkpoint_sim_only"
                    && pin.artifact_sha256.is_empty()
        ));
        assert!(panel.notice.contains("5090"));

        for (slot, expected_tier) in [
            (panel.sim_vr_ui.btn_cl_pin_5090.clone().unwrap(), ComputeTier::Edge5090),
            (panel.sim_vr_ui.btn_cl_pin_310p.clone().unwrap(), ComputeTier::Edge310P),
            (panel.sim_vr_ui.btn_cl_pin_20t.clone().unwrap(), ComputeTier::Edge20T),
        ] {
            click(&mut cx, &mut panel, &mut backend, &slot);
            assert!(matches!(
                backend.pop_cl_intent(),
                Some(ClosedLoopIntent::RegisterTierPin { pin })
                    if pin.tier == expected_tier
                        && pin.weights_sha256 == CKPT_SHA
                        && pin.artifact_kind == "checkpoint_sim_only"
                        && !pin.sim_to_real_signed_off
            ));
        }

        // Empty signer/evidence rejected locally without dispatching SignOffSimToReal.
        let w = panel.sim_vr_ui.btn_cl_signoff.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(panel.notice_error);
        assert!(backend.no_plugin_intents() && backend.intents.is_empty());

        panel.sim_vr_ui.cl_signer_input.as_ref().unwrap().set_text(&mut cx, "glight2000");
        panel.sim_vr_ui.cl_evidence_input.as_ref().unwrap().set_text(&mut cx, "Bench stop-gate checked");
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::SignOffSimToReal { tier, signer, evidence_note })
                if tier == ComputeTier::Edge310P && signer == "glight2000" && evidence_note == "Bench stop-gate checked"
        ));

        backend.runtime.lock().unwrap().closed_loop.c3_sign_offs.push(C3SignOffRecord {
            release_sha256: CKPT_SHA.into(),
            checkpoint_sha256: CKPT_SHA.into(),
            artifact_sha256: CKPT_SHA.into(),
            profile_id: "unitree_g1_23dof_dex1".into(),
            tier: ComputeTier::Edge310P,
            target_soc: "Ascend310P3".into(),
            signer: "glight2000".into(),
            evidence_note: "Bench stop-gate checked".into(),
            signed_at_utc: "2026-12-22T00:00:00.000Z".into(),
        });
        panel.sync_sim_vr_panel(&mut cx, &backend);
        let w = panel.sim_vr_ui.btn_cl_revoke_signoff.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::RevokeSimToRealSignOff)
        ));

        let w = panel.sim_vr_ui.btn_cl_validate_deploy.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &w);
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::ValidateTierDeploy {
                tier: ComputeTier::Edge310P,
                target_env: EnvironmentMode::Real
            })
        ));

        // Assembly unified sequence execution & E-STOP guard
        let (mut cx_o, mut panel_o, mut backend_o) = setup(Lab::Assembly, Section::Orchestration);
        let run_btn = panel_o.sim_vr_ui.btn_run_unified_seq.clone().unwrap();
        click(&mut cx_o, &mut panel_o, &mut backend_o, &run_btn);
        match backend_o.pop_orch_intent() {
            Some(UnifiedOrchIntent::RunSkillSequence { steps, .. }) => {
                assert_eq!(steps.len(), 4);
                assert_eq!(steps[0].action_kind, "home");
                assert_eq!(steps[3].action_kind, "place_target");
            }
            other => panic!("expected default 4-step sequence, got {other:?}"),
        }

        let mapped_steps = vec![
            OrchestrationStep {
                skill: ResourceRef { id: "home-pose".into(), version: 1 },
                arguments: json!({}),
                simulation_stub: false,
            },
            OrchestrationStep {
                skill: ResourceRef { id: "nav-approach".into(), version: 1 },
                arguments: json!({}),
                simulation_stub: true,
            },
        ];
        panel_o.set_field(&mut cx_o, "steps", serde_json::to_string(&mapped_steps).unwrap());
        click(&mut cx_o, &mut panel_o, &mut backend_o, &run_btn);
        match backend_o.pop_orch_intent() {
            Some(UnifiedOrchIntent::RunSkillSequence { steps, .. }) => {
                assert_eq!(steps.len(), 2);
                assert_eq!(steps[0].action_kind, "home");
                assert!(steps[1].simulation_stub);
                assert_eq!(steps[1].action_kind, "navigation_stub");
            }
            other => panic!("expected mapped Assembly steps, got {other:?}"),
        }

        let cancel_btn = panel_o.sim_vr_ui.btn_cancel_unified_seq.clone().unwrap();
        click(&mut cx_o, &mut panel_o, &mut backend_o, &cancel_btn);
        assert!(matches!(
            backend_o.pop_orch_intent(),
            Some(UnifiedOrchIntent::CancelSkillSequence)
        ));

        backend_o.runtime.lock().unwrap().unified.arp_state = dorobot_studio_core::arp_backend::ArpState::Estopped;
        backend_o.intents.clear();
        let err = panel_o
            .run_command(
                &mut cx_o,
                &mut backend_o,
                Command::Job(JobOperation::RunOrchestration),
            )
            .unwrap_err();
        assert!(err.contains("E-STOP"), "unexpected error: {err}");
        assert!(backend_o.intents.is_empty());

        let _ = fs::remove_dir_all(&ds_dir);
    }

    #[test]
    fn independent_plugin_renders_safety_guidance_cheatsheet_and_pico4_status() {
        let (mut cx, mut panel, mut backend) = setup(Lab::Assembly, Section::Orchestration);
        assert!(panel.sim_vr_ui.safety_banner_label.is_some());
        assert!(panel.sim_vr_ui.next_step_label.is_some());
        assert!(panel.sim_vr_ui.atomic_steps_label.is_some());
        assert!(panel.sim_vr_ui.pico4_status_label.is_some());
        assert!(panel.sim_vr_ui.pico4_cheatsheet_label.is_some());

        backend.runtime.lock().unwrap().unified.sim_loopback_active = true;
        backend.runtime.lock().unwrap().unified.arp_state = dorobot_studio_core::arp_backend::ArpState::TeleopEnabled;
        backend.runtime.lock().unwrap().unified.pico4_webxr_url =
            Some("https://192.168.46.221:8012/?ws=wss://192.168.46.221:8012".into());
        backend.runtime.lock().unwrap().unified.xr_headset_connected = true;
        backend.runtime.lock().unwrap().unified.xr_headset_client = Some("PICO 4 Ultra".into());
        backend.runtime.lock().unwrap().unified.vr_pose.calibrated = false;

        for en in [false, true] {
            panel.en = en;
            panel.sync_sim_vr_panel(&mut cx, &backend);
            assert!(panel
                .sim_vr_ui
                .pico4_status_label
                .as_ref()
                .unwrap()
                .text()
                .contains("192.168.46.221:8012"));
            assert!(panel
                .sim_vr_ui
                .next_step_label
                .as_ref()
                .unwrap()
                .text()
                .contains("WAIT_CAL"));
            assert!(panel
                .sim_vr_ui
                .pico4_cheatsheet_label
                .as_ref()
                .unwrap()
                .text()
                .contains("HOLD") || panel
                .sim_vr_ui
                .pico4_cheatsheet_label
                .as_ref()
                .unwrap()
                .text()
                .contains("Grip"));
        }

        backend.runtime.lock().unwrap().unified.arp_state = dorobot_studio_core::arp_backend::ArpState::Estopped;
        panel.sync_sim_vr_panel(&mut cx, &backend);
        assert!(panel
            .sim_vr_ui
            .safety_banner_label
            .as_ref()
            .unwrap()
            .text()
            .contains("E-STOP"));
        assert!(panel
            .sim_vr_ui
            .next_step_label
            .as_ref()
            .unwrap()
            .text()
            .contains("ESTOPPED"));
    }

    #[test]
    fn p1_a_p2_e_p2_f_relay_apply_lan_restart_xr_chip_and_oversize_qr() {
        use crate::managed_services::{
            LanInterfaceCandidate, ManagedServicePhase, ManagedServiceStatus,
        };
        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Capture);
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(
            &mut backend.robotics.resources,
        );
        panel.en = true;
        panel.sim_vr_ui.pico4_panel_open = true;
        {
            let mut rt = backend.runtime.lock().unwrap();
            rt.unified.xr_headset_connected = true;
            rt.unified.vr_pose.calibrated = false;
            rt.unified.pico4_service = ManagedServiceStatus {
                phase: ManagedServicePhase::Running,
                ..Default::default()
            };
            rt.unified.pico4_lan_candidates = vec![LanInterfaceCandidate {
                ip: "192.168.10.20".into(),
                adapter: "eth0".into(),
                is_relay: false,
            }];
            rt.unified.pico4_selected_lan_ip = Some("192.168.10.20".into());
            // P2-F: >134 byte URL hides QR box and explains limit in guide label.
            rt.unified.pico4_pairing_url = Some(format!("https://relay.example.com/{}", "a".repeat(120)));
        }
        panel.build(&mut cx, &backend.robotics);
        panel.sync_sim_vr_panel(&mut cx, &backend);

        // P2-E: connected headset without calibration MUST be XR:WAIT, never XR:CAL.
        let xr_txt = panel
            .sim_vr_ui
            .hud_xr_chip
            .as_ref()
            .unwrap()
            .widget(&cx, ids!(chip_text))
            .text();
        assert_eq!(xr_txt, "XR:WAIT");
        // P2-F assertions.
        assert!(!panel.sim_vr_ui.pico4_qr_box.as_ref().unwrap().visible());
        assert!(panel
            .sim_vr_ui
            .pico4_guide_label
            .as_ref()
            .unwrap()
            .text()
            .contains("134"));

        // Calibrated -> XR:CAL.
        backend.runtime.lock().unwrap().unified.vr_pose.calibrated = true;
        panel.sync_sim_vr_panel(&mut cx, &backend);
        assert_eq!(
            panel
                .sim_vr_ui
                .hud_xr_chip
                .as_ref()
                .unwrap()
                .widget(&cx, ids!(chip_text))
                .text(),
            "XR:CAL"
        );

        // P1-A: http:// relay rejected with notice_error.
        let relay_inp = panel.sim_vr_ui.pico4_relay_input.clone().unwrap();
        let relay_apply = panel.sim_vr_ui.btn_pico4_relay_apply.clone().unwrap();
        relay_inp.set_text(&mut cx, "http://insecure.example.com");
        click(&mut cx, &mut panel, &mut backend, &relay_apply);
        assert!(panel.notice_error);
        assert!(backend.no_plugin_intents());

        // P1-A: https:// relay applied via button.
        relay_inp.set_text(&mut cx, "https://vr.example.com");
        click(&mut cx, &mut panel, &mut backend, &relay_apply);
        assert!(matches!(
            backend.pop_orch_intent(),
            Some(UnifiedOrchIntent::StartManagedPico4Server {
                public_relay_url: Some(url),
                ..
            }) if url == "https://vr.example.com"
        ));

        // P1-A: https:// relay applied via TextInputAction::Returned.
        let ret_actions = cx.capture_actions(|cx| {
            cx.widget_action(
                relay_inp.widget_uid(),
                TextInputAction::Returned("https://vr2.example.com".into(), KeyModifiers::default()),
            )
        });
        relay_inp.set_text(&mut cx, "https://vr2.example.com");
        assert!(panel.handle_actions(&mut cx, &ret_actions, &mut backend));
        assert!(matches!(
            backend.pop_orch_intent(),
            Some(UnifiedOrchIntent::StartManagedPico4Server {
                public_relay_url: Some(url),
                ..
            }) if url == "https://vr2.example.com"
        ));

        // P1-A: switching mode dropdown back to LAN (0) while Running restarts with public_relay_url: None.
        let mode_pick = panel.sim_vr_ui.pico4_mode_pick.clone().unwrap();
        let mode_actions = cx.capture_actions(|cx| {
            cx.widget_action(mode_pick.widget_uid(), DropDownAction::Select(0))
        });
        assert!(panel.handle_actions(&mut cx, &mode_actions, &mut backend));
        assert!(matches!(
            backend.pop_orch_intent(),
            Some(UnifiedOrchIntent::StartManagedPico4Server {
                lan_ip: Some(ip),
                public_relay_url: None,
                ..
            }) if ip == "192.168.10.20"
        ));
    }

    #[test]
    fn p2_ux_1_pico4_card_collapses_while_running_and_orchestration_starts_collapsed() {
        use crate::managed_services::{ManagedServicePhase, ManagedServiceStatus};

        let (mut cx, mut panel, backend) = setup(Lab::Training, Section::Capture);
        panel.en = true;
        backend.runtime.lock().unwrap().unified.pico4_service = ManagedServiceStatus {
            phase: ManagedServicePhase::Running,
            ..Default::default()
        };
        panel.sync_sim_vr_panel(&mut cx, &backend);
        assert!(panel.sim_vr_ui.pico4_panel_open);
        assert!(panel.sim_vr_ui.pico4_pair_card.as_ref().unwrap().visible());
        assert_eq!(
            panel.sim_vr_ui.btn_pair_pico4.as_ref().unwrap().text(),
            "Hide Pair"
        );

        let mut backend_mut = backend;
        let pair_btn = panel.sim_vr_ui.btn_pair_pico4.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend_mut, &pair_btn);
        assert!(!panel.sim_vr_ui.pico4_panel_open);
        assert!(!panel.sim_vr_ui.pico4_pair_card.as_ref().unwrap().visible());

        // Subsequent syncs while still Running MUST keep the card collapsed.
        panel.sync_sim_vr_panel(&mut cx, &backend_mut);
        assert!(!panel.sim_vr_ui.pico4_pair_card.as_ref().unwrap().visible());
        assert_eq!(
            panel.sim_vr_ui.btn_pair_pico4.as_ref().unwrap().text(),
            "Pair PICO 4 ✓"
        );

        // Clicking again re-expands it.
        click(&mut cx, &mut panel, &mut backend_mut, &pair_btn);
        assert!(panel.sim_vr_ui.pico4_panel_open);
        panel.sync_sim_vr_panel(&mut cx, &backend_mut);
        assert!(panel.sim_vr_ui.pico4_pair_card.as_ref().unwrap().visible());

        // Switching to Orchestration starts with the pairing card collapsed.
        panel.section = Section::Orchestration;
        panel.build(&mut cx, &backend_mut.robotics);
        panel.sync_sim_vr_panel(&mut cx, &backend_mut);
        assert!(!panel.sim_vr_ui.pico4_panel_open);
        assert!(!panel.sim_vr_ui.pico4_pair_card.as_ref().unwrap().visible());
    }

    #[test]
    fn p2_ux_2_frp_to_lan_preserves_lan_ip_and_rebuild_repopulates_dropdown() {
        use crate::managed_services::{
            LanInterfaceCandidate, ManagedServicePhase, ManagedServiceStatus,
        };

        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Capture);
        panel.en = true;
        {
            let mut rt = backend.runtime.lock().unwrap();
            rt.unified.pico4_service = ManagedServiceStatus {
                phase: ManagedServicePhase::Running,
                ..Default::default()
            };
            rt.unified.pico4_relay_mode = true;
            rt.unified.pico4_relay_url = Some("https://vr-test.example.com".into());
            rt.unified.pico4_lan_candidates = vec![LanInterfaceCandidate {
                ip: "192.168.123.103".into(),
                adapter: "wlo1".into(),
                is_relay: false,
            }];
            // Simulate a stale FRP domain accidentally stored in selected_lan_ip.
            rt.unified.pico4_selected_lan_ip = Some("vr-test.example.com".into());
        }
        panel.sync_sim_vr_panel(&mut cx, &backend);
        assert!(panel.sim_vr_ui.pico4_relay_mode);
        assert_eq!(
            panel.sim_vr_ui.pico4_relay_input.as_ref().unwrap().text(),
            "https://vr-test.example.com"
        );

        // Switching FRP -> LAN ignores stale non-IPv4 domain and selects real candidate.
        let mode_pick = panel.sim_vr_ui.pico4_mode_pick.clone().unwrap();
        let mode_actions = cx.capture_actions(|cx| {
            cx.widget_action(mode_pick.widget_uid(), DropDownAction::Select(0))
        });
        assert!(panel.handle_actions(&mut cx, &mode_actions, &mut backend));
        assert!(matches!(
            backend.pop_orch_intent(),
            Some(UnifiedOrchIntent::StartManagedPico4Server {
                lan_ip: Some(ip),
                public_relay_url: None,
                ..
            }) if ip == "192.168.123.103"
        ));

        // Rebuild (e.g. tab switch to Orchestration) must repopulate LAN dropdown labels.
        {
            let mut rt = backend.runtime.lock().unwrap();
            rt.unified.pico4_relay_mode = false;
            rt.unified.pico4_relay_url = None;
            rt.unified.pico4_selected_lan_ip = Some("192.168.123.103".into());
        }
        panel.section = Section::Orchestration;
        panel.build(&mut cx, &backend.robotics);
        panel.sync_sim_vr_panel(&mut cx, &backend);
        assert!(!panel.sim_vr_ui.pico4_panel_open);
        let pair_btn = panel.sim_vr_ui.btn_pair_pico4.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &pair_btn);
        panel.sync_sim_vr_panel(&mut cx, &backend);
        assert!(!panel.sim_vr_ui.pico4_relay_mode);
        assert_eq!(panel.sim_vr_ui.pico4_lan_ips, vec!["192.168.123.103".to_string()]);
        assert_eq!(
            panel
                .sim_vr_ui
                .pico4_lan_pick
                .as_ref()
                .unwrap()
                .as_drop_down()
                .selected_label(),
            "192.168.123.103 (wlo1)"
        );
    }

    #[test]
    fn p0_1_rearm_clears_stale_estop_notice() {
        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Capture);
        panel.en = false;
        let estop_btn = panel.root.widget(&cx, ids!(robotics_global_estop));
        click(&mut cx, &mut panel, &mut backend, &estop_btn);
        assert!(panel.notice_error);
        assert!(panel.notice.contains("急停"), "got {}", panel.notice);

        // Edge 1: clicking global Rearm button immediately clears stale notice.
        let rearm_btn = panel.root.widget(&cx, ids!(robotics_global_rearm));
        click(&mut cx, &mut panel, &mut backend, &rearm_btn);
        assert!(!panel.notice_error);
        assert!(panel.notice.is_empty(), "stale notice remained: {}", panel.notice);
        assert!(panel.root.label(&cx, ids!(robotics_notice)).text().is_empty());

        // Edge 2: backend estopped true -> false transition clears stale notice during sync.
        panel.prev_estopped = true;
        panel.notice = "已触发全局急停 E-STOP".into();
        panel.notice_error = true;
        backend.runtime.lock().unwrap().unified.arp_state =
            dorobot_studio_core::arp_backend::ArpState::TeleopEnabled;
        panel.sync(
            &mut cx,
            &PanelContext {
                backend: &backend,
                language: dorobot_studio_core::i18n::Language::Chinese,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            },
        );
        assert!(!panel.notice_error);
        assert!(panel.notice.is_empty(), "edge sync did not clear notice: {}", panel.notice);
        assert!(panel.root.label(&cx, ids!(robotics_notice)).text().is_empty());
    }

    #[test]
    fn p0_1_frp_relay_two_row_and_short_url_pin_card_with_collapsed_qr() {
        use crate::managed_services::{ManagedServicePhase, ManagedServiceStatus};

        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Capture);
        panel.en = false;
        panel.sim_vr_ui.pico4_panel_open = true;
        {
            let mut rt = backend.runtime.lock().unwrap();
            rt.unified.pico4_service = ManagedServiceStatus {
                phase: ManagedServicePhase::Running,
                ..Default::default()
            };
            rt.unified.pico4_relay_mode = true;
            rt.unified.pico4_relay_url = Some("https://vr.example.com".into());
            rt.unified.pico4_pairing_url = Some("https://192.168.10.20:8012".into());
            rt.unified.pico4_paired_full_url = Some("https://192.168.10.20:8012/?token=secret".into());
            rt.unified.pico4_pairing_pin = Some("482 910".into());
        }
        panel.build(&mut cx, &backend.robotics);
        panel.sync_sim_vr_panel(&mut cx, &backend);

        // Two-row FRP relay layout: input is direct child of vertical relay_row, separate from apply header.
        let relay_row = panel.sim_vr_ui.pico4_relay_row.as_ref().unwrap();
        let relay_children = relay_row
            .borrow::<View>()
            .map(|v| v.children.len())
            .unwrap_or(0);
        assert_eq!(relay_children, 3, "relay_row must have header row + URL input row + preview label");

        // Primary pairing card displays token-free short URL and prominent 6-digit PIN.
        let short_txt = panel.sim_vr_ui.pico4_short_url_label.as_ref().unwrap().text();
        assert_eq!(short_txt, "https://192.168.10.20:8012");
        assert!(!short_txt.contains("token="));
        assert_eq!(
            panel.sim_vr_ui.pico4_pin_label.as_ref().unwrap().text(),
            "482 910"
        );

        // QR & token URL section starts collapsed, expands on toggle click.
        assert!(!panel.sim_vr_ui.pico4_qr_open);
        assert!(!panel.sim_vr_ui.pico4_qr_body.as_ref().unwrap().visible());
        let qr_toggle = panel.sim_vr_ui.pico4_qr_toggle.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &qr_toggle);
        assert!(panel.sim_vr_ui.pico4_qr_open);
        assert!(panel.sim_vr_ui.pico4_qr_body.as_ref().unwrap().visible());
    }

    #[test]
    fn p0_2_help_popover_covers_all_inline_buttons_and_themes() {
        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Capture);
        for (btn, expected_topic) in [
            (
                panel.root.widget(&cx, ids!(robotics_help_estop)),
                crate::help_cards::HelpTopic::EstopAndRearm,
            ),
            (
                panel.sim_vr_ui.btn_help_pico4_pair.clone().unwrap(),
                crate::help_cards::HelpTopic::Pico4Pair,
            ),
            (
                panel.sim_vr_ui.btn_help_gate_10cm.clone().unwrap(),
                crate::help_cards::HelpTopic::Gate10Cm,
            ),
            (
                panel.sim_vr_ui.btn_help_record_lifecycle.clone().unwrap(),
                crate::help_cards::HelpTopic::RecordLifecycle,
            ),
            (
                panel.sim_vr_ui.btn_help_qa_seal.clone().unwrap(),
                crate::help_cards::HelpTopic::QaSealRelease,
            ),
        ] {
            panel.help_open = false;
            click(&mut cx, &mut panel, &mut backend, &btn);
            assert!(panel.help_open);
            assert_eq!(panel.help_topic, expected_topic);
            let body = panel.root.label(&cx, ids!(robotics_help_body)).text();
            assert!(!body.contains("死人开关"));
            assert!(!body.to_lowercase().contains("deadman"));
        }
        // Train section mounts C3 sign-off inline `?` button and renders in both languages & themes.
        panel.section = Section::Train;
        panel.build(&mut cx, &backend.robotics);
        let c3_btn = panel.sim_vr_ui.btn_help_c3_signoff.clone().unwrap();
        panel.help_open = false;
        click(&mut cx, &mut panel, &mut backend, &c3_btn);
        assert!(panel.help_open);
        assert_eq!(panel.help_topic, crate::help_cards::HelpTopic::C3SignOff);
        for en in [false, true] {
            for light in [true, false] {
                panel.en = en;
                style::apply_theme(&mut cx, &panel.root, light);
                panel.localize(&mut cx);
                assert!(panel.root.widget(&cx, ids!(robotics_help_popover)).visible());
            }
        }
    }

    #[test]
    fn p0_3_section_data_curation_ui_builds_in_both_languages_and_themes() {
        let (mut cx, mut panel, backend) = setup(Lab::Training, Section::Data);
        for en in [false, true] {
            panel.en = en;
            panel.build(&mut cx, &backend.robotics);
            panel.sync_curation_ui(&mut cx, &backend.robotics);
            for light in [true, false] {
                style::apply_theme(&mut cx, &panel.root, light);
            }
            assert!(!panel.root.widget(&cx, ids!(curation_panel)).is_empty());
            assert!(!panel.root.widget(&cx, ids!(curation_timeline)).is_empty());
            assert!(!panel.root.widget(&cx, ids!(anim_btn_play)).is_empty());
        }
    }

    #[test]
    fn s1_node_provision_and_decommission_ui_wiring_and_tunnel_autofill() {
        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Train);
        let key_path = if cfg!(windows) {
            r"C:\Users\demo\.ssh\id_ed25519"
        } else {
            "/home/demo/.ssh/id_ed25519"
        };
        panel.sim_vr_ui.cl_node_id_input.as_ref().unwrap().set_text(&mut cx, "lab-4070");
        panel.sim_vr_ui.cl_node_user_input.as_ref().unwrap().set_text(&mut cx, "demo");
        panel.sim_vr_ui.cl_node_host_input.as_ref().unwrap().set_text(&mut cx, "192.168.101.199");
        panel.sim_vr_ui.cl_node_port_input.as_ref().unwrap().set_text(&mut cx, "22");
        panel.sim_vr_ui.cl_node_key_path_input.as_ref().unwrap().set_text(&mut cx, key_path);
        panel.sim_vr_ui.cl_node_python_input.as_ref().unwrap().set_text(&mut cx, "~/.venv-robotics/bin/python");

        let prov_btn = panel.sim_vr_ui.btn_cl_node_provision.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &prov_btn);
        // pop_cl_intent() pops LIFO: ProvisionComputeNode was dispatched after SaveComputeNode.
        let i_prov = backend.pop_cl_intent();
        let i_save = backend.pop_cl_intent();
        match (i_save, i_prov) {
            (
                Some(ClosedLoopIntent::SaveComputeNode { node, .. }),
                Some(ClosedLoopIntent::ProvisionComputeNode { node_id, .. }),
            ) => {
                assert_eq!(node_id, "lab-4070");
                assert_eq!(
                    node.auth,
                    crate::closed_loop::NodeAuthKind::SshKeyFile {
                        key_path: PathBuf::from(key_path),
                    }
                );
                assert_eq!(
                    node.remote_python_override.as_deref(),
                    Some("~/.venv-robotics/bin/python")
                );
            }
            other => panic!("expected SaveComputeNode + ProvisionComputeNode, got {other:?}"),
        }

        let rm_btn = panel.sim_vr_ui.btn_cl_node_remove.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &rm_btn);
        assert!(
            backend.pop_cl_intent().is_none(),
            "clicking remove must NOT dispatch DecommissionComputeNode before confirmation"
        );
        assert!(panel.root.modal(&cx, ids!(robotics_confirm)).is_open());

        // Cancel dismisses cleanly with zero dispatch.
        let cancel_btn = panel.root.widget(&cx, ids!(robotics_confirm_cancel));
        click(&mut cx, &mut panel, &mut backend, &cancel_btn);
        assert!(!panel.root.modal(&cx, ids!(robotics_confirm)).is_open());
        assert!(backend.pop_cl_intent().is_none());

        // Default confirm retains remote work history (purge_work_history: false).
        click(&mut cx, &mut panel, &mut backend, &rm_btn);
        let accept_btn = panel.root.widget(&cx, ids!(robotics_confirm_accept));
        click(&mut cx, &mut panel, &mut backend, &accept_btn);
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::DecommissionComputeNode {
                node_id,
                cancel_confirmed: false,
                purge_work_history: false,
                ..
            }) if node_id == "lab-4070"
        ));

        // Explicit purge toggle switches purge_work_history to true.
        let purge_btn = panel.sim_vr_ui.btn_cl_node_purge_toggle.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &purge_btn);
        click(&mut cx, &mut panel, &mut backend, &rm_btn);
        click(&mut cx, &mut panel, &mut backend, &accept_btn);
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::DecommissionComputeNode {
                node_id,
                purge_work_history: true,
                ..
            }) if node_id == "lab-4070"
        ));

        // Reachable tunnel snapshot auto-populates default cl_url_input and renders provision status.
        {
            let mut rt = backend.runtime.lock().unwrap();
            rt.closed_loop.node_provision_status = Some("Provisioned daemon v0.7.0".into());
            rt.closed_loop.compute_node_live = Some(crate::closed_loop::ComputeNodeLiveSnapshot {
                node_id: "lab-4070".into(),
                reachable: true,
                tunnel_local_url: Some("http://127.0.0.1:41234".into()),
                heartbeat_rtt_ms: Some(12),
                ..Default::default()
            });
        }
        panel
            .sim_vr_ui
            .cl_url_input
            .as_ref()
            .unwrap()
            .set_text(&mut cx, "https://192.168.1.50:8443");
        panel.sync_sim_vr_panel(&mut cx, &backend);
        assert_eq!(
            panel.sim_vr_ui.cl_url_input.as_ref().unwrap().text(),
            "http://127.0.0.1:41234"
        );
        let banner_txt = panel
            .sim_vr_ui
            .cl_node_banner
            .as_ref()
            .unwrap()
            .widget(&cx, ids!(banner_text))
            .text();
        assert!(
            banner_txt.contains("lab-4070") && banner_txt.contains("Provisioned daemon"),
            "unexpected banner: {banner_txt}"
        );
    }

    #[test]
    fn s5_section_train_rebuild_hydrates_saved_compute_node_and_tunnel_url() {
        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Train);
        let key_path = if cfg!(windows) {
            r"C:\Users\demo\.ssh\id_ed25519"
        } else {
            "/home/demo/.ssh/id_ed25519"
        };
        let tls_sha = "a".repeat(64);
        {
            let mut rt = backend.runtime.lock().unwrap();
            rt.closed_loop.selected_compute_node_id = Some("node-laptop4070".into());
            rt.closed_loop.compute_nodes = vec![crate::closed_loop::ComputeNodeConfig {
                node_id: "node-laptop4070".into(),
                display_name: "laptop4070".into(),
                ssh_user: "demo".into(),
                ssh_host: "127.0.0.1".into(),
                ssh_port: 22,
                auth: crate::closed_loop::NodeAuthKind::SshKeyFile {
                    key_path: PathBuf::from(key_path),
                },
                transport_mode: crate::closed_loop::NodeTransportMode::SshLoopbackTunnel,
                remote_daemon_port: 18590,
                remote_root_dir: "~/.local/share/dorobot-node".into(),
                remote_python_override: Some("~/.venv-robotics/bin/python".into()),
                supervisor: crate::closed_loop::DaemonSupervisorKind::SystemdUser,
                daemon_version: "0.7.0".into(),
                pinned_tls_cert_sha256: Some(tls_sha.clone()),
                added_at_utc: "2026-12-24T00:00:00Z".into(),
            }];
            rt.closed_loop.compute_node_live = Some(crate::closed_loop::ComputeNodeLiveSnapshot {
                node_id: "node-laptop4070".into(),
                reachable: true,
                tunnel_local_url: Some("http://127.0.0.1:45687".into()),
                heartbeat_rtt_ms: Some(1),
                ..Default::default()
            });
        }
        panel.section = Section::Models;
        panel.build(&mut cx, &backend.robotics);
        panel.section = Section::Train;
        panel.build(&mut cx, &backend.robotics);

        assert_eq!(panel.sim_vr_ui.cl_node_id_input.as_ref().unwrap().text(), "node-laptop4070");
        assert_eq!(panel.sim_vr_ui.cl_node_user_input.as_ref().unwrap().text(), "demo");
        assert_eq!(panel.sim_vr_ui.cl_node_host_input.as_ref().unwrap().text(), "127.0.0.1");
        assert_eq!(panel.sim_vr_ui.cl_node_port_input.as_ref().unwrap().text(), "22");
        assert_eq!(panel.sim_vr_ui.cl_node_key_path_input.as_ref().unwrap().text(), key_path);
        assert_eq!(panel.sim_vr_ui.cl_node_python_input.as_ref().unwrap().text(), "~/.venv-robotics/bin/python");
        assert_eq!(panel.sim_vr_ui.cl_url_input.as_ref().unwrap().text(), "http://127.0.0.1:45687");

        let rm_btn = panel.sim_vr_ui.btn_cl_node_remove.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &rm_btn);
        assert!(backend.pop_cl_intent().is_none());
        assert!(panel.root.modal(&cx, ids!(robotics_confirm)).is_open());
        let accept_btn = panel.root.widget(&cx, ids!(robotics_confirm_accept));
        click(&mut cx, &mut panel, &mut backend, &accept_btn);
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::DecommissionComputeNode {
                node_id,
                purge_work_history: false,
                ..
            }) if node_id == "node-laptop4070"
        ));
    }

    #[test]
    fn red_green_start_managed_sim_auto_select_syncs_scene_and_device() {
        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Capture);
        assert!(dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(
            &mut backend.robotics.resources
        ));
        assert!(panel.selected(Kind::Task).is_none());
        assert!(panel.selected(Kind::Scene).is_none());
        assert!(panel.selected(Kind::Device).is_none());

        let start_btn = panel.sim_vr_ui.btn_start_sim_env.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &start_btn);

        let task_ref = panel.selected(Kind::Task).expect("task auto-selected");
        let task = backend.robotics.resources.tasks.get(&task_ref.key()).unwrap();
        let scene = backend.robotics.resources.scenes.get(&task.scene.key()).unwrap();
        assert_eq!(panel.selected(Kind::Scene), Some(task.scene.clone()));
        assert_eq!(panel.selected(Kind::Device), Some(scene.principal_device.clone()));
        assert!(!panel.notice_error, "unexpected error notice: {}", panel.notice);
        assert!(matches!(
            backend.pop_orch_intent(),
            Some(UnifiedOrchIntent::StartManagedSimEnvironment { task_title, .. })
                if !task_title.is_empty()
        ));
    }

    #[test]
    fn red_green_r24_train_c3_and_node_disclosures_flip_arrow_and_collapse_legacy_footer() {
        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Train);
        panel.build(&mut cx, &backend.robotics);
        panel.sync_sim_vr_panel(&mut cx, &backend);

        assert!(!panel.sim_vr_ui.cl_c3_open);
        assert!(!panel.sim_vr_ui.cl_c3_body.as_ref().unwrap().visible());
        let c3_t = panel.sim_vr_ui.cl_c3_toggle.clone().unwrap();
        assert!(c3_t.text().starts_with("▸"));
        click(&mut cx, &mut panel, &mut backend, &c3_t);
        assert!(panel.sim_vr_ui.cl_c3_open);
        assert!(panel.sim_vr_ui.cl_c3_body.as_ref().unwrap().visible());
        assert!(c3_t.text().starts_with("▾"));

        let node_t = panel.sim_vr_ui.cl_node_manage_toggle.clone().unwrap();
        assert!(node_t.text().starts_with("▸"));
        click(&mut cx, &mut panel, &mut backend, &node_t);
        assert!(panel.sim_vr_ui.cl_node_manage_open);
        assert!(node_t.text().starts_with("▾"));

        let ctx = dorobot_studio_plugin::PanelContext {
            backend: &backend,
            language: dorobot_studio_core::i18n::Language::Chinese,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        };
        panel.sync(&mut cx, &ctx);
        assert!(!panel.root.widget(&cx, ids!(robotics_legacy_footer)).visible());
    }

    #[test]
    fn red_green_pr142_cancel_button_enabled_for_detached_remote_job() {
        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Train);
        {
            let mut rt = backend.runtime.lock().unwrap();
            rt.closed_loop.busy = false;
            rt.has_detached_remote_job = true;
        }
        panel.sync_sim_vr_panel(&mut cx, &backend);
        let cancel_btn = panel.sim_vr_ui.btn_cl_cancel.clone().unwrap();
        assert!(
            cancel_btn.borrow::<Button>().unwrap().enabled(),
            "cancel button must stay enabled when a detached remote job exists"
        );
        click(&mut cx, &mut panel, &mut backend, &cancel_btn);
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::CancelRemoteTraining)
        ));
    }

    #[test]
    fn red_green_pr142_decommission_per_node_job_and_resets_purge_toggle() {
        let (mut cx, mut panel, mut backend) = setup(Lab::Training, Section::Train);
        panel.build(&mut cx, &backend.robotics);
        // Open SSH compute node drawer so node controls are created.
        let node_t = panel.sim_vr_ui.cl_node_manage_toggle.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &node_t);
        panel.sim_vr_ui.cl_node_id_input.as_ref().unwrap().set_text(&mut cx, "gpu-target");
        {
            let mut rt = backend.runtime.lock().unwrap();
            rt.has_detached_remote_job = true;
            rt.detached_remote_job_node_id = Some("gpu-other".into());
        }
        // Toggle purge = true, then click remove for gpu-target: must NOT claim gpu-other's job.
        let purge_btn = panel.sim_vr_ui.btn_cl_node_purge_toggle.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &purge_btn);
        assert!(panel.sim_vr_ui.cl_node_purge_work_history);
        let rm_btn = panel.sim_vr_ui.btn_cl_node_remove.clone().unwrap();
        click(&mut cx, &mut panel, &mut backend, &rm_btn);
        let pending = panel.sim_vr_ui.pending_decommission.clone().unwrap();
        assert_eq!(pending.1, "gpu-target");
        assert!(!pending.2, "detached job on gpu-other must not mark gpu-target active");
        assert!(pending.3);
        let msg = panel.root.label(&cx, ids!(robotics_confirm_message)).text();
        assert!(!msg.contains("将一并取消"));

        // Cancelling modal clears pending_decommission AND resets purge toggle back to false.
        let cancel_btn = panel.root.widget(&cx, ids!(robotics_confirm_cancel));
        click(&mut cx, &mut panel, &mut backend, &cancel_btn);
        assert!(panel.sim_vr_ui.pending_decommission.is_none());
        assert!(!panel.sim_vr_ui.cl_node_purge_work_history);
        assert!(purge_btn.as_button().text().contains("保留远端历史"));

        // Accepting modal also resets purge toggle back to false and dispatches with purge=true.
        click(&mut cx, &mut panel, &mut backend, &purge_btn);
        click(&mut cx, &mut panel, &mut backend, &rm_btn);
        let accept_btn = panel.root.widget(&cx, ids!(robotics_confirm_accept));
        click(&mut cx, &mut panel, &mut backend, &accept_btn);
        assert!(!panel.sim_vr_ui.cl_node_purge_work_history);
        assert!(matches!(
            backend.pop_cl_intent(),
            Some(ClosedLoopIntent::DecommissionComputeNode { node_id, cancel_confirmed: false, purge_work_history: true, .. })
                if node_id == "gpu-target"
        ));
    }
}

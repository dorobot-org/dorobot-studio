//! Real G1 capture panel mounted inside `Training -> Capture` under `EnvironmentMode::Real`.
//!
//! Keeps `Sim` cards completely untouched while exposing all 4 migrated real-hardware
//! capabilities: real ARP/Zenoh endpoint wiring, `#127` REAL amber banner, P0-C/F-a/3s/5s
//! ARP safety chain, and Cloud task / Zenoh recorder / `KeptTake` / 4-slot previews / `LiveView`.

use crate::{
    closed_loop::EnvironmentMode,
    managed_services::ManagedServicePhase,
    real_teleop_ui::recover_hint::RecoverHint,
    style,
    task_lifecycle::{extract_task_spec, task_to_collection_task},
    workspace::{Kind, Lab, RoboticsPanel, Section},
};
use dorobot_studio_core::{
    api::{robotics::RoboticsSnapshot, Backend, Intent, TakeVerdict},
    guided_session::GuidedState,
    i18n::Language,
    real_teleop::controller::{RealCaptureController, RealEndpointConfig},
};
use makepad_widgets::*;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RealCaptureDriverMode {
    #[default]
    G1ArpZenoh,
    SerialDirectLeRobot,
}

#[derive(Default)]
pub(crate) struct RealCaptureUi {
    pub(crate) env_mode: EnvironmentMode,
    pub(crate) driver_mode: RealCaptureDriverMode,
    pub(crate) env_row: Option<WidgetRef>,
    pub(crate) btn_env_sim: Option<WidgetRef>,
    pub(crate) btn_env_real: Option<WidgetRef>,
    pub(crate) root_box: Option<WidgetRef>,
    amber_banner: Option<WidgetRef>,
    driver_row: Option<WidgetRef>,
    pub(crate) btn_driver_g1: Option<WidgetRef>,
    pub(crate) btn_driver_serial: Option<WidgetRef>,
    g1_cards_box: Option<WidgetRef>,
    serial_card: Option<WidgetRef>,
    serial_status_lbl: Option<WidgetRef>,
    serial_calib_banner: Option<WidgetRef>,
    pub(crate) btn_serial_open_calib: Option<WidgetRef>,
    pub(crate) btn_serial_sound_cues: Option<WidgetRef>,
    serial_cam_lbl: Option<WidgetRef>,
    serial_cam_imgs: [Option<WidgetRef>; 2],
    serial_joints_lbl: Option<WidgetRef>,
    serial_traces: [Option<WidgetRef>; 6],
    pub(crate) btn_serial_record: Option<WidgetRef>,
    pub(crate) btn_serial_save: Option<WidgetRef>,
    pub(crate) btn_serial_discard: Option<WidgetRef>,
    pub(crate) btn_serial_rerecord: Option<WidgetRef>,
    pub(crate) btn_serial_open_saved: Option<WidgetRef>,
    serial_review_lbl: Option<WidgetRef>,
    serial_film_imgs: [Option<WidgetRef>; 4],
    pub(crate) last_serial_recording: bool,
    pub(crate) last_serial_has_take: bool,
    pub(crate) last_serial_sound_cues: bool,
    pub(crate) last_serial_calibrated: bool,
    last_auto_driver_task_key: Option<String>,
    // Connection inputs (arp_token is strictly in-memory, never persisted)
    arp_ws_input: Option<WidgetRef>,
    arp_token_input: Option<WidgetRef>,
    zenoh_input: Option<WidgetRef>,
    robot_id_input: Option<WidgetRef>,
    device_id_input: Option<WidgetRef>,
    btn_connect: Option<WidgetRef>,
    btn_disconnect: Option<WidgetRef>,
    // ARP safety controls
    btn_claim_lease: Option<WidgetRef>,
    btn_stand_reset: Option<WidgetRef>,
    btn_enable_arm_sdk: Option<WidgetRef>,
    btn_return_arm: Option<WidgetRef>,
    btn_release_control: Option<WidgetRef>,
    safety_status_lbl: Option<WidgetRef>,
    countdown_lbl: Option<WidgetRef>,
    // Cloud task + Zenoh recorder controls
    task_summary_lbl: Option<WidgetRef>,
    btn_rec_start: Option<WidgetRef>,
    btn_rec_stop: Option<WidgetRef>,
    btn_rec_keep_upload: Option<WidgetRef>,
    btn_rec_discard: Option<WidgetRef>,
    btn_abandon_wait: Option<WidgetRef>,
    btn_retry_upload: Option<WidgetRef>,
    kept_take_lbl: Option<WidgetRef>,
    gesture_refusal_lbl: Option<WidgetRef>,
    btn_reconcile_cloud: Option<WidgetRef>,
    btn_open_reviewer: Option<WidgetRef>,
    reconcile_status_lbl: Option<WidgetRef>,
    btn_open_live_view: Option<WidgetRef>,
    live_view_status_lbl: Option<WidgetRef>,
    thumb_labels: [Option<WidgetRef>; 4],
    // Persistent in-memory connection state
    pub(crate) arp_ws_url: String,
    pub(crate) arp_token: String,
    pub(crate) zenoh_endpoint: String,
    pub(crate) robot_id: String,
    pub(crate) device_id: String,
    last_injected_task_key: Option<String>,
    last_auto_mode_task_key: Option<String>,
}

impl RealCaptureUi {
    pub(crate) fn clear_env_switcher(&mut self) {
        self.env_row = None;
        self.btn_env_sim = None;
        self.btn_env_real = None;
    }

    pub(crate) fn clear_panel_widgets(&mut self) {
        self.root_box = None;
        self.amber_banner = None;
        self.driver_row = None;
        self.btn_driver_g1 = None;
        self.btn_driver_serial = None;
        self.g1_cards_box = None;
        self.serial_card = None;
        self.serial_status_lbl = None;
        self.serial_calib_banner = None;
        self.btn_serial_open_calib = None;
        self.btn_serial_sound_cues = None;
        self.serial_cam_lbl = None;
        self.serial_cam_imgs = [None, None];
        self.serial_joints_lbl = None;
        self.serial_traces = [None, None, None, None, None, None];
        self.btn_serial_record = None;
        self.btn_serial_save = None;
        self.btn_serial_discard = None;
        self.btn_serial_rerecord = None;
        self.btn_serial_open_saved = None;
        self.serial_review_lbl = None;
        self.serial_film_imgs = [None, None, None, None];
        self.arp_ws_input = None;
        self.arp_token_input = None;
        self.zenoh_input = None;
        self.robot_id_input = None;
        self.device_id_input = None;
        self.btn_connect = None;
        self.btn_disconnect = None;
        self.btn_claim_lease = None;
        self.btn_stand_reset = None;
        self.btn_enable_arm_sdk = None;
        self.btn_return_arm = None;
        self.btn_release_control = None;
        self.safety_status_lbl = None;
        self.countdown_lbl = None;
        self.task_summary_lbl = None;
        self.btn_rec_start = None;
        self.btn_rec_stop = None;
        self.btn_rec_keep_upload = None;
        self.btn_rec_discard = None;
        self.btn_abandon_wait = None;
        self.btn_retry_upload = None;
        self.kept_take_lbl = None;
        self.gesture_refusal_lbl = None;
        self.btn_reconcile_cloud = None;
        self.btn_open_reviewer = None;
        self.reconcile_status_lbl = None;
        self.btn_open_live_view = None;
        self.live_view_status_lbl = None;
        self.thumb_labels = [None, None, None, None];
    }

    pub(crate) fn clear_widgets(&mut self) {
        self.clear_env_switcher();
        self.clear_panel_widgets();
    }

    #[cfg(test)]
    pub(crate) fn env_switcher_buttons(&self) -> (Option<WidgetRef>, Option<WidgetRef>, Option<WidgetRef>) {
        (
            self.env_row.clone(),
            self.btn_env_sim.clone(),
            self.btn_env_real.clone(),
        )
    }

    fn read_inputs(&mut self) {
        if let Some(w) = &self.arp_ws_input {
            self.arp_ws_url = w.text().trim().to_string();
        }
        if let Some(w) = &self.arp_token_input {
            self.arp_token = w.text().trim().to_string();
        }
        if let Some(w) = &self.zenoh_input {
            self.zenoh_endpoint = w.text().trim().to_string();
        }
        if let Some(w) = &self.robot_id_input {
            self.robot_id = w.text().trim().to_string();
        }
        if let Some(w) = &self.device_id_input {
            self.device_id = w.text().trim().to_string();
        }
    }
}

fn r_card(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Card{width:Fill height:Fit flow:Down padding:8 spacing:6}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn r_row(cx: &mut Cx, spacing: f64) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:Fill height:Fit flow:Right spacing:#(spacing) align:Align{y:0.5}}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn r_wrap(cx: &mut Cx, spacing: f64) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:Fill height:Fit flow:Right{wrap:true} spacing:#(spacing) align:Align{y:0.5}}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn r_btn(cx: &mut Cx, text: &str, primary: bool) -> WidgetRef {
    let b = cx.with_vm(|vm| {
        let v = if primary {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Primary{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
            })
        } else {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Action{width:Fit height:26 min_height:26 padding:Inset{left:8 right:8 top:0 bottom:0}}
            })
        };
        WidgetRef::script_from_value(vm, v)
    });
    b.set_text(cx, text);
    b
}

fn r_input(cx: &mut Cx, placeholder: &str, value: &str) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Input{width:Fill height:26}
        });
        WidgetRef::script_from_value(vm, v)
    });
    w.as_text_input().set_empty_text(cx, placeholder.to_string());
    if !value.is_empty() {
        w.set_text(cx, value);
    }
    w
}

fn r_banner(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.StatusBanner{width:Fill height:Fit padding:Inset{left:8 right:8 top:4 bottom:4}}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn r_clicked(slot: &Option<WidgetRef>, actions: &Actions) -> bool {
    slot.as_ref().is_some_and(|w| w.as_button().clicked(actions))
}

impl RoboticsPanel {
    pub(crate) fn capture_env_mode(&self) -> EnvironmentMode {
        self.real_capture_ui.env_mode
    }

    pub(crate) fn resolved_real_endpoints(
        &self,
        s: &RoboticsSnapshot,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let dev_cfg = self
            .selected(Kind::Task)
            .and_then(|r| s.resources.tasks.get(&r.key()))
            .and_then(|t| s.resources.scenes.get(&t.scene.key()))
            .and_then(|sc| s.resources.devices.get(&sc.principal_device.key()))
            .map(|d| &d.configuration);
        let from_dev = |key: &str| {
            dev_cfg
                .and_then(|c| c.get(key))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let arp_ws = if !self.real_capture_ui.arp_ws_url.trim().is_empty() {
            Some(self.real_capture_ui.arp_ws_url.trim().to_string())
        } else {
            from_dev("arp_ws_url")
        };
        let arp_tok = (!self.real_capture_ui.arp_token.trim().is_empty())
            .then(|| self.real_capture_ui.arp_token.trim().to_string());
        let zenoh = if !self.real_capture_ui.zenoh_endpoint.trim().is_empty() {
            Some(self.real_capture_ui.zenoh_endpoint.trim().to_string())
        } else {
            from_dev("zenoh_endpoint")
        };
        (arp_ws, arp_tok, zenoh)
    }

    pub(crate) fn sim_busy_for_mode_switch(&self) -> bool {
        let snap = self.runtime.orch_snapshot();
        snap.dsim_connected
            || snap.sim_loopback_active
            || matches!(
                snap.dsim_service.phase,
                ManagedServicePhase::Starting
                    | ManagedServicePhase::Probing
                    | ManagedServicePhase::Running
            )
            || snap.guided_state == GuidedState::Recording
    }

    pub(crate) fn try_switch_capture_env_mode(
        &mut self,
        cx: &mut Cx,
        target: EnvironmentMode,
    ) -> Result<(), String> {
        if self.real_capture_ui.env_mode == target {
            return Ok(());
        }
        match (self.real_capture_ui.env_mode, target) {
            (EnvironmentMode::Sim, EnvironmentMode::Real) => {
                if self.sim_busy_for_mode_switch() {
                    return Err(self
                        .tr(
                            "仿真环境仍在运行或录制中，请先停止仿真再切换至实机采集",
                            "Stop active Sim DSIM/recording before switching to Live Robot capture",
                        )
                        .into());
                }
            }
            (EnvironmentMode::Real, EnvironmentMode::Sim) => {
                let busy = self
                    .runtime
                    .with_real_capture(|rc| rc.is_busy_for_mode_switch())
                    || self.real_capture_ui.last_serial_recording
                    || self.real_capture_ui.last_serial_has_take;
                if busy {
                    return Err(self
                        .tr(
                            "实机仍持有租约/连接或存在未完结片段，请先释放并断开后再切回仿真",
                            "Release/disconnect Live Robot and resolve unfinished episodes before switching to Sim",
                        )
                        .into());
                }
            }
            _ => {}
        }
        self.real_capture_ui.env_mode = target;
        self.capture_mode_needs_reconcile = false;
        let is_sim = target == EnvironmentMode::Sim;
        dorobot_studio_core::real_teleop::set_real_capture_active(!is_sim);
        dorobot_studio_core::real_teleop::sync_host_simulation_mode(is_sim);
        dorobot_studio_core::real_teleop::set_capture_effective_sim_mode(Some(is_sim));
        self.apply_capture_env_visibility(cx);
        self.root.redraw(cx);
        Ok(())
    }

    pub(crate) fn apply_capture_env_visibility(&self, cx: &mut Cx) {
        let in_capture = self.section == Section::Capture;
        let is_real = in_capture && self.real_capture_ui.env_mode == EnvironmentMode::Real;
        if let Some(sim_box) = &self.sim_vr_ui.sim_mode_container {
            sim_box.set_visible(cx, !is_real);
        }
        if let Some(real_box) = &self.real_capture_ui.root_box {
            real_box.set_visible(cx, is_real);
        }
        if let Some(b) = &self.real_capture_ui.btn_env_sim {
            style::set_toggle_active(cx, b, !is_real);
        }
        if let Some(b) = &self.real_capture_ui.btn_env_real {
            style::set_toggle_active(cx, b, is_real);
        }
        self.root
            .widget(cx, ids!(robotics_real_estop_bar))
            .set_visible(cx, is_real);
        if self.lab == Lab::Training {
            dorobot_studio_core::real_teleop::set_real_capture_active(is_real);
        }
    }

    fn labeled_real_input(
        &self,
        cx: &mut Cx,
        parent: &WidgetRef,
        id: &str,
        label: &str,
        placeholder: &str,
        value: &str,
    ) -> WidgetRef {
        let row = r_row(cx, 6.0);
        let lbl = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.FieldLabel{width:104 max_lines:1 text_overflow:Ellipsis}
            });
            WidgetRef::script_from_value(vm, v)
        });
        lbl.set_text(cx, label);
        Self::append(cx, &row, &format!("{id}_lbl"), lbl);
        let inp = r_input(cx, placeholder, value);
        Self::append(cx, &row, id, inp.clone());
        Self::append(cx, parent, &format!("{id}_row"), row);
        inp
    }

    pub(crate) fn build_env_switcher(&mut self, cx: &mut Cx, parent: &WidgetRef) {
        self.real_capture_ui.clear_env_switcher();
        if self.section != Section::Capture {
            return;
        }
        let row = r_wrap(cx, 4.0);
        let sim_btn = r_btn(
            cx,
            self.tr("仿真 Sim (MuJoCo/DSIM)", "Sim (MuJoCo/DSIM)"),
            false,
        );
        style::set_toggle_active(
            cx,
            &sim_btn,
            self.real_capture_ui.env_mode == EnvironmentMode::Sim,
        );
        Self::append(cx, &row, "sim_vr_env_sim", sim_btn.clone());
        self.real_capture_ui.btn_env_sim = Some(sim_btn);
        let real_btn = r_btn(
            cx,
            self.tr("实机连接 (ARP+Zenoh)", "Live Robot (ARP+Zenoh)"),
            false,
        );
        style::set_toggle_active(
            cx,
            &real_btn,
            self.real_capture_ui.env_mode == EnvironmentMode::Real,
        );
        Self::append(cx, &row, "sim_vr_env_real", real_btn.clone());
        self.real_capture_ui.btn_env_real = Some(real_btn);
        Self::append(cx, parent, "sim_vr_env_row", row.clone());
        self.real_capture_ui.env_row = Some(row);
    }

    pub(crate) fn build_real_capture_panel(&mut self, cx: &mut Cx, parent: &WidgetRef) {
        let prev_mode = self.real_capture_ui.env_mode;
        self.real_capture_ui.clear_panel_widgets();
        self.real_capture_ui.env_mode = prev_mode;
        if self.section != Section::Capture {
            return;
        }
        let root = self.column(cx);

        // #127 REAL amber provenance banner (STATUS_WARN WCAG-verified tokens)
        let amber = r_banner(cx);
        Self::append(cx, &root, "real_amber_banner", amber.clone());
        self.real_capture_ui.amber_banner = Some(amber);

        // 2-way real capture driver selector: G1 ARP+Zenoh vs classic USB Serial direct LeRobot
        let d_row = r_wrap(cx, 4.0);
        let b_g1 = r_btn(cx, self.tr("G1 ARP+Zenoh 实机遥操", "G1 ARP+Zenoh"), false);
        Self::append(cx, &d_row, "real_driver_g1", b_g1.clone());
        self.real_capture_ui.btn_driver_g1 = Some(b_g1);
        let b_ser = r_btn(cx, self.tr("USB 串口臂直录 (LeRobot)", "USB Serial (LeRobot)"), false);
        Self::append(cx, &d_row, "real_driver_serial", b_ser.clone());
        self.real_capture_ui.btn_driver_serial = Some(b_ser);
        Self::append(cx, &root, "real_driver_row", d_row.clone());
        self.real_capture_ui.driver_row = Some(d_row);

        // Classic USB Serial direct LeRobot capture card (parity with `plugins/collection` RecordScreen)
        let scard = r_card(cx);
        scard.set_visible(cx, self.real_capture_ui.driver_mode == RealCaptureDriverMode::SerialDirectLeRobot);
        Self::label(
            cx,
            &scard,
            "serial_rec_title",
            self.tr("USB 串口臂直录（SO-100 / SO-101 · LeRobot）", "USB Serial Direct Capture (SO-100/101 · LeRobot)"),
            false,
        );
        self.real_capture_ui.serial_status_lbl = Some(Self::label(
            cx,
            &scard,
            "serial_status_lbl",
            self.tr("未连接串口套件 (WAIT_DEVICE)", "No serial rig connected (WAIT_DEVICE)"),
            true,
        ));
        let cal_b = r_banner(cx);
        cal_b.set_visible(cx, false);
        Self::append(cx, &scard, "serial_calib_banner", cal_b.clone());
        self.real_capture_ui.serial_calib_banner = Some(cal_b);
        let cal_row = r_wrap(cx, 4.0);
        let b_cal = r_btn(cx, self.tr("前往机器人 → 硬件标定", "Open Robot Calibration →"), false);
        Self::append(cx, &cal_row, "serial_btn_open_calib", b_cal.clone());
        self.real_capture_ui.btn_serial_open_calib = Some(b_cal);
        let b_snd = r_btn(cx, self.tr("声音提示：关", "Sound cues: OFF"), false);
        Self::append(cx, &cal_row, "serial_btn_sound_cues", b_snd.clone());
        self.real_capture_ui.btn_serial_sound_cues = Some(b_snd);
        Self::append(cx, &scard, "serial_calib_row", cal_row);
        self.real_capture_ui.serial_cam_lbl = Some(Self::label(
            cx,
            &scard,
            "serial_cam_lbl",
            self.tr("相机预览：未接入 (WAIT_DEVICE)", "Cameras: none (WAIT_DEVICE)"),
            true,
        ));
        let cam_row = r_wrap(cx, 6.0);
        for i in 0..2 {
            let img = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    Image{width:140 height:92 fit:ImageFit.Smallest visible:false}
                });
                WidgetRef::script_from_value(vm, v)
            });
            Self::append(cx, &cam_row, &format!("serial_cam_img_{i}"), img.clone());
            self.real_capture_ui.serial_cam_imgs[i] = Some(img);
        }
        Self::append(cx, &scard, "serial_cam_imgs_row", cam_row);
        self.real_capture_ui.serial_joints_lbl = Some(Self::label(
            cx,
            &scard,
            "serial_joints_lbl",
            self.tr("实时关节：连接机械臂后显示", "Live joints: connect a robot to read"),
            true,
        ));
        let trace_grid = self.column(cx);
        for i in 0..6 {
            let sp = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.Spark{width:Fill height:22 visible:false}
                });
                WidgetRef::script_from_value(vm, v)
            });
            Self::append(cx, &trace_grid, &format!("serial_trace_{i}"), sp.clone());
            self.real_capture_ui.serial_traces[i] = Some(sp);
        }
        Self::append(cx, &scard, "serial_traces_box", trace_grid);
        let sr_btns = r_wrap(cx, 4.0);
        let bs_rec = r_btn(cx, self.tr("开始录制", "Record"), true);
        Self::append(cx, &sr_btns, "serial_btn_record", bs_rec.clone());
        self.real_capture_ui.btn_serial_record = Some(bs_rec);
        let bs_save = r_btn(cx, self.tr("保存回合", "Save episode"), false);
        Self::append(cx, &sr_btns, "serial_btn_save", bs_save.clone());
        self.real_capture_ui.btn_serial_save = Some(bs_save);
        let bs_dis = r_btn(cx, self.tr("丢弃片段", "Discard take"), false);
        Self::append(cx, &sr_btns, "serial_btn_discard", bs_dis.clone());
        self.real_capture_ui.btn_serial_discard = Some(bs_dis);
        let bs_re = r_btn(cx, self.tr("重录", "Re-record"), false);
        Self::append(cx, &sr_btns, "serial_btn_rerecord", bs_re.clone());
        self.real_capture_ui.btn_serial_rerecord = Some(bs_re);
        let bs_open = r_btn(cx, self.tr("打开已保存数据集", "Open saved recording"), false);
        Self::append(cx, &sr_btns, "serial_btn_open_saved", bs_open.clone());
        self.real_capture_ui.btn_serial_open_saved = Some(bs_open);
        Self::append(cx, &scard, "serial_rec_btns", sr_btns);
        self.real_capture_ui.serial_review_lbl =
            Some(Self::label(cx, &scard, "serial_review_lbl", "", true));
        let film_row = r_wrap(cx, 4.0);
        for i in 0..4 {
            let img = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    Image{width:68 height:48 fit:ImageFit.Smallest visible:false}
                });
                WidgetRef::script_from_value(vm, v)
            });
            Self::append(cx, &film_row, &format!("serial_film_img_{i}"), img.clone());
            self.real_capture_ui.serial_film_imgs[i] = Some(img);
        }
        Self::append(cx, &scard, "serial_film_row", film_row);
        Self::append(cx, &root, "serial_real_record_card", scard.clone());
        self.real_capture_ui.serial_card = Some(scard);

        let g1_box = self.column(cx);
        g1_box.set_visible(cx, self.real_capture_ui.driver_mode == RealCaptureDriverMode::G1ArpZenoh);
        self.real_capture_ui.g1_cards_box = Some(g1_box.clone());

        // Card 1: Real G1 ARP + Zenoh connection
        let conn = r_card(cx);
        Self::label(
            cx,
            &conn,
            "real_conn_title",
            self.tr("实机连接配置 (ARP + Zenoh)", "Live Robot Connection (ARP + Zenoh)"),
            false,
        );
        let ws = self.real_capture_ui.arp_ws_url.clone();
        let tok = self.real_capture_ui.arp_token.clone();
        let zn = self.real_capture_ui.zenoh_endpoint.clone();
        let rid = self.real_capture_ui.robot_id.clone();
        let did = self.real_capture_ui.device_id.clone();
        self.real_capture_ui.arp_ws_input = Some(self.labeled_real_input(
            cx,
            &conn,
            "real_arp_ws_url",
            self.tr("ARP 地址", "ARP WS URL"),
            "wss://robot-gate:8765/v1",
            &ws,
        ));
        self.real_capture_ui.arp_token_input = Some(self.labeled_real_input(
            cx,
            &conn,
            "real_arp_token",
            "ARP Token",
            self.tr("仅内存，不落盘", "Memory only"),
            &tok,
        ));
        self.real_capture_ui.zenoh_input = Some(self.labeled_real_input(
            cx,
            &conn,
            "real_zenoh_ep",
            self.tr("Zenoh 端点", "Zenoh URL"),
            "tcp/192.168.123.10:7447",
            &zn,
        ));
        self.real_capture_ui.robot_id_input = Some(self.labeled_real_input(
            cx,
            &conn,
            "real_robot_id",
            "Robot ID",
            "g1-01",
            &rid,
        ));
        self.real_capture_ui.device_id_input = Some(self.labeled_real_input(
            cx,
            &conn,
            "real_device_id",
            "Device ID",
            "g1-01",
            &did,
        ));
        let conn_btns = r_wrap(cx, 4.0);
        let c_btn = r_btn(cx, self.tr("连接实机", "Connect Robot"), true);
        Self::append(cx, &conn_btns, "real_btn_connect", c_btn.clone());
        self.real_capture_ui.btn_connect = Some(c_btn);
        let d_btn = r_btn(cx, self.tr("断开连接", "Disconnect"), false);
        Self::append(cx, &conn_btns, "real_btn_disconnect", d_btn.clone());
        self.real_capture_ui.btn_disconnect = Some(d_btn);
        Self::append(cx, &conn, "real_conn_btns", conn_btns);
        Self::append(cx, &g1_box, "real_conn_card", conn);

        // Card 2: Real ARP Safety Chain
        let safe = r_card(cx);
        Self::label(
            cx,
            &safe,
            "real_safe_title",
            self.tr(
                "真机 ARP 安全控制链 (P0-C / 3s 撤回 / 5s 双步归位)",
                "Real ARP Safety Chain (P0-C / 3s Withdraw / 5s Handback)",
            ),
            false,
        );
        let s_lbl = Self::label(cx, &safe, "real_safe_status_lbl", "", true);
        self.real_capture_ui.safety_status_lbl = Some(s_lbl);
        let cd_lbl = Self::label(cx, &safe, "real_countdown_lbl", "", true);
        self.real_capture_ui.countdown_lbl = Some(cd_lbl);
        let s_btns = r_wrap(cx, 4.0);
        let b_claim = r_btn(cx, self.tr("获取租约", "Claim Lease"), false);
        Self::append(cx, &s_btns, "real_btn_claim", b_claim.clone());
        self.real_capture_ui.btn_claim_lease = Some(b_claim);
        let b_reset = r_btn(cx, self.tr("站立 / 复位", "Stand / Reset"), false);
        Self::append(cx, &s_btns, "real_btn_reset", b_reset.clone());
        self.real_capture_ui.btn_stand_reset = Some(b_reset);
        let b_enable = r_btn(cx, self.tr("启用机械臂控制", "Enable Arm Control"), true);
        Self::append(cx, &s_btns, "real_btn_enable_arm", b_enable.clone());
        self.real_capture_ui.btn_enable_arm_sdk = Some(b_enable);
        let b_ret = r_btn(cx, self.tr("交还机械臂", "Return arm"), false);
        Self::append(cx, &s_btns, "real_btn_return_arm", b_ret.clone());
        self.real_capture_ui.btn_return_arm = Some(b_ret);
        let b_rel = r_btn(cx, self.tr("释放控制(阻尼)", "Release Control"), false);
        Self::append(cx, &s_btns, "real_btn_release", b_rel.clone());
        self.real_capture_ui.btn_release_control = Some(b_rel);
        Self::append(cx, &safe, "real_safe_btns", s_btns);
        Self::label(
            cx,
            &safe,
            "real_damping_note",
            self.tr(
                "释放控制将使双臂进入阻尼模式自然下垂，请先托住或归位双臂。",
                "Releasing control puts arms into damping mode; support or return arms first.",
            ),
            true,
        );
        Self::append(cx, &g1_box, "real_safe_card", safe);

        // Card 3: Cloud Task + Onboard Zenoh Recorder + Previews + LiveView
        let rec = r_card(cx);
        Self::label(
            cx,
            &rec,
            "real_rec_title",
            self.tr(
                "机载 Zenoh 录制器 / 4 路预览 / 云端对账",
                "Onboard Zenoh Recorder / 4-Cam Previews / Cloud Reconcile",
            ),
            false,
        );
        let t_lbl = Self::label(cx, &rec, "real_task_summary", "", true);
        self.real_capture_ui.task_summary_lbl = Some(t_lbl);
        let r_btns = r_wrap(cx, 4.0);
        let b_start = r_btn(cx, self.tr("开始录制", "Start Ep"), true);
        Self::append(cx, &r_btns, "real_btn_rec_start", b_start.clone());
        self.real_capture_ui.btn_rec_start = Some(b_start);
        let b_stop = r_btn(cx, self.tr("停止录制", "Stop Ep"), false);
        Self::append(cx, &r_btns, "real_btn_rec_stop", b_stop.clone());
        self.real_capture_ui.btn_rec_stop = Some(b_stop);
        let b_up = r_btn(cx, self.tr("保留并上传云端", "Keep & Upload"), false);
        Self::append(cx, &r_btns, "real_btn_rec_upload", b_up.clone());
        self.real_capture_ui.btn_rec_keep_upload = Some(b_up);
        let b_dis = r_btn(cx, self.tr("丢弃重录", "Discard"), false);
        Self::append(cx, &r_btns, "real_btn_rec_discard", b_dis.clone());
        self.real_capture_ui.btn_rec_discard = Some(b_dis);
        let b_ab = r_btn(cx, self.tr("放弃等待", "Abandon Wait"), false);
        Self::append(cx, &r_btns, "real_btn_abandon_wait", b_ab.clone());
        self.real_capture_ui.btn_abandon_wait = Some(b_ab);
        let b_retry = r_btn(cx, self.tr("重试上传", "Retry Upload"), false);
        Self::append(cx, &r_btns, "real_btn_retry_upload", b_retry.clone());
        self.real_capture_ui.btn_retry_upload = Some(b_retry);
        Self::append(cx, &rec, "real_rec_btns", r_btns);

        self.real_capture_ui.kept_take_lbl =
            Some(Self::label(cx, &rec, "real_kept_take_lbl", "", true));
        self.real_capture_ui.gesture_refusal_lbl =
            Some(Self::label(cx, &rec, "real_gesture_refusal_lbl", "", true));

        let c_btns = r_wrap(cx, 4.0);
        let b_reconcile = r_btn(cx, self.tr("云端 4 维对账", "Cloud Reconcile"), false);
        Self::append(cx, &c_btns, "real_btn_reconcile", b_reconcile.clone());
        self.real_capture_ui.btn_reconcile_cloud = Some(b_reconcile);
        let b_rev = r_btn(cx, self.tr("打开 Cloud Reviewer", "Open Reviewer"), false);
        Self::append(cx, &c_btns, "real_btn_open_reviewer", b_rev.clone());
        self.real_capture_ui.btn_open_reviewer = Some(b_rev);
        let b_lv = r_btn(cx, self.tr("打开 LiveView 3D", "Open LiveView"), false);
        Self::append(cx, &c_btns, "real_btn_open_liveview", b_lv.clone());
        self.real_capture_ui.btn_open_live_view = Some(b_lv);
        Self::append(cx, &rec, "real_cloud_btns", c_btns);
        self.real_capture_ui.reconcile_status_lbl =
            Some(Self::label(cx, &rec, "real_reconcile_lbl", "", true));
        self.real_capture_ui.live_view_status_lbl =
            Some(Self::label(cx, &rec, "real_liveview_lbl", "", true));

        let thumb_row = r_wrap(cx, 4.0);
        for i in 0..4 {
            let tl = Self::label(cx, &thumb_row, &format!("real_thumb_lbl_{i}"), "—", true);
            self.real_capture_ui.thumb_labels[i] = Some(tl);
        }
        Self::append(cx, &rec, "real_thumb_row", thumb_row);
        Self::append(cx, &g1_box, "real_rec_card", rec);
        Self::append(cx, &root, "g1_real_cards_box", g1_box);

        Self::append(cx, parent, "real_capture_panel", root.clone());
        self.real_capture_ui.root_box = Some(root);
        self.apply_capture_env_visibility(cx);
    }

    pub(crate) fn sync_real_capture_panel(&mut self, cx: &mut Cx, backend: &dyn Backend) {
        let s = backend.robotics();
        if self.section != Section::Capture {
            self.root
                .widget(cx, ids!(robotics_real_estop_bar))
                .set_visible(cx, false);
            if self.lab == Lab::Training {
                dorobot_studio_core::real_teleop::set_real_capture_active(false);
            }
            return;
        }
        if let Some(snap) = s {
            if let Some(task) = self
                .selected(Kind::Task)
                .and_then(|r| snap.resources.tasks.get(&r.key()))
            {
                let key = task.meta.reference.key();
                let prof_l = task.contract.robot_profile.to_lowercase();
                if self.real_capture_ui.last_auto_driver_task_key.as_deref() != Some(&key) {
                    self.real_capture_ui.last_auto_driver_task_key = Some(key.clone());
                    if prof_l.contains("so100") || prof_l.contains("so101") {
                        self.real_capture_ui.driver_mode =
                            RealCaptureDriverMode::SerialDirectLeRobot;
                    } else if prof_l.contains("g1") {
                        self.real_capture_ui.driver_mode = RealCaptureDriverMode::G1ArpZenoh;
                    }
                }
                let is_real_task = task.contract.robot_profile.contains("_real");
                if is_real_task
                    && self.real_capture_ui.last_auto_mode_task_key.as_deref() != Some(&key)
                {
                    self.real_capture_ui.last_auto_mode_task_key = Some(key.clone());
                    if !self.sim_busy_for_mode_switch() {
                        let _ = self.try_switch_capture_env_mode(cx, EnvironmentMode::Real);
                    }
                }
                if self.real_capture_ui.last_injected_task_key.as_deref() != Some(&key) {
                    if let Some(scene) = snap.resources.scenes.get(&task.scene.key()) {
                        if let Some(dev) = snap.resources.devices.get(&scene.principal_device.key()) {
                            if let Ok(ctask) = task_to_collection_task(task, scene, dev) {
                                let (cloud_url, is_local_opt) = match extract_task_spec(task) {
                                    Some(sp) => match sp.source {
                                        crate::task_lifecycle::TaskSource::CloudClaimed {
                                            cloud_url,
                                            ..
                                        }
                                        | crate::task_lifecycle::TaskSource::CloudPublished {
                                            cloud_url,
                                            ..
                                        } => (Some(cloud_url), true),
                                        _ => (None, false),
                                    },
                                    None => (None, false),
                                };
                                let tok = (is_local_opt && !self.task_ui.cloud_token.is_empty())
                                    .then(|| self.task_ui.cloud_token.clone());
                                self.runtime
                                    .with_real_capture(|rc| rc.inject_task(ctask, cloud_url, tok));
                                if self.real_capture_ui.arp_ws_url.is_empty() {
                                    if let Some(ws) = dev
                                        .configuration
                                        .get("arp_ws_url")
                                        .and_then(serde_json::Value::as_str)
                                    {
                                        self.real_capture_ui.arp_ws_url = ws.to_string();
                                        if let Some(w) = &self.real_capture_ui.arp_ws_input {
                                            w.set_text(cx, ws);
                                        }
                                    }
                                }
                                if self.real_capture_ui.zenoh_endpoint.is_empty() {
                                    if let Some(zn) = dev
                                        .configuration
                                        .get("zenoh_endpoint")
                                        .and_then(serde_json::Value::as_str)
                                    {
                                        self.real_capture_ui.zenoh_endpoint = zn.to_string();
                                        if let Some(w) = &self.real_capture_ui.zenoh_input {
                                            w.set_text(cx, zn);
                                        }
                                    }
                                }
                                if self.real_capture_ui.device_id.is_empty() {
                                    if let Some(did) = dev
                                        .configuration
                                        .get("physical_device_id")
                                        .and_then(serde_json::Value::as_str)
                                    {
                                        self.real_capture_ui.device_id = did.to_string();
                                        self.real_capture_ui.robot_id = did.to_string();
                                        if let Some(w) = &self.real_capture_ui.device_id_input {
                                            w.set_text(cx, did);
                                        }
                                        if let Some(w) = &self.real_capture_ui.robot_id_input {
                                            w.set_text(cx, did);
                                        }
                                    }
                                }
                                self.real_capture_ui.last_injected_task_key = Some(key);
                            }
                        }
                    }
                }
            }
        }

        self.apply_capture_env_visibility(cx);
        let light = style::theme_key(cx, &self.root).0;
        let is_g1 = self.real_capture_ui.driver_mode == RealCaptureDriverMode::G1ArpZenoh;
        if let Some(b) = &self.real_capture_ui.btn_driver_g1 {
            style::set_toggle_active(cx, b, is_g1);
        }
        if let Some(b) = &self.real_capture_ui.btn_driver_serial {
            style::set_toggle_active(cx, b, !is_g1);
        }
        if let Some(g) = &self.real_capture_ui.g1_cards_box {
            g.set_visible(cx, is_g1);
        }
        if let Some(sc) = &self.real_capture_ui.serial_card {
            sc.set_visible(cx, !is_g1);
        }
        {
            let rec = backend.record();
            let wf = backend.workflow();
            self.real_capture_ui.last_serial_recording = rec.recording;
            self.real_capture_ui.last_serial_has_take = rec.last_take.is_some();
            self.real_capture_ui.last_serial_sound_cues = rec.sound_cues;
            self.real_capture_ui.last_serial_calibrated = wf.calibrated;
            if let Some(l) = &self.real_capture_ui.serial_status_lbl {
                let prof = if rec.profile_label.is_empty() {
                    self.tr("未配置套件", "No rig profile")
                } else {
                    rec.profile_label.as_str()
                };
                let task_lbl = if rec.task.is_empty() { "—" } else { rec.task.as_str() };
                let cal_lbl = if wf.calibrated {
                    self.tr("已标定", "Calibrated")
                } else {
                    self.tr("未标定 (WAIT_DEVICE)", "Uncalibrated (WAIT_DEVICE)")
                };
                l.set_text(
                    cx,
                    &format!(
                        "{prof} · {task_lbl} · {} · {} · {} {} · {} {} · {cal_lbl}",
                        rec.counter_label(),
                        rec.elapsed_label(),
                        self.tr("已保存", "Saved"),
                        rec.saved,
                        self.tr("已丢弃", "Discarded"),
                        rec.discarded
                    ),
                );
            }
            if let Some(cb) = &self.real_capture_ui.serial_calib_banner {
                cb.set_visible(cx, !wf.calibrated);
                if !wf.calibrated {
                    style::set_banner_tone(
                        cx,
                        cb,
                        self.tr(
                            "需先完成主从臂 6 关节标定再开始录制（点击下方前往机器人标定向导）",
                            "Calibrate the leader and follower joints before recording.",
                        ),
                        light,
                        2u8,
                    );
                }
            }
            if let Some(bs) = &self.real_capture_ui.btn_serial_sound_cues {
                bs.set_text(
                    cx,
                    if rec.sound_cues {
                        self.tr("声音提示：开", "Sound cues: ON")
                    } else {
                        self.tr("声音提示：关", "Sound cues: OFF")
                    },
                );
            }
            if let Some(cl) = &self.real_capture_ui.serial_cam_lbl {
                if rec.cameras.is_empty() {
                    cl.set_text(
                        cx,
                        self.tr("相机预览：未接入 (WAIT_DEVICE)", "Cameras: none (WAIT_DEVICE)"),
                    );
                } else {
                    cl.set_text(
                        cx,
                        &format!(
                            "{}: {}（已就绪 {}/{}）",
                            self.tr("相机", "Cameras"),
                            rec.cameras.join(", "),
                            rec.previews.len(),
                            rec.cameras.len()
                        ),
                    );
                }
            }
            for i in 0..2 {
                if let Some(img) = &self.real_capture_ui.serial_cam_imgs[i] {
                    let loaded = rec
                        .cameras
                        .get(i)
                        .and_then(|name| rec.previews.get(name))
                        .and_then(|path| std::fs::read(path).ok())
                        .map(|bytes| img.as_image().load_png_from_data(cx, &bytes).is_ok())
                        .unwrap_or(false);
                    img.set_visible(cx, loaded);
                }
            }
            if let Some(jl) = &self.real_capture_ui.serial_joints_lbl {
                if rec.joints.is_empty() {
                    jl.set_text(
                        cx,
                        self.tr(
                            "实时关节：连接机械臂后显示",
                            "Live joints: connect a robot to read",
                        ),
                    );
                } else {
                    let text = rec
                        .joints
                        .iter()
                        .take(6)
                        .map(|j| format!("{} {:.2}", j.name, j.value))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    jl.set_text(cx, &text);
                }
            }
            for i in 0..6 {
                if let Some(sp) = &self.real_capture_ui.serial_traces[i] {
                    if let Some(j) = rec.joints.get(i) {
                        sp.set_visible(cx, true);
                        let vals: Vec<f64> = j.history.iter().map(|&v| f64::from(v)).collect();
                        dorobot_ux::kit::SparkWidgetRefExt::as_spark(sp).set(
                            cx,
                            &vals,
                            Some(f64::from(j.value)),
                            (i % 6) as u8,
                            if light { 1.0 } else { 0.0 },
                        );
                    } else {
                        sp.set_visible(cx, false);
                    }
                }
            }
            let has_take = rec.last_take.is_some();
            if let Some(b) = &self.real_capture_ui.btn_serial_record {
                b.set_text(
                    cx,
                    if rec.recording {
                        self.tr("停止录制", "Stop")
                    } else {
                        self.tr("开始录制", "Record")
                    },
                );
                let can_rec = if rec.recording {
                    true
                } else {
                    wf.calibrated
                        && rec.ready_to_record
                        && !rec.profile_label.is_empty()
                        && !rec.busy
                        && !has_take
                };
                style::set_button_enabled(cx, b, can_rec);
            }
            let can_review = has_take && !rec.recording && !rec.busy;
            for btn in [
                &self.real_capture_ui.btn_serial_save,
                &self.real_capture_ui.btn_serial_discard,
                &self.real_capture_ui.btn_serial_rerecord,
            ] {
                if let Some(b) = btn {
                    style::set_button_enabled(cx, b, can_review);
                }
            }
            if let Some(rl) = &self.real_capture_ui.serial_review_lbl {
                if let Some(take) = &rec.last_take {
                    let verdict = match take.verdict {
                        TakeVerdict::ReadyToSave => self.tr("校验通过，可保存", "Ready to save"),
                        TakeVerdict::Warning => self.tr("存在警告，请核查", "Warning"),
                    };
                    let warn = if take.warnings.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", take.warnings.join("; "))
                    };
                    let no_thumb = if take.thumbnails.is_empty() {
                        self.tr(" · 无缩略图", " · No thumbnails")
                    } else {
                        ""
                    };
                    rl.set_text(cx, &format!("{verdict}{warn}{no_thumb}"));
                } else {
                    rl.set_text(cx, "");
                }
            }
            for i in 0..4 {
                if let Some(img) = &self.real_capture_ui.serial_film_imgs[i] {
                    let loaded = rec
                        .last_take
                        .as_ref()
                        .and_then(|t| t.thumbnails.get(i))
                        .and_then(|p| std::fs::read(p).ok())
                        .map(|bytes| img.as_image().load_png_from_data(cx, &bytes).is_ok())
                        .unwrap_or(false);
                    img.set_visible(cx, loaded);
                }
            }
        }
        let lang = if self.en {
            Language::English
        } else {
            Language::Chinese
        };
        if let Some(b) = &self.real_capture_ui.amber_banner {
            let banner_txt = match self.real_capture_ui.driver_mode {
                RealCaptureDriverMode::G1ArpZenoh => self.tr(
                    "REAL 实机 · ARP+Zenoh 遥操 · 活跃时显急停 (F12)",
                    "REAL MODE · ARP+Zenoh Live Robot Teleop · On-Demand E-STOP (F12)",
                ),
                RealCaptureDriverMode::SerialDirectLeRobot => self.tr(
                    "REAL 实机 · USB 串口臂直录 (SO-100/101) · 活跃时显急停 (F12)",
                    "REAL MODE · USB Serial Direct Capture (SO-100/101 · LeRobot) · On-Demand E-STOP (F12)",
                ),
            };
            style::set_banner_tone(cx, b, banner_txt, light, 2u8);
        }

        let now = Instant::now();
        let drawn_prompt = self
            .root
            .widget(cx, ids!(real_recover_hint))
            .borrow::<RecoverHint>()
            .and_then(|h| h.drawn_prompt());

        let (
            safety_line,
            release_stop_line,
            ctrl_status,
            recover_prompt,
            can_reset,
            can_enable,
            rem_ms,
            hb_confirming,
            can_hb,
            task_summary,
            kept_text,
            refusal_text,
            reconcile_text,
            lv_text,
            thumb_txts,
            has_reviewer,
        ) = self.runtime.with_real_capture(|rc| {
            let sl = rc.safety_line(lang, now);
            let rsl = rc.release_stop_line.clone();
            let cs = rc.control_status.clone();
            let rp = rc.active_recover_prompt(now);
            let cr = rc.can_stand_reset(drawn_prompt.as_deref(), now);
            let ce = rc.can_enable_teleop(now);
            let rm = rc.reset_countdown_remaining_ms(now);
            let hbc = rc.handback_confirming(now);
            let chb = rc.can_handback(now);
            let ts = rc
                .active_task
                .as_ref()
                .map(|t| {
                    let st_lbl = match rc.session.as_ref().map(|ss| ss.state()) {
                        Some(dorobot_studio_core::guided_session::GuidedState::Idle) => if self.en { "Idle" } else { "空闲" },
                        Some(dorobot_studio_core::guided_session::GuidedState::Recording) => if self.en { "Recording" } else { "录制中" },
                        Some(dorobot_studio_core::guided_session::GuidedState::Stopping) => if self.en { "Stopping" } else { "停止中" },
                        Some(dorobot_studio_core::guided_session::GuidedState::ReviewReady) => if self.en { "Review Ready" } else { "待审阅" },
                        Some(dorobot_studio_core::guided_session::GuidedState::Uploading) => if self.en { "Uploading" } else { "上传中" },
                        Some(dorobot_studio_core::guided_session::GuidedState::Uploaded) => if self.en { "Uploaded" } else { "已上传" },
                        Some(dorobot_studio_core::guided_session::GuidedState::Error) => if self.en { "Error" } else { "异常" },
                        None => if self.en { "Idle" } else { "未启动" },
                    };
                    format!(
                        "{} · {} · {}/{} ep · {}: {st_lbl}",
                        t.task_id,
                        t.scene,
                        t.completed_episodes,
                        t.target_episodes,
                        if self.en { "State" } else { "状态" },
                    )
                })
                .unwrap_or_else(|| if self.en { "No active task".into() } else { "当前无活动任务".into() });
            let kt = rc
                .kept_take
                .as_ref()
                .map(|k| {
                    format!(
                        "KeptTake: recover={}",
                        k.recover.as_deref().unwrap_or("-")
                    )
                })
                .or_else(|| {
                    rc.lost_take_episode_id
                        .as_ref()
                        .map(|id| format!("LostTake ACK timeout: {id}"))
                })
                .unwrap_or_default();
            let ref_t = rc.active_gesture_refusal(now).unwrap_or("").to_string();
            let rec_t = rc.reconcile_status.clone();
            let lv_t = rc
                .live_view_status()
                .map(|st| st.localized(lang))
                .unwrap_or_default();
            let mut t_txts = [String::new(), String::new(), String::new(), String::new()];
            let cams: Vec<String> = rc.thumbs.cameras().iter().take(4).cloned().collect();
            for (i, cam) in cams.iter().enumerate() {
                let hz = rc.thumbs.displayed_rate_hz(cam, now);
                t_txts[i] = format!("{cam}: {hz:.1}Hz");
            }
            let hr = !rc.reviewer_url().is_empty();
            (
                sl, rsl, cs, rp, cr, ce, rm, hbc, chb, ts, kt, ref_t, rec_t, lv_t, t_txts, hr,
            )
        });

        self.root
            .label(cx, ids!(real_safety_line))
            .set_text(cx, &safety_line);
        let rel_lbl = self.root.label(cx, ids!(real_release_stop_line));
        rel_lbl.set_visible(cx, !release_stop_line.is_empty());
        rel_lbl.set_text(cx, &release_stop_line);
        let ctrl_status_display = if self.en {
            ctrl_status.as_str()
        } else {
            match ctrl_status.as_str() {
                "E-STOP latched locally (no active gateway link)" => {
                    "急停已本地锁存（当前无活跃网关连接）"
                }
                "E-stop requested. Waiting for the robot to confirm…" => {
                    "已请求急停，等待机器人确认…"
                }
                "Sending E-stop over Zenoh…" => "正在通过 Zenoh 发送急停指令…",
                other => other,
            }
        };
        self.root
            .label(cx, ids!(real_control_status))
            .set_text(cx, ctrl_status_display);
        if let Some(mut rh) = self
            .root
            .widget(cx, ids!(real_recover_hint))
            .borrow_mut::<RecoverHint>()
        {
            rh.show(cx, recover_prompt.as_deref());
        }
        if let Some(ref p) = recover_prompt {
            self.root.label(cx, ids!(real_recover_hint_text)).set_text(
                cx,
                &if self.en {
                    format!("Recovery prompt {p}: click E-STOP after this line renders to re-confirm")
                } else {
                    format!("恢复提示 {p}：此行渲染完成后点击急停重新确认，再点站立/复位")
                },
            );
        }

        if let Some(l) = &self.real_capture_ui.safety_status_lbl {
            l.set_text(cx, &safety_line);
        }
        if let Some(l) = &self.real_capture_ui.countdown_lbl {
            if rem_ms > 0 {
                l.set_text(
                    cx,
                    &format!("{} {:.1}s", self.tr("复位倒计时", "Reset countdown"), rem_ms as f64 / 1000.0),
                );
            } else {
                l.set_text(cx, "");
            }
        }
        if let Some(b) = &self.real_capture_ui.btn_stand_reset {
            b.as_button().set_enabled(cx, can_reset);
        }
        if let Some(b) = &self.real_capture_ui.btn_enable_arm_sdk {
            b.as_button().set_enabled(cx, can_enable);
        }
        if let Some(b) = &self.real_capture_ui.btn_return_arm {
            b.as_button().set_enabled(cx, can_hb || hb_confirming);
            b.set_text(
                cx,
                if hb_confirming {
                    self.tr("确认交还机械臂 (5s)", "Confirm return arm (5s)")
                } else {
                    self.tr("交还机械臂", "Return arm")
                },
            );
        }
        if let Some(l) = &self.real_capture_ui.task_summary_lbl {
            l.set_text(cx, &task_summary);
        }
        if let Some(l) = &self.real_capture_ui.kept_take_lbl {
            l.set_text(cx, &kept_text);
        }
        if let Some(l) = &self.real_capture_ui.gesture_refusal_lbl {
            l.set_text(cx, &refusal_text);
        }
        if let Some(l) = &self.real_capture_ui.reconcile_status_lbl {
            l.set_text(cx, &reconcile_text);
        }
        if let Some(l) = &self.real_capture_ui.live_view_status_lbl {
            l.set_text(cx, &lv_text);
        }
        if let Some(b) = &self.real_capture_ui.btn_open_reviewer {
            b.as_button().set_enabled(cx, has_reviewer);
        }
        for (i, slot) in self.real_capture_ui.thumb_labels.iter().enumerate() {
            if let Some(l) = slot {
                l.set_text(
                    cx,
                    if thumb_txts[i].is_empty() {
                        "—"
                    } else {
                        &thumb_txts[i]
                    },
                );
            }
        }
    }

    pub(crate) fn handle_real_capture_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        if self.section != Section::Capture {
            return false;
        }
        if r_clicked(&self.real_capture_ui.btn_env_sim, actions) {
            if let Err(err) = self.try_switch_capture_env_mode(cx, EnvironmentMode::Sim) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_env_real, actions) {
            if let Err(err) = self.try_switch_capture_env_mode(cx, EnvironmentMode::Real) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if self.real_capture_ui.env_mode != EnvironmentMode::Real {
            return false;
        }
        if r_clicked(&self.real_capture_ui.btn_driver_g1, actions) {
            if self.real_capture_ui.last_serial_recording
                || self.real_capture_ui.last_serial_has_take
            {
                self.notice = self
                    .tr(
                        "串口录制中或有待保存片段，请先保存或丢弃后再切换驱动",
                        "Save or discard the active serial take before switching driver mode.",
                    )
                    .into();
                self.notice_error = true;
                return true;
            }
            self.real_capture_ui.driver_mode = RealCaptureDriverMode::G1ArpZenoh;
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_driver_serial, actions) {
            if self
                .runtime
                .with_real_capture(|rc| rc.is_busy_for_mode_switch())
            {
                self.notice = self
                    .tr(
                        "G1 ARP 实机会话活跃中，请先释放控制并断开后再切换驱动",
                        "Release/disconnect active G1 ARP session before switching driver mode.",
                    )
                    .into();
                self.notice_error = true;
                return true;
            }
            self.real_capture_ui.driver_mode = RealCaptureDriverMode::SerialDirectLeRobot;
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_serial_open_calib, actions) {
            dorobot_studio_core::real_teleop::open_robot_hw_calibration();
            dorobot_studio_core::real_teleop::open_robot_hw_calibration_tab();
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_serial_sound_cues, actions) {
            let next = !self.real_capture_ui.last_serial_sound_cues;
            self.pending_backend_intents
                .push(Intent::SetSoundCues(next));
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_serial_record, actions) {
            if self.real_capture_ui.last_serial_recording {
                self.pending_backend_intents.push(Intent::RecordStop);
            } else if !self.real_capture_ui.last_serial_calibrated {
                self.notice = self
                    .tr(
                        "请先前往「机器人 → 硬件标定与镜像」完成 6 关节标定后再录制",
                        "Calibrate joints in Robots -> Calibrate & Mirror before recording.",
                    )
                    .into();
                self.notice_error = true;
            } else {
                self.pending_backend_intents.push(Intent::RecordStart);
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_serial_save, actions) {
            self.pending_backend_intents.push(Intent::SaveEpisode);
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_serial_discard, actions) {
            self.pending_backend_intents.push(Intent::DiscardLast);
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_serial_rerecord, actions) {
            self.pending_backend_intents.push(Intent::ReRecord);
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_serial_open_saved, actions) {
            dorobot_studio_core::real_teleop::request_open_data_workspace();
            self.pending_backend_intents.push(Intent::OpenSavedRecording);
            return true;
        }
        let now = Instant::now();
        if r_clicked(&self.real_capture_ui.btn_connect, actions) {
            self.real_capture_ui.read_inputs();
            let cfg = RealEndpointConfig {
                arp_ws_url: self.real_capture_ui.arp_ws_url.clone(),
                arp_token: self.real_capture_ui.arp_token.clone(),
                zenoh_endpoint: self.real_capture_ui.zenoh_endpoint.clone(),
                robot_id: self.real_capture_ui.robot_id.clone(),
                device_id: self.real_capture_ui.device_id.clone(),
            };
            if let Err(err) = self.runtime.with_real_capture(|rc| rc.connect(cfg, now)) {
                self.notice = err;
                self.notice_error = true;
            } else {
                self.notice = self.tr("正在连接实机…", "Connecting to Live Robot…").into();
                self.notice_error = false;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_disconnect, actions) {
            if let Err(err) = self.runtime.with_real_capture(RealCaptureController::disconnect) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_claim_lease, actions) {
            if let Err(err) = self.runtime.with_real_capture(RealCaptureController::claim_lease) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_stand_reset, actions) {
            let drawn = self
                .root
                .widget(cx, ids!(real_recover_hint))
                .borrow::<RecoverHint>()
                .and_then(|h| h.drawn_prompt());
            if let Err(err) = self
                .runtime
                .with_real_capture(|rc| rc.stand_reset(drawn.as_deref(), now))
            {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_enable_arm_sdk, actions) {
            if let Err(err) = self.runtime.with_real_capture(|rc| rc.enable_arm_sdk(now)) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_return_arm, actions) {
            if let Err(err) = self.runtime.with_real_capture(|rc| rc.return_arm(now)) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_release_control, actions) {
            if let Err(err) = self.runtime.with_real_capture(|rc| rc.release_control(now)) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_rec_start, actions) {
            if let Err(err) = self.runtime.with_real_capture(|rc| rc.start_episode(false, now)) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_rec_stop, actions) {
            if let Err(err) = self.runtime.with_real_capture(|rc| rc.stop_episode(now)) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_rec_keep_upload, actions) {
            if let Err(err) = self.runtime.with_real_capture(|rc| rc.keep_and_upload(now)) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_rec_discard, actions) {
            if let Err(err) = self.runtime.with_real_capture(|rc| rc.discard_episode(now)) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_abandon_wait, actions) {
            self.runtime.with_real_capture(RealCaptureController::abandon_wait);
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_retry_upload, actions) {
            if let Err(err) = self.runtime.with_real_capture(|rc| rc.retry_upload(now)) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_reconcile_cloud, actions) {
            if let Err(err) = self
                .runtime
                .with_real_capture(RealCaptureController::start_reconcile_cloud_records)
            {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_open_reviewer, actions) {
            let url = self.runtime.with_real_capture(|rc| rc.reviewer_url());
            if !url.is_empty() {
                #[cfg(target_os = "windows")]
                let _ = std::process::Command::new("cmd")
                    .args(["/C", "start", "", &url])
                    .spawn();
                #[cfg(target_os = "macos")]
                let _ = std::process::Command::new("open").arg(&url).spawn();
                #[cfg(all(unix, not(target_os = "macos")))]
                let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
            }
            return true;
        }
        if r_clicked(&self.real_capture_ui.btn_open_live_view, actions) {
            if let Err(err) = self.runtime.with_real_capture(RealCaptureController::open_live_view) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        false
    }

    #[allow(dead_code)]
    pub(crate) fn is_training_lab(&self) -> bool {
        self.lab == Lab::Training
    }
}

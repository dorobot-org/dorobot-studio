//! M3 Task Data Browser, Multi-Modal Playback, Non-Destructive Curation & Materialized Release UI.

use super::*;
use crate::anim_timeline::{AnimTimelineAction, AnimTimelineBar};
use crate::closed_loop::{ClosedLoopIntent, EnvironmentMode};
use crate::curation::cloud_sync::{
    compute_sync_state, format_lease_locked_banner, ActiveLeaseHandle, ConflictChoice,
    PendingEditConflict, UploadItemStatus, UploadQueueItem, UploadQueueState, LEASE_TTL_MS,
};
use crate::curation::{
    batch_auto_trim_idle, batch_disable_failed_tags, discover_local_datasets,
    load_or_init_overlay, map_observation_state_to_movable_joints,
    render_curation_joint_curves_rgb8, save_overlay_sidecar, CurationOverlay, DiscoveredDataset,
    EpisodeMedia, MaterializedReleaseBuilder, PreTrainQaInspector, PreTrainQaReport, QaSeverity,
    SubstepMarker, SubstepStatus, UnifiedEpisodeMediaReader, STANDARD_QUALITY_TAGS,
};
use dorobot_studio_core::api::robotics::robot_assets::{self, robot::Robot, robot_view::RobotView};
use crate::help_cards::HelpTopic;
use dorobot_studio_core::collection_task_client::{
    CloudEpisodeMeta, CloudTaskError, CommitEditsRequest, CommitEditsResponse,
    DatasetLeaseInfo, EpisodeEditPatch, UploadEpisodeReceipt,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CurationSourceTab {
    #[default]
    Local,
    Cloud,
}

enum CurationCloudResult {
    Uploaded {
        idx: usize,
        result: Result<UploadEpisodeReceipt, CloudTaskError>,
    },
    Pulled {
        dataset_id: String,
        revision: u64,
        active_lease: Option<DatasetLeaseInfo>,
        episodes: Vec<CloudEpisodeMeta>,
    },
    LeaseAcquired(Result<DatasetLeaseInfo, CloudTaskError>),
    Committed {
        dataset_id: String,
        sent_edits: Vec<EpisodeEditPatch>,
        result: Result<CommitEditsResponse, CloudTaskError>,
    },
    PullFailed(CloudTaskError),
}

#[derive(Default)]
pub(super) struct CurationUi {
    // Persistent state across rebuilds
    source_tab: CurationSourceTab,
    datasets: Vec<DiscoveredDataset>,
    selected_ds_idx: Option<usize>,
    filter_mode: u8, // 0=all, 1=enabled, 2=disabled, 3=flagged
    search_query: String,
    overlay: Option<CurationOverlay>,
    reader_root: Option<PathBuf>,
    loaded_ep_media: Option<EpisodeMedia>,
    selected_ep_idx: Option<u64>,
    current_frame: usize,
    playing: bool,
    playback_speed: f64,
    playhead_frame_f64: f64,
    was_playing_before_scrub: bool,
    last_play_step: Option<Instant>,
    qa_report: Option<PreTrainQaReport>,
    last_materialized_dir: Option<PathBuf>,
    last_cam_cache_keys: [String; 3],
    // G38 3D URDF curation replay
    loaded_robot_profile: Option<String>,
    robot_preview_rx: Option<Receiver<(String, Result<Robot, String>)>>,
    robot_foot_offset_z: f32,
    last_curves_sig: String,
    // Track C cloud sync / upload queue / lease / conflict state
    upload_queue: UploadQueueState,
    last_enqueued_sim_ep: Option<(PathBuf, u64)>,
    cloud_dataset_id: String,
    cloud_base_rev: u64,
    cloud_remote_rev: u64,
    cloud_episodes: Vec<CloudEpisodeMeta>,
    dirty_episode_indices: BTreeSet<u64>,
    server_bumped_episodes: BTreeSet<u64>,
    active_lease: Option<ActiveLeaseHandle>,
    lease_locked_holder: Option<String>,
    pending_conflict: Option<PendingEditConflict>,
    cloud_in_flight: Option<Receiver<CurationCloudResult>>,
    // Mounted widgets
    btn_source_local: Option<WidgetRef>,
    btn_source_cloud: Option<WidgetRef>,
    btn_back_to_task: Option<WidgetRef>,
    sync_badge: Option<WidgetRef>,
    lease_banner: Option<WidgetRef>,
    cloud_ds_input: Option<WidgetRef>,
    btn_cloud_pull: Option<WidgetRef>,
    btn_upload_queue: Option<WidgetRef>,
    upload_queue_list_lbl: Option<WidgetRef>,
    btn_commit_cloud: Option<WidgetRef>,
    conflict_modal: Option<WidgetRef>,
    conflict_left_lbl: Option<WidgetRef>,
    conflict_right_lbl: Option<WidgetRef>,
    btn_conflict_keep_local: Option<WidgetRef>,
    btn_conflict_accept_cloud: Option<WidgetRef>,
    ds_pick: Option<WidgetRef>,
    btn_ds_refresh: Option<WidgetRef>,
    btn_help_qa: Option<WidgetRef>,
    ds_summary_lbl: Option<WidgetRef>,
    search_input: Option<WidgetRef>,
    filter_btns: [Option<WidgetRef>; 4],
    ep_list_box: Option<WidgetRef>,
    ep_row_btns: Vec<(WidgetRef, u64)>,
    ep_row_sig: String,
    btn_batch_trim: Option<WidgetRef>,
    btn_batch_disable_failed: Option<WidgetRef>,
    btn_batch_reset: Option<WidgetRef>,
    ep_editor_lbl: Option<WidgetRef>,
    ep_editor_controls_box: Option<WidgetRef>,
    btn_toggle_enable: Option<WidgetRef>,
    btn_trim_in: Option<WidgetRef>,
    btn_trim_out: Option<WidgetRef>,
    btn_trim_reset: Option<WidgetRef>,
    btn_add_substep: Option<WidgetRef>,
    substep_summary_lbl: Option<WidgetRef>,
    tag_btns: BTreeMap<String, WidgetRef>,
    note_input: Option<WidgetRef>,
    btn_save_overlay: Option<WidgetRef>,
    btn_run_qa: Option<WidgetRef>,
    qa_banner: Option<WidgetRef>,
    qa_detail_lbl: Option<WidgetRef>,
    release_id_input: Option<WidgetRef>,
    btn_materialize: Option<WidgetRef>,
    btn_go_train: Option<WidgetRef>,
}

impl CurationUi {
    fn clear_widgets(&mut self) {
        self.btn_source_local = None;
        self.btn_source_cloud = None;
        self.btn_back_to_task = None;
        self.sync_badge = None;
        self.lease_banner = None;
        self.cloud_ds_input = None;
        self.btn_cloud_pull = None;
        self.btn_upload_queue = None;
        self.upload_queue_list_lbl = None;
        self.btn_commit_cloud = None;
        self.conflict_modal = None;
        self.conflict_left_lbl = None;
        self.conflict_right_lbl = None;
        self.btn_conflict_keep_local = None;
        self.btn_conflict_accept_cloud = None;
        self.ds_pick = None;
        self.btn_ds_refresh = None;
        self.btn_help_qa = None;
        self.ds_summary_lbl = None;
        self.search_input = None;
        self.filter_btns = [None, None, None, None];
        self.ep_list_box = None;
        self.ep_row_btns.clear();
        self.ep_row_sig.clear();
        self.btn_batch_trim = None;
        self.btn_batch_disable_failed = None;
        self.btn_batch_reset = None;
        self.ep_editor_lbl = None;
        self.ep_editor_controls_box = None;
        self.btn_toggle_enable = None;
        self.btn_trim_in = None;
        self.btn_trim_out = None;
        self.btn_trim_reset = None;
        self.btn_add_substep = None;
        self.substep_summary_lbl = None;
        self.tag_btns.clear();
        self.note_input = None;
        self.btn_save_overlay = None;
        self.btn_run_qa = None;
        self.qa_banner = None;
        self.qa_detail_lbl = None;
        self.release_id_input = None;
        self.btn_materialize = None;
        self.btn_go_train = None;
    }

    #[cfg(test)]
    pub(super) fn loaded_ep_media_len(&self) -> Option<usize> {
        self.loaded_ep_media.as_ref().map(|e| e.frames.len())
    }

    #[cfg(test)]
    pub(super) fn current_frame_idx(&self) -> usize {
        self.current_frame
    }

    #[cfg(test)]
    pub(super) fn playback_speed_val(&self) -> f64 {
        self.playback_speed
    }

    #[cfg(test)]
    pub(super) fn active_trim_range(&self) -> Option<(u64, u64)> {
        let ep_idx = self.selected_ep_idx?;
        let cur = self.overlay.as_ref()?.episodes.get(&ep_idx)?;
        Some((cur.trim_start_frame, cur.trim_end_frame))
    }
}

pub(crate) fn localize_materialize_error(err: &str, en: bool) -> String {
    if en {
        return err.to_string();
    }
    let trimmed = err.trim();
    if let Some(rest) = trimmed.strip_prefix("Pre-train QA gate failed: ") {
        return format!("训练前数据质检未通过：{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("Refusing to overwrite non-empty release directory: ") {
        return format!("目标锁定发布版目录非空，拒绝覆盖：{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("Refusing to materialize release inside raw dataset directory: ") {
        return format!("禁止在原始采集目录内生成发布版：{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("Unsupported robot profile_id: ") {
        return format!("暂不支持的机器人本体 Profile：{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("Overlay validation failed: ") {
        return format!("标注剪辑清单校验失败：{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("Post-materialize QA failed: ") {
        return format!("锁定发布版生成后复检未通过：{rest}");
    }
    trimmed.to_string()
}

fn c_card(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Card{width:Fill height:Fit flow:Down padding:14 spacing:8}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn c_row(cx: &mut Cx, spacing: f64) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:Fill height:Fit flow:Right spacing:#(spacing) align:Align{y:0.5}}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn c_wrap_row(cx: &mut Cx, spacing: f64) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:Fill height:Fit flow:Right{wrap:true} spacing:#(spacing) align:Align{y:0.5}}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn c_btn(cx: &mut Cx, text: &str, fit: bool) -> WidgetRef {
    let b = cx.with_vm(|vm| {
        let v = if fit {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Action{width:Fit height:26 min_height:26 padding:Inset{left:7 right:7 top:0 bottom:0}}
            })
        } else {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Action{width:Fill height:26 min_height:26 padding:Inset{left:6 right:6 top:0 bottom:0}}
            })
        };
        WidgetRef::script_from_value(vm, v)
    });
    b.set_text(cx, text);
    b
}

fn c_primary_btn(cx: &mut Cx, text: &str) -> WidgetRef {
    let b = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Primary{width:Fill}
        });
        WidgetRef::script_from_value(vm, v)
    });
    b.set_text(cx, text);
    b
}

fn c_help_btn(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.HelpBtn{}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

pub(crate) fn format_dataset_picker_label(d: &DiscoveredDataset, max_chars: usize) -> String {
    let prefix = if d.is_latest { "⚡ Latest · " } else { "" };
    let ov = if d.has_overlay { " [ov]" } else { "" };
    let suffix = format!(" ({}ep/{}f){ov}", d.total_episodes, d.total_frames);
    let full = format!("{prefix}{}{suffix}", d.dataset_id);
    if full.chars().count() <= max_chars {
        return full;
    }
    let reserved = prefix.chars().count() + suffix.chars().count() + 1;
    let id_budget = max_chars.saturating_sub(reserved).max(8);
    let id_chars: Vec<char> = d.dataset_id.chars().collect();
    if id_chars.len() <= id_budget {
        return full;
    }
    let head = (id_budget * 3 / 5).max(4);
    let tail = id_budget.saturating_sub(head).max(3).min(id_chars.len().saturating_sub(head));
    let shortened: String = id_chars[..head]
        .iter()
        .chain(std::iter::once(&'…'))
        .chain(id_chars[id_chars.len() - tail..].iter())
        .collect();
    format!("{prefix}{shortened}{suffix}")
}

fn c_clicked(w: &Option<WidgetRef>, actions: &Actions) -> bool {
    w.as_ref().is_some_and(|b| b.as_button().clicked(actions))
}

pub(crate) fn resolve_capture_slot_keys<V>(
    sources: &BTreeMap<String, V>,
) -> [Option<String>; 3] {
    const HEAD_ALIASES: &[&str] = &[
        "observation.images.head_rgb",
        "observation.images.head",
        "observation.images.front_rgb",
        "observation.images.front",
        "observation.images.cam_high",
    ];
    const LEFT_ALIASES: &[&str] = &[
        "observation.images.left_wrist_rgb",
        "observation.images.left_wrist",
        "observation.images.cam_left_wrist",
    ];
    const RIGHT_ALIASES: &[&str] = &[
        "observation.images.right_wrist_rgb",
        "observation.images.right_wrist",
        "observation.images.cam_right_wrist",
    ];
    let mut slots: [Option<String>; 3] = [None, None, None];
    for (slot_idx, aliases) in [HEAD_ALIASES, LEFT_ALIASES, RIGHT_ALIASES]
        .into_iter()
        .enumerate()
    {
        for &alias in aliases {
            if sources.contains_key(alias) {
                slots[slot_idx] = Some(alias.to_string());
                break;
            }
        }
    }
    if slots[0].is_none() {
        if let Some(first_unmatched) = sources
            .keys()
            .find(|k| slots.iter().all(|s| s.as_deref() != Some(k.as_str())))
        {
            slots[0] = Some(first_unmatched.clone());
        }
    }
    slots
}

impl RoboticsPanel {
    pub(super) fn build_curation_ui(
        &mut self,
        cx: &mut Cx,
        parent: &WidgetRef,
        timeline: &WidgetRef,
    ) {
        self.curation_ui.clear_widgets();
        if self.section != Section::Data {
            return;
        }

        let panel = self.column(cx);
        Self::append(cx, parent, "curation_panel", panel.clone());

        if self.lab == Lab::Training && self.selected(Kind::Task).is_some() {
            let back_btn = c_btn(cx, self.tr("← 返回任务概览", "← Back to Task"), false);
            Self::append(cx, &panel, "curation_btn_back_to_task", back_btn.clone());
            self.curation_ui.btn_back_to_task = Some(back_btn);
        }

        // 0. Source Tabs + 4-State Sync Badge + TTL Lease Banner + Upload Queue
        let sync_card = c_card(cx);
        let src_row = c_wrap_row(cx, 4.0);
        let tab_loc = c_btn(cx, self.tr("本地数据", "Local Data"), true);
        let tab_cld = c_btn(cx, self.tr("云端在线质检", "Cloud Curation"), true);
        Self::append(cx, &src_row, "curation_source_tab_local", tab_loc.clone());
        Self::append(cx, &src_row, "curation_source_tab_cloud", tab_cld.clone());
        self.curation_ui.btn_source_local = Some(tab_loc);
        self.curation_ui.btn_source_cloud = Some(tab_cld);
        Self::append(cx, &sync_card, "curation_source_row", src_row);

        let sync_badge = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.StatusBanner{width:Fill height:Fit padding:Inset{left:8 right:8 top:4 bottom:4}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &sync_card, "curation_sync_badge", sync_badge.clone());
        self.curation_ui.sync_badge = Some(sync_badge);

        let lease_banner = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.StatusBanner{width:Fill height:Fit padding:Inset{left:8 right:8 top:4 bottom:4}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        lease_banner.set_visible(cx, false);
        Self::append(cx, &sync_card, "curation_lease_banner", lease_banner.clone());
        self.curation_ui.lease_banner = Some(lease_banner);

        let cld_row = c_row(cx, 4.0);
        let cld_inp = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Input{width:Fill height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        cld_inp
            .as_text_input()
            .set_empty_text(cx, self.tr("云端数据集 ID", "Cloud dataset ID").into());
        cld_inp.set_text(cx, &self.curation_ui.cloud_dataset_id);
        Self::append(cx, &cld_row, "curation_cloud_dataset_input", cld_inp.clone());
        self.curation_ui.cloud_ds_input = Some(cld_inp);
        let pull_btn = c_btn(cx, self.tr("拉取云端", "Pull Cloud"), true);
        Self::append(cx, &cld_row, "curation_btn_cloud_sync", pull_btn.clone());
        self.curation_ui.btn_cloud_pull = Some(pull_btn);
        Self::append(cx, &sync_card, "curation_cloud_row", cld_row);

        let q_row = c_wrap_row(cx, 4.0);
        let up_btn = c_btn(cx, self.tr("上传待传队列", "Upload Queue"), true);
        let commit_btn = c_btn(cx, self.tr("提交编辑到云端", "Commit Edits to Cloud"), true);
        Self::append(cx, &q_row, "curation_btn_upload_queue", up_btn.clone());
        Self::append(cx, &q_row, "curation_btn_commit_cloud", commit_btn.clone());
        self.curation_ui.btn_upload_queue = Some(up_btn);
        self.curation_ui.btn_commit_cloud = Some(commit_btn);
        Self::append(cx, &sync_card, "curation_queue_row", q_row);

        let q_list = Self::label(
            cx,
            &sync_card,
            "curation_upload_queue_list",
            self.tr("待传队列为空", "Upload queue empty"),
            true,
        );
        self.curation_ui.upload_queue_list_lbl = Some(q_list);

        // Side-by-side 409 E_EDIT_CONFLICT resolution card
        let conflict_card = c_card(cx);
        conflict_card.set_visible(cx, self.curation_ui.pending_conflict.is_some());
        Self::label(
            cx,
            &conflict_card,
            "curation_conflict_title",
            self.tr("⇅ 检测到版本冲突，请选择保留版本", "⇅ Edit Conflict — Choose Version"),
            false,
        );
        let c_cols = c_row(cx, 6.0);
        let left_lbl = Self::label(cx, &c_cols, "conflict_card_left_local", "", true);
        let right_lbl = Self::label(cx, &c_cols, "conflict_card_right_cloud", "", true);
        self.curation_ui.conflict_left_lbl = Some(left_lbl);
        self.curation_ui.conflict_right_lbl = Some(right_lbl);
        Self::append(cx, &conflict_card, "conflict_cards_row", c_cols);
        let c_btns = c_wrap_row(cx, 4.0);
        let keep_loc = c_btn(cx, self.tr("保留本地并重提", "Keep Local & Retry"), true);
        let acc_cld = c_btn(cx, self.tr("接受云端版本", "Accept Cloud"), true);
        Self::append(cx, &c_btns, "conflict_btn_keep_local", keep_loc.clone());
        Self::append(cx, &c_btns, "conflict_btn_accept_cloud", acc_cld.clone());
        self.curation_ui.btn_conflict_keep_local = Some(keep_loc);
        self.curation_ui.btn_conflict_accept_cloud = Some(acc_cld);
        Self::append(cx, &conflict_card, "conflict_btn_row", c_btns);
        Self::append(cx, &sync_card, "curation_conflict_modal", conflict_card.clone());
        self.curation_ui.conflict_modal = Some(conflict_card);
        Self::append(cx, &panel, "curation_sync_card", sync_card);

        // 1. Dataset selector card (Latest pinned first)
        let ds_card = c_card(cx);
        let hdr = c_row(cx, 6.0);
        let title = Self::label(
            cx,
            &hdr,
            "curation_title",
            self.tr("数据质检与训练前体检", "Data Curation & Pre-Train QA"),
            false,
        );
        let _ = title;
        let refresh = c_btn(cx, self.tr("刷新", "Refresh"), true);
        Self::append(cx, &hdr, "curation_ds_refresh", refresh.clone());
        self.curation_ui.btn_ds_refresh = Some(refresh);
        let help_qa = c_help_btn(cx);
        Self::append(cx, &hdr, "curation_help_qa", help_qa.clone());
        self.curation_ui.btn_help_qa = Some(help_qa);
        Self::append(cx, &ds_card, "curation_hdr", hdr);

        let pick_row = c_row(cx, 4.0);
        let pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:Fill height:28}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &pick_row, "curation_ds_pick", pick.clone());
        self.curation_ui.ds_pick = Some(pick);
        Self::append(cx, &ds_card, "curation_pick_row", pick_row);

        let summary = Self::label(
            cx,
            &ds_card,
            "curation_ds_summary",
            self.tr("未发现本地 LeRobot 数据集", "No local LeRobot dataset found"),
            true,
        );
        self.curation_ui.ds_summary_lbl = Some(summary);
        Self::append(cx, &panel, "curation_ds_card", ds_card);

        // 2. Episode browser & batch actions
        let ep_card = c_card(cx);
        let search = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Input{width:Fill height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        search
            .as_text_input()
            .set_empty_text(cx, self.tr("搜索片段 / 标签 / 备注", "Search ep / tag / note").into());
        search.set_text(cx, &self.curation_ui.search_query);
        Self::append(cx, &ep_card, "curation_search", search.clone());
        self.curation_ui.search_input = Some(search);

        let filt_row = c_wrap_row(cx, 3.0);
        for (idx, (zh, en)) in [
            ("全部", "All"),
            ("启用", "Enabled"),
            ("禁用", "Disabled"),
            ("异常", "Flagged"),
        ]
        .into_iter()
        .enumerate()
        {
            let fb = c_btn(cx, self.tr(zh, en), true);
            Self::append(cx, &filt_row, &format!("curation_filter_{idx}"), fb.clone());
            self.curation_ui.filter_btns[idx] = Some(fb);
        }
        Self::append(cx, &ep_card, "curation_filter_row", filt_row);

        let ep_list = self.column(cx);
        Self::append(cx, &ep_card, "curation_ep_list", ep_list.clone());
        self.curation_ui.ep_list_box = Some(ep_list);

        let batch_row = c_wrap_row(cx, 4.0);
        let b_trim = c_btn(cx, self.tr("一键预裁首尾静止段", "Auto-Trim Idle"), true);
        let b_dis = c_btn(cx, self.tr("禁用含失败标签", "Disable Failed"), true);
        let b_rst = c_btn(cx, self.tr("重置裁切", "Reset Trims"), true);
        Self::append(cx, &batch_row, "curation_batch_trim", b_trim.clone());
        Self::append(cx, &batch_row, "curation_batch_disable", b_dis.clone());
        Self::append(cx, &batch_row, "curation_batch_reset", b_rst.clone());
        self.curation_ui.btn_batch_trim = Some(b_trim);
        self.curation_ui.btn_batch_disable_failed = Some(b_dis);
        self.curation_ui.btn_batch_reset = Some(b_rst);
        Self::append(cx, &ep_card, "curation_batch_row", batch_row);
        Self::append(cx, &panel, "curation_ep_card", ep_card);

        // 3. Episode non-destructive editor card (contextual — controls hidden when unselected)
        let ed_card = c_card(cx);
        let ed_lbl = Self::label(
            cx,
            &ed_card,
            "curation_ep_editor_lbl",
            self.tr("在上方列表点选一条回合以查看/标注详情", "Select an episode above to view/annotate details"),
            true,
        );
        self.curation_ui.ep_editor_lbl = Some(ed_lbl);
        let ed_controls = self.column(cx);
        ed_controls.set_visible(cx, self.curation_ui.selected_ep_idx.is_some());
        Self::append(cx, &ed_card, "curation_ed_controls", ed_controls.clone());
        self.curation_ui.ep_editor_controls_box = Some(ed_controls.clone());

        let trim_row = c_wrap_row(cx, 4.0);
        let b_en = c_btn(cx, self.tr("启用/禁用 (E)", "Enable/Disable (E)"), true);
        let b_in = c_btn(cx, self.tr("设为起点 (I)", "Trim In (I)"), true);
        let b_out = c_btn(cx, self.tr("设为终点 (O)", "Trim Out (O)"), true);
        let b_trst = c_btn(cx, self.tr("恢复全段", "Full Range"), true);
        Self::append(cx, &trim_row, "curation_toggle_enable", b_en.clone());
        Self::append(cx, &trim_row, "curation_trim_in", b_in.clone());
        Self::append(cx, &trim_row, "curation_trim_out", b_out.clone());
        Self::append(cx, &trim_row, "curation_trim_reset", b_trst.clone());
        self.curation_ui.btn_toggle_enable = Some(b_en);
        self.curation_ui.btn_trim_in = Some(b_in);
        self.curation_ui.btn_trim_out = Some(b_out);
        self.curation_ui.btn_trim_reset = Some(b_trst);
        Self::append(cx, &ed_controls, "curation_trim_row", trim_row);

        let sub_row = c_row(cx, 4.0);
        let b_sub = c_btn(cx, self.tr("+ 标记子步骤", "+ Substep"), true);
        Self::append(cx, &sub_row, "curation_add_substep", b_sub.clone());
        self.curation_ui.btn_add_substep = Some(b_sub);
        let sub_lbl = Self::label(cx, &sub_row, "curation_substep_lbl", "—", true);
        self.curation_ui.substep_summary_lbl = Some(sub_lbl);
        Self::append(cx, &ed_controls, "curation_substep_row", sub_row);

        let tag_row = c_wrap_row(cx, 3.0);
        for tag in STANDARD_QUALITY_TAGS {
            let tb = c_btn(cx, &style::localize_quality_tag(tag, self.en), true);
            Self::append(cx, &tag_row, &format!("curation_tag_{tag}"), tb.clone());
            self.curation_ui.tag_btns.insert(tag.to_string(), tb);
        }
        Self::append(cx, &ed_controls, "curation_tag_row", tag_row);

        let note_inp = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Input{width:Fill height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        note_inp
            .as_text_input()
            .set_empty_text(cx, self.tr("备注（仅写入筛选标记，不改原始文件）", "Note (curation marks only)").into());
        Self::append(cx, &ed_controls, "curation_note_input", note_inp.clone());
        self.curation_ui.note_input = Some(note_inp);

        let save_ov = c_btn(cx, self.tr("保存筛选标记", "Save Curation Marks"), false);
        Self::append(cx, &ed_controls, "curation_save_overlay", save_ov.clone());
        self.curation_ui.btn_save_overlay = Some(save_ov);
        Self::append(cx, &panel, "curation_ed_card", ed_card);

        // 4. Pre-Train QA & Materialize card
        let qa_card = c_card(cx);
        let run_qa = c_btn(cx, self.tr("运行训练前体检 (9 项 QA)", "Run Pre-Train QA (9 Checks)"), false);
        Self::append(cx, &qa_card, "curation_run_qa", run_qa.clone());
        self.curation_ui.btn_run_qa = Some(run_qa);

        let qa_banner = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.StatusBanner{}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &qa_card, "curation_qa_banner", qa_banner.clone());
        self.curation_ui.qa_banner = Some(qa_banner);

        let qa_detail = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Caption{width:Fill max_lines:10 text_overflow:Ellipsis}
            });
            WidgetRef::script_from_value(vm, v)
        });
        qa_detail.set_text(cx, self.tr("尚未运行体检", "QA not run yet"));
        Self::append(cx, &qa_card, "curation_qa_detail", qa_detail.clone());
        self.curation_ui.qa_detail_lbl = Some(qa_detail);

        let rel_inp = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Input{width:Fill height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        rel_inp
            .as_text_input()
            .set_empty_text(cx, self.tr("发布版 ID（留空自动生成）", "Release ID (blank = auto)").into());
        Self::append(cx, &qa_card, "curation_release_id", rel_inp.clone());
        self.curation_ui.release_id_input = Some(rel_inp);

        let mat_btn = c_primary_btn(
            cx,
            self.tr("导出锁定发布版", "Export Locked Release"),
        );
        Self::append(cx, &qa_card, "curation_materialize", mat_btn.clone());
        self.curation_ui.btn_materialize = Some(mat_btn);

        let go_train = c_btn(cx, self.tr("前往训练 →", "Go to Train →"), false);
        go_train.set_visible(cx, self.curation_ui.last_materialized_dir.is_some());
        Self::append(cx, &qa_card, "curation_go_train", go_train.clone());
        self.curation_ui.btn_go_train = Some(go_train);
        Self::append(cx, &panel, "curation_qa_card", qa_card);
        let _ = timeline;
    }

    fn refresh_curation_datasets(&mut self, cx: &mut Cx, data_root: &Path) {
        let hint = self.runtime.orch_snapshot().last_saved_dataset_root;
        let list = discover_local_datasets(data_root, hint.as_deref());
        let labels: Vec<String> = if list.is_empty() {
            vec![self.tr("（无本地数据集）", "(No local datasets)").to_string()]
        } else {
            list.iter()
                .map(|d| format_dataset_picker_label(d, 32))
                .collect()
        };
        if let Some(pick) = &self.curation_ui.ds_pick {
            pick.as_drop_down().set_labels(cx, labels);
        }
        self.curation_ui.datasets = list;
        if !self.curation_ui.datasets.is_empty() {
            let idx = self
                .curation_ui
                .selected_ds_idx
                .filter(|&i| i < self.curation_ui.datasets.len())
                .unwrap_or(0);
            self.select_curation_dataset(cx, data_root, idx);
        } else {
            self.curation_ui.selected_ds_idx = None;
            self.curation_ui.overlay = None;
            self.curation_ui.loaded_ep_media = None;
            self.curation_ui.selected_ep_idx = None;
        }
    }

    fn select_curation_dataset(&mut self, cx: &mut Cx, data_root: &Path, idx: usize) {
        let Some(ds_info) = self.curation_ui.datasets.get(idx).cloned() else {
            return;
        };
        self.curation_ui.selected_ds_idx = Some(idx);
        if let Some(pick) = &self.curation_ui.ds_pick {
            pick.as_drop_down().set_selected_item(cx, idx);
        }
        match UnifiedEpisodeMediaReader::open(&ds_info.root) {
            Ok(reader) => {
                match load_or_init_overlay(data_root, &ds_info.dataset_id, &ds_info.root, reader.dataset()) {
                    Ok(ov) => {
                        let first_ep = ov.episodes.keys().next().copied();
                        self.curation_ui.overlay = Some(ov);
                        self.curation_ui.reader_root = Some(ds_info.root.clone());
                        self.curation_ui.qa_report = None;
                        self.curation_ui.ep_row_sig.clear();
                        if let Some(ep) = first_ep {
                            self.load_curation_episode(&reader, ep);
                        } else {
                            self.curation_ui.loaded_ep_media = None;
                            self.curation_ui.selected_ep_idx = None;
                        }
                    }
                    Err(e) => {
                        self.notice = format!("Overlay load failed: {e}");
                        self.notice_error = true;
                    }
                }
            }
            Err(e) => {
                self.notice = format!("Dataset open failed: {e}");
                self.notice_error = true;
            }
        }
    }

    fn load_curation_episode(&mut self, reader: &UnifiedEpisodeMediaReader, ep_idx: u64) {
        match reader.load_episode_media(ep_idx) {
            Ok(ep) => {
                let start = self
                    .curation_ui
                    .overlay
                    .as_ref()
                    .and_then(|o| o.episodes.get(&ep_idx))
                    .map(|c| c.trim_start_frame as usize)
                    .unwrap_or(0);
                self.curation_ui.selected_ep_idx = Some(ep_idx);
                let init_f = start.min(ep.frames.len().saturating_sub(1));
                self.curation_ui.current_frame = init_f;
                self.curation_ui.playhead_frame_f64 = init_f as f64;
                self.curation_ui.loaded_ep_media = Some(ep);
                self.curation_ui.playing = false;
                self.curation_ui.last_play_step = None;
                self.curation_ui.last_cam_cache_keys = [String::new(), String::new(), String::new()];
                if let Some(inp) = &self.curation_ui.note_input {
                    let _ = inp;
                }
            }
            Err(e) => {
                self.notice = format!("Episode load failed: {e}");
                self.notice_error = true;
            }
        }
    }

    fn poll_curation_cloud(&mut self, cx: &mut Cx) {
        let Some(rx) = self.curation_ui.cloud_in_flight.as_ref() else {
            return;
        };
        let msg = match rx.try_recv() {
            Ok(m) => {
                self.curation_ui.cloud_in_flight = None;
                m
            }
            Err(TryRecvError::Disconnected) => {
                self.curation_ui.cloud_in_flight = None;
                return;
            }
            Err(TryRecvError::Empty) => return,
        };
        match msg {
            CurationCloudResult::Uploaded { idx, result } => match result {
                Ok(receipt) => {
                    let ep_idx = self
                        .curation_ui
                        .upload_queue
                        .items
                        .get(idx)
                        .map(|i| i.episode_index);
                    self.curation_ui.upload_queue.mark_uploaded(idx, &receipt);
                    if let Some(ep) = ep_idx {
                        self.curation_ui.dirty_episode_indices.remove(&ep);
                    }
                    self.curation_ui.cloud_remote_rev =
                        self.curation_ui.cloud_remote_rev.max(receipt.dataset_revision);
                    self.curation_ui.cloud_base_rev = self.curation_ui.cloud_remote_rev;
                    self.notice = format!(
                        "{}: rev-{}",
                        self.tr("片段已上传", "Episode uploaded"),
                        receipt.dataset_revision
                    );
                    self.notice_error = false;
                }
                Err(e) => {
                    self.curation_ui.upload_queue.mark_failed(idx, e.to_string());
                    self.notice = format!("[{}] {e}", e.contract().error_code);
                    self.notice_error = true;
                }
            },
            CurationCloudResult::Pulled {
                dataset_id,
                revision,
                active_lease,
                episodes,
            } => {
                self.curation_ui.cloud_dataset_id = dataset_id;
                self.curation_ui.cloud_remote_rev = revision;
                if self.curation_ui.dirty_episode_indices.is_empty() {
                    self.curation_ui.cloud_base_rev = revision;
                }
                self.curation_ui.server_bumped_episodes = episodes
                    .iter()
                    .filter(|e| e.episode_revision > self.curation_ui.cloud_base_rev)
                    .map(|e| e.episode_index)
                    .collect();
                self.curation_ui.cloud_episodes = episodes;
                let me = self.cloud_session.current_subject().unwrap_or("");
                self.curation_ui.lease_locked_holder = active_lease
                    .as_ref()
                    .filter(|l| l.holder_subject != me)
                    .map(|l| l.holder_subject.clone());
                self.notice_error = false;
                let ds_for_lease = self.curation_ui.cloud_dataset_id.clone();
                let need_lease = self.curation_ui.lease_locked_holder.is_none()
                    && !ds_for_lease.is_empty()
                    && self
                        .curation_ui
                        .active_lease
                        .as_ref()
                        .is_none_or(|l| l.dataset_id != ds_for_lease);
                if need_lease {
                    if let Ok(client) = self.resolve_active_cloud_client() {
                        let (tx, rx) = mpsc::channel();
                        self.curation_ui.cloud_in_flight = Some(rx);
                        thread::spawn(move || {
                            let res = client.acquire_dataset_lease(&ds_for_lease, None, LEASE_TTL_MS);
                            let _ = tx.send(CurationCloudResult::LeaseAcquired(res));
                        });
                    }
                }
            }
            CurationCloudResult::PullFailed(e) => {
                self.notice = format!("[{}] {e}", e.contract().error_code);
                self.notice_error = true;
            }
            CurationCloudResult::LeaseAcquired(Ok(lease)) => {
                self.curation_ui.lease_locked_holder = None;
                self.curation_ui.cloud_remote_rev =
                    self.curation_ui.cloud_remote_rev.max(lease.dataset_revision);
                self.curation_ui.active_lease = Some(ActiveLeaseHandle {
                    dataset_id: lease.dataset_id,
                    lease_id: lease.lease_id,
                    holder_subject: lease.holder_subject,
                    expires_at_ms: lease.expires_at_ms,
                    last_heartbeat: Instant::now(),
                });
            }
            CurationCloudResult::LeaseAcquired(Err(CloudTaskError::EditLocked {
                holder_subject,
                ..
            })) => {
                self.curation_ui.lease_locked_holder = Some(holder_subject.clone());
                self.notice = format_lease_locked_banner(&holder_subject, self.en);
                self.notice_error = true;
            }
            CurationCloudResult::LeaseAcquired(Err(e)) => {
                self.notice = format!("[{}] {e}", e.contract().error_code);
                self.notice_error = true;
            }
            CurationCloudResult::Committed {
                dataset_id,
                sent_edits,
                result,
            } => match result {
                Ok(resp) => {
                    self.curation_ui.cloud_base_rev = resp.revision;
                    self.curation_ui.cloud_remote_rev = resp.revision;
                    self.curation_ui.dirty_episode_indices.clear();
                    self.curation_ui.server_bumped_episodes.clear();
                    self.curation_ui.pending_conflict = None;
                    self.notice = if resp.auto_merged {
                        format!(
                            "{} (rev-{})",
                            self.tr("云端已自动无冲突合并", "Auto-merged edits on Cloud"),
                            resp.revision
                        )
                    } else {
                        format!(
                            "{} (rev-{})",
                            self.tr("编辑已同步至云端", "Edits committed to Cloud"),
                            resp.revision
                        )
                    };
                    self.notice_error = false;
                }
                Err(CloudTaskError::EditConflict(payload)) => {
                    let conflict_ids: BTreeSet<u64> = payload
                        .conflicting_episodes
                        .iter()
                        .map(|c| c.episode_index)
                        .collect();
                    let non_conflicting: Vec<EpisodeEditPatch> = sent_edits
                        .into_iter()
                        .filter(|e| !conflict_ids.contains(&e.episode_index))
                        .collect();
                    self.curation_ui.cloud_remote_rev = payload.server_revision;
                    self.curation_ui.pending_conflict = Some(PendingEditConflict::new(
                        dataset_id,
                        *payload,
                        non_conflicting,
                    ));
                    self.notice = self
                        .tr("⇅ 检测到版本冲突，请在卡片中二选一解决", "⇅ Version conflict detected")
                        .into();
                    self.notice_error = true;
                }
                Err(CloudTaskError::EditLocked { holder_subject, .. }) => {
                    self.curation_ui.lease_locked_holder = Some(holder_subject.clone());
                    self.notice = format_lease_locked_banner(&holder_subject, self.en);
                    self.notice_error = true;
                }
                Err(e) => {
                    self.notice = format!("[{}] {e}", e.contract().error_code);
                    self.notice_error = true;
                }
            },
        }
        self.root.redraw(cx);
    }

    fn poll_curation_robot_preview(&mut self, cx: &mut Cx, light: bool) {
        let Some(rx) = self.curation_ui.robot_preview_rx.as_ref() else {
            return;
        };
        let (profile, res) = match rx.try_recv() {
            Ok(pair) => {
                self.curation_ui.robot_preview_rx = None;
                pair
            }
            Err(TryRecvError::Disconnected) => {
                self.curation_ui.robot_preview_rx = None;
                return;
            }
            Err(TryRecvError::Empty) => return,
        };
        if self.curation_ui.loaded_robot_profile.as_deref() != Some(profile.as_str()) {
            return;
        }
        let Ok(robot) = res else {
            return;
        };
        let vp = self.root.widget(cx, ids!(curation_robot_viewport));
        let mut foot_offset_z = 0.0f32;
        if let Some(mut rv) = vp.borrow_mut::<RobotView>() {
            rv.set_robot(cx, robot);
            let min_z = rv.robot().map(|r| r.bounds_world().0.z).unwrap_or(0.0);
            foot_offset_z = if min_z < -0.05 { -min_z } else { 0.0 };
            rv.set_grid_y(-0.002);
            rv.set_base_pose(cx, [0.0, 0.0, foot_offset_z], [0.0, 0.0, 0.0, 1.0]);
            if let Some((bmin, bmax)) = rv.robot().map(|r| r.bounds_world()) {
                rv.focus_world_bounds(cx, [bmin.x, bmin.y, bmin.z], [bmax.x, bmax.y, bmax.z]);
            }
        }
        self.curation_ui.robot_foot_offset_z = foot_offset_z;
        self.apply_curation_viewport_theme(cx, light);
        vp.redraw(cx);
        self.root.redraw(cx);
    }

    fn apply_curation_viewport_theme(&self, cx: &mut Cx, light: bool) {
        let mut vp = self.root.widget(cx, ids!(curation_robot_viewport));
        if !vp.is_empty() {
            if light {
                script_apply_eval!(cx, vp, {sky_horizon:#xE1E3E6 sky_zenith:#xE7E9EC ground_color:#xD0D3D8 ground2_color:#xC4C8CE grid_color:#x8A919B});
            } else {
                script_apply_eval!(cx, vp, {sky_horizon:#x252A32 sky_zenith:#x1D2229 ground_color:#x343B45 ground2_color:#x2D333D grid_color:#x596574});
            }
        }
        let mut strip = self.root.widget(cx, ids!(curation_curves_strip));
        if !strip.is_empty() {
            if light {
                script_apply_eval!(cx, strip, {draw_bg+:{color:#xF6F8FB}});
            } else {
                script_apply_eval!(cx, strip, {draw_bg+:{color:#x14181E}});
            }
        }
    }

    fn ensure_curation_robot_loading(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let profile_id = self
            .curation_ui
            .loaded_ep_media
            .as_ref()
            .map(|e| e.profile_id.clone())
            .filter(|p| !p.trim().is_empty())
            .or_else(|| {
                self.curation_ui
                    .selected_ds_idx
                    .and_then(|i| self.curation_ui.datasets.get(i))
                    .map(|d| d.profile_id.clone())
                    .filter(|p| !p.trim().is_empty())
            })
            .unwrap_or_else(|| self.runtime.orch_snapshot().profile_id);
        if profile_id.trim().is_empty() {
            return;
        }
        let vp_has_robot = self
            .root
            .widget(cx, ids!(curation_robot_viewport))
            .borrow::<RobotView>()
            .is_some_and(|rv| rv.robot().is_some());
        if self.curation_ui.loaded_robot_profile.as_deref() == Some(profile_id.as_str())
            && (vp_has_robot || self.curation_ui.robot_preview_rx.is_some())
        {
            return;
        }
        self.curation_ui.loaded_robot_profile = Some(profile_id.clone());
        let data_root = s.data_root.clone();
        let (tx, rx) = mpsc::channel();
        self.curation_ui.robot_preview_rx = Some(rx);
        thread::spawn(move || {
            let res = robot_assets::load_robot_for_profile_or_asset(&data_root, &profile_id, None)
                .map(|(r, _)| r);
            let _ = tx.send((profile_id, res));
            SignalToUI::set_ui_signal();
        });
    }

    pub(super) fn sync_curation_ui(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        self.pull_cloud_bridge();
        let split_view = self.root.widget(cx, ids!(curation_split_view));
        if !split_view.is_empty() {
            split_view.set_visible(cx, self.section == Section::Data);
        }
        self.poll_curation_cloud(cx);
        let orch = self.runtime.orch_snapshot();
        if let Some((root, ep_idx, profile)) = orch.last_saved_local_episode {
            let key = (root.clone(), ep_idx);
            if self.curation_ui.last_enqueued_sim_ep.as_ref() != Some(&key) {
                self.curation_ui.last_enqueued_sim_ep = Some(key);
                let ds_id = if !self.curation_ui.cloud_dataset_id.is_empty() {
                    self.curation_ui.cloud_dataset_id.clone()
                } else {
                    root.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("dataset")
                        .to_string()
                };
                self.curation_ui.upload_queue.enqueue(UploadQueueItem {
                    local_dataset_root: root,
                    dataset_id: ds_id,
                    episode_index: ep_idx,
                    environment_mode: "sim".into(),
                    robot_profile: profile,
                    status: UploadItemStatus::PendingManualUpload,
                });
            }
        }
        // Renew TTL edit lease every 20s while active in Cloud tab
        if self.section == Section::Data
            && self.curation_ui.source_tab == CurationSourceTab::Cloud
            && self.curation_ui.cloud_in_flight.is_none()
        {
            let renew_target = self
                .curation_ui
                .active_lease
                .as_ref()
                .filter(|h| h.should_renew(Instant::now()))
                .map(|h| (h.dataset_id.clone(), h.lease_id.clone()));
            if let Some((ds, lid)) = renew_target {
                if let Ok(client) = self.resolve_active_cloud_client() {
                    let (tx, rx) = mpsc::channel();
                    self.curation_ui.cloud_in_flight = Some(rx);
                    thread::spawn(move || {
                        let res = client.acquire_dataset_lease(&ds, Some(&lid), LEASE_TTL_MS);
                        let _ = tx.send(CurationCloudResult::LeaseAcquired(res));
                    });
                }
            }
        }
        if self.section != Section::Data {
            self.curation_ui.playing = false;
            return;
        }
        let light = style::theme_key(cx, &self.root).0;
        self.ensure_curation_robot_loading(cx, s);
        self.poll_curation_robot_preview(cx, light);
        self.apply_curation_viewport_theme(cx, light);
        if self.curation_ui.datasets.is_empty() && s.data_root.is_dir() {
            self.refresh_curation_datasets(cx, &s.data_root);
        }
        if self.curation_ui.playing {
            if let Some(ref ep) = self.curation_ui.loaded_ep_media {
                let fps = ep.fps.clamp(1.0, 120.0);
                let speed = if self.curation_ui.playback_speed > 0.0 {
                    self.curation_ui.playback_speed.clamp(0.25, 4.0)
                } else {
                    1.0
                };
                let (lo, hi) = self
                    .curation_ui
                    .overlay
                    .as_ref()
                    .and_then(|o| o.episodes.get(&ep.episode_index))
                    .map(|c| (c.trim_start_frame as usize, c.trim_end_frame as usize))
                    .unwrap_or((0, ep.frames.len()));
                let max_hi = hi.min(ep.frames.len()).max(lo + 1).min(ep.frames.len());
                let now = Instant::now();
                let dt = self
                    .curation_ui
                    .last_play_step
                    .map(|t| now.saturating_duration_since(t).as_secs_f64())
                    .unwrap_or(0.0);
                self.curation_ui.last_play_step = Some(now);
                let mut f_pos = self.curation_ui.playhead_frame_f64 + dt * fps * speed;
                if f_pos >= max_hi as f64 {
                    f_pos = lo.min(ep.frames.len().saturating_sub(1)) as f64;
                }
                self.curation_ui.playhead_frame_f64 = f_pos;
                let next_f = (f_pos.floor() as usize).min(ep.frames.len().saturating_sub(1));
                if next_f != self.curation_ui.current_frame || dt > 0.0 {
                    self.curation_ui.current_frame = next_f;
                    self.root.redraw(cx);
                }
            } else {
                self.curation_ui.playing = false;
                self.curation_ui.last_play_step = None;
            }
        }

        let light = style::theme_key(cx, &self.root).0;
        if let Some(b) = &self.curation_ui.btn_source_local {
            style::set_toggle_active(cx, b, self.curation_ui.source_tab == CurationSourceTab::Local);
        }
        if let Some(b) = &self.curation_ui.btn_source_cloud {
            style::set_toggle_active(cx, b, self.curation_ui.source_tab == CurationSourceTab::Cloud);
        }
        if let Some(badge) = &self.curation_ui.sync_badge {
            let dirty: Vec<u64> = self.curation_ui.dirty_episode_indices.iter().copied().collect();
            let bumped: Vec<u64> = self.curation_ui.server_bumped_episodes.iter().copied().collect();
            let state = compute_sync_state(
                self.curation_ui.cloud_base_rev,
                self.curation_ui.cloud_remote_rev,
                &dirty,
                &bumped,
                self.curation_ui.upload_queue.pending_count(),
                self.curation_ui.pending_conflict.is_some(),
            );
            let (lbl, tone) = state.label_and_tone(self.en);
            style::set_banner_tone(cx, badge, lbl, light, tone);
        }
        if let Some(lb) = &self.curation_ui.lease_banner {
            lb.set_visible(cx, self.curation_ui.lease_locked_holder.is_some());
            if let Some(ref holder) = self.curation_ui.lease_locked_holder {
                style::set_banner_tone(
                    cx,
                    lb,
                    &format_lease_locked_banner(holder, self.en),
                    light,
                    2,
                );
            }
        }
        if let Some(q_lbl) = &self.curation_ui.upload_queue_list_lbl {
            q_lbl.set_text(cx, &self.curation_ui.upload_queue.summary_lines(self.en));
        }
        if let Some(cm) = &self.curation_ui.conflict_modal {
            cm.set_visible(cx, self.curation_ui.pending_conflict.is_some());
            if let Some(ref conf) = self.curation_ui.pending_conflict {
                if let Some(first) = conf.payload.conflicting_episodes.first() {
                    if let Some(l) = &self.curation_ui.conflict_left_lbl {
                        let tags_s = style::format_quality_tags(
                            first.client_edit.quality_tags.as_deref().unwrap_or(&[]),
                            self.en,
                        );
                        l.set_text(
                            cx,
                            &format!(
                                "本地 ep#{}: 备注={} · 标签={tags_s}",
                                first.episode_index,
                                first.client_edit.note.as_deref().unwrap_or(""),
                            ),
                        );
                    }
                    if let Some(r) = &self.curation_ui.conflict_right_lbl {
                        let tags_s = style::format_quality_tags(&first.server_state.quality_tags, self.en);
                        r.set_text(
                            cx,
                            &format!(
                                "云端 ep#{} ({}): 备注={} · 标签={tags_s}",
                                first.episode_index,
                                first.server_state.updated_by,
                                first.server_state.note,
                            ),
                        );
                    }
                }
            }
        }
        for idx in 0..4 {
            if let Some(b) = &self.curation_ui.filter_btns[idx] {
                let on = if self.curation_ui.filter_mode == idx as u8 { 1.0f64 } else { 0.0 };
                let mut w = b.clone();
                script_apply_eval!(cx, w, {draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
            }
        }

        if let Some(lbl) = &self.curation_ui.ds_summary_lbl {
            let txt = self
                .curation_ui
                .selected_ds_idx
                .and_then(|i| self.curation_ui.datasets.get(i))
                .map(|d| {
                    format!(
                        "{} · {} ep · {} f · {:.1} Hz",
                        d.profile_id, d.total_episodes, d.total_frames, d.fps
                    )
                })
                .unwrap_or_else(|| {
                    self.tr("未发现本地 LeRobot 数据集", "No local LeRobot dataset found")
                        .to_string()
                });
            lbl.set_text(cx, &txt);
        }

        // Rebuild episode rows when overlay/filter/search/selection signature changes
        if let Some(ov) = &self.curation_ui.overlay {
            let sig = format!(
                "{}|{}|{}|{:?}|{}",
                ov.dataset_id,
                self.curation_ui.filter_mode,
                self.curation_ui.search_query,
                self.curation_ui.selected_ep_idx,
                ov.episodes
                    .iter()
                    .map(|(k, c)| format!("{k}:{}:{}-{}:{}", c.enabled, c.trim_start_frame, c.trim_end_frame, c.quality_tags.join(",")))
                    .collect::<Vec<_>>()
                    .join(";")
            );
            if sig != self.curation_ui.ep_row_sig {
                self.curation_ui.ep_row_sig = sig;
                if let Some(box_w) = self.curation_ui.ep_list_box.clone() {
                    if let Some(mut v) = box_w.borrow_mut::<View>() {
                        v.children.clear();
                    }
                    self.curation_ui.ep_row_btns.clear();
                    let q = self.curation_ui.search_query.trim().to_ascii_lowercase();
                    for (&ep_idx, cur) in &ov.episodes {
                        let match_filter = match self.curation_ui.filter_mode {
                            1 => cur.enabled,
                            2 => !cur.enabled,
                            3 => cur.has_failed_tag(),
                            _ => true,
                        };
                        let match_q = q.is_empty()
                            || format!("ep {ep_idx}").contains(&q)
                            || cur.quality_tags.iter().any(|t| t.to_ascii_lowercase().contains(&q))
                            || cur.note.to_ascii_lowercase().contains(&q);
                        if !match_filter || !match_q {
                            continue;
                        }
                        let mark = if cur.enabled { "✓" } else { "✕" };
                        let tags = if cur.quality_tags.is_empty() {
                            String::new()
                        } else {
                            format!(" · {}", cur.quality_tags.join(","))
                        };
                        let row_txt = format!(
                            "[{mark}] Ep #{ep_idx} · [{}, {}) ({}f){tags}",
                            cur.trim_start_frame,
                            cur.trim_end_frame,
                            cur.kept_frames()
                        );
                        let rb = c_btn(cx, &row_txt, false);
                        Self::append(cx, &box_w, &format!("curation_ep_row_{ep_idx}"), rb.clone());
                        self.curation_ui.ep_row_btns.push((rb, ep_idx));
                    }
                    style::apply_theme(cx, &box_w, light);
                    for (rb, ep_idx) in &self.curation_ui.ep_row_btns {
                        let on = if self.curation_ui.selected_ep_idx == Some(*ep_idx) { 1.0f64 } else { 0.0 };
                        let mut rw = rb.clone();
                        script_apply_eval!(cx, rw, {draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
                    }
                }
            }

            if let Some(ctrl_box) = &self.curation_ui.ep_editor_controls_box {
                ctrl_box.set_visible(cx, self.curation_ui.selected_ep_idx.is_some());
            }
            if let Some(ep_idx) = self.curation_ui.selected_ep_idx {
                if let Some(cur) = ov.episodes.get(&ep_idx) {
                    if let Some(lbl) = &self.curation_ui.ep_editor_lbl {
                        lbl.set_text(
                            cx,
                            &format!(
                                "Ep #{ep_idx} · {} · Trim [{}, {}) ({}f · {:.2}s..{:.2}s)",
                                if cur.enabled { self.tr("启用", "ENABLED") } else { self.tr("禁用", "DISABLED") },
                                cur.trim_start_frame,
                                cur.trim_end_frame,
                                cur.kept_frames(),
                                cur.trim_start_s,
                                cur.trim_end_s,
                            ),
                        );
                    }
                    if let Some(sl) = &self.curation_ui.substep_summary_lbl {
                        sl.set_text(
                            cx,
                            &format!("{} {}", cur.substep_markers.len(), self.tr("个子步骤", "substeps")),
                        );
                    }
                    for (tag, btn) in &self.curation_ui.tag_btns {
                        let on = if cur.quality_tags.contains(tag) { 1.0f64 } else { 0.0 };
                        let mut bw = btn.clone();
                        script_apply_eval!(cx, bw, {draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
                    }
                }
            } else if let Some(lbl) = &self.curation_ui.ep_editor_lbl {
                lbl.set_text(
                    cx,
                    self.tr(
                        "在上方列表点选一条回合以查看/标注详情",
                        "Select an episode above to view/annotate details",
                    ),
                );
            }
        }

        if let Some(bar) = &self.curation_ui.qa_banner {
            let (msg, tone) = match &self.curation_ui.qa_report {
                Some(r) => match r.overall {
                    QaSeverity::Pass => (
                        format!("QA PASS · {} ep · {} f · drop={:.2}%", r.enabled_episodes, r.kept_frames, r.drop_rate_pct),
                        1u8,
                    ),
                    QaSeverity::Warn => (
                        format!("QA WARN · {} ep · {} f · drop={:.2}%", r.enabled_episodes, r.kept_frames, r.drop_rate_pct),
                        2u8,
                    ),
                    QaSeverity::Fail => (
                        format!("QA FAIL · {}", r.blockers.join("; ")),
                        3u8,
                    ),
                },
                None => (self.tr("QA: 待运行体检", "QA: Pending").to_string(), 0u8),
            };
            style::set_banner_tone(cx, bar, &msg, light, tone);
        }
        if let Some(dl) = &self.curation_ui.qa_detail_lbl {
            if let Some(r) = &self.curation_ui.qa_report {
                let lines: Vec<String> = r
                    .items
                    .iter()
                    .map(|it| {
                        let badge = match it.severity {
                            QaSeverity::Pass => "✓",
                            QaSeverity::Warn => "!",
                            QaSeverity::Fail => "✕",
                        };
                        let name = if self.en { &it.label_en } else { &it.label_zh };
                        format!("{badge} {name}: {}", it.measured)
                    })
                    .collect();
                dl.set_text(cx, &lines.join("\n"));
            }
        }
        let tl_total = self
            .curation_ui
            .loaded_ep_media
            .as_ref()
            .map(|e| e.frames.len())
            .unwrap_or(0);
        let tl_fps = self
            .curation_ui
            .loaded_ep_media
            .as_ref()
            .map(|e| e.fps)
            .unwrap_or(30.0);
        let (tl_in, tl_out, tl_en) = self
            .curation_ui
            .selected_ep_idx
            .and_then(|id| self.curation_ui.overlay.as_ref()?.episodes.get(&id))
            .map(|c| (c.trim_start_frame as usize, c.trim_end_frame as usize, c.enabled))
            .unwrap_or((0, tl_total, true));
        let tl_speed = if self.curation_ui.playback_speed > 0.0 {
            self.curation_ui.playback_speed
        } else {
            1.0
        };
        if let Some(mut tl) = self
            .root
            .widget(cx, ids!(curation_timeline))
            .borrow_mut::<AnimTimelineBar>()
        {
            tl.set_state(
                cx,
                self.curation_ui.current_frame,
                tl_total,
                tl_fps,
                tl_in,
                tl_out,
                self.curation_ui.playing,
                tl_speed,
                tl_en,
                light,
                self.en,
            );
        }
        if let Some(gt) = &self.curation_ui.btn_go_train {
            gt.set_visible(cx, self.curation_ui.last_materialized_dir.is_some());
        }
    }

    pub(super) fn sync_curation_frames(&mut self, cx: &mut Cx) -> bool {
        if self.section != Section::Data {
            return false;
        }
        let Some(ep) = self.curation_ui.loaded_ep_media.clone() else {
            return false;
        };
        let Some(dataset_id) = self.curation_ui.overlay.as_ref().map(|o| o.dataset_id.clone()) else {
            return false;
        };
        let Some(cur) = self
            .curation_ui
            .overlay
            .as_ref()
            .and_then(|o| o.episodes.get(&ep.episode_index))
        else {
            return false;
        };
        let frame_idx = self.curation_ui.current_frame.min(ep.frames.len().saturating_sub(1));
        let light = style::theme_key(cx, &self.root).0;

        self.root.label(cx, ids!(robotics_observation_hint)).set_text(cx, "");
        if let Some(mut rv) = self
            .root
            .widget(cx, ids!(curation_robot_viewport))
            .borrow_mut::<RobotView>()
        {
            if let Some(robot) = rv.robot() {
                if let Some(fr) = ep.frames.get(frame_idx) {
                    let angles = map_observation_state_to_movable_joints(
                        robot,
                        &ep.joint_names,
                        &fr.state,
                    );
                    rv.set_joint_angles(cx, &angles);
                }
            }
        }

        let curves_sig = format!(
            "{dataset_id}:{}:{frame_idx}:{}:{}:{}:{light}",
            ep.episode_index,
            cur.trim_start_frame,
            cur.trim_end_frame,
            cur.substep_markers.len()
        );
        if self.curation_ui.last_curves_sig != curves_sig {
            let curves = render_curation_joint_curves_rgb8(&ep, cur, frame_idx, light);
            let bgra = crate::viewport::rgb8_to_bgra_u32(&curves.rgb);
            let texture = Texture::new_with_format(
                cx,
                TextureFormat::VecBGRAu8_32 {
                    data: Some(bgra),
                    width: curves.width as usize,
                    height: curves.height as usize,
                    updated: TextureUpdated::Full,
                },
            );
            self.root
                .image(cx, ids!(curation_curves_image))
                .set_texture(cx, Some(texture));
            self.curation_ui.last_curves_sig = curves_sig;
        }

        let cam_keys = resolve_capture_slot_keys(&ep.camera_sources);
        let channels = [
            cam_keys[0].is_some(),
            cam_keys[1].is_some(),
            cam_keys[2].is_some(),
        ];
        self.sync_camera_presentation(cx, (u64::MAX - 2, ep.episode_index), channels);

        for (i, path) in [
            ids!(robotics_head),
            ids!(robotics_left),
            ids!(robotics_right),
        ]
        .into_iter()
        .enumerate()
        {
            let Some(key) = cam_keys[i].as_deref() else {
                continue;
            };
            let cache_key = format!("cur:{dataset_id}:{}:{frame_idx}:{key}", ep.episode_index);
            if self.curation_ui.last_cam_cache_keys[i] != cache_key {
                if let Some(png) = ep.frame_png_bytes(key, frame_idx) {
                    if self
                        .root
                        .image(cx, path)
                        .load_image_from_data_async(cx, Path::new(&cache_key), std::sync::Arc::new(png))
                        .is_ok()
                    {
                        self.curation_ui.last_cam_cache_keys[i] = cache_key;
                    }
                }
            }
        }

        self.root.label(cx, ids!(robotics_view_heading)).set_text(
            cx,
            &format!(
                "{} · {} Ep #{} · f={frame_idx}",
                self.tr("非破坏性回放（只读原数据）", "Non-destructive review (raw read-only)"),
                dataset_id,
                ep.episode_index
            ),
        );
        true
    }

    pub(super) fn handle_curation_page_action(
        &mut self,
        cx: &mut Cx,
        act: style::RoboticsPageAction,
    ) -> bool {
        if self.section != Section::Data {
            return false;
        }
        let Some(total) = self.curation_ui.loaded_ep_media.as_ref().map(|e| e.frames.len()) else {
            return false;
        };
        if total == 0 {
            return false;
        }
        match act {
            style::RoboticsPageAction::CapturePrimarySpace => {
                self.curation_ui.playing = !self.curation_ui.playing;
                self.curation_ui.last_play_step = None;
                self.root.redraw(cx);
                true
            }
            style::RoboticsPageAction::DataStepBack => {
                self.curation_ui.playing = false;
                self.curation_ui.current_frame = self.curation_ui.current_frame.saturating_sub(1);
                self.root.redraw(cx);
                true
            }
            style::RoboticsPageAction::DataStepForward => {
                self.curation_ui.playing = false;
                self.curation_ui.current_frame = (self.curation_ui.current_frame + 1).min(total - 1);
                self.root.redraw(cx);
                true
            }
            style::RoboticsPageAction::DataSetTrimIn => {
                self.apply_curation_trim(cx, true);
                true
            }
            style::RoboticsPageAction::DataSetTrimOut => {
                self.apply_curation_trim(cx, false);
                true
            }
            style::RoboticsPageAction::DataToggleEnable => {
                self.toggle_selected_episode_enable(cx);
                true
            }
            _ => false,
        }
    }

    fn apply_curation_trim(&mut self, cx: &mut Cx, is_in: bool) {
        let Some(ep_idx) = self.curation_ui.selected_ep_idx else {
            return;
        };
        let Some(ep_frames) = self.curation_ui.loaded_ep_media.as_ref().map(|e| e.frames.clone()) else {
            return;
        };
        let frame = self.curation_ui.current_frame as u64;
        let total = ep_frames.len() as u64;
        if let Some(ov) = &mut self.curation_ui.overlay {
            if let Some(cur) = ov.episodes.get_mut(&ep_idx) {
                if is_in {
                    cur.trim_start_frame = frame.min(cur.trim_end_frame.saturating_sub(2));
                } else {
                    cur.trim_end_frame = (frame + 1).min(total).max((cur.trim_start_frame + 2).min(total));
                }
            }
            ov.sync_trim_timestamps(ep_idx, &ep_frames);
            self.curation_ui.dirty_episode_indices.insert(ep_idx);
            self.curation_ui.qa_report = None;
            self.root.redraw(cx);
        }
    }

    fn toggle_selected_episode_enable(&mut self, cx: &mut Cx) {
        let Some(ep_idx) = self.curation_ui.selected_ep_idx else {
            return;
        };
        if let Some(ov) = &mut self.curation_ui.overlay {
            if let Some(cur) = ov.episodes.get_mut(&ep_idx) {
                cur.enabled = !cur.enabled;
            }
            self.curation_ui.qa_report = None;
            self.root.redraw(cx);
        }
    }

    pub(super) fn handle_curation_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        s: &RoboticsSnapshot,
    ) -> bool {
        if self.section != Section::Data {
            return false;
        }
        if c_clicked(&self.curation_ui.btn_back_to_task, actions) {
            if let Some(tref) = self.selected(Kind::Task) {
                self.task_ui.hub_mode = super::task_ui::TaskHubMode::TaskWorkspace(tref);
            } else {
                self.task_ui.hub_mode = super::task_ui::TaskHubMode::TaskList;
            }
            self.switch(cx, s, Section::Task);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_source_local, actions) {
            self.curation_ui.source_tab = CurationSourceTab::Local;
            if let Some(lease) = self.curation_ui.active_lease.take() {
                if let Ok(client) = self.resolve_active_cloud_client() {
                    thread::spawn(move || {
                        let _ = client.release_dataset_lease(&lease.dataset_id, &lease.lease_id);
                    });
                }
            }
            self.root.redraw(cx);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_source_cloud, actions) {
            self.curation_ui.source_tab = CurationSourceTab::Cloud;
            self.root.redraw(cx);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_cloud_pull, actions) {
            if let Some(inp) = &self.curation_ui.cloud_ds_input {
                self.curation_ui.cloud_dataset_id = inp.text().trim().to_string();
            }
            let ds_id = self.curation_ui.cloud_dataset_id.clone();
            if ds_id.is_empty() || self.curation_ui.cloud_in_flight.is_some() {
                return true;
            }
            if let Ok(client) = self.resolve_active_cloud_client() {
                let (tx, rx) = mpsc::channel();
                self.curation_ui.cloud_in_flight = Some(rx);
                thread::spawn(move || {
                    let res = client.get_dataset_manifest(&ds_id).and_then(|m| {
                        let eps = client.list_dataset_episodes(&ds_id)?;
                        Ok((m, eps))
                    });
                    match res {
                        Ok((m, eps)) => {
                            let _ = tx.send(CurationCloudResult::Pulled {
                                dataset_id: ds_id,
                                revision: eps.revision.max(m.revision),
                                active_lease: m.active_lease,
                                episodes: eps.episodes,
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(CurationCloudResult::PullFailed(e));
                        }
                    }
                });
            }
            return true;
        }
        if c_clicked(&self.curation_ui.btn_upload_queue, actions) {
            if self.curation_ui.cloud_in_flight.is_some() {
                return true;
            }
            if let Some((idx, item)) = self
                .curation_ui
                .upload_queue
                .items
                .iter()
                .enumerate()
                .find(|(_, i)| matches!(i.status, UploadItemStatus::PendingManualUpload | UploadItemStatus::Failed(_)))
                .map(|(idx, i)| (idx, i.clone()))
            {
                if let Ok(client) = self.resolve_active_cloud_client() {
                    self.curation_ui.upload_queue.mark_uploading(idx);
                    let (tx, rx) = mpsc::channel();
                    self.curation_ui.cloud_in_flight = Some(rx);
                    thread::spawn(move || {
                        let result = UploadQueueState::upload_one(&client, &item);
                        let _ = tx.send(CurationCloudResult::Uploaded { idx, result });
                    });
                }
            }
            return true;
        }
        if c_clicked(&self.curation_ui.btn_commit_cloud, actions) {
            if self.curation_ui.cloud_in_flight.is_some() {
                return true;
            }
            let ds_id = self.curation_ui.cloud_dataset_id.clone();
            if let (Some(ov), false) = (&self.curation_ui.overlay, ds_id.is_empty()) {
                let edits: Vec<EpisodeEditPatch> = self
                    .curation_ui
                    .dirty_episode_indices
                    .iter()
                    .filter_map(|ep_idx| {
                        ov.episodes.get(ep_idx).map(|c| EpisodeEditPatch {
                            episode_index: *ep_idx,
                            deleted: Some(!c.enabled),
                            task: None,
                            trim_start_frame: Some(c.trim_start_frame),
                            trim_end_frame: Some(c.trim_end_frame),
                            quality_tags: Some(c.quality_tags.clone()),
                            note: Some(c.note.clone()),
                        })
                    })
                    .collect();
                if !edits.is_empty() {
                    if let Ok(client) = self.resolve_active_cloud_client() {
                        let req = CommitEditsRequest {
                            base_revision: self.curation_ui.cloud_base_rev,
                            lease_id: self
                                .curation_ui
                                .active_lease
                                .as_ref()
                                .map(|l| l.lease_id.clone()),
                            episode_edits: edits.clone(),
                        };
                        let (tx, rx) = mpsc::channel();
                        self.curation_ui.cloud_in_flight = Some(rx);
                        thread::spawn(move || {
                            let result = client.commit_dataset_edits(&ds_id, &req);
                            let _ = tx.send(CurationCloudResult::Committed {
                                dataset_id: ds_id,
                                sent_edits: edits,
                                result,
                            });
                        });
                    }
                }
            }
            return true;
        }
        if c_clicked(&self.curation_ui.btn_conflict_keep_local, actions)
            || c_clicked(&self.curation_ui.btn_conflict_accept_cloud, actions)
        {
            let choice = if c_clicked(&self.curation_ui.btn_conflict_accept_cloud, actions) {
                ConflictChoice::AcceptCloud
            } else {
                ConflictChoice::KeepLocal
            };
            if let Some(mut conf) = self.curation_ui.pending_conflict.take() {
                for ep in conf.payload.conflicting_episodes.clone() {
                    conf.set_choice(ep.episode_index, choice);
                }
                let lease_id = self
                    .curation_ui
                    .active_lease
                    .as_ref()
                    .map(|l| l.lease_id.as_str());
                let req = conf.build_resolved_commit_request(lease_id);
                let ds_id = conf.dataset_id.clone();
                let sent_edits = req.episode_edits.clone();
                if let Ok(client) = self.resolve_active_cloud_client() {
                    let (tx, rx) = mpsc::channel();
                    self.curation_ui.cloud_in_flight = Some(rx);
                    thread::spawn(move || {
                        let result = client.commit_dataset_edits(&ds_id, &req);
                        let _ = tx.send(CurationCloudResult::Committed {
                            dataset_id: ds_id,
                            sent_edits,
                            result,
                        });
                    });
                }
            }
            return true;
        }
        if c_clicked(&self.curation_ui.btn_help_qa, actions) {
            self.open_help_topic(cx, HelpTopic::QaSealRelease);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_ds_refresh, actions) {
            self.refresh_curation_datasets(cx, &s.data_root);
            self.root.redraw(cx);
            return true;
        }
        if let Some(pick) = &self.curation_ui.ds_pick {
            if let Some(idx) = pick.as_drop_down().selected(actions) {
                self.select_curation_dataset(cx, &s.data_root, idx);
                self.root.redraw(cx);
                return true;
            }
        }
        if let Some(inp) = &self.curation_ui.search_input {
            if let Some(txt) = inp.as_text_input().changed(actions) {
                self.curation_ui.search_query = txt;
                return true;
            }
        }
        for idx in 0..4 {
            if c_clicked(&self.curation_ui.filter_btns[idx], actions) {
                self.curation_ui.filter_mode = idx as u8;
                self.root.redraw(cx);
                return true;
            }
        }
        if let Some((_, ep_idx)) = self
            .curation_ui
            .ep_row_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .map(|(b, id)| (b.clone(), *id))
        {
            if let Some(root) = self.curation_ui.reader_root.clone() {
                if let Ok(reader) = UnifiedEpisodeMediaReader::open(&root) {
                    self.load_curation_episode(&reader, ep_idx);
                    if let (Some(inp), Some(note)) = (
                        &self.curation_ui.note_input,
                        self.curation_ui
                            .overlay
                            .as_ref()
                            .and_then(|o| o.episodes.get(&ep_idx))
                            .map(|c| c.note.clone()),
                    ) {
                        inp.set_text(cx, &note);
                    }
                    self.root.redraw(cx);
                }
            }
            return true;
        }
        if c_clicked(&self.curation_ui.btn_batch_trim, actions) {
            if let (Some(root), Some(ov)) = (self.curation_ui.reader_root.clone(), &mut self.curation_ui.overlay) {
                if let Ok(ds) = dorobot_studio_core::data::LeRobotDataset::open(&root) {
                    let n = batch_auto_trim_idle(ov, &ds);
                    self.curation_ui.qa_report = None;
                    self.notice = format!("{} {n}", self.tr("已预裁首尾静止片段：", "Auto-trimmed episodes:"));
                    self.notice_error = false;
                }
            }
            self.root.redraw(cx);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_batch_disable_failed, actions) {
            if let Some(ov) = &mut self.curation_ui.overlay {
                let n = batch_disable_failed_tags(ov);
                self.curation_ui.qa_report = None;
                self.notice = format!("{} {n}", self.tr("已禁用失败标签片段：", "Disabled failed episodes:"));
                self.notice_error = false;
            }
            self.root.redraw(cx);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_batch_reset, actions) {
            if let (Some(root), Some(ov)) = (self.curation_ui.reader_root.clone(), &mut self.curation_ui.overlay) {
                if let Ok(ds) = dorobot_studio_core::data::LeRobotDataset::open(&root) {
                    for meta in &ds.episodes {
                        if let Ok(ep) = ds.load_episode(meta.episode_index) {
                            if let Some(cur) = ov.episodes.get_mut(&meta.episode_index) {
                                cur.enabled = true;
                                cur.trim_start_frame = 0;
                                cur.trim_end_frame = ep.frames.len() as u64;
                                cur.auto_trimmed_idle = false;
                            }
                            ov.sync_trim_timestamps(meta.episode_index, &ep.frames);
                        }
                    }
                    self.curation_ui.qa_report = None;
                }
            }
            self.root.redraw(cx);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_toggle_enable, actions) {
            self.toggle_selected_episode_enable(cx);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_trim_in, actions) {
            self.apply_curation_trim(cx, true);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_trim_out, actions) {
            self.apply_curation_trim(cx, false);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_trim_reset, actions) {
            if let (Some(ep_idx), Some(ep)) = (self.curation_ui.selected_ep_idx, self.curation_ui.loaded_ep_media.as_ref()) {
                let total = ep.frames.len() as u64;
                let frames = ep.frames.clone();
                if let Some(ov) = &mut self.curation_ui.overlay {
                    if let Some(cur) = ov.episodes.get_mut(&ep_idx) {
                        cur.trim_start_frame = 0;
                        cur.trim_end_frame = total;
                    }
                    ov.sync_trim_timestamps(ep_idx, &frames);
                    self.curation_ui.qa_report = None;
                }
            }
            self.root.redraw(cx);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_add_substep, actions) {
            if let (Some(ep_idx), Some(ep)) = (self.curation_ui.selected_ep_idx, self.curation_ui.loaded_ep_media.as_ref()) {
                let total = ep.frames.len() as u64;
                if let Some(ov) = &mut self.curation_ui.overlay {
                    if let Some(cur) = ov.episodes.get_mut(&ep_idx) {
                        let start = cur
                            .substep_markers
                            .last()
                            .map(|m| m.end_frame)
                            .unwrap_or(cur.trim_start_frame);
                        let end = (self.curation_ui.current_frame as u64 + 1)
                            .max(start + 1)
                            .min(total);
                        if start < end {
                            let step_no = cur.substep_markers.len() + 1;
                            cur.substep_markers.push(SubstepMarker {
                                step_id: format!("step_{step_no}"),
                                label: format!("Step {step_no}"),
                                start_frame: start,
                                end_frame: end,
                                status: SubstepStatus::Ok,
                            });
                        }
                    }
                }
            }
            self.root.redraw(cx);
            return true;
        }
        let clicked_tag = self
            .curation_ui
            .tag_btns
            .iter()
            .find(|(_, b)| b.as_button().clicked(actions))
            .map(|(t, _)| t.clone());
        if let Some(tag) = clicked_tag {
            if let (Some(ep_idx), Some(ov)) = (self.curation_ui.selected_ep_idx, &mut self.curation_ui.overlay) {
                if let Some(cur) = ov.episodes.get_mut(&ep_idx) {
                    if let Some(pos) = cur.quality_tags.iter().position(|x| x == &tag) {
                        cur.quality_tags.remove(pos);
                    } else {
                        cur.quality_tags.push(tag);
                    }
                }
            }
            self.root.redraw(cx);
            return true;
        }
        if let Some(inp) = &self.curation_ui.note_input {
            if let Some(note_txt) = inp.as_text_input().changed(actions) {
                if let (Some(ep_idx), Some(ov)) = (self.curation_ui.selected_ep_idx, &mut self.curation_ui.overlay) {
                    if let Some(cur) = ov.episodes.get_mut(&ep_idx) {
                        cur.note = note_txt;
                    }
                }
                return true;
            }
        }
        if c_clicked(&self.curation_ui.btn_save_overlay, actions) {
            if let Some(ov) = &self.curation_ui.overlay {
                match save_overlay_sidecar(&s.data_root, ov) {
                    Ok(path) => {
                        self.notice = format!(
                            "{}: {}",
                            self.tr("已保存筛选标记", "Saved curation marks"),
                            style::compact_display_path(&path, &s.data_root, self.en)
                        );
                        self.notice_error = false;
                    }
                    Err(e) => {
                        self.notice = format!("Overlay save failed: {e}");
                        self.notice_error = true;
                    }
                }
            }
            return true;
        }
        if c_clicked(&self.curation_ui.btn_run_qa, actions) {
            if let (Some(root), Some(ov)) = (self.curation_ui.reader_root.clone(), &self.curation_ui.overlay) {
                let profile_id = self
                    .curation_ui
                    .selected_ds_idx
                    .and_then(|i| self.curation_ui.datasets.get(i))
                    .map(|d| d.profile_id.clone())
                    .filter(|p| !p.trim().is_empty())
                    .unwrap_or_else(|| self.runtime.orch_snapshot().profile_id);
                match PreTrainQaInspector::inspect(&root, ov, &profile_id) {
                    Ok(report) => {
                        self.curation_ui.qa_report = Some(report);
                        self.notice = self.tr("训练前 9 项体检完成", "9-point pre-train QA finished").into();
                        self.notice_error = false;
                    }
                    Err(e) => {
                        self.notice = format!("QA failed: {e}");
                        self.notice_error = true;
                    }
                }
            }
            self.root.redraw(cx);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_materialize, actions) {
            if let (Some(root), Some(ov)) = (self.curation_ui.reader_root.clone(), self.curation_ui.overlay.clone()) {
                let _ = save_overlay_sidecar(&s.data_root, &ov);
                let profile_id = self
                    .curation_ui
                    .selected_ds_idx
                    .and_then(|i| self.curation_ui.datasets.get(i))
                    .map(|d| d.profile_id.clone())
                    .filter(|p| !p.trim().is_empty())
                    .unwrap_or_else(|| self.runtime.orch_snapshot().profile_id);
                let raw_rel_id = self
                    .curation_ui
                    .release_id_input
                    .as_ref()
                    .map(|w| w.text().trim().to_string())
                    .unwrap_or_default();
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let release_id = if raw_rel_id.is_empty() {
                    format!("{}-curated-{ts}", ov.dataset_id)
                } else {
                    raw_rel_id
                };
                match MaterializedReleaseBuilder::build(
                    &root,
                    &s.data_root.join("releases"),
                    &release_id,
                    &profile_id,
                    EnvironmentMode::Sim,
                    &ov,
                ) {
                    Ok(res) => {
                        self.curation_ui.last_materialized_dir = Some(res.release_dir.clone());
                        self.curation_ui.qa_report = Some(res.qa_report);
                        self.runtime.dispatch_closed_loop(ClosedLoopIntent::RegisterVerifiedRelease {
                            manifest: res.manifest,
                        });
                        self.notice = format!(
                            "{}: {}",
                            self.tr("已生成不可变锁定发布版", "Materialized immutable release"),
                            res.release_dir.display()
                        );
                        self.notice_error = false;
                    }
                    Err(e) => {
                        self.notice = if self.en {
                            format!("Materialize failed: {e}")
                        } else {
                            format!("生成锁定发布版失败：{}", localize_materialize_error(&e, false))
                        };
                        self.notice_error = true;
                    }
                }
            }
            self.root.redraw(cx);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_go_train, actions) {
            self.switch(cx, s, Section::Train);
            return true;
        }
        // G53: Handle AnimTimelineBar actions (scrubbing, step, speed, trim handles).
        let tl_uid = self.root.widget(cx, ids!(curation_timeline)).widget_uid();
        let mut handled_tl = false;
        for action in actions {
            let Some(wa) = action.as_widget_action() else {
                continue;
            };
            if wa.widget_uid != tl_uid {
                continue;
            }
            let ev = wa.cast::<AnimTimelineAction>();
            if matches!(ev, AnimTimelineAction::None) {
                continue;
            }
            let total = self
                .curation_ui
                .loaded_ep_media
                .as_ref()
                .map(|e| e.frames.len())
                .unwrap_or(0);
            match ev {
                AnimTimelineAction::JumpStart => {
                    self.curation_ui.playing = false;
                    self.curation_ui.current_frame = 0;
                    self.curation_ui.playhead_frame_f64 = 0.0;
                    handled_tl = true;
                }
                AnimTimelineAction::JumpEnd => {
                    self.curation_ui.playing = false;
                    let end_f = total.saturating_sub(1);
                    self.curation_ui.current_frame = end_f;
                    self.curation_ui.playhead_frame_f64 = end_f as f64;
                    handled_tl = true;
                }
                AnimTimelineAction::StepFrame(delta) => {
                    self.curation_ui.playing = false;
                    let next = if delta < 0 {
                        self.curation_ui.current_frame.saturating_sub((-delta) as usize)
                    } else {
                        (self.curation_ui.current_frame + delta as usize).min(total.saturating_sub(1))
                    };
                    self.curation_ui.current_frame = next;
                    self.curation_ui.playhead_frame_f64 = next as f64;
                    handled_tl = true;
                }
                AnimTimelineAction::TogglePlay => {
                    self.curation_ui.playing = !self.curation_ui.playing;
                    self.curation_ui.last_play_step = Some(Instant::now());
                    self.curation_ui.playhead_frame_f64 = self.curation_ui.current_frame as f64;
                    handled_tl = true;
                }
                AnimTimelineAction::ScrubStart => {
                    self.curation_ui.was_playing_before_scrub = self.curation_ui.playing;
                    self.curation_ui.playing = false;
                    handled_tl = true;
                }
                AnimTimelineAction::ScrubEnd => {
                    if self.curation_ui.was_playing_before_scrub {
                        self.curation_ui.playing = true;
                        self.curation_ui.last_play_step = Some(Instant::now());
                        self.curation_ui.was_playing_before_scrub = false;
                    }
                    handled_tl = true;
                }
                AnimTimelineAction::SeekFrame(f) => {
                    let clamped = f.min(total.saturating_sub(1));
                    self.curation_ui.current_frame = clamped;
                    self.curation_ui.playhead_frame_f64 = clamped as f64;
                    handled_tl = true;
                }
                AnimTimelineAction::SetSpeed(sp) => {
                    self.curation_ui.playback_speed = sp.clamp(0.25, 4.0);
                    handled_tl = true;
                }
                AnimTimelineAction::SetTrimInFrame(f) => {
                    if let (Some(ep_idx), Some(ep)) =
                        (self.curation_ui.selected_ep_idx, self.curation_ui.loaded_ep_media.as_ref())
                    {
                        let frames = ep.frames.clone();
                        if let Some(ov) = &mut self.curation_ui.overlay {
                            if let Some(cur) = ov.episodes.get_mut(&ep_idx) {
                                cur.trim_start_frame =
                                    (f as u64).min(cur.trim_end_frame.saturating_sub(2));
                            }
                            ov.sync_trim_timestamps(ep_idx, &frames);
                            self.curation_ui.dirty_episode_indices.insert(ep_idx);
                            self.curation_ui.qa_report = None;
                        }
                    }
                    handled_tl = true;
                }
                AnimTimelineAction::SetTrimOutFrame(f) => {
                    if let (Some(ep_idx), Some(ep)) =
                        (self.curation_ui.selected_ep_idx, self.curation_ui.loaded_ep_media.as_ref())
                    {
                        let frames = ep.frames.clone();
                        let tlen = frames.len() as u64;
                        if let Some(ov) = &mut self.curation_ui.overlay {
                            if let Some(cur) = ov.episodes.get_mut(&ep_idx) {
                                cur.trim_end_frame = (f as u64)
                                    .min(tlen)
                                    .max((cur.trim_start_frame + 2).min(tlen));
                            }
                            ov.sync_trim_timestamps(ep_idx, &frames);
                            self.curation_ui.dirty_episode_indices.insert(ep_idx);
                            self.curation_ui.qa_report = None;
                        }
                    }
                    handled_tl = true;
                }
                AnimTimelineAction::MarkInHere => {
                    self.apply_curation_trim(cx, true);
                    handled_tl = true;
                }
                AnimTimelineAction::MarkOutHere => {
                    self.apply_curation_trim(cx, false);
                    handled_tl = true;
                }
                AnimTimelineAction::ToggleEnable => {
                    self.toggle_selected_episode_enable(cx);
                    handled_tl = true;
                }
                AnimTimelineAction::None => {}
            }
        }
        if handled_tl {
            let _ = self.sync_curation_frames(cx);
            self.root.redraw(cx);
            return true;
        }
        false
    }
}

#[cfg(test)]
mod m1_curation_tests {
    use super::*;
    use crate::curation::media_reader::{find_gripper_index, select_tracked_joint_dims};

    #[test]
    fn curation_resolves_rgb_suffixed_cameras_and_dynamic_info_dims() {
        let mut sources = BTreeMap::new();
        sources.insert("observation.images.head_rgb".to_string(), 1u8);
        sources.insert("observation.images.left_wrist_rgb".to_string(), 2u8);
        sources.insert("observation.images.right_wrist_rgb".to_string(), 3u8);
        let slots = resolve_capture_slot_keys(&sources);
        assert_eq!(
            slots,
            [
                Some("observation.images.head_rgb".to_string()),
                Some("observation.images.left_wrist_rgb".to_string()),
                Some("observation.images.right_wrist_rgb".to_string()),
            ]
        );

        let rebot_names: Vec<String> = vec![
            "joint_1", "joint_2", "joint_3", "joint_4", "joint_5", "joint_6", "gripper_cmd",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(find_gripper_index(&rebot_names, "left"), None);
        assert_eq!(find_gripper_index(&rebot_names, "right"), None);
        let dims = select_tracked_joint_dims(&rebot_names, rebot_names.len());
        assert_eq!(dims.len(), 4);
        assert!(dims.iter().all(|&d| d < rebot_names.len()));
        assert!(dims.contains(&6));

        let g1_names: Vec<String> = (0..25)
            .map(|i| match i {
                13 => "left_shoulder_pitch".to_string(),
                16 => "left_elbow".to_string(),
                23 => "left_dex1_gripper".to_string(),
                24 => "right_dex1_gripper".to_string(),
                _ => format!("j{i}"),
            })
            .collect();
        assert_eq!(find_gripper_index(&g1_names, "left"), Some(23));
        assert_eq!(find_gripper_index(&g1_names, "right"), Some(24));
    }

    #[test]
    fn red_green_g36_dataset_picker_label_preserves_summary_with_middle_ellipsis() {
        let ds = DiscoveredDataset {
            dataset_id: "sim-vr-task-item-0dba-very-long-suffix-20261225".into(),
            root: PathBuf::from("."),
            profile_id: "unitree_g1_23dof_dex1".into(),
            total_episodes: 2,
            total_frames: 158,
            fps: 10.0,
            is_latest: true,
            has_overlay: true,
            modified_unix_s: 0,
        };
        let label = format_dataset_picker_label(&ds, 38);
        assert!(label.starts_with("⚡ Latest · "), "{label}");
        assert!(label.contains('…'), "{label}");
        assert!(label.ends_with("(2ep/158f) [ov]"), "{label}");
        let short_label = format_dataset_picker_label(&ds, 32);
        assert!(short_label.starts_with("⚡ Latest · "), "{short_label}");
        assert!(short_label.contains('…'), "{short_label}");
        assert!(short_label.ends_with("(2ep/158f) [ov]"), "{short_label}");
        assert!(short_label.chars().count() <= 36, "{short_label}");
        assert!(short_label.chars().count() < label.chars().count(), "{short_label} vs {label}");
    }
}

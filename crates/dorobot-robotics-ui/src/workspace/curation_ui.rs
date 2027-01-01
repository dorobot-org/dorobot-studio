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
    EpisodeMedia, MaterializedReleaseBuilder, MaterializedReleaseResult, PreTrainQaInspector,
    PreTrainQaReport, QaSeverity, SubstepMarker, SubstepStatus, UnifiedEpisodeMediaReader,
    STANDARD_QUALITY_TAGS,
};
use dorobot_studio_core::api::robotics::robot_assets::{self, robot::Robot, robot_view::RobotView};
use crate::help_cards::HelpTopic;
use dorobot_studio_core::collection_task_client::{
    CloudEpisodeMeta, CloudTaskClient, CloudTaskError, CommitEditsRequest, CommitEditsResponse,
    DatasetLeaseInfo, EpisodeEditPatch, UploadEpisodeReceipt,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

const CAM_FRAME_CACHE_CAP: usize = 96;
const CAM_FRAME_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const VIDEO_DECODE_FAILURE_CAP: usize = 256;
const VIDEO_DECODE_TIMEOUT: Duration = Duration::from_secs(4);
const VIDEO_DECODE_RETRY_MAX: u8 = 3;
const VIDEO_DECODE_RETRY_BACKOFF: Duration = Duration::from_millis(500);
const VIDEO_DECODE_DROP_WAIT: Duration = Duration::from_millis(200);

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

enum FrameDecodeSource {
    Video { path: PathBuf, seek_s: f64 },
    ExternalPng { primary: PathBuf, fallback: PathBuf },
}

struct VideoDecodeReq {
    gen: u64,
    slot_idx: usize,
    cache_key: String,
    source: FrameDecodeSource,
}

struct VideoDecodeResp {
    gen: u64,
    slot_idx: usize,
    cache_key: String,
    png: Option<Vec<u8>>,
}

struct VideoDecodeQueue {
    pending_by_slot: [Option<VideoDecodeReq>; 3],
    next_slot: usize,
    min_valid_gen: u64,
    active_cancel: Option<Arc<AtomicBool>>,
    shutdown: bool,
    exited: bool,
}

/// Single panel-lifetime background worker handling both MP4 frame extraction and external
/// PNG disk reads across all 3 camera slots (round-robin, latest-request-wins per slot).
///
/// Invariant: keep at most ONE worker per `CurationUi` panel lifetime. Do NOT recreate it per
/// episode because `Drop` may wait up to `VIDEO_DECODE_DROP_WAIT` (200 ms) on panel teardown.
struct VideoDecodeWorker {
    shared: Arc<(Mutex<VideoDecodeQueue>, Condvar)>,
    rx: Receiver<VideoDecodeResp>,
    thread: Option<thread::JoinHandle<()>>,
}

impl VideoDecodeWorker {
    fn spawn() -> Self {
        Self::spawn_with_decoder(Arc::new(|source: &FrameDecodeSource, cancel: &AtomicBool| {
            match source {
                FrameDecodeSource::Video { path, seek_s } => {
                    crate::curation::media_reader::extract_mp4_frame_png_cancellable(
                        path,
                        *seek_s,
                        VIDEO_DECODE_TIMEOUT,
                        cancel,
                    )
                }
                FrameDecodeSource::ExternalPng { primary, fallback } => {
                    crate::curation::media_reader::read_external_png_bounded(
                        primary,
                        fallback,
                        crate::curation::media_reader::MAX_PREVIEW_FRAME_PNG_BYTES,
                        cancel,
                    )
                }
            }
        }))
    }

    fn spawn_with_decoder(
        decoder: Arc<dyn Fn(&FrameDecodeSource, &AtomicBool) -> Option<Vec<u8>> + Send + Sync + 'static>,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(VideoDecodeQueue {
                pending_by_slot: [None, None, None],
                next_slot: 0,
                min_valid_gen: 0,
                active_cancel: None,
                shutdown: false,
                exited: false,
            }),
            Condvar::new(),
        ));
        let (tx, rx) = mpsc::channel();
        let shared_bg = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("curation-video-decode".into())
            .spawn(move || {
                loop {
                    let (req, job_cancel) = {
                        let (lock, cv) = &*shared_bg;
                        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            let start = q.next_slot % 3;
                            if let Some(chosen) = (0..3)
                                .map(|offset| (start + offset) % 3)
                                .find(|&idx| q.pending_by_slot[idx].is_some())
                            {
                                q.next_slot = (chosen + 1) % 3;
                                let req = q.pending_by_slot[chosen].take();
                                if let Some(r) = req {
                                    if r.gen < q.min_valid_gen {
                                        continue;
                                    }
                                    let job_cancel = Arc::new(AtomicBool::new(false));
                                    q.active_cancel = Some(Arc::clone(&job_cancel));
                                    break (r, job_cancel);
                                }
                                continue;
                            }
                            if q.shutdown {
                                q.exited = true;
                                cv.notify_all();
                                return;
                            }
                            q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let png = decoder(&req.source, &job_cancel);
                    let (cancelled, is_shutdown) = {
                        let (lock, _) = &*shared_bg;
                        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                        if q.active_cancel
                            .as_ref()
                            .is_some_and(|c| Arc::ptr_eq(c, &job_cancel))
                        {
                            q.active_cancel = None;
                        }
                        (job_cancel.load(Ordering::Acquire), q.shutdown)
                    };
                    if cancelled || is_shutdown {
                        continue;
                    }
                    let _ = tx.send(VideoDecodeResp {
                        gen: req.gen,
                        slot_idx: req.slot_idx,
                        cache_key: req.cache_key,
                        png,
                    });
                    SignalToUI::set_ui_signal();
                }
            })
            .ok();
        if thread.is_none() {
            let (lock, _) = &*shared;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            q.exited = true;
        }
        Self {
            shared,
            rx,
            thread,
        }
    }

    fn submit(&self, req: VideoDecodeReq) -> bool {
        if self.thread.is_none() {
            return false;
        }
        let (lock, cv) = &*self.shared;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        if q.shutdown || req.gen < q.min_valid_gen {
            return false;
        }
        let slot = req.slot_idx.min(2);
        q.pending_by_slot[slot] = Some(req);
        cv.notify_one();
        true
    }

    fn clear_pending(&self, min_valid_gen: u64) {
        let (lock, _) = &*self.shared;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.min_valid_gen = q.min_valid_gen.max(min_valid_gen);
        q.pending_by_slot = [None, None, None];
        if let Some(cancel) = &q.active_cancel {
            cancel.store(true, Ordering::Release);
        }
    }
}

impl Drop for VideoDecodeWorker {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        let exited = {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            q.shutdown = true;
            q.pending_by_slot = [None, None, None];
            if let Some(cancel) = &q.active_cancel {
                cancel.store(true, Ordering::Release);
            }
            cv.notify_all();
            let (q, _) = cv
                .wait_timeout_while(q, VIDEO_DECODE_DROP_WAIT, |q| !q.exited)
                .unwrap_or_else(|e| e.into_inner());
            q.exited
        };
        if exited {
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        } else {
            // Detach handle so UI thread never blocks indefinitely on a hung decoder.
            drop(self.thread.take());
        }
    }
}

#[cfg(test)]
type ReleaseSpawnOverride =
    Arc<dyn Fn(Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()> + Send + Sync>;

struct LeaseOpState {
    released: AtomicBool,
    http_lock: Mutex<()>,
    #[cfg(test)]
    spawn_override: Option<ReleaseSpawnOverride>,
}

impl Default for LeaseOpState {
    fn default() -> Self {
        Self {
            released: AtomicBool::new(false),
            http_lock: Mutex::new(()),
            #[cfg(test)]
            spawn_override: None,
        }
    }
}

struct LeaseOwnership {
    dataset_id: String,
    lease_id: String,
    client: Arc<CloudTaskClient>,
    op_lock: Arc<LeaseOpState>,
}

fn spawn_release_lease_best_effort(
    dataset_id: String,
    lease_id: String,
    client: Arc<CloudTaskClient>,
    op_lock: Arc<LeaseOpState>,
) {
    // Flip `released` synchronously on the calling thread before spawning so any
    // concurrent in-flight renew reply is immediately ignored on tab switch / re-switch.
    if op_lock.released.swap(true, Ordering::AcqRel) {
        return;
    }
    #[cfg(test)]
    let spawn_override = op_lock.spawn_override.clone();
    let job = move || {
        let _guard = op_lock.http_lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = client.release_dataset_lease(&dataset_id, &lease_id);
    };
    #[cfg(test)]
    if let Some(spawner) = spawn_override {
        let _ = spawner(Box::new(job));
        return;
    }
    // Use `Builder::spawn` and ignore failure so `PendingLeaseGrant::drop` never panics.
    let _ = thread::Builder::new()
        .name("curation-lease-release".into())
        .spawn(job);
}

struct PendingLeaseGrant {
    lease: Option<DatasetLeaseInfo>,
    client: Arc<CloudTaskClient>,
    op_lock: Arc<LeaseOpState>,
}

impl PendingLeaseGrant {
    fn new(
        lease: DatasetLeaseInfo,
        client: Arc<CloudTaskClient>,
        op_lock: Arc<LeaseOpState>,
    ) -> Self {
        Self {
            lease: Some(lease),
            client,
            op_lock,
        }
    }

    fn dataset_id(&self) -> Option<&str> {
        self.lease.as_ref().map(|l| l.dataset_id.as_str())
    }

    fn disarm(mut self) -> (DatasetLeaseInfo, Arc<CloudTaskClient>, Arc<LeaseOpState>) {
        let lease = self.lease.take().expect("PendingLeaseGrant already disarmed");
        (lease, Arc::clone(&self.client), Arc::clone(&self.op_lock))
    }
}

/// Bind a renew response to the active lease's `LeaseOpState` only when `(dataset_id, lease_id)`
/// matches; a mismatched or rotated lease gets its own release flag so dropping it never marks
/// the still-held active lease as already released.
fn pending_grant_for_renew(
    expected_dataset_id: &str,
    expected_lease_id: &str,
    lease: DatasetLeaseInfo,
    client: Arc<CloudTaskClient>,
    owner_op_lock: &Arc<LeaseOpState>,
) -> PendingLeaseGrant {
    let op_lock = if lease.dataset_id == expected_dataset_id && lease.lease_id == expected_lease_id
    {
        Arc::clone(owner_op_lock)
    } else {
        Arc::new(LeaseOpState::default())
    };
    PendingLeaseGrant::new(lease, client, op_lock)
}

impl Drop for PendingLeaseGrant {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            spawn_release_lease_best_effort(
                lease.dataset_id,
                lease.lease_id,
                Arc::clone(&self.client),
                Arc::clone(&self.op_lock),
            );
        }
    }
}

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
    LeaseAcquired {
        dataset_id: String,
        result: Result<PendingLeaseGrant, CloudTaskError>,
        op_lock: Arc<LeaseOpState>,
    },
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
    loaded_ep_media: Option<Arc<EpisodeMedia>>,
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
    cam_frame_cache: BTreeMap<String, Arc<Vec<u8>>>,
    cam_frame_cache_order: VecDeque<String>,
    cam_frame_cache_bytes: usize,
    video_decode_gen: u64,
    video_decode_requested: [Option<String>; 3],
    video_decode_failures: BTreeMap<String, (u8, Instant)>,
    video_decode_failure_order: VecDeque<String>,
    /// Single panel-lifetime decode worker (never recreated per episode).
    video_decode_worker: Option<VideoDecodeWorker>,
    materialize_in_flight: Option<(PathBuf, Receiver<Result<MaterializedReleaseResult, String>>)>,
    // G38 3D URDF curation replay
    loaded_robot_profile: Option<String>,
    robot_preview_rx: Option<Receiver<(String, Result<Robot, String>)>>,
    robot_foot_offset_z: f32,
    last_curves_sig: String,
    // Track C cloud sync / upload queue / lease / conflict state
    cloud_gen: u64,
    last_cloud_session_key: Option<(Option<String>, Option<String>)>,
    last_task_cloud_session_gen: u64,
    last_bridge_auth_epoch: u64,
    upload_queue: UploadQueueState,
    last_enqueued_sim_ep: Option<(PathBuf, u64)>,
    cloud_dataset_id: String,
    cloud_base_rev: u64,
    cloud_remote_rev: u64,
    cloud_episodes: Vec<CloudEpisodeMeta>,
    dirty_episode_indices: BTreeSet<u64>,
    server_bumped_episodes: BTreeSet<u64>,
    active_lease: Option<ActiveLeaseHandle>,
    active_lease_owner: Option<LeaseOwnership>,
    lease_locked_holder: Option<String>,
    pending_conflict: Option<PendingEditConflict>,
    cloud_in_flight: Option<(u64, Receiver<CurationCloudResult>)>,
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

impl Drop for CurationUi {
    fn drop(&mut self) {
        // Dropping `rx` invokes `PendingLeaseGrant::drop` on any buffered reply and
        // causes any in-flight sender to fail and immediately drop its grant as well.
        drop(self.cloud_in_flight.take());
        self.release_active_lease_best_effort();
    }
}

impl CurationUi {
    fn release_active_lease_best_effort(&mut self) {
        let _active = self.active_lease.take();
        if let Some(owner) = self.active_lease_owner.take() {
            spawn_release_lease_best_effort(
                owner.dataset_id,
                owner.lease_id,
                owner.client,
                owner.op_lock,
            );
        }
    }

    fn reset_video_decode_state(&mut self) {
        self.video_decode_gen = self.video_decode_gen.wrapping_add(1);
        self.last_cam_cache_keys = [String::new(), String::new(), String::new()];
        self.cam_frame_cache.clear();
        self.cam_frame_cache_order.clear();
        self.cam_frame_cache_bytes = 0;
        self.video_decode_requested = [None, None, None];
        self.video_decode_failures.clear();
        self.video_decode_failure_order.clear();
        if let Some(w) = &self.video_decode_worker {
            w.clear_pending(self.video_decode_gen);
        }
    }

    fn record_video_decode_failure(&mut self, cache_key: String, now: Instant) {
        if let Some(entry) = self.video_decode_failures.get_mut(&cache_key) {
            entry.0 = entry.0.saturating_add(1);
            entry.1 = now;
            return;
        }
        self.video_decode_failure_order.push_back(cache_key.clone());
        self.video_decode_failures.insert(cache_key, (1, now));
        while self.video_decode_failure_order.len() > VIDEO_DECODE_FAILURE_CAP {
            if let Some(oldest) = self.video_decode_failure_order.pop_front() {
                self.video_decode_failures.remove(&oldest);
            }
        }
    }

    fn clear_video_decode_failure(&mut self, cache_key: &str) {
        if self.video_decode_failures.remove(cache_key).is_some() {
            self.video_decode_failure_order.retain(|k| k != cache_key);
        }
    }

    fn can_request_video_decode(&self, cache_key: &str, now: Instant) -> bool {
        match self.video_decode_failures.get(cache_key) {
            None => true,
            Some((count, last_at)) => {
                *count < VIDEO_DECODE_RETRY_MAX
                    && now.saturating_duration_since(*last_at) >= VIDEO_DECODE_RETRY_BACKOFF
            }
        }
    }

    fn cache_cam_frame(&mut self, key: String, bytes: Arc<Vec<u8>>) {
        let new_len = bytes.len();
        if new_len > CAM_FRAME_CACHE_MAX_BYTES {
            // Display oversized single frame directly without wiping the existing cache.
            return;
        }
        if let Some(prev) = self.cam_frame_cache.insert(key.clone(), bytes) {
            self.cam_frame_cache_bytes = self.cam_frame_cache_bytes.saturating_sub(prev.len());
        } else {
            self.cam_frame_cache_order.push_back(key);
        }
        self.cam_frame_cache_bytes = self.cam_frame_cache_bytes.saturating_add(new_len);
        while self.cam_frame_cache_order.len() > CAM_FRAME_CACHE_CAP
            || self.cam_frame_cache_bytes > CAM_FRAME_CACHE_MAX_BYTES
        {
            let Some(oldest) = self.cam_frame_cache_order.pop_front() else {
                break;
            };
            if let Some(removed) = self.cam_frame_cache.remove(&oldest) {
                self.cam_frame_cache_bytes =
                    self.cam_frame_cache_bytes.saturating_sub(removed.len());
            }
        }
    }

    fn invalidate_cloud_state(&mut self, cx: &mut Cx, preserve_local_pending_uploads: bool) {
        self.cloud_gen = self.cloud_gen.wrapping_add(1);
        drop(self.cloud_in_flight.take());
        self.release_active_lease_best_effort();
        self.lease_locked_holder = None;
        self.cloud_dataset_id.clear();
        self.cloud_base_rev = 0;
        self.cloud_remote_rev = 0;
        self.cloud_episodes.clear();
        self.dirty_episode_indices.clear();
        self.server_bumped_episodes.clear();
        self.pending_conflict = None;
        if let Some(inp) = &self.cloud_ds_input {
            inp.set_text(cx, "");
        }
        if let Some(cm) = &self.conflict_modal {
            cm.set_visible(cx, false);
        }
        // Keep `last_enqueued_sim_ep` strictly as a monotonic consumed-event watermark
        // so switching accounts or logging out/in never re-enqueues an old account's episode.
        if preserve_local_pending_uploads {
            self.upload_queue
                .items
                .retain(|item| matches!(item.status, UploadItemStatus::PendingManualUpload));
        } else {
            self.upload_queue.items.clear();
        }
    }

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
    if let Some(rest) = trimmed.strip_prefix("Video frame extraction failed ") {
        return format!("视频抽帧失败（已中止导出并清理暂存目录）：{rest}");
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
            self.curation_ui.last_materialized_dir = None;
            self.curation_ui.reset_video_decode_state();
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
                        let root_changed = self.curation_ui.reader_root.as_deref()
                            != Some(ds_info.root.as_path());
                        self.curation_ui.overlay = Some(ov);
                        self.curation_ui.reader_root = Some(ds_info.root.clone());
                        if root_changed {
                            self.curation_ui.last_materialized_dir = None;
                        }
                        self.curation_ui.qa_report = None;
                        self.curation_ui.ep_row_sig.clear();
                        if let Some(ep) = first_ep {
                            self.load_curation_episode(&reader, ep);
                        } else {
                            self.curation_ui.loaded_ep_media = None;
                            self.curation_ui.selected_ep_idx = None;
                            self.curation_ui.reset_video_decode_state();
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
                self.curation_ui.loaded_ep_media = Some(Arc::new(ep));
                self.curation_ui.playing = false;
                self.curation_ui.last_play_step = None;
                self.curation_ui.reset_video_decode_state();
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

    fn sync_curation_cloud_session_scope(&mut self, cx: &mut Cx) {
        let cur_key = (
            dorobot_studio_core::cloud_bridge::canonical_http_origin(
                &self.cloud_session.active_cloud_url,
            ),
            self.cloud_session.current_subject().map(str::to_owned),
        );
        let cur_task_gen = self.task_ui.cloud_session_gen;
        let cur_auth_epoch = self.task_ui.last_bridge_auth_epoch;
        match self.curation_ui.last_cloud_session_key.as_ref() {
            None => {
                self.curation_ui.last_cloud_session_key = Some(cur_key);
                self.curation_ui.last_task_cloud_session_gen = cur_task_gen;
                self.curation_ui.last_bridge_auth_epoch = cur_auth_epoch;
            }
            Some(prev)
                if prev != &cur_key
                    || self.curation_ui.last_task_cloud_session_gen != cur_task_gen
                    || self.curation_ui.last_bridge_auth_epoch != cur_auth_epoch =>
            {
                let preserve_local_pending = prev.1.is_none();
                self.curation_ui.last_cloud_session_key = Some(cur_key);
                self.curation_ui.last_task_cloud_session_gen = cur_task_gen;
                self.curation_ui.last_bridge_auth_epoch = cur_auth_epoch;
                self.curation_ui.invalidate_cloud_state(cx, preserve_local_pending);
            }
            Some(_) => {}
        }
    }

    fn resolve_curation_cloud_client_checked(
        &mut self,
        cx: &mut Cx,
    ) -> Result<dorobot_studio_core::collection_task_client::CloudTaskClient, String> {
        let gen_before = self.curation_ui.cloud_gen;
        let client = self.resolve_active_cloud_client()?;
        self.sync_curation_cloud_session_scope(cx);
        if self.curation_ui.cloud_gen != gen_before {
            let msg = self
                .tr(
                    "云端会话已切换，已取消本次旧会话请求。",
                    "Cloud session changed; cancelled request from previous session.",
                )
                .to_string();
            self.notice = msg.clone();
            self.notice_error = true;
            return Err(msg);
        }
        Ok(client)
    }

    fn apply_video_decode_resp(&mut self, cx: &mut Cx, resp: VideoDecodeResp) {
        if resp.gen != self.curation_ui.video_decode_gen {
            return;
        }
        let slot_idx = resp.slot_idx.min(2);
        if self.curation_ui.video_decode_requested[slot_idx].as_deref()
            == Some(resp.cache_key.as_str())
        {
            self.curation_ui.video_decode_requested[slot_idx] = None;
        }
        match resp.png {
            Some(bytes) => {
                self.curation_ui.clear_video_decode_failure(&resp.cache_key);
                let arc = Arc::new(bytes);
                self.curation_ui
                    .cache_cam_frame(resp.cache_key.clone(), arc.clone());
                let slot_path = [
                    ids!(robotics_head),
                    ids!(robotics_left),
                    ids!(robotics_right),
                ][slot_idx];
                if self.curation_ui.last_cam_cache_keys[slot_idx] != resp.cache_key {
                    let wanted_now = self.curation_ui.loaded_ep_media.as_ref().and_then(|ep| {
                        let ds = self.curation_ui.overlay.as_ref()?.dataset_id.as_str();
                        let cam_keys = resolve_capture_slot_keys(&ep.camera_sources);
                        let key = cam_keys[slot_idx].as_deref()?;
                        let fidx = self
                            .curation_ui
                            .current_frame
                            .min(ep.frames.len().saturating_sub(1));
                        Some(format!("cur:{ds}:{}:{fidx}:{key}", ep.episode_index))
                    });
                    if wanted_now.as_deref() == Some(resp.cache_key.as_str())
                        && self
                            .root
                            .image(cx, slot_path)
                            .load_image_from_data_async(cx, Path::new(&resp.cache_key), arc)
                            .is_ok()
                    {
                        self.curation_ui.last_cam_cache_keys[slot_idx] = resp.cache_key;
                        self.root.redraw(cx);
                    }
                }
            }
            None => {
                self.curation_ui
                    .record_video_decode_failure(resp.cache_key, Instant::now());
            }
        }
    }

    fn poll_curation_video_frames(&mut self, cx: &mut Cx) {
        let mut ready = Vec::new();
        if let Some(worker) = &self.curation_ui.video_decode_worker {
            while let Ok(resp) = worker.rx.try_recv() {
                ready.push(resp);
            }
        }
        for resp in ready {
            self.apply_video_decode_resp(cx, resp);
        }
    }

    fn poll_curation_cloud(&mut self, cx: &mut Cx) {
        self.sync_curation_cloud_session_scope(cx);
        let Some((req_gen, rx)) = self.curation_ui.cloud_in_flight.as_ref() else {
            return;
        };
        let req_gen = *req_gen;
        if req_gen != self.curation_ui.cloud_gen {
            drop(self.curation_ui.cloud_in_flight.take());
            return;
        }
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
                    if !self.curation_ui.cloud_dataset_id.is_empty()
                        && receipt.dataset_id == self.curation_ui.cloud_dataset_id
                    {
                        if let Some(ep) = ep_idx {
                            self.curation_ui.dirty_episode_indices.remove(&ep);
                        }
                        self.curation_ui.cloud_remote_rev = self
                            .curation_ui
                            .cloud_remote_rev
                            .max(receipt.dataset_revision);
                        if self.curation_ui.dirty_episode_indices.is_empty() {
                            self.curation_ui.cloud_base_rev = self.curation_ui.cloud_remote_rev;
                        }
                    }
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
                if !self.curation_ui.cloud_dataset_id.is_empty()
                    && self.curation_ui.cloud_dataset_id != dataset_id
                {
                    self.curation_ui.release_active_lease_best_effort();
                    self.curation_ui.lease_locked_holder = None;
                    self.curation_ui.dirty_episode_indices.clear();
                    self.curation_ui.server_bumped_episodes.clear();
                    self.curation_ui.pending_conflict = None;
                    self.curation_ui.cloud_base_rev = revision;
                }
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
                let need_lease = self.curation_ui.source_tab == CurationSourceTab::Cloud
                    && self.curation_ui.lease_locked_holder.is_none()
                    && !ds_for_lease.is_empty()
                    && self
                        .curation_ui
                        .active_lease
                        .as_ref()
                        .is_none_or(|l| l.dataset_id != ds_for_lease);
                if need_lease {
                    if let Ok(client) = self.resolve_curation_cloud_client_checked(cx) {
                        let client = Arc::new(client);
                        let op_lock = Arc::new(LeaseOpState::default());
                        let req_gen = self.curation_ui.cloud_gen;
                        let (tx, rx) = mpsc::channel();
                        self.curation_ui.cloud_in_flight = Some((req_gen, rx));
                        thread::spawn(move || {
                            let res = client
                                .acquire_dataset_lease(&ds_for_lease, None, LEASE_TTL_MS)
                                .map(|lease| {
                                    PendingLeaseGrant::new(
                                        lease,
                                        Arc::clone(&client),
                                        Arc::clone(&op_lock),
                                    )
                                });
                            // If `rx` was already dropped, `SendError` drops the `PendingLeaseGrant`
                            // and spawns a best-effort release immediately.
                            let _ = tx.send(CurationCloudResult::LeaseAcquired {
                                dataset_id: ds_for_lease,
                                result: res,
                                op_lock,
                            });
                            SignalToUI::set_ui_signal();
                        });
                    }
                }
            }
            CurationCloudResult::PullFailed(e) => {
                self.notice = format!("[{}] {e}", e.contract().error_code);
                self.notice_error = true;
            }
            CurationCloudResult::LeaseAcquired {
                dataset_id,
                result: Ok(grant),
                op_lock,
            } => {
                if op_lock.released.load(Ordering::Acquire)
                    || self.curation_ui.source_tab != CurationSourceTab::Cloud
                    || dataset_id != self.curation_ui.cloud_dataset_id
                    || grant.dataset_id() != Some(dataset_id.as_str())
                {
                    // Dropping `grant` automatically triggers idempotent best-effort release.
                    return;
                }
                let (lease, client, op_lock) = grant.disarm();
                let replaces_different = self
                    .curation_ui
                    .active_lease_owner
                    .as_ref()
                    .is_some_and(|o| o.dataset_id != lease.dataset_id || o.lease_id != lease.lease_id);
                if replaces_different {
                    self.curation_ui.release_active_lease_best_effort();
                }
                self.curation_ui.lease_locked_holder = None;
                self.curation_ui.cloud_remote_rev =
                    self.curation_ui.cloud_remote_rev.max(lease.dataset_revision);
                self.curation_ui.active_lease_owner = Some(LeaseOwnership {
                    dataset_id: lease.dataset_id.clone(),
                    lease_id: lease.lease_id.clone(),
                    client,
                    op_lock,
                });
                self.curation_ui.active_lease = Some(ActiveLeaseHandle {
                    dataset_id: lease.dataset_id,
                    lease_id: lease.lease_id,
                    holder_subject: lease.holder_subject,
                    expires_at_ms: lease.expires_at_ms,
                    last_heartbeat: Instant::now(),
                });
            }
            CurationCloudResult::LeaseAcquired {
                dataset_id,
                result:
                    Err(CloudTaskError::EditLocked {
                        holder_subject, ..
                    }),
                op_lock,
            } => {
                if op_lock.released.load(Ordering::Acquire)
                    || self.curation_ui.source_tab != CurationSourceTab::Cloud
                    || dataset_id != self.curation_ui.cloud_dataset_id
                {
                    return;
                }
                self.curation_ui.lease_locked_holder = Some(holder_subject.clone());
                self.notice = format_lease_locked_banner(&holder_subject, self.en);
                self.notice_error = true;
            }
            CurationCloudResult::LeaseAcquired {
                dataset_id,
                result: Err(e),
                op_lock,
            } => {
                if op_lock.released.load(Ordering::Acquire)
                    || self.curation_ui.source_tab != CurationSourceTab::Cloud
                    || dataset_id != self.curation_ui.cloud_dataset_id
                {
                    return;
                }
                self.notice = format!("[{}] {e}", e.contract().error_code);
                self.notice_error = true;
            }
            CurationCloudResult::Committed {
                dataset_id,
                sent_edits,
                result,
            } => {
                if dataset_id != self.curation_ui.cloud_dataset_id {
                    return;
                }
                match result {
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
            }
            }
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

    fn poll_curation_materialize(&mut self, cx: &mut Cx) {
        let Some((_, rx)) = self.curation_ui.materialize_in_flight.as_ref() else {
            return;
        };
        let (origin_root, res) = match rx.try_recv() {
            Ok(r) => {
                let (origin, _) = self.curation_ui.materialize_in_flight.take().unwrap();
                (origin, r)
            }
            Err(TryRecvError::Disconnected) => {
                let (origin, _) = self.curation_ui.materialize_in_flight.take().unwrap();
                (origin, Err("Materialize worker terminated unexpectedly".into()))
            }
            Err(TryRecvError::Empty) => return,
        };
        if let Some(btn) = &self.curation_ui.btn_materialize {
            btn.as_button().set_enabled(cx, true);
        }
        let still_same_dataset =
            self.curation_ui.reader_root.as_deref() == Some(origin_root.as_path());
        match res {
            Ok(built) => {
                if still_same_dataset {
                    self.curation_ui.last_materialized_dir = Some(built.release_dir.clone());
                    self.curation_ui.qa_report = Some(built.qa_report);
                }
                self.runtime
                    .dispatch_closed_loop(ClosedLoopIntent::RegisterVerifiedRelease {
                        manifest: built.manifest,
                    });
                self.notice = format!(
                    "{}: {}",
                    self.tr("已生成不可变锁定发布版", "Materialized immutable release"),
                    built.release_dir.display()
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
        self.root.redraw(cx);
    }

    pub(super) fn sync_curation_ui(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        self.pull_cloud_bridge();
        self.sync_curation_cloud_session_scope(cx);
        self.poll_curation_video_frames(cx);
        self.poll_curation_materialize(cx);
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
                // Always scope local sim episodes to their own local dataset folder name;
                // never inherit an unrelated pulled `cloud_dataset_id`.
                let ds_id = root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("dataset")
                    .to_string();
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
                let owner_match = self
                    .curation_ui
                    .active_lease_owner
                    .as_ref()
                    .filter(|o| o.dataset_id == ds && o.lease_id == lid)
                    .map(|o| (Arc::clone(&o.client), Arc::clone(&o.op_lock)));
                let client_and_lock = if let Some(pair) = owner_match {
                    Ok(pair)
                } else {
                    self.resolve_curation_cloud_client_checked(cx)
                        .map(|c| (Arc::new(c), Arc::new(LeaseOpState::default())))
                };
                if let Ok((client, op_lock)) = client_and_lock {
                    let req_gen = self.curation_ui.cloud_gen;
                    let (tx, rx) = mpsc::channel();
                    self.curation_ui.cloud_in_flight = Some((req_gen, rx));
                    thread::spawn(move || {
                        let res = {
                            let _guard = op_lock.http_lock.lock().unwrap_or_else(|e| e.into_inner());
                            if op_lock.released.load(Ordering::Acquire) {
                                return;
                            }
                            client
                                .acquire_dataset_lease(&ds, Some(&lid), LEASE_TTL_MS)
                                .map(|lease| {
                                    pending_grant_for_renew(
                                        &ds,
                                        &lid,
                                        lease,
                                        Arc::clone(&client),
                                        &op_lock,
                                    )
                                })
                        };
                        let _ = tx.send(CurationCloudResult::LeaseAcquired {
                            dataset_id: ds,
                            result: res,
                            op_lock,
                        });
                        SignalToUI::set_ui_signal();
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
        if let Some(mb) = &self.curation_ui.btn_materialize {
            mb.as_button()
                .set_enabled(cx, self.curation_ui.materialize_in_flight.is_none());
        }
    }

    pub(super) fn sync_curation_frames(&mut self, cx: &mut Cx) -> bool {
        if self.section != Section::Data {
            return false;
        }
        self.poll_curation_video_frames(cx);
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
        let ds_hash = fnv1a_64(dataset_id.as_bytes()) | (1u64 << 63);
        self.sync_camera_presentation(cx, (ds_hash, ep.episode_index), channels);

        let now = Instant::now();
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
                if let Some(cached) = self.curation_ui.cam_frame_cache.get(&cache_key).cloned() {
                    if self
                        .root
                        .image(cx, path)
                        .load_image_from_data_async(cx, Path::new(&cache_key), cached)
                        .is_ok()
                    {
                        self.curation_ui.last_cam_cache_keys[i] = cache_key;
                    }
                } else if let Some(png) = ep.embedded_frame_png_bytes(key, frame_idx) {
                    let arc = Arc::new(png);
                    self.curation_ui
                        .cache_cam_frame(cache_key.clone(), arc.clone());
                    if self
                        .root
                        .image(cx, path)
                        .load_image_from_data_async(cx, Path::new(&cache_key), arc)
                        .is_ok()
                    {
                        self.curation_ui.last_cam_cache_keys[i] = cache_key;
                    }
                } else {
                    let source = if let Some((video_path, seek_s)) = ep.video_seek_spec(key, frame_idx) {
                        Some(FrameDecodeSource::Video {
                            path: video_path,
                            seek_s,
                        })
                    } else {
                        ep.external_png_candidates(key, frame_idx)
                            .map(|(primary, fallback)| FrameDecodeSource::ExternalPng {
                                primary,
                                fallback,
                            })
                    };
                    if let Some(source) = source {
                        if self.curation_ui.can_request_video_decode(&cache_key, now)
                            && self.curation_ui.video_decode_requested[i].as_deref()
                                != Some(cache_key.as_str())
                        {
                            let worker = self
                                .curation_ui
                                .video_decode_worker
                                .get_or_insert_with(VideoDecodeWorker::spawn);
                            if worker.submit(VideoDecodeReq {
                                gen: self.curation_ui.video_decode_gen,
                                slot_idx: i,
                                cache_key: cache_key.clone(),
                                source,
                            }) {
                                self.curation_ui.video_decode_requested[i] = Some(cache_key);
                            }
                        }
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
        self.pull_cloud_bridge();
        self.sync_curation_cloud_session_scope(cx);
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
            self.curation_ui.release_active_lease_best_effort();
            self.root.redraw(cx);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_source_cloud, actions) {
            self.curation_ui.source_tab = CurationSourceTab::Cloud;
            self.root.redraw(cx);
            return true;
        }
        if c_clicked(&self.curation_ui.btn_cloud_pull, actions) {
            let requested_ds_id = self
                .curation_ui
                .cloud_ds_input
                .as_ref()
                .map(|inp| inp.text().trim().to_string())
                .unwrap_or_else(|| self.curation_ui.cloud_dataset_id.clone());
            if requested_ds_id.is_empty() || self.curation_ui.cloud_in_flight.is_some() {
                return true;
            }
            if let Ok(client) = self.resolve_curation_cloud_client_checked(cx) {
                let req_gen = self.curation_ui.cloud_gen;
                let (tx, rx) = mpsc::channel();
                self.curation_ui.cloud_in_flight = Some((req_gen, rx));
                thread::spawn(move || {
                    let res = client.get_dataset_manifest(&requested_ds_id).and_then(|m| {
                        let eps = client.list_dataset_episodes(&requested_ds_id)?;
                        Ok((m, eps))
                    });
                    match res {
                        Ok((m, eps)) => {
                            let _ = tx.send(CurationCloudResult::Pulled {
                                dataset_id: requested_ds_id,
                                revision: eps.revision.max(m.revision),
                                active_lease: m.active_lease,
                                episodes: eps.episodes,
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(CurationCloudResult::PullFailed(e));
                        }
                    }
                    SignalToUI::set_ui_signal();
                });
            }
            return true;
        }
        if c_clicked(&self.curation_ui.btn_upload_queue, actions) {
            if self.curation_ui.cloud_in_flight.is_some() {
                return true;
            }
            let client = match self.resolve_curation_cloud_client_checked(cx) {
                Ok(c) => c,
                Err(_) => return true,
            };
            if let Some((idx, item)) = self
                .curation_ui
                .upload_queue
                .items
                .iter()
                .enumerate()
                .find(|(_, i)| {
                    matches!(
                        i.status,
                        UploadItemStatus::PendingManualUpload | UploadItemStatus::Failed(_)
                    )
                })
                .map(|(idx, i)| (idx, i.clone()))
            {
                let req_gen = self.curation_ui.cloud_gen;
                self.curation_ui.upload_queue.mark_uploading(idx);
                let (tx, rx) = mpsc::channel();
                self.curation_ui.cloud_in_flight = Some((req_gen, rx));
                thread::spawn(move || {
                    let result = UploadQueueState::upload_one(&client, &item);
                    let _ = tx.send(CurationCloudResult::Uploaded { idx, result });
                    SignalToUI::set_ui_signal();
                });
            }
            return true;
        }
        if c_clicked(&self.curation_ui.btn_commit_cloud, actions) {
            if self.curation_ui.cloud_in_flight.is_some() {
                return true;
            }
            let client = match self.resolve_curation_cloud_client_checked(cx) {
                Ok(c) => c,
                Err(_) => return true,
            };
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
                    let req = CommitEditsRequest {
                        base_revision: self.curation_ui.cloud_base_rev,
                        lease_id: self
                            .curation_ui
                            .active_lease
                            .as_ref()
                            .filter(|l| l.dataset_id == ds_id)
                            .map(|l| l.lease_id.clone()),
                        episode_edits: edits.clone(),
                    };
                    let req_gen = self.curation_ui.cloud_gen;
                    let (tx, rx) = mpsc::channel();
                    self.curation_ui.cloud_in_flight = Some((req_gen, rx));
                    thread::spawn(move || {
                        let result = client.commit_dataset_edits(&ds_id, &req);
                        let _ = tx.send(CurationCloudResult::Committed {
                            dataset_id: ds_id,
                            sent_edits: edits,
                            result,
                        });
                        SignalToUI::set_ui_signal();
                    });
                }
            }
            return true;
        }
        if c_clicked(&self.curation_ui.btn_conflict_keep_local, actions)
            || c_clicked(&self.curation_ui.btn_conflict_accept_cloud, actions)
        {
            if self.curation_ui.cloud_in_flight.is_some() {
                self.notice = self
                    .tr(
                        "云端操作正在进行中，请完成后再提交冲突处理。",
                        "A cloud request is still in flight; wait before resolving conflict.",
                    )
                    .into();
                self.notice_error = true;
                return true;
            }
            let client = match self.resolve_curation_cloud_client_checked(cx) {
                Ok(c) => c,
                Err(err) => {
                    self.notice = err;
                    self.notice_error = true;
                    return true;
                }
            };
            let choice = if c_clicked(&self.curation_ui.btn_conflict_accept_cloud, actions) {
                ConflictChoice::AcceptCloud
            } else {
                ConflictChoice::KeepLocal
            };
            if let Some(mut conf) = self.curation_ui.pending_conflict.take() {
                if conf.dataset_id != self.curation_ui.cloud_dataset_id {
                    self.notice = self
                        .tr(
                            "冲突所属数据集与当前云端数据集不一致，已丢弃过期冲突。",
                            "Conflict dataset does not match active cloud dataset; discarded stale conflict.",
                        )
                        .into();
                    self.notice_error = true;
                    return true;
                }
                for ep in conf.payload.conflicting_episodes.clone() {
                    conf.set_choice(ep.episode_index, choice);
                }
                let lease_id = self
                    .curation_ui
                    .active_lease
                    .as_ref()
                    .filter(|l| l.dataset_id == conf.dataset_id)
                    .map(|l| l.lease_id.as_str());
                let req = conf.build_resolved_commit_request(lease_id);
                let ds_id = conf.dataset_id.clone();
                let sent_edits = req.episode_edits.clone();
                let req_gen = self.curation_ui.cloud_gen;
                let (tx, rx) = mpsc::channel();
                self.curation_ui.cloud_in_flight = Some((req_gen, rx));
                thread::spawn(move || {
                    let result = client.commit_dataset_edits(&ds_id, &req);
                    let _ = tx.send(CurationCloudResult::Committed {
                        dataset_id: ds_id,
                        sent_edits,
                        result,
                    });
                    SignalToUI::set_ui_signal();
                });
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
            if self.curation_ui.materialize_in_flight.is_some() {
                return true;
            }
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
                let releases_root = s.data_root.join("releases");
                let (tx, rx) = mpsc::channel();
                self.curation_ui.materialize_in_flight = Some((root.clone(), rx));
                if let Some(btn) = &self.curation_ui.btn_materialize {
                    btn.as_button().set_enabled(cx, false);
                }
                self.notice = self
                    .tr(
                        "正在后台生成不可变锁定发布版…",
                        "Materializing immutable release in background…",
                    )
                    .into();
                self.notice_error = false;
                if let Err(e) = thread::Builder::new()
                    .name("curation-materialize".into())
                    .spawn(move || {
                        let res = MaterializedReleaseBuilder::build(
                            &root,
                            &releases_root,
                            &release_id,
                            &profile_id,
                            EnvironmentMode::Sim,
                            &ov,
                        );
                        let _ = tx.send(res);
                        SignalToUI::set_ui_signal();
                    })
                {
                    self.curation_ui.materialize_in_flight = None;
                    if let Some(btn) = &self.curation_ui.btn_materialize {
                        btn.as_button().set_enabled(cx, true);
                    }
                    self.notice = format!("Failed to spawn materialize worker: {e}");
                    self.notice_error = true;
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

    fn setup_curation_panel() -> (Cx, RoboticsPanel) {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let panel = cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            assert!(vm.take_errors().is_empty());
            RoboticsPanel::create(vm, Lab::Training)
        });
        (cx, panel)
    }

    #[test]
    fn red_green_pr142_fu_curation_cloud_session_switch_invalidates_state_and_drops_stale_gen() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel) = setup_curation_panel();
        let snap = RoboticsSnapshot::default();

        // (a) Signed-out -> initial sign-in (`alice`) preserves local PendingManualUpload items (G35).
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:18080".into(),
            String::new(),
            None,
            true,
            true,
            "logged out".into(),
            0,
        );
        panel.sync_curation_ui(&mut cx, &snap);
        panel.curation_ui.upload_queue.enqueue(UploadQueueItem {
            local_dataset_root: PathBuf::from("/tmp/sim-local-g35"),
            dataset_id: "sim-local-g35".into(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        });
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:18080".into(),
            "tok-a".into(),
            Some("alice".into()),
            true,
            true,
            "ok".into(),
            1,
        );
        panel.sync_curation_ui(&mut cx, &snap);
        assert_eq!(
            panel.curation_ui.upload_queue.items.len(),
            1,
            "initial sign-in must preserve pending local episode recorded while logged out (G35)"
        );
        assert_eq!(
            panel.curation_ui.upload_queue.items[0].dataset_id,
            "sim-local-g35"
        );

        // (b) Account/server switch (`alice` -> `bob`) clears ALL cloud state & upload queue.
        let old_gen = panel.curation_ui.cloud_gen;
        panel.curation_ui.cloud_dataset_id = "ds-alice".into();
        panel.curation_ui.cloud_base_rev = 3;
        panel.curation_ui.cloud_remote_rev = 4;
        panel.curation_ui.active_lease = Some(ActiveLeaseHandle {
            dataset_id: "ds-alice".into(),
            lease_id: "lease-1".into(),
            holder_subject: "alice".into(),
            expires_at_ms: 99_999.0,
            last_heartbeat: Instant::now(),
        });
        panel.curation_ui.upload_queue.enqueue(UploadQueueItem {
            local_dataset_root: PathBuf::from("/tmp/ds-a"),
            dataset_id: "ds-alice".into(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        });
        panel.curation_ui.pending_conflict = Some(PendingEditConflict::new(
            "ds-alice".into(),
            dorobot_studio_core::collection_task_client::EditConflictPayload {
                server_revision: 5,
                base_revision: 3,
                conflicting_episodes: Vec::new(),
                non_conflicting_episodes: Vec::new(),
            },
            Vec::new(),
        ));
        let (tx, rx) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((old_gen, rx));
        tx.send(CurationCloudResult::Pulled {
            dataset_id: "ds-alice".into(),
            revision: 99,
            active_lease: None,
            episodes: Vec::new(),
        })
        .unwrap();

        // Switch account/server via cloud_bridge.
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:18081".into(),
            "tok-b".into(),
            Some("bob".into()),
            true,
            true,
            "ok".into(),
            1,
        );
        panel.sync_curation_ui(&mut cx, &snap);
        assert!(panel.curation_ui.cloud_gen > old_gen);
        assert!(panel.curation_ui.cloud_dataset_id.is_empty());
        assert_eq!(panel.curation_ui.cloud_remote_rev, 0);
        assert!(panel.curation_ui.active_lease.is_none());
        assert!(panel.curation_ui.upload_queue.items.is_empty());
        assert!(panel.curation_ui.pending_conflict.is_none());
        assert!(panel.curation_ui.cloud_in_flight.is_none());

        // Even if a stale result is injected directly with old_gen, poll drops it silently.
        let (stx, srx) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((old_gen, srx));
        stx.send(CurationCloudResult::Pulled {
            dataset_id: "stale-alice-ds".into(),
            revision: 77,
            active_lease: None,
            episodes: Vec::new(),
        })
        .unwrap();
        panel.poll_curation_cloud(&mut cx);
        assert!(panel.curation_ui.cloud_dataset_id.is_empty());
        assert_eq!(panel.curation_ui.cloud_remote_rev, 0);
    }

    #[test]
    fn red_green_pr142_fu_curation_session_watermark_relogin_input_reset_and_dataset_isolation() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel) = setup_curation_panel();
        panel.section = Section::Data;
        let snap = RoboticsSnapshot::default();
        let mock = std::sync::Arc::new(std::sync::Mutex::new(
            crate::plugin_runtime::MockPluginRuntime::default(),
        ));
        mock.lock().unwrap().unified.last_saved_local_episode = Some((
            PathBuf::from("/tmp/sim-ep-a"),
            0,
            "unitree_g1_23dof_dex1".into(),
        ));
        panel.set_runtime(crate::plugin_runtime::PluginRuntimeHandle::mock(mock.clone()));

        let ds_inp = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Input{width:Fill height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        panel.curation_ui.cloud_ds_input = Some(ds_inp.clone());

        // Signed-out status update must NOT wipe pending local upload items.
        // Use use_local_demo_server=false so an unrelated live local demo server from
        // another test in the process does not rewrite http://127.0.0.1:18080.
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:18080".into(),
            String::new(),
            None,
            false,
            false,
            "signed out A".into(),
            0,
        );
        panel.sync_curation_ui(&mut cx, &snap);
        assert_eq!(panel.curation_ui.upload_queue.items.len(), 1);
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:18080".into(),
            String::new(),
            None,
            false,
            false,
            "signed out status changed".into(),
            2,
        );
        panel.sync_curation_ui(&mut cx, &snap);
        assert_eq!(panel.curation_ui.upload_queue.items.len(), 1);

        // Initial sign-in preserves Episode A; mount dataset input.
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:18080".into(),
            "tok-alice".into(),
            Some("alice".into()),
            false,
            false,
            "ok".into(),
            1,
        );
        panel.sync_curation_ui(&mut cx, &snap);
        assert_eq!(panel.curation_ui.upload_queue.items.len(), 1);
        ds_inp.set_text(&mut cx, "ds-alice");
        panel.curation_ui.cloud_dataset_id = "ds-alice".into();
        panel.curation_ui.cloud_base_rev = 3;
        panel.curation_ui.cloud_remote_rev = 3;
        panel.curation_ui.dirty_episode_indices.insert(0);

        // Cross-dataset upload receipt (ds-other) must NOT clear ds-alice dirty or advance rev.
        let (utx, urx) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((panel.curation_ui.cloud_gen, urx));
        utx.send(CurationCloudResult::Uploaded {
            idx: 0,
            result: Ok(UploadEpisodeReceipt {
                record_id: "rec-other".into(),
                dataset_id: "ds-other".into(),
                episode_index: 0,
                dataset_revision: 99,
                sha256: "0".repeat(64),
            }),
        })
        .unwrap();
        panel.poll_curation_cloud(&mut cx);
        assert!(panel.curation_ui.dirty_episode_indices.contains(&0));
        assert_eq!(panel.curation_ui.cloud_base_rev, 3);
        assert_eq!(panel.curation_ui.cloud_remote_rev, 3);

        // Pulling a different dataset clears old lease, conflict, and dirty set.
        panel.curation_ui.active_lease = Some(ActiveLeaseHandle {
            dataset_id: "ds-alice".into(),
            lease_id: "lease-old".into(),
            holder_subject: "alice".into(),
            expires_at_ms: 99_999.0,
            last_heartbeat: Instant::now(),
        });
        panel.curation_ui.pending_conflict = Some(PendingEditConflict::new(
            "ds-alice".into(),
            dorobot_studio_core::collection_task_client::EditConflictPayload {
                server_revision: 4,
                base_revision: 3,
                conflicting_episodes: Vec::new(),
                non_conflicting_episodes: Vec::new(),
            },
            Vec::new(),
        ));
        let (ptx, prx) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((panel.curation_ui.cloud_gen, prx));
        ptx.send(CurationCloudResult::Pulled {
            dataset_id: "ds-c".into(),
            revision: 12,
            active_lease: None,
            episodes: Vec::new(),
        })
        .unwrap();
        panel.poll_curation_cloud(&mut cx);
        assert_eq!(panel.curation_ui.cloud_dataset_id, "ds-c");
        assert_eq!(panel.curation_ui.cloud_base_rev, 12);
        assert!(panel.curation_ui.active_lease.is_none());
        assert!(panel.curation_ui.dirty_episode_indices.is_empty());
        assert!(panel.curation_ui.pending_conflict.is_none());

        // Same-user logout + relogin BETWEEN syncs must invalidate state, clear cloud_ds_input,
        // and NEVER re-enqueue Alice's already-consumed episode A.
        let gen_before_relogin = panel.curation_ui.cloud_gen;
        dorobot_studio_core::cloud_bridge::reset_session("logout".into());
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:18080".into(),
            "tok-alice".into(),
            Some("alice".into()),
            false,
            false,
            "ok".into(),
            1,
        );
        panel.sync_curation_ui(&mut cx, &snap);
        assert!(panel.curation_ui.cloud_gen > gen_before_relogin);
        assert!(panel.curation_ui.cloud_dataset_id.is_empty());
        assert_eq!(ds_inp.text(), "");
        assert!(
            panel.curation_ui.upload_queue.items.is_empty(),
            "consumed episode A must never re-enqueue after logout/relogin"
        );

        // Recording a brand new Episode B DOES enqueue.
        mock.lock().unwrap().unified.last_saved_local_episode = Some((
            PathBuf::from("/tmp/sim-ep-b"),
            1,
            "unitree_g1_23dof_dex1".into(),
        ));
        panel.sync_curation_ui(&mut cx, &snap);
        assert_eq!(panel.curation_ui.upload_queue.items.len(), 1);
        assert_eq!(panel.curation_ui.upload_queue.items[0].dataset_id, "sim-ep-b");

        // Action entry aborts if bridge switched to Bob right before button click.
        let up_btn = c_btn(&mut cx, "Upload", true);
        panel.curation_ui.btn_upload_queue = Some(up_btn.clone());
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:18081".into(),
            "tok-bob".into(),
            Some("bob".into()),
            true,
            true,
            "ok".into(),
            1,
        );
        let acts = cx.capture_actions(|cx| {
            cx.widget_action(
                up_btn.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        assert!(panel.handle_curation_actions(&mut cx, &acts, &snap));
        assert!(panel.curation_ui.cloud_in_flight.is_none());
        assert!(panel.curation_ui.upload_queue.items.is_empty());
    }

    #[test]
    fn red_green_pr142_fu_video_worker_round_robin_drop_nonblocking_and_cache_eviction() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel) = setup_curation_panel();
        // (a) 97-frame bounded FIFO cache evicts oldest key.
        for i in 0..97usize {
            panel
                .curation_ui
                .cache_cam_frame(format!("k-{i}"), Arc::new(vec![i as u8]));
        }
        assert_eq!(panel.curation_ui.cam_frame_cache.len(), CAM_FRAME_CACHE_CAP);
        assert!(!panel.curation_ui.cam_frame_cache.contains_key("k-0"));
        assert!(panel.curation_ui.cam_frame_cache.contains_key("k-96"));

        // (b) Dataset identity hash differs across datasets sharing episode_index=0.
        assert_ne!(
            fnv1a_64(b"ds-a") | (1u64 << 63),
            fnv1a_64(b"ds-b") | (1u64 << 63)
        );

        // (c) Bounded retry backoff.
        let now = Instant::now();
        panel
            .curation_ui
            .video_decode_failures
            .insert("fail-k".into(), (1, now));
        assert!(!panel.curation_ui.can_request_video_decode("fail-k", now));
        assert!(panel
            .curation_ui
            .can_request_video_decode("fail-k", now + VIDEO_DECODE_RETRY_BACKOFF));
        panel
            .curation_ui
            .video_decode_failures
            .insert("fail-k".into(), (VIDEO_DECODE_RETRY_MAX, now));
        assert!(!panel
            .curation_ui
            .can_request_video_decode("fail-k", now + Duration::from_secs(60)));

        // (d) 3-slot round-robin fairness: keep slot 0 constantly re-queued so lowest-index-first
        // would starve slots 1 and 2; round-robin must serve 0 -> 1 -> 2.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = Arc::clone(&seen);
        let worker_cell: Arc<Mutex<Option<VideoDecodeWorker>>> = Arc::new(Mutex::new(None));
        let worker_ref = Arc::clone(&worker_cell);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let gate_bg = Arc::clone(&gate);
        let worker = VideoDecodeWorker::spawn_with_decoder(Arc::new(move |src, _| {
            let slot = match src {
                FrameDecodeSource::Video { path, .. } => {
                    path.to_string_lossy().parse::<usize>().unwrap_or(99)
                }
                _ => 99,
            };
            if slot == 0 {
                let (lock, cv) = &*gate_bg;
                let mut g = lock.lock().unwrap();
                while !*g {
                    g = cv.wait(g).unwrap();
                }
            }
            let mut log = seen_bg.lock().unwrap();
            if log.len() < 3 {
                log.push(slot);
            }
            if slot == 0 && log.len() == 1 {
                if let Some(w) = worker_ref.lock().unwrap().as_ref() {
                    let _ = w.submit(VideoDecodeReq {
                        gen: 1,
                        slot_idx: 0,
                        cache_key: "s-0-again".into(),
                        source: FrameDecodeSource::Video {
                            path: PathBuf::from("0"),
                            seek_s: 0.0,
                        },
                    });
                }
            }
            Some(b"\x89PNG\r\n\x1a\nok".to_vec())
        }));
        for s in 0..3usize {
            assert!(worker.submit(VideoDecodeReq {
                gen: 1,
                slot_idx: s,
                cache_key: format!("s-{s}"),
                source: FrameDecodeSource::Video {
                    path: PathBuf::from(s.to_string()),
                    seek_s: 0.0,
                },
            }));
        }
        *worker_cell.lock().unwrap() = Some(worker);
        std::thread::sleep(Duration::from_millis(25));
        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while seen.lock().unwrap().len() < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*seen.lock().unwrap(), vec![0, 1, 2]);
        // Break self-reference cycle before dropping.
        drop(worker_cell.lock().unwrap().take());

        // (e) Dropping a worker with a hung decoder returns promptly without blocking UI thread.
        let hang_worker = VideoDecodeWorker::spawn_with_decoder(Arc::new(|_, _| {
            std::thread::sleep(Duration::from_secs(2));
            None
        }));
        assert!(hang_worker.submit(VideoDecodeReq {
            gen: 1,
            slot_idx: 0,
            cache_key: "hang".into(),
            source: FrameDecodeSource::Video {
                path: PathBuf::from("0"),
                seek_s: 0.0,
            },
        }));
        std::thread::sleep(Duration::from_millis(20));
        let t0 = Instant::now();
        drop(hang_worker);
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "VideoDecodeWorker Drop must detach hung decoder instead of blocking UI, took {:?}",
            t0.elapsed()
        );
        let _ = &mut cx;
    }

    #[test]
    fn red_green_pr142_fu_curation_conflict_respects_cloud_in_flight_upload() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel) = setup_curation_panel();
        panel.section = Section::Data;
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:18080".into(),
            "tok".into(),
            Some("alice".into()),
            false,
            false,
            "ok".into(),
            1,
        );
        panel.pull_cloud_bridge();
        let snap = RoboticsSnapshot::default();
        panel.sync_curation_cloud_session_scope(&mut cx);

        let btn = c_btn(&mut cx, "Keep Local", true);
        panel.curation_ui.btn_conflict_keep_local = Some(btn.clone());
        panel.curation_ui.upload_queue.enqueue(UploadQueueItem {
            local_dataset_root: PathBuf::from("/tmp/ds-up"),
            dataset_id: "ds-up".into(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::Uploading,
        });
        panel.curation_ui.pending_conflict = Some(PendingEditConflict::new(
            "ds-up".into(),
            dorobot_studio_core::collection_task_client::EditConflictPayload {
                server_revision: 4,
                base_revision: 3,
                conflicting_episodes: Vec::new(),
                non_conflicting_episodes: Vec::new(),
            },
            Vec::new(),
        ));
        let (tx, rx) = mpsc::channel();
        panel
            .curation_ui
            .cloud_in_flight = Some((panel.curation_ui.cloud_gen, rx));

        let acts = cx.capture_actions(|cx| {
            cx.widget_action(
                btn.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        let handled = panel.handle_curation_actions(&mut cx, &acts, &snap);
        assert!(handled);
        assert!(panel.curation_ui.pending_conflict.is_some());
        assert!(panel.notice_error);

        // Original in-flight upload receiver is preserved and completes cleanly.
        tx.send(CurationCloudResult::Uploaded {
            idx: 0,
            result: Ok(UploadEpisodeReceipt {
                record_id: "rec-1".into(),
                dataset_id: "ds-up".into(),
                episode_index: 0,
                dataset_revision: 5,
                sha256: "0".repeat(64),
            }),
        })
        .unwrap();
        panel.poll_curation_cloud(&mut cx);
        assert!(matches!(
            panel.curation_ui.upload_queue.items[0].status,
            UploadItemStatus::Uploaded { dataset_revision: 5, .. }
        ));
    }

    #[test]
    fn red_green_pr142_fu_curation_local_sim_episode_never_uses_pulled_cloud_dataset_id() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel) = setup_curation_panel();
        let mock = std::sync::Arc::new(std::sync::Mutex::new(
            crate::plugin_runtime::MockPluginRuntime::default(),
        ));
        mock.lock().unwrap().unified.last_saved_local_episode = Some((
            PathBuf::from("/tmp/sim-g1-local-ep"),
            0,
            "unitree_g1_23dof_dex1".into(),
        ));
        let shared = crate::plugin_runtime::PluginRuntimeHandle::mock(mock);
        panel.set_runtime(shared);
        panel.curation_ui.cloud_dataset_id = "other-robot-cloud-ds".into();
        let snap = RoboticsSnapshot::default();
        panel.sync_curation_ui(&mut cx, &snap);
        assert_eq!(panel.curation_ui.upload_queue.items.len(), 1);
        assert_eq!(
            panel.curation_ui.upload_queue.items[0].dataset_id,
            "sim-g1-local-ep"
        );
    }

    #[test]
    fn red_green_pr142_fu_curation_episode_media_arc_and_nonblocking_video_decode() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel) = setup_curation_panel();
        panel.section = Section::Data;
        let mut cam_sources = BTreeMap::new();
        cam_sources.insert(
            "observation.images.head_rgb".to_string(),
            crate::curation::media_reader::CameraMediaSource::VideoFile {
                path: PathBuf::from("/nonexistent/test-video.mp4"),
                from_timestamp_s: 0.0,
                to_timestamp_s: 1.0,
            },
        );
        let ep = EpisodeMedia::new_for_test(
            0,
            "unitree_g1_23dof_dex1".into(),
            10.0,
            vec!["j0".into()],
            vec![dorobot_studio_core::data::EpisodeFrame {
                frame_index: 0,
                timestamp: 0.0,
                state: vec![0.0],
                action: vec![0.0],
            }],
            cam_sources,
        );
        let arc = Arc::new(ep);
        assert_eq!(Arc::strong_count(&arc), 1);
        panel.curation_ui.loaded_ep_media = Some(Arc::clone(&arc));
        panel.curation_ui.overlay = Some(CurationOverlay {
            schema_version: "1".into(),
            dataset_id: "ds-video".into(),
            raw_dataset_root: PathBuf::from("/tmp/ds-video"),
            raw_fingerprint_sha256: "0".repeat(64),
            updated_at_utc: "2026-12-30T00:00:00Z".into(),
            episodes: BTreeMap::from([(
                0,
                crate::curation::overlay::EpisodeCuration {
                    enabled: true,
                    trim_start_frame: 0,
                    trim_end_frame: 1,
                    trim_start_s: 0.0,
                    trim_end_s: 0.1,
                    substep_markers: Vec::new(),
                    quality_tags: Vec::new(),
                    note: String::new(),
                    auto_trimmed_idle: false,
                },
            )]),
        });
        let cur_gen = panel.curation_ui.video_decode_gen;
        let t0 = Instant::now();
        let _ = panel.sync_curation_frames(&mut cx);
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(120),
            "sync_curation_frames must return immediately without UI-thread ffmpeg, took {elapsed:?}"
        );
        assert_eq!(Arc::strong_count(&arc), 2);
        assert!(panel.curation_ui.video_decode_requested[0].is_some());

        // Stale video decode response must be ignored and never populate cache.
        let stale_key = "cur:ds-video:0:0:observation.images.head_rgb".to_string();
        panel.apply_video_decode_resp(
            &mut cx,
            VideoDecodeResp {
                gen: cur_gen.wrapping_sub(1),
                slot_idx: 0,
                cache_key: stale_key.clone(),
                png: Some(b"\x89PNG\r\n\x1a\nstale".to_vec()),
            },
        );
        assert!(!panel.curation_ui.cam_frame_cache.contains_key(&stale_key));
        // Drop worker cleanly.
        panel.curation_ui.video_decode_worker = None;
    }

    #[test]
    fn red_green_pr155_self_publish_syncs_auth_epoch_and_survives_other_panel_status_update() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel) = setup_curation_panel();
        panel.section = Section::Data;
        let snap = RoboticsSnapshot::default();

        // 1. Start signed out with one local pending upload item.
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:18080".into(),
            String::new(),
            None,
            false,
            false,
            "signed out".into(),
            0,
        );
        panel.curation_ui.upload_queue.enqueue(UploadQueueItem {
            local_dataset_root: PathBuf::from("/tmp/sim-local-pr155"),
            dataset_id: "sim-local-pr155".into(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        });
        panel.sync_curation_ui(&mut cx, &snap);
        assert_eq!(panel.curation_ui.upload_queue.items.len(), 1);

        // 2. Sign in on THIS panel and publish to cloud_bridge.
        panel.cloud_session.active_cloud_url = "http://127.0.0.1:18080".into();
        panel.cloud_session.active_token = "tok-alice".into();
        panel.cloud_session.settings.use_local_demo_server = false;
        panel.cloud_session.settings.saved_username = "alice".into();
        panel.cloud_session.boot_phase = crate::cloud_settings::CloudBootPhase::Ready;
        panel.cloud_session.principal = Some(
            dorobot_studio_core::collection_task_client::AuthMeResponse {
                subject: "alice".into(),
                role: "member".into(),
                projects: Vec::new(),
                local_test_server: false,
            },
        );
        panel.publish_cloud_bridge();

        // 3. Initial signed-out -> signed-in sync preserves PendingManualUpload item.
        panel.sync_curation_ui(&mut cx, &snap);
        assert_eq!(panel.curation_ui.upload_queue.items.len(), 1);

        // 4. Populate active lease and in-flight jobs on both task_ui and curation_ui.
        let old_task_gen = panel.task_ui.cloud_session_gen;
        let old_cur_gen = panel.curation_ui.cloud_gen;
        panel.curation_ui.active_lease = Some(ActiveLeaseHandle {
            dataset_id: "ds-alice".into(),
            lease_id: "lease-pr155".into(),
            holder_subject: "alice".into(),
            expires_at_ms: 99_999.0,
            last_heartbeat: Instant::now(),
        });
        let (_ctx, crx) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((old_cur_gen, crx));
        panel.seed_cloud_in_flight_for_test("list_tasks");

        // 5. Benign status-text-only update from another publisher (same origin/user/token).
        let is_local = panel
            .runtime
            .is_local_cloud_url(&panel.cloud_session.active_cloud_url);
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:18080".into(),
            "tok-alice".into(),
            Some("alice".into()),
            is_local,
            false,
            "benign status refresh".into(),
            1,
        );

        // 6. Sync must NOT treat self-published auth_epoch as an auth change.
        panel.sync_curation_ui(&mut cx, &snap);
        assert_eq!(panel.task_ui.cloud_session_gen, old_task_gen);
        assert_eq!(panel.curation_ui.cloud_gen, old_cur_gen);
        assert_eq!(panel.curation_ui.upload_queue.items.len(), 1);
        assert!(panel.curation_ui.active_lease.is_some());
        assert!(panel.curation_ui.cloud_in_flight.is_some());
        assert!(panel.has_cloud_in_flight_for_test());
    }

    #[test]
    fn red_green_pr155_worker_cancels_inflight_on_episode_switch_and_handles_external_png_async() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel) = setup_curation_panel();
        panel.section = Section::Data;
        let ui_tid = thread::current().id();
        let seen_tids = Arc::new(Mutex::new(Vec::new()));
        let seen_tids_bg = Arc::clone(&seen_tids);
        let entered_old = Arc::new(AtomicBool::new(false));
        let entered_old_bg = Arc::clone(&entered_old);
        let cancelled_old = Arc::new(AtomicBool::new(false));
        let cancelled_old_bg = Arc::clone(&cancelled_old);
        let new_done = Arc::new(AtomicBool::new(false));
        let new_done_bg = Arc::clone(&new_done);
        let ext_png_seen = Arc::new(AtomicBool::new(false));
        let ext_png_seen_bg = Arc::clone(&ext_png_seen);
        let png_payload = b"\x89PNG\r\n\x1a\nfake-async-png".to_vec();
        let png_payload_bg = png_payload.clone();

        panel.curation_ui.video_decode_worker = Some(VideoDecodeWorker::spawn_with_decoder(
            Arc::new(move |src, cancel| {
                seen_tids_bg.lock().unwrap().push(thread::current().id());
                match src {
                    FrameDecodeSource::Video { path, .. } => {
                        let name = path.to_string_lossy();
                        if name.contains("old-blocking") {
                            entered_old_bg.store(true, Ordering::Release);
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while !cancel.load(Ordering::Acquire) && Instant::now() < deadline {
                                thread::sleep(Duration::from_millis(10));
                            }
                            if cancel.load(Ordering::Acquire) {
                                cancelled_old_bg.store(true, Ordering::Release);
                            }
                            None
                        } else {
                            new_done_bg.store(true, Ordering::Release);
                            Some(png_payload_bg.clone())
                        }
                    }
                    FrameDecodeSource::ExternalPng { .. } => {
                        ext_png_seen_bg.store(true, Ordering::Release);
                        Some(png_payload_bg.clone())
                    }
                }
            }),
        ));

        let make_ep = |idx: u64, src: crate::curation::media_reader::CameraMediaSource| {
            let mut cam_sources = BTreeMap::new();
            cam_sources.insert("observation.images.head_rgb".to_string(), src);
            Arc::new(EpisodeMedia::new_for_test(
                idx,
                "unitree_g1_23dof_dex1".into(),
                10.0,
                vec!["j0".into()],
                vec![dorobot_studio_core::data::EpisodeFrame {
                    frame_index: 0,
                    timestamp: 0.0,
                    state: vec![0.0],
                    action: vec![0.0],
                }],
                cam_sources,
            ))
        };
        let make_ov = |idx: u64| CurationOverlay {
            schema_version: "1".into(),
            dataset_id: "ds-cancel".into(),
            raw_dataset_root: PathBuf::from("/tmp/ds-cancel"),
            raw_fingerprint_sha256: "0".repeat(64),
            updated_at_utc: "2026-12-30T00:00:00Z".into(),
            episodes: BTreeMap::from([(
                idx,
                crate::curation::overlay::EpisodeCuration {
                    enabled: true,
                    trim_start_frame: 0,
                    trim_end_frame: 1,
                    trim_start_s: 0.0,
                    trim_end_s: 0.1,
                    substep_markers: Vec::new(),
                    quality_tags: Vec::new(),
                    note: String::new(),
                    auto_trimmed_idle: false,
                },
            )]),
        };

        // 1. Start blocking video decode on episode 0; UI sync returns immediately.
        panel.curation_ui.loaded_ep_media = Some(make_ep(
            0,
            crate::curation::media_reader::CameraMediaSource::VideoFile {
                path: PathBuf::from("/tmp/old-blocking.mp4"),
                from_timestamp_s: 0.0,
                to_timestamp_s: 1.0,
            },
        ));
        panel.curation_ui.overlay = Some(make_ov(0));
        let _ = panel.sync_curation_frames(&mut cx);
        let dl = Instant::now() + Duration::from_secs(2);
        while !entered_old.load(Ordering::Acquire) && Instant::now() < dl {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(entered_old.load(Ordering::Acquire));

        // 2. Switch episode -> reset_video_decode_state MUST cancel in-flight decode so ep 1 runs on the SAME worker thread.
        panel.curation_ui.loaded_ep_media = Some(make_ep(
            1,
            crate::curation::media_reader::CameraMediaSource::VideoFile {
                path: PathBuf::from("/tmp/new-fast.mp4"),
                from_timestamp_s: 0.0,
                to_timestamp_s: 1.0,
            },
        ));
        panel.curation_ui.overlay = Some(make_ov(1));
        panel.curation_ui.reset_video_decode_state();
        let _ = panel.sync_curation_frames(&mut cx);
        let dl2 = Instant::now() + Duration::from_secs(2);
        while (!cancelled_old.load(Ordering::Acquire) || !new_done.load(Ordering::Acquire))
            && Instant::now() < dl2
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(cancelled_old.load(Ordering::Acquire), "switching episode must cancel in-flight decode");
        assert!(new_done.load(Ordering::Acquire), "new episode decode must complete promptly");
        // Cancelled old decode must not record failure penalty.
        assert!(panel.curation_ui.video_decode_failures.is_empty());

        // 3. ExternalPngDir cache miss MUST dispatch to background worker (never UI thread fs::read).
        let tmp_dir = tempfile::tempdir().unwrap();
        panel.curation_ui.loaded_ep_media = Some(make_ep(
            2,
            crate::curation::media_reader::CameraMediaSource::ExternalPngDir {
                dir: tmp_dir.path().to_path_buf(),
            },
        ));
        panel.curation_ui.overlay = Some(make_ov(2));
        panel.curation_ui.reset_video_decode_state();
        let _ = panel.sync_curation_frames(&mut cx);
        assert!(panel.curation_ui.cam_frame_cache.is_empty(), "ExternalPngDir miss must not synchronously populate cache on UI thread");
        let dl3 = Instant::now() + Duration::from_secs(2);
        while !ext_png_seen.load(Ordering::Acquire) && Instant::now() < dl3 {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(ext_png_seen.load(Ordering::Acquire));
        panel.poll_curation_video_frames(&mut cx);
        assert!(panel.curation_ui.cam_frame_cache.contains_key("cur:ds-cancel:2:0:observation.images.head_rgb"));

        let tids = seen_tids.lock().unwrap();
        assert!(tids.iter().all(|&t| t != ui_tid));
        let first_tid = tids[0];
        assert!(tids.iter().all(|&t| t == first_tid), "must preserve single worker thread invariant");
        drop(tids);
        panel.curation_ui.video_decode_worker = None;
    }

    #[test]
    fn red_green_pr155_cache_byte_budget_and_bounded_failure_map() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (_cx, mut panel) = setup_curation_panel();
        // Byte budget evicts oldest frames even when total count << 96.
        let big = Arc::new(vec![1u8; 25 * 1024 * 1024]);
        panel.curation_ui.cache_cam_frame("b0".into(), Arc::clone(&big));
        panel.curation_ui.cache_cam_frame("b1".into(), Arc::clone(&big));
        panel.curation_ui.cache_cam_frame("b2".into(), Arc::clone(&big));
        assert!(panel.curation_ui.cam_frame_cache_bytes <= CAM_FRAME_CACHE_MAX_BYTES);
        assert!(!panel.curation_ui.cam_frame_cache.contains_key("b0"));
        assert!(panel.curation_ui.cam_frame_cache.contains_key("b1"));
        assert!(panel.curation_ui.cam_frame_cache.contains_key("b2"));

        // Single oversized frame must NOT wipe existing cache.
        let huge = Arc::new(vec![2u8; CAM_FRAME_CACHE_MAX_BYTES + 1]);
        panel.curation_ui.cache_cam_frame("too-big".into(), huge);
        assert!(!panel.curation_ui.cam_frame_cache.contains_key("too-big"));
        assert!(panel.curation_ui.cam_frame_cache.contains_key("b1"));
        assert!(panel.curation_ui.cam_frame_cache.contains_key("b2"));

        // Failure map caps at VIDEO_DECODE_FAILURE_CAP and clears on success.
        let now = Instant::now();
        for i in 0..(VIDEO_DECODE_FAILURE_CAP + 10) {
            panel.curation_ui.record_video_decode_failure(format!("f-{i}"), now);
        }
        assert_eq!(panel.curation_ui.video_decode_failures.len(), VIDEO_DECODE_FAILURE_CAP);
        assert!(!panel.curation_ui.video_decode_failures.contains_key("f-0"));
        let newest = format!("f-{}", VIDEO_DECODE_FAILURE_CAP + 9);
        assert!(panel.curation_ui.video_decode_failures.contains_key(&newest));
        panel.curation_ui.clear_video_decode_failure(&newest);
        assert!(!panel.curation_ui.video_decode_failures.contains_key(&newest));
    }

    #[test]
    fn red_green_pr155_invalidate_releases_lease_with_original_client_and_failed_pull_preserves_dataset() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let mut server =
            dorobot_studio_core::local_cloud_demo_server::LocalCloudDemoServer::start()
                .expect("start local cloud demo server");
        let base_url = server.base_url().to_string();
        let (alice_client, _) = CloudTaskClient::login_password(
            &base_url,
            "dora",
            "dora123",
            dorobot_studio_core::collection_task_client::CloudEndpointPolicy::default(),
        )
        .expect("dora client");
        let alice = Arc::new(alice_client);
        let (bob_client, _) = CloudTaskClient::login_password(
            &base_url,
            "bob",
            "bob123",
            dorobot_studio_core::collection_task_client::CloudEndpointPolicy::default(),
        )
        .expect("bob client");
        let bob = Arc::new(bob_client);
        let lease_a = alice
            .acquire_dataset_lease("ds-pr155-rel", None, LEASE_TTL_MS)
            .expect("alice lease");
        assert!(
            bob.acquire_dataset_lease("ds-pr155-rel", None, LEASE_TTL_MS)
                .is_err(),
            "bob must be locked while alice holds lease"
        );

        let (mut cx, mut panel) = setup_curation_panel();
        panel.section = Section::Data;
        panel.curation_ui.cloud_dataset_id = "ds-pr155-rel".into();
        panel.curation_ui.active_lease = Some(ActiveLeaseHandle {
            dataset_id: lease_a.dataset_id.clone(),
            lease_id: lease_a.lease_id.clone(),
            holder_subject: lease_a.holder_subject.clone(),
            expires_at_ms: lease_a.expires_at_ms,
            last_heartbeat: Instant::now(),
        });
        panel.curation_ui.active_lease_owner = Some(LeaseOwnership {
            dataset_id: lease_a.dataset_id.clone(),
            lease_id: lease_a.lease_id.clone(),
            client: Arc::clone(&alice),
            op_lock: Arc::new(LeaseOpState::default()),
        });

        // 1. Account switch invalidation MUST release Alice's lease using Alice's client so Bob can acquire immediately.
        panel.curation_ui.invalidate_cloud_state(&mut cx, false);
        let dl = Instant::now() + Duration::from_secs(3);
        let mut bob_acquired = None;
        while Instant::now() < dl {
            if let Ok(lb) = bob.acquire_dataset_lease("ds-pr155-rel", None, LEASE_TTL_MS) {
                bob_acquired = Some(lb);
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let lb = bob_acquired.expect("bob must acquire lease immediately after alice invalidation");
        let _ = bob.release_dataset_lease("ds-pr155-rel", &lb.lease_id);

        // 2. Late LeaseAcquired arriving after cloud_gen bump MUST be released with the acquiring client.
        let lease_late = alice
            .acquire_dataset_lease("ds-pr155-late", None, LEASE_TTL_MS)
            .expect("alice late lease");
        let old_gen = panel.curation_ui.cloud_gen;
        let (tx, rx) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((old_gen, rx));
        let op_late = Arc::new(LeaseOpState::default());
        tx.send(CurationCloudResult::LeaseAcquired {
            dataset_id: lease_late.dataset_id.clone(),
            result: Ok(PendingLeaseGrant::new(
                lease_late,
                Arc::clone(&alice),
                Arc::clone(&op_late),
            )),
            op_lock: op_late,
        })
        .unwrap();
        panel.curation_ui.invalidate_cloud_state(&mut cx, false);
        let dl2 = Instant::now() + Duration::from_secs(3);
        let mut bob_late_ok = false;
        while Instant::now() < dl2 {
            if let Ok(lb2) = bob.acquire_dataset_lease("ds-pr155-late", None, LEASE_TTL_MS) {
                let _ = bob.release_dataset_lease("ds-pr155-late", &lb2.lease_id);
                bob_late_ok = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(bob_late_ok, "stale buffered LeaseAcquired must release via original client");

        // 3. Failed pull MUST preserve prior cloud_dataset_id.
        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:1".into(),
            "tok-test".into(),
            Some("dora".into()),
            true,
            false,
            "ok".into(),
            1,
        );
        panel.pull_cloud_bridge();
        panel.sync_curation_cloud_session_scope(&mut cx);
        let ds_inp = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Input{width:Fill height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        ds_inp.set_text(&mut cx, "ds-nonexistent-switch");
        panel.curation_ui.cloud_ds_input = Some(ds_inp);
        panel.curation_ui.cloud_dataset_id = "ds-keep-me".into();
        let pull_btn = c_btn(&mut cx, "Pull", true);
        panel.curation_ui.btn_cloud_pull = Some(pull_btn.clone());
        let acts = cx.capture_actions(|cx| {
            cx.widget_action(pull_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
        });
        let snap = RoboticsSnapshot::default();
        let _ = panel.handle_curation_actions(&mut cx, &acts, &snap);
        let dl_pull = Instant::now() + Duration::from_secs(5);
        while panel.curation_ui.cloud_in_flight.is_some() && Instant::now() < dl_pull {
            panel.poll_curation_cloud(&mut cx);
            thread::sleep(Duration::from_millis(15));
        }
        assert!(panel.curation_ui.cloud_in_flight.is_none());
        assert!(panel.notice_error);
        assert_eq!(panel.curation_ui.cloud_dataset_id, "ds-keep-me");
        server.stop();
    }

    #[test]
    fn red_green_pr155_async_materialize_disables_button_and_completes_via_poll() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel) = setup_curation_panel();
        panel.section = Section::Data;
        let btn = c_btn(&mut cx, "Materialize", true);
        panel.curation_ui.btn_materialize = Some(btn.clone());
        let (tx, rx) = mpsc::channel();
        let origin_a = PathBuf::from("ds-origin-a");
        panel.curation_ui.reader_root = Some(origin_a.clone());
        panel.curation_ui.materialize_in_flight = Some((origin_a.clone(), rx));
        let snap = RoboticsSnapshot::default();
        panel.sync_curation_ui(&mut cx, &snap);
        assert!(panel.curation_ui.materialize_in_flight.is_some());
        // Deliver completion error -> re-enables button and clears in-flight slot.
        tx.send(Err("Video frame extraction failed (episode=0, camera=head, frame=0): timed out after 30.0s".into()))
            .unwrap();
        panel.poll_curation_materialize(&mut cx);
        assert!(panel.curation_ui.materialize_in_flight.is_none());
        assert!(panel.notice_error);
        assert!(panel.notice.contains("视频抽帧失败") || panel.notice.contains("Video frame extraction failed"));

        // Switching dataset while materialize is in flight must NOT overwrite new dataset's qa_report / last_materialized_dir.
        let (tx2, rx2) = mpsc::channel();
        panel.curation_ui.materialize_in_flight = Some((origin_a, rx2));
        panel.curation_ui.reader_root = Some(PathBuf::from("ds-origin-b"));
        panel.curation_ui.last_materialized_dir = None;
        panel.curation_ui.qa_report = None;
        let fake_manifest = crate::closed_loop::ReleaseManifest {
            schema_version: "dorobot.closed_loop.release/v1".into(),
            release_id: "rel-a".into(),
            robot: crate::closed_loop::RobotProfileId::UnitreeG1Dex1,
            profile_id: "unitree_g1_23dof_dex1".into(),
            provenance: EnvironmentMode::Sim,
            format: crate::closed_loop::DatasetFormat::LeRobotV3,
            cloud_records: vec![],
            dataset_root: PathBuf::from("releases/rel-a"),
            files: BTreeMap::new(),
            bundle_sha256: "0".repeat(64),
            qa: crate::closed_loop::QaMetrics {
                total_frames: 1,
                dropped_frames: 0,
                missing_camera_frames: 0,
                actual_hz: 30.0,
                target_hz: 30.0,
            },
            created_at_utc: "2026-01-01T00:00:00.000Z".into(),
        };
        tx2.send(Ok(MaterializedReleaseResult {
            release_dir: PathBuf::from("releases/rel-a"),
            manifest: fake_manifest,
            overlay_sha256: "a".repeat(64),
            qa_report: crate::curation::PreTrainQaReport {
                profile_id: "unitree_g1_23dof_dex1".into(),
                enabled_episodes: 1,
                total_episodes: 1,
                kept_frames: 1,
                trimmed_frames: 0,
                actual_hz: 30.0,
                target_hz: 30.0,
                drop_rate_pct: 0.0,
                missing_camera_frames: 0,
                overall: crate::curation::QaSeverity::Pass,
                items: vec![],
                blockers: vec![],
            },
        }))
        .unwrap();
        panel.poll_curation_materialize(&mut cx);
        assert!(panel.curation_ui.materialize_in_flight.is_none());
        assert!(panel.curation_ui.last_materialized_dir.is_none());
        assert!(panel.curation_ui.qa_report.is_none());
        assert!(!panel.notice_error);
    }

    #[test]
    fn red_green_pr155_switching_to_local_blocks_inflight_pulled_and_releases_inflight_lease() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let mut server =
            dorobot_studio_core::local_cloud_demo_server::LocalCloudDemoServer::start()
                .expect("start local cloud demo server");
        let base_url = server.base_url().to_string();
        let (alice_client, _) = CloudTaskClient::login_password(
            &base_url,
            "dora",
            "dora123",
            dorobot_studio_core::collection_task_client::CloudEndpointPolicy::default(),
        )
        .expect("dora client");
        let alice = Arc::new(alice_client);
        let (bob_client, _) = CloudTaskClient::login_password(
            &base_url,
            "bob",
            "bob123",
            dorobot_studio_core::collection_task_client::CloudEndpointPolicy::default(),
        )
        .expect("bob client");
        let bob = Arc::new(bob_client);

        let (mut cx, mut panel) = setup_curation_panel();
        panel.section = Section::Data;
        dorobot_studio_core::cloud_bridge::publish_session(
            base_url.clone(),
            "tok-test".into(),
            Some("dora".into()),
            true,
            false,
            "ok".into(),
            1,
        );
        panel.pull_cloud_bridge();
        panel.sync_curation_cloud_session_scope(&mut cx);
        panel.curation_ui.source_tab = CurationSourceTab::Local;
        panel.curation_ui.cloud_dataset_id = "ds-pr155-tab".into();

        // 1. Pulled arriving while on Local tab MUST NOT spawn lease acquisition.
        let (tx_pull, rx_pull) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((panel.curation_ui.cloud_gen, rx_pull));
        tx_pull
            .send(CurationCloudResult::Pulled {
                dataset_id: "ds-pr155-tab".into(),
                revision: 1,
                episodes: vec![],
                active_lease: None,
            })
            .unwrap();
        panel.poll_curation_cloud(&mut cx);
        assert!(
            panel.curation_ui.cloud_in_flight.is_none(),
            "Pulled on Local tab must NOT spawn acquire_dataset_lease"
        );
        assert!(panel.curation_ui.active_lease.is_none());

        // 2. In-flight LeaseAcquired arriving after switching to Local tab MUST NOT retain lease
        //    and MUST release it so another user can acquire immediately.
        let lease_a = alice
            .acquire_dataset_lease("ds-pr155-tab", None, LEASE_TTL_MS)
            .expect("alice lease");
        assert!(bob.acquire_dataset_lease("ds-pr155-tab", None, LEASE_TTL_MS).is_err());

        let (tx_lease, rx_lease) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((panel.curation_ui.cloud_gen, rx_lease));
        let op_tab = Arc::new(LeaseOpState::default());
        tx_lease
            .send(CurationCloudResult::LeaseAcquired {
                dataset_id: lease_a.dataset_id.clone(),
                result: Ok(PendingLeaseGrant::new(
                    lease_a,
                    Arc::clone(&alice),
                    Arc::clone(&op_tab),
                )),
                op_lock: op_tab,
            })
            .unwrap();
        panel.poll_curation_cloud(&mut cx);
        assert!(panel.curation_ui.active_lease.is_none());
        assert!(panel.curation_ui.active_lease_owner.is_none());

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut bob_acquired = false;
        while Instant::now() < deadline {
            if bob
                .acquire_dataset_lease("ds-pr155-tab", None, LEASE_TTL_MS)
                .is_ok()
            {
                bob_acquired = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(bob_acquired, "in-flight lease arriving on Local tab must be released");
        server.stop();
    }

    fn read_http_request_head_and_body(stream: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut raw = Vec::new();
        let mut chunk = [0u8; 1024];
        let header_end = loop {
            match stream.read(&mut chunk) {
                Ok(0) => break raw.windows(4).position(|w| w == b"\r\n\r\n"),
                Ok(n) => {
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(pos);
                    }
                    if raw.len() > 64 * 1024 {
                        break None;
                    }
                }
                Err(_) => break None,
            }
        };
        if let Some(pos) = header_end {
            let head = String::from_utf8_lossy(&raw[..pos]);
            let content_len = head
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            let target = (pos + 4).saturating_add(content_len);
            while raw.len() < target {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => raw.extend_from_slice(&chunk[..n]),
                }
            }
        }
        String::from_utf8_lossy(&raw).into_owned()
    }

    #[test]
    fn red_green_pr160_pending_lease_grant_releases_on_drop_and_account_switch() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let mut server =
            dorobot_studio_core::local_cloud_demo_server::LocalCloudDemoServer::start()
                .expect("start local cloud demo server");
        let base_url = server.base_url().to_string();
        let (alice_client, _) = CloudTaskClient::login_password(
            &base_url,
            "dora",
            "dora123",
            dorobot_studio_core::collection_task_client::CloudEndpointPolicy::default(),
        )
        .expect("dora client");
        let alice = Arc::new(alice_client);
        let (bob_client, _) = CloudTaskClient::login_password(
            &base_url,
            "bob",
            "bob123",
            dorobot_studio_core::collection_task_client::CloudEndpointPolicy::default(),
        )
        .expect("bob client");
        let bob = Arc::new(bob_client);

        let wait_bob_acquires = |ds: &str| {
            let dl = Instant::now() + Duration::from_secs(3);
            while Instant::now() < dl {
                if let Ok(lb) = bob.acquire_dataset_lease(ds, None, LEASE_TTL_MS) {
                    let _ = bob.release_dataset_lease(ds, &lb.lease_id);
                    return;
                }
                thread::sleep(Duration::from_millis(15));
            }
            panic!("bob could not acquire lease for {ds} after pending grant drop");
        };

        // (a) Panel Drop with buffered initial-acquire LeaseAcquired (no active_lease_owner).
        let lease_drop = alice
            .acquire_dataset_lease("ds-pr160-drop", None, LEASE_TTL_MS)
            .expect("alice drop lease");
        assert!(bob.acquire_dataset_lease("ds-pr160-drop", None, LEASE_TTL_MS).is_err());
        {
            let (_cx, mut panel) = setup_curation_panel();
            let (tx, rx) = mpsc::channel();
            panel.curation_ui.cloud_in_flight = Some((panel.curation_ui.cloud_gen, rx));
            // Simulate worker sending AFTER UI poll saw Empty, right before panel drops.
            tx.send(CurationCloudResult::LeaseAcquired {
                dataset_id: "ds-pr160-drop".into(),
                result: Ok(PendingLeaseGrant::new(
                    lease_drop,
                    Arc::clone(&alice),
                    Arc::new(LeaseOpState::default()),
                )),
                op_lock: Arc::new(LeaseOpState::default()),
            })
            .unwrap();
            assert!(panel.curation_ui.active_lease_owner.is_none());
        }
        wait_bob_acquires("ds-pr160-drop");

        // (b) Account switch invalidation with buffered initial-acquire LeaseAcquired (no owner).
        let lease_sw = alice
            .acquire_dataset_lease("ds-pr160-switch", None, LEASE_TTL_MS)
            .expect("alice switch lease");
        assert!(bob.acquire_dataset_lease("ds-pr160-switch", None, LEASE_TTL_MS).is_err());
        let (mut cx, mut panel) = setup_curation_panel();
        let (tx_sw, rx_sw) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((panel.curation_ui.cloud_gen, rx_sw));
        let op_sw = Arc::new(LeaseOpState::default());
        tx_sw
            .send(CurationCloudResult::LeaseAcquired {
                dataset_id: "ds-pr160-switch".into(),
                result: Ok(PendingLeaseGrant::new(
                    lease_sw,
                    Arc::clone(&alice),
                    Arc::clone(&op_sw),
                )),
                op_lock: op_sw,
            })
            .unwrap();
        panel.curation_ui.invalidate_cloud_state(&mut cx, false);
        wait_bob_acquires("ds-pr160-switch");

        // (c) Stale EditLocked and generic Err arriving after switching to Local or another dataset
        //     must NOT set lease_locked_holder or overwrite panel.notice.
        panel.curation_ui.source_tab = CurationSourceTab::Local;
        panel.curation_ui.cloud_dataset_id = "ds-pr160-err".into();
        panel.curation_ui.lease_locked_holder = None;
        panel.notice = "existing notice".into();
        panel.notice_error = false;
        let (tx_e1, rx_e1) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((panel.curation_ui.cloud_gen, rx_e1));
        tx_e1
            .send(CurationCloudResult::LeaseAcquired {
                dataset_id: "ds-pr160-err".into(),
                result: Err(CloudTaskError::EditLocked {
                    holder_subject: "alice".into(),
                    expires_at_ms: 9_999_999_999_999.0,
                }),
                op_lock: Arc::new(LeaseOpState::default()),
            })
            .unwrap();
        panel.poll_curation_cloud(&mut cx);
        assert!(panel.curation_ui.lease_locked_holder.is_none());
        assert_eq!(panel.notice, "existing notice");
        assert!(!panel.notice_error);

        panel.curation_ui.source_tab = CurationSourceTab::Cloud;
        panel.curation_ui.cloud_dataset_id = "ds-new".into();
        let (tx_e2, rx_e2) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((panel.curation_ui.cloud_gen, rx_e2));
        tx_e2
            .send(CurationCloudResult::LeaseAcquired {
                dataset_id: "ds-old".into(),
                result: Err(CloudTaskError::Unreachable),
                op_lock: Arc::new(LeaseOpState::default()),
            })
            .unwrap();
        panel.poll_curation_cloud(&mut cx);
        assert!(panel.curation_ui.lease_locked_holder.is_none());
        assert_eq!(panel.notice, "existing notice");
        assert!(!panel.notice_error);

        // (d) Server-returned lease.dataset_id mismatch during renew MUST be rejected and
        //     released using an independent LeaseOpState so the still-active lease on
        //     "ds-pr160-expected" stays intact and remains releasable on subsequent switch.
        let expected_lease = alice
            .acquire_dataset_lease("ds-pr160-expected", None, LEASE_TTL_MS)
            .expect("alice expected lease");
        assert!(bob
            .acquire_dataset_lease("ds-pr160-expected", None, LEASE_TTL_MS)
            .is_err());
        let mut wrong_lease = alice
            .acquire_dataset_lease("ds-pr160-wrong", None, LEASE_TTL_MS)
            .expect("alice wrong lease");
        assert!(bob
            .acquire_dataset_lease("ds-pr160-wrong", None, LEASE_TTL_MS)
            .is_err());
        wrong_lease.dataset_revision = 99;
        let owner_op_lock = Arc::new(LeaseOpState::default());
        panel.curation_ui.source_tab = CurationSourceTab::Cloud;
        panel.curation_ui.cloud_dataset_id = "ds-pr160-expected".into();
        panel.curation_ui.cloud_remote_rev = 1;
        panel.curation_ui.active_lease = Some(ActiveLeaseHandle {
            dataset_id: expected_lease.dataset_id.clone(),
            lease_id: expected_lease.lease_id.clone(),
            holder_subject: expected_lease.holder_subject.clone(),
            expires_at_ms: expected_lease.expires_at_ms,
            last_heartbeat: Instant::now(),
        });
        panel.curation_ui.active_lease_owner = Some(LeaseOwnership {
            dataset_id: expected_lease.dataset_id.clone(),
            lease_id: expected_lease.lease_id.clone(),
            client: Arc::clone(&alice),
            op_lock: Arc::clone(&owner_op_lock),
        });
        let (tx_mismatch, rx_mismatch) = mpsc::channel();
        panel.curation_ui.cloud_in_flight = Some((panel.curation_ui.cloud_gen, rx_mismatch));
        let wrong_grant = pending_grant_for_renew(
            "ds-pr160-expected",
            &expected_lease.lease_id,
            wrong_lease,
            Arc::clone(&alice),
            &owner_op_lock,
        );
        tx_mismatch
            .send(CurationCloudResult::LeaseAcquired {
                dataset_id: "ds-pr160-expected".into(),
                result: Ok(wrong_grant),
                op_lock: Arc::clone(&owner_op_lock),
            })
            .unwrap();
        panel.poll_curation_cloud(&mut cx);
        assert_eq!(panel.curation_ui.cloud_remote_rev, 1);
        assert_eq!(
            panel
                .curation_ui
                .active_lease
                .as_ref()
                .map(|l| l.dataset_id.as_str()),
            Some("ds-pr160-expected")
        );
        assert!(
            !owner_op_lock.released.load(Ordering::Acquire),
            "mismatched renew reply must NOT mark active lease op_lock as released"
        );
        wait_bob_acquires("ds-pr160-wrong");
        // Now switching/releasing active lease MUST still release "ds-pr160-expected".
        panel.curation_ui.release_active_lease_best_effort();
        assert!(owner_op_lock.released.load(Ordering::Acquire));
        wait_bob_acquires("ds-pr160-expected");

        // (e) Thread spawn failure during PendingLeaseGrant::drop must NOT panic.
        let op_fail_spawn = Arc::new(LeaseOpState {
            released: AtomicBool::new(false),
            http_lock: Mutex::new(()),
            spawn_override: Some(Arc::new(|_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "simulated EAGAIN",
                ))
            })),
        });
        let dummy_lease = DatasetLeaseInfo {
            dataset_id: "ds-pr160-spawn-fail".into(),
            lease_id: "lease-spawn-fail".into(),
            holder_subject: "dora".into(),
            expires_at_ms: 9_999_999_999_999.0,
            dataset_revision: 1,
        };
        let drop_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let grant = PendingLeaseGrant::new(
                dummy_lease,
                Arc::clone(&alice),
                Arc::clone(&op_fail_spawn),
            );
            drop(grant);
        }));
        assert!(drop_res.is_ok(), "PendingLeaseGrant::drop panicked on spawn failure");
        assert!(op_fail_spawn.released.load(Ordering::Acquire));

        server.stop();
    }

    #[test]
    fn red_green_pr160_concurrent_renew_and_local_release_never_blocks_ui_thread() {
        use std::io::Write;
        use std::net::TcpListener;

        struct MockServerGuard {
            stop: Arc<AtomicBool>,
            post_release: Option<mpsc::Sender<()>>,
            ui_polled: Option<mpsc::Sender<()>>,
            handle: Option<thread::JoinHandle<()>>,
        }
        impl Drop for MockServerGuard {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::Release);
                if let Some(tx) = self.post_release.take() {
                    let _ = tx.send(());
                }
                if let Some(tx) = self.ui_polled.take() {
                    let _ = tx.send(());
                }
                if let Some(h) = self.handle.take() {
                    let _ = h.join();
                }
            }
        }

        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback mock");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let base_url = format!("http://127.0.0.1:{port}");

        let (post_entered_tx, post_entered_rx) = mpsc::channel();
        let (post_release_tx, post_release_rx) = mpsc::channel();
        let (del_entered_tx, del_entered_rx) = mpsc::channel();
        let (ui_polled_tx, ui_polled_rx) = mpsc::channel();
        let req_log = Arc::new(Mutex::new(Vec::<String>::new()));
        let req_log_srv = Arc::clone(&req_log);
        let stop_srv = Arc::new(AtomicBool::new(false));
        let stop_srv_c = Arc::clone(&stop_srv);

        let srv = thread::spawn(move || {
            let mut post_tx = Some(post_entered_tx);
            let mut post_rx = Some(post_release_rx);
            let mut del_tx = Some(del_entered_tx);
            let mut ui_rx = Some(ui_polled_rx);
            while !stop_srv_c.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let req = read_http_request_head_and_body(&mut stream);
                        let first_line = req.lines().next().unwrap_or("").to_string();
                        if first_line.starts_with("POST ") {
                            req_log_srv.lock().unwrap().push("POST".into());
                            if let Some(tx) = post_tx.take() {
                                let _ = tx.send(());
                            }
                            if let Some(rx) = post_rx.take() {
                                let _ = rx.recv_timeout(Duration::from_secs(3));
                            }
                            let body = serde_json::json!({
                                "dataset_id": "ds-race",
                                "lease_id": "lease-1",
                                "holder_subject": "dora",
                                "expires_at_ms": 9_999_999_999_999.0,
                                "dataset_revision": 2
                            })
                            .to_string();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        } else if first_line.starts_with("DELETE ") {
                            req_log_srv.lock().unwrap().push("DELETE".into());
                            if let Some(tx) = del_tx.take() {
                                let _ = tx.send(());
                            }
                            // Hold DELETE open until UI poll completes (proves UI is NOT blocked on http_lock).
                            if let Some(rx) = ui_rx.take() {
                                let _ = rx.recv_timeout(Duration::from_secs(3));
                            }
                            let resp = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes());
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        let mut srv_guard = MockServerGuard {
            stop: Arc::clone(&stop_srv),
            post_release: Some(post_release_tx),
            ui_polled: Some(ui_polled_tx),
            handle: Some(srv),
        };

        let client = Arc::new(CloudTaskClient::new(&base_url, "tok-race").expect("client"));
        let op_lock = Arc::new(LeaseOpState::default());
        dorobot_studio_core::cloud_bridge::publish_session(
            base_url.clone(),
            "tok-race".into(),
            Some("dora".into()),
            true,
            false,
            "ok".into(),
            1,
        );
        let (mut cx, mut panel) = setup_curation_panel();
        panel.section = Section::Data;
        panel.pull_cloud_bridge();
        panel.sync_curation_cloud_session_scope(&mut cx);
        panel.curation_ui.source_tab = CurationSourceTab::Cloud;
        panel.curation_ui.cloud_dataset_id = "ds-race".into();
        panel.curation_ui.active_lease = Some(ActiveLeaseHandle {
            dataset_id: "ds-race".into(),
            lease_id: "lease-1".into(),
            holder_subject: "dora".into(),
            expires_at_ms: 9_999_999_999_999.0,
            // Force immediate heartbeat renewal inside sync_curation_ui.
            last_heartbeat: Instant::now() - Duration::from_secs(21),
        });
        panel.curation_ui.active_lease_owner = Some(LeaseOwnership {
            dataset_id: "ds-race".into(),
            lease_id: "lease-1".into(),
            client: Arc::clone(&client),
            op_lock: Arc::clone(&op_lock),
        });
        let local_btn = c_btn(&mut cx, "Local", true);
        panel.curation_ui.btn_source_local = Some(local_btn.clone());

        // 1. Trigger renew POST and pause server inside POST.
        let snap = RoboticsSnapshot::default();
        panel.sync_curation_ui(&mut cx, &snap);
        post_entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("renew POST must enter mock server");

        // 2. Click Local while renew POST holds http_lock: spawns release thread waiting on http_lock.
        let acts = cx.capture_actions(|cx| {
            cx.widget_action(local_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(panel.handle_curation_actions(&mut cx, &acts, &snap));
        assert_eq!(panel.curation_ui.source_tab, CurationSourceTab::Local);
        assert!(panel.curation_ui.active_lease_owner.is_none());
        assert!(op_lock.released.load(Ordering::Acquire));

        // 3. Release POST and wait until DELETE enters (and stays paused holding http_lock!).
        if let Some(tx) = srv_guard.post_release.take() {
            tx.send(()).unwrap();
        }
        del_entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("DELETE must enter mock server after POST finishes");

        // 4. Bounded poll until the renew worker's LeaseAcquired reply arrives while DELETE
        //    remains paused holding http_lock; each UI poll must complete without blocking (< 1s).
        let poll_deadline = Instant::now() + Duration::from_secs(2);
        let mut max_poll_elapsed = Duration::ZERO;
        while panel.curation_ui.cloud_in_flight.is_some() && Instant::now() < poll_deadline {
            let t0 = Instant::now();
            panel.poll_curation_cloud(&mut cx);
            max_poll_elapsed = max_poll_elapsed.max(t0.elapsed());
            if panel.curation_ui.cloud_in_flight.is_some() {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(
            panel.curation_ui.cloud_in_flight.is_none(),
            "renew LeaseAcquired reply must be drained by poll_curation_cloud while DELETE is paused"
        );
        if let Some(tx) = srv_guard.ui_polled.take() {
            let _ = tx.send(());
        }
        assert!(
            max_poll_elapsed < Duration::from_secs(1),
            "UI thread blocked on release HTTP lock for {max_poll_elapsed:?}"
        );
        assert!(panel.curation_ui.active_lease.is_none());
        assert!(panel.curation_ui.active_lease_owner.is_none());

        // Give server a brief moment to finish writing 204 and confirm no extra renew fires.
        thread::sleep(Duration::from_millis(80));
        panel.sync_curation_ui(&mut cx, &snap);
        drop(srv_guard);

        let log = req_log.lock().unwrap().clone();
        assert_eq!(log, vec!["POST", "DELETE"], "unexpected HTTP sequence: {log:?}");
    }
}

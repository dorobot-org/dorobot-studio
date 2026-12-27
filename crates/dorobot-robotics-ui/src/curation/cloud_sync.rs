//! Track C Pt.2 — Local Episode Manual Upload Queue (Sim & Real parity),
//! 4-state Cloud Dataset Sync Badge, TTL Edit Lease Heartbeat, and Optimistic Conflict Resolver.

use dorobot_studio_core::collection_task_client::{
    CloudTaskClient, CloudTaskError, CommitEditsRequest, EditConflictPayload, EpisodeEditPatch,
    UploadEpisodeReceipt,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const LEASE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
pub const LEASE_TTL_MS: u64 = 60_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadItemStatus {
    PendingManualUpload,
    Uploading,
    Uploaded {
        record_id: String,
        dataset_revision: u64,
    },
    Failed(String),
}

impl UploadItemStatus {
    pub fn label(&self, en: bool) -> String {
        match (self, en) {
            (Self::PendingManualUpload, false) => "↑ 待上传".into(),
            (Self::PendingManualUpload, true) => "↑ Pending Upload".into(),
            (Self::Uploading, false) => "上传中…".into(),
            (Self::Uploading, true) => "Uploading…".into(),
            (Self::Uploaded { dataset_revision, .. }, false) => format!("已同步 (rev-{dataset_revision})"),
            (Self::Uploaded { dataset_revision, .. }, true) => format!("Synced (rev-{dataset_revision})"),
            (Self::Failed(err), false) => format!("失败: {err}"),
            (Self::Failed(err), true) => format!("Failed: {err}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadQueueItem {
    pub local_dataset_root: PathBuf,
    pub dataset_id: String,
    pub episode_index: u64,
    pub environment_mode: String,
    pub robot_profile: String,
    pub status: UploadItemStatus,
}

#[derive(Clone, Debug, Default)]
pub struct UploadQueueState {
    pub items: Vec<UploadQueueItem>,
}

impl UploadQueueState {
    pub fn enqueue(&mut self, item: UploadQueueItem) -> bool {
        let dup = self.items.iter().any(|existing| {
            existing.local_dataset_root == item.local_dataset_root
                && existing.dataset_id == item.dataset_id
                && existing.episode_index == item.episode_index
        });
        if dup {
            return false;
        }
        self.items.push(item);
        true
    }

    pub fn pending_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| {
                matches!(
                    i.status,
                    UploadItemStatus::PendingManualUpload
                        | UploadItemStatus::Uploading
                        | UploadItemStatus::Failed(_)
                )
            })
            .count()
    }

    pub fn mark_uploading(&mut self, idx: usize) {
        if let Some(item) = self.items.get_mut(idx) {
            item.status = UploadItemStatus::Uploading;
        }
    }

    pub fn mark_uploaded(&mut self, idx: usize, receipt: &UploadEpisodeReceipt) {
        if let Some(item) = self.items.get_mut(idx) {
            item.status = UploadItemStatus::Uploaded {
                record_id: receipt.record_id.clone(),
                dataset_revision: receipt.dataset_revision,
            };
        }
    }

    pub fn mark_failed(&mut self, idx: usize, err: impl Into<String>) {
        if let Some(item) = self.items.get_mut(idx) {
            item.status = UploadItemStatus::Failed(err.into());
        }
    }

    pub fn upload_one(
        client: &CloudTaskClient,
        item: &UploadQueueItem,
    ) -> Result<UploadEpisodeReceipt, CloudTaskError> {
        let (tar_bytes, idem_key) = pack_single_episode_tar(
            &item.local_dataset_root,
            item.episode_index,
            &item.environment_mode,
            &item.robot_profile,
        )
        .map_err(CloudTaskError::ValidationFailed)?;
        let filename = format!("ep-{:06}.tar", item.episode_index);
        client.upload_episode(&item.dataset_id, &tar_bytes, &filename, &idem_key)
    }

    pub fn summary_lines(&self, en: bool) -> String {
        if self.items.is_empty() {
            return if en {
                "Upload queue empty".into()
            } else {
                "待传队列为空".into()
            };
        }
        self.items
            .iter()
            .map(|item| {
                format!(
                    "• {} ep#{} [{} · {}] — {}",
                    item.dataset_id,
                    item.episode_index,
                    item.environment_mode,
                    item.robot_profile,
                    item.status.label(en)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn collect_dir_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let rd = fs::read_dir(dir).map_err(|e| format!("read_dir {}: {e}", dir.display()))?;
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let meta = fs::symlink_metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_dir_files(&path, out)?;
        } else if meta.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn append_dir_to_tar<W: std::io::Write>(
    builder: &mut tar::Builder<W>,
    base_root: &Path,
    dir: &Path,
    episode_filter: Option<u64>,
) -> Result<(), String> {
    let mut files = Vec::new();
    collect_dir_files(dir, &mut files)?;
    let selected: Vec<PathBuf> = if let Some(ep_idx) = episode_filter {
        let p_file = format!("file-{ep_idx:03}.");
        let p_ep = format!("episode_{ep_idx:06}.");
        let matched: Vec<PathBuf> = files
            .iter()
            .filter(|p| {
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                name.starts_with(&p_file) || name.starts_with(&p_ep)
            })
            .cloned()
            .collect();
        if matched.is_empty() {
            files
        } else {
            matched
        }
    } else {
        files
    };
    for path in selected {
        let rel = path
            .strip_prefix(base_root)
            .map_err(|e| format!("strip_prefix: {e}"))?;
        builder
            .append_path_with_name(&path, rel)
            .map_err(|e| format!("tar append {}: {e}", rel.display()))?;
    }
    Ok(())
}

/// Pack a local LeRobot v3 episode directory slice into an uncompressed USTAR `.tar` archive
/// plus provenance metadata (`environment_mode`, `robot_profile`, `episode_index`), returning
/// `(tar_bytes, idempotency_key)` where `idempotency_key` embeds the archive SHA-256 prefix.
pub fn pack_single_episode_tar(
    dataset_root: &Path,
    episode_index: u64,
    environment_mode: &str,
    robot_profile: &str,
) -> Result<(Vec<u8>, String), String> {
    if !dataset_root.join("meta").join("info.json").is_file() {
        return Err(format!(
            "Dataset root missing meta/info.json: {}",
            dataset_root.display()
        ));
    }
    let mut out = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut out);
        for top in ["meta", "data", "videos", "images"] {
            let sub = dataset_root.join(top);
            if sub.is_dir() {
                let ep_filter = if top == "meta" {
                    None
                } else {
                    Some(episode_index)
                };
                append_dir_to_tar(&mut builder, dataset_root, &sub, ep_filter)?;
            }
        }
        let prov = serde_json::json!({
            "episode_index": episode_index,
            "environment_mode": environment_mode,
            "robot_profile": robot_profile,
        });
        let prov_bytes = serde_json::to_vec(&prov).map_err(|e| e.to_string())?;
        let mut hdr = tar::Header::new_ustar();
        hdr.set_size(prov_bytes.len() as u64);
        hdr.set_mode(0o644);
        hdr.set_cksum();
        builder
            .append_data(&mut hdr, "dorobot_episode_provenance.json", &prov_bytes[..])
            .map_err(|e| format!("append provenance: {e}"))?;
        builder.finish().map_err(|e| format!("tar finish: {e}"))?;
    }
    let sha = format!("{:x}", Sha256::digest(&out));
    let ds_slug = dataset_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("dataset")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect::<String>();
    let idem_key = format!("ep-{ds_slug}-ep{episode_index}-{}", &sha[..16]);
    Ok((out, idem_key))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DatasetSyncState {
    #[default]
    Synced,
    PendingUpload,
    RemoteAhead,
    Conflict,
}

impl DatasetSyncState {
    /// Human label and WCAG 2.2 4-tone index matching `style::set_banner_tone`:
    /// `1` = green (Synced), `2` = amber (PendingUpload), `0` = neutral/info (RemoteAhead), `3` = danger (Conflict).
    pub const fn label_and_tone(self, en: bool) -> (&'static str, u8) {
        match (self, en) {
            (Self::Synced, false) => ("已同步", 1),
            (Self::Synced, true) => ("Synced", 1),
            (Self::PendingUpload, false) => ("↑ 待上传", 2),
            (Self::PendingUpload, true) => ("↑ Pending Upload", 2),
            (Self::RemoteAhead, false) => ("↓ 云端更新", 0),
            (Self::RemoteAhead, true) => ("↓ Remote Ahead", 0),
            (Self::Conflict, false) => ("⇅ 版本冲突", 3),
            (Self::Conflict, true) => ("⇅ Conflict", 3),
        }
    }
}

pub fn compute_sync_state(
    local_base_rev: u64,
    remote_rev: u64,
    dirty_episode_indices: &[u64],
    server_bumped_episodes: &[u64],
    pending_uploads: usize,
    has_conflict: bool,
) -> DatasetSyncState {
    if has_conflict {
        return DatasetSyncState::Conflict;
    }
    if remote_rev > local_base_rev && !dirty_episode_indices.is_empty() {
        let bumped: BTreeSet<u64> = server_bumped_episodes.iter().copied().collect();
        if dirty_episode_indices.iter().any(|idx| bumped.contains(idx)) {
            return DatasetSyncState::Conflict;
        }
    }
    if !dirty_episode_indices.is_empty() || pending_uploads > 0 {
        return DatasetSyncState::PendingUpload;
    }
    if remote_rev > local_base_rev {
        return DatasetSyncState::RemoteAhead;
    }
    DatasetSyncState::Synced
}

#[derive(Clone, Debug)]
pub struct ActiveLeaseHandle {
    pub dataset_id: String,
    pub lease_id: String,
    pub holder_subject: String,
    pub expires_at_ms: f64,
    pub last_heartbeat: Instant,
}

impl ActiveLeaseHandle {
    pub fn should_renew(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_heartbeat) >= LEASE_HEARTBEAT_INTERVAL
    }
}

pub fn format_lease_locked_banner(holder_subject: &str, en: bool) -> String {
    if en {
        format!("🔒 Currently edited by {holder_subject} (read-only)")
    } else {
        format!("🔒 正由 {holder_subject} 编辑中（只读）")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    KeepLocal,
    AcceptCloud,
}

#[derive(Clone, Debug)]
pub struct PendingEditConflict {
    pub dataset_id: String,
    pub payload: EditConflictPayload,
    pub non_conflicting_patches: Vec<EpisodeEditPatch>,
    pub resolutions: BTreeMap<u64, ConflictChoice>,
}

impl PendingEditConflict {
    pub fn new(
        dataset_id: String,
        payload: EditConflictPayload,
        non_conflicting_patches: Vec<EpisodeEditPatch>,
    ) -> Self {
        let mut resolutions = BTreeMap::new();
        for item in &payload.conflicting_episodes {
            resolutions.insert(item.episode_index, ConflictChoice::KeepLocal);
        }
        Self {
            dataset_id,
            payload,
            non_conflicting_patches,
            resolutions,
        }
    }

    pub fn set_choice(&mut self, episode_index: u64, choice: ConflictChoice) {
        self.resolutions.insert(episode_index, choice);
    }

    pub fn build_resolved_commit_request(&self, lease_id: Option<&str>) -> CommitEditsRequest {
        let mut edits = self.non_conflicting_patches.clone();
        for item in &self.payload.conflicting_episodes {
            match self
                .resolutions
                .get(&item.episode_index)
                .copied()
                .unwrap_or(ConflictChoice::KeepLocal)
            {
                ConflictChoice::KeepLocal => edits.push(item.client_edit.clone()),
                ConflictChoice::AcceptCloud => {
                    edits.push(EpisodeEditPatch {
                        episode_index: item.episode_index,
                        deleted: Some(item.server_state.deleted),
                        task: Some(item.server_state.task.clone()),
                        trim_start_frame: Some(item.server_state.trim_start_frame),
                        trim_end_frame: Some(item.server_state.trim_end_frame),
                        quality_tags: Some(item.server_state.quality_tags.clone()),
                        note: Some(item.server_state.note.clone()),
                    });
                }
            }
        }
        CommitEditsRequest {
            base_revision: self.payload.server_revision,
            lease_id: lease_id.map(String::from),
            episode_edits: edits,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_core::collection_task_client::{
        CloudEndpointPolicy, CreateCollectionTaskRequest,
    };
    use dorobot_studio_core::local_cloud_demo_server::LocalCloudDemoServer;

    fn make_minimal_dataset_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{name}_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("meta")).unwrap();
        fs::create_dir_all(dir.join("data").join("chunk-000")).unwrap();
        fs::write(
            dir.join("meta").join("info.json"),
            r#"{"robot_type":"unitree_g1_23dof_dex1","fps":30.0,"total_episodes":1,"total_frames":10}"#,
        )
        .unwrap();
        fs::write(dir.join("data").join("chunk-000").join("file-000.parquet"), b"PAR1fake").unwrap();
        dir
    }

    #[test]
    fn dataset_sync_badge_transitions_all_four_states_and_lease_lock() {
        assert_eq!(
            compute_sync_state(3, 3, &[], &[], 0, false),
            DatasetSyncState::Synced
        );
        assert_eq!(
            DatasetSyncState::Synced.label_and_tone(false),
            ("已同步", 1)
        );
        assert_eq!(
            compute_sync_state(3, 3, &[1], &[], 0, false),
            DatasetSyncState::PendingUpload
        );
        assert_eq!(
            compute_sync_state(3, 3, &[], &[], 2, false),
            DatasetSyncState::PendingUpload
        );
        assert_eq!(
            DatasetSyncState::PendingUpload.label_and_tone(false),
            ("↑ 待上传", 2)
        );
        assert_eq!(
            compute_sync_state(3, 5, &[], &[0], 0, false),
            DatasetSyncState::RemoteAhead
        );
        assert_eq!(
            DatasetSyncState::RemoteAhead.label_and_tone(false),
            ("↓ 云端更新", 0)
        );
        assert_eq!(
            compute_sync_state(3, 5, &[1], &[1], 0, false),
            DatasetSyncState::Conflict
        );
        assert_eq!(
            compute_sync_state(3, 3, &[], &[], 0, true),
            DatasetSyncState::Conflict
        );
        assert_eq!(
            DatasetSyncState::Conflict.label_and_tone(false),
            ("⇅ 版本冲突", 3)
        );
        assert_eq!(
            format_lease_locked_banner("bob", false),
            "🔒 正由 bob 编辑中（只读）"
        );

        let now = Instant::now();
        let h = ActiveLeaseHandle {
            dataset_id: "ds".into(),
            lease_id: "l1".into(),
            holder_subject: "dora".into(),
            expires_at_ms: 0.0,
            last_heartbeat: now - Duration::from_secs(21),
        };
        assert!(h.should_renew(now));
    }

    #[test]
    fn sim_keep_and_save_queues_real_multipart_archive_upload_and_resolves_conflict() {
        let mut srv = LocalCloudDemoServer::start().unwrap();
        let url = srv.base_url().to_string();
        let (dora, _) =
            CloudTaskClient::login_password(&url, "dora", "dora123", CloudEndpointPolicy::default())
                .unwrap();
        let (bob, _) =
            CloudTaskClient::login_password(&url, "bob", "bob123", CloudEndpointPolicy::default())
                .unwrap();

        let task = dora
            .create_task_meta(
                &CreateCollectionTaskRequest {
                    project: "g1-tabletop".into(),
                    scene: "g1-dex1-tabletop-sim-scene@1".into(),
                    robot_type: "unitree_g1_23dof_dex1".into(),
                    device_id: Some("g1-sim-01".into()),
                    dataflow_template: "g1_sim_vr_collect.yml".into(),
                    target_episodes: 5,
                    abnormal_ratio: 0.0,
                    initial_state_desc: "pick".into(),
                    reset_countdown_sec: 3,
                    camera_names: vec!["head_rgb".into()],
                    atomic_steps: vec![],
                    assignee: None,
                },
                Some("sim"),
                "idem-m6-task",
            )
            .unwrap();

        let ds_dir = make_minimal_dataset_dir("m6_sim_upload");
        let mut queue = UploadQueueState::default();
        assert!(queue.enqueue(UploadQueueItem {
            local_dataset_root: ds_dir.clone(),
            dataset_id: task.dataset_id.clone(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        assert_eq!(
            compute_sync_state(0, 0, &[], &[], queue.pending_count(), false),
            DatasetSyncState::PendingUpload
        );

        let receipt = UploadQueueState::upload_one(&dora, &queue.items[0]).unwrap();
        queue.mark_uploaded(0, &receipt);
        assert_eq!(queue.pending_count(), 0);
        let base_rev = receipt.dataset_revision;
        assert_eq!(
            compute_sync_state(base_rev, base_rev, &[], &[], queue.pending_count(), false),
            DatasetSyncState::Synced
        );

        // Verify service.rs contains no hardcoded "local://" cloud URL on KeepAndSave
        let service_src = include_str!("../unified_orchestration/service.rs");
        assert!(
            !service_src.contains("format!(\"local://{}\""),
            "KeepAndSave must not fabricate local:// cloud URLs"
        );

        // Concurrent edit conflict: bob edits ep 0 while dora also edits ep 0 from base_rev
        let bob_lease = bob
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap();
        let bob_commit = bob
            .commit_dataset_edits(
                &task.dataset_id,
                &CommitEditsRequest {
                    base_revision: base_rev,
                    lease_id: Some(bob_lease.lease_id.clone()),
                    episode_edits: vec![EpisodeEditPatch {
                        episode_index: 0,
                        note: Some("bob-note".into()),
                        ..Default::default()
                    }],
                },
            )
            .unwrap();
        let _ = bob.release_dataset_lease(&task.dataset_id, &bob_lease.lease_id);

        // Verify lease lock check against active holder
        let dora_lease = dora
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap();
        let conflict_err = dora
            .commit_dataset_edits(
                &task.dataset_id,
                &CommitEditsRequest {
                    base_revision: base_rev,
                    lease_id: Some(dora_lease.lease_id.clone()),
                    episode_edits: vec![EpisodeEditPatch {
                        episode_index: 0,
                        note: Some("dora-note".into()),
                        ..Default::default()
                    }],
                },
            )
            .unwrap_err();
        let payload = match conflict_err {
            CloudTaskError::EditConflict(p) => *p,
            other => panic!("expected EditConflict, got {other:?}"),
        };
        assert_eq!(payload.server_revision, bob_commit.revision);
        assert_eq!(
            compute_sync_state(base_rev, payload.server_revision, &[0], &[0], 0, true),
            DatasetSyncState::Conflict
        );

        let mut conflict = PendingEditConflict::new(task.dataset_id.clone(), payload, Vec::new());
        conflict.set_choice(0, ConflictChoice::KeepLocal);
        let req = conflict.build_resolved_commit_request(Some(&dora_lease.lease_id));
        let resolved = dora.commit_dataset_edits(&task.dataset_id, &req).unwrap();
        assert_eq!(resolved.revision, bob_commit.revision + 1);
        let _ = dora.release_dataset_lease(&task.dataset_id, &dora_lease.lease_id);

        let _ = fs::remove_dir_all(&ds_dir);
        srv.stop();
    }

    #[test]
    fn g19_multi_episode_upload_queue_ttl_lease_and_mixed_409_conflict_e2e() {
        let mut srv = LocalCloudDemoServer::start().unwrap();
        let url = srv.base_url().to_string();
        let (dora, _) =
            CloudTaskClient::login_password(&url, "dora", "dora123", CloudEndpointPolicy::default())
                .unwrap();
        let (bob, _) =
            CloudTaskClient::login_password(&url, "bob", "bob123", CloudEndpointPolicy::default())
                .unwrap();

        let task = dora
            .create_task_meta(
                &CreateCollectionTaskRequest {
                    project: "g1-tabletop".into(),
                    scene: "g1-dex1-tabletop-sim-scene@1".into(),
                    robot_type: "unitree_g1_23dof_dex1".into(),
                    device_id: Some("g1-sim-01".into()),
                    dataflow_template: "g1_sim_vr_collect.yml".into(),
                    target_episodes: 5,
                    abnormal_ratio: 0.0,
                    initial_state_desc: "pick-place-g19".into(),
                    reset_countdown_sec: 3,
                    camera_names: vec!["head_rgb".into()],
                    atomic_steps: vec![],
                    assignee: None,
                },
                Some("sim"),
                "idem-g19-task",
            )
            .unwrap();

        // Two distinct local episode directories (ep0 & ep1).
        let ep0_dir = make_minimal_dataset_dir("g19_ep0");
        let ep1_dir = make_minimal_dataset_dir("g19_ep1");
        fs::write(
            ep1_dir.join("data").join("chunk-000").join("file-000.parquet"),
            b"PAR1episode-one-distinct-bytes",
        )
        .unwrap();

        let mut queue = UploadQueueState::default();
        assert!(queue.enqueue(UploadQueueItem {
            local_dataset_root: ep0_dir.clone(),
            dataset_id: task.dataset_id.clone(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        // Duplicate enqueue for identical (root, dataset_id, episode_index) is rejected.
        assert!(!queue.enqueue(UploadQueueItem {
            local_dataset_root: ep0_dir.clone(),
            dataset_id: task.dataset_id.clone(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        assert!(queue.enqueue(UploadQueueItem {
            local_dataset_root: ep1_dir.clone(),
            dataset_id: task.dataset_id.clone(),
            episode_index: 1,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        assert_eq!(queue.pending_count(), 2);

        // Upload ep0 + verify idempotent replay returns identical record_id without double counting.
        queue.mark_uploading(0);
        let r0 = UploadQueueState::upload_one(&dora, &queue.items[0]).unwrap();
        let r0_replay = UploadQueueState::upload_one(&dora, &queue.items[0]).unwrap();
        assert_eq!(r0.record_id, r0_replay.record_id);
        queue.mark_uploaded(0, &r0);
        assert_eq!(queue.pending_count(), 1);

        // Simulate transient failure on ep1 -> remains retryable -> retry succeeds.
        queue.mark_failed(1, "transient network reset");
        assert_eq!(queue.pending_count(), 1);
        assert!(queue.items[1].status.label(false).contains("失败"));
        let r1 = UploadQueueState::upload_one(&dora, &queue.items[1]).unwrap();
        queue.mark_uploaded(1, &r1);
        assert_eq!(queue.pending_count(), 0);

        let task_after = dora.get_task_meta(&task.task_id).unwrap();
        assert_eq!(task_after.completed_episodes, 2);
        let ep_list = dora.list_dataset_episodes(&task.dataset_id).unwrap();
        assert_eq!(ep_list.episodes.len(), 2);
        let base_rev = ep_list.revision;

        // TTL lease exclusivity, 423 EditLocked, renewal, and release handoff.
        let dora_lease = dora
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap();
        let bob_err = bob
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap_err();
        assert!(
            matches!(bob_err, CloudTaskError::EditLocked { ref holder_subject, .. } if holder_subject == "dora"),
            "expected EditLocked held by dora, got {bob_err:?}"
        );
        let renewed = dora
            .acquire_dataset_lease(&task.dataset_id, Some(&dora_lease.lease_id), LEASE_TTL_MS)
            .unwrap();
        assert_eq!(renewed.lease_id, dora_lease.lease_id);
        assert!(renewed.expires_at_ms >= dora_lease.expires_at_ms);
        dora.release_dataset_lease(&task.dataset_id, &dora_lease.lease_id)
            .unwrap();

        // Mixed multi-episode 409 conflict: bob updates ep0 & ep1, then dora conflicts on both.
        let bob_lease = bob
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap();
        let bob_commit = bob
            .commit_dataset_edits(
                &task.dataset_id,
                &CommitEditsRequest {
                    base_revision: base_rev,
                    lease_id: Some(bob_lease.lease_id.clone()),
                    episode_edits: vec![
                        EpisodeEditPatch {
                            episode_index: 0,
                            note: Some("bob-ep0".into()),
                            ..Default::default()
                        },
                        EpisodeEditPatch {
                            episode_index: 1,
                            note: Some("bob-ep1".into()),
                            ..Default::default()
                        },
                    ],
                },
            )
            .unwrap();
        bob.release_dataset_lease(&task.dataset_id, &bob_lease.lease_id)
            .unwrap();

        let dora_lease2 = dora
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap();
        let conflict_err = dora
            .commit_dataset_edits(
                &task.dataset_id,
                &CommitEditsRequest {
                    base_revision: base_rev,
                    lease_id: Some(dora_lease2.lease_id.clone()),
                    episode_edits: vec![
                        EpisodeEditPatch {
                            episode_index: 0,
                            note: Some("dora-ep0".into()),
                            ..Default::default()
                        },
                        EpisodeEditPatch {
                            episode_index: 1,
                            note: Some("dora-ep1".into()),
                            ..Default::default()
                        },
                    ],
                },
            )
            .unwrap_err();
        let payload = match conflict_err {
            CloudTaskError::EditConflict(p) => *p,
            other => panic!("expected EditConflict, got {other:?}"),
        };
        assert_eq!(payload.server_revision, bob_commit.revision);
        assert_eq!(payload.conflicting_episodes.len(), 2);

        // Arbitrate ep0 -> KeepLocal, ep1 -> AcceptCloud.
        let mut pending = PendingEditConflict::new(task.dataset_id.clone(), payload, Vec::new());
        pending.set_choice(0, ConflictChoice::KeepLocal);
        pending.set_choice(1, ConflictChoice::AcceptCloud);
        let req = pending.build_resolved_commit_request(Some(&dora_lease2.lease_id));
        let resolved = dora.commit_dataset_edits(&task.dataset_id, &req).unwrap();
        assert_eq!(resolved.revision, bob_commit.revision + 1);
        dora.release_dataset_lease(&task.dataset_id, &dora_lease2.lease_id)
            .unwrap();

        let final_eps = dora.list_dataset_episodes(&task.dataset_id).unwrap();
        let ep0 = final_eps
            .episodes
            .iter()
            .find(|e| e.episode_index == 0)
            .unwrap();
        let ep1 = final_eps
            .episodes
            .iter()
            .find(|e| e.episode_index == 1)
            .unwrap();
        assert_eq!(ep0.note, "dora-ep0");
        assert_eq!(ep1.note, "bob-ep1");

        let _ = fs::remove_dir_all(&ep0_dir);
        let _ = fs::remove_dir_all(&ep1_dir);
        srv.stop();
    }

    #[test]
    fn red_green_g35_pack_single_episode_tar_slices_per_episode_parquet() {
        let dir = std::env::temp_dir().join(format!("dorobot_g35_slice_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("meta")).unwrap();
        fs::create_dir_all(dir.join("data").join("chunk-000")).unwrap();
        fs::write(
            dir.join("meta").join("info.json"),
            r#"{"robot_type":"unitree_g1_23dof_dex1","fps":20.0,"total_episodes":2,"total_frames":159}"#,
        )
        .unwrap();
        fs::write(dir.join("data").join("chunk-000").join("file-000.parquet"), b"EP0DATA").unwrap();
        fs::write(dir.join("data").join("chunk-000").join("file-001.parquet"), b"EP1DATA").unwrap();

        let tar_paths = |bytes: &[u8]| -> Vec<String> {
            let mut ar = tar::Archive::new(bytes);
            ar.entries()
                .unwrap()
                .map(|e| e.unwrap().path().unwrap().to_string_lossy().replace('\\', "/"))
                .collect()
        };

        let (ep0_tar, _) = pack_single_episode_tar(&dir, 0, "sim", "unitree_g1_23dof_dex1").unwrap();
        let p0 = tar_paths(&ep0_tar);
        assert!(p0.iter().any(|p| p.ends_with("file-000.parquet")), "ep0 tar missing file-000: {p0:?}");
        assert!(!p0.iter().any(|p| p.ends_with("file-001.parquet")), "ep0 tar must exclude file-001: {p0:?}");
        assert!(p0.iter().any(|p| p == "meta/info.json"));

        let (ep1_tar, _) = pack_single_episode_tar(&dir, 1, "sim", "unitree_g1_23dof_dex1").unwrap();
        let p1 = tar_paths(&ep1_tar);
        assert!(p1.iter().any(|p| p.ends_with("file-001.parquet")), "ep1 tar missing file-001: {p1:?}");
        assert!(!p1.iter().any(|p| p.ends_with("file-000.parquet")), "ep1 tar must exclude file-000: {p1:?}");
        assert!(p1.iter().any(|p| p == "meta/info.json"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn red_green_g49_uploading_counts_pending_and_uploaded_clears_dirty() {
        let mut q = UploadQueueState::default();
        assert!(q.enqueue(UploadQueueItem {
            local_dataset_root: PathBuf::from("/tmp/ds"),
            dataset_id: "ds-1".into(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        assert!(q.enqueue(UploadQueueItem {
            local_dataset_root: PathBuf::from("/tmp/ds"),
            dataset_id: "ds-1".into(),
            episode_index: 1,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        assert_eq!(q.pending_count(), 2);
        q.mark_uploading(0);
        assert_eq!(
            q.pending_count(),
            2,
            "in-flight Uploading episode must remain counted as pending"
        );
        q.mark_uploaded(
            0,
            &UploadEpisodeReceipt {
                record_id: "r0".into(),
                dataset_id: "ds-1".into(),
                episode_index: 0,
                sha256: "a".repeat(64),
                dataset_revision: 2,
            },
        );
        assert_eq!(q.pending_count(), 1);
        assert_eq!(
            compute_sync_state(1, 2, &[1], &[], q.pending_count(), false),
            DatasetSyncState::PendingUpload
        );
        q.mark_uploaded(
            1,
            &UploadEpisodeReceipt {
                record_id: "r1".into(),
                dataset_id: "ds-1".into(),
                episode_index: 1,
                sha256: "b".repeat(64),
                dataset_revision: 3,
            },
        );
        assert_eq!(q.pending_count(), 0);
        assert_eq!(
            compute_sync_state(3, 3, &[], &[], q.pending_count(), false),
            DatasetSyncState::Synced
        );
    }
}

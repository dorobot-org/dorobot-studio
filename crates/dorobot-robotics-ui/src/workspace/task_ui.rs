//! Task Center UI mounted inside `Section::Task`:
//! - Global Settings modal (`global_settings_modal`) owns Cloud URL, Local Test Server switch,
//!   username/password login (`dora` / `dora123` preset hint), logout, and connection test.
//! - `TaskSubView::{List, Editor}` separates the **List / Maintenance** view (`本地` | `云端` tabs)
//!   from the clean **Create / Edit Task** form (no Cloud URL/Token/Assignee clutter, no M1/M2 jargon).
//! - Cloud tab enforces project selection on upload, displays `发布人`/`领取人`, supports
//!   `标记完成`/`下架` (`PATCH` + `If-Match`), and blocks self-claim with exact required copy.

use super::*;
use crate::closed_loop::EnvironmentMode;
use crate::cloud_settings::{
    self_claim_forbidden_copy, CloudBootPhase, CloudSettingsStore, StartupOutcome,
    DEFAULT_DEMO_USER,
};
use crate::task_lifecycle::{
    build_standard_scene_binding, compute_effective_lifecycle_state, embed_task_spec,
    extract_scene_cameras, extract_task_spec, filter_tasks, fork_next_version,
    is_cloud_publishable_profile, is_known_task_profile, match_cloud_task_scene,
    materialize_scene_and_claimed_task, preset_atomic_step_templates, profile_contract_summary,
    slugify_task_name, task_completion_progress, validate_task_mutation, SceneMatchOutcome,
    TaskFilterQuery, TaskLifecycleSpec, TaskLifecycleState, TaskSource, TaskSourceKind,
};
use dorobot_studio_core::collection_task_client::{
    AtomicStep, AuthMeResponse, CloudCollectionTask, CloudEndpointPolicy, CloudProject,
    CloudTaskClient, CloudTaskError, CollectionTask, CreateCollectionTaskRequest, TaskFilters,
};
use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use uuid::Uuid;

pub(crate) fn fmt_cloud_revision(rev: Option<u64>, en: bool) -> String {
    match (rev, en) {
        (Some(r), false) => format!("版本 v{r}"),
        (Some(r), true) => format!("rev-{r}"),
        (None, false) => "版本 —".into(),
        (None, true) => "rev-?".into(),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum TaskSubView {
    #[default]
    List,
    Editor,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum TaskHubMode {
    #[default]
    TaskList,
    TaskWorkspace(ResourceRef),
    TaskEditor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum InspectedHubTask {
    Local(ResourceRef),
    Cloud(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum TaskListTab {
    #[default]
    Local,
    Cloud,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PendingTaskDelete {
    Local { task_ref: ResourceRef },
    Cloud { task_id: String },
}

#[derive(Clone, Debug)]
struct PendingMaterialization {
    ctask: CollectionTask,
    created_by: Option<String>,
    cloud_url: String,
    is_local_test: bool,
    device_id: String,
    enter_capture: bool,
    summary: String,
}

enum CloudJobResult {
    Startup(StartupOutcome),
    Login {
        cloud_url: String,
        result: Result<(String, AuthMeResponse, Vec<CloudProject>, bool), CloudTaskError>,
    },
    Logout(Result<(), CloudTaskError>),
    TestConn(Result<usize, CloudTaskError>),
    ListProjects(Result<(Vec<CloudProject>, bool), CloudTaskError>),
    ListTasks(Result<Vec<CloudCollectionTask>, CloudTaskError>),
    AutoSync {
        projects: Result<(Vec<CloudProject>, bool), CloudTaskError>,
        tasks: Result<Vec<CloudCollectionTask>, CloudTaskError>,
    },
    PublishTask {
        base_task: Option<TaskDefinition>,
        scene: SceneDefinition,
        device: DeviceDefinition,
        cloud_url: String,
        is_local_test: bool,
        result: Result<CloudCollectionTask, CloudTaskError>,
    },
    ClaimTask {
        cloud_url: String,
        is_local_test: bool,
        device_id: String,
        enter_capture: bool,
        result: Result<CloudCollectionTask, CloudTaskError>,
    },
    UpdateStatus {
        status: String,
        result: Result<CloudCollectionTask, CloudTaskError>,
    },
    UnclaimTask {
        result: Result<CloudCollectionTask, CloudTaskError>,
    },
    DeleteCloudTask {
        task_id: String,
        result: Result<(), CloudTaskError>,
    },
    ProjectCreate(Result<CloudProject, CloudTaskError>),
    ProjectUpdate(Result<CloudProject, CloudTaskError>),
    ProjectDelete {
        project_id: String,
        result: Result<(), CloudTaskError>,
    },
}

pub(crate) struct TaskUi {
    // View & tab state
    pub(super) hub_mode: TaskHubMode,
    pub(super) sub_view: TaskSubView,
    pub(super) list_tab: TaskListTab,
    pub(super) upload_modal_open: bool,
    // Full-width Task Hub Master-Detail widgets (G51)
    hub_root: Option<WidgetRef>,
    hub_list_view: Option<WidgetRef>,
    hub_ws_view: Option<WidgetRef>,
    hub_btn_tab_local: Option<WidgetRef>,
    hub_btn_tab_cloud: Option<WidgetRef>,
    hub_btn_new_task: Option<WidgetRef>,
    hub_btn_open_data_lib: Option<WidgetRef>,
    hub_btn_open_model_lib: Option<WidgetRef>,
    hub_local_cards_box: Option<WidgetRef>,
    hub_cloud_cards_box: Option<WidgetRef>,
    hub_inspector: Option<WidgetRef>,
    pub(super) inspected_hub_item: Option<InspectedHubTask>,
    hub_insp_sig: String,
    hub_insp_close_btn: Option<WidgetRef>,
    hub_insp_local_open_btn: Option<WidgetRef>,
    hub_insp_local_edit_btn: Option<WidgetRef>,
    hub_insp_local_cap_btn: Option<WidgetRef>,
    hub_insp_local_del_btn: Option<WidgetRef>,
    hub_insp_cloud_claim_btn: Option<WidgetRef>,
    hub_insp_cloud_unclaim_btn: Option<WidgetRef>,
    hub_insp_cloud_edit_btn: Option<WidgetRef>,
    hub_insp_cloud_takedown_btn: Option<WidgetRef>,
    hub_insp_cloud_relist_btn: Option<WidgetRef>,
    hub_insp_cloud_complete_btn: Option<WidgetRef>,
    hub_insp_cloud_del_btn: Option<WidgetRef>,
    hub_cloud_toolbar: Option<WidgetRef>,
    hub_btn_cloud_proj_modal: Option<WidgetRef>,
    hub_btn_cloud_publish_modal: Option<WidgetRef>,
    pub(super) hub_local_sig: String,
    hub_cloud_sig: String,
    hub_local_inspect_btns: Vec<(WidgetRef, ResourceRef)>,
    hub_cloud_inspect_btns: Vec<(WidgetRef, String)>,
    hub_local_open_btns: Vec<(WidgetRef, ResourceRef)>,
    hub_local_edit_btns: Vec<(WidgetRef, ResourceRef)>,
    hub_local_cap_btns: Vec<(WidgetRef, ResourceRef)>,
    hub_cloud_open_mgr_btns: Vec<WidgetRef>,
    hub_btn_refresh_cloud: Option<WidgetRef>,
    cloud_hub_auto_fetch_rev: u64,
    hub_ws_sig: String,
    hub_ws_title_lbl: Option<WidgetRef>,
    hub_ws_meta_lbl: Option<WidgetRef>,
    hub_ws_data_box: Option<WidgetRef>,
    hub_ws_model_box: Option<WidgetRef>,
    hub_ws_btn_back: Option<WidgetRef>,
    hub_ws_btn_capture: Option<WidgetRef>,
    hub_ws_btn_train: Option<WidgetRef>,
    hub_ws_btn_rl: Option<WidgetRef>,
    hub_ws_btn_edit: Option<WidgetRef>,
    hub_ws_btn_scene: Option<WidgetRef>,
    hub_ws_data_open_btns: Vec<(WidgetRef, String)>,
    hub_ws_model_open_btns: Vec<(WidgetRef, ResourceRef)>,
    // Subview & tab widgets
    btn_view_list: Option<WidgetRef>,
    btn_view_editor: Option<WidgetRef>,
    view_list_box: Option<WidgetRef>,
    view_editor_box: Option<WidgetRef>,
    btn_tab_local: Option<WidgetRef>,
    btn_tab_cloud: Option<WidgetRef>,
    local_list_box: Option<WidgetRef>,
    cloud_list_box: Option<WidgetRef>,
    // Local list filters & grouped view
    filter_row: Option<WidgetRef>,
    filter_row2: Option<WidgetRef>,
    filter_search: Option<WidgetRef>,
    filter_state_pick: Option<WidgetRef>,
    filter_prov_pick: Option<WidgetRef>,
    filter_source_pick: Option<WidgetRef>,
    list_summary_lbl: Option<WidgetRef>,
    local_grouped_lbl: Option<WidgetRef>,
    // Shared status banners
    status_banner: Option<WidgetRef>,
    contract_lbl: Option<WidgetRef>,
    capability_banner: Option<WidgetRef>,
    local_demo_banner: Option<WidgetRef>,
    cloud_status_banner: Option<WidgetRef>,
    // Clean editor form (no Cloud URL/Token/Assignee clutter)
    target_ep_input: Option<WidgetRef>,
    prov_pick: Option<WidgetRef>,
    init_desc_input: Option<WidgetRef>,
    steps_preview_lbl: Option<WidgetRef>,
    stage_tags_toggle: Option<WidgetRef>,
    stage_tags_body: Option<WidgetRef>,
    stage_tags_open: bool,
    custom_step_input: Option<WidgetRef>,
    btn_add_step: Option<WidgetRef>,
    btn_clear_steps: Option<WidgetRef>,
    btn_manage_scenes: Option<WidgetRef>,
    template_btns: Vec<(WidgetRef, usize)>,
    btn_enter_capture: Option<WidgetRef>,
    btn_fork_version: Option<WidgetRef>,
    btn_toggle_archive: Option<WidgetRef>,
    btn_delete_local_task: Option<WidgetRef>,
    // Cloud list tab widgets (G14/G16/G17/G18)
    cloud_project_pick: Option<WidgetRef>,
    proj_panel_open: bool,
    btn_toggle_proj_panel: Option<WidgetRef>,
    proj_panel_box: Option<WidgetRef>,
    proj_id_input: Option<WidgetRef>,
    proj_name_input: Option<WidgetRef>,
    proj_desc_input: Option<WidgetRef>,
    btn_proj_create: Option<WidgetRef>,
    btn_proj_update: Option<WidgetRef>,
    btn_proj_archive: Option<WidgetRef>,
    btn_proj_delete: Option<WidgetRef>,
    btn_open_upload_modal: Option<WidgetRef>,
    btn_refresh_cloud: Option<WidgetRef>,
    btn_claim_selected: Option<WidgetRef>,
    btn_unclaim_selected: Option<WidgetRef>,
    btn_edit_cloud_task: Option<WidgetRef>,
    btn_mark_completed: Option<WidgetRef>,
    btn_takedown: Option<WidgetRef>,
    btn_relist_task: Option<WidgetRef>,
    btn_delete_cloud_task: Option<WidgetRef>,
    cloud_edit_open: bool,
    cloud_edit_box: Option<WidgetRef>,
    cloud_edit_scene_input: Option<WidgetRef>,
    cloud_edit_ep_input: Option<WidgetRef>,
    cloud_edit_desc_input: Option<WidgetRef>,
    btn_cloud_edit_save: Option<WidgetRef>,
    btn_cloud_edit_cancel: Option<WidgetRef>,
    cloud_task_pick: Option<WidgetRef>,
    cloud_task_cards_box: Option<WidgetRef>,
    cloud_task_card_select_btns: Vec<(WidgetRef, usize)>,
    cloud_task_detail_lbl: Option<WidgetRef>,
    materialize_banner: Option<WidgetRef>,
    btn_confirm_materialize: Option<WidgetRef>,
    // Project-scoped upload local task modal box
    upload_modal_box: Option<WidgetRef>,
    upload_task_pick: Option<WidgetRef>,
    upload_project_pick: Option<WidgetRef>,
    btn_upload_confirm: Option<WidgetRef>,
    btn_upload_cancel: Option<WidgetRef>,
    upload_candidate_refs: Vec<ResourceRef>,
    upload_task_sig: String,
    upload_project_sig: String,
    // Persistent in-memory draft & Cloud session mirrors (token mirrored for real_capture_panel)
    pub(super) active_steps_draft: Vec<AtomicStep>,
    pub(super) active_task_key_loaded: Option<String>,
    pub(super) active_provenance: EnvironmentMode,
    pub(super) active_target_episodes: u32,
    pub(super) cloud_url: String,
    pub(crate) cloud_token: String,
    pub(super) cloud_project: String,
    pub(super) cloud_device_id: String,
    cloud_status_text: String,
    cloud_status_tone: u8,
    pub(super) cloud_tasks: Vec<CloudCollectionTask>,
    cloud_tasks_sig: String,
    cloud_task_selected: usize,
    cloud_project_sig: String,
    cloud_project_ids: Vec<String>,
    pub(super) last_published_ctask: Option<CollectionTask>,
    pending_materialization: Option<PendingMaterialization>,
    pub(super) pending_delete: Option<PendingTaskDelete>,
    pub(super) cloud_session_gen: u64,
    cloud_in_flight: Option<(String, u64, Receiver<CloudJobResult>)>,
    pub(super) pending_backend_intents: Vec<Intent>,
    gs_synced_once: bool,
    gs_account_en: Option<bool>,
    last_bridge_revision: u64,
    pub(super) last_bridge_auth_epoch: u64,
}

impl Default for TaskUi {
    fn default() -> Self {
        Self {
            hub_mode: TaskHubMode::TaskList,
            sub_view: TaskSubView::List,
            list_tab: TaskListTab::Local,
            upload_modal_open: false,
            hub_root: None,
            hub_list_view: None,
            hub_ws_view: None,
            hub_btn_tab_local: None,
            hub_btn_tab_cloud: None,
            hub_btn_new_task: None,
            hub_btn_open_data_lib: None,
            hub_btn_open_model_lib: None,
            hub_local_cards_box: None,
            hub_cloud_cards_box: None,
            hub_inspector: None,
            inspected_hub_item: None,
            hub_insp_sig: String::new(),
            hub_insp_close_btn: None,
            hub_insp_local_open_btn: None,
            hub_insp_local_edit_btn: None,
            hub_insp_local_cap_btn: None,
            hub_insp_local_del_btn: None,
            hub_insp_cloud_claim_btn: None,
            hub_insp_cloud_unclaim_btn: None,
            hub_insp_cloud_edit_btn: None,
            hub_insp_cloud_takedown_btn: None,
            hub_insp_cloud_relist_btn: None,
            hub_insp_cloud_complete_btn: None,
            hub_insp_cloud_del_btn: None,
            hub_cloud_toolbar: None,
            hub_btn_cloud_proj_modal: None,
            hub_btn_cloud_publish_modal: None,
            hub_local_sig: String::new(),
            hub_cloud_sig: String::new(),
            hub_local_inspect_btns: Vec::new(),
            hub_cloud_inspect_btns: Vec::new(),
            hub_local_open_btns: Vec::new(),
            hub_local_edit_btns: Vec::new(),
            hub_local_cap_btns: Vec::new(),
            hub_cloud_open_mgr_btns: Vec::new(),
            hub_btn_refresh_cloud: None,
            cloud_hub_auto_fetch_rev: 0,
            hub_ws_sig: String::new(),
            hub_ws_title_lbl: None,
            hub_ws_meta_lbl: None,
            hub_ws_data_box: None,
            hub_ws_model_box: None,
            hub_ws_btn_back: None,
            hub_ws_btn_capture: None,
            hub_ws_btn_train: None,
            hub_ws_btn_rl: None,
            hub_ws_btn_edit: None,
            hub_ws_btn_scene: None,
            hub_ws_data_open_btns: Vec::new(),
            hub_ws_model_open_btns: Vec::new(),
            btn_view_list: None,
            btn_view_editor: None,
            view_list_box: None,
            view_editor_box: None,
            btn_tab_local: None,
            btn_tab_cloud: None,
            local_list_box: None,
            cloud_list_box: None,
            filter_row: None,
            filter_row2: None,
            filter_search: None,
            filter_state_pick: None,
            filter_prov_pick: None,
            filter_source_pick: None,
            list_summary_lbl: None,
            local_grouped_lbl: None,
            status_banner: None,
            contract_lbl: None,
            capability_banner: None,
            local_demo_banner: None,
            cloud_status_banner: None,
            target_ep_input: None,
            prov_pick: None,
            init_desc_input: None,
            steps_preview_lbl: None,
            stage_tags_toggle: None,
            stage_tags_body: None,
            stage_tags_open: false,
            custom_step_input: None,
            btn_add_step: None,
            btn_clear_steps: None,
            btn_manage_scenes: None,
            template_btns: Vec::new(),
            btn_enter_capture: None,
            btn_fork_version: None,
            btn_toggle_archive: None,
            btn_delete_local_task: None,
            cloud_project_pick: None,
            proj_panel_open: false,
            btn_toggle_proj_panel: None,
            proj_panel_box: None,
            proj_id_input: None,
            proj_name_input: None,
            proj_desc_input: None,
            btn_proj_create: None,
            btn_proj_update: None,
            btn_proj_archive: None,
            btn_proj_delete: None,
            btn_open_upload_modal: None,
            btn_refresh_cloud: None,
            btn_claim_selected: None,
            btn_unclaim_selected: None,
            btn_edit_cloud_task: None,
            btn_mark_completed: None,
            btn_takedown: None,
            btn_relist_task: None,
            btn_delete_cloud_task: None,
            cloud_edit_open: false,
            cloud_edit_box: None,
            cloud_edit_scene_input: None,
            cloud_edit_ep_input: None,
            cloud_edit_desc_input: None,
            btn_cloud_edit_save: None,
            btn_cloud_edit_cancel: None,
            cloud_task_pick: None,
            cloud_task_cards_box: None,
            cloud_task_card_select_btns: Vec::new(),
            cloud_task_detail_lbl: None,
            materialize_banner: None,
            btn_confirm_materialize: None,
            upload_modal_box: None,
            upload_task_pick: None,
            upload_project_pick: None,
            btn_upload_confirm: None,
            btn_upload_cancel: None,
            upload_candidate_refs: Vec::new(),
            upload_task_sig: String::new(),
            upload_project_sig: String::new(),
            active_steps_draft: Vec::new(),
            active_task_key_loaded: None,
            active_provenance: EnvironmentMode::Sim,
            active_target_episodes: 20,
            cloud_url: String::new(),
            cloud_token: String::new(),
            cloud_project: String::new(),
            cloud_device_id: "g1-sim-01".into(),
            cloud_status_text: String::new(),
            cloud_status_tone: 0,
            cloud_tasks: Vec::new(),
            cloud_tasks_sig: String::new(),
            cloud_task_selected: 0,
            cloud_project_sig: String::new(),
            cloud_project_ids: Vec::new(),
            last_published_ctask: None,
            pending_materialization: None,
            pending_delete: None,
            cloud_session_gen: 0,
            cloud_in_flight: None,
            pending_backend_intents: Vec::new(),
            gs_synced_once: false,
            gs_account_en: None,
            last_bridge_revision: 0,
            last_bridge_auth_epoch: 0,
        }
    }
}

impl TaskUi {
    fn clear_widgets(&mut self) {
        self.hub_root = None;
        self.hub_list_view = None;
        self.hub_ws_view = None;
        self.hub_btn_tab_local = None;
        self.hub_btn_tab_cloud = None;
        self.hub_btn_new_task = None;
        self.hub_btn_open_data_lib = None;
        self.hub_btn_open_model_lib = None;
        self.hub_local_cards_box = None;
        self.hub_cloud_cards_box = None;
        self.hub_inspector = None;
        self.hub_insp_sig.clear();
        self.hub_insp_close_btn = None;
        self.hub_insp_local_open_btn = None;
        self.hub_insp_local_edit_btn = None;
        self.hub_insp_local_cap_btn = None;
        self.hub_insp_local_del_btn = None;
        self.hub_insp_cloud_claim_btn = None;
        self.hub_insp_cloud_unclaim_btn = None;
        self.hub_insp_cloud_edit_btn = None;
        self.hub_insp_cloud_takedown_btn = None;
        self.hub_insp_cloud_relist_btn = None;
        self.hub_insp_cloud_complete_btn = None;
        self.hub_insp_cloud_del_btn = None;
        self.hub_cloud_toolbar = None;
        self.hub_btn_cloud_proj_modal = None;
        self.hub_btn_cloud_publish_modal = None;
        self.hub_local_sig.clear();
        self.hub_cloud_sig.clear();
        self.hub_local_inspect_btns.clear();
        self.hub_cloud_inspect_btns.clear();
        self.hub_local_open_btns.clear();
        self.hub_local_edit_btns.clear();
        self.hub_local_cap_btns.clear();
        self.hub_cloud_open_mgr_btns.clear();
        self.hub_btn_refresh_cloud = None;
        self.hub_ws_sig.clear();
        self.hub_ws_title_lbl = None;
        self.hub_ws_meta_lbl = None;
        self.hub_ws_data_box = None;
        self.hub_ws_model_box = None;
        self.hub_ws_btn_back = None;
        self.hub_ws_btn_capture = None;
        self.hub_ws_btn_train = None;
        self.hub_ws_btn_rl = None;
        self.hub_ws_btn_edit = None;
        self.hub_ws_btn_scene = None;
        self.hub_ws_data_open_btns.clear();
        self.hub_ws_model_open_btns.clear();
        self.btn_view_list = None;
        self.btn_view_editor = None;
        self.view_list_box = None;
        self.view_editor_box = None;
        self.btn_tab_local = None;
        self.btn_tab_cloud = None;
        self.local_list_box = None;
        self.cloud_list_box = None;
        self.filter_row = None;
        self.filter_row2 = None;
        self.filter_search = None;
        self.filter_state_pick = None;
        self.filter_prov_pick = None;
        self.filter_source_pick = None;
        self.list_summary_lbl = None;
        self.local_grouped_lbl = None;
        self.status_banner = None;
        self.contract_lbl = None;
        self.capability_banner = None;
        self.local_demo_banner = None;
        self.cloud_status_banner = None;
        self.target_ep_input = None;
        self.prov_pick = None;
        self.init_desc_input = None;
        self.steps_preview_lbl = None;
        self.stage_tags_toggle = None;
        self.stage_tags_body = None;
        self.custom_step_input = None;
        self.btn_add_step = None;
        self.btn_clear_steps = None;
        self.btn_manage_scenes = None;
        self.template_btns.clear();
        self.btn_enter_capture = None;
        self.btn_fork_version = None;
        self.btn_toggle_archive = None;
        self.btn_delete_local_task = None;
        self.cloud_project_pick = None;
        self.btn_toggle_proj_panel = None;
        self.proj_panel_box = None;
        self.proj_id_input = None;
        self.proj_name_input = None;
        self.proj_desc_input = None;
        self.btn_proj_create = None;
        self.btn_proj_update = None;
        self.btn_proj_archive = None;
        self.btn_proj_delete = None;
        self.btn_open_upload_modal = None;
        self.btn_refresh_cloud = None;
        self.btn_claim_selected = None;
        self.btn_unclaim_selected = None;
        self.btn_edit_cloud_task = None;
        self.btn_mark_completed = None;
        self.btn_takedown = None;
        self.btn_relist_task = None;
        self.btn_delete_cloud_task = None;
        self.cloud_edit_box = None;
        self.cloud_edit_scene_input = None;
        self.cloud_edit_ep_input = None;
        self.cloud_edit_desc_input = None;
        self.btn_cloud_edit_save = None;
        self.btn_cloud_edit_cancel = None;
        self.cloud_task_pick = None;
        self.cloud_task_cards_box = None;
        self.cloud_task_card_select_btns.clear();
        self.cloud_task_detail_lbl = None;
        self.materialize_banner = None;
        self.btn_confirm_materialize = None;
        self.upload_modal_box = None;
        self.upload_task_pick = None;
        self.upload_project_pick = None;
        self.btn_upload_confirm = None;
        self.btn_upload_cancel = None;
        self.cloud_tasks_sig.clear();
        self.cloud_project_sig.clear();
        self.upload_task_sig.clear();
        self.upload_project_sig.clear();
    }

    fn set_cloud_status(&mut self, text: impl Into<String>, tone: u8) {
        self.cloud_status_text = text.into();
        self.cloud_status_tone = tone;
    }
}

fn t_card(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Card{width:Fill height:Fit flow:Down padding:Inset{left:8 right:8 top:6 bottom:6} spacing:4.0}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn t_row(cx: &mut Cx, spacing: f64) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:Fill height:Fit flow:Right spacing:#(spacing) align:Align{y:0.5}}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn t_wrap_row(cx: &mut Cx, spacing: f64) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:Fill height:Fit flow:Right{wrap:true} spacing:#(spacing) align:Align{y:0.5}}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn t_btn(cx: &mut Cx, text: &str, primary: bool) -> WidgetRef {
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

fn t_danger_btn(cx: &mut Cx, text: &str) -> WidgetRef {
    let b = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.SoftDanger{width:Fit height:26 min_height:26 padding:Inset{left:8 right:8 top:0 bottom:0}}
        });
        WidgetRef::script_from_value(vm, v)
    });
    b.set_text(cx, text);
    b
}

fn local_task_deletion_blockers(s: &RoboticsSnapshot, task: &ResourceRef) -> Vec<String> {
    let auto_skill_def_id = format!("task.{}", task.id);
    let mut blockers = Vec::new();
    for inst in s.resources.skill_instances.values() {
        let points_to_task = s
            .resources
            .skill_definitions
            .get(&inst.definition.key())
            .is_some_and(|sd| sd.task == *task)
            || (inst.definition.id == auto_skill_def_id
                && inst.definition.version == task.version);
        if points_to_task {
            blockers.push(format!("技能 {}", inst.meta.reference.key()));
        }
    }
    for model in s.resources.models.values() {
        let refs_task = model
            .provenance
            .get("task")
            .and_then(|v| serde_json::from_value::<ResourceRef>(v.clone()).ok())
            .is_some_and(|r| r == *task);
        if refs_task {
            blockers.push(format!("模型 {}", model.meta.reference.key()));
        }
    }
    for job in s.jobs.values().filter(|j| !j.phase.terminal()) {
        let req_refs = serde_json::to_value(&job.request)
            .ok()
            .and_then(|v| v.get("task").cloned())
            .and_then(|v| serde_json::from_value::<ResourceRef>(v).ok())
            .is_some_and(|r| r == *task);
        if req_refs {
            blockers.push(format!("活动作业 {}", job.id));
        }
    }
    blockers
}

fn t_card_select_btn(cx: &mut Cx, text: &str, primary: bool) -> WidgetRef {
    let b = cx.with_vm(|vm| {
        let v = if primary {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Primary{width:Fill height:28 min_height:28 align:Align{x:0.0 y:0.5} padding:Inset{left:10 right:10 top:0 bottom:0}}
            })
        } else {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Action{width:Fill height:26 min_height:26 align:Align{x:0.0 y:0.5} padding:Inset{left:10 right:10 top:0 bottom:0}}
            })
        };
        WidgetRef::script_from_value(vm, v)
    });
    b.set_text(cx, text);
    b
}

fn t_input(cx: &mut Cx, placeholder: &str) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Input{width:Fill height:26}
        });
        WidgetRef::script_from_value(vm, v)
    });
    w.as_text_input().set_empty_text(cx, placeholder.to_string());
    w
}

fn t_banner(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.StatusBanner{width:Fill height:Fit padding:Inset{left:8 right:8 top:4 bottom:4}}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn t_clicked(slot: &Option<WidgetRef>, actions: &Actions) -> bool {
    slot.as_ref().is_some_and(|b| b.as_button().clicked(actions))
}

fn format_cloud_err(err: &CloudTaskError, en: bool) -> String {
    if matches!(err, CloudTaskError::SelfClaimForbidden) {
        return self_claim_forbidden_copy(en).to_string();
    }
    let c = err.contract();
    format!("[{}] {}", c.error_code, err)
}

fn source_badge(task: &TaskDefinition, en: bool) -> String {
    match extract_task_spec(task).map(|sp| sp.source) {
        Some(src) => {
            let base = src.kind().label(en);
            if src.is_local_test() {
                format!("[{base}·LOCAL TEST]")
            } else {
                format!("[{base}]")
            }
        }
        None => format!("[{}]", TaskSourceKind::Local.label(en)),
    }
}

fn match_badge(outcome: &SceneMatchOutcome, en: bool) -> &'static str {
    match outcome {
        SceneMatchOutcome::Matched(_) => {
            if en {
                "✓ Match"
            } else {
                "✓ 匹配"
            }
        }
        SceneMatchOutcome::NeedsMaterialization { .. } => {
            if en {
                "⚠ Materialize"
            } else {
                "⚠ 待物化"
            }
        }
        SceneMatchOutcome::ContractConflict { .. } => {
            if en {
                "✗ Conflict"
            } else {
                "✗ 冲突"
            }
        }
        SceneMatchOutcome::UnsupportedProfile(_) => {
            if en {
                "✗ Unsupported"
            } else {
                "✗ 不支持"
            }
        }
    }
}

fn format_local_grouped_summary(
    filtered: &[&(TaskDefinition, TaskLifecycleState)],
    s: &RoboticsSnapshot,
    current_subject: Option<&str>,
    en: bool,
) -> String {
    let mut pure_local = Vec::new();
    let mut by_project: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (t, st) in filtered {
        let target_ep = extract_task_spec(t).map(|sp| sp.target_episodes).unwrap_or(10);
        let ep_cnt: u64 = s
            .resources
            .datasets
            .values()
            .filter(|d| d.task == t.meta.reference)
            .map(|d| d.episodes)
            .sum();
        let pct = (task_completion_progress(ep_cnt, target_ep) * 100.0).round() as u32;
        let spec = extract_task_spec(t);
        let src = spec.as_ref().map(|sp| &sp.source);
        let access_tag = match src {
            Some(TaskSource::CloudPublished { created_by, .. }) => {
                if let (Some(me), Some(owner)) = (current_subject, created_by.as_deref()) {
                    if me != owner {
                        if en { "[Read-only]" } else { "[只读·他人]" }
                    } else if en { "[Own·Runnable]" } else { "[本人发布·可采/训]" }
                } else if en {
                    "[Own·Runnable]"
                } else {
                    "[本人发布·可采/训]"
                }
            }
            Some(TaskSource::CloudClaimed { created_by, .. }) => {
                if let (Some(me), Some(owner)) = (current_subject, created_by.as_deref()) {
                    if me != owner {
                        if en { "[Claimed·Read-only src]" } else { "[已领·来源只读]" }
                    } else {
                        ""
                    }
                } else {
                    ""
                }
            }
            _ => "",
        };
        let line = format!(
            "• {} [{}] {}% ({}/{}){}",
            t.meta.reference.key(),
            st.label(en),
            pct,
            ep_cnt,
            target_ep,
            if access_tag.is_empty() {
                String::new()
            } else {
                format!(" {access_tag}")
            }
        );
        match src.and_then(|s| s.project_name()) {
            Some(proj) if !proj.trim().is_empty() && proj != "local" => {
                by_project.entry(proj.to_string()).or_default().push(line);
            }
            _ => pure_local.push(line),
        }
    }
    let mut sections = Vec::new();
    if !pure_local.is_empty() {
        sections.push(format!(
            "{}\n{}",
            if en { "Pure Local Tasks" } else { "纯本地任务" },
            pure_local.join("\n")
        ));
    }
    for (proj, lines) in by_project {
        sections.push(format!(
            "{}: {proj}\n{}",
            if en { "Project" } else { "项目" },
            lines.join("\n")
        ));
    }
    if sections.is_empty() {
        if en {
            "No tasks match filter".into()
        } else {
            "当前筛选无任务".into()
        }
    } else {
        sections.join("\n\n")
    }
}

fn is_loopback_http_url(raw: &str) -> bool {
    url::Url::parse(raw.trim()).ok().is_some_and(|u| {
        u.scheme() == "http"
            && u.host_str()
                .is_some_and(dorobot_studio_core::collection_task_client::is_loopback_host)
    })
}

impl RoboticsPanel {
    fn active_cloud_credentials(&self) -> (String, String) {
        let url = if !self.cloud_session.active_cloud_url.trim().is_empty() {
            self.cloud_session.active_cloud_url.trim().to_string()
        } else {
            self.task_ui.cloud_url.trim().to_string()
        };
        let tok = if !self.cloud_session.active_token.trim().is_empty() {
            self.cloud_session.active_token.trim().to_string()
        } else {
            self.task_ui.cloud_token.trim().to_string()
        };
        (url, tok)
    }

    pub(super) fn resolve_active_cloud_client(&mut self) -> Result<CloudTaskClient, String> {
        self.pull_cloud_bridge();
        let (mut url, tok) = self.active_cloud_credentials();
        let use_local = self.cloud_session.settings.use_local_demo_server;
        let live_local = self
            .runtime
            .local_cloud_demo_info()
            .or_else(dorobot_studio_core::cloud_bridge::local_demo_info);
        if use_local || (url.is_empty() && live_local.is_some()) {
            let demo_info = live_local.or_else(|| {
                if use_local {
                    self.runtime.start_local_cloud_demo().ok()
                } else {
                    None
                }
            });
            if let Some((demo_url, _)) = demo_info {
                if url.is_empty()
                    || !url.starts_with("http")
                    || (use_local && is_loopback_http_url(&url))
                {
                    url = demo_url.clone();
                    self.cloud_session.active_cloud_url = demo_url;
                    self.sync_token_mirror();
                }
            }
        }
        CloudTaskClient::new_checked(&url, &tok, CloudEndpointPolicy::default()).map_err(|e| {
            let msg = format!("[{}] {e}", e.contract().error_code);
            self.notice = msg.clone();
            self.notice_error = true;
            msg
        })
    }

    fn sync_token_mirror(&mut self) {
        self.task_ui.cloud_url = self.cloud_session.active_cloud_url.clone();
        self.task_ui.cloud_token = self.cloud_session.active_token.clone();
    }

    pub(super) fn publish_cloud_bridge(&mut self) {
        let is_local = self.runtime.is_local_cloud_url(&self.cloud_session.active_cloud_url);
        let snap = dorobot_studio_core::cloud_bridge::publish_session(
            self.cloud_session.active_cloud_url.clone(),
            self.cloud_session.active_token.clone(),
            self.cloud_session.current_subject().map(str::to_owned),
            is_local,
            self.cloud_session.settings.use_local_demo_server,
            self.cloud_session.status_text.clone(),
            self.cloud_session.status_tone,
        );
        self.task_ui.last_bridge_revision = snap.revision;
        self.task_ui.last_bridge_auth_epoch = snap.auth_epoch;
    }

    #[cfg(test)]
    pub(super) fn seed_cloud_in_flight_for_test(&mut self, op: &str) {
        let (_tx, rx) = mpsc::channel();
        self.start_cloud_job(op, rx);
    }

    #[cfg(test)]
    pub(super) fn has_cloud_in_flight_for_test(&self) -> bool {
        self.task_ui.cloud_in_flight.is_some()
    }

    fn start_cloud_job(&mut self, op: &str, rx: Receiver<CloudJobResult>) {
        self.task_ui.cloud_in_flight = Some((op.into(), self.task_ui.cloud_session_gen, rx));
    }

    pub(super) fn clear_cloud_task_cache_and_bump_gen(&mut self) {
        self.task_ui.cloud_session_gen = self.task_ui.cloud_session_gen.wrapping_add(1);
        self.task_ui.cloud_in_flight = None;
        self.task_ui.cloud_tasks.clear();
        self.task_ui.cloud_task_selected = 0;
        self.task_ui.cloud_tasks_sig.clear();
        self.task_ui.hub_cloud_sig.clear();
        self.task_ui.cloud_project_sig.clear();
        self.task_ui.upload_project_sig.clear();
        self.task_ui.cloud_project.clear();
        self.task_ui.cloud_hub_auto_fetch_rev = 0;
        self.cloud_session.projects.clear();
        if matches!(
            self.task_ui.inspected_hub_item,
            Some(InspectedHubTask::Cloud(_))
        ) {
            self.task_ui.inspected_hub_item = None;
        }
    }

    pub(super) fn pull_cloud_bridge(&mut self) -> bool {
        let snap = dorobot_studio_core::cloud_bridge::snapshot();
        if snap.revision == self.task_ui.last_bridge_revision {
            return false;
        }
        self.task_ui.last_bridge_revision = snap.revision;
        if snap.revision == 0 {
            return false;
        }
        let prev_key = (
            dorobot_studio_core::cloud_bridge::canonical_http_origin(
                &self.cloud_session.active_cloud_url,
            ),
            self.cloud_session.current_subject().map(str::to_owned),
        );
        let next_user = snap.signed_in_user.filter(|u| !u.trim().is_empty());
        let next_key = (
            dorobot_studio_core::cloud_bridge::canonical_http_origin(&snap.cloud_url),
            next_user.clone(),
        );
        let auth_changed =
            prev_key != next_key || snap.auth_epoch != self.task_ui.last_bridge_auth_epoch;
        self.task_ui.last_bridge_auth_epoch = snap.auth_epoch;
        if auth_changed {
            self.clear_cloud_task_cache_and_bump_gen();
        }
        self.cloud_session.active_cloud_url = snap.cloud_url.clone();
        self.cloud_session.active_token = snap.active_token.clone();
        self.cloud_session.settings.use_local_demo_server = snap.use_local_demo_server;
        self.cloud_session.status_text = snap.status_text.clone();
        self.cloud_session.status_tone = snap.status_tone;
        if let Some(user) = next_user {
            self.cloud_session.boot_phase = CloudBootPhase::Ready;
            self.cloud_session.auto_boot_started = true;
            self.cloud_session.settings.saved_username = user.clone();
            if snap.active_token.is_empty() {
                self.cloud_session.settings.saved_token = None;
                self.cloud_session.settings.saved_token_origin = None;
            } else {
                let origin =
                    dorobot_studio_core::cloud_bridge::canonical_http_origin(&snap.cloud_url);
                if origin.is_some() {
                    self.cloud_session.settings.saved_token = Some(snap.active_token.clone());
                    self.cloud_session.settings.saved_token_origin = origin;
                } else {
                    self.cloud_session.settings.saved_token = None;
                    self.cloud_session.settings.saved_token_origin = None;
                }
            }
            self.cloud_session.principal = Some(AuthMeResponse {
                subject: user,
                role: "member".into(),
                projects: Vec::new(),
                local_test_server: snap.is_local_test,
            });
            self.task_ui.cloud_project_sig.clear();
            self.task_ui.upload_project_sig.clear();
            self.task_ui.cloud_tasks_sig.clear();
            self.task_ui.cloud_status_text.clear();
            self.task_ui.cloud_status_tone = 0;
        } else {
            self.cloud_session.principal = None;
            self.cloud_session.settings.saved_token = None;
            self.cloud_session.settings.saved_token_origin = None;
            self.cloud_session.projects.clear();
            self.cloud_session.boot_phase = CloudBootPhase::AuthRequired;
        }
        self.sync_token_mirror();
        self.task_ui.gs_synced_once = false;
        true
    }

    pub(super) fn effective_task_state(
        &self,
        s: &RoboticsSnapshot,
        task: &TaskDefinition,
    ) -> TaskLifecycleState {
        let cl = self.runtime.closed_loop_snapshot();
        let datasets: Vec<&DatasetRecord> = s.resources.datasets.values().collect();
        let models: Vec<&ModelRecord> = s.resources.models.values().collect();
        let skills: Vec<&SkillInstance> = s.resources.skill_instances.values().collect();
        compute_effective_lifecycle_state(task, &cl.releases, &datasets, &models, &skills)
    }

    pub(super) fn active_task_capture_params(
        &self,
        s: &RoboticsSnapshot,
    ) -> (String, Vec<String>, u32, Result<(), String>) {
        let Some(task) = self
            .selected(Kind::Task)
            .and_then(|r| s.resources.tasks.get(&r.key()))
        else {
            return (
                String::new(),
                Vec::new(),
                0,
                Err(self
                    .tr(
                        "请先选择场景并保存任务版本后再进入采集",
                        "Select a scene and save the task before entering capture",
                    )
                    .into()),
            );
        };
        let Some(scene) = s.resources.scenes.get(&task.scene.key()) else {
            return (
                task.meta.reference.id.clone(),
                Vec::new(),
                0,
                Err(if self.en {
                    format!(
                        "Task {} references missing scene {}; bind a valid scene first",
                        task.meta.reference.key(),
                        task.scene.key()
                    )
                } else {
                    format!(
                        "任务 {} 绑定的场景 {} 不存在，请先绑定有效场景并保存",
                        task.meta.reference.key(),
                        task.scene.key()
                    )
                }),
            );
        };
        if !s.resources.devices.contains_key(&scene.principal_device.key()) {
            return (
                task.meta.reference.id.clone(),
                Vec::new(),
                0,
                Err(if self.en {
                    format!(
                        "Scene {} references missing robot device {}",
                        scene.meta.reference.key(),
                        scene.principal_device.key()
                    )
                } else {
                    format!(
                        "场景 {} 绑定的主机器人 {} 不存在，请先检查场景配置",
                        scene.meta.reference.key(),
                        scene.principal_device.key()
                    )
                }),
            );
        }
        let eff = self.effective_task_state(s, task);
        let gate = crate::task_lifecycle::can_start_capture(eff);
        let spec = extract_task_spec(task);
        let title = task.meta.reference.id.clone();
        let steps = spec.as_ref().map(|sp| sp.step_labels()).unwrap_or_default();
        let target_ep = spec.map(|sp| sp.target_episodes).unwrap_or(10);
        (title, steps, target_ep, gate)
    }

    pub(super) fn switch_task_sub_view(&mut self, cx: &mut Cx, view: TaskSubView) {
        self.task_ui.sub_view = view;
        self.apply_task_view_visibility(cx);
        self.root.redraw(cx);
    }

    pub(super) fn switch_task_list_tab(&mut self, cx: &mut Cx, tab: TaskListTab) {
        self.task_ui.list_tab = tab;
        self.apply_task_view_visibility(cx);
        self.root.redraw(cx);
    }

    fn apply_task_view_visibility(&self, cx: &mut Cx) {
        let is_list = self.task_ui.sub_view == TaskSubView::List;
        let is_local_tab = self.task_ui.list_tab == TaskListTab::Local;
        if let Some(b) = &self.task_ui.btn_view_list {
            style::set_toggle_active(cx, b, is_list);
        }
        if let Some(b) = &self.task_ui.btn_view_editor {
            style::set_toggle_active(cx, b, !is_list);
        }
        if let Some(v) = &self.task_ui.view_list_box {
            v.set_visible(cx, is_list);
        }
        if let Some(v) = &self.task_ui.view_editor_box {
            v.set_visible(cx, !is_list);
        }
        if let Some(b) = &self.task_ui.btn_tab_local {
            style::set_toggle_active(cx, b, is_local_tab);
        }
        if let Some(b) = &self.task_ui.btn_tab_cloud {
            style::set_toggle_active(cx, b, !is_local_tab);
        }
        if let Some(v) = &self.task_ui.local_list_box {
            v.set_visible(cx, is_local_tab);
        }
        if let Some(v) = &self.task_ui.cloud_list_box {
            v.set_visible(cx, !is_local_tab);
        }
        if let Some(v) = &self.task_ui.upload_modal_box {
            v.set_visible(cx, !is_local_tab && self.task_ui.upload_modal_open);
        }
    }

    pub(super) fn close_cloud_subform_modal(&mut self, cx: &mut Cx) {
        self.task_ui.proj_panel_open = false;
        self.task_ui.cloud_edit_open = false;
        self.task_ui.upload_modal_open = false;
        self.sync_cloud_subform_modal(cx);
    }

    pub(super) fn sync_cloud_subform_modal(&mut self, cx: &mut Cx) {
        let any_open = self.task_ui.proj_panel_open
            || self.task_ui.cloud_edit_open
            || self.task_ui.upload_modal_open;
        if let Some(pb) = &self.task_ui.proj_panel_box {
            pb.set_visible(cx, self.task_ui.proj_panel_open);
        }
        if let Some(eb) = &self.task_ui.cloud_edit_box {
            eb.set_visible(cx, self.task_ui.cloud_edit_open);
        }
        if let Some(ub) = &self.task_ui.upload_modal_box {
            ub.set_visible(cx, self.task_ui.upload_modal_open);
        }
        let modal = self.root.modal(cx, ids!(cloud_subform_modal));
        if modal.is_empty() {
            return;
        }
        if !any_open {
            self.cloud_subform_modal_opened = false;
            if modal.is_open() {
                modal.close(cx);
            }
            return;
        }
        let title = if self.task_ui.proj_panel_open {
            self.tr("管理云端项目", "Manage Cloud Projects")
        } else if self.task_ui.cloud_edit_open {
            self.tr("编辑云端任务元数据", "Edit Cloud Task Metadata")
        } else {
            self.tr("上传本地任务到云端项目", "Upload Local Task to Cloud Project")
        };
        self.root
            .label(cx, ids!(cloud_subform_title))
            .set_text(cx, title);
        if !modal.is_open() {
            if self.cloud_subform_modal_opened {
                self.task_ui.proj_panel_open = false;
                self.task_ui.cloud_edit_open = false;
                self.task_ui.upload_modal_open = false;
                self.cloud_subform_modal_opened = false;
                if let Some(pb) = &self.task_ui.proj_panel_box {
                    pb.set_visible(cx, false);
                }
                if let Some(eb) = &self.task_ui.cloud_edit_box {
                    eb.set_visible(cx, false);
                }
                if let Some(ub) = &self.task_ui.upload_modal_box {
                    ub.set_visible(cx, false);
                }
                return;
            }
            modal.open(cx);
            self.cloud_subform_modal_opened = true;
        }
    }

    pub(super) fn execute_pending_task_delete(
        &mut self,
        cx: &mut Cx,
        backend: &mut dyn Backend,
        pending: PendingTaskDelete,
    ) {
        match pending {
            PendingTaskDelete::Local { task_ref } => {
                backend.dispatch(Intent::Robotics(RoboticsIntent::DeleteTask {
                    task: task_ref.clone(),
                }));
                self.notice = if self.en {
                    format!("Deleted task {}", task_ref.key())
                } else {
                    format!("已提交安全删除任务 {}", task_ref.key())
                };
                self.notice_error = false;
            }
            PendingTaskDelete::Cloud { .. } => {
                if let Err(err) = self.begin_delete_cloud_task(cx) {
                    self.task_ui.set_cloud_status(err.clone(), 3);
                    self.notice = err;
                    self.notice_error = true;
                }
            }
        }
        self.root.redraw(cx);
    }

    pub(super) fn sync_global_settings_modal(&mut self, cx: &mut Cx) {
        self.pull_cloud_bridge();
        #[cfg(not(test))]
        if self.global_settings_open {
            self.global_settings_open = false;
            self.global_settings_modal_opened = false;
            dorobot_studio_core::cloud_bridge::request_open_host_settings();
            return;
        }
        let modal = self.root.modal(cx, ids!(global_settings_modal));
        if modal.is_empty() {
            return;
        }
        if !self.global_settings_open {
            self.global_settings_modal_opened = false;
            if modal.is_open() {
                modal.close(cx);
            }
            return;
        }
        if !modal.is_open() {
            if self.global_settings_modal_opened {
                self.global_settings_open = false;
                self.global_settings_modal_opened = false;
                return;
            }
            modal.open(cx);
            self.global_settings_modal_opened = true;
        }
        let light = style::theme_key(cx, &self.root).0;
        self.root.label(cx, ids!(gs_modal_title)).set_text(
            cx,
            self.tr("全局设置 · 云端与账号", "Global Settings · Cloud & Account"),
        );
        self.root
            .button(cx, ids!(gs_preset_local))
            .set_text(cx, self.tr("本机测试", "Local Test"));
        self.root
            .button(cx, ids!(gs_preset_lan))
            .set_text(cx, self.tr("局域网", "LAN"));
        self.root
            .button(cx, ids!(gs_preset_https))
            .set_text(cx, self.tr("公网 HTTPS", "Public HTTPS"));
        self.root
            .label(cx, ids!(gs_url_lbl))
            .set_text(cx, "Cloud URL");
        self.root
            .button(cx, ids!(gs_btn_test_connection))
            .set_text(cx, self.tr("测试连接", "Test Connection"));
        self.root.label(cx, ids!(gs_account_lbl)).set_text(
            cx,
            self.tr("切换账号", "Switch Account"),
        );
        self.root.label(cx, ids!(gs_privacy_caption)).set_text(
            cx,
            self.tr(
                "账号密码仅用于换取会话令牌，自定义密码绝不落盘。",
                "Credentials are exchanged for session tokens; custom passwords stay in memory only.",
            ),
        );
        self.root
            .label(cx, ids!(gs_user_lbl))
            .set_text(cx, self.tr("用户名", "Username"));
        self.root
            .label(cx, ids!(gs_pass_lbl))
            .set_text(cx, self.tr("密码", "Password"));
        self.root
            .button(cx, ids!(gs_btn_login))
            .set_text(cx, self.tr("登录", "Sign In"));
        self.root
            .button(cx, ids!(gs_btn_logout))
            .set_text(cx, self.tr("退出登录", "Sign Out"));
        self.root
            .button(cx, ids!(gs_btn_reset_session))
            .set_text(cx, self.tr("重置会话", "Reset Session"));
        if self.task_ui.gs_account_en != Some(self.en) {
            self.task_ui.gs_account_en = Some(self.en);
            let labels = if self.en {
                vec![
                    "Select demo account…".to_string(),
                    "dora (Publisher)".to_string(),
                    "bob (Collaborator)".to_string(),
                ]
            } else {
                vec![
                    "选择演示账号…".to_string(),
                    "dora（发布者）".to_string(),
                    "bob（协作者）".to_string(),
                ]
            };
            let pick = self.root.drop_down(cx, ids!(gs_account_pick));
            let prev = pick.selected_item();
            pick.set_labels(cx, labels);
            pick.set_selected_item(cx, prev.min(2));
        }
        self.root.label(cx, ids!(gs_preset_hint_lbl)).set_text(
            cx,
            self.tr(
                "默认演示账号：dora / dora123",
                "Default demo account: dora / dora123",
            ),
        );
        if !self.task_ui.gs_synced_once {
            self.task_ui.gs_synced_once = true;
            let (url, _) = self.active_cloud_credentials();
            self.root.text_input(cx, ids!(gs_cloud_url_input)).set_text(cx, &url);
            let user = if self.cloud_session.settings.saved_username.is_empty() {
                DEFAULT_DEMO_USER.to_string()
            } else {
                self.cloud_session.settings.saved_username.clone()
            };
            self.root.text_input(cx, ids!(gs_username_input)).set_text(cx, &user);
        }
        let demo_on = self.runtime.local_cloud_demo_info().is_some();
        self.root.button(cx, ids!(gs_local_server_switch)).set_text(
            cx,
            if demo_on {
                self.tr("⚡ 本机测试 Cloud: 开", "⚡ Local Test Cloud: ON")
            } else {
                self.tr("⚡ 本机测试 Cloud: 关", "⚡ Local Test Cloud: OFF")
            },
        );
        let status = if !self.cloud_session.status_text.is_empty() {
            self.cloud_session.status_text.clone()
        } else if let Some(ref p) = self.cloud_session.principal {
            if self.en {
                format!("Signed in as {} ({})", p.subject, self.cloud_session.boot_phase.label(true))
            } else {
                format!("当前账号：{}（{}）", p.subject, self.cloud_session.boot_phase.label(false))
            }
        } else {
            self.cloud_session.boot_phase.label(self.en).to_string()
        };
        let b = self.root.widget(cx, ids!(gs_status_banner));
        b.set_visible(cx, !status.is_empty());
        if !status.is_empty() {
            style::set_banner_tone(cx, &b, &status, light, self.cloud_session.status_tone);
        }
        let busy = self.task_ui.cloud_in_flight.is_some();
        self.root.button(cx, ids!(gs_btn_login)).set_enabled(cx, !busy);
        self.root
            .button(cx, ids!(gs_btn_test_connection))
            .set_enabled(cx, !busy);
        self.root
            .button(cx, ids!(gs_btn_logout))
            .set_enabled(cx, !busy && !self.cloud_session.active_token.is_empty());
    }

    pub(super) fn handle_global_settings_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
    ) -> bool {
        if self.root.button(cx, ids!(gs_close)).clicked(actions)
            || self.root.modal(cx, ids!(global_settings_modal)).dismissed(actions)
        {
            self.global_settings_open = false;
            self.global_settings_modal_opened = false;
            self.sync_global_settings_modal(cx);
            self.root.redraw(cx);
            return true;
        }
        for (btn_id, preset_idx) in [
            (ids!(gs_preset_local) as &[LiveId], 0usize),
            (ids!(gs_preset_lan), 1usize),
            (ids!(gs_preset_https), 2usize),
        ] {
            if self.root.button(cx, btn_id).clicked(actions) {
                let presets = dorobot_studio_core::cloud_bridge::load_persisted_cloud_auth()
                    .effective_presets();
                if let Some(p) = presets.get(preset_idx) {
                    let target_url = if p.is_local_test {
                        self.runtime
                            .local_cloud_demo_info()
                            .map(|(u, _)| u)
                            .or_else(|| self.runtime.start_local_cloud_demo().ok().map(|(u, _)| u))
                            .unwrap_or_else(|| p.url.clone())
                    } else {
                        p.url.clone()
                    };
                    self.root
                        .text_input(cx, ids!(gs_cloud_url_input))
                        .set_text(cx, &target_url);
                    self.cloud_session.active_cloud_url = target_url.clone();
                    self.task_ui.cloud_url = target_url;
                    self.sync_global_settings_modal(cx);
                    self.root.redraw(cx);
                }
                return true;
            }
        }
        if let Some(idx) = self
            .root
            .drop_down(cx, ids!(gs_account_pick))
            .selected(actions)
        {
            let picked = match idx {
                1 => Some(("dora", "dora123")),
                2 => Some(("bob", "bob123")),
                _ => None,
            };
            if let Some((uname, local_pw)) = picked {
                let url = self.root.text_input(cx, ids!(gs_cloud_url_input)).text();
                self.root
                    .text_input(cx, ids!(gs_username_input))
                    .set_text(cx, uname);
                if self.runtime.is_local_cloud_url(&url) {
                    self.root
                        .text_input(cx, ids!(gs_password_input))
                        .set_text(cx, local_pw);
                } else {
                    self.root
                        .text_input(cx, ids!(gs_password_input))
                        .set_text(cx, "");
                }
                self.sync_global_settings_modal(cx);
                return true;
            }
        }
        if self.root.button(cx, ids!(gs_btn_reset_session)).clicked(actions) {
            self.clear_cloud_task_cache_and_bump_gen();
            self.cloud_session.clear_session(true);
            self.sync_token_mirror();
            self.root.text_input(cx, ids!(gs_username_input)).set_text(cx, "");
            self.root.text_input(cx, ids!(gs_password_input)).set_text(cx, "");
            dorobot_studio_core::cloud_bridge::reset_session(
                self.tr("已登出并重置会话", "Session reset").into(),
            );
            self.task_ui
                .set_cloud_status(self.tr("已登出并重置会话", "Session reset"), 0);
            self.sync_global_settings_modal(cx);
            self.root.redraw(cx);
            return true;
        }
        if self
            .root
            .button(cx, ids!(gs_local_server_switch))
            .clicked(actions)
        {
            if let Err(err) = self.toggle_local_cloud_demo(cx) {
                self.cloud_session.status_text = err.clone();
                self.cloud_session.status_tone = 3;
                self.notice = err;
                self.notice_error = true;
            }
            self.sync_global_settings_modal(cx);
            self.root.redraw(cx);
            return true;
        }
        if self
            .root
            .button(cx, ids!(gs_btn_test_connection))
            .clicked(actions)
        {
            let url = self.root.text_input(cx, ids!(gs_cloud_url_input)).text();
            if let Err(err) = self.begin_test_cloud_connection_for(cx, &url) {
                self.cloud_session.status_text = err.clone();
                self.cloud_session.status_tone = 3;
                self.notice = err;
                self.notice_error = true;
            }
            self.sync_global_settings_modal(cx);
            return true;
        }
        if self.root.button(cx, ids!(gs_btn_login)).clicked(actions) {
            let url = self.root.text_input(cx, ids!(gs_cloud_url_input)).text();
            let user = self.root.text_input(cx, ids!(gs_username_input)).text();
            let pass = self.root.text_input(cx, ids!(gs_password_input)).text();
            if let Err(err) = self.begin_global_login(cx, &url, &user, &pass) {
                self.cloud_session.status_text = err.clone();
                self.cloud_session.status_tone = 3;
                self.notice = err;
                self.notice_error = true;
            } else {
                // Wipe raw password input immediately once dispatched
                self.root.text_input(cx, ids!(gs_password_input)).set_text(cx, "");
            }
            self.sync_global_settings_modal(cx);
            return true;
        }
        if self.root.button(cx, ids!(gs_btn_logout)).clicked(actions) {
            self.begin_global_logout(cx);
            self.sync_global_settings_modal(cx);
            return true;
        }
        false
    }

    pub(super) fn maybe_auto_boot_cloud(&mut self, cx: &mut Cx) {
        if self.cloud_session.auto_boot_started
            || self.cloud_session.boot_phase == CloudBootPhase::Ready
            || !self.cloud_session.settings.use_local_demo_server
            || self.task_ui.cloud_in_flight.is_some()
        {
            return;
        }
        self.cloud_session.auto_boot_started = true;
        self.cloud_session.boot_phase = CloudBootPhase::StartingLocalServer;
        if let Ok((url, _admin_tok)) = self.runtime.start_local_cloud_demo() {
            self.cloud_session.active_cloud_url = url.clone();
            self.task_ui.cloud_url = url.clone();
            let settings = self.cloud_session.settings.clone();
            let allow_dora = settings.should_auto_login_preset_dora();
            self.spawn_startup_sequence(cx, url, Some(settings), allow_dora);
        } else {
            self.cloud_session.boot_phase = CloudBootPhase::AuthRequired;
        }
    }

    fn spawn_startup_sequence(
        &mut self,
        cx: &mut Cx,
        url: String,
        settings_for_origin_binding: Option<crate::cloud_settings::CloudSettingsData>,
        allow_preset_dora_login: bool,
    ) {
        self.cloud_session.boot_phase = CloudBootPhase::WaitingForHealth;
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job("startup", rx);
        thread::spawn(move || {
            let outcome = if let Some(ref settings) = settings_for_origin_binding {
                crate::cloud_settings::run_startup_sequence_for_settings(
                    &url,
                    CloudEndpointPolicy::default(),
                    settings,
                    allow_preset_dora_login,
                    |_| {},
                )
            } else {
                crate::cloud_settings::run_startup_sequence(
                    &url,
                    CloudEndpointPolicy::default(),
                    None,
                    allow_preset_dora_login,
                    |_| {},
                )
            };
            let _ = tx.send(CloudJobResult::Startup(outcome));
        });
        self.root.redraw(cx);
    }

    pub(super) fn toggle_local_cloud_demo(&mut self, cx: &mut Cx) -> Result<bool, String> {
        if self.runtime.local_cloud_demo_info().is_some() {
            self.runtime.stop_local_cloud_demo();
            self.clear_cloud_task_cache_and_bump_gen();
            self.cloud_session.settings.use_local_demo_server = false;
            self.cloud_session.clear_session(true);
            self.sync_token_mirror();
            self.publish_cloud_bridge();
            self.task_ui.set_cloud_status(
                self.tr("已停止本机测试 Cloud 服务", "Local test Cloud server stopped"),
                0,
            );
            if let Some(b) = &self.task_ui.local_demo_banner {
                b.set_visible(cx, false);
            }
            self.root.redraw(cx);
            return Ok(false);
        }
        let (url, _admin_tok) = self.runtime.start_local_cloud_demo()?;
        self.clear_cloud_task_cache_and_bump_gen();
        self.cloud_session.settings.use_local_demo_server = true;
        self.cloud_session.settings.auto_login_preset_dev = true;
        self.cloud_session.active_cloud_url = url.clone();
        self.task_ui.cloud_url = url.clone();
        self.root.text_input(cx, ids!(gs_cloud_url_input)).set_text(cx, &url);
        if self.cloud_session.persist_enabled {
            let _ = CloudSettingsStore::save_default(&self.cloud_session.settings);
        }
        self.task_ui.set_cloud_status(
            if self.en {
                format!("Starting local test Cloud at {url} (waiting for /health)…")
            } else {
                format!("已启动本机测试 Cloud：{url}（等待 /health 就绪并自动登录演示账号 dora）")
            },
            2,
        );
        self.spawn_startup_sequence(cx, url, None, true);
        Ok(true)
    }

    pub(super) fn begin_global_login(
        &mut self,
        cx: &mut Cx,
        url: &str,
        username: &str,
        password: &str,
    ) -> Result<(), String> {
        if self.task_ui.cloud_in_flight.is_some() {
            return Err(self
                .tr("已有云端请求进行中，请稍候", "A Cloud request is already running")
                .into());
        }
        let url = url.trim().trim_end_matches('/').to_string();
        let username = username.trim().to_string();
        if url.is_empty() || username.is_empty() || password.is_empty() {
            return Err(self
                .tr(
                    "请填写 Cloud URL、用户名和密码",
                    "Enter Cloud URL, username, and password",
                )
                .into());
        }
        let password = password.to_string();
        let prev_key = (
            dorobot_studio_core::cloud_bridge::canonical_http_origin(
                &self.cloud_session.active_cloud_url,
            ),
            self.cloud_session.current_subject().map(str::to_owned),
        );
        let next_key = (
            dorobot_studio_core::cloud_bridge::canonical_http_origin(&url),
            Some(username.clone()),
        );
        if prev_key != next_key {
            self.clear_cloud_task_cache_and_bump_gen();
        }
        self.cloud_session.boot_phase = CloudBootPhase::Authenticating;
        self.cloud_session.settings.saved_username = username.clone();
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job("login", rx);
        thread::spawn(move || {
            let result = CloudTaskClient::login_password(
                &url,
                &username,
                &password,
                CloudEndpointPolicy::default(),
            )
            .map(|(client, login)| {
                let (projects, crud) = client
                    .list_projects()
                    .unwrap_or_else(|_| (Vec::new(), false));
                let me = AuthMeResponse {
                    subject: login.subject,
                    role: login.role,
                    projects: login.projects,
                    local_test_server: false,
                };
                (login.token, me, projects, crud)
            });
            let _ = tx.send(CloudJobResult::Login {
                cloud_url: url,
                result,
            });
        });
        self.root.redraw(cx);
        Ok(())
    }

    pub(super) fn begin_global_logout(&mut self, cx: &mut Cx) {
        let (url, tok) = self.active_cloud_credentials();
        self.clear_cloud_task_cache_and_bump_gen();
        self.cloud_session.clear_session(true);
        self.sync_token_mirror();
        self.publish_cloud_bridge();
        if !url.is_empty() && !tok.is_empty() && self.task_ui.cloud_in_flight.is_none() {
            if let Ok(client) = CloudTaskClient::new(&url, &tok) {
                let (tx, rx) = mpsc::channel();
                self.start_cloud_job("logout", rx);
                thread::spawn(move || {
                    let _ = tx.send(CloudJobResult::Logout(client.logout()));
                });
            }
        }
        self.task_ui
            .set_cloud_status(self.tr("已退出登录", "Signed out"), 0);
        self.root.redraw(cx);
    }

    pub(super) fn begin_test_cloud_connection_for(
        &mut self,
        cx: &mut Cx,
        url: &str,
    ) -> Result<(), String> {
        if self.task_ui.cloud_in_flight.is_some() {
            return Err(self
                .tr("已有云端请求进行中，请稍候", "A Cloud request is already running")
                .into());
        }
        let target = url.trim().to_string();
        if target.is_empty() {
            return Err(self
                .tr("请先在全局设置填写 Cloud URL", "Enter Cloud URL in Global Settings")
                .into());
        }
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job("test_conn", rx);
        self.task_ui
            .set_cloud_status(self.tr("正在探测云端 /health…", "Probing Cloud /health…"), 0);
        let (active_url, active_tok) = self.active_cloud_credentials();
        let target_origin = dorobot_studio_core::cloud_bridge::canonical_http_origin(&target);
        let tok = if !active_tok.is_empty()
            && target_origin.is_some()
            && target_origin == dorobot_studio_core::cloud_bridge::canonical_http_origin(&active_url)
        {
            active_tok
        } else {
            String::new()
        };
        thread::spawn(move || {
            let res = CloudTaskClient::probe_health(&target, CloudEndpointPolicy::default())
                .and_then(|_| {
                    if tok.is_empty() {
                        Ok(0)
                    } else {
                        let client = CloudTaskClient::new(&target, &tok)?;
                        client.list(&TaskFilters::default()).map(|l| l.total)
                    }
                });
            let _ = tx.send(CloudJobResult::TestConn(res));
        });
        self.root.redraw(cx);
        Ok(())
    }

    pub(super) fn refresh_cloud_projects(&mut self, cx: &mut Cx) -> Result<(), String> {
        if self.task_ui.cloud_in_flight.is_some() {
            return Ok(());
        }
        let client = self.resolve_active_cloud_client()?;
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job("list_projects", rx);
        thread::spawn(move || {
            let _ = tx.send(CloudJobResult::ListProjects(client.list_projects()));
        });
        self.root.redraw(cx);
        Ok(())
    }

    pub(super) fn refresh_cloud_tasks(&mut self, cx: &mut Cx) -> Result<(), String> {
        if self.task_ui.cloud_in_flight.is_some() {
            return Err(self
                .tr("已有云端请求进行中，请稍候", "A Cloud request is already running")
                .into());
        }
        let client = self.resolve_active_cloud_client()?;
        let project = (!self.task_ui.cloud_project.is_empty()
            && self.task_ui.cloud_project != "__all__")
            .then(|| self.task_ui.cloud_project.clone());
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job("list_tasks", rx);
        self.task_ui
            .set_cloud_status(self.tr("正在拉取云端任务…", "Fetching Cloud tasks…"), 0);
        thread::spawn(move || {
            let res = client
                .list_tasks_meta(&TaskFilters {
                    project: project.as_deref(),
                    ..Default::default()
                })
                .map(|l| l.items);
            let _ = tx.send(CloudJobResult::ListTasks(res));
        });
        self.root.redraw(cx);
        Ok(())
    }

    pub(super) fn begin_publish_task_for(
        &mut self,
        cx: &mut Cx,
        s: &RoboticsSnapshot,
        task_ref: &ResourceRef,
        project_id: &str,
    ) -> Result<(), String> {
        if self.task_ui.cloud_in_flight.is_some() {
            return Err(self
                .tr("已有云端请求进行中，请稍候", "A Cloud request is already running")
                .into());
        }
        let project = project_id.trim().to_string();
        if project.is_empty() || project.eq_ignore_ascii_case("local") {
            return Err(self
                .tr(
                    "上传到云端前必须选择一个真实项目（禁止上传到无项目/local）",
                    "Select a real Cloud project before uploading (local is forbidden)",
                )
                .into());
        }
        let task = s
            .resources
            .tasks
            .get(&task_ref.key())
            .cloned()
            .ok_or_else(|| {
                self.tr("找不到所选本地任务", "Selected local task not found")
                    .to_string()
            })?;
        let scene = s
            .resources
            .scenes
            .get(&task.scene.key())
            .cloned()
            .ok_or_else(|| {
                self.tr("所选任务绑定的标准场景不存在", "Task references missing scene")
                    .to_string()
            })?;
        let device = s
            .resources
            .devices
            .get(&scene.principal_device.key())
            .cloned()
            .ok_or_else(|| {
                self.tr("所选场景绑定的主机器人设备不存在", "Scene references missing device")
                    .to_string()
            })?;
        if !is_cloud_publishable_profile(&scene.contract.robot_profile) {
            return Err(if self.en {
                format!(
                    "Profile '{}' is local-only and cannot be published to Cloud",
                    scene.contract.robot_profile
                )
            } else {
                format!(
                    "本体 '{}' 仅限本地使用，不支持发布到云端",
                    scene.contract.robot_profile
                )
            });
        }
        let camera_names = extract_scene_cameras(&scene, Some(&device));
        if camera_names.is_empty() {
            return Err(self
                .tr(
                    "所选场景/机器人未声明相机列表，无法发布到云端",
                    "Selected scene/device declares no cameras",
                )
                .into());
        }
        let client = self.resolve_active_cloud_client()?;
        let base_spec = extract_task_spec(&task);
        let env_mode = match base_spec.as_ref().map(|sp| sp.provenance_mode) {
            Some(EnvironmentMode::Real) => "real",
            _ => "sim",
        };
        let target_episodes = base_spec
            .as_ref()
            .map(|sp| sp.target_episodes.max(1))
            .unwrap_or(20);
        let init_desc = base_spec
            .as_ref()
            .map(|sp| sp.initial_state_desc.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| scene.meta.description.clone());
        let steps = base_spec
            .as_ref()
            .map(|sp| sp.atomic_steps.clone())
            .unwrap_or_default();
        let dataflow_template = base_spec
            .as_ref()
            .map(|sp| sp.dataflow_template.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| {
                if scene.contract.robot_profile.contains("_real") {
                    "g1_xr_teleop_record.yml".into()
                } else {
                    "g1_sim_vr_collect.yml".into()
                }
            });
        let req = CreateCollectionTaskRequest {
            project,
            scene: scene.meta.reference.key(),
            robot_type: scene.contract.robot_profile.clone(),
            device_id: (!self.task_ui.cloud_device_id.is_empty())
                .then(|| self.task_ui.cloud_device_id.clone()),
            dataflow_template,
            target_episodes,
            abnormal_ratio: base_spec.as_ref().map(|sp| sp.abnormal_ratio).unwrap_or(0.0),
            initial_state_desc: init_desc,
            reset_countdown_sec: base_spec
                .as_ref()
                .map(|sp| sp.reset_countdown_sec)
                .unwrap_or(3),
            camera_names,
            atomic_steps: steps,
            assignee: None,
        };
        req.validate().map_err(|e| format_cloud_err(&e, self.en))?;
        let cloud_url = client.base_url().trim_end_matches('/').to_string();
        let is_local_test = self.runtime.is_local_cloud_url(&cloud_url);
        let idem_key = format!(
            "pub-{}-{}",
            slugify_task_name(&scene.meta.reference.id),
            &Uuid::new_v4().simple().to_string()[..12]
        );
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job("publish_task", rx);
        self.task_ui
            .set_cloud_status(self.tr("正在上传本地任务到云端…", "Uploading local task to Cloud…"), 0);
        let env_str = env_mode.to_string();
        thread::spawn(move || {
            let result = client.create_task_meta(&req, Some(&env_str), &idem_key);
            let _ = tx.send(CloudJobResult::PublishTask {
                base_task: Some(task),
                scene,
                device,
                cloud_url,
                is_local_test,
                result,
            });
        });
        self.root.redraw(cx);
        Ok(())
    }

    pub(super) fn begin_claim_task(
        &mut self,
        cx: &mut Cx,
        task_id: &str,
        enter_capture: bool,
    ) -> Result<(), String> {
        if self.task_ui.cloud_in_flight.is_some() {
            return Err(self
                .tr("已有云端请求进行中，请稍候", "A Cloud request is already running")
                .into());
        }
        let task_id = task_id.trim().to_string();
        if task_id.is_empty() {
            return Err(self
                .tr("请先选择一个云端任务", "Select a Cloud task first")
                .into());
        }
        if let Some(ct) = self.task_ui.cloud_tasks.iter().find(|c| c.task_id == task_id) {
            if self.cloud_session.is_own_task(ct.created_by.as_deref()) {
                let msg = self_claim_forbidden_copy(self.en).to_string();
                self.task_ui.set_cloud_status(msg.clone(), 3);
                self.notice = msg.clone();
                self.notice_error = true;
                return Err(msg);
            }
        }
        let device_id = if self.task_ui.cloud_device_id.is_empty() {
            "g1-sim-01".to_string()
        } else {
            self.task_ui.cloud_device_id.clone()
        };
        let client = self.resolve_active_cloud_client()?;
        let cloud_url = client.base_url().trim_end_matches('/').to_string();
        let is_local_test = self.runtime.is_local_cloud_url(&cloud_url);
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job("claim_task", rx);
        self.task_ui.set_cloud_status(
            if self.en {
                format!("Claiming {task_id} for {device_id}…")
            } else {
                format!("正在为 {device_id} 领取任务 {task_id}…")
            },
            0,
        );
        thread::spawn(move || {
            let result = client.claim_task_meta(&task_id, &device_id, None);
            let _ = tx.send(CloudJobResult::ClaimTask {
                cloud_url,
                is_local_test,
                device_id,
                enter_capture,
                result,
            });
        });
        self.root.redraw(cx);
        Ok(())
    }

    pub(super) fn begin_update_cloud_task_status(
        &mut self,
        cx: &mut Cx,
        status: &str,
    ) -> Result<(), String> {
        if self.task_ui.cloud_in_flight.is_some() {
            return Err(self
                .tr("已有云端请求进行中，请稍候", "A Cloud request is already running")
                .into());
        }
        let Some(ct) = self
            .task_ui
            .cloud_tasks
            .get(self.task_ui.cloud_task_selected)
            .cloned()
        else {
            return Err(self
                .tr("请先选择一个云端任务", "Select a Cloud task first")
                .into());
        };
        let client = self.resolve_active_cloud_client()?;
        let tid = ct.task_id.clone();
        let rev = ct.revision;
        let next = status.to_string();
        let next_send = next.clone();
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job("update_status", rx);
        self.task_ui.set_cloud_status(
            if self.en {
                format!("Updating {tid} → {next}…")
            } else {
                format!("正在更新任务 {tid} 状态为 {next}…")
            },
            0,
        );
        thread::spawn(move || {
            let result = client.update_task_status(&tid, &next_send, rev);
            let _ = tx.send(CloudJobResult::UpdateStatus {
                status: next,
                result,
            });
        });
        self.root.redraw(cx);
        Ok(())
    }

    pub(super) fn begin_unclaim_cloud_task(&mut self, cx: &mut Cx) -> Result<(), String> {
        if self.task_ui.cloud_in_flight.is_some() {
            return Err(self
                .tr("已有云端请求进行中，请稍候", "A Cloud request is already running")
                .into());
        }
        let Some(ct) = self
            .task_ui
            .cloud_tasks
            .get(self.task_ui.cloud_task_selected)
            .cloned()
        else {
            return Err(self
                .tr("请先选择一个云端任务", "Select a Cloud task first")
                .into());
        };
        let client = self.resolve_active_cloud_client()?;
        let tid = ct.task_id.clone();
        let rev = ct.revision;
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job("unclaim_task", rx);
        thread::spawn(move || {
            let result = client.unclaim_task(&tid, rev);
            let _ = tx.send(CloudJobResult::UnclaimTask { result });
        });
        self.root.redraw(cx);
        Ok(())
    }

    pub(super) fn begin_patch_cloud_task_meta(
        &mut self,
        cx: &mut Cx,
        scene: String,
        target_episodes: Option<u32>,
        initial_state_desc: String,
    ) -> Result<(), String> {
        if self.task_ui.cloud_in_flight.is_some() {
            return Err(self
                .tr("已有云端请求进行中，请稍候", "A Cloud request is already running")
                .into());
        }
        let Some(ct) = self
            .task_ui
            .cloud_tasks
            .get(self.task_ui.cloud_task_selected)
            .cloned()
        else {
            return Err(self
                .tr("请先选择一个云端任务", "Select a Cloud task first")
                .into());
        };
        let client = self.resolve_active_cloud_client()?;
        let tid = ct.task_id.clone();
        let patch = dorobot_studio_core::collection_task_client::UpdateCollectionTaskRequest {
            scene: (!scene.trim().is_empty()).then(|| scene.trim().to_string()),
            target_episodes,
            initial_state_desc: Some(initial_state_desc.trim().to_string()),
            base_revision: ct.revision,
            ..Default::default()
        };
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job("patch_task_meta", rx);
        thread::spawn(move || {
            let result = client.patch_task_full(&tid, &patch);
            let _ = tx.send(CloudJobResult::UpdateStatus {
                status: "UPDATED".into(),
                result,
            });
        });
        self.root.redraw(cx);
        Ok(())
    }

    pub(super) fn begin_delete_cloud_task(&mut self, cx: &mut Cx) -> Result<(), String> {
        if self.task_ui.cloud_in_flight.is_some() {
            return Err(self
                .tr("已有云端请求进行中，请稍候", "A Cloud request is already running")
                .into());
        }
        let Some(ct) = self
            .task_ui
            .cloud_tasks
            .get(self.task_ui.cloud_task_selected)
            .cloned()
        else {
            return Err(self
                .tr("请先选择一个云端任务", "Select a Cloud task first")
                .into());
        };
        let client = self.resolve_active_cloud_client()?;
        let tid = ct.task_id.clone();
        let tid_send = tid.clone();
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job("delete_task", rx);
        thread::spawn(move || {
            let result = client.delete_task(&tid_send);
            let _ = tx.send(CloudJobResult::DeleteCloudTask {
                task_id: tid,
                result,
            });
        });
        self.root.redraw(cx);
        Ok(())
    }

    fn begin_cloud_project_action(
        &mut self,
        cx: &mut Cx,
        op: &'static str,
        pid: String,
        name: String,
        desc: String,
        archive_toggle: bool,
    ) -> Result<(), String> {
        if self.task_ui.cloud_in_flight.is_some() {
            return Err(self
                .tr("已有云端请求进行中，请稍候", "A Cloud request is already running")
                .into());
        }
        let client = self.resolve_active_cloud_client()?;
        let target_pid = if pid.trim().is_empty() {
            self.task_ui.cloud_project.clone()
        } else {
            pid.trim().to_string()
        };
        let (tx, rx) = mpsc::channel();
        self.start_cloud_job(op, rx);
        match op {
            "proj_create" => {
                thread::spawn(move || {
                    let result = client.create_project(&target_pid, &name);
                    let _ = tx.send(CloudJobResult::ProjectCreate(result));
                });
            }
            "proj_update" => {
                let next_arch = if archive_toggle {
                    self.cloud_session
                        .projects
                        .iter()
                        .find(|p| p.project_id == target_pid)
                        .map(|p| !p.archived)
                } else {
                    None
                };
                let req = dorobot_studio_core::collection_task_client::UpdateProjectRequest {
                    name: (!name.trim().is_empty()).then(|| name.trim().to_string()),
                    description: (!desc.trim().is_empty() || !archive_toggle)
                        .then(|| desc.trim().to_string()),
                    archived: next_arch,
                };
                thread::spawn(move || {
                    let result = client.update_project(&target_pid, &req);
                    let _ = tx.send(CloudJobResult::ProjectUpdate(result));
                });
            }
            _ => {
                let pid_send = target_pid.clone();
                thread::spawn(move || {
                    let result = client.delete_project(&pid_send);
                    let _ = tx.send(CloudJobResult::ProjectDelete {
                        project_id: target_pid,
                        result,
                    });
                });
            }
        }
        self.root.redraw(cx);
        Ok(())
    }

    pub(super) fn confirm_materialize(
        &mut self,
        cx: &mut Cx,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
    ) -> Result<(), String> {
        let Some(p) = self.task_ui.pending_materialization.take() else {
            return Ok(());
        };
        let (new_dev, new_scene, mut task) = materialize_scene_and_claimed_task(
            &s.resources,
            &p.ctask,
            &p.cloud_url,
            p.is_local_test,
            &p.device_id,
        )?;
        if let Some(mut sp) = extract_task_spec(&task) {
            sp.source.set_created_by(p.created_by);
            let _ = embed_task_spec(&mut task.configuration, &sp);
        }
        let task_ref = task.meta.reference.clone();
        let task_scene = task.scene.clone();
        let task_device = new_scene
            .as_ref()
            .or_else(|| s.resources.scenes.get(&task_scene.key()))
            .map(|sc| sc.principal_device.clone());
        if let Some(dev) = new_dev {
            backend.dispatch(Intent::Robotics(RoboticsIntent::SaveDevice(dev)));
        }
        if let Some(sc) = new_scene {
            backend.dispatch(Intent::Robotics(RoboticsIntent::SaveScene(sc)));
        }
        backend.dispatch(Intent::Robotics(RoboticsIntent::SaveTask(task)));
        self.selections.insert(Kind::Task, task_ref.clone());
        self.selections.insert(Kind::Scene, task_scene);
        if let Some(dev_ref) = task_device {
            self.selections.insert(Kind::Device, dev_ref);
        }
        self.task_ui.set_cloud_status(
            if self.en {
                format!("Materialized scene & saved claimed task {}", task_ref.key())
            } else {
                format!("已物化标准场景并落盘云端任务 {}", task_ref.key())
            },
            1,
        );
        self.notice = self.task_ui.cloud_status_text.clone();
        self.notice_error = false;
        if p.enter_capture {
            self.switch(cx, s, Section::Capture);
        }
        self.root.redraw(cx);
        Ok(())
    }

    pub(super) fn flush_pending_task_intents(&mut self, backend: &mut dyn Backend) -> bool {
        if self.task_ui.pending_backend_intents.is_empty() {
            return false;
        }
        for intent in self.task_ui.pending_backend_intents.drain(..) {
            backend.dispatch(intent);
        }
        true
    }

    fn apply_cloud_job_result(
        &mut self,
        cx: &mut Cx,
        s: &RoboticsSnapshot,
        res: CloudJobResult,
    ) {
        match res {
            CloudJobResult::Startup(outcome) => {
                let ok = outcome.phase == CloudBootPhase::Ready;
                let user = outcome
                    .principal
                    .as_ref()
                    .map(|p| p.subject.clone())
                    .unwrap_or_default();
                let detail = outcome.detail.clone();
                self.cloud_session.apply_startup_outcome(outcome, true);
                self.sync_token_mirror();
                self.publish_cloud_bridge();
                self.task_ui.cloud_project_sig.clear();
                self.task_ui.upload_project_sig.clear();
                if ok {
                    let msg = if self.en {
                        format!("Connected as {user}")
                    } else {
                        format!("已就绪并登录账号：{user}")
                    };
                    self.task_ui.set_cloud_status(msg, 1);
                } else if !detail.is_empty() {
                    let msg = crate::cloud_settings::localize_startup_detail(&detail, self.en);
                    self.task_ui.set_cloud_status(msg, 2);
                }
            }
            CloudJobResult::Login { cloud_url, result } => match result {
                Ok((tok, me, projects, crud)) => {
                    let prev_key = (
                        dorobot_studio_core::cloud_bridge::canonical_http_origin(
                            &self.cloud_session.active_cloud_url,
                        ),
                        self.cloud_session.current_subject().map(str::to_owned),
                    );
                    let next_origin =
                        dorobot_studio_core::cloud_bridge::canonical_http_origin(&cloud_url);
                    let next_key = (next_origin.clone(), Some(me.subject.clone()));
                    if prev_key != next_key {
                        self.task_ui.cloud_tasks.clear();
                        self.task_ui.cloud_task_selected = 0;
                        self.task_ui.hub_cloud_sig.clear();
                        self.task_ui.cloud_hub_auto_fetch_rev = 0;
                        if matches!(
                            self.task_ui.inspected_hub_item,
                            Some(InspectedHubTask::Cloud(_))
                        ) {
                            self.task_ui.inspected_hub_item = None;
                        }
                    }
                    let is_local = self.runtime.is_local_cloud_url(&cloud_url);
                    self.cloud_session.active_cloud_url = cloud_url.clone();
                    self.cloud_session.active_token = tok.clone();
                    if next_origin.is_some() {
                        self.cloud_session.settings.saved_token = Some(tok);
                        self.cloud_session.settings.saved_token_origin = next_origin;
                    } else {
                        self.cloud_session.settings.saved_token = None;
                        self.cloud_session.settings.saved_token_origin = None;
                    }
                    self.cloud_session.settings.saved_username = me.subject.clone();
                    if !is_local && !self.cloud_session.settings.use_local_demo_server {
                        self.cloud_session.settings.cloud_url = cloud_url;
                    }
                    self.cloud_session.principal = Some(me.clone());
                    self.cloud_session.projects = projects;
                    self.cloud_session.projects_crud_supported = crud;
                    self.cloud_session.boot_phase = CloudBootPhase::Ready;
                    self.cloud_session.status_tone = 1;
                    self.cloud_session.status_text = if self.en {
                        format!("Signed in as {}", me.subject)
                    } else {
                        format!("登录成功：{}", me.subject)
                    };
                    if self.cloud_session.persist_enabled {
                        let _ = CloudSettingsStore::save_default(&self.cloud_session.settings);
                    }
                    self.sync_token_mirror();
                    self.publish_cloud_bridge();
                    self.task_ui.cloud_project_sig.clear();
                    self.task_ui.upload_project_sig.clear();
                    self.task_ui.cloud_tasks_sig.clear();
                    self.task_ui
                        .set_cloud_status(self.cloud_session.status_text.clone(), 1);
                    self.notice_error = false;
                }
                Err(e) => {
                    let msg = format_cloud_err(&e, self.en);
                    self.cloud_session.boot_phase = CloudBootPhase::AuthRequired;
                    self.cloud_session.status_text = msg.clone();
                    self.cloud_session.status_tone = 3;
                    self.task_ui.set_cloud_status(msg.clone(), 3);
                    self.notice = msg;
                    self.notice_error = true;
                }
            },
            CloudJobResult::Logout(_) => {
                self.notice_error = false;
            }
            CloudJobResult::TestConn(Ok(total)) => {
                let msg = if self.en {
                    format!("Connected ({total} tasks visible)")
                } else {
                    format!("连接成功（当前可见 {total} 条任务）")
                };
                self.cloud_session.status_text = msg.clone();
                self.cloud_session.status_tone = 1;
                self.task_ui.set_cloud_status(msg, 1);
                self.notice_error = false;
            }
            CloudJobResult::TestConn(Err(e)) => {
                let msg = format_cloud_err(&e, self.en);
                self.cloud_session.status_text = msg.clone();
                self.cloud_session.status_tone = 3;
                self.task_ui.set_cloud_status(msg.clone(), 3);
                self.notice = msg;
                self.notice_error = true;
            }
            CloudJobResult::ListProjects(Ok((projects, crud))) => {
                self.cloud_session.projects = projects;
                self.cloud_session.projects_crud_supported = crud;
                self.task_ui.cloud_project_sig.clear();
                self.task_ui.upload_project_sig.clear();
            }
            CloudJobResult::ListProjects(Err(e)) => {
                let msg = format_cloud_err(&e, self.en);
                self.task_ui.set_cloud_status(msg, 3);
            }
            CloudJobResult::ListTasks(Ok(items)) => {
                let n = items.len();
                self.task_ui.cloud_tasks = items;
                self.task_ui.cloud_tasks_sig.clear();
                self.task_ui.cloud_task_selected = 0;
                self.task_ui.cloud_hub_auto_fetch_rev = self.task_ui.last_bridge_revision;
                self.task_ui.set_cloud_status(
                    if self.en {
                        format!("Loaded {n} Cloud task(s)")
                    } else {
                        format!("已拉取 {n} 条云端任务")
                    },
                    1,
                );
                self.notice_error = false;
            }
            CloudJobResult::ListTasks(Err(e)) => {
                let msg = format_cloud_err(&e, self.en);
                self.task_ui.set_cloud_status(msg.clone(), 3);
                self.notice = msg;
                self.notice_error = true;
            }
            CloudJobResult::AutoSync { projects, tasks } => {
                if let Ok((projs, crud)) = projects {
                    self.cloud_session.projects = projs;
                    self.cloud_session.projects_crud_supported = crud;
                    self.task_ui.cloud_project_sig.clear();
                    self.task_ui.upload_project_sig.clear();
                }
                match tasks {
                    Ok(items) => {
                        let n = items.len();
                        self.task_ui.cloud_tasks = items;
                        self.task_ui.cloud_tasks_sig.clear();
                        self.task_ui.hub_cloud_sig.clear();
                        self.task_ui.cloud_task_selected = 0;
                        self.task_ui.set_cloud_status(
                            if self.en {
                                format!("Loaded {n} Cloud task(s)")
                            } else {
                                format!("已拉取 {n} 条云端任务")
                            },
                            1,
                        );
                        self.notice_error = false;
                    }
                    Err(e) => {
                        let msg = format_cloud_err(&e, self.en);
                        self.task_ui.set_cloud_status(msg, 3);
                    }
                }
            }
            CloudJobResult::PublishTask {
                base_task,
                scene,
                device,
                cloud_url,
                is_local_test,
                result,
            } => match result {
                Ok(ctask) => {
                    let now =
                        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                    let owner = ctask
                        .created_by
                        .clone()
                        .or_else(|| self.cloud_session.current_subject().map(String::from));
                    let src = TaskSource::CloudPublished {
                        cloud_url,
                        is_local_test_server: is_local_test,
                        cloud_task_id: ctask.task_id.clone(),
                        dataset_id: ctask.dataset_id.clone(),
                        project: ctask.project.clone(),
                        created_by: owner,
                        assignee: ctask.assignee.clone(),
                        cloud_status: ctask.status.clone(),
                        cloud_completed_episodes: ctask.completed_episodes,
                        published_at_utc: now,
                    };
                    let mut task = match base_task {
                        Some(t)
                            if t.scene == scene.meta.reference
                                && extract_task_spec(&t)
                                    .is_none_or(|sp| sp.source.kind() == TaskSourceKind::Local) =>
                        {
                            t
                        }
                        _ => {
                            let tid = format!("cloud-pub-{}", slugify_task_name(&ctask.task_id));
                            let ver = s
                                .resources
                                .tasks
                                .values()
                                .filter(|t| t.meta.reference.id == tid)
                                .map(|t| t.meta.reference.version)
                                .max()
                                .unwrap_or(0)
                                + 1;
                            TaskDefinition {
                                meta: ResourceMeta {
                                    reference: ResourceRef {
                                        id: tid,
                                        version: ver,
                                    },
                                    name: format!("{} ({})", ctask.task_id, ctask.project),
                                    description: ctask.initial_state_desc.clone(),
                                },
                                scene: scene.meta.reference.clone(),
                                contract: scene.contract.clone(),
                                configuration: serde_json::json!({}),
                                call_schema: serde_json::json!({"type":"object","properties":{},"additionalProperties":false}),
                                conditions: SuccessConditions::default(),
                            }
                        }
                    };
                    let is_real = scene.contract.robot_profile.contains("_real");
                    let mut spec = extract_task_spec(&task).unwrap_or_else(|| {
                        TaskLifecycleSpec::new(
                            scene.contract.robot_profile.clone(),
                            device.meta.reference.key(),
                            if is_real {
                                EnvironmentMode::Real
                            } else {
                                EnvironmentMode::Sim
                            },
                            ctask.target_episodes.max(1),
                            ctask.atomic_steps.clone(),
                        )
                    });
                    spec.project = ctask.project.clone();
                    spec.dataflow_template = ctask.dataflow_template.clone();
                    spec.abnormal_ratio = ctask.abnormal_ratio;
                    spec.initial_state_desc = ctask.initial_state_desc.clone();
                    spec.reset_countdown_sec = ctask.reset_countdown_sec;
                    spec.target_episodes = ctask.target_episodes.max(1);
                    spec.atomic_steps = ctask.atomic_steps.clone();
                    spec.scene_binding = Some(build_standard_scene_binding(&scene, &device));
                    // Security invariant: never store bearer token inside TaskSource or config.
                    spec.source = src;
                    if !task.configuration.is_object() {
                        task.configuration = serde_json::json!({});
                    }
                    if let Err(err) = embed_task_spec(&mut task.configuration, &spec) {
                        self.task_ui.set_cloud_status(err.clone(), 3);
                        self.notice = err;
                        self.notice_error = true;
                        return;
                    }
                    let task_ref = task.meta.reference.clone();
                    self.task_ui
                        .pending_backend_intents
                        .push(Intent::Robotics(RoboticsIntent::SaveTask(task)));
                    cx.widget_action(
                        self.root.widget_uid(),
                        style::RoboticsPageAction::DrainTaskIntents,
                    );
                    self.selections.insert(Kind::Task, task_ref.clone());
                    self.selections
                        .insert(Kind::Scene, scene.meta.reference.clone());
                    self.selections
                        .insert(Kind::Device, device.meta.reference.clone());
                    let msg = if self.en {
                        format!(
                            "Published {} → {} (project={}, local_test={is_local_test})",
                            task_ref.key(),
                            ctask.task_id,
                            ctask.project
                        )
                    } else {
                        format!(
                            "已上传至项目 {}：{} → {}（{}）",
                            ctask.project,
                            task_ref.key(),
                            ctask.task_id,
                            if is_local_test { "LOCAL TEST" } else { "Cloud" }
                        )
                    };
                    self.task_ui.upload_modal_open = false;
                    if let Some(slot) = self
                        .task_ui
                        .cloud_tasks
                        .iter_mut()
                        .find(|t| t.task_id == ctask.task_id)
                    {
                        *slot = ctask.clone();
                    } else {
                        self.task_ui.cloud_tasks.insert(0, ctask.clone());
                        self.task_ui.cloud_task_selected = 0;
                    }
                    self.task_ui.cloud_tasks_sig.clear();
                    self.task_ui.last_published_ctask = Some(ctask.task);
                    self.task_ui.set_cloud_status(msg.clone(), 1);
                    self.notice = msg;
                    self.notice_error = false;
                }
                Err(e) => {
                    let msg = format_cloud_err(&e, self.en);
                    self.task_ui.set_cloud_status(msg.clone(), 3);
                    self.notice = msg;
                    self.notice_error = true;
                }
            },
            CloudJobResult::ClaimTask {
                cloud_url,
                is_local_test,
                device_id,
                enter_capture,
                result,
            } => match result {
                Ok(ctask) => {
                    if let Some(slot) = self
                        .task_ui
                        .cloud_tasks
                        .iter_mut()
                        .find(|t| t.task_id == ctask.task_id)
                    {
                        *slot = ctask.clone();
                        self.task_ui.cloud_tasks_sig.clear();
                    }
                    match match_cloud_task_scene(&s.resources, &ctask.task) {
                        SceneMatchOutcome::Matched(_) => {
                        match materialize_scene_and_claimed_task(
                            &s.resources,
                            &ctask.task,
                            &cloud_url,
                            is_local_test,
                            &device_id,
                        ) {
                            Ok((_, _, mut task)) => {
                                if let Some(mut sp) = extract_task_spec(&task) {
                                    sp.source.set_created_by(ctask.created_by.clone());
                                    let _ = embed_task_spec(&mut task.configuration, &sp);
                                }
                                let task_ref = task.meta.reference.clone();
                                let task_scene = task.scene.clone();
                                let task_device = s
                                    .resources
                                    .scenes
                                    .get(&task_scene.key())
                                    .map(|sc| sc.principal_device.clone());
                                self.task_ui
                                    .pending_backend_intents
                                    .push(Intent::Robotics(RoboticsIntent::SaveTask(task)));
                                cx.widget_action(
                                    self.root.widget_uid(),
                                    style::RoboticsPageAction::DrainTaskIntents,
                                );
                                self.selections.insert(Kind::Task, task_ref.clone());
                                self.selections.insert(Kind::Scene, task_scene);
                                if let Some(dev_ref) = task_device {
                                    self.selections.insert(Kind::Device, dev_ref);
                                }
                                self.task_ui.pending_materialization = None;
                                let msg = if self.en {
                                    format!("Claimed {} → {}", ctask.task_id, task_ref.key())
                                } else {
                                    format!("已领取云端任务 {} → {}", ctask.task_id, task_ref.key())
                                };
                                self.task_ui.set_cloud_status(msg.clone(), 1);
                                self.notice = msg;
                                self.notice_error = false;
                                if enter_capture {
                                    self.switch(cx, s, Section::Capture);
                                }
                            }
                            Err(err) => {
                                self.task_ui.set_cloud_status(err.clone(), 3);
                                self.notice = err;
                                self.notice_error = true;
                            }
                        }
                    }
                    SceneMatchOutcome::NeedsMaterialization {
                        scene_id,
                        scene_version,
                        robot_type,
                        camera_names,
                        ..
                    } => {
                        let summary = if self.en {
                            format!(
                                "Missing local scene {scene_id}@{scene_version} (robot={robot_type}, cams={camera_names:?}). Confirm to materialize scene & save claimed task."
                            )
                        } else {
                            format!(
                                "本地缺少场景 {scene_id}@{scene_version}（本体={robot_type}，相机={camera_names:?}）。请确认后物化标准场景并落盘任务。"
                            )
                        };
                        self.task_ui.pending_materialization = Some(PendingMaterialization {
                            ctask: ctask.task,
                            created_by: ctask.created_by,
                            cloud_url,
                            is_local_test,
                            device_id,
                            enter_capture,
                            summary: summary.clone(),
                        });
                        self.task_ui.set_cloud_status(summary, 2);
                        self.notice_error = false;
                    }
                    SceneMatchOutcome::ContractConflict {
                        existing_scene_key,
                        reasons,
                    } => {
                        let msg = if self.en {
                            format!(
                                "Scene contract conflict on {existing_scene_key}: {}",
                                reasons.join("; ")
                            )
                        } else {
                            format!(
                                "门禁阻断：本地场景 {existing_scene_key} 契约冲突（{}）",
                                reasons.join("；")
                            )
                        };
                        self.task_ui.pending_materialization = None;
                        self.task_ui.set_cloud_status(msg.clone(), 3);
                        self.notice = msg;
                        self.notice_error = true;
                    }
                    SceneMatchOutcome::UnsupportedProfile(pid) => {
                        let msg = if self.en {
                            format!("Unsupported Cloud robot_type or empty cameras: {pid}")
                        } else {
                            format!("门禁阻断：不支持的云端本体或空相机列表：{pid}")
                        };
                        self.task_ui.pending_materialization = None;
                        self.task_ui.set_cloud_status(msg.clone(), 3);
                        self.notice = msg;
                        self.notice_error = true;
                    }
                }
                }
                Err(e) => {
                    let msg = format_cloud_err(&e, self.en);
                    self.task_ui.set_cloud_status(msg.clone(), 3);
                    self.notice = msg;
                    self.notice_error = true;
                }
            },
            CloudJobResult::UpdateStatus { status, result } => match result {
                Ok(updated) => {
                    if let Some(slot) = self
                        .task_ui
                        .cloud_tasks
                        .iter_mut()
                        .find(|t| t.task_id == updated.task_id)
                    {
                        *slot = updated.clone();
                    }
                    self.task_ui.cloud_tasks_sig.clear();
                    self.task_ui.cloud_edit_open = false;
                    let msg = if self.en {
                        format!(
                            "Updated {} → {}",
                            updated.task_id,
                            style::localize_cloud_status_label(&status, true)
                        )
                    } else if status == "UPDATED" {
                        format!(
                            "已保存云端任务 {} 的修改（{}）",
                            updated.task_id,
                            fmt_cloud_revision(updated.revision, false)
                        )
                    } else {
                        format!(
                            "已将 {} 状态更新为「{}」",
                            updated.task_id,
                            style::localize_cloud_status_label(&status, false)
                        )
                    };
                    self.task_ui.set_cloud_status(msg.clone(), 1);
                    self.notice = msg;
                    self.notice_error = false;
                }
                Err(e) => {
                    let msg = format_cloud_err(&e, self.en);
                    self.task_ui.set_cloud_status(msg.clone(), 3);
                    self.notice = msg;
                    self.notice_error = true;
                }
            },
            CloudJobResult::UnclaimTask { result } => match result {
                Ok(updated) => {
                    if let Some(slot) = self
                        .task_ui
                        .cloud_tasks
                        .iter_mut()
                        .find(|t| t.task_id == updated.task_id)
                    {
                        *slot = updated.clone();
                    }
                    self.task_ui.cloud_tasks_sig.clear();
                    let msg = if self.en {
                        format!("Released claim on {}", updated.task_id)
                    } else {
                        format!("已放弃领取任务 {}（已回到 PENDING）", updated.task_id)
                    };
                    self.task_ui.set_cloud_status(msg.clone(), 1);
                    self.notice = msg;
                    self.notice_error = false;
                }
                Err(e) => {
                    let msg = format_cloud_err(&e, self.en);
                    self.task_ui.set_cloud_status(msg.clone(), 3);
                    self.notice = msg;
                    self.notice_error = true;
                }
            },
            CloudJobResult::DeleteCloudTask { task_id, result } => match result {
                Ok(()) => {
                    self.task_ui.cloud_tasks.retain(|t| t.task_id != task_id);
                    self.task_ui.cloud_task_selected = self
                        .task_ui
                        .cloud_task_selected
                        .min(self.task_ui.cloud_tasks.len().saturating_sub(1));
                    self.task_ui.cloud_tasks_sig.clear();
                    self.task_ui.cloud_edit_open = false;
                    let msg = if self.en {
                        format!("Deleted Cloud task {task_id}")
                    } else {
                        format!("已删除云端任务 {task_id}")
                    };
                    self.task_ui.set_cloud_status(msg.clone(), 1);
                    self.notice = msg;
                    self.notice_error = false;
                }
                Err(e) => {
                    let msg = format_cloud_err(&e, self.en);
                    self.task_ui.set_cloud_status(msg.clone(), 3);
                    self.notice = msg;
                    self.notice_error = true;
                }
            },
            CloudJobResult::ProjectCreate(res) => match res {
                Ok(proj) => {
                    self.cloud_session
                        .projects
                        .retain(|p| p.project_id != proj.project_id);
                    self.cloud_session.projects.push(proj.clone());
                    self.task_ui.cloud_project = proj.project_id.clone();
                    self.task_ui.cloud_project_sig.clear();
                    self.task_ui.upload_project_sig.clear();
                    let msg = if self.en {
                        format!("Created project {}", proj.project_id)
                    } else {
                        format!("已新建云端项目 {}（{}）", proj.name, proj.project_id)
                    };
                    self.task_ui.set_cloud_status(msg.clone(), 1);
                    self.notice = msg;
                    self.notice_error = false;
                }
                Err(e) => {
                    let msg = format_cloud_err(&e, self.en);
                    self.task_ui.set_cloud_status(msg.clone(), 3);
                    self.notice = msg;
                    self.notice_error = true;
                }
            },
            CloudJobResult::ProjectUpdate(res) => match res {
                Ok(proj) => {
                    if let Some(slot) = self
                        .cloud_session
                        .projects
                        .iter_mut()
                        .find(|p| p.project_id == proj.project_id)
                    {
                        *slot = proj.clone();
                    }
                    self.task_ui.cloud_project_sig.clear();
                    self.task_ui.upload_project_sig.clear();
                    let msg = if self.en {
                        format!("Updated project {}", proj.project_id)
                    } else {
                        format!(
                            "已更新项目 {}{}",
                            proj.project_id,
                            if proj.archived { "（已归档）" } else { "" }
                        )
                    };
                    self.task_ui.set_cloud_status(msg.clone(), 1);
                    self.notice = msg;
                    self.notice_error = false;
                }
                Err(e) => {
                    let msg = format_cloud_err(&e, self.en);
                    self.task_ui.set_cloud_status(msg.clone(), 3);
                    self.notice = msg;
                    self.notice_error = true;
                }
            },
            CloudJobResult::ProjectDelete { project_id, result } => match result {
                Ok(()) => {
                    self.cloud_session
                        .projects
                        .retain(|p| p.project_id != project_id);
                    if self.task_ui.cloud_project == project_id {
                        self.task_ui.cloud_project.clear();
                    }
                    self.task_ui.cloud_project_sig.clear();
                    self.task_ui.upload_project_sig.clear();
                    let msg = if self.en {
                        format!("Deleted project {project_id}")
                    } else {
                        format!("已删除空云端项目 {project_id}")
                    };
                    self.task_ui.set_cloud_status(msg.clone(), 1);
                    self.notice = msg;
                    self.notice_error = false;
                }
                Err(e) => {
                    let msg = format_cloud_err(&e, self.en);
                    self.task_ui.set_cloud_status(msg.clone(), 3);
                    self.notice = msg;
                    self.notice_error = true;
                }
            },
        }
    }

    pub(super) fn poll_cloud_job(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) -> bool {
        let Some((_, job_gen, rx)) = self.task_ui.cloud_in_flight.as_ref() else {
            return false;
        };
        let job_gen = *job_gen;
        match rx.try_recv() {
            Ok(res) => {
                self.task_ui.cloud_in_flight = None;
                if job_gen != self.task_ui.cloud_session_gen {
                    return false;
                }
                self.apply_cloud_job_result(cx, s, res);
                self.root.redraw(cx);
                true
            }
            Err(TryRecvError::Disconnected) => {
                self.task_ui.cloud_in_flight = None;
                if job_gen != self.task_ui.cloud_session_gen {
                    return false;
                }
                self.task_ui
                    .set_cloud_status("[E_CLOUD_CANCELLED] Background task dropped", 3);
                self.root.redraw(cx);
                true
            }
            Err(TryRecvError::Empty) => {
                self.root.redraw(cx);
                false
            }
        }
    }

    pub(super) fn build_task_ui(&mut self, cx: &mut Cx, parent: &WidgetRef) {
        self.task_ui.clear_widgets();
        if self.section != Section::Task {
            return;
        }
        if self.task_ui.active_target_episodes == 0 {
            self.task_ui.active_target_episodes = 20;
        }

        let card = t_card(cx);
        let head_row = t_row(cx, 6.0);
        let title_lbl = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Body{width:Fit height:Fit max_lines:1 text:""}
            });
            WidgetRef::script_from_value(vm, v)
        });
        title_lbl.set_text(cx, self.tr("任务中心", "Task Center"));
        Self::append(cx, &head_row, "task_lc_title", title_lbl);
        let filler = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                Filler{}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &head_row, "task_lc_title_filler", filler);
        let local_demo_banner = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.StatusChip{
                    visible:false
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        local_demo_banner.set_visible(cx, false);
        Self::append(
            cx,
            &head_row,
            "task_lc_local_demo_banner",
            local_demo_banner.clone(),
        );
        self.task_ui.local_demo_banner = Some(local_demo_banner);
        Self::append(cx, &card, "task_lc_header_row", head_row);

        // Clean top-level split: Task List / Maintenance vs Create / Edit Task
        let view_row = t_wrap_row(cx, 4.0);
        let v_list = t_btn(cx, self.tr("任务列表", "Task List"), false);
        Self::append(cx, &view_row, "task_view_btn_list", v_list.clone());
        self.task_ui.btn_view_list = Some(v_list);
        let v_edit = t_btn(cx, self.tr("新建 / 编辑任务", "Create / Edit Task"), false);
        Self::append(cx, &view_row, "task_view_btn_editor", v_edit.clone());
        self.task_ui.btn_view_editor = Some(v_edit);
        Self::append(cx, &card, "task_view_switcher_row", view_row);

        let status_banner = t_banner(cx);
        Self::append(cx, &card, "task_lc_status_banner", status_banner.clone());
        self.task_ui.status_banner = Some(status_banner);

        let c_status = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.StatusBanner{width:Fill height:36 min_height:36 padding:Inset{left:8 right:8 top:4 bottom:4}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        c_status.set_visible(cx, true);
        Self::append(cx, &card, "task_lc_cloud_status_banner", c_status.clone());
        self.task_ui.cloud_status_banner = Some(c_status);

        // ---------------- View 1: Task List / Maintenance (2 tabs: Local | Cloud) ----------------
        let view_list = self.column(cx);
        let tab_row = t_wrap_row(cx, 4.0);
        let tab_local = t_btn(cx, self.tr("本地", "Local"), false);
        Self::append(cx, &tab_row, "task_tab_local", tab_local.clone());
        self.task_ui.btn_tab_local = Some(tab_local);
        let tab_cloud = t_btn(cx, self.tr("云端", "Cloud"), false);
        Self::append(cx, &tab_row, "task_tab_cloud", tab_cloud.clone());
        self.task_ui.btn_tab_cloud = Some(tab_cloud);
        Self::append(cx, &view_list, "task_list_tab_row", tab_row);

        // Local tab
        let local_box = self.column(cx);
        let f_row = t_row(cx, 4.0);
        let search = t_input(cx, self.tr("搜索任务 / 本体 / ID…", "Search task / profile / ID…"));
        Self::append(cx, &f_row, "task_lc_search", search.clone());
        self.task_ui.filter_search = Some(search);
        let st_pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:88 height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        st_pick.as_drop_down().set_labels(
            cx,
            vec![
                self.tr("活跃", "Active").into(),
                self.tr("全部", "All").into(),
                self.tr("草稿", "Draft").into(),
                self.tr("采集中", "Collecting").into(),
                self.tr("质检中", "Curating").into(),
                self.tr("已冻结", "Frozen").into(),
                self.tr("已归档", "Archived").into(),
            ],
        );
        Self::append(cx, &f_row, "task_lc_filter_state", st_pick.clone());
        self.task_ui.filter_state_pick = Some(st_pick);
        Self::append(cx, &local_box, "task_lc_filter_row", f_row.clone());
        self.task_ui.filter_row = Some(f_row);

        let f_row2 = t_wrap_row(cx, 4.0);
        let pv_pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:82 height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        pv_pick.as_drop_down().set_labels(
            cx,
            vec![self.tr("全部环境", "All Env").into(), "Sim".into(), "Real".into()],
        );
        Self::append(cx, &f_row2, "task_lc_filter_prov", pv_pick.clone());
        self.task_ui.filter_prov_pick = Some(pv_pick);
        let src_pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:96 height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        src_pick.as_drop_down().set_labels(
            cx,
            vec![
                self.tr("全部来源", "All Src").into(),
                self.tr("本地", "Local").into(),
                self.tr("已发布", "Published").into(),
                self.tr("云端已领", "Claimed").into(),
            ],
        );
        Self::append(cx, &f_row2, "task_lc_filter_source", src_pick.clone());
        self.task_ui.filter_source_pick = Some(src_pick);
        Self::append(cx, &local_box, "task_lc_filter_row2", f_row2.clone());
        self.task_ui.filter_row2 = Some(f_row2);

        let list_sum = Self::label(cx, &local_box, "task_lc_list_summary", "", true);
        self.task_ui.list_summary_lbl = Some(list_sum);
        let grouped = Self::label(cx, &local_box, "task_local_grouped_lbl", "", true);
        self.task_ui.local_grouped_lbl = Some(grouped);
        Self::append(cx, &view_list, "task_local_list_box", local_box.clone());
        self.task_ui.local_list_box = Some(local_box);

        // Cloud tab
        let cloud_box = self.column(cx);
        let proj_row = t_row(cx, 6.0);
        Self::label(cx, &proj_row, "task_cloud_proj_lbl", self.tr("项目", "Project"), true);
        let proj_pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:Fill height:28}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &proj_row, "task_cloud_project_pick", proj_pick.clone());
        self.task_ui.cloud_project_pick = Some(proj_pick);
        Self::append(cx, &cloud_box, "task_cloud_proj_row", proj_row);

        let subform_host = self.root.widget(cx, ids!(cloud_subform_host));
        if let Some(mut v) = subform_host.borrow_mut::<View>() {
            v.children.clear();
        }
        // G14: Cloud Project CRUD panel (mounted in `cloud_subform_modal` to prevent R-02 overflow)
        let proj_box = t_card(cx);
        proj_box.set_visible(cx, self.task_ui.proj_panel_open);
        let pid_in = t_input(cx, self.tr("项目 ID（如 g1-lab）", "Project ID"));
        let pname_in = t_input(cx, self.tr("项目名称", "Project name"));
        let pdesc_in = t_input(cx, self.tr("项目描述（可选）", "Description (optional)"));
        Self::append(cx, &proj_box, "task_proj_id_input", pid_in.clone());
        Self::append(cx, &proj_box, "task_proj_name_input", pname_in.clone());
        Self::append(cx, &proj_box, "task_proj_desc_input", pdesc_in.clone());
        self.task_ui.proj_id_input = Some(pid_in);
        self.task_ui.proj_name_input = Some(pname_in);
        self.task_ui.proj_desc_input = Some(pdesc_in);
        let proj_acts = t_wrap_row(cx, 4.0);
        let p_create = t_btn(cx, self.tr("新建项目", "Create"), true);
        let p_upd = t_btn(cx, self.tr("保存修改", "Update"), false);
        let p_arch = t_btn(cx, self.tr("归档/恢复", "Archive"), false);
        let p_del = t_danger_btn(cx, self.tr("删除空项目", "Delete"));
        Self::append(cx, &proj_acts, "task_btn_proj_create", p_create.clone());
        Self::append(cx, &proj_acts, "task_btn_proj_update", p_upd.clone());
        Self::append(cx, &proj_acts, "task_btn_proj_archive", p_arch.clone());
        Self::append(cx, &proj_acts, "task_btn_proj_delete", p_del.clone());
        self.task_ui.btn_proj_create = Some(p_create);
        self.task_ui.btn_proj_update = Some(p_upd);
        self.task_ui.btn_proj_archive = Some(p_arch);
        self.task_ui.btn_proj_delete = Some(p_del);
        Self::append(cx, &proj_box, "task_proj_acts", proj_acts);
        Self::append(cx, &subform_host, "task_proj_panel_box", proj_box.clone());
        self.task_ui.proj_panel_box = Some(proj_box);

        let cloud_acts = t_wrap_row(cx, 4.0);
        let ref_btn = t_btn(cx, self.tr("刷新列表", "Refresh"), false);
        Self::append(cx, &cloud_acts, "task_btn_refresh_cloud", ref_btn.clone());
        self.task_ui.btn_refresh_cloud = Some(ref_btn);
        let open_up = t_btn(cx, self.tr("上传本地任务", "Upload Local Task"), false);
        Self::append(cx, &cloud_acts, "task_btn_upload_local_modal", open_up.clone());
        self.task_ui.btn_open_upload_modal = Some(open_up);
        let proj_mgr_btn = t_btn(cx, self.tr("管理项目", "Projects"), false);
        Self::append(cx, &cloud_acts, "task_btn_toggle_proj_panel", proj_mgr_btn.clone());
        self.task_ui.btn_toggle_proj_panel = Some(proj_mgr_btn);
        Self::append(cx, &cloud_box, "task_cloud_top_acts", cloud_acts);

        // Keep legacy DropDown hidden for backward test/API compatibility while rendering visual card list (G16).
        let ct_pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:Fill height:26 visible:false}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &cloud_box, "task_lc_cloud_task_pick", ct_pick.clone());
        self.task_ui.cloud_task_pick = Some(ct_pick);

        // R-02: Avoid nested ScrollYView wheel-hijack; parent panel scrolls naturally.
        let cards_wrap = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Down spacing:4 padding:Inset{left:2 right:2 top:2 bottom:2}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &cloud_box, "task_cloud_cards_inner", cards_wrap.clone());
        self.task_ui.cloud_task_cards_box = Some(cards_wrap);

        let ct_detail = Self::label(cx, &cloud_box, "task_lc_cloud_task_detail_lbl", "", true);
        self.task_ui.cloud_task_detail_lbl = Some(ct_detail);

        // Group 1: collaboration flow
        let row_collab = t_wrap_row(cx, 4.0);
        let clm_btn = t_btn(cx, self.tr("领取任务", "Claim"), true);
        Self::append(cx, &row_collab, "task_btn_claim_selected", clm_btn.clone());
        self.task_ui.btn_claim_selected = Some(clm_btn);
        let unclm_btn = t_btn(cx, self.tr("放弃领取", "Unclaim"), false);
        Self::append(cx, &row_collab, "task_btn_unclaim_selected", unclm_btn.clone());
        self.task_ui.btn_unclaim_selected = Some(unclm_btn);
        let done_btn = t_btn(cx, self.tr("标记完成", "Complete"), false);
        Self::append(cx, &row_collab, "task_btn_mark_completed", done_btn.clone());
        self.task_ui.btn_mark_completed = Some(done_btn);
        Self::append(cx, &cloud_box, "task_cloud_acts_collab", row_collab);

        // Group 2: metadata & listing
        let row_meta = t_wrap_row(cx, 4.0);
        let edit_btn = t_btn(cx, self.tr("编辑元数据", "Edit"), false);
        Self::append(cx, &row_meta, "task_btn_edit_cloud_task", edit_btn.clone());
        self.task_ui.btn_edit_cloud_task = Some(edit_btn);
        let relist_btn = t_btn(cx, self.tr("重新上架", "Relist"), false);
        Self::append(cx, &row_meta, "task_btn_relist_task", relist_btn.clone());
        self.task_ui.btn_relist_task = Some(relist_btn);
        let down_btn = t_btn(cx, self.tr("下架", "Take Down"), false);
        Self::append(cx, &row_meta, "task_btn_takedown", down_btn.clone());
        self.task_ui.btn_takedown = Some(down_btn);
        Self::append(cx, &cloud_box, "task_cloud_acts_meta", row_meta);

        // Group 3: destructive action
        let row_danger = t_wrap_row(cx, 4.0);
        let del_btn = t_danger_btn(cx, self.tr("删除任务", "Delete"));
        Self::append(cx, &row_danger, "task_btn_delete_cloud_task", del_btn.clone());
        self.task_ui.btn_delete_cloud_task = Some(del_btn);
        Self::append(cx, &cloud_box, "task_cloud_acts_danger", row_danger);

        // G16: cloud task metadata editor (mounted in `cloud_subform_modal`)
        let edit_box = t_card(cx);
        edit_box.set_visible(cx, self.task_ui.cloud_edit_open);
        let es_in = t_input(cx, self.tr("场景 ID@版本", "Scene id@ver"));
        let eep_in = t_input(cx, self.tr("目标回合数", "Target episodes"));
        let edesc_in = t_input(cx, self.tr("初始状态说明", "Initial state description"));
        Self::append(cx, &edit_box, "task_cloud_edit_scene", es_in.clone());
        Self::append(cx, &edit_box, "task_cloud_edit_ep", eep_in.clone());
        Self::append(cx, &edit_box, "task_cloud_edit_desc", edesc_in.clone());
        self.task_ui.cloud_edit_scene_input = Some(es_in);
        self.task_ui.cloud_edit_ep_input = Some(eep_in);
        self.task_ui.cloud_edit_desc_input = Some(edesc_in);
        let erow = t_row(cx, 4.0);
        let esave = t_btn(cx, self.tr("保存修改", "Save"), true);
        let ecancel = t_btn(cx, self.tr("取消", "Cancel"), false);
        Self::append(cx, &erow, "task_cloud_edit_save", esave.clone());
        Self::append(cx, &erow, "task_cloud_edit_cancel", ecancel.clone());
        self.task_ui.btn_cloud_edit_save = Some(esave);
        self.task_ui.btn_cloud_edit_cancel = Some(ecancel);
        Self::append(cx, &edit_box, "task_cloud_edit_row", erow);
        Self::append(cx, &subform_host, "task_cloud_edit_box", edit_box.clone());
        self.task_ui.cloud_edit_box = Some(edit_box);

        let mat_banner = t_banner(cx);
        mat_banner.set_visible(cx, self.task_ui.pending_materialization.is_some());
        Self::append(cx, &cloud_box, "task_lc_materialize_banner", mat_banner.clone());
        self.task_ui.materialize_banner = Some(mat_banner);

        let mat_btn = t_btn(
            cx,
            self.tr("确认物化标准场景并落盘任务", "Confirm Materialize & Save Task"),
            true,
        );
        mat_btn.set_visible(cx, self.task_ui.pending_materialization.is_some());
        Self::append(cx, &cloud_box, "task_lc_btn_confirm_materialize", mat_btn.clone());
        self.task_ui.btn_confirm_materialize = Some(mat_btn);

        // Project-scoped upload local task box (mounted in `cloud_subform_modal`)
        let up_box = t_card(cx);
        Self::label(
            cx,
            &up_box,
            "task_upload_modal_title",
            self.tr("选择本地任务并上传至云端项目", "Upload Local Task to Cloud Project"),
            false,
        );
        let up_task_pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:Fill height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &up_box, "task_upload_task_pick", up_task_pick.clone());
        self.task_ui.upload_task_pick = Some(up_task_pick);
        let up_proj_pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:Fill height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &up_box, "task_upload_project_pick", up_proj_pick.clone());
        self.task_ui.upload_project_pick = Some(up_proj_pick);
        let up_btns = t_wrap_row(cx, 4.0);
        let up_ok = t_btn(cx, self.tr("确认上传", "Confirm Upload"), true);
        Self::append(cx, &up_btns, "task_upload_confirm_btn", up_ok.clone());
        self.task_ui.btn_upload_confirm = Some(up_ok);
        let up_cancel = t_btn(cx, self.tr("取消", "Cancel"), false);
        Self::append(cx, &up_btns, "task_upload_cancel_btn", up_cancel.clone());
        self.task_ui.btn_upload_cancel = Some(up_cancel);
        Self::append(cx, &up_box, "task_upload_btn_row", up_btns);
        up_box.set_visible(cx, self.task_ui.upload_modal_open);
        Self::append(cx, &subform_host, "task_upload_modal_box", up_box.clone());
        self.task_ui.upload_modal_box = Some(up_box);
        if !subform_host.is_empty() {
            cx.widget_tree_mark_dirty(subform_host.widget_uid());
        }

        Self::append(cx, &view_list, "task_cloud_list_box", cloud_box.clone());
        self.task_ui.cloud_list_box = Some(cloud_box);
        Self::append(cx, &card, "task_view_list", view_list.clone());
        self.task_ui.view_list_box = Some(view_list);

        // ---------------- View 2: Clean Create / Edit Task Form ----------------
        let view_editor = self.column(cx);
        let contract_lbl = Self::label(cx, &view_editor, "task_lc_contract_lbl", "", true);
        contract_lbl.set_visible(cx, false);
        self.task_ui.contract_lbl = Some(contract_lbl);

        let cap_banner = t_banner(cx);
        cap_banner.set_visible(cx, false);
        Self::append(cx, &view_editor, "task_lc_cap_banner", cap_banner.clone());
        self.task_ui.capability_banner = Some(cap_banner);

        let wiz_row = t_row(cx, 6.0);
        let _ep_lbl =
            Self::label(cx, &wiz_row, "task_lc_ep_lbl", self.tr("目标条数", "Target ep"), true);
        let ep_inp = t_input(cx, "20");
        ep_inp.set_text(cx, &self.task_ui.active_target_episodes.to_string());
        Self::append(cx, &wiz_row, "task_lc_target_ep", ep_inp.clone());
        self.task_ui.target_ep_input = Some(ep_inp);
        let prov_pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:96 height:26}
            });
            WidgetRef::script_from_value(vm, v)
        });
        prov_pick.as_drop_down().set_labels(
            cx,
            vec![
                self.tr("仿真 Sim", "Sim").into(),
                self.tr("真机 Real", "Real").into(),
            ],
        );
        prov_pick.as_drop_down().set_selected_item(
            cx,
            if self.task_ui.active_provenance == EnvironmentMode::Real {
                1
            } else {
                0
            },
        );
        Self::append(cx, &wiz_row, "task_lc_prov_pick", prov_pick.clone());
        self.task_ui.prov_pick = Some(prov_pick);
        let manage_scenes = t_btn(cx, self.tr("+ 管理场景", "+ Manage Scenes"), false);
        Self::append(cx, &wiz_row, "task_lc_manage_scenes", manage_scenes.clone());
        self.task_ui.btn_manage_scenes = Some(manage_scenes);
        Self::append(cx, &view_editor, "task_lc_wiz_row", wiz_row);

        let init_inp = t_input(
            cx,
            self.tr(
                "自然语言任务描述 / 初态说明（可选）",
                "Task instruction / initial state (optional)",
            ),
        );
        Self::append(cx, &view_editor, "task_lc_init_desc", init_inp.clone());
        self.task_ui.init_desc_input = Some(init_inp);

        let stage_toggle = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Disclosure{width:Fill}
            });
            WidgetRef::script_from_value(vm, v)
        });
        stage_toggle.set_text(
            cx,
            if self.task_ui.stage_tags_open {
                self.tr(
                    "▾ 阶段打标（可选 · 左手柄 Y 键分段打标）",
                    "▾ Stage Tags (Optional · Left Y marks stage)",
                )
            } else {
                self.tr(
                    "▸ 阶段打标（可选 · 左手柄 Y 键分段打标）",
                    "▸ Stage Tags (Optional · Left Y marks stage)",
                )
            },
        );
        Self::append(cx, &view_editor, "task_lc_stage_tags_toggle", stage_toggle.clone());
        self.task_ui.stage_tags_toggle = Some(stage_toggle);

        let stage_body = self.column(cx);
        stage_body.set_visible(cx, self.task_ui.stage_tags_open);
        Self::label(
            cx,
            &stage_body,
            "task_lc_stage_tags_hint",
            self.tr(
                "LeRobot v3 不强制子阶段打标；可留空自由采集，或按需添加/套用可选样例。",
                "LeRobot v3 does not require sub-stages; leave empty or add optional tags.",
            ),
            true,
        );
        let custom_row = t_row(cx, 4.0);
        let step_inp = t_input(cx, self.tr("自定义阶段名（如 grasp）", "Custom stage label"));
        Self::append(cx, &custom_row, "task_lc_custom_step_input", step_inp.clone());
        self.task_ui.custom_step_input = Some(step_inp);
        let add_btn = t_btn(cx, self.tr("+ 添加步骤", "+ Add"), false);
        Self::append(cx, &custom_row, "task_lc_add_step", add_btn.clone());
        self.task_ui.btn_add_step = Some(add_btn);
        let clear_btn = t_btn(cx, self.tr("清空", "Clear"), false);
        Self::append(cx, &custom_row, "task_lc_clear_steps", clear_btn.clone());
        self.task_ui.btn_clear_steps = Some(clear_btn);
        Self::append(cx, &stage_body, "task_lc_custom_step_row", custom_row);

        let tpl_row = t_wrap_row(cx, 4.0);
        for (idx, (zh, en, _)) in preset_atomic_step_templates().into_iter().enumerate() {
            let b = t_btn(cx, self.tr(zh, en), false);
            Self::append(cx, &tpl_row, &format!("task_lc_tpl_{idx}"), b.clone());
            self.task_ui.template_btns.push((b, idx));
        }
        Self::append(cx, &stage_body, "task_lc_tpl_row", tpl_row);
        Self::append(cx, &view_editor, "task_lc_stage_tags_body", stage_body.clone());
        self.task_ui.stage_tags_body = Some(stage_body);

        let steps_lbl = Self::label(cx, &view_editor, "task_lc_steps_preview", "", true);
        self.task_ui.steps_preview_lbl = Some(steps_lbl);

        let act_row = t_wrap_row(cx, 4.0);
        let go_cap = t_btn(cx, self.tr("▶ 进入采集", "▶ Capture"), true);
        Self::append(cx, &act_row, "task_lc_enter_capture", go_cap.clone());
        self.task_ui.btn_enter_capture = Some(go_cap);
        let fork = t_btn(cx, self.tr("派生新版本 v(N+1)", "Fork v(N+1)"), false);
        Self::append(cx, &act_row, "task_lc_fork_ver", fork.clone());
        self.task_ui.btn_fork_version = Some(fork);
        let arch = t_btn(cx, self.tr("归档/恢复", "Archive/Restore"), false);
        Self::append(cx, &act_row, "task_lc_toggle_archive", arch.clone());
        self.task_ui.btn_toggle_archive = Some(arch);
        let del_local = t_btn(cx, self.tr("删除任务", "Delete Task"), false);
        Self::append(cx, &act_row, "task_lc_delete_local", del_local.clone());
        self.task_ui.btn_delete_local_task = Some(del_local);
        Self::append(cx, &view_editor, "task_lc_act_row", act_row);

        Self::append(cx, &card, "task_view_editor", view_editor.clone());
        self.task_ui.view_editor_box = Some(view_editor);

        self.apply_task_view_visibility(cx);
        Self::append(cx, parent, "task_lc_card", card);
        self.build_task_hub_master_detail(cx);
    }

    fn build_task_hub_master_detail(&mut self, cx: &mut Cx) {
        if self.lab != Lab::Training || self.section != Section::Task {
            return;
        }
        let master_body = self.root.widget(cx, ids!(robotics_master_list_body));
        if master_body.is_empty() {
            return;
        }
        let hub = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Down spacing:10}
            });
            WidgetRef::script_from_value(vm, v)
        });

        // ---- Mode A: Full-width Task List (Local + Cloud tabs) ----
        let list_outer = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Right align:Align{x:0.5 y:0.0}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let list_view = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill{max:1280.0} height:Fill flow:Down spacing:12 padding:Inset{left:16 right:16 top:8 bottom:8}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let hdr = t_wrap_row(cx, 8.0);
        let h_lbl = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.web.PageTitle{text:""}
            });
            WidgetRef::script_from_value(vm, v)
        });
        h_lbl.set_text(cx, self.tr("任务与训练中心", "Task & Training Hub"));
        Self::append(cx, &hdr, "task_hub_title", h_lbl);
        let tab_rail = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.web.SegmentedRail{}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let b_loc = t_btn(cx, self.tr("本地任务", "Local Tasks"), false);
        let b_cld = t_btn(cx, self.tr("云端协同任务", "Cloud Tasks"), false);
        Self::append(cx, &tab_rail, "task_hub_tab_local", b_loc.clone());
        Self::append(cx, &tab_rail, "task_hub_tab_cloud", b_cld.clone());
        Self::append(cx, &hdr, "task_hub_tab_rail", tab_rail);
        let b_new = t_btn(cx, self.tr("+ 新建任务", "+ New Task"), true);
        let b_dslib = t_btn(cx, self.tr("全局数据集", "All Datasets"), false);
        let b_mlib = t_btn(cx, self.tr("全局模型库", "All Models"), false);
        Self::append(cx, &hdr, "task_hub_btn_new", b_new.clone());
        Self::append(cx, &hdr, "task_hub_btn_dslib", b_dslib.clone());
        Self::append(cx, &hdr, "task_hub_btn_mlib", b_mlib.clone());
        self.task_ui.hub_btn_tab_local = Some(b_loc);
        self.task_ui.hub_btn_tab_cloud = Some(b_cld);
        self.task_ui.hub_btn_new_task = Some(b_new);
        self.task_ui.hub_btn_open_data_lib = Some(b_dslib);
        self.task_ui.hub_btn_open_model_lib = Some(b_mlib);
        Self::append(cx, &list_view, "task_hub_hdr_row", hdr);

        let cld_bar = t_wrap_row(cx, 6.0);
        let b_cld_ref = t_btn(cx, self.tr("刷新列表", "Refresh"), false);
        let b_cld_proj = t_btn(cx, self.tr("管理项目", "Manage Projects"), false);
        let b_cld_pub = t_btn(cx, self.tr("上传本地任务", "Publish Local Task"), true);
        Self::append(cx, &cld_bar, "task_hub_cld_refresh", b_cld_ref.clone());
        Self::append(cx, &cld_bar, "task_hub_cld_proj", b_cld_proj.clone());
        Self::append(cx, &cld_bar, "task_hub_cld_publish", b_cld_pub.clone());
        cld_bar.set_visible(cx, self.task_ui.list_tab == TaskListTab::Cloud);
        Self::append(cx, &list_view, "task_hub_cloud_toolbar", cld_bar.clone());
        self.task_ui.hub_cloud_toolbar = Some(cld_bar);
        self.task_ui.hub_btn_refresh_cloud = Some(b_cld_ref);
        self.task_ui.hub_btn_cloud_proj_modal = Some(b_cld_proj);
        self.task_ui.hub_btn_cloud_publish_modal = Some(b_cld_pub);

        let split = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Right spacing:12}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let left_lists = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Down spacing:8}
            });
            WidgetRef::script_from_value(vm, v)
        });

        let loc_scroll = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                ScrollYView{width:Fill height:Fill flow:Down
                    task_hub_local_cards:=View{width:Fill height:Fit flow:Down spacing:8 padding:Inset{right:10}}
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        let loc_inner = loc_scroll.widget(cx, ids!(task_hub_local_cards));
        self.task_ui.hub_local_cards_box = Some(loc_inner);
        Self::append(cx, &left_lists, "task_hub_local_scroll", loc_scroll);

        let cld_scroll = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                ScrollYView{width:Fill height:Fill flow:Down visible:false
                    task_hub_cloud_cards:=View{width:Fill height:Fit flow:Down spacing:8 padding:Inset{right:10}}
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        let cld_inner = cld_scroll.widget(cx, ids!(task_hub_cloud_cards));
        self.task_ui.hub_cloud_cards_box = Some(cld_inner);
        Self::append(cx, &left_lists, "task_hub_cloud_scroll", cld_scroll);

        Self::append(cx, &split, "task_hub_left_lists", left_lists);
        let insp = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.InspectorDrawer{width:400 visible:false}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &split, "task_hub_inspector", insp.clone());
        self.task_ui.hub_inspector = Some(insp);
        Self::append(cx, &list_view, "task_hub_split", split);

        Self::append(cx, &list_outer, "task_hub_list_frame", list_view);
        Self::append(cx, &hub, "task_hub_list_view", list_outer.clone());
        self.task_ui.hub_list_view = Some(list_outer);

        // ---- Mode B: Task Workspace (Summary + Bound Data List | Bound Model List) ----
        let ws_outer = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Right align:Align{x:0.5 y:0.0} visible:false}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let ws_view = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill{max:1280.0} height:Fill flow:Down spacing:12 padding:Inset{left:16 right:16 top:8 bottom:8}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let ws_bar = t_wrap_row(cx, 6.0);
        let b_back = t_btn(cx, self.tr("← 返回任务列表", "← Back to Tasks"), false);
        let ws_title = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Title{width:Fit text:""}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let b_cap = t_btn(cx, self.tr("进入数据采集", "Capture Data"), true);
        let b_trn = t_btn(cx, self.tr("发起策略训练", "Train Policy"), false);
        let b_rl = t_btn(cx, self.tr("强化学习 (RL)", "RL Training"), false);
        let b_ed = t_btn(cx, self.tr("编辑任务配置", "Edit Task"), false);
        let b_sc = t_btn(cx, self.tr("查看场景", "Open Scene"), false);
        Self::append(cx, &ws_bar, "task_ws_btn_back", b_back.clone());
        Self::append(cx, &ws_bar, "task_ws_title", ws_title.clone());
        Self::append(cx, &ws_bar, "task_ws_btn_capture", b_cap.clone());
        Self::append(cx, &ws_bar, "task_ws_btn_train", b_trn.clone());
        Self::append(cx, &ws_bar, "task_ws_btn_rl", b_rl.clone());
        Self::append(cx, &ws_bar, "task_ws_btn_edit", b_ed.clone());
        Self::append(cx, &ws_bar, "task_ws_btn_scene", b_sc.clone());
        self.task_ui.hub_ws_btn_back = Some(b_back);
        self.task_ui.hub_ws_title_lbl = Some(ws_title);
        self.task_ui.hub_ws_btn_capture = Some(b_cap);
        self.task_ui.hub_ws_btn_train = Some(b_trn);
        self.task_ui.hub_ws_btn_rl = Some(b_rl);
        self.task_ui.hub_ws_btn_edit = Some(b_ed);
        self.task_ui.hub_ws_btn_scene = Some(b_sc);
        Self::append(cx, &ws_view, "task_ws_bar", ws_bar);

        let meta_card = t_card(cx);
        let meta_lbl = Self::label(cx, &meta_card, "task_ws_meta", "", true);
        self.task_ui.hub_ws_meta_lbl = Some(meta_lbl);
        Self::append(cx, &ws_view, "task_ws_meta_card", meta_card);

        let cols = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Right spacing:10}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let data_card = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Card{width:Fill height:Fill flow:Down padding:10 spacing:6}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::label(cx, &data_card, "task_ws_data_hdr", self.tr("关联数据列表", "Bound Datasets"), false);
        let data_scroll = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                ScrollYView{width:Fill height:Fill flow:Down
                    task_ws_data_cards:=View{width:Fill height:Fit flow:Down spacing:6 padding:Inset{right:8}}
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        self.task_ui.hub_ws_data_box = Some(data_scroll.widget(cx, ids!(task_ws_data_cards)));
        Self::append(cx, &data_card, "task_ws_data_scroll", data_scroll);

        let model_card = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Card{width:Fill height:Fill flow:Down padding:10 spacing:6}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::label(cx, &model_card, "task_ws_model_hdr", self.tr("关联模型列表", "Bound Models"), false);
        let model_scroll = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                ScrollYView{width:Fill height:Fill flow:Down
                    task_ws_model_cards:=View{width:Fill height:Fit flow:Down spacing:6 padding:Inset{right:8}}
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        self.task_ui.hub_ws_model_box = Some(model_scroll.widget(cx, ids!(task_ws_model_cards)));
        Self::append(cx, &model_card, "task_ws_model_scroll", model_scroll);

        Self::append(cx, &cols, "task_ws_data_card", data_card);
        Self::append(cx, &cols, "task_ws_model_card", model_card);
        Self::append(cx, &ws_view, "task_ws_cols", cols);

        Self::append(cx, &ws_outer, "task_hub_ws_frame", ws_view);
        Self::append(cx, &hub, "task_hub_ws_view", ws_outer.clone());
        self.task_ui.hub_ws_view = Some(ws_outer);

        Self::append(cx, &master_body, "task_hub_root", hub.clone());
        self.task_ui.hub_root = Some(hub);
    }

    fn sync_task_hub_master_detail(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.lab != Lab::Training || self.section != Section::Task {
            return;
        }
        self.apply_master_list_visibility(cx);
        let light = style::theme_key(cx, &self.root).0;
        let is_list_mode = matches!(self.task_ui.hub_mode, TaskHubMode::TaskList);
        let is_ws_mode = matches!(self.task_ui.hub_mode, TaskHubMode::TaskWorkspace(_));
        if let Some(lv) = &self.task_ui.hub_list_view {
            lv.set_visible(cx, is_list_mode);
        }
        if let Some(wv) = &self.task_ui.hub_ws_view {
            wv.set_visible(cx, is_ws_mode);
        }
        let is_local = self.task_ui.list_tab == TaskListTab::Local;
        if let Some(b) = &self.task_ui.hub_btn_tab_local {
            style::set_toggle_active(cx, b, is_local);
        }
        if let Some(b) = &self.task_ui.hub_btn_tab_cloud {
            style::set_toggle_active(cx, b, !is_local);
        }
        if let Some(tb) = &self.task_ui.hub_cloud_toolbar {
            tb.set_visible(cx, !is_local);
        }
        let loc_s = self.root.widget(cx, ids!(task_hub_local_scroll));
        if !loc_s.is_empty() {
            loc_s.set_visible(cx, is_local);
        }
        let cld_s = self.root.widget(cx, ids!(task_hub_cloud_scroll));
        if !cld_s.is_empty() {
            cld_s.set_visible(cx, !is_local);
        }

        if is_list_mode {
            if is_local {
                let insp_key = match &self.task_ui.inspected_hub_item {
                    Some(InspectedHubTask::Local(r)) => Some(r.key()),
                    _ => None,
                };
                let sig = format!(
                    "{}|{}|{insp_key:?}|{:?}|{:?}|{:?}",
                    self.en,
                    light,
                    s.resources.tasks.keys().collect::<Vec<_>>(),
                    s.resources.datasets.keys().collect::<Vec<_>>(),
                    s.resources.models.keys().collect::<Vec<_>>(),
                );
                if sig != self.task_ui.hub_local_sig {
                    self.task_ui.hub_local_sig = sig;
                    self.task_ui.hub_local_inspect_btns.clear();
                    self.task_ui.hub_local_open_btns.clear();
                    self.task_ui.hub_local_edit_btns.clear();
                    self.task_ui.hub_local_cap_btns.clear();
                    if let Some(box_w) = self.task_ui.hub_local_cards_box.clone() {
                        style::clear_web_children(cx, &box_w);
                        if s.resources.tasks.is_empty() {
                            Self::label(
                                cx,
                                &box_w,
                                "task_hub_local_empty",
                                self.tr("暂无任务，点击右上角「+ 新建任务」创建。", "No tasks yet. Click + New Task above."),
                                true,
                            );
                        } else {
                            let mut local_cards: Vec<WidgetRef> = Vec::new();
                            for (i, t) in s.resources.tasks.values().enumerate() {
                                let sc = s.resources.scenes.get(&t.scene.key());
                                let sim_lbl = sc.map(|x| x.simulator.label()).unwrap_or("MuJoCo");
                                let ds_cnt = s.resources.datasets.values().filter(|d| d.task == t.meta.reference).count();
                                let md_cnt = s.resources.models.values().filter(|m| {
                                    m.provenance.get("task_id").and_then(Value::as_str) == Some(&t.meta.reference.id)
                                        || m.contract.robot_profile == t.contract.robot_profile
                                }).count();
                                let is_sample = t.configuration.get("builtin_sample").and_then(Value::as_bool) == Some(true)
                                    || t.meta.reference.id.contains("sample");
                                let is_sel = insp_key.as_deref() == Some(t.meta.reference.key().as_str());
                                let card = style::make_web_surface_card(cx, is_sel, light);
                                let hdr_row = cx.with_vm(|vm| {
                                    let v = script_eval!(vm, {
                                        use mod.prelude.widgets.* use mod.widgets.*
                                        View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
                                    });
                                    WidgetRef::script_from_value(vm, v)
                                });
                                let title_lbl = cx.with_vm(|vm| {
                                    let v = script_eval!(vm, {
                                        use mod.prelude.widgets.* use mod.widgets.*
                                        mod.widgets.robotics.Title{width:Fill max_lines:1 text_overflow:Ellipsis text:""}
                                    });
                                    WidgetRef::script_from_value(vm, v)
                                });
                                title_lbl.set_text(cx, &t.meta.name);
                                let chip = cx.with_vm(|vm| {
                                    let v = script_eval!(vm, {
                                        use mod.prelude.widgets.* use mod.widgets.*
                                        mod.widgets.robotics.StatusChip{}
                                    });
                                    WidgetRef::script_from_value(vm, v)
                                });
                                style::set_chip_tone(
                                    cx,
                                    &chip,
                                    if is_sample { self.tr("内置示例", "Sample") } else { self.tr("本地任务", "Local") },
                                    light,
                                    0,
                                );
                                Self::append(cx, &hdr_row, &format!("task_hcard_title_{i}"), title_lbl);
                                Self::append(cx, &hdr_row, &format!("task_hcard_chip_{i}"), chip);
                                Self::append(cx, &card, &format!("task_hcard_hdr_{i}"), hdr_row);
                                let tags = t_wrap_row(cx, 6.0);
                                let mc = crate::web_kit::make_mono_chip(cx, &t.meta.reference.key(), light);
                                let ot_sim = crate::web_kit::make_outline_tag(cx, sim_lbl, light);
                                let ot_prof = crate::web_kit::make_outline_tag(cx, &t.contract.robot_profile, light);
                                Self::append(cx, &tags, &format!("task_hcard_id_{i}"), mc);
                                Self::append(cx, &tags, &format!("task_hcard_sim_{i}"), ot_sim);
                                Self::append(cx, &tags, &format!("task_hcard_prof_{i}"), ot_prof);
                                Self::append(cx, &card, &format!("task_hcard_tags_{i}"), tags);
                                let meta_text = if self.en {
                                    format!(
                                        "Scene: {} · Datasets: {ds_cnt} · Models: {md_cnt}",
                                        t.scene.key(),
                                    )
                                } else {
                                    format!(
                                        "场景: {} · 关联数据: {ds_cnt} · 关联模型: {md_cnt}",
                                        t.scene.key(),
                                    )
                                };
                                Self::label(
                                    cx,
                                    &card,
                                    &format!("task_hcard_meta_{i}"),
                                    &meta_text,
                                    true,
                                );
                                let hl = crate::web_kit::make_web_hairline(cx, light);
                                Self::append(cx, &card, &format!("task_hcard_hl_{i}"), hl);
                                let row = t_wrap_row(cx, 6.0);
                                let b_open = t_btn(cx, self.tr("打开任务工作台", "Open Workspace"), true);
                                let b_insp = t_btn(cx, self.tr("查看详情", "Inspect"), false);
                                let b_edit = t_btn(cx, self.tr("编辑任务", "Edit"), false);
                                let b_cap = t_btn(cx, self.tr("去采集", "Capture"), false);
                                Self::append(cx, &row, &format!("task_hcard_open_{i}"), b_open.clone());
                                Self::append(cx, &row, &format!("task_hcard_insp_{i}"), b_insp.clone());
                                Self::append(cx, &row, &format!("task_hcard_edit_{i}"), b_edit.clone());
                                Self::append(cx, &row, &format!("task_hcard_cap_{i}"), b_cap.clone());
                                Self::append(cx, &card, &format!("task_hcard_acts_{i}"), row);
                                local_cards.push(card);
                                self.task_ui.hub_local_inspect_btns.push((b_insp, t.meta.reference.clone()));
                                self.task_ui.hub_local_open_btns.push((b_open, t.meta.reference.clone()));
                                self.task_ui.hub_local_edit_btns.push((b_edit, t.meta.reference.clone()));
                                self.task_ui.hub_local_cap_btns.push((b_cap, t.meta.reference.clone()));
                            }
                            crate::web_kit::rebuild_web_grid(cx, &box_w, local_cards, 2, 14.0);
                        }
                        style::apply_theme(cx, &box_w, light);
                        cx.widget_tree_mark_dirty(box_w.widget_uid());
                    }
                }
            } else {
                let insp_cid = match &self.task_ui.inspected_hub_item {
                    Some(InspectedHubTask::Cloud(id)) => Some(id.clone()),
                    _ => None,
                };
                let sig = format!(
                    "{}|{}|{}|{}|{insp_cid:?}|{:?}",
                    self.en,
                    light,
                    self.task_ui.cloud_in_flight.is_some(),
                    self.cloud_session
                        .principal
                        .as_ref()
                        .map(|p| p.subject.as_str())
                        .unwrap_or(""),
                    self.task_ui
                        .cloud_tasks
                        .iter()
                        .map(|t| (&t.task_id, &t.status, t.revision))
                        .collect::<Vec<_>>()
                );
                if sig != self.task_ui.hub_cloud_sig {
                    self.task_ui.hub_cloud_sig = sig;
                    self.task_ui.hub_cloud_inspect_btns.clear();
                    self.task_ui.hub_cloud_open_mgr_btns.clear();
                    if let Some(box_w) = self.task_ui.hub_cloud_cards_box.clone() {
                        style::clear_web_children(cx, &box_w);
                        if self.task_ui.cloud_tasks.is_empty() {
                            let empty_msg = if self.task_ui.cloud_in_flight.is_some() {
                                self.tr(
                                    "正在从云端同步任务列表…",
                                    "Syncing Cloud task list…",
                                )
                            } else if !self.cloud_session.active_token.trim().is_empty() {
                                self.tr(
                                    "当前筛选下暂无云端任务，可点击上方「刷新列表」重新拉取。",
                                    "No Cloud tasks match the current filter. Click Refresh above.",
                                )
                            } else {
                                self.tr(
                                    "当前未登录云端。请在右上角「全局设置」登录，或使用上方按钮管理云端项目/上传本地任务。",
                                    "Not signed in to Cloud. Sign in via Global Settings above, or manage projects / publish tasks.",
                                )
                            };
                            Self::label(cx, &box_w, "task_hub_cloud_empty", empty_msg, true);
                        } else {
                            let mut cloud_cards: Vec<WidgetRef> = Vec::new();
                            for (i, ct) in self.task_ui.cloud_tasks.iter().enumerate() {
                                let is_sel = insp_cid.as_deref() == Some(ct.task_id.as_str());
                                let card = style::make_web_surface_card(cx, is_sel, light);
                                let hdr_row = cx.with_vm(|vm| {
                                    let v = script_eval!(vm, {
                                        use mod.prelude.widgets.* use mod.widgets.*
                                        View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
                                    });
                                    WidgetRef::script_from_value(vm, v)
                                });
                                let title_lbl = cx.with_vm(|vm| {
                                    let v = script_eval!(vm, {
                                        use mod.prelude.widgets.* use mod.widgets.*
                                        mod.widgets.robotics.Title{width:Fill max_lines:1 text_overflow:Ellipsis text:""}
                                    });
                                    WidgetRef::script_from_value(vm, v)
                                });
                                title_lbl.set_text(cx, &ct.task_id);
                                let chip = cx.with_vm(|vm| {
                                    let v = script_eval!(vm, {
                                        use mod.prelude.widgets.* use mod.widgets.*
                                        mod.widgets.robotics.StatusChip{}
                                    });
                                    WidgetRef::script_from_value(vm, v)
                                });
                                let st_tone = match ct.status.as_str() {
                                    "completed" | "COMPLETED" => 1,
                                    "in_progress" | "IN_PROGRESS" | "claimed" => 2,
                                    "offline" | "taken_down" | "archived" => 3,
                                    _ => 0,
                                };
                                style::set_chip_tone(
                                    cx,
                                    &chip,
                                    &style::localize_cloud_status_label(&ct.status, self.en),
                                    light,
                                    st_tone,
                                );
                                Self::append(cx, &hdr_row, &format!("task_hcloud_t_{i}"), title_lbl);
                                Self::append(cx, &hdr_row, &format!("task_hcloud_chip_{i}"), chip);
                                Self::append(cx, &card, &format!("task_hcloud_hdr_{i}"), hdr_row);
                                let tags = t_wrap_row(cx, 6.0);
                                let mc = crate::web_kit::make_mono_chip(cx, &ct.task_id, light);
                                let ot_rev = crate::web_kit::make_outline_tag(cx, &fmt_cloud_revision(ct.revision, self.en), light);
                                let ot_prog = crate::web_kit::make_outline_tag(
                                    cx,
                                    &format!("{}/{} ep", ct.completed_episodes, ct.target_episodes),
                                    light,
                                );
                                Self::append(cx, &tags, &format!("task_hcloud_id_{i}"), mc);
                                Self::append(cx, &tags, &format!("task_hcloud_rev_{i}"), ot_rev);
                                Self::append(cx, &tags, &format!("task_hcloud_ep_{i}"), ot_prog);
                                Self::append(cx, &card, &format!("task_hcloud_tags_{i}"), tags);
                                let cloud_meta = if self.en {
                                    format!(
                                        "Publisher: {} · Assignee: {}",
                                        ct.created_by.as_deref().unwrap_or("—"),
                                        ct.assignee.as_deref().unwrap_or("Unclaimed"),
                                    )
                                } else {
                                    format!(
                                        "发布: {} · 领取: {}",
                                        ct.created_by.as_deref().unwrap_or("—"),
                                        ct.assignee.as_deref().unwrap_or("未领取"),
                                    )
                                };
                                Self::label(
                                    cx,
                                    &card,
                                    &format!("task_hcloud_m_{i}"),
                                    &cloud_meta,
                                    true,
                                );
                                let hl = crate::web_kit::make_web_hairline(cx, light);
                                Self::append(cx, &card, &format!("task_hcloud_hl_{i}"), hl);
                                let c_row = t_wrap_row(cx, 6.0);
                                let b_insp = t_btn(cx, self.tr("查看详情", "Inspect"), true);
                                Self::append(cx, &c_row, &format!("task_hcloud_insp_{i}"), b_insp.clone());
                                Self::append(cx, &card, &format!("task_hcloud_acts_{i}"), c_row);
                                cloud_cards.push(card);
                                self.task_ui.hub_cloud_inspect_btns.push((b_insp, ct.task_id.clone()));
                            }
                            crate::web_kit::rebuild_web_grid(cx, &box_w, cloud_cards, 2, 14.0);
                        }
                        style::apply_theme(cx, &box_w, light);
                        cx.widget_tree_mark_dirty(box_w.widget_uid());
                    }
                }
            }
            self.rebuild_task_hub_inspector(cx, s);
        } else if let TaskHubMode::TaskWorkspace(tref) = self.task_ui.hub_mode.clone() {
            let sig = format!(
                "{}|{}|{}|{:?}|{:?}",
                tref.key(),
                self.en,
                light,
                s.resources.datasets.keys().collect::<Vec<_>>(),
                s.resources.models.keys().collect::<Vec<_>>(),
            );
            if sig != self.task_ui.hub_ws_sig {
                self.task_ui.hub_ws_sig = sig;
                self.task_ui.hub_ws_data_open_btns.clear();
                self.task_ui.hub_ws_model_open_btns.clear();
                if let Some(t) = s.resources.tasks.get(&tref.key()) {
                    let sc = s.resources.scenes.get(&t.scene.key());
                    let sim_lbl = sc.map(|x| x.simulator.label()).unwrap_or("MuJoCo");
                    let dev_key = sc.map(|x| x.principal_device.key()).unwrap_or_default();
                    if let Some(lbl) = &self.task_ui.hub_ws_title_lbl {
                        lbl.set_text(cx, &format!("{} · {}", t.meta.name, tref.key()));
                    }
                    if let Some(lbl) = &self.task_ui.hub_ws_meta_lbl {
                        let st = self.effective_task_state(s, t);
                        let ws_meta = if self.en {
                            format!(
                                "Scene: {} [{sim_lbl}] · Primary Robot: {dev_key} ({}) · State: {}\n{}",
                                t.scene.key(),
                                t.contract.robot_profile,
                                st.label(self.en),
                                t.meta.description
                            )
                        } else {
                            format!(
                                "场景: {} [{sim_lbl}] · 主机器人: {dev_key} ({}) · 状态: {}\n{}",
                                t.scene.key(),
                                t.contract.robot_profile,
                                st.label(self.en),
                                t.meta.description
                            )
                        };
                        lbl.set_text(cx, &ws_meta);
                    }
                    if let Some(dbox) = self.task_ui.hub_ws_data_box.clone() {
                        if let Some(mut v) = dbox.borrow_mut::<View>() {
                            v.children.clear();
                        }
                        let bound_ds: Vec<&DatasetRecord> = s
                            .resources
                            .datasets
                            .values()
                            .filter(|d| d.task == tref)
                            .collect();
                        if bound_ds.is_empty() {
                            Self::label(
                                cx,
                                &dbox,
                                "task_ws_data_empty",
                                self.tr("该任务暂无关联数据集，点击上方「进入数据采集」开始录制。", "No datasets bound to this task yet."),
                                true,
                            );
                        } else {
                            for (i, ds) in bound_ds.into_iter().enumerate() {
                                let card = t_card(cx);
                                let is_sample = ds.meta.reference.id.contains("sample")
                                    || ds.validation.contains("builtin_sample");
                                let tag = if is_sample { self.tr(" [内置示例]", " [Sample]") } else { "" };
                                Self::label(
                                    cx,
                                    &card,
                                    &format!("task_ws_ds_t_{i}"),
                                    &format!("{} · {}{tag}", ds.meta.name, ds.meta.reference.key()),
                                    false,
                                );
                                Self::label(
                                    cx,
                                    &card,
                                    &format!("task_ws_ds_m_{i}"),
                                    &format!("{} 回合 · {} · 路径: {}", ds.episodes, ds.validation, ds.path.display()),
                                    true,
                                );
                                let b = t_btn(cx, self.tr("▶ 3D 回放与时间轴", "▶ 3D Playback & Timeline"), true);
                                Self::append(cx, &card, &format!("task_ws_ds_open_{i}"), b.clone());
                                Self::append(cx, &dbox, &format!("task_ws_ds_card_{i}"), card);
                                self.task_ui.hub_ws_data_open_btns.push((b, ds.meta.reference.id.clone()));
                            }
                        }
                        style::apply_theme(cx, &dbox, light);
                        cx.widget_tree_mark_dirty(dbox.widget_uid());
                    }
                    if let Some(mbox) = self.task_ui.hub_ws_model_box.clone() {
                        if let Some(mut v) = mbox.borrow_mut::<View>() {
                            v.children.clear();
                        }
                        let bound_models: Vec<&ModelRecord> = s
                            .resources
                            .models
                            .values()
                            .filter(|m| {
                                m.provenance.get("task_id").and_then(Value::as_str)
                                    == Some(&t.meta.reference.id)
                                    || m.provenance.get("task").and_then(Value::as_str)
                                        == Some(&t.meta.reference.key())
                                    || m.contract.robot_profile == t.contract.robot_profile
                            })
                            .collect();
                        if bound_models.is_empty() {
                            Self::label(
                                cx,
                                &mbox,
                                "task_ws_model_empty",
                                self.tr("该任务暂无关联模型，点击上方「发起策略训练」或「强化学习」开始训练。", "No models bound to this task yet."),
                                true,
                            );
                        } else {
                            for (i, m) in bound_models.into_iter().enumerate() {
                                let card = t_card(cx);
                                let is_sample = m.provenance.get("builtin_sample").and_then(Value::as_bool)
                                    == Some(true)
                                    || m.meta.reference.id.contains("sample")
                                    || m.meta.reference.id.contains("ckpt");
                                let tag = if is_sample { self.tr(" [内置示例]", " [Sample]") } else { "" };
                                let arch = m
                                    .provenance
                                    .get("architecture")
                                    .and_then(Value::as_str)
                                    .unwrap_or("policy");
                                let sha_short: String = m
                                    .provenance
                                    .get("sha256")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .chars()
                                    .take(12)
                                    .collect();
                                Self::label(
                                    cx,
                                    &card,
                                    &format!("task_ws_md_t_{i}"),
                                    &format!("{} · {}{tag}", m.meta.name, m.meta.reference.key()),
                                    false,
                                );
                                Self::label(
                                    cx,
                                    &card,
                                    &format!("task_ws_md_m_{i}"),
                                    &format!(
                                        "架构: {arch} · {} · sha={sha_short}",
                                        m.training_step
                                            .map(|n| if self.en {
                                                format!("{n} steps")
                                            } else {
                                                format!("{n} 步")
                                            })
                                            .unwrap_or_else(|| if self.en {
                                                "steps —".into()
                                            } else {
                                                "未记录步数".into()
                                            })
                                    ),
                                    true,
                                );
                                let b = t_btn(cx, self.tr("模型详情 / 评测", "Inspect / Eval"), false);
                                Self::append(cx, &card, &format!("task_ws_md_open_{i}"), b.clone());
                                Self::append(cx, &mbox, &format!("task_ws_md_card_{i}"), card);
                                self.task_ui.hub_ws_model_open_btns.push((b, m.meta.reference.clone()));
                            }
                        }
                        style::apply_theme(cx, &mbox, light);
                        cx.widget_tree_mark_dirty(mbox.widget_uid());
                    }
                }
            }
        }
    }

    pub(super) fn rebuild_task_hub_inspector(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let Some(drawer) = self.task_ui.hub_inspector.clone() else {
            return;
        };
        let Some(sel) = self.task_ui.inspected_hub_item.clone() else {
            drawer.set_visible(cx, false);
            self.task_ui.hub_insp_close_btn = None;
            self.task_ui.hub_insp_local_open_btn = None;
            self.task_ui.hub_insp_local_edit_btn = None;
            self.task_ui.hub_insp_local_cap_btn = None;
            self.task_ui.hub_insp_local_del_btn = None;
            self.task_ui.hub_insp_cloud_claim_btn = None;
            self.task_ui.hub_insp_cloud_unclaim_btn = None;
            self.task_ui.hub_insp_cloud_edit_btn = None;
            self.task_ui.hub_insp_cloud_takedown_btn = None;
            self.task_ui.hub_insp_cloud_relist_btn = None;
            self.task_ui.hub_insp_cloud_complete_btn = None;
            self.task_ui.hub_insp_cloud_del_btn = None;
            self.task_ui.hub_insp_sig.clear();
            return;
        };
        let light = style::theme_key(cx, &self.root).0;
        let detail_sig = match &sel {
            InspectedHubTask::Cloud(cid) => self
                .task_ui
                .cloud_tasks
                .iter()
                .find(|t| &t.task_id == cid)
                .map(|t| {
                    format!(
                        "{}:{:?}:{:?}:{}:{}:{}:{}:{:?}",
                        t.status,
                        t.revision,
                        t.assignee,
                        t.completed_episodes,
                        t.target_episodes,
                        t.scene,
                        t.project,
                        t.initial_state_desc,
                    )
                })
                .unwrap_or_default(),
            InspectedHubTask::Local(r) => s
                .resources
                .tasks
                .get(&r.key())
                .map(|t| {
                    format!(
                        "{}:{}:{}:{}",
                        t.meta.name,
                        t.meta.description,
                        t.scene.key(),
                        t.contract.robot_profile,
                    )
                })
                .unwrap_or_default(),
        };
        let sig = format!(
            "{sel:?}|{light}|{}|{}|{detail_sig}",
            self.en,
            self.task_ui.cloud_tasks.len()
        );
        if sig == self.task_ui.hub_insp_sig && drawer.visible() {
            return;
        }
        self.task_ui.hub_insp_sig = sig;
        self.task_ui.hub_insp_local_open_btn = None;
        self.task_ui.hub_insp_local_edit_btn = None;
        self.task_ui.hub_insp_local_cap_btn = None;
        self.task_ui.hub_insp_local_del_btn = None;
        self.task_ui.hub_insp_cloud_claim_btn = None;
        self.task_ui.hub_insp_cloud_unclaim_btn = None;
        self.task_ui.hub_insp_cloud_edit_btn = None;
        self.task_ui.hub_insp_cloud_takedown_btn = None;
        self.task_ui.hub_insp_cloud_relist_btn = None;
        self.task_ui.hub_insp_cloud_complete_btn = None;
        self.task_ui.hub_insp_cloud_del_btn = None;
        style::clear_web_children(cx, &drawer);
        match sel {
            InspectedHubTask::Local(tref) => {
                let Some(t) = s.resources.tasks.get(&tref.key()).cloned() else {
                    self.task_ui.inspected_hub_item = None;
                    drawer.set_visible(cx, false);
                    return;
                };
                drawer.set_visible(cx, true);
                let (hdr, close_btn) = style::make_web_inspector_header(
                    cx,
                    self.tr("本地任务", "Local Task"),
                    0,
                    &t.meta.name,
                    light,
                );
                Self::append(cx, &drawer, "task_insp_hdr", hdr);
                self.task_ui.hub_insp_close_btn = Some(close_btn);
                let sc = s.resources.scenes.get(&t.scene.key());
                let sim_lbl = sc.map(|x| x.simulator.label()).unwrap_or("MuJoCo");
                let ds_cnt = s.resources.datasets.values().filter(|d| d.task == tref).count();
                let md_cnt = s
                    .resources
                    .models
                    .values()
                    .filter(|m| {
                        m.provenance.get("task_id").and_then(Value::as_str)
                            == Some(&t.meta.reference.id)
                            || m.contract.robot_profile == t.contract.robot_profile
                    })
                    .count();
                let st = self.effective_task_state(s, &t);
                let sub = style::make_web_subcard(cx, light);
                for (i, (k, v)) in [
                    (self.tr("唯一 ID", "ID"), tref.key()),
                    (self.tr("版本状态", "State"), st.label(self.en).to_string()),
                    (self.tr("关联场景", "Scene"), format!("{} [{sim_lbl}]", t.scene.key())),
                    (self.tr("主机器人 Profile", "Robot Profile"), t.contract.robot_profile.clone()),
                    (self.tr("关联数据集", "Datasets"), ds_cnt.to_string()),
                    (self.tr("关联模型", "Models"), md_cnt.to_string()),
                    (self.tr("任务说明", "Description"), if t.meta.description.trim().is_empty() { "—".into() } else { t.meta.description.clone() }),
                ]
                .into_iter()
                .enumerate()
                {
                    let kv = style::make_web_kv_row(cx, k, &v);
                    Self::append(cx, &sub, &format!("task_insp_lkv_{i}"), kv);
                }
                Self::append(cx, &drawer, "task_insp_lsub", sub);
                let b_open = t_btn(cx, self.tr("打开任务工作台 →", "Open Workspace →"), true);
                let row = t_wrap_row(cx, 6.0);
                let b_edit = t_btn(cx, self.tr("编辑任务", "Edit Task"), false);
                let b_cap = t_btn(cx, self.tr("去采集", "Capture"), false);
                let b_del = t_danger_btn(cx, self.tr("删除", "Delete"));
                Self::append(cx, &drawer, "task_insp_l_open", b_open.clone());
                Self::append(cx, &row, "task_insp_l_edit", b_edit.clone());
                Self::append(cx, &row, "task_insp_l_cap", b_cap.clone());
                Self::append(cx, &row, "task_insp_l_del", b_del.clone());
                Self::append(cx, &drawer, "task_insp_l_row", row);
                self.task_ui.hub_insp_local_open_btn = Some(b_open);
                self.task_ui.hub_insp_local_edit_btn = Some(b_edit);
                self.task_ui.hub_insp_local_cap_btn = Some(b_cap);
                self.task_ui.hub_insp_local_del_btn = Some(b_del);
            }
            InspectedHubTask::Cloud(cid) => {
                let Some(ct) = self
                    .task_ui
                    .cloud_tasks
                    .iter()
                    .find(|t| t.task_id == cid)
                    .cloned()
                else {
                    self.task_ui.inspected_hub_item = None;
                    drawer.set_visible(cx, false);
                    return;
                };
                drawer.set_visible(cx, true);
                let (hdr, close_btn) = style::make_web_inspector_header(
                    cx,
                    self.tr("云端协同", "Cloud Task"),
                    2,
                    &ct.task_id,
                    light,
                );
                Self::append(cx, &drawer, "task_insp_chdr", hdr);
                self.task_ui.hub_insp_close_btn = Some(close_btn);
                let sub = style::make_web_subcard(cx, light);
                for (i, (k, v)) in [
                    (self.tr("云端任务 ID", "Cloud Task ID"), ct.task_id.clone()),
                    (self.tr("所属项目", "Project"), if ct.project.trim().is_empty() { "—".into() } else { ct.project.clone() }),
                    (self.tr("状态", "Status"), style::localize_cloud_status_label(&ct.status, self.en).to_string()),
                    (self.tr("修订版本", "Revision"), fmt_cloud_revision(ct.revision, self.en)),
                    (self.tr("发布者", "Publisher"), ct.created_by.clone().unwrap_or_else(|| "—".into())),
                    (self.tr("领取者", "Assignee"), ct.assignee.clone().unwrap_or_else(|| self.tr("未领取", "Unclaimed").into())),
                    (self.tr("采集进度", "Progress"), format!("{}/{}", ct.completed_episodes, ct.target_episodes)),
                    (self.tr("场景标识", "Scene"), ct.scene.clone()),
                ]
                .into_iter()
                .enumerate()
                {
                    let kv = style::make_web_kv_row(cx, k, &v);
                    Self::append(cx, &sub, &format!("task_insp_ckv_{i}"), kv);
                }
                Self::append(cx, &drawer, "task_insp_csub", sub);
                let row = t_wrap_row(cx, 6.0);
                let b_claim = t_btn(cx, self.tr("领取任务", "Claim"), true);
                let b_unclaim = t_btn(cx, self.tr("放弃领取", "Unclaim"), false);
                let b_edit = t_btn(cx, self.tr("编辑元数据", "Edit Meta"), false);
                let b_down = t_btn(cx, self.tr("下架", "Take Down"), false);
                let b_relist = t_btn(cx, self.tr("重新上架", "Relist"), false);
                let b_done = t_btn(cx, self.tr("标记完成", "Complete"), false);
                let b_del = t_danger_btn(cx, self.tr("删除", "Delete"));
                for (id, b) in [
                    ("task_insp_c_claim", &b_claim),
                    ("task_insp_c_unclaim", &b_unclaim),
                    ("task_insp_c_edit", &b_edit),
                    ("task_insp_c_down", &b_down),
                    ("task_insp_c_relist", &b_relist),
                    ("task_insp_c_done", &b_done),
                    ("task_insp_c_del", &b_del),
                ] {
                    Self::append(cx, &row, id, b.clone());
                }
                Self::append(cx, &drawer, "task_insp_c_row", row);
                self.task_ui.hub_insp_cloud_claim_btn = Some(b_claim);
                self.task_ui.hub_insp_cloud_unclaim_btn = Some(b_unclaim);
                self.task_ui.hub_insp_cloud_edit_btn = Some(b_edit);
                self.task_ui.hub_insp_cloud_takedown_btn = Some(b_down);
                self.task_ui.hub_insp_cloud_relist_btn = Some(b_relist);
                self.task_ui.hub_insp_cloud_complete_btn = Some(b_done);
                self.task_ui.hub_insp_cloud_del_btn = Some(b_del);
            }
        }
        style::apply_theme(cx, &drawer, light);
        drawer.redraw(cx);
    }

    pub(super) fn open_local_task_editor_modal(
        &mut self,
        cx: &mut Cx,
        s: &RoboticsSnapshot,
        editing: Option<ResourceRef>,
    ) {
        self.local_task_modal_editing_ref = editing.clone();
        self.local_task_modal_open = true;
        self.local_task_modal_opened = false;
        let scene_refs: Vec<ResourceRef> = s
            .resources
            .scenes
            .values()
            .map(|sc| sc.meta.reference.clone())
            .collect();
        let scene_labels: Vec<String> = s
            .resources
            .scenes
            .values()
            .map(|sc| format!("{} [{}]", sc.meta.name, sc.simulator.label()))
            .collect();
        self.local_task_modal_scene_refs = scene_refs.clone();
        let pick = self.root.drop_down(cx, ids!(local_task_modal_scene_pick));
        pick.set_labels(cx, scene_labels);
        self.root.label(cx, ids!(local_task_modal_err)).set_text(cx, "");
        if let Some(tref) = editing {
            self.root
                .label(cx, ids!(local_task_modal_title))
                .set_text(cx, self.tr("编辑本地任务", "Edit Local Task"));
            self.root
                .label(cx, ids!(local_task_modal_id_lbl))
                .set_text(cx, &format!("{} {}", self.tr("唯一 ID:", "ID:"), tref.key()));
            if let Some(t) = s.resources.tasks.get(&tref.key()) {
                self.root
                    .text_input(cx, ids!(local_task_modal_name))
                    .set_text(cx, &t.meta.name);
                self.root
                    .text_input(cx, ids!(local_task_modal_desc))
                    .set_text(cx, &t.meta.description);
                let ep = extract_task_spec(t)
                    .map(|sp| sp.target_episodes)
                    .unwrap_or(20);
                self.root
                    .text_input(cx, ids!(local_task_modal_episodes_input))
                    .set_text(cx, &ep.to_string());
                if let Some(idx) = scene_refs.iter().position(|r| *r == t.scene) {
                    pick.set_selected_item(cx, idx);
                }
                let frozen = !matches!(self.effective_task_state(s, t), TaskLifecycleState::Draft);
                self.root
                    .widget(cx, ids!(local_task_modal_derive))
                    .set_visible(cx, frozen);
            }
        } else {
            self.root
                .label(cx, ids!(local_task_modal_title))
                .set_text(cx, self.tr("新建本地任务", "New Local Task"));
            self.root
                .label(cx, ids!(local_task_modal_id_lbl))
                .set_text(cx, self.tr("保存时自动生成唯一 ID", "A unique ID is assigned on save"));
            self.root.text_input(cx, ids!(local_task_modal_name)).set_text(cx, "");
            self.root.text_input(cx, ids!(local_task_modal_desc)).set_text(cx, "");
            self.root
                .text_input(cx, ids!(local_task_modal_episodes_input))
                .set_text(cx, "20");
            self.root
                .widget(cx, ids!(local_task_modal_derive))
                .set_visible(cx, false);
            if !scene_refs.is_empty() {
                pick.set_selected_item(cx, 0);
            }
        }
        let modal = self.root.modal(cx, ids!(local_task_editor_modal));
        if !modal.is_empty() && !modal.is_open() {
            modal.open(cx);
            self.local_task_modal_opened = true;
        }
        self.root.redraw(cx);
    }

    pub(super) fn close_local_task_editor_modal(&mut self, cx: &mut Cx) {
        self.local_task_modal_open = false;
        self.local_task_modal_opened = false;
        self.local_task_modal_editing_ref = None;
        let modal = self.root.modal(cx, ids!(local_task_editor_modal));
        if !modal.is_empty() && modal.is_open() {
            modal.close(cx);
        }
        self.root.redraw(cx);
    }

    pub(super) fn handle_local_task_editor_modal_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
    ) -> bool {
        if !self.local_task_modal_open {
            return false;
        }
        if self.root.button(cx, ids!(local_task_modal_close)).clicked(actions)
            || self.root.button(cx, ids!(local_task_modal_cancel)).clicked(actions)
            || self.root.modal(cx, ids!(local_task_editor_modal)).dismissed(actions)
        {
            self.close_local_task_editor_modal(cx);
            return true;
        }
        let derive = self.root.button(cx, ids!(local_task_modal_derive)).clicked(actions);
        let save = self.root.button(cx, ids!(local_task_modal_save)).clicked(actions);
        if derive || save {
            let name = self.root.text_input(cx, ids!(local_task_modal_name)).text().trim().to_string();
            let desc = self.root.text_input(cx, ids!(local_task_modal_desc)).text().trim().to_string();
            let target_ep = self
                .root
                .text_input(cx, ids!(local_task_modal_episodes_input))
                .text()
                .trim()
                .parse::<u32>()
                .unwrap_or(20)
                .max(1);
            if name.is_empty() {
                self.root.label(cx, ids!(local_task_modal_err)).set_text(
                    cx,
                    self.tr("请输入任务名称。", "Please enter a task name."),
                );
                return true;
            }
            let sc_idx = self.root.drop_down(cx, ids!(local_task_modal_scene_pick)).selected_item();
            let Some(scene_ref) = self.local_task_modal_scene_refs.get(sc_idx).cloned() else {
                self.root.label(cx, ids!(local_task_modal_err)).set_text(
                    cx,
                    self.tr("请先选择绑定场景。", "Please select a bound scene."),
                );
                return true;
            };
            let Some(scene_def) = s.resources.scenes.get(&scene_ref.key()) else {
                self.root.label(cx, ids!(local_task_modal_err)).set_text(
                    cx,
                    self.tr("所选场景不存在。", "Selected scene does not exist."),
                );
                return true;
            };
            let base = self
                .local_task_modal_editing_ref
                .as_ref()
                .and_then(|r| s.resources.tasks.get(&r.key()))
                .cloned();
            let next_ref = if derive {
                let id = base
                    .as_ref()
                    .map(|t| t.meta.reference.id.clone())
                    .unwrap_or_else(|| format!("task-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]));
                let max_v = s
                    .resources
                    .tasks
                    .values()
                    .filter(|t| t.meta.reference.id == id)
                    .map(|t| t.meta.reference.version)
                    .max()
                    .unwrap_or(0);
                ResourceRef { id, version: max_v + 1 }
            } else if let Some(b) = &base {
                b.meta.reference.clone()
            } else {
                ResourceRef {
                    id: format!("task-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                    version: 1,
                }
            };
            let mut configuration = base
                .as_ref()
                .map(|b| b.configuration.clone())
                .unwrap_or_else(|| json!({}));
            let mut spec = base
                .as_ref()
                .and_then(extract_task_spec)
                .unwrap_or_else(|| {
                    TaskLifecycleSpec::new(
                        scene_def.contract.robot_profile.clone(),
                        scene_def.principal_device.key(),
                        EnvironmentMode::Sim,
                        target_ep,
                        Vec::new(),
                    )
                });
            spec.target_episodes = target_ep;
            spec.lifecycle_state = TaskLifecycleState::Draft;
            spec.initial_state_desc = desc.clone();
            if let Some(obj) = configuration.as_object_mut() {
                obj.insert("task_spec".into(), serde_json::to_value(&spec).unwrap_or_else(|_| json!({})));
            }
            let task = TaskDefinition {
                meta: ResourceMeta {
                    reference: next_ref.clone(),
                    name,
                    description: desc,
                },
                scene: scene_ref,
                contract: scene_def.contract.clone(),
                call_schema: base
                    .as_ref()
                    .map(|b| b.call_schema.clone())
                    .unwrap_or_else(|| json!({"type":"object"})),
                conditions: base
                    .as_ref()
                    .map(|b| b.conditions.clone())
                    .unwrap_or_else(|| SuccessConditions {
                        timeout_sim_s: 60.0,
                        xy_tolerance_mm: 50.0,
                        minimum_lift_mm: 30.0,
                        continuous_stable_s: 1.0,
                        maximum_penetration_mm: 10.0,
                        observables: json!({"task_complete": true}),
                    }),
                configuration,
            };
            backend.dispatch(Intent::Robotics(RoboticsIntent::SaveTask(task)));
            self.task_ui.inspected_hub_item = Some(InspectedHubTask::Local(next_ref));
            self.task_ui.hub_local_sig.clear();
            self.close_local_task_editor_modal(cx);
            return true;
        }
        false
    }

    pub(super) fn sync_task_ui(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        self.pull_cloud_bridge();
        self.maybe_auto_boot_cloud(cx);
        self.poll_cloud_job(cx, s);
        if self.section != Section::Task {
            return;
        }
        if self.cloud_session.boot_phase == CloudBootPhase::Ready
            && !self.cloud_session.active_token.trim().is_empty()
            && self.task_ui.cloud_in_flight.is_none()
            && self.task_ui.cloud_hub_auto_fetch_rev != self.task_ui.last_bridge_revision
        {
            self.task_ui.cloud_hub_auto_fetch_rev = self.task_ui.last_bridge_revision;
            if let Ok(client) = self.resolve_active_cloud_client() {
                let project = (!self.task_ui.cloud_project.is_empty()
                    && self.task_ui.cloud_project != "__all__")
                    .then(|| self.task_ui.cloud_project.clone());
                let (tx, rx) = mpsc::channel();
                self.start_cloud_job("auto_sync", rx);
                thread::spawn(move || {
                    let projects = client.list_projects();
                    let tasks = client
                        .list_tasks_meta(&TaskFilters {
                            project: project.as_deref(),
                            ..Default::default()
                        })
                        .map(|l| l.items);
                    let _ = tx.send(CloudJobResult::AutoSync { projects, tasks });
                });
            }
        }
        self.sync_task_hub_master_detail(cx, s);
        let light = style::theme_key(cx, &self.root).0;

        let demo_info = self.runtime.local_cloud_demo_info();
        if let Some(b) = &self.task_ui.local_demo_banner {
            if demo_info.is_some() {
                let chip = match self.cloud_session.current_subject() {
                    Some(user) if !user.is_empty() => if self.en {
                        format!("⚡ LOCAL TEST · {user}")
                    } else {
                        format!("⚡ 本机测试 · {user}")
                    },
                    _ => if self.en {
                        "⚡ LOCAL TEST".into()
                    } else {
                        "⚡ 本机测试".into()
                    },
                };
                style::set_chip_tone(cx, b, &chip, light, 2u8);
                b.set_visible(cx, true);
            } else {
                b.set_visible(cx, false);
            }
        }

        let all_items: Vec<(TaskDefinition, TaskLifecycleState)> = s
            .resources
            .tasks
            .values()
            .map(|t| {
                let st = self.effective_task_state(s, t);
                (t.clone(), st)
            })
            .collect();
        let search = self
            .task_ui
            .filter_search
            .as_ref()
            .map(|w| w.text())
            .unwrap_or_default();
        let st_sel = self
            .task_ui
            .filter_state_pick
            .as_ref()
            .map(|w| w.as_drop_down().selected_item())
            .unwrap_or(0);
        let pv_sel = self
            .task_ui
            .filter_prov_pick
            .as_ref()
            .map(|w| w.as_drop_down().selected_item())
            .unwrap_or(0);
        let src_sel = self
            .task_ui
            .filter_source_pick
            .as_ref()
            .map(|w| w.as_drop_down().selected_item())
            .unwrap_or(0);
        let query = TaskFilterQuery {
            search,
            state: match st_sel {
                2 => Some(TaskLifecycleState::Draft),
                3 => Some(TaskLifecycleState::Collecting),
                4 => Some(TaskLifecycleState::Curating),
                5 => Some(TaskLifecycleState::Frozen),
                6 => Some(TaskLifecycleState::Archived),
                _ => None,
            },
            profile_id: None,
            provenance: match pv_sel {
                1 => Some(EnvironmentMode::Sim),
                2 => Some(EnvironmentMode::Real),
                _ => None,
            },
            source_kind: match src_sel {
                1 => Some(TaskSourceKind::Local),
                2 => Some(TaskSourceKind::CloudPublished),
                3 => Some(TaskSourceKind::CloudClaimed),
                _ => None,
            },
            include_archived: st_sel == 1 || st_sel == 6,
        };
        let filtered = filter_tasks(&all_items, &query);
        if let Some(lbl) = &self.task_ui.list_summary_lbl {
            let txt = format!("{} / {}", filtered.len(), all_items.len());
            lbl.set_text(cx, &txt);
        }
        if let Some(lbl) = &self.task_ui.local_grouped_lbl {
            let grouped = format_local_grouped_summary(
                &filtered,
                s,
                self.cloud_session.current_subject(),
                self.en,
            );
            lbl.set_text(cx, &grouped);
        }

        // Sync project selector in Cloud tab
        if let Some(pk) = &self.task_ui.cloud_project_pick {
            let sig = format!(
                "{}:{}",
                self.en,
                self.cloud_session
                    .projects
                    .iter()
                    .map(|p| p.project_id.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            );
            if sig != self.task_ui.cloud_project_sig {
                self.task_ui.cloud_project_sig = sig;
                let mut ids = vec!["__all__".to_string()];
                let mut labels = vec![self.tr("全部项目", "All Projects").to_string()];
                for p in &self.cloud_session.projects {
                    ids.push(p.project_id.clone());
                    let raw = if p.name.trim().is_empty() {
                        p.project_id.as_str()
                    } else {
                        p.name.trim()
                    };
                    labels.push(style::truncate_display_units(raw, 16));
                }
                self.task_ui.cloud_project_ids = ids;
                pk.as_drop_down().set_labels(cx, labels);
                let sel_idx = if self.task_ui.cloud_project.is_empty() {
                    0
                } else {
                    self.task_ui
                        .cloud_project_ids
                        .iter()
                        .position(|id| id == &self.task_ui.cloud_project)
                        .unwrap_or(0)
                };
                pk.as_drop_down().set_selected_item(cx, sel_idx);
            }
        }

        // Sync upload-local-task modal pickers
        if let Some(up_task_pk) = &self.task_ui.upload_task_pick {
            let locals: Vec<&TaskDefinition> = s
                .resources
                .tasks
                .values()
                .filter(|t| {
                    extract_task_spec(t)
                        .is_none_or(|sp| sp.source.kind() == TaskSourceKind::Local)
                })
                .collect();
            let sig = locals
                .iter()
                .map(|t| t.meta.reference.key())
                .collect::<Vec<_>>()
                .join(",");
            if sig != self.task_ui.upload_task_sig {
                self.task_ui.upload_task_sig = sig;
                self.task_ui.upload_candidate_refs =
                    locals.iter().map(|t| t.meta.reference.clone()).collect();
                let labels: Vec<String> = if locals.is_empty() {
                    vec![self.tr("（无本地任务）", "(No local tasks)").into()]
                } else {
                    locals
                        .iter()
                        .map(|t| {
                            style::truncate_display_units(
                                &format!("{} · {}", t.meta.name, t.meta.reference.key()),
                                26,
                            )
                        })
                        .collect()
                };
                up_task_pk.as_drop_down().set_labels(cx, labels);
                up_task_pk.as_drop_down().set_selected_item(cx, 0);
            }
        }
        if let Some(up_proj_pk) = &self.task_ui.upload_project_pick {
            let sig = format!(
                "up:{}:{}",
                self.en,
                self.cloud_session
                    .projects
                    .iter()
                    .map(|p| p.project_id.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            );
            if sig != self.task_ui.upload_project_sig {
                self.task_ui.upload_project_sig = sig;
                let labels: Vec<String> = if self.cloud_session.projects.is_empty() {
                    vec![self.tr("（请先在全局设置登录以拉取项目）", "(Sign in via Global Settings)").into()]
                } else {
                    self.cloud_session
                        .projects
                        .iter()
                        .map(|p| {
                            style::truncate_display_units(
                                &format!("{} ({})", p.name, p.project_id),
                                34,
                            )
                        })
                        .collect()
                };
                up_proj_pk.as_drop_down().set_labels(cx, labels);
                let up_idx = if self.task_ui.cloud_project.is_empty() {
                    0
                } else {
                    self.cloud_session
                        .projects
                        .iter()
                        .position(|p| p.project_id == self.task_ui.cloud_project)
                        .unwrap_or(0)
                };
                up_proj_pk.as_drop_down().set_selected_item(cx, up_idx);
            }
        }

        // Sync selected task editor metadata
        let sel_task = self
            .selected(Kind::Task)
            .and_then(|r| s.resources.tasks.get(&r.key()))
            .cloned();
        if let Some(ref task) = sel_task {
            let key = task.meta.reference.key();
            if self.task_ui.active_task_key_loaded.as_deref() != Some(&key) {
                self.task_ui.active_task_key_loaded = Some(key);
                if let Some(sp) = extract_task_spec(task) {
                    self.task_ui.active_provenance = sp.provenance_mode;
                    self.task_ui.active_target_episodes = sp.target_episodes;
                    self.task_ui.active_steps_draft = sp.atomic_steps;
                    if let Some(inp) = &self.task_ui.target_ep_input {
                        inp.set_text(cx, &sp.target_episodes.to_string());
                    }
                    if let Some(inp) = &self.task_ui.init_desc_input {
                        inp.set_text(cx, &sp.initial_state_desc);
                    }
                    if let Some(pk) = &self.task_ui.prov_pick {
                        pk.as_drop_down().set_selected_item(
                            cx,
                            if sp.provenance_mode == EnvironmentMode::Real {
                                1
                            } else {
                                0
                            },
                        );
                    }
                }
            }
            let eff = self.effective_task_state(s, task);
            let tone = match eff {
                TaskLifecycleState::Draft => 0u8,
                TaskLifecycleState::Collecting | TaskLifecycleState::Curating => 1u8,
                TaskLifecycleState::Frozen => 2u8,
                TaskLifecycleState::Archived => 3u8,
            };
            if let Some(b) = &self.task_ui.status_banner {
                let lock_note = if eff == TaskLifecycleState::Frozen {
                    self.tr(" · 已被引用永久冻结，请派生新版本", " · Frozen; fork v(N+1)")
                } else if eff == TaskLifecycleState::Archived {
                    self.tr(" · 已归档，阻断新采集/锁定发布版", " · Archived")
                } else if eff.contract_locked() {
                    self.tr(" · 场景/本体/来源已锁定", " · Contract locked")
                } else {
                    self.tr(" · 可自由编辑", " · Editable draft")
                };
                let badge = source_badge(task, self.en);
                style::set_banner_tone(
                    cx,
                    b,
                    &format!(
                        "{badge} {} · {}{lock_note}",
                        task.meta.reference.key(),
                        eff.label(self.en)
                    ),
                    light,
                    tone,
                );
            }
            if let Some(lbl) = &self.task_ui.contract_lbl {
                let summary = profile_contract_summary(&task.contract.robot_profile, self.en);
                lbl.set_visible(cx, !summary.is_empty());
                lbl.set_text(cx, &summary);
            }
            if let Some(cb) = &self.task_ui.capability_banner {
                let notice =
                    crate::closed_loop::RobotProfileId::from_profile_id(&task.contract.robot_profile)
                        .and_then(|r| {
                            r.capability_notice(if self.en {
                                dorobot_studio_core::i18n::Language::English
                            } else {
                                dorobot_studio_core::i18n::Language::Chinese
                            })
                        });
                cb.set_visible(cx, notice.is_some());
                if let Some(msg) = notice {
                    style::set_banner_tone(cx, cb, msg, light, 2u8);
                }
            }
            if let Some(b) = &self.task_ui.btn_enter_capture {
                b.as_button()
                    .set_enabled(cx, eff != TaskLifecycleState::Archived);
            }
        } else {
            if let Some(lbl) = &self.task_ui.contract_lbl {
                lbl.set_visible(cx, false);
            }
            if let Some(b) = &self.task_ui.status_banner {
                style::set_banner_tone(
                    cx,
                    b,
                    self.tr(
                        "新建草稿任务（保存后可一键进入采集）",
                        "New Draft Task (save to enter capture)",
                    ),
                    light,
                    0u8,
                );
            }
        }

        let step_count = self.task_ui.active_steps_draft.len();
        if let Some(toggle) = &self.task_ui.stage_tags_toggle {
            let arrow = if self.task_ui.stage_tags_open { "▾" } else { "▸" };
            let txt = if step_count == 0 {
                if self.en {
                    format!("{arrow} Stage Tags (Optional · none)")
                } else {
                    format!("{arrow} 阶段打标（可选 · 未设置）")
                }
            } else if self.en {
                format!("{arrow} Stage Tags (Optional · {step_count} steps)")
            } else {
                format!("{arrow} 阶段打标（可选 · {step_count} 步）")
            };
            toggle.set_text(cx, &txt);
        }
        if let Some(lbl) = &self.task_ui.steps_preview_lbl {
            let show_preview = self.task_ui.stage_tags_open || step_count > 0;
            lbl.set_visible(cx, show_preview);
            if step_count == 0 {
                lbl.set_text(
                    cx,
                    self.tr("未设置（可选，自由采集）", "None (optional free capture)"),
                );
            } else {
                let line = self
                    .task_ui
                    .active_steps_draft
                    .iter()
                    .enumerate()
                    .map(|(i, st)| format!("[{}] {} ({:.1}s)", i + 1, st.display, st.expected_sec))
                    .collect::<Vec<_>>()
                    .join(" → ");
                lbl.set_text(cx, &format!("{}: {line}", self.tr("已选步骤", "Selected steps")));
            }
        }

        // Sync Cloud status banner & busy buttons.
        // G02 / G26: fixed 36px always-visible slot prevents buttons jumping when validation text appears.
        let busy = self.task_ui.cloud_in_flight.is_some();
        if let Some(b) = &self.task_ui.cloud_status_banner {
            b.set_visible(cx, true);
            let show_msg = !self.task_ui.cloud_status_text.is_empty()
                && (busy || self.task_ui.cloud_status_tone >= 2);
            let localized_msg;
            let (msg, tone) = if show_msg {
                localized_msg = style::localize_cloud_error(&self.task_ui.cloud_status_text, self.en);
                (localized_msg.as_str(), self.task_ui.cloud_status_tone)
            } else {
                ("", 0u8)
            };
            style::set_banner_tone(cx, b, msg, light, tone);
        }
        for slot in [
            &self.task_ui.btn_refresh_cloud,
            &self.task_ui.btn_claim_selected,
            &self.task_ui.btn_unclaim_selected,
            &self.task_ui.btn_edit_cloud_task,
            &self.task_ui.btn_mark_completed,
            &self.task_ui.btn_takedown,
            &self.task_ui.btn_relist_task,
            &self.task_ui.btn_delete_cloud_task,
            &self.task_ui.btn_proj_create,
            &self.task_ui.btn_proj_update,
            &self.task_ui.btn_proj_archive,
            &self.task_ui.btn_proj_delete,
            &self.task_ui.btn_upload_confirm,
        ] {
            if let Some(btn) = slot {
                btn.as_button().set_enabled(cx, !busy);
            }
        }
        self.sync_cloud_subform_modal(cx);

        // Cloud task visual card list & hidden DropDown sync (G16/G17/G18)
        let cards_sig = format!(
            "{}:{}:{}:{}:{}",
            self.en,
            self.task_ui.cloud_task_selected,
            light,
            s.resources.scenes.len(),
            self.task_ui
                .cloud_tasks
                .iter()
                .map(|t| format!(
                    "{}@{}#{}={}/{}",
                    t.task_id,
                    t.status,
                    t.revision.unwrap_or(0),
                    t.completed_episodes,
                    t.target_episodes
                ))
                .collect::<Vec<_>>()
                .join(",")
        );
        if cards_sig != self.task_ui.cloud_tasks_sig {
            self.task_ui.cloud_tasks_sig = cards_sig;
            if let Some(pk) = &self.task_ui.cloud_task_pick {
                let labels: Vec<String> = if self.task_ui.cloud_tasks.is_empty() {
                    vec![self.tr("（无云端任务，请点击刷新列表）", "(No Cloud tasks; click Refresh)").into()]
                } else {
                    self.task_ui
                        .cloud_tasks
                        .iter()
                        .map(|t| {
                            let badge = match_badge(&match_cloud_task_scene(&s.resources, &t.task), self.en);
                            format!("{badge} {} · {} [{}]", t.task_id, t.project, t.status)
                        })
                        .collect()
                };
                pk.as_drop_down().set_labels(cx, labels);
                let idx = self
                    .task_ui
                    .cloud_task_selected
                    .min(self.task_ui.cloud_tasks.len().saturating_sub(1));
                pk.as_drop_down().set_selected_item(cx, idx);
            }
            if let Some(box_w) = self.task_ui.cloud_task_cards_box.clone() {
                if let Some(mut v) = box_w.borrow_mut::<View>() {
                    v.children.clear();
                }
                self.task_ui.cloud_task_card_select_btns.clear();
                if self.task_ui.cloud_tasks.is_empty() {
                    Self::label(
                        cx,
                        &box_w,
                        "task_cloud_cards_empty",
                        self.tr("（无云端任务，请点击刷新列表）", "(No Cloud tasks; click Refresh)"),
                        true,
                    );
                } else {
                    for (i, ct) in self.task_ui.cloud_tasks.iter().enumerate() {
                        let is_sel = i == self.task_ui.cloud_task_selected;
                        let card = t_card(cx);
                        let match_b = match_badge(&match_cloud_task_scene(&s.resources, &ct.task), self.en);
                        let pub_by = ct.created_by.as_deref().unwrap_or("—");
                        let asg = ct.assignee.as_deref().unwrap_or("—");
                        let btn = t_card_select_btn(
                            cx,
                            &format!(
                                "{} {}",
                                if is_sel { "●" } else { "○" },
                                style::truncate_display_units(&ct.task_id, 26),
                            ),
                            is_sel,
                        );
                        Self::append(cx, &card, &format!("task_cloud_card_sel_{i}"), btn.clone());
                        Self::label(
                            cx,
                            &card,
                            &format!("task_cloud_card_meta_{i}"),
                            &format!(
                                "[{}] · {}/{} ep · {} · {}: {pub_by} → {}: {asg} · {match_b} {} · {}",
                                style::localize_cloud_status_label(&ct.status, self.en),
                                ct.completed_episodes,
                                ct.target_episodes,
                                fmt_cloud_revision(ct.revision, self.en),
                                self.tr("发布", "By"),
                                self.tr("领取", "Assignee"),
                                ct.project,
                                ct.scene,
                            ),
                            true,
                        );
                        Self::append(cx, &box_w, &format!("task_cloud_card_{i}"), card.clone());
                        style::apply_theme(cx, &card, light);
                        let mut cbg = card;
                        if light {
                            if is_sel {
                                script_apply_eval!(cx, cbg, {draw_bg+:{color:#xEDF3FC border_color:#x2557A7}});
                            } else {
                                script_apply_eval!(cx, cbg, {draw_bg+:{color:#xF4F6F9 border_color:#xC4CCD6}});
                            }
                        } else if is_sel {
                            script_apply_eval!(cx, cbg, {draw_bg+:{color:#x223044 border_color:#x4D8CE8}});
                        } else {
                            script_apply_eval!(cx, cbg, {draw_bg+:{color:#x252A32 border_color:#x4A5464}});
                        }
                        let mut bw = btn.clone();
                        let on_v = if is_sel { 1.0f64 } else { 0.0 };
                        script_apply_eval!(cx, bw, {draw_bg+:{on:#(on_v)} draw_text+:{on:#(on_v)}});
                        self.task_ui.cloud_task_card_select_btns.push((btn, i));
                    }
                }
                cx.widget_tree_mark_dirty(box_w.widget_uid());
                box_w.redraw(cx);
            }
        }
        if let Some(lbl) = &self.task_ui.cloud_task_detail_lbl {
            let idx = self
                .task_ui
                .cloud_task_selected
                .min(self.task_ui.cloud_tasks.len().saturating_sub(1));
            self.task_ui.cloud_task_selected = idx;
            if let Some(ct) = self.task_ui.cloud_tasks.get(idx) {
                let outcome = match_cloud_task_scene(&s.resources, &ct.task);
                let badge = match_badge(&outcome, self.en);
                let pub_by = ct.created_by.as_deref().unwrap_or("—");
                let asg = ct.assignee.as_deref().unwrap_or("—");
                let rev = fmt_cloud_revision(ct.revision, self.en);
                let own_warn = if self.cloud_session.is_own_task(ct.created_by.as_deref()) {
                    format!(" · {}", self_claim_forbidden_copy(self.en))
                } else {
                    String::new()
                };
                lbl.set_text(
                    cx,
                    &format!(
                        "{badge} {} | {}: {pub_by} | {}: {asg} | {rev} | ep={}/{}{own_warn}",
                        ct.task_id,
                        self.tr("发布人", "Publisher"),
                        self.tr("领取人", "Assignee"),
                        ct.completed_episodes,
                        ct.target_episodes,
                    ),
                );
            } else {
                lbl.set_text(
                    cx,
                    self.tr("尚未加载云端任务", "No Cloud task selected"),
                );
            }
        }
        if let Some(mb) = &self.task_ui.materialize_banner {
            mb.set_visible(cx, self.task_ui.pending_materialization.is_some());
            if let Some(ref p) = self.task_ui.pending_materialization {
                style::set_banner_tone(cx, mb, &p.summary, light, 2u8);
            }
        }
        if let Some(btn) = &self.task_ui.btn_confirm_materialize {
            btn.set_visible(cx, self.task_ui.pending_materialization.is_some());
        }
        self.apply_task_view_visibility(cx);
    }

    pub(super) fn attach_task_spec_on_save(
        &self,
        s: &RoboticsSnapshot,
        scene: &ResourceRef,
        configuration: &mut Value,
        meta: &ResourceMeta,
    ) -> Result<(), String> {
        let Some(scene_def) = s.resources.scenes.get(&scene.key()) else {
            return Ok(());
        };
        let target_ep = self
            .task_ui
            .target_ep_input
            .as_ref()
            .and_then(|w| w.text().trim().parse::<u32>().ok())
            .unwrap_or(self.task_ui.active_target_episodes.max(1));
        let prov = if self
            .task_ui
            .prov_pick
            .as_ref()
            .map(|w| w.as_drop_down().selected_item())
            == Some(1)
        {
            EnvironmentMode::Real
        } else {
            EnvironmentMode::Sim
        };
        let init_desc = self
            .task_ui
            .init_desc_input
            .as_ref()
            .map(|w| w.text().trim().to_string())
            .unwrap_or_default();
        let steps = self.task_ui.active_steps_draft.clone();
        let existing_task = s.resources.tasks.values().find(|t| {
            t.meta.reference.id == meta.reference.id
                && t.meta.reference.version == meta.reference.version
        });
        let mut spec = TaskLifecycleSpec::new(
            scene_def.contract.robot_profile.clone(),
            scene_def.principal_device.key(),
            prov,
            target_ep,
            steps,
        );
        spec.initial_state_desc = init_desc;
        if let Some(device_def) = s.resources.devices.get(&scene_def.principal_device.key()) {
            spec.scene_binding = Some(build_standard_scene_binding(scene_def, device_def));
        }
        if let Some(ex) = existing_task {
            if let Some(old_sp) = extract_task_spec(ex) {
                spec.source = old_sp.source;
                spec.project = old_sp.project;
            }
            let eff = self.effective_task_state(s, ex);
            let mut candidate = ex.clone();
            candidate.scene = scene.clone();
            candidate.contract = scene_def.contract.clone();
            embed_task_spec(&mut candidate.configuration, &spec)?;
            validate_task_mutation(ex, &candidate, eff)?;
        }
        if configuration.is_object() && is_known_task_profile(&spec.canonical_profile_id) {
            embed_task_spec(configuration, &spec)?;
        }
        Ok(())
    }

    pub(super) fn handle_task_ui_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
    ) -> bool {
        if self.section != Section::Task {
            return false;
        }
        if t_clicked(&self.task_ui.hub_btn_tab_local, actions) {
            self.task_ui.list_tab = TaskListTab::Local;
            self.task_ui.inspected_hub_item = None;
            self.task_ui.hub_insp_sig.clear();
            self.task_ui.hub_local_sig.clear();
            self.sync_task_hub_master_detail(cx, s);
            return true;
        }
        if t_clicked(&self.task_ui.hub_btn_tab_cloud, actions) {
            self.task_ui.list_tab = TaskListTab::Cloud;
            self.task_ui.inspected_hub_item = None;
            self.task_ui.hub_insp_sig.clear();
            self.task_ui.hub_cloud_sig.clear();
            self.sync_task_hub_master_detail(cx, s);
            return true;
        }
        if t_clicked(&self.task_ui.hub_btn_cloud_proj_modal, actions) {
            self.task_ui.proj_panel_open = true;
            self.task_ui.cloud_edit_open = false;
            self.task_ui.upload_modal_open = false;
            self.sync_cloud_subform_modal(cx);
            self.root.redraw(cx);
            return true;
        }
        if t_clicked(&self.task_ui.hub_btn_cloud_publish_modal, actions) {
            self.task_ui.upload_modal_open = true;
            self.task_ui.proj_panel_open = false;
            self.task_ui.cloud_edit_open = false;
            self.sync_cloud_subform_modal(cx);
            self.root.redraw(cx);
            return true;
        }
        if t_clicked(&self.task_ui.hub_insp_close_btn, actions) {
            self.task_ui.inspected_hub_item = None;
            self.task_ui.hub_insp_sig.clear();
            self.task_ui.hub_local_sig.clear();
            self.task_ui.hub_cloud_sig.clear();
            self.sync_task_hub_master_detail(cx, s);
            return true;
        }
        if let Some(tref) = self
            .task_ui
            .hub_local_inspect_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .map(|(_, r)| r.clone())
        {
            self.task_ui.inspected_hub_item = Some(InspectedHubTask::Local(tref));
            self.task_ui.hub_insp_sig.clear();
            self.task_ui.hub_local_sig.clear();
            self.sync_task_hub_master_detail(cx, s);
            return true;
        }
        if let Some(cid) = self
            .task_ui
            .hub_cloud_inspect_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .map(|(_, id)| id.clone())
        {
            if let Some(idx) = self.task_ui.cloud_tasks.iter().position(|t| t.task_id == cid) {
                self.task_ui.cloud_task_selected = idx;
            }
            self.task_ui.inspected_hub_item = Some(InspectedHubTask::Cloud(cid));
            self.task_ui.hub_insp_sig.clear();
            self.task_ui.hub_cloud_sig.clear();
            self.sync_task_hub_master_detail(cx, s);
            return true;
        }
        if t_clicked(&self.task_ui.hub_insp_local_open_btn, actions) {
            if let Some(InspectedHubTask::Local(tref)) = self.task_ui.inspected_hub_item.clone() {
                self.selections.insert(Kind::Task, tref.clone());
                if let Some(t) = s.resources.tasks.get(&tref.key()) {
                    self.selections.insert(Kind::Scene, t.scene.clone());
                    if let Some(sc) = s.resources.scenes.get(&t.scene.key()) {
                        self.selections.insert(Kind::Device, sc.principal_device.clone());
                    }
                }
                self.task_scoped_mode = true;
                self.task_ui.hub_mode = TaskHubMode::TaskWorkspace(tref);
                self.task_ui.hub_ws_sig.clear();
                self.build_steps(cx);
                self.sync_task_hub_master_detail(cx, s);
                return true;
            }
        }
        if t_clicked(&self.task_ui.hub_insp_local_edit_btn, actions) {
            if let Some(InspectedHubTask::Local(tref)) = self.task_ui.inspected_hub_item.clone() {
                self.open_local_task_editor_modal(cx, s, Some(tref));
                return true;
            }
        }
        if t_clicked(&self.task_ui.hub_insp_local_cap_btn, actions) {
            if let Some(InspectedHubTask::Local(tref)) = self.task_ui.inspected_hub_item.clone() {
                self.selections.insert(Kind::Task, tref);
                self.task_scoped_mode = true;
                self.switch(cx, s, Section::Capture);
                return true;
            }
        }
        if t_clicked(&self.task_ui.hub_insp_local_del_btn, actions) {
            if let Some(InspectedHubTask::Local(tref)) = self.task_ui.inspected_hub_item.clone() {
                backend.dispatch(Intent::Robotics(RoboticsIntent::DeleteTask { task: tref }));
                self.task_ui.inspected_hub_item = None;
                self.task_ui.hub_local_sig.clear();
                return true;
            }
        }
        if t_clicked(&self.task_ui.hub_insp_cloud_claim_btn, actions) {
            if let Some(InspectedHubTask::Cloud(cid)) = self.task_ui.inspected_hub_item.clone() {
                let _ = self.begin_claim_task(cx, &cid, false);
                return true;
            }
        }
        if t_clicked(&self.task_ui.hub_insp_cloud_unclaim_btn, actions) {
            let _ = self.begin_unclaim_cloud_task(cx);
            return true;
        }
        if t_clicked(&self.task_ui.hub_insp_cloud_edit_btn, actions) {
            if let Some(InspectedHubTask::Cloud(cid)) = self.task_ui.inspected_hub_item.clone() {
                if let Some(ct) = self.task_ui.cloud_tasks.iter().find(|t| t.task_id == cid).cloned() {
                    if let Some(w) = &self.task_ui.cloud_edit_scene_input {
                        w.set_text(cx, &ct.scene);
                    }
                    if let Some(w) = &self.task_ui.cloud_edit_ep_input {
                        w.set_text(cx, &ct.target_episodes.to_string());
                    }
                    if let Some(w) = &self.task_ui.cloud_edit_desc_input {
                        w.set_text(cx, &ct.initial_state_desc);
                    }
                }
            }
            self.task_ui.cloud_edit_open = true;
            self.task_ui.proj_panel_open = false;
            self.task_ui.upload_modal_open = false;
            self.sync_cloud_subform_modal(cx);
            self.root.redraw(cx);
            return true;
        }
        if t_clicked(&self.task_ui.hub_insp_cloud_takedown_btn, actions) {
            let _ = self.begin_update_cloud_task_status(cx, "CANCELLED");
            return true;
        }
        if t_clicked(&self.task_ui.hub_insp_cloud_relist_btn, actions) {
            let _ = self.begin_update_cloud_task_status(cx, "PENDING");
            return true;
        }
        if t_clicked(&self.task_ui.hub_insp_cloud_complete_btn, actions) {
            let _ = self.begin_update_cloud_task_status(cx, "COMPLETED");
            return true;
        }
        if t_clicked(&self.task_ui.hub_insp_cloud_del_btn, actions) {
            if let Some(InspectedHubTask::Cloud(cid)) = self.task_ui.inspected_hub_item.clone() {
                self.task_ui.pending_delete = Some(PendingTaskDelete::Cloud { task_id: cid.clone() });
                self.confirmation = None;
                self.root
                    .label(cx, ids!(robotics_confirm_title))
                    .set_text(cx, self.tr("确认删除云端任务", "Confirm Cloud Task Delete"));
                self.root.label(cx, ids!(robotics_confirm_message)).set_text(
                    cx,
                    &if self.en {
                        format!("Delete Cloud task {cid} permanently? This cannot be undone.")
                    } else {
                        format!("确认删除云端任务 {cid}？此操作不可撤销。")
                    },
                );
                self.root
                    .widget(cx, ids!(robotics_confirm_accept))
                    .set_visible(cx, true);
                self.root
                    .button(cx, ids!(robotics_confirm_cancel))
                    .set_text(cx, self.tr("取消", "Cancel"));
                self.root.modal(cx, ids!(robotics_confirm)).open(cx);
                self.root.redraw(cx);
                return true;
            }
        }
        if t_clicked(&self.task_ui.hub_btn_new_task, actions) {
            self.open_local_task_editor_modal(cx, s, None);
            return true;
        }
        if t_clicked(&self.task_ui.hub_btn_open_data_lib, actions) {
            self.switch(cx, s, Section::Data);
            return true;
        }
        if t_clicked(&self.task_ui.hub_btn_open_model_lib, actions) {
            self.switch(cx, s, Section::Models);
            return true;
        }
        if t_clicked(&self.task_ui.hub_btn_refresh_cloud, actions) {
            if let Err(err) = self.refresh_cloud_tasks(cx) {
                self.task_ui.set_cloud_status(err.clone(), 3);
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if self
            .task_ui
            .hub_cloud_open_mgr_btns
            .iter()
            .any(|b| b.as_button().clicked(actions))
        {
            self.task_ui.hub_mode = TaskHubMode::TaskEditor;
            self.task_ui.sub_view = TaskSubView::List;
            self.task_ui.list_tab = TaskListTab::Cloud;
            self.apply_task_view_visibility(cx);
            self.apply_master_list_visibility(cx);
            return true;
        }
        if let Some(tref) = self
            .task_ui
            .hub_local_open_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .map(|(_, r)| r.clone())
        {
            self.selections.insert(Kind::Task, tref.clone());
            if let Some(t) = s.resources.tasks.get(&tref.key()) {
                self.selections.insert(Kind::Scene, t.scene.clone());
                if let Some(sc) = s.resources.scenes.get(&t.scene.key()) {
                    self.selections.insert(Kind::Device, sc.principal_device.clone());
                }
            }
            self.task_scoped_mode = true;
            self.task_ui.hub_mode = TaskHubMode::TaskWorkspace(tref);
            self.task_ui.hub_ws_sig.clear();
            self.build_steps(cx);
            self.sync_task_hub_master_detail(cx, s);
            return true;
        }
        if let Some(tref) = self
            .task_ui
            .hub_local_edit_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .map(|(_, r)| r.clone())
        {
            self.selections.insert(Kind::Task, tref.clone());
            self.open_local_task_editor_modal(cx, s, Some(tref));
            return true;
        }
        if let Some(tref) = self
            .task_ui
            .hub_local_cap_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .map(|(_, r)| r.clone())
        {
            self.selections.insert(Kind::Task, tref);
            self.task_scoped_mode = true;
            self.switch(cx, s, Section::Capture);
            return true;
        }
        if t_clicked(&self.task_ui.hub_ws_btn_back, actions) {
            self.task_scoped_mode = false;
            self.task_ui.hub_mode = TaskHubMode::TaskList;
            self.task_ui.hub_local_sig.clear();
            self.build_steps(cx);
            self.sync_task_hub_master_detail(cx, s);
            return true;
        }
        if t_clicked(&self.task_ui.hub_ws_btn_capture, actions) {
            self.task_scoped_mode = true;
            self.switch(cx, s, Section::Capture);
            return true;
        }
        if t_clicked(&self.task_ui.hub_ws_btn_train, actions) {
            self.task_scoped_mode = true;
            self.switch(cx, s, Section::Train);
            return true;
        }
        if t_clicked(&self.task_ui.hub_ws_btn_rl, actions) {
            self.task_scoped_mode = false;
            self.switch(cx, s, Section::Rl);
            return true;
        }
        if t_clicked(&self.task_ui.hub_ws_btn_edit, actions) {
            let tref = self.selected(Kind::Task);
            self.open_local_task_editor_modal(cx, s, tref);
            return true;
        }
        if t_clicked(&self.task_ui.hub_ws_btn_scene, actions) {
            if let (Some(sc_ref), Some(dev_ref)) = (
                self.selected(Kind::Scene),
                self.selected(Kind::Device),
            ) {
                select_robot_scene(Lab::Scene, sc_ref, dev_ref);
            }
            self.navigation = Some("robotics_scene_lab".into());
            return true;
        }
        if let Some(_ds_id) = self
            .task_ui
            .hub_ws_data_open_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .map(|(_, id)| id.clone())
        {
            self.switch(cx, s, Section::Data);
            return true;
        }
        if let Some(mref) = self
            .task_ui
            .hub_ws_model_open_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .map(|(_, r)| r.clone())
        {
            self.selections.insert(Kind::Model, mref);
            self.switch(cx, s, Section::Models);
            return true;
        }
        if t_clicked(&self.task_ui.btn_view_list, actions) {
            self.switch_task_sub_view(cx, TaskSubView::List);
            return true;
        }
        if t_clicked(&self.task_ui.btn_view_editor, actions) {
            self.switch_task_sub_view(cx, TaskSubView::Editor);
            return true;
        }
        if t_clicked(&self.task_ui.btn_tab_local, actions) {
            self.switch_task_list_tab(cx, TaskListTab::Local);
            return true;
        }
        if t_clicked(&self.task_ui.btn_tab_cloud, actions) {
            self.switch_task_list_tab(cx, TaskListTab::Cloud);
            if self.cloud_session.projects.is_empty() && !self.cloud_session.active_token.is_empty() {
                let _ = self.refresh_cloud_projects(cx);
            }
            return true;
        }
        if t_clicked(&self.task_ui.btn_open_upload_modal, actions) {
            self.task_ui.upload_modal_open = true;
            self.task_ui.proj_panel_open = false;
            self.task_ui.cloud_edit_open = false;
            self.sync_cloud_subform_modal(cx);
            self.root.redraw(cx);
            return true;
        }
        if t_clicked(&self.task_ui.btn_upload_cancel, actions) {
            self.task_ui.upload_modal_open = false;
            self.sync_cloud_subform_modal(cx);
            self.root.redraw(cx);
            return true;
        }
        if t_clicked(&self.task_ui.btn_upload_confirm, actions) {
            let t_idx = self
                .task_ui
                .upload_task_pick
                .as_ref()
                .map(|w| w.as_drop_down().selected_item())
                .unwrap_or(0);
            let p_idx = self
                .task_ui
                .upload_project_pick
                .as_ref()
                .map(|w| w.as_drop_down().selected_item())
                .unwrap_or(0);
            let task_ref = self.task_ui.upload_candidate_refs.get(t_idx).cloned();
            let proj_id = self
                .cloud_session
                .projects
                .get(p_idx)
                .map(|p| p.project_id.clone())
                .unwrap_or_default();
            match task_ref {
                Some(tref) => {
                    if let Err(err) = self.begin_publish_task_for(cx, s, &tref, &proj_id) {
                        self.task_ui.set_cloud_status(err.clone(), 3);
                        self.notice = err;
                        self.notice_error = true;
                    }
                }
                None => {
                    let msg = self
                        .tr("没有可上传的本地任务", "No local task available to upload")
                        .to_string();
                    self.task_ui.set_cloud_status(msg.clone(), 3);
                    self.notice = msg;
                    self.notice_error = true;
                }
            }
            return true;
        }
        if let Some(pk) = &self.task_ui.cloud_project_pick {
            if let Some(idx) = pk.as_drop_down().changed(actions) {
                let next = self
                    .task_ui
                    .cloud_project_ids
                    .get(idx)
                    .cloned()
                    .unwrap_or_default();
                self.task_ui.cloud_project = if next == "__all__" { String::new() } else { next };
                return true;
            }
        }
        if t_clicked(&self.task_ui.btn_refresh_cloud, actions) {
            if let Err(err) = self.refresh_cloud_tasks(cx) {
                self.task_ui.set_cloud_status(err.clone(), 3);
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if t_clicked(&self.task_ui.btn_toggle_proj_panel, actions) {
            self.task_ui.proj_panel_open = !self.task_ui.proj_panel_open;
            if self.task_ui.proj_panel_open {
                self.task_ui.cloud_edit_open = false;
                self.task_ui.upload_modal_open = false;
            }
            self.sync_cloud_subform_modal(cx);
            self.root.redraw(cx);
            return true;
        }
        for (btn, op, arch_toggle) in [
            (&self.task_ui.btn_proj_create.clone(), "proj_create", false),
            (&self.task_ui.btn_proj_update.clone(), "proj_update", false),
            (&self.task_ui.btn_proj_archive.clone(), "proj_update", true),
            (&self.task_ui.btn_proj_delete.clone(), "proj_delete", false),
        ] {
            if t_clicked(btn, actions) {
                let pid = self
                    .task_ui
                    .proj_id_input
                    .as_ref()
                    .map(|w| w.text())
                    .unwrap_or_default();
                let name = self
                    .task_ui
                    .proj_name_input
                    .as_ref()
                    .map(|w| w.text())
                    .unwrap_or_default();
                let desc = self
                    .task_ui
                    .proj_desc_input
                    .as_ref()
                    .map(|w| w.text())
                    .unwrap_or_default();
                if let Err(err) =
                    self.begin_cloud_project_action(cx, op, pid, name, desc, arch_toggle)
                {
                    self.task_ui.set_cloud_status(err.clone(), 3);
                    self.notice = err;
                    self.notice_error = true;
                }
                return true;
            }
        }
        if let Some(idx) = self
            .task_ui
            .cloud_task_card_select_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .map(|(_, i)| *i)
        {
            self.task_ui.cloud_task_selected = idx;
            self.task_ui.cloud_tasks_sig.clear();
            if let Some(pk) = &self.task_ui.cloud_task_pick {
                pk.as_drop_down().set_selected_item(cx, idx);
            }
            self.root.redraw(cx);
            return true;
        }
        if t_clicked(&self.task_ui.btn_claim_selected, actions) {
            let idx = self
                .task_ui
                .cloud_task_selected
                .min(self.task_ui.cloud_tasks.len().saturating_sub(1));
            self.task_ui.cloud_task_selected = idx;
            let tid = self
                .task_ui
                .cloud_tasks
                .get(idx)
                .map(|c| c.task_id.clone())
                .unwrap_or_default();
            if let Err(err) = self.begin_claim_task(cx, &tid, false) {
                self.task_ui.set_cloud_status(err.clone(), 3);
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if t_clicked(&self.task_ui.btn_unclaim_selected, actions) {
            if let Err(err) = self.begin_unclaim_cloud_task(cx) {
                self.task_ui.set_cloud_status(err.clone(), 3);
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if t_clicked(&self.task_ui.btn_edit_cloud_task, actions) {
            if let Some(ct) = self
                .task_ui
                .cloud_tasks
                .get(self.task_ui.cloud_task_selected)
                .cloned()
            {
                self.task_ui.cloud_edit_open = !self.task_ui.cloud_edit_open;
                if self.task_ui.cloud_edit_open {
                    self.task_ui.proj_panel_open = false;
                    self.task_ui.upload_modal_open = false;
                    if let Some(w) = &self.task_ui.cloud_edit_scene_input {
                        w.set_text(cx, &ct.scene);
                    }
                    if let Some(w) = &self.task_ui.cloud_edit_ep_input {
                        w.set_text(cx, &ct.target_episodes.to_string());
                    }
                    if let Some(w) = &self.task_ui.cloud_edit_desc_input {
                        w.set_text(cx, &ct.initial_state_desc);
                    }
                }
                self.sync_cloud_subform_modal(cx);
                self.root.redraw(cx);
            }
            return true;
        }
        if t_clicked(&self.task_ui.btn_cloud_edit_cancel, actions) {
            self.task_ui.cloud_edit_open = false;
            self.sync_cloud_subform_modal(cx);
            self.root.redraw(cx);
            return true;
        }
        if t_clicked(&self.task_ui.btn_cloud_edit_save, actions) {
            let scene = self
                .task_ui
                .cloud_edit_scene_input
                .as_ref()
                .map(|w| w.text())
                .unwrap_or_default();
            let ep = self
                .task_ui
                .cloud_edit_ep_input
                .as_ref()
                .and_then(|w| w.text().trim().parse::<u32>().ok());
            let desc = self
                .task_ui
                .cloud_edit_desc_input
                .as_ref()
                .map(|w| w.text())
                .unwrap_or_default();
            if let Err(err) = self.begin_patch_cloud_task_meta(cx, scene, ep, desc) {
                self.task_ui.set_cloud_status(err.clone(), 3);
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if t_clicked(&self.task_ui.btn_mark_completed, actions) {
            if let Err(err) = self.begin_update_cloud_task_status(cx, "COMPLETED") {
                self.task_ui.set_cloud_status(err.clone(), 3);
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if t_clicked(&self.task_ui.btn_takedown, actions) {
            if let Err(err) = self.begin_update_cloud_task_status(cx, "CANCELLED") {
                self.task_ui.set_cloud_status(err.clone(), 3);
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if t_clicked(&self.task_ui.btn_relist_task, actions) {
            if let Err(err) = self.begin_update_cloud_task_status(cx, "PENDING") {
                self.task_ui.set_cloud_status(err.clone(), 3);
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if t_clicked(&self.task_ui.btn_delete_cloud_task, actions) {
            let Some(ct) = self
                .task_ui
                .cloud_tasks
                .get(self.task_ui.cloud_task_selected)
                .cloned()
            else {
                let err = self
                    .tr("请先选择一个云端任务", "Select a Cloud task first")
                    .to_string();
                self.task_ui.set_cloud_status(err.clone(), 3);
                self.notice = err;
                self.notice_error = true;
                return true;
            };
            self.task_ui.pending_delete = Some(PendingTaskDelete::Cloud {
                task_id: ct.task_id.clone(),
            });
            self.confirmation = None;
            self.root
                .label(cx, ids!(robotics_confirm_title))
                .set_text(cx, self.tr("确认删除云端任务", "Confirm Cloud Task Delete"));
            self.root
                .label(cx, ids!(robotics_confirm_message))
                .set_text(
                    cx,
                    &if self.en {
                        format!(
                            "Delete Cloud task {} permanently? This cannot be undone.",
                            ct.task_id
                        )
                    } else {
                        format!("确认删除云端任务 {}？此操作不可撤销。", ct.task_id)
                    },
                );
            self.root
                .widget(cx, ids!(robotics_confirm_accept))
                .set_visible(cx, true);
            self.root
                .button(cx, ids!(robotics_confirm_cancel))
                .set_text(cx, self.tr("取消", "Cancel"));
            self.root.modal(cx, ids!(robotics_confirm)).open(cx);
            return true;
        }
        if t_clicked(&self.task_ui.btn_confirm_materialize, actions) {
            if let Err(err) = self.confirm_materialize(cx, backend, s) {
                self.task_ui.set_cloud_status(err.clone(), 3);
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if t_clicked(&self.task_ui.stage_tags_toggle, actions) {
            self.task_ui.stage_tags_open = !self.task_ui.stage_tags_open;
            if let Some(body) = &self.task_ui.stage_tags_body {
                body.set_visible(cx, self.task_ui.stage_tags_open);
            }
            self.root.redraw(cx);
            return true;
        }
        if t_clicked(&self.task_ui.btn_add_step, actions) {
            let raw = self
                .task_ui
                .custom_step_input
                .as_ref()
                .map(|w| w.text().trim().to_string())
                .unwrap_or_default();
            if raw.is_empty() {
                self.notice = self.tr("请输入阶段名称", "Enter a stage label").into();
                self.notice_error = true;
                return true;
            }
            let idx = self.task_ui.active_steps_draft.len() as u32;
            self.task_ui.active_steps_draft.push(AtomicStep {
                step_index: idx,
                label: slugify_task_name(&raw),
                display: raw,
                expected_sec: 3.0,
            });
            if let Some(inp) = &self.task_ui.custom_step_input {
                inp.set_text(cx, "");
            }
            self.notice = self
                .tr("已添加可选阶段（保存后生效）", "Added optional stage (save to persist)")
                .into();
            self.notice_error = false;
            self.root.redraw(cx);
            return true;
        }
        if t_clicked(&self.task_ui.btn_clear_steps, actions) {
            self.task_ui.active_steps_draft.clear();
            self.notice = self
                .tr("已清空可选阶段打标", "Cleared optional stage tags")
                .into();
            self.notice_error = false;
            self.root.redraw(cx);
            return true;
        }
        if t_clicked(&self.task_ui.btn_manage_scenes, actions) {
            if self.sections().contains(&Section::Scene) {
                self.return_section = Some(self.section);
                self.switch(cx, s, Section::Scene);
                self.inspect(cx, s);
            } else {
                self.navigation = Some("robotics_scene_lab".into());
            }
            return true;
        }
        for (btn, idx) in &self.task_ui.template_btns {
            if btn.as_button().clicked(actions) {
                if let Some((_, _, steps)) = preset_atomic_step_templates().into_iter().nth(*idx) {
                    self.task_ui.active_steps_draft = steps;
                    self.notice = self
                        .tr(
                            "已套用原子步骤模板（点击保存写入任务）",
                            "Applied atomic step template (save to persist)",
                        )
                        .into();
                    self.notice_error = false;
                    self.root.redraw(cx);
                    return true;
                }
            }
        }
        if t_clicked(&self.task_ui.btn_enter_capture, actions) {
            let (title, steps, target_ep, gate) = self.active_task_capture_params(s);
            if let Err(err) = gate {
                self.notice = err;
                self.notice_error = true;
                return true;
            }
            self.task_ui.active_target_episodes = target_ep;
            self.notice = if self.en {
                format!(
                    "Switched to Capture with task={title} ({} steps, target={target_ep} ep)",
                    steps.len()
                )
            } else {
                format!(
                    "已携任务参数切至采集页：{title}（{} 步 · 目标 {target_ep} 条）",
                    steps.len()
                )
            };
            self.notice_error = false;
            self.switch(cx, s, Section::Capture);
            return true;
        }
        if t_clicked(&self.task_ui.btn_fork_version, actions) {
            if let Some(task) = self
                .selected(Kind::Task)
                .and_then(|r| s.resources.tasks.get(&r.key()))
                .cloned()
            {
                let max_v = s
                    .resources
                    .tasks
                    .values()
                    .filter(|t| t.meta.reference.id == task.meta.reference.id)
                    .map(|t| t.meta.reference.version)
                    .max()
                    .unwrap_or(task.meta.reference.version);
                let forked = fork_next_version(&task, max_v + 1);
                let new_ref = forked.meta.reference.clone();
                backend.dispatch(Intent::Robotics(RoboticsIntent::SaveTask(forked)));
                self.notice = if self.en {
                    format!("Forked new Draft revision {}", new_ref.key())
                } else {
                    format!("已派生新草稿版本 {}", new_ref.key())
                };
                self.notice_error = false;
                self.root.redraw(cx);
            }
            return true;
        }
        if t_clicked(&self.task_ui.btn_delete_local_task, actions) {
            if let Some(task_ref) = self.selected(Kind::Task) {
                let blockers = local_task_deletion_blockers(s, &task_ref);
                if !blockers.is_empty() {
                    self.task_ui.pending_delete = None;
                    self.confirmation = None;
                    self.root
                        .label(cx, ids!(robotics_confirm_title))
                        .set_text(cx, self.tr("无法删除任务", "Cannot Delete Task"));
                    self.root
                        .label(cx, ids!(robotics_confirm_message))
                        .set_text(
                            cx,
                            &if self.en {
                                format!(
                                    "Task {} is referenced by: {}. Archive it instead.",
                                    task_ref.key(),
                                    blockers.join(", ")
                                )
                            } else {
                                format!(
                                    "任务 {} 仍被以下资源引用：{}。\n请改用归档，或先解除引用后再删除。",
                                    task_ref.key(),
                                    blockers.join("、")
                                )
                            },
                        );
                    self.root
                        .widget(cx, ids!(robotics_confirm_accept))
                        .set_visible(cx, false);
                    self.root
                        .button(cx, ids!(robotics_confirm_cancel))
                        .set_text(cx, self.tr("我知道了", "Got it"));
                    self.root.modal(cx, ids!(robotics_confirm)).open(cx);
                } else {
                    self.task_ui.pending_delete = Some(PendingTaskDelete::Local {
                        task_ref: task_ref.clone(),
                    });
                    self.confirmation = None;
                    self.root
                        .label(cx, ids!(robotics_confirm_title))
                        .set_text(cx, self.tr("确认删除本地任务", "Confirm Local Task Delete"));
                    self.root
                        .label(cx, ids!(robotics_confirm_message))
                        .set_text(
                            cx,
                            &if self.en {
                                format!("Delete local task {}? This cannot be undone.", task_ref.key())
                            } else {
                                format!("确认删除本地任务 {}？此操作不可撤销。", task_ref.key())
                            },
                        );
                    self.root
                        .widget(cx, ids!(robotics_confirm_accept))
                        .set_visible(cx, true);
                    self.root
                        .button(cx, ids!(robotics_confirm_cancel))
                        .set_text(cx, self.tr("取消", "Cancel"));
                    self.root.modal(cx, ids!(robotics_confirm)).open(cx);
                }
                self.root.redraw(cx);
            }
            return true;
        }
        if t_clicked(&self.task_ui.btn_toggle_archive, actions) {
            if let Some(mut task) = self
                .selected(Kind::Task)
                .and_then(|r| s.resources.tasks.get(&r.key()))
                .cloned()
            {
                let mut sp = extract_task_spec(&task).unwrap_or_else(|| {
                    TaskLifecycleSpec::new(
                        task.contract.robot_profile.clone(),
                        "",
                        EnvironmentMode::Sim,
                        20,
                        Vec::new(),
                    )
                });
                sp.archived = !sp.archived;
                sp.lifecycle_state = if sp.archived {
                    TaskLifecycleState::Archived
                } else {
                    TaskLifecycleState::Curating
                };
                if is_known_task_profile(&sp.canonical_profile_id)
                    && embed_task_spec(&mut task.configuration, &sp).is_ok()
                {
                    let archived_now = sp.archived;
                    backend.dispatch(Intent::Robotics(RoboticsIntent::SaveTask(task)));
                    self.notice = if archived_now {
                        self.tr(
                            "任务已归档（阻断新采集/锁定发布版）",
                            "Task archived (blocks new capture/release)",
                        )
                        .into()
                    } else {
                        self.tr("任务已解除归档", "Task restored from archive").into()
                    };
                    self.notice_error = false;
                    self.root.redraw(cx);
                }
            }
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_core::api::{
        mock::MockBackend, EvalState, HardwareState, LibraryState, PlaybackState, RecordState,
        Screen,
    };
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    struct TestBackend {
        inner: MockBackend,
        robotics: RoboticsSnapshot,
        intents: Vec<Intent>,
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

    fn setup_panel() -> (Cx, RoboticsPanel, TestBackend) {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            vm.capture_errors();
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            let p = RoboticsPanel::create(vm, Lab::Training);
            assert!(vm.take_errors().is_empty());
            p
        });
        // Isolate unit tests from developer's real cloud_auth.json
        panel.cloud_session = crate::cloud_settings::CloudSessionManager::default();
        let rt = Arc::new(Mutex::new(crate::plugin_runtime::MockPluginRuntime::default()));
        panel.set_runtime(crate::plugin_runtime::PluginRuntimeHandle::mock(rt));
        panel.section = Section::Task;
        let backend = TestBackend {
            inner: MockBackend::default(),
            robotics: RoboticsSnapshot::default(),
            intents: Vec::new(),
        };
        (cx, panel, backend)
    }

    fn wait_cloud_job(
        cx: &mut Cx,
        panel: &mut RoboticsPanel,
        backend: &mut TestBackend,
        s: &RoboticsSnapshot,
    ) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while panel.task_ui.cloud_in_flight.is_some() {
            panel.poll_cloud_job(cx, s);
            panel.flush_pending_task_intents(backend);
            if panel.task_ui.cloud_in_flight.is_some() {
                assert!(Instant::now() < deadline, "timed out waiting for cloud job");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn red_green_unsaved_draft_blocked_from_capture() {
        let (mut cx, mut panel, _backend) = setup_panel();
        let empty = RoboticsSnapshot::default();
        panel.build(&mut cx, &empty);
        let (title, _, _, gate) = panel.active_task_capture_params(&empty);
        assert!(gate.is_err(), "unsaved draft without scene must fail-closed");
        assert_ne!(title, "sim-vr-pick", "must never fall back to sim-vr-pick");

        assert!(
            !panel.sections().contains(&Section::Scene),
            "G52: Section::Scene moved out of Lab::Training to top-level Lab::Scene"
        );
        {
            let mut scene_panel = panel;
            scene_panel.lab = Lab::Scene;
            assert!(scene_panel.sections().contains(&Section::Scene));
            panel = scene_panel;
            panel.lab = Lab::Training;
        }
        assert!(panel.task_ui.btn_manage_scenes.is_some());
        assert!(panel.task_ui.stage_tags_toggle.is_some());
        assert!(!panel.task_ui.stage_tags_open, "stage tags start collapsed by default");
        assert!(panel.task_ui.active_steps_draft.is_empty());

        let mut seeded = RoboticsSnapshot::default();
        assert!(dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(
            &mut seeded.resources
        ));
        panel.selections.insert(
            Kind::Task,
            ResourceRef {
                id: "g1-dex1-sample-pick-task".into(),
                version: 1,
            },
        );
        let (t2, steps2, ep2, gate2) = panel.active_task_capture_params(&seeded);
        assert!(gate2.is_ok(), "unexpected gate err: {gate2:?}");
        assert_eq!(t2, "g1-dex1-sample-pick-task");
        assert!(steps2.is_empty());
        assert_eq!(ep2, 20);
    }

    #[test]
    fn task_center_separates_list_editor_local_cloud_tabs_and_enforces_project_upload() {
        let (mut cx, mut panel, mut backend) = setup_panel();
        assert!(dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(
            &mut backend.robotics.resources
        ));
        let snap = backend.robotics.clone();
        panel.build(&mut cx, &snap);

        // No M1/M2 jargon, no old 3-mode switcher, no Cloud URL/Token/Assignee in task panel
        assert!(panel.root.widget(&cx, ids!(task_lc_cloud_url)).is_empty());
        assert!(panel.root.widget(&cx, ids!(task_lc_cloud_token)).is_empty());
        assert!(panel.root.widget(&cx, ids!(task_lc_cloud_assignee)).is_empty());
        assert!(panel.root.widget(&cx, ids!(task_lc_btn_claim_published)).is_empty());
        assert!(panel.root.widget(&cx, ids!(robotics_btn_global_settings)).is_empty());
        assert!(!panel.root.label(&cx, ids!(task_lc_title)).text().contains("M1/M2"));
        assert!(!panel.root.widget(&cx, ids!(task_btn_upload_local_modal)).is_empty());

        // Default view: List -> Local tab
        assert!(panel.task_ui.view_list_box.as_ref().unwrap().visible());
        assert!(!panel.task_ui.view_editor_box.as_ref().unwrap().visible());
        assert!(panel.task_ui.local_list_box.as_ref().unwrap().visible());
        assert!(!panel.task_ui.cloud_list_box.as_ref().unwrap().visible());

        // Switch to Cloud tab & verify upload without real project is rejected
        panel.switch_task_list_tab(&mut cx, TaskListTab::Cloud);
        assert!(!panel.task_ui.local_list_box.as_ref().unwrap().visible());
        assert!(panel.task_ui.cloud_list_box.as_ref().unwrap().visible());

        let task_ref = ResourceRef {
            id: "g1-dex1-sample-pick-task".into(),
            version: 1,
        };
        assert!(panel.begin_publish_task_for(&mut cx, &snap, &task_ref, "").is_err());
        assert!(panel.begin_publish_task_for(&mut cx, &snap, &task_ref, "local").is_err());

        // Switch to Editor view
        panel.switch_task_sub_view(&mut cx, TaskSubView::Editor);
        assert!(!panel.task_ui.view_list_box.as_ref().unwrap().visible());
        assert!(panel.task_ui.view_editor_box.as_ref().unwrap().visible());

        cx.with_vm(|vm| {
            let errs = vm.take_errors();
            assert!(errs.is_empty(), "script errors in task center: {errs:?}");
        });
    }

    #[test]
    fn red_green_cloud_claim_missing_scene_fails_closed() {
        let (mut cx, mut panel, mut backend) = setup_panel();
        assert!(dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(
            &mut backend.robotics.resources
        ));
        let snap = backend.robotics.clone();
        panel.build(&mut cx, &snap);

        let make_ctask = |id: &str, scene: &str, robot: &str, cams: Vec<&str>| CloudCollectionTask {
            task: CollectionTask {
                task_id: id.into(),
                dataset_id: id.into(),
                project: "g1-tabletop".into(),
                scene: scene.into(),
                robot_type: robot.into(),
                device_id: Some("g1-sim-01".into()),
                dataflow_template: "g1_sim_vr_collect.yml".into(),
                target_episodes: 10,
                completed_episodes: 0,
                abnormal_ratio: 0.0,
                initial_state_desc: "Test".into(),
                reset_countdown_sec: 3,
                camera_names: cams.into_iter().map(String::from).collect(),
                atomic_steps: Vec::new(),
                assignee: None,
                status: "IN_PROGRESS".into(),
            },
            created_by: Some("alice".into()),
            environment_mode: Some("sim".into()),
            revision: Some(1),
        };

        // 1. Contract conflict (camera mismatch against existing scene) -> Fail-Closed
        panel.apply_cloud_job_result(
            &mut cx,
            &snap,
            CloudJobResult::ClaimTask {
                cloud_url: "http://127.0.0.1:9999".into(),
                is_local_test: true,
                device_id: "g1-sim-01".into(),
                enter_capture: false,
                result: Ok(make_ctask(
                    "ctask_conflict",
                    "g1-dex1-tabletop-sim-scene@1",
                    "unitree_g1_23dof_dex1",
                    vec!["only_head"],
                )),
            },
        );
        panel.flush_pending_task_intents(&mut backend);
        assert!(backend.intents.is_empty(), "conflict must not save task or scene");
        assert!(panel.notice_error);
        assert_eq!(panel.task_ui.cloud_status_tone, 3);

        // 2. Unsupported profile -> Fail-Closed
        panel.notice_error = false;
        panel.apply_cloud_job_result(
            &mut cx,
            &snap,
            CloudJobResult::ClaimTask {
                cloud_url: "http://127.0.0.1:9999".into(),
                is_local_test: true,
                device_id: "g1-sim-01".into(),
                enter_capture: false,
                result: Ok(make_ctask(
                    "ctask_badprof",
                    "bench-new@1",
                    "unknown_bot_v99",
                    vec!["head_rgb"],
                )),
            },
        );
        panel.flush_pending_task_intents(&mut backend);
        assert!(backend.intents.is_empty(), "unsupported profile must fail closed");
        assert!(panel.notice_error);
        assert_eq!(panel.task_ui.cloud_status_tone, 3);

        // 3. Missing scene with valid profile -> requires explicit confirmation before saving
        panel.notice_error = false;
        panel.apply_cloud_job_result(
            &mut cx,
            &snap,
            CloudJobResult::ClaimTask {
                cloud_url: "http://127.0.0.1:9999".into(),
                is_local_test: true,
                device_id: "g1-sim-01".into(),
                enter_capture: false,
                result: Ok(make_ctask(
                    "ctask_newscene",
                    "new-cloud-bench@1",
                    "unitree_g1_23dof_dex1",
                    vec!["head_rgb", "left_wrist_rgb", "right_wrist_rgb"],
                )),
            },
        );
        panel.flush_pending_task_intents(&mut backend);
        assert!(backend.intents.is_empty(), "must wait for explicit user materialization");
        assert!(panel.task_ui.pending_materialization.is_some());
        assert_eq!(panel.task_ui.cloud_status_tone, 2);

        panel.confirm_materialize(&mut cx, &mut backend, &snap).unwrap();
        assert!(panel.task_ui.pending_materialization.is_none());
        let saved_scene = backend
            .intents
            .iter()
            .any(|i| matches!(i, Intent::Robotics(RoboticsIntent::SaveScene(sc)) if sc.meta.reference.id == "new-cloud-bench"));
        let saved_task = backend
            .intents
            .iter()
            .any(|i| matches!(i, Intent::Robotics(RoboticsIntent::SaveTask(t)) if t.meta.reference.id == "cloud-ctask-newscene"));
        assert!(saved_scene && saved_task, "confirm_materialize must dispatch SaveScene + SaveTask");
    }

    #[test]
    fn red_green_cloud_publish_blocks_self_claim_and_bob_claims_with_takedown() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel, mut backend) = setup_panel();
        assert!(dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(
            &mut backend.robotics.resources
        ));
        let snap = backend.robotics.clone();
        panel.build(&mut cx, &snap);

        // Cold start invariant: local demo server must NEVER be auto-started when disabled.
        assert!(panel.runtime.local_cloud_demo_info().is_none());

        // Start local test server and wait for /health -> auto-login as dora.
        let (url, _admin_tok) = panel.runtime.start_local_cloud_demo().unwrap();
        panel.spawn_startup_sequence(&mut cx, url.clone(), None, true);
        wait_cloud_job(&mut cx, &mut panel, &mut backend, &snap);
        assert_eq!(panel.cloud_session.boot_phase, CloudBootPhase::Ready);
        assert_eq!(panel.cloud_session.current_subject(), Some("dora"));
        assert!(!panel.cloud_session.projects.is_empty());

        // dora publishes seeded task to real project "g1-tabletop"
        let task_ref = ResourceRef {
            id: "g1-dex1-sample-pick-task".into(),
            version: 1,
        };
        panel
            .begin_publish_task_for(&mut cx, &snap, &task_ref, "g1-tabletop")
            .unwrap();
        wait_cloud_job(&mut cx, &mut panel, &mut backend, &snap);
        let published_ctask = panel.task_ui.last_published_ctask.clone().expect("published");
        assert_eq!(
            panel.task_ui.cloud_tasks.len(),
            1,
            "published task must immediately appear in cloud_tasks without manual refresh"
        );
        assert_eq!(
            panel.task_ui.cloud_tasks[0].task_id,
            published_ctask.task_id
        );
        let saved_pub = backend
            .intents
            .iter()
            .find_map(|i| match i {
                Intent::Robotics(RoboticsIntent::SaveTask(t)) => Some(t.clone()),
                _ => None,
            })
            .expect("SaveTask dispatched on publish");
        let pub_json = serde_json::to_string(&saved_pub.configuration).unwrap();
        assert!(!pub_json.contains(&panel.cloud_session.active_token));
        let pub_spec = extract_task_spec(&saved_pub).unwrap();
        assert_eq!(pub_spec.source.kind(), TaskSourceKind::CloudPublished);
        assert_eq!(pub_spec.source.created_by(), Some("dora"));

        // dora refreshes Cloud list and attempts self-claim -> blocked with EXACT copy
        panel.refresh_cloud_tasks(&mut cx).unwrap();
        wait_cloud_job(&mut cx, &mut panel, &mut backend, &snap);
        assert_eq!(
            panel.task_ui.cloud_tasks.len(),
            3,
            "2 seeded cloud sample tasks + 1 published task must be visible"
        );
        assert!(
            panel
                .task_ui
                .cloud_tasks
                .iter()
                .any(|t| t.task_id == published_ctask.task_id),
            "published task must be present in cloud_tasks after refresh"
        );
        panel.task_ui.cloud_task_selected = panel
            .task_ui
            .cloud_tasks
            .iter()
            .position(|t| t.task_id == published_ctask.task_id)
            .expect("published task index");
        panel.task_ui.cloud_tasks_sig.clear();
        panel.global_settings_open = true;
        panel.sync_global_settings_modal(&mut cx);
        assert_eq!(
            panel.root.label(&cx, ids!(gs_preset_hint_lbl)).text(),
            "默认演示账号：dora / dora123"
        );
        panel.sync_task_ui(&mut cx, &snap);
        let detail = panel.root.label(&cx, ids!(task_lc_cloud_task_detail_lbl)).text();
        assert!(detail.contains("发布人: dora"), "detail missing publisher: {detail}");
        assert!(
            detail.contains(crate::cloud_settings::SELF_CLAIM_FORBIDDEN_ZH),
            "detail missing self-claim hint: {detail}"
        );
        let err = panel
            .begin_claim_task(&mut cx, &published_ctask.task_id, false)
            .unwrap_err();
        assert_eq!(err, crate::cloud_settings::SELF_CLAIM_FORBIDDEN_ZH);

        // Switch account to bob / bob123 -> claim succeeds!
        backend.intents.clear();
        panel.begin_global_login(&mut cx, &url, "bob", "bob123").unwrap();
        wait_cloud_job(&mut cx, &mut panel, &mut backend, &snap);
        assert_eq!(panel.cloud_session.current_subject(), Some("bob"));

        panel
            .begin_claim_task(&mut cx, &published_ctask.task_id, false)
            .unwrap();
        wait_cloud_job(&mut cx, &mut panel, &mut backend, &snap);
        let saved_clm = backend
            .intents
            .iter()
            .find_map(|i| match i {
                Intent::Robotics(RoboticsIntent::SaveTask(t)) => Some(t.clone()),
                _ => None,
            })
            .expect("SaveTask dispatched on bob claim");
        let clm_spec = extract_task_spec(&saved_clm).unwrap();
        assert_eq!(clm_spec.source.kind(), TaskSourceKind::CloudClaimed);
        assert_eq!(clm_spec.source.created_by(), Some("dora"));

        // Switch back to dora, refresh latest server revision, and mark COMPLETED via PATCH + If-Match
        panel
            .begin_global_login(&mut cx, &url, "dora", "dora123")
            .unwrap();
        wait_cloud_job(&mut cx, &mut panel, &mut backend, &snap);
        panel.refresh_cloud_tasks(&mut cx).unwrap();
        wait_cloud_job(&mut cx, &mut panel, &mut backend, &snap);
        let pub_idx = panel
            .task_ui
            .cloud_tasks
            .iter()
            .position(|t| t.task_id == published_ctask.task_id)
            .expect("published task index");
        panel.task_ui.cloud_task_selected = pub_idx;
        panel
            .begin_update_cloud_task_status(&mut cx, "COMPLETED")
            .unwrap();
        wait_cloud_job(&mut cx, &mut panel, &mut backend, &snap);
        assert_eq!(panel.task_ui.cloud_tasks[pub_idx].status, "COMPLETED");

        panel.runtime.stop_local_cloud_demo();
    }

    #[test]
    fn publish_existing_collecting_task_updates_source_in_place() {
        let (mut cx, mut panel, mut backend) = setup_panel();
        assert!(dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(
            &mut backend.robotics.resources
        ));
        let mut snap = backend.robotics.clone();
        let scene = snap.resources.scenes.values().next().unwrap().clone();
        let device = snap
            .resources
            .devices
            .get(&scene.principal_device.key())
            .unwrap()
            .clone();
        let mut existing = snap.resources.tasks.values().next().unwrap().clone();
        existing.scene = scene.meta.reference.clone();
        existing.contract = scene.contract.clone();
        existing.meta.reference = ResourceRef {
            id: "g1-demo-red-block".into(),
            version: 2,
        };
        let mut spec = TaskLifecycleSpec::new(
            scene.contract.robot_profile.clone(),
            device.meta.reference.key(),
            EnvironmentMode::Sim,
            5,
            vec![],
        );
        spec.lifecycle_state = TaskLifecycleState::Collecting;
        spec.raw_dataset_roots.push("datasets/g1-demo".into());
        embed_task_spec(&mut existing.configuration, &spec).unwrap();
        snap.resources
            .tasks
            .insert(existing.meta.reference.key(), existing.clone());
        backend.robotics = snap.clone();

        panel.build(&mut cx, &backend.robotics);
        let ctask = CloudCollectionTask {
            task: CollectionTask {
                task_id: "ctask_demo_001".into(),
                dataset_id: "ctask_demo_001".into(),
                project: "g1-tabletop".into(),
                scene: scene.meta.reference.key(),
                robot_type: scene.contract.robot_profile.clone(),
                device_id: Some("g1-01".into()),
                dataflow_template: "g1_sim_vr_collect.yml".into(),
                target_episodes: 5,
                completed_episodes: 0,
                abnormal_ratio: 0.0,
                initial_state_desc: "pick block".into(),
                reset_countdown_sec: 3,
                camera_names: vec!["head_rgb".into()],
                atomic_steps: vec![],
                status: "PENDING".into(),
                assignee: None,
            },
            created_by: Some("dora".into()),
            environment_mode: Some("sim".into()),
            revision: Some(1),
        };
        panel.apply_cloud_job_result(
            &mut cx,
            &snap,
            CloudJobResult::PublishTask {
                base_task: Some(existing.clone()),
                scene,
                device,
                cloud_url: "http://127.0.0.1:18080".into(),
                is_local_test: true,
                result: Ok(ctask),
            },
        );
        panel.flush_pending_task_intents(&mut backend);
        let saved = backend
            .intents
            .iter()
            .find_map(|i| match i {
                Intent::Robotics(RoboticsIntent::SaveTask(t)) => Some(t.clone()),
                _ => None,
            })
            .expect("SaveTask emitted");
        assert_eq!(saved.meta.reference.id, "g1-demo-red-block");
        assert_eq!(saved.meta.reference.version, 2);
        let updated_spec = extract_task_spec(&saved).unwrap();
        assert_eq!(updated_spec.source.kind(), TaskSourceKind::CloudPublished);
        assert_eq!(updated_spec.lifecycle_state, TaskLifecycleState::Collecting);
    }

    #[test]
    fn g02_idle_success_banner_stays_hidden_after_login_to_prevent_form_pushdown() {
        let (mut cx, mut panel, _backend) = setup_panel();
        let snap = RoboticsSnapshot::default();
        panel.build_for_test(&mut cx, &snap);
        panel.task_ui.set_cloud_status("登录成功：dora", 1);
        panel.sync_task_ui(&mut cx, &snap);
        let status_b = panel
            .task_ui
            .cloud_status_banner
            .clone()
            .expect("cloud status banner");
        assert!(
            status_b.visible(),
            "fixed 36px status slot must stay visible to prevent vertical jump"
        );
        assert_eq!(
            status_b.borrow_mut::<View>().unwrap().walk(&mut cx).height,
            Size::Fixed(36.0)
        );
        assert_eq!(status_b.text(), "");
        panel.task_ui.set_cloud_status("[E_CLOUD_UNREACHABLE] timeout", 3);
        panel.sync_task_ui(&mut cx, &snap);
        assert!(status_b.visible());
        assert_eq!(
            status_b.borrow_mut::<View>().unwrap().walk(&mut cx).height,
            Size::Fixed(36.0)
        );
    }

    #[test]
    fn red_green_g35_resolve_active_cloud_client_syncs_live_local_demo_url() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (_cx, mut panel, _backend) = setup_panel();
        let (demo_url, _) = panel.runtime.start_local_cloud_demo().expect("local demo");
        dorobot_studio_core::cloud_bridge::publish_session(
            String::new(),
            "drc_test_token_12345".into(),
            Some("dora".into()),
            true,
            true,
            "local test ready".into(),
            1,
        );
        panel.cloud_session.active_cloud_url.clear();
        panel.cloud_session.active_token.clear();
        panel.task_ui.last_bridge_revision = 0;

        let client = panel
            .resolve_active_cloud_client()
            .expect("must resolve live local demo url even when cloud_url is empty");
        assert_eq!(panel.cloud_session.active_cloud_url, demo_url);
        let _ = client;
    }

    #[test]
    fn g16_cloud_task_cards_render_and_track_selection() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel, mut backend) = setup_panel();
        panel.task_ui.last_bridge_revision = dorobot_studio_core::cloud_bridge::snapshot().revision;
        let snap = RoboticsSnapshot::default();
        panel.build_for_test(&mut cx, &snap);
        panel.task_ui.cloud_tasks = vec![
            CloudCollectionTask {
                task: CollectionTask {
                    task_id: "ctask_a".into(),
                    dataset_id: "ctask_a".into(),
                    project: "pilot1".into(),
                    scene: "g1-bench@1".into(),
                    robot_type: "unitree_g1_23dof_dex1".into(),
                    device_id: None,
                    dataflow_template: "tpl.yml".into(),
                    target_episodes: 10,
                    completed_episodes: 3,
                    abnormal_ratio: 0.0,
                    initial_state_desc: "A".into(),
                    reset_countdown_sec: 3,
                    camera_names: vec!["head_rgb".into()],
                    atomic_steps: vec![],
                    assignee: None,
                    status: "PENDING".into(),
                },
                created_by: Some("dora".into()),
                environment_mode: Some("sim".into()),
                revision: Some(1),
            },
            CloudCollectionTask {
                task: CollectionTask {
                    task_id: "ctask_b".into(),
                    dataset_id: "ctask_b".into(),
                    project: "pilot1".into(),
                    scene: "g1-bench@1".into(),
                    robot_type: "unitree_g1_23dof_dex1".into(),
                    device_id: Some("g1-01".into()),
                    dataflow_template: "tpl.yml".into(),
                    target_episodes: 8,
                    completed_episodes: 8,
                    abnormal_ratio: 0.0,
                    initial_state_desc: "B".into(),
                    reset_countdown_sec: 3,
                    camera_names: vec!["head_rgb".into()],
                    atomic_steps: vec![],
                    assignee: Some("bob".into()),
                    status: "CANCELLED".into(),
                },
                created_by: Some("dora".into()),
                environment_mode: Some("sim".into()),
                revision: Some(2),
            },
        ];
        panel.task_ui.list_tab = TaskListTab::Cloud;
        panel.sync_task_ui(&mut cx, &snap);
        assert_eq!(panel.task_ui.cloud_task_card_select_btns.len(), 2);
        assert!(!panel.task_ui.cloud_task_pick.as_ref().unwrap().visible());
        assert!(panel.task_ui.btn_relist_task.is_some());
        assert!(panel.task_ui.btn_unclaim_selected.is_some());
        assert!(panel.task_ui.btn_delete_local_task.is_some());
        let _ = &mut backend;
    }

    #[test]
    fn red_green_g35_host_modal_local_demo_login_to_upload_one_e2e() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (_cx, mut panel, _backend) = setup_panel();
        // Use the live global bridge (same path host_global_settings_modal uses).
        panel.runtime = crate::plugin_runtime::PluginRuntimeHandle::shared_live();
        let (demo_url, _) = dorobot_studio_core::cloud_bridge::start_local_demo_server()
            .expect("start local demo server");
        let (_, login) = CloudTaskClient::login_password(
            &demo_url,
            "dora",
            "dora123",
            CloudEndpointPolicy::default(),
        )
        .expect("login dora");

        use crate::unified_orchestration::sim_loopback::{upsert_v3_tasks_parquet, write_parquet_atomic};
        use arrow_array::{Int64Array, RecordBatch};
        use arrow_schema::{DataType, Field, Schema};
        use std::sync::Arc;

        let ds_dir =
            std::env::temp_dir().join(format!("dorobot_g35_e2e_{}", uuid::Uuid::new_v4()));
        let meta_dir = ds_dir.join("meta");
        let ep_dir = meta_dir.join("episodes").join("chunk-000");
        let data_dir = ds_dir.join("data").join("chunk-000");
        std::fs::create_dir_all(&ep_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        upsert_v3_tasks_parquet(&meta_dir, "g35 pick").unwrap();
        std::fs::write(
            meta_dir.join("info.json"),
            r#"{"codebase_version":"v3.0","robot_type":"unitree_g1_23dof_dex1","fps":20.0,"chunks_size":1000,"total_episodes":2,"total_frames":4,"features":{}}"#,
        )
        .unwrap();
        let ep_schema = Arc::new(Schema::new(vec![
            Field::new("episode_index", DataType::Int64, false),
            Field::new("length", DataType::Int64, false),
            Field::new("data/chunk_index", DataType::Int64, false),
            Field::new("data/file_index", DataType::Int64, false),
        ]));
        let ep_batch = RecordBatch::try_new(
            ep_schema.clone(),
            vec![
                Arc::new(Int64Array::from(vec![0, 1])),
                Arc::new(Int64Array::from(vec![2, 2])),
                Arc::new(Int64Array::from(vec![0, 0])),
                Arc::new(Int64Array::from(vec![0, 1])),
            ],
        )
        .unwrap();
        write_parquet_atomic(&ep_dir.join("file-000.parquet"), ep_schema, &ep_batch).unwrap();
        let d_schema = Arc::new(Schema::new(vec![Field::new(
            "episode_index",
            DataType::Int64,
            false,
        )]));
        for (idx, fname) in [(0i64, "file-000.parquet"), (1i64, "file-001.parquet")] {
            let batch = RecordBatch::try_new(
                d_schema.clone(),
                vec![Arc::new(Int64Array::from(vec![idx, idx]))],
            )
            .unwrap();
            write_parquet_atomic(&data_dir.join(fname), d_schema.clone(), &batch).unwrap();
        }

        for published_url in ["", "http://127.0.0.1:18080"] {
            dorobot_studio_core::cloud_bridge::publish_session(
                published_url.into(),
                login.token.clone(),
                Some("dora".into()),
                true,
                true,
                "signed in".into(),
                1,
            );
            panel.cloud_session.active_cloud_url.clear();
            panel.cloud_session.active_token.clear();
            panel.task_ui.last_bridge_revision = 0;
            let client = panel
                .resolve_active_cloud_client()
                .expect("must resolve live demo url");
            assert_eq!(panel.cloud_session.active_cloud_url, demo_url);
            let ep_idx = if published_url.is_empty() { 0 } else { 1 };
            let item = crate::curation::cloud_sync::UploadQueueItem {
                local_dataset_root: ds_dir.clone(),
                dataset_id: "g35-e2e-ds".into(),
                episode_index: ep_idx,
                environment_mode: "sim".into(),
                robot_profile: "unitree_g1_23dof_dex1".into(),
                status: crate::curation::cloud_sync::UploadItemStatus::PendingManualUpload,
            };
            let receipt = crate::curation::cloud_sync::UploadQueueState::upload_one(&client, &item)
                .expect("upload_one must succeed via live local demo server");
            assert!(receipt.dataset_revision >= 2);
        }

        let _ = std::fs::remove_dir_all(&ds_dir);
        dorobot_studio_core::cloud_bridge::stop_local_demo_server();
        dorobot_studio_core::cloud_bridge::reset_session(String::new());
    }

    #[test]
    fn red_green_g42_local_demo_chip_hidden_until_populated_and_title_fit() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel, _backend) = setup_panel();
        dorobot_studio_core::cloud_bridge::reset_session(String::new());
        panel.cloud_session.principal = None;
        let snap = RoboticsSnapshot::default();
        panel.build_for_test(&mut cx, &snap);
        let chip = panel
            .task_ui
            .local_demo_banner
            .clone()
            .expect("local_demo_banner chip");
        assert!(
            !chip.visible(),
            "local demo chip must stay hidden before sync populates text"
        );
        let _ = panel.runtime.start_local_cloud_demo().expect("local demo");
        panel.sync_task_ui(&mut cx, &snap);
        assert!(chip.visible());
        assert_eq!(
            chip.widget(&cx, ids!(chip_text)).text(),
            "⚡ 本机测试"
        );
        panel.runtime.stop_local_cloud_demo();
        panel.sync_task_ui(&mut cx, &snap);
        assert!(!chip.visible());
    }

    #[test]
    fn red_green_g45_host_login_clears_stale_sign_in_banner_and_localizes_zh() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        assert_eq!(
            crate::cloud_settings::localize_startup_detail(
                "Sign in to access Cloud tasks and datasets",
                false
            ),
            "请先登录以访问云端任务与数据集"
        );
        assert_eq!(
            crate::cloud_settings::localize_startup_detail("Cloud URL is empty", false),
            "Cloud URL 为空"
        );
        assert_eq!(
            crate::cloud_settings::localize_startup_detail(
                "Sign in to access Cloud tasks and datasets",
                true
            ),
            "Sign in to access Cloud tasks and datasets"
        );

        let (mut cx, mut panel, _backend) = setup_panel();
        dorobot_studio_core::cloud_bridge::reset_session(String::new());
        panel.cloud_session.principal = None;
        let snap = RoboticsSnapshot::default();
        panel.build_for_test(&mut cx, &snap);
        panel
            .task_ui
            .set_cloud_status("Sign in to access Cloud tasks and datasets", 2);

        dorobot_studio_core::cloud_bridge::publish_session(
            "http://127.0.0.1:49999".into(),
            "drc_test_tok".into(),
            Some("dora".into()),
            true,
            true,
            "登录成功：dora".into(),
            1,
        );
        assert!(panel.pull_cloud_bridge());
        assert_eq!(panel.task_ui.cloud_status_text, "");
        assert_eq!(panel.task_ui.cloud_status_tone, 0);

        dorobot_studio_core::cloud_bridge::reset_session(String::new());
    }

    #[test]
    fn red_green_g47_project_create_syncs_dropdown_selection() {
        let (mut cx, mut panel, _backend) = setup_panel();
        let snap = RoboticsSnapshot::default();
        panel.build_for_test(&mut cx, &snap);
        panel.task_ui.last_bridge_revision = dorobot_studio_core::cloud_bridge::snapshot().revision;
        panel.cloud_session.projects = vec![
            CloudProject {
                project_id: "g1-tabletop".into(),
                name: "G1 Tabletop".into(),
                description: String::new(),
                archived: false,
                created_by: Some("dora".into()),
                task_count: 1,
            },
            CloudProject {
                project_id: "g1-demo-proj".into(),
                name: "Demo Project".into(),
                description: String::new(),
                archived: false,
                created_by: Some("dora".into()),
                task_count: 0,
            },
        ];
        panel.task_ui.cloud_project = "g1-demo-proj".into();
        panel.task_ui.cloud_project_sig.clear();
        panel.task_ui.upload_project_sig.clear();
        panel.sync_task_ui(&mut cx, &snap);
        let pk = panel.task_ui.cloud_project_pick.as_ref().unwrap();
        assert_eq!(
            pk.as_drop_down().selected_item(),
            2,
            "cloud_project_pick must select the matching project index (0='All', 1='g1-tabletop', 2='g1-demo-proj')"
        );
        let up_pk = panel.task_ui.upload_project_pick.as_ref().unwrap();
        assert_eq!(
            up_pk.as_drop_down().selected_item(),
            1,
            "upload_project_pick must stay aligned with active cloud_project"
        );
    }

    #[test]
    fn red_green_g51_task_hub_master_detail_lists_bound_data_and_models_and_opens_curation() {
        let (mut cx, mut panel, mut backend) = setup_panel();
        let tmp = std::env::temp_dir().join(format!(
            "dorobot-g51-taskhub-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        backend.robotics.data_root = tmp.clone();
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(
            &mut backend.robotics.resources,
        );
        dorobot_studio_core::api::robotics::migrate_and_seed_v2(
            &mut backend.robotics.resources,
            &tmp,
        );
        panel.build(&mut cx, &backend.robotics);
        panel.sync_task_ui(&mut cx, &backend.robotics);

        // Default landing is full-width TaskList showing >= 3 seeded local tasks.
        assert_eq!(panel.task_ui.hub_mode, TaskHubMode::TaskList);
        assert!(panel.root.widget(&cx, ids!(robotics_master_list)).visible());
        assert!(
            panel.task_ui.hub_local_open_btns.len() >= 3,
            "expected >=3 seeded local tasks, got {}",
            panel.task_ui.hub_local_open_btns.len()
        );

        // Click open on g1-dex1-sample-pick-task@1.
        let open_uid = panel
            .task_ui
            .hub_local_open_btns
            .iter()
            .find(|(_, r)| r.id == "g1-dex1-sample-pick-task")
            .expect("g1-dex1-sample-pick-task seeded task")
            .0
            .widget_uid();
        let open_act = cx.capture_actions(|cx| {
            cx.widget_action(open_uid, ButtonAction::Clicked(KeyModifiers::default()));
        });
        let snap = backend.robotics.clone();
        assert!(panel.handle_task_ui_actions(&mut cx, &open_act, &mut backend, &snap));
        assert!(matches!(panel.task_ui.hub_mode, TaskHubMode::TaskWorkspace(_)));
        assert!(
            !panel.task_ui.hub_ws_data_open_btns.is_empty(),
            "task workspace must list bound sample dataset"
        );
        assert!(
            !panel.task_ui.hub_ws_model_open_btns.is_empty(),
            "task workspace must list bound sample model"
        );

        // Clicking playback opens Section::Data with AnimTimelineBar visible.
        let ds_uid = panel.task_ui.hub_ws_data_open_btns[0].0.widget_uid();
        let ds_act = cx.capture_actions(|cx| {
            cx.widget_action(ds_uid, ButtonAction::Clicked(KeyModifiers::default()));
        });
        let snap = backend.robotics.clone();
        assert!(panel.handle_task_ui_actions(&mut cx, &ds_act, &mut backend, &snap));
        assert_eq!(panel.section, Section::Data);
        assert!(panel.root.widget(&cx, ids!(curation_timeline)).visible());

        // Returning via breadcrumb restores TaskWorkspace.
        let back_uid = panel.root.widget(&cx, ids!(curation_btn_back_to_task)).widget_uid();
        let back_act = cx.capture_actions(|cx| {
            cx.widget_action(back_uid, ButtonAction::Clicked(KeyModifiers::default()));
        });
        assert!(panel.handle_curation_actions(&mut cx, &back_act, &backend.robotics));
        assert_eq!(panel.section, Section::Task);
        assert!(matches!(panel.task_ui.hub_mode, TaskHubMode::TaskWorkspace(_)));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn red_green_polish_auto_sync_cloud_tasks_when_logged_in_via_bridge() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel, _backend) = setup_panel();
        let snap = RoboticsSnapshot::default();
        panel.build_for_test(&mut cx, &snap);
        let (demo_url, _) = panel.runtime.start_local_cloud_demo().expect("local demo");
        let (_, login_resp) = CloudTaskClient::login_password(
            &demo_url,
            "dora",
            "dora123",
            CloudEndpointPolicy::default(),
        )
        .expect("demo login");
        let tok = login_resp.token;
        dorobot_studio_core::cloud_bridge::publish_session(
            demo_url,
            tok,
            Some("dora".into()),
            true,
            true,
            "登录成功：dora".into(),
            1,
        );
        panel.cloud_session.active_cloud_url.clear();
        panel.cloud_session.active_token.clear();
        panel.task_ui.cloud_tasks.clear();
        panel.task_ui.last_bridge_revision = 0;
        panel.task_ui.cloud_hub_auto_fetch_rev = 0;

        panel.sync_task_ui(&mut cx, &snap);
        assert!(
            panel.task_ui.cloud_in_flight.is_some(),
            "logged-in sync_task_ui must trigger background AutoSync for projects + tasks"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while panel.task_ui.cloud_in_flight.is_some() && std::time::Instant::now() < deadline {
            panel.poll_cloud_job(&mut cx, &snap);
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert!(panel.task_ui.cloud_in_flight.is_none());
        assert!(
            !panel.cloud_session.projects.is_empty(),
            "AutoSync must populate cloud_session.projects"
        );
        assert!(
            !panel.task_ui.cloud_tasks.is_empty(),
            "AutoSync must populate task_ui.cloud_tasks"
        );
        dorobot_studio_core::cloud_bridge::reset_session(String::new());
    }

    #[test]
    fn red_green_g47_g48_narrow_project_pick_and_cloud_card_fit() {
        let (mut cx, mut panel, _backend) = setup_panel();
        let snap = RoboticsSnapshot::default();
        panel.build_for_test(&mut cx, &snap);
        panel.task_ui.last_bridge_revision = dorobot_studio_core::cloud_bridge::snapshot().revision;
        panel.cloud_session.projects = vec![CloudProject {
            project_id: "g1-demo-proj".into(),
            name: "G1 Demo Project".into(),
            description: String::new(),
            archived: false,
            created_by: Some("dora".into()),
            task_count: 2,
        }];
        panel.task_ui.cloud_project = "g1-demo-proj".into();
        panel.task_ui.cloud_tasks = vec![CloudCollectionTask {
            task: CollectionTask {
                task_id: "cloud-sample-g1-sorting-01".into(),
                dataset_id: "cloud-sample-g1-sorting-01".into(),
                project: "g1-demo-proj".into(),
                scene: "g1-dex1-tabletop-sim-scene@1".into(),
                robot_type: "unitree_g1_23dof_dex1".into(),
                device_id: None,
                dataflow_template: "tpl.yml".into(),
                target_episodes: 10,
                completed_episodes: 3,
                abnormal_ratio: 0.0,
                initial_state_desc: "A".into(),
                reset_countdown_sec: 3,
                camera_names: vec!["head_rgb".into()],
                atomic_steps: vec![],
                assignee: None,
                status: "PENDING".into(),
            },
            created_by: Some("dora".into()),
            environment_mode: Some("sim".into()),
            revision: Some(1),
        }];
        panel.task_ui.list_tab = TaskListTab::Cloud;
        panel.task_ui.cloud_project_sig.clear();
        panel.task_ui.cloud_tasks_sig.clear();
        panel.sync_task_ui(&mut cx, &snap);

        let pk = panel.task_ui.cloud_project_pick.as_ref().unwrap();
        assert_eq!(pk.as_drop_down().selected_item(), 1);
        let sel_lbl = pk.as_drop_down().selected_label();
        assert_eq!(sel_lbl, "G1 Demo Project");
        assert!(
            sel_lbl.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>() <= 16,
            "cloud_project_pick label too wide: {sel_lbl}"
        );

        let card_btn_txt = panel.task_ui.cloud_task_card_select_btns[0].0.text();
        assert!(
            card_btn_txt.starts_with("● ") && card_btn_txt.contains("cloud-sample-g1-sorting-01"),
            "unexpected narrow card button text: {card_btn_txt}"
        );
        assert!(
            !card_btn_txt.contains("[PENDING]"),
            "narrow card button must not include trailing status badge: {card_btn_txt}"
        );
    }

    #[test]
    fn red_green_r02_cloud_subforms_mount_in_modal_without_inner_scroll() {
        let (mut cx, mut panel, mut backend) = setup_panel();
        let snap = RoboticsSnapshot::default();
        panel.build_for_test(&mut cx, &snap);
        panel.task_ui.list_tab = TaskListTab::Cloud;

        // No nested ScrollYView inside task_cloud_list_box.
        let cloud_box = panel.task_ui.cloud_list_box.as_ref().unwrap();
        let has_nested_scroll = cloud_box
            .borrow::<View>()
            .map(|v| v.children.iter().any(|(id, _)| *id == id!(task_cloud_cards_scroll)))
            .unwrap_or(false);
        assert!(!has_nested_scroll, "R-02: nested cards ScrollYView must be removed");

        // Subforms mounted inside cloud_subform_host modal and open mutually exclusively.
        let host = panel.root.widget(&cx, ids!(cloud_subform_host));
        assert_eq!(host.borrow::<View>().unwrap().children.len(), 3);
        let proj_btn = panel.task_ui.btn_toggle_proj_panel.clone().unwrap();
        let act = cx.capture_actions(|cx| {
            cx.widget_action(proj_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()));
        });
        assert!(panel.handle_task_ui_actions(&mut cx, &act, &mut backend, &snap));
        assert!(panel.task_ui.proj_panel_open);
        assert!(panel.root.modal(&cx, ids!(cloud_subform_modal)).is_open());
        assert!(panel.task_ui.proj_panel_box.as_ref().unwrap().visible());
        assert!(!panel.task_ui.cloud_edit_box.as_ref().unwrap().visible());
        assert!(!panel.task_ui.upload_modal_box.as_ref().unwrap().visible());

        panel.close_cloud_subform_modal(&mut cx);
        assert!(!panel.root.modal(&cx, ids!(cloud_subform_modal)).is_open());
    }

    #[test]
    fn red_green_r09_delete_task_shows_chinese_blocker_and_confirmation_modal() {
        let (mut cx, mut panel, mut backend) = setup_panel();
        let mut snap = RoboticsSnapshot::default();
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(&mut snap.resources);
        let task_obj = snap.resources.tasks.values().next().unwrap().clone();
        let task_ref = task_obj.meta.reference.clone();
        let dev_ref = snap
            .resources
            .scenes
            .get(&task_obj.scene.key())
            .map(|sc| sc.principal_device.clone())
            .unwrap_or_else(|| ResourceRef { id: "g1-sim".into(), version: 1 });
        panel.selections.insert(Kind::Task, task_ref.clone());
        panel.build_for_test(&mut cx, &snap);

        // Add a skill instance referencing this task -> delete must be blocked in Chinese with accept hidden.
        let def = dorobot_studio_core::api::robotics::SkillDefinition {
            meta: dorobot_studio_core::api::robotics::ResourceMeta {
                reference: ResourceRef { id: "skill-ref-r09".into(), version: 1 },
                name: "Ref Skill".into(),
                description: String::new(),
            },
            task: task_ref.clone(),
            call_schema: serde_json::json!({"type": "object"}),
            contract: task_obj.contract.clone(),
        };
        snap.resources
            .skill_definitions
            .insert(def.meta.reference.key(), def.clone());
        let inst = dorobot_studio_core::api::robotics::SkillInstance {
            meta: dorobot_studio_core::api::robotics::ResourceMeta {
                reference: ResourceRef { id: "skill-inst-r09".into(), version: 1 },
                name: "Ref Inst".into(),
                description: String::new(),
            },
            definition: def.meta.reference.clone(),
            device: dev_ref,
            model: None,
            enabled: true,
            arguments: serde_json::json!({}),
        };
        snap.resources
            .skill_instances
            .insert(inst.meta.reference.key(), inst);

        let del_btn = panel.task_ui.btn_delete_local_task.clone().unwrap();
        let act = cx.capture_actions(|cx| {
            cx.widget_action(del_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()));
        });
        assert!(panel.handle_task_ui_actions(&mut cx, &act, &mut backend, &snap));
        assert!(panel.root.modal(&cx, ids!(robotics_confirm)).is_open());
        assert!(panel.task_ui.pending_delete.is_none());
        assert!(!panel.root.widget(&cx, ids!(robotics_confirm_accept)).visible());
        assert!(panel
            .root
            .label(&cx, ids!(robotics_confirm_message))
            .text()
            .contains("skill-inst-r09@1"));
        assert_eq!(panel.root.button(&cx, ids!(robotics_confirm_cancel)).text(), "我知道了");

        // Remove blocker -> delete now requires confirmation modal with accept visible.
        snap.resources.skill_instances.clear();
        snap.resources.skill_definitions.clear();
        panel.root.modal(&cx, ids!(robotics_confirm)).close(&mut cx);
        let act2 = cx.capture_actions(|cx| {
            cx.widget_action(del_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()));
        });
        assert!(panel.handle_task_ui_actions(&mut cx, &act2, &mut backend, &snap));
        assert!(panel.root.modal(&cx, ids!(robotics_confirm)).is_open());
        assert!(panel.root.widget(&cx, ids!(robotics_confirm_accept)).visible());
        assert_eq!(
            panel.task_ui.pending_delete,
            Some(PendingTaskDelete::Local { task_ref })
        );
    }

    #[test]
    fn red_green_pr142_cloud_startup_binds_token_origin_and_never_leaks_across_servers() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel, mut backend) = setup_panel();
        let snap = backend.robotics.clone();
        panel.cloud_session.persist_enabled = false;
        panel.cloud_session.settings.use_local_demo_server = true;
        panel.cloud_session.settings.auto_login_preset_dev = true;
        panel.cloud_session.settings.cloud_url = "https://server-a.example".into();
        panel.cloud_session.settings.saved_token = Some("secret-server-a".into());
        panel.cloud_session.settings.saved_token_origin = Some("https://server-a.example".into());

        // Start auto-boot against local demo server: token_for_url MUST return None and boot via dora.
        panel.maybe_auto_boot_cloud(&mut cx);
        let local_url = panel.cloud_session.active_cloud_url.clone();
        assert_eq!(panel.cloud_session.settings.token_for_url(&local_url), None);
        wait_cloud_job(&mut cx, &mut panel, &mut backend, &snap);
        assert_eq!(panel.cloud_session.boot_phase, CloudBootPhase::Ready);
        assert_eq!(panel.cloud_session.current_subject(), Some("dora"));
        assert_ne!(panel.cloud_session.active_token, "secret-server-a");
        assert_eq!(
            panel.cloud_session.settings.saved_token_origin,
            dorobot_studio_core::cloud_bridge::canonical_http_origin(&local_url)
        );
        panel.runtime.stop_local_cloud_demo();

        // Bridge sign-in updates saved_token_origin; sign-out clears both token and origin.
        dorobot_studio_core::cloud_bridge::publish_session(
            "https://server-b.example:8443/api".into(),
            "tok-b".into(),
            Some("alice".into()),
            false,
            false,
            "ok".into(),
            1,
        );
        assert!(panel.pull_cloud_bridge());
        assert_eq!(
            panel.cloud_session.settings.saved_token_origin.as_deref(),
            Some("https://server-b.example:8443")
        );
        dorobot_studio_core::cloud_bridge::publish_session(
            "https://server-b.example:8443/api".into(),
            String::new(),
            None,
            false,
            false,
            "signed out".into(),
            0,
        );
        assert!(panel.pull_cloud_bridge());
        assert!(panel.cloud_session.settings.saved_token.is_none());
        assert!(panel.cloud_session.settings.saved_token_origin.is_none());
    }

    #[test]
    fn red_green_pr142_cloud_cache_isolated_across_accounts_and_stale_jobs_dropped() {
        let _bridge_guard = crate::CloudBridgeTestGuard::acquire();
        let (mut cx, mut panel, backend) = setup_panel();
        let snap = backend.robotics.clone();
        panel.cloud_session.persist_enabled = false;

        // Sign in as alice on server A with a cached task.
        dorobot_studio_core::cloud_bridge::publish_session(
            "https://server-a.example".into(),
            "tok-a".into(),
            Some("alice".into()),
            false,
            false,
            "ok".into(),
            1,
        );
        assert!(panel.pull_cloud_bridge());
        panel.task_ui.cloud_tasks.push(
            dorobot_studio_core::collection_task_client::CloudCollectionTask {
                task: CollectionTask::local(
                    "task-alice-secret",
                    "g1-01",
                    "unitree_g1_23dof_dex1",
                    vec!["head_rgb".into()],
                    &["reach".into()],
                )
                .unwrap(),
                created_by: Some("alice".into()),
                environment_mode: None,
                revision: Some(1),
            },
        );
        panel.task_ui.inspected_hub_item = Some(InspectedHubTask::Cloud("task-alice-secret".into()));

        // Spawn a pre-switch job under alice's generation.
        let (stale_tx, stale_rx) = mpsc::channel();
        panel.start_cloud_job("list_tasks", stale_rx);

        // Switching to bob on server A MUST immediately clear alice's task cache and bump gen.
        dorobot_studio_core::cloud_bridge::publish_session(
            "https://server-a.example".into(),
            "tok-b".into(),
            Some("bob".into()),
            false,
            false,
            "ok".into(),
            1,
        );
        assert!(panel.pull_cloud_bridge());
        assert!(panel.task_ui.cloud_tasks.is_empty());
        assert!(panel.task_ui.inspected_hub_item.is_none());

        // Even if a stale result is polled against a bumped generation, it must be discarded.
        let (stale_tx2, stale_rx2) = mpsc::channel();
        let old_gen = panel.task_ui.cloud_session_gen.wrapping_sub(1);
        panel.task_ui.cloud_in_flight = Some(("list_tasks".into(), old_gen, stale_rx2));
        stale_tx2
            .send(CloudJobResult::ListTasks(Ok(vec![
                dorobot_studio_core::collection_task_client::CloudCollectionTask {
                    task: CollectionTask::local(
                        "task-alice-stale",
                        "g1-01",
                        "unitree_g1_23dof_dex1",
                        vec!["head_rgb".into()],
                        &["reach".into()],
                    )
                    .unwrap(),
                    created_by: Some("alice".into()),
                    environment_mode: None,
                    revision: Some(1),
                },
            ])))
            .unwrap();
        assert!(!panel.poll_cloud_job(&mut cx, &snap));
        assert!(panel.task_ui.cloud_tasks.is_empty());
        drop(stale_tx);
    }
}

"""Robot morphology catalogue, deliberately independent of a physics engine.

UI selection is not readiness. An available asset preview is not a qualified
capture/training/runtime adapter. Existing G1 data retains its 16-value action
order; paired UR3 uses its own 14-value contract and cannot load a G1 policy.
"""
from copy import deepcopy
import hashlib
import json
from pathlib import Path
from robot_identity import source_identity
from task_workflows import CUSTOM_23_PAD_CENTER_POSTURE, CUSTOM_23_MEASURED_PLACEMENT_POSTURE
from ur3_hand_e_model import PROFILE_ID as UR3_HAND_E_ID,ACTION_NAMES as UR3_HAND_E_ACTION_NAMES,PHYSICAL_NAMES as UR3_HAND_E_PHYSICAL_NAMES

ROOT=Path(__file__).resolve().parents[2]
# Persisted task keys are opaque. This historical name does not identify U1 hardware.
G1_ID='g1u1-fixed-dex1-3cam'
G1_23_ID='g1-23dof-rev-1-0-dex1-3cam-candidate-v1'
UR3_ID='dual-ur3-2f85-3cam'
G1_ACTION_NAMES=tuple(f'{side}_{part}_joint' for side in ('left','right') for part in
    ('shoulder_pitch','shoulder_roll','shoulder_yaw','elbow','wrist_roll','wrist_pitch','wrist_yaw'))+('left_gripper','right_gripper')
G1_23_ACTION_NAMES=tuple(f'{side}_{part}_joint' for side in ('left','right') for part in
    ('shoulder_pitch','shoulder_roll','shoulder_yaw','elbow','wrist_roll'))+('left_gripper','right_gripper')
UR3_ACTION_NAMES=tuple(f'{side}_{part}_joint' for side in ('left','right') for part in
    ('shoulder_pan','shoulder_lift','elbow','wrist_1','wrist_2','wrist_3'))+('left_gripper','right_gripper')
CAMERA_CHANNELS=('head','left_wrist','right_wrist')
QUALIFIED_CUSTOM_23_ASSEMBLY='d25553986e318d84baab5f946de8639b99ace04c0726f10a2e934a0a3c38bf15'
_PROFILES={
    G1_ID:dict(id=G1_ID,title={'zh-CN':'G1 29轴 · 每臂7轴 · Dex1 · 三摄','en':'G1 29 DoF · 7 DoF/arm · Dex1 · three cameras'},
        family='manipulation',robot='unitree-g1-29dof-rev-1-0',mount='fixed-pelvis',arm_dofs=[7,7],
        grippers=['unitree-dex1','unitree-dex1'],camera_roles={'head':'environment','left_wrist':'left-wrist','right_wrist':'right-wrist'},
        action_names=list(G1_ACTION_NAMES),action_units=['rad']*14+['m','m'],
        action_dimension=16,state_dimension=16,available=True,reason='',
        adapter='g1-fixed-dex1-native-v1',model_compatibility='Exact model, physics, camera and environment hashes are required'),
    G1_23_ID:dict(id=G1_23_ID,title={'zh-CN':'G1 U1 23轴 · 自定义仿真装配 · 三摄','en':'G1 U1 23 DoF · custom simulation assembly · three cameras'},
        family='manipulation',robot='unitree-g1-23dof-rev-1-0',mount='fixed-pelvis-candidate',arm_dofs=[5,5],
        grippers=['unitree-dex1-candidate','unitree-dex1-candidate'],
        camera_roles={'head':'environment','left_wrist':'left-wrist','right_wrist':'right-wrist'},
        action_names=list(G1_23_ACTION_NAMES),action_units=['rad']*10+['m','m'],
        action_dimension=12,state_dimension=12,available=True,default_grasp_posture=CUSTOM_23_MEASURED_PLACEMENT_POSTURE,
        default_collection_variation=dict(position_jitter_m=0.,yaw_jitter_rad=0.,seed=98105),
        reason='',reason_en='',
        scope_notice='自定义仿真装配，可加载和录制。自动示教限近台已测配置；手动任务由用户控制、尚未评测。连续位姿域、硬件适配及模型技能未达标。',
        scope_notice_en='Custom simulation assembly: load and record. Automatic teaching is limited to tested nearbench configurations; manual tasks are user controlled and unassessed. Continuous poses, hardware fit and learned skills are unqualified.',
        readiness=dict(assembly_runtime=True,capture_contract=True,training_adapter=True,
            learned_policy_success=False,continuous_pose_domain=False,hardware_fit=False,native_window_workflow=False),
        adapter='g1-23-custom-dex1-native-v1',model_compatibility='Exact 23-axis twelve-action model/camera/task contract; historical 16-action models are incompatible'),
    UR3_ID:dict(id=UR3_ID,title={'zh-CN':'双 UR3 · 2F-85 · 三摄','en':'Dual UR3 · 2F-85 · three cameras'},
        family='manipulation',robot='paired-ur3-cb3',mount='dual-table-fixed',arm_dofs=[6,6],
        grippers=['robotiq-2f85','robotiq-2f85'],camera_roles={'head':'environment','left_wrist':'left-wrist','right_wrist':'right-wrist'},
        action_names=list(UR3_ACTION_NAMES),action_units=['rad']*12+['m','m'],
        action_dimension=14,state_dimension=14,available=False,
        reason='官方双臂资产已接入准备流程；夹爪联动、相机装配、14维数据及接触控制尚待验证',
        reason_en='Official arm assets are prepared separately; gripper linkage, camera mounts, 14-value data and contact control are not qualified',
        adapter=None,model_compatibility='Requires a paired-UR3 policy and its own robot/camera/action contract',
        gripper_requirements=dict(model='Robotiq 2F-85',independent_actuators_per_arm=1,
            mechanism='Parallel adaptive linkage; URDF mimic joints alone do not validate closed-chain contact dynamics',
            controller_units='Opening width in metres; calibrated conversion to drive angle must be implemented',
            source='https://github.com/robotiq/robotiq-ros/tree/2aa9724d6f74a24595ae1eadd9eae0176d447966/grippers/robotiq_description',
            revision='2aa9724d6f74a24595ae1eadd9eae0176d447966',
            drive_joint_suffix='robotiq_85_left_knuckle_joint',
            mimic_joints_per_arm=5,drive_range_rad=[0.,.8],
            qualified=False)),
    UR3_HAND_E_ID:dict(id=UR3_HAND_E_ID,title={'zh-CN':'双 UR3 · Hand-E · 三摄仿真候选','en':'Dual UR3 · Hand-E · three-camera simulation candidate'},
        family='manipulation',robot='paired-ur3-cb3-hand-e-candidate',mount='dual-table-fixed-candidate',arm_dofs=[6,6],
        grippers=['robotiq-hand-e-independent-pd-candidate']*2,
        camera_roles={'head':'environment','left_wrist':'left-wrist','right_wrist':'right-wrist'},
        action_names=list(UR3_HAND_E_ACTION_NAMES),action_units=['rad']*12+['m','m'],
        action_dimension=14,state_dimension=14,physical_state_dimension=16,physical_state_names=list(UR3_HAND_E_PHYSICAL_NAMES),
        available=False,runtime_ready=False,capture_ready=False,training_ready=True,policy_ready=False,hardware_fit_verified=False,
        readiness=dict(assembly_runtime=False,capture_contract=False,training_adapter=True,policy_adapter=False,
            automatic_teacher=False,learned_policy_success=False,continuous_pose_domain=False,hardware_fit=False),
        integration_qualification=dict(qualified_on='2026-11-30',
            scope='Captured-data training and fourteen-action policy transport; no learned task success qualification',
            observation_profile='nexus-balanced-rgbd-v3',episodes=5,samples=535,training_device='cpu',
            optimizer_updates=2,state_dimension=14,action_dimension=14,camera_count=3,
            native_control_steps=5,control_period_seconds=.02,teacher_motion_used=False,
            policy_source='actual-upstream-policy',model_success=False),
        reason='运行仿真前须准备并校验已发布的 Hand-E 装配资产；离线训练使用数据包内的精确模型契约',
        reason_en='Prepare and verify published Hand-E simulation assets before runtime use. Offline training uses the exact prepared bundle contract.',
        adapter=None,model_compatibility='Own model/action/camera/controller/physics identity; no compatibility with 2F-85 or G1 policies'),
}


def _prepared_ur3():
    directory=ROOT/'.cache/robot-profiles/dual-ur3'
    try:
        record=json.loads((directory/'prepared.json').read_text(encoding='utf-8'))
        urdf=directory/'dual_ur3_arms.urdf'
        declaration=json.loads((ROOT/'data/robot_profiles/dual-ur3/sources.json').read_text(encoding='utf-8'))
        if record.get('source_revision')!=declaration['revision']:return False
        if hashlib.sha256(urdf.read_bytes()).hexdigest()!=record.get('urdf_sha256'):return False
        for parts in record['converted'].values():
            for part in parts:
                path=(directory/'meshes'/part['filename']).resolve()
                if not path.is_relative_to((directory/'meshes').resolve()):return False
                if hashlib.sha256(path.read_bytes()).hexdigest()!=part['sha256']:return False
        return len(record['movable_joints'])==12 and not record['complete_assembly']
    except FileNotFoundError:return False


def _prepared_custom_23():
    """Read-only catalogue checks, independent of NumPy, CAD and GPU imports."""
    cache=ROOT/'.cache/robot-profiles/g1-23dof-custom'
    pointer=json.loads((cache/'current.json').read_text(encoding='utf-8'))
    if pointer['assembly_sha256']!=QUALIFIED_CUSTOM_23_ASSEMBLY:raise ValueError('Unexpected assembly identity in '+str(cache/'current.json'))
    directory=(cache/QUALIFIED_CUSTOM_23_ASSEMBLY).resolve()
    if not directory.is_relative_to(cache.resolve()):raise ValueError('Assembly escaped its cache: '+str(directory))
    raw=(directory/'assembly.json').read_bytes()
    if hashlib.sha256(raw).hexdigest()!=QUALIFIED_CUSTOM_23_ASSEMBLY:raise ValueError('Assembly checksum mismatch: '+str(directory/'assembly.json'))
    record=json.loads(raw)
    source=ROOT/'data/robot_profiles/g1-23dof'
    design_raw=(source/'custom-dex1.json').read_bytes().replace(b'\r\n',b'\n')
    body=json.loads((source/'sources.json').read_text(encoding='utf-8'))
    if (record['design_sha256']!=hashlib.sha256(design_raw).hexdigest()
            or record['body_sha256']!=body['body_sha256']):raise ValueError('Assembly source identity differs from '+str(source))
    for name,digest in record['files'].items():
        path=(directory/name).resolve()
        if not path.is_relative_to(directory) or hashlib.sha256(path.read_bytes()).hexdigest()!=digest:raise ValueError('Invalid assembly resource: '+str(path))
    return True


def profile_definition(profile_id):
    """Static contract fields; reading per-frame metadata never scans assets."""
    try:profile=deepcopy(_PROFILES[profile_id])
    except (KeyError,TypeError):raise ValueError('Unknown robot configuration') from None
    profile['schema']='dorobot.robot-profile.v1'
    profile['camera_channels']=list(CAMERA_CHANNELS)
    profile['status']='ready' if profile['available'] else 'preparing'
    return profile


class ProfileUnavailable(ValueError):
    def __init__(self,profile):
        super().__init__(profile.get('reason_en') or profile['reason'])
        self.issue=profile.get('issue')
        self.profile_id=profile['id']


def resource_issue(error,resource_id):
    winerror=getattr(error,'winerror',None)
    if winerror in (32,33):code='sharing_violation' if winerror==32 else 'lock_violation'
    elif isinstance(error,PermissionError):code='access_denied'
    elif isinstance(error,FileNotFoundError):code='missing'
    elif isinstance(error,(ValueError,KeyError,TypeError)):code='invalid'
    else:code='unavailable'
    return dict(code=code,resource_id=resource_id,path=str(error.filename) if getattr(error,'filename',None) else None,
        errno=getattr(error,'errno',None),winerror=getattr(error,'winerror',None),message=str(error))


def unavailable_profile(profile_id,issue):
    profile=profile_definition(profile_id)
    profile.update(available=False,status='unavailable',complete_assembly_ready=False,arm_geometry_ready=False,
        issue=issue,reason=issue['message'],reason_en=issue['message'])
    if 'readiness' in profile:profile['readiness'].update(assembly_runtime=False,capture_contract=False)
    if profile_id==UR3_HAND_E_ID:
        profile['readiness']['policy_adapter']=False
        profile['policy_ready']=False
    return profile


def get_profile(profile_id):
    try:return _get_profile(profile_id)
    except (OSError,ValueError,KeyError,TypeError) as error:
        if profile_id not in _PROFILES:raise
        return unavailable_profile(profile_id,resource_issue(error,profile_id))


def _get_profile(profile_id):
    profile=profile_definition(profile_id)
    if profile_id==UR3_HAND_E_ID:
        from ur3_hand_e_release import published_directory
        missing=None
        try:published_directory();ready=True
        except FileNotFoundError as error:ready=False;missing=resource_issue(error,profile_id)
        profile.update(arm_geometry_ready=False,complete_assembly_ready=False,sensor_candidate_qualified=False,
            source_declaration='data/robot_profiles/dual-ur3-hand-e/sources.json',
            assembly_declaration='data/robot_profiles/dual-ur3-hand-e/assembly.json',
            asset_preparation='tools/g1_workbench/prepare_ur3_hand_e.py',
            mechanism='independent-finger-PD engineering approximation; hardware gear synchronization is not modeled',
            physics_recipe=None,physics_qualified=False)
        profile.update(available=ready,status='ready' if ready else 'preparing',
            runtime_ready=ready,capture_ready=ready,manual_capture_ready=ready,camera_ready=ready,policy_ready=ready,
            arm_geometry_ready=ready,complete_assembly_ready=ready,sensor_candidate_qualified=ready,
            adapter='ur3-hand-e-contact-slew-v1' if ready else None,
            scope_notice='固定木块工作台：支持加载、手动控制、三摄录制、训练和策略推理。自动示教按已验收范围开放；模型抓取效果、连续位姿域与硬件匹配尚未验收。',
            scope_notice_en='Fixed blocks bench: load, manual control, three-camera recording, training and policy inference. Automatic teaching follows its qualified scope; learned grasp quality, continuous poses and hardware fit are unqualified.')
        profile['readiness'].update(assembly_runtime=ready,capture_contract=ready,manual_capture=ready,
            cameras=ready,policy_adapter=ready,learned_policy_success=False)
        from ur3_hand_e_teacher_gate import status as teacher_status
        teaching=teacher_status()
        profile['readiness']['automatic_teacher']=bool(ready and teaching['qualified'])
        profile['automatic_teacher_scope']=teaching
        if ready and teaching['qualified']:
            profile.update(scope_notice='固定木块工作台：支持左臂五个已验证起点的自动示教、三摄采集、训练与策略推理；模型抓取效果、连续位姿域和硬件匹配尚未验收。',
                scope_notice_en='Fixed blocks bench: left-arm teaching at five qualified discrete anchors, three-camera collection, training and policy inference. Learned grasp quality, continuous poses and hardware fit are unqualified.')
        if ready:
            profile.update(reason='',reason_en='',physics_recipe='contact-c94-v1',physics_qualified=True,
                simulation_contact_scope='Finite C2-left/C3-right trajectories; no continuous pose domain qualification',
                product_qualification='data/robot_profiles/dual-ur3-hand-e/manual-qualification.json')
        elif missing:profile['issue']=missing
    elif profile_id==UR3_ID:
        profile['arm_geometry_ready']=_prepared_ur3()
        profile['complete_assembly_ready']=False
        profile['source_declaration']='data/robot_profiles/dual-ur3/sources.json'
        profile['gripper_source_declaration']='data/robot_profiles/dual-ur3/gripper-sources.json'
        profile['asset_preparation']='tools/g1_workbench/prepare_ur3_assets.py'
        profile['assembly_declaration']='data/robot_profiles/dual-ur3/assembly.json'
        profile['physics_probe_adapter']='dual-ur3-arms-probe-v1'
        profile['physics_probe_scope']='Official 12-axis arms only; not the complete 14-action manipulation adapter'
        profile['sensor_candidate_qualified']=False
        profile['native_gripper_linkage']='Mimic URDF rejected until physical linkage/contact constraints are qualified'
    elif profile_id==G1_23_ID:
        from prepare_g1_23_assets import geometry_ready
        missing=None
        try:ready=_prepared_custom_23()
        except FileNotFoundError as error:
            ready=False;missing=resource_issue(error,profile_id)
        profile.update(available=ready,status='ready' if ready else 'preparing',
            arm_geometry_ready=ready or geometry_ready(),complete_assembly_ready=ready,
            source_declaration='data/robot_profiles/g1-23dof/sources.json',
            asset_preparation='tools/g1_workbench/prepare_g1_23_assets.py',
            body_dofs=23,waist_dofs=1,assembled_scalar_joints_candidate=27,
            commercial_target='User-confirmed G1 U1, 23-axis body',commercial_sku_mapping_verified=False,
            terminal_links=['left_wrist_roll_rubber_hand','right_wrist_roll_rubber_hand'],
            tool_mount_qualified=False,sensor_candidate_qualified=ready,
            custom_simulation_design='data/robot_profiles/g1-23dof/custom-dex1.json',
            custom_simulation_preparation='tools/g1_workbench/prepare_g1_23_custom.py',
            custom_simulation_model='g1-23-rev1-custom-plug-dex1-standalone-v1',
            hardware_fit_verified=False, simulation_contact_qualified=True,
            simulation_contact_scope=dict(environment='g1-nearbench-blocks', posture=CUSTOM_23_MEASURED_PLACEMENT_POSTURE,
                left_block_pick_place=True, positions_tested=5, qualification_seeds=list(range(98103,98108)),
                position_jitter_m=.001,yaw_jitter_rad=.02,continuous_domain_qualified=False,
                nominal_zero_jitter_presets_tested=[0,1,2,3,4],
                nominal_max_penetration_m=.0013294317607182027,
                qualified_postures=[CUSTOM_23_PAD_CENTER_POSTURE,CUSTOM_23_MEASURED_PLACEMENT_POSTURE],
                qualification_cases=dict(nominal=5,recipe_perturbed=5),
                evidence='tmp/g1-structure-audit-20261129/delivery-v3-matrix-20261130/report.json',
                repeatability='Ten finite v3 trials only; the unchanged penetration limit is 2 mm. Historical v2 tasks retain their frozen teacher.'),
            sensor_sampling_check=dict(scope='Single synchronized three-camera simulation tick at index 0',
                contract='dorobot.custom-23-sensor-sampling.v1', sample_scene='g1-nearbench-blocks'),
            integration_qualification=dict(scope='Three preset integration smoke; two optimizer updates and twelve-value inference only',
                samples=354,episodes=3,model_success=False,evidence='tmp/profile-integration-qualification/run-v1/report.json'),
            qualified_assembly_sha256=QUALIFIED_CUSTOM_23_ASSEMBLY,
            physics_probe_scope='Custom simulation assembly and twelve-action capture/training adapter; no learned-skill or hardware certification')
        profile['readiness']['assembly_runtime']=ready
        profile['readiness']['capture_contract']=ready
        if not ready:
            profile.update(reason='请准备并校验已验证版本的自定义仿真装配资源。',
                reason_en='Prepare and verify the qualified custom simulation assembly assets before loading.')
            if missing:
                profile.update(issue=missing,reason=missing['message'],reason_en=missing['message'])
    else:
        profile['source_identity']=source_identity()
        profile['arm_geometry_ready']=(ROOT/'data/g1_workbench/g1_workbench.urdf').is_file()
        profile['complete_assembly_ready']=profile['arm_geometry_ready']
    return profile


def catalogue(scan=None):
    if scan is None:return [get_profile(profile_id) for profile_id in _PROFILES]
    profiles=[]
    for identifier in _PROFILES:
        row=scan.rows('robot_profiles',identifier,lambda:[_get_profile(identifier)],identifier=identifier,fallback=profile_definition(identifier))[0]
        if row.get('issue') and 'stale' in row:
            row=dict(unavailable_profile(identifier,row['issue']),stale=row['stale'])
        elif row.get('issue'):
            scan.issues.append(dict(row['issue'],collection='robot_profiles'))
        profiles.append(row)
    return profiles


def require_runnable_profile(profile_id):
    profile=get_profile(profile_id)
    if not profile['available']:raise ProfileUnavailable(profile)
    if not profile['complete_assembly_ready']:raise ValueError('Prepare robot assembly assets before loading this configuration')
    return profile


def require_training_profile(profile_id):
    # Offline Hand-E training checks its explicit prepared data model in vla.run.
    # It must never depend on the live product pointer/manual capture receipt.
    profile=profile_definition(profile_id) if profile_id==UR3_HAND_E_ID else require_runnable_profile(profile_id)
    if profile_id==UR3_HAND_E_ID and not profile['readiness'].get('training_adapter',False):
        raise ValueError('Hand-E training adapter requires separate captured-data/training contract qualification')
    return profile


def require_policy_profile(profile_id):
    profile=require_runnable_profile(profile_id)
    if profile_id==UR3_HAND_E_ID and not profile['readiness'].get('policy_adapter',False):
        raise ValueError('Hand-E policy adapter requires separate fourteen-action inference qualification')
    return profile


def validate_action_layout(profile_id,names):
    """Never pad a smaller morphology or reorder named actions implicitly."""
    expected=get_profile(profile_id)['action_names']
    if list(names)!=expected:raise ValueError('Policy/dataset action layout differs from the selected robot configuration')
    return expected


def require_capture_scope(task,environment,*,workflow=None,automatic=False):
    """Qualification of a body is separate from qualification of its teacher."""
    from robot_contracts import profile_id
    selected_profile=profile_id(task)
    from task_workflows import UR3_BLOCK_TEMPLATE
    if selected_profile!=UR3_HAND_E_ID and task.get('workflow',{}).get('template_id')==UR3_BLOCK_TEMPLATE:
        raise ValueError('The Hand-E block teacher cannot control another robot configuration')
    if selected_profile==UR3_HAND_E_ID:
        from task_workflows import resolve_workflow,UR3_BLOCK_TEMPLATE
        frozen=resolve_workflow(task);selected=frozen if workflow is None else workflow
        if selected!=frozen:raise ValueError('Hand-E collection must use the frozen task workflow')
        if selected['collection']['method']=='manual':
            if automatic:raise ValueError('Hand-E automatic teacher requires its own qualified block task template')
            return
        if selected['template_id']!=UR3_BLOCK_TEMPLATE or environment.get('id')!='dual-ur3-hande-fixed-bench-25mm-v1':
            raise ValueError('Hand-E automatic teacher requires its own fixed-bench block task template')
        if automatic:
            from ur3_hand_e_teacher_gate import require_qualified
            require_qualified()
        return
    if selected_profile!=G1_23_ID:return
    from task_workflows import resolve_workflow,default_workflow,CUSTOM_23_QUALIFIED_GRASP_POSTURES
    frozen=resolve_workflow(task);selected=frozen if workflow is None else workflow
    if selected['collection']['method']!='agent':
        if automatic:raise ValueError('This frozen task uses user-controlled collection; automatic teaching is not enabled')
        return
    if selected!=frozen:raise ValueError('Automatic collection must use the frozen task workflow')
    if selected['success']['kind']!='pick-place' or environment.get('id')!='g1-nearbench-blocks':
        raise ValueError('Custom 23 automatic teaching is qualified only for nearbench pick-place; use user-controlled manual collection elsewhere')
    if selected.get('posture_profile') not in CUSTOM_23_QUALIFIED_GRASP_POSTURES:
        raise ValueError('This custom 23 posture is not qualified for automatic teaching; historical tasks and recordings are preserved')
    variation=selected['collection']['variation'];reference=default_workflow('pick-place-left')['collection']['variation']
    if (variation['object_positions_m']!=reference['object_positions_m']
            or (variation['position_jitter_m'],variation['yaw_jitter_rad']) not in ((0.,0.),(.001,.02))):
        raise ValueError('Custom 23 automatic teaching is limited to the original five anchors and tested variation recipes; continuous pose domains are unqualified')

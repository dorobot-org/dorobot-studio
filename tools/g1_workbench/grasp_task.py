"""Shared real-contact pick-place setup, teacher and outcome evaluator.

Only episode reset can choose object/robot initial poses. Manipulation uses
position commands and native dynamics; no attachment or object-following API.
The privileged teacher is separate from the policy's RGB/language/joint input.
"""
import copy
import numpy as np
from nexus_model import home_position
from spatial import transform,rotation_from_rpy,rotation_vector

SCENE='g1-nearbench-blocks'
TEACHER='contact-pick-place-v2'
PICK_PLACE_EVALUATION_PROTOCOL='dorobot.g1-pick-place.reset-clock-terminal-score.v1'
FINGER_LINKS=('left_dex1_finger_link_1','left_dex1_finger_link_2')
FIXED_CONTROLLER_TARGETS={'waist_pitch_joint':-.05}
GRASP_TCP_LOCAL=(.144,0.,0.)
READY_ARM=dict(left_shoulder_pitch_joint=-1.2061663859402505,left_shoulder_roll_joint=.58611202110753,
    left_shoulder_yaw_joint=1.8094759869506487,left_elbow_joint=2.028673182313022,
    left_wrist_roll_joint=1.3181777310967449,left_wrist_pitch_joint=1.2776028371679862,
    left_wrist_yaw_joint=.22099632052588625)
ROTATION=np.array([[0.,0.,1.],[0.,1.,0.],[-1.,0.,0.]])
READY_ARM_YAW_MINUS90=dict(left_shoulder_pitch_joint=-.8416390292281873,left_shoulder_roll_joint=.8409437322601551,
    left_shoulder_yaw_joint=-1.0442965365512302,left_elbow_joint=.33365187803369495,
    left_wrist_roll_joint=.20733033435293413,left_wrist_pitch_joint=.48206974954348286,
    left_wrist_yaw_joint=-1.274986221830812)
ROTATION_YAW_MINUS90=np.array([[0.,1.,6.123233995736766e-17],[0.,6.123233995736766e-17,-1.],[-1.,0.,0.]])


def posture_profile(task):
    """Resolve a frozen posture without promoting absent legacy metadata."""
    from task_workflows import (DEFAULT_GRASP_POSTURE, LEGACY_GRASP_POSTURE, CUSTOM_23_GRASP_POSTURE,
                                CUSTOM_23_PAD_CENTER_POSTURE, CUSTOM_23_PAD_CENTER_X_M, CUSTOM_23_MEASURED_PLACEMENT_POSTURE)
    selected=_workflow(task).get('posture_profile',LEGACY_GRASP_POSTURE)
    if selected in (CUSTOM_23_GRASP_POSTURE, CUSTOM_23_PAD_CENTER_POSTURE, CUSTOM_23_MEASURED_PLACEMENT_POSTURE):
        import json
        from g1_23_model import SOURCE
        from robot_profiles import G1_23_ACTION_NAMES
        design=json.loads((SOURCE/'custom-dex1.json').read_text(encoding='utf-8'))
        profile = dict(id=selected,ready_pose_id=design['identity']+'.ready.v1',
            teacher_id='g1-23-contact-pick-place-v1',rotation_id='jaw-axis-world-y.v1',
            world_jaw_axis=[0.,1.,0.],rotation_world_from_gripper=None,
            ready_arm=dict(zip(G1_23_ACTION_NAMES[:5],design['ready_left_arm_rad'],strict=True)))
        if selected in (CUSTOM_23_PAD_CENTER_POSTURE, CUSTOM_23_MEASURED_PLACEMENT_POSTURE):
            profile.update(teacher_id='g1-23-contact-pick-place-v2', task_center_gripper_base_x_m=CUSTOM_23_PAD_CENTER_X_M)
        if selected == CUSTOM_23_MEASURED_PLACEMENT_POSTURE:
            from g1_23_placement import MODE
            profile.update(teacher_id='g1-23-contact-pick-place-v3', placement_controller=MODE)
        return profile
    modern=selected==DEFAULT_GRASP_POSTURE
    return dict(id=selected,ready_pose_id=DEFAULT_GRASP_POSTURE if modern else 'g1.nearbench-ready.v1',
        teacher_id='contact-pick-place-v3' if modern else TEACHER,
        rotation_id='g1.nearbench-topdown-yaw-minus90.rotation.v1' if modern else 'g1.nearbench-topdown.rotation.v2',
        ready_arm=copy.deepcopy(READY_ARM_YAW_MINUS90 if modern else READY_ARM),
        rotation_world_from_gripper=(ROTATION_YAW_MINUS90 if modern else ROTATION).tolist())


def _posture_context(task):
    profile=posture_profile(task)
    result=dict(posture_profile=profile['id'],ready_pose_id=profile['ready_pose_id'],
        grasp_rotation_id=profile['rotation_id'],rotation_world_from_gripper=profile['rotation_world_from_gripper'])
    if 'world_jaw_axis' in profile:result['world_jaw_axis']=list(profile['world_jaw_axis'])
    if 'task_center_gripper_base_x_m' in profile:
        result['task_center_gripper_base_x_m']=profile['task_center_gripper_base_x_m']
    if 'placement_controller' in profile:
        result['placement_controller']=profile['placement_controller']
    return result


def _require_context_posture(task,context):
    from task_workflows import LEGACY_GRASP_POSTURE
    expected=_posture_context(task)
    # Historical v2 contexts are readable; a v3 episode must identify itself.
    if context.get('posture_profile',LEGACY_GRASP_POSTURE)!=expected['posture_profile']:
        raise ValueError('Pick-place context posture_profile differs from the frozen task')
    for key,value in expected.items():
        if (expected['posture_profile']!=LEGACY_GRASP_POSTURE and key not in context) or (key in context and context[key]!=value):
            raise ValueError('Pick-place context '+key+' differs from the frozen posture')
    teacher=context.get('reference_teacher',{}).get('id')
    if teacher is not None and teacher!=posture_profile(task)['teacher_id']:
        raise ValueError('Pick-place context teacher differs from the frozen posture')


def grasp_position(sim):
    return grasp_pose(sim)[:3,3]


def grasp_pose(sim):
    if getattr(sim,'robot_model',None) is not None:
        return sim.physics.transforms['left_grasp_tcp']
    return sim.physics.transforms['left_dex1_base_link']@transform(GRASP_TCP_LOCAL,np.eye(3))


def _grasp_frame(sim,task):
    custom=getattr(sim,'robot_model',None)
    profile=posture_profile(task)
    if ('world_jaw_axis' in profile) != (custom is not None):
        raise ValueError('Grasp posture and loaded robot morphology differ')
    if custom is not None:
        if task.get('model_sha256',custom.digest)!=custom.digest:
            raise ValueError('Custom grasp task and simulation model differ')
        return dict(grasp_tcp_local_m=[custom.assembly['aperture']['reference_x_m'],custom.assembly['aperture']['tcp_y_m'],0.],
            grasp_frame_contract='dex1.standalone-jaw-section.v1',
            grasp_frame_basis='Standalone mesh opposing pad-plane section in the custom assembly',model_sha256=custom.digest)
    return dict(grasp_tcp_local_m=list(GRASP_TCP_LOCAL),grasp_frame_contract='dex1.contact-tip.v1',
        grasp_frame_basis='Pinned dex1_col_1/2 collision mesh inner protrusions near local X .142..1433 m; separate from the existing .12 m generic TCP')


def _workflow(task):
    from task_workflows import resolve_workflow
    workflow=resolve_workflow(task)
    if workflow['success']['kind']!='pick-place':raise ValueError('This helper requires a pick-place task')
    return workflow


def setup_episode(sim,task,*,seed,index=0,position_index=None):
    workflow=_workflow(task);condition=workflow['success'];variation=workflow['collection']['variation'];profile=posture_profile(task)
    frame=_grasp_frame(sim,task)
    if sim.environment['id']!=SCENE or sim.physics.base_mode!='fixed':
        raise ValueError('Contact pick-place requires the fixed-base nearbench scene')
    from environment_catalog import normalize_environment_contract
    if normalize_environment_contract(task.get('environment_contract'))!=normalize_environment_contract(sim.environment_contract):
        raise ValueError('Frozen pick-place task environment differs from the loaded nearbench scene')
    if type(seed) is not int or not 0<=seed<2**32 or type(index) is not int or index<0:raise ValueError('Pick-place needs a finite seed and nonnegative episode index')
    choice=index%5 if position_index is None else position_index
    if type(choice) is not int or not 0<=choice<5:raise ValueError('Pick-place position_index must be 0..4')
    rng=np.random.default_rng(seed);point=np.asarray(variation['object_positions_m'][choice],dtype=float).copy()
    point[:2]+=rng.uniform(-variation['position_jitter_m'],variation['position_jitter_m'],size=2)
    yaw=float(rng.uniform(-variation['yaw_jitter_rad'],variation['yaw_jitter_rad']))
    pose=transform(point,rotation_from_rpy([0.,0.,yaw]))
    custom=getattr(sim,'robot_model',None)
    if custom is None:
        joints={name:home_position(name) for name in sim.names}
        joints.update(left_dex1_finger_joint_1=.0245,left_dex1_finger_joint_2=.0245)
    else:
        joints={c['name']:c['home'] for c in custom.controller}
    joints.update(profile['ready_arm'])
    sim.reset(joint_positions=joints,object_poses={condition['object_id']:pose.tolist()})
    if sim.time!=0. or sim.sequence!=0:raise RuntimeError('Pick-place reset must restore the episode clock to zero')
    sim.target=None
    # One frozen ordinary joint target offsets the measured nearbench torso
    # gravity sag. It never depends on block position and is shared by teacher,
    # policy rollout and live execution; gains/effort/global Home are unchanged.
    sim.fixed_task_targets=dict(FIXED_CONTROLLER_TARGETS) if custom is None else {}
    if sim.fixed_task_targets:sim.command(sim.fixed_task_targets)
    marker=sim.physics.world_from_objects[condition['target_id']]
    placement=[float(marker[0,3]),float(marker[1,3]),.74]
    context=dict(schema='dorobot.g1-pick-place-episode.v1',seed=seed,index=index,position_index=choice,
        task_revision=task.get('revision'),generation_method='native-contact-episode-setup',independent_demonstration=True,
        reference_teacher=dict(id=profile['teacher_id'],pose_ik='bounded-position-jaw-axis-v1' if custom else 'bounded-monotone-damped-pose-v1',joint_integral_gain=.4),
        start_sim_time=float(sim.time),initial_object_pose=sim.physics.world_from_objects[condition['object_id']].tolist(),
        placement_center=placement,target_marker_pose=marker.tolist(),**_posture_context(task),
        initial_robot_positions=joints,initial_tcp=sim.pose('left')['position'],object_yaw_rad=yaw,
        initial_grasp_tcp=grasp_position(sim).tolist(), initial_world_from_grasp_tcp=grasp_pose(sim).tolist(),**frame,
        fixed_controller_id='g1-23.fixed-pelvis-waist-yaw-home.v1' if custom else 'g1.nearbench-waist-hold.v1',
        fixed_controller_targets=dict(sim.fixed_task_targets))
    context['geometry_quality']=dict(schema='dorobot.g1-grasp-geometry.v1',max_penetration_m=condition['max_penetration_m'],
        semantics='Engineering collision-proxy quality threshold, not a hardware accuracy claim')
    context['solver_params']=copy.deepcopy(sim.environment.get('physics',{}).get('solver_params'))
    sim.task_diagnostics=dict(kind='pick-place',setup=copy.deepcopy(context))
    return context


def observation_context(sim,task):
    """Snapshot a passive episode start without reset, commands or IK."""
    condition=_workflow(task)['success']
    from environment_catalog import normalize_environment_contract
    if sim.environment['id']!=SCENE or sim.physics.base_mode!='fixed':
        raise ValueError('Contact pick-place requires the fixed-base nearbench scene')
    if normalize_environment_contract(task.get('environment_contract'))!=normalize_environment_contract(sim.environment_contract):
        raise ValueError('Frozen pick-place task environment differs from the loaded nearbench scene')
    marker=sim.physics.world_from_objects[condition['target_id']]
    return dict(schema='dorobot.g1-pick-place-episode.v1',generation_method='passive-physical-observation',
        task_revision=task.get('revision'),**_posture_context(task),start_sim_time=float(sim.time),initial_sim_time=float(sim.time),
        initial_sequence=int(sim.sequence),initial_object_pose=sim.physics.world_from_objects[condition['object_id']].tolist(),
        placement_center=[float(marker[0,3]),float(marker[1,3]),.74],target_marker_pose=marker.tolist(),
        initial_world_from_grasp_tcp=grasp_pose(sim).tolist(),**_grasp_frame(sim,task))


class GraspEvaluator:
    """Measure bilateral lift followed by a released, stable placement.

    Solver impulses are sampled at 10 Hz. They are diagnostics, never policy
    inputs; every diagnostic stores its native simulation timestamp explicitly.
    """
    def __init__(self,task,context):
        _require_context_posture(task,context)
        self.condition=_workflow(task)['success'];self.context=copy.deepcopy(context)
        self.started=float(context.get('initial_sim_time',context.get('start_sim_time',0.)));self.previous_time=self.started
        self.previous_pose=np.asarray(context['initial_object_pose'],dtype=float)
        self.initial_z=float(self.previous_pose[2,3]);self.lift_verified=False;self.bilateral_lift_seconds=0.
        self.held_seconds=0.;self.last=None
        self.completion_time=None;self.first_completion_time=None
        self.geometry=None;self.geometry_tick=None;self.max_penetration=0.;self.geometry_violation=False

    def _geometry(self,sim):
        tick=(sim.time,sim.sequence)
        if self.geometry_tick==tick:return
        geometry=sim.physics.diagnostic_geometry(FINGER_LINKS,self.condition['object_id'])
        if (not geometry.get('available') or geometry.get('source')!='parry-current-native-collision-proxy-sat-f64'
                or abs(float(geometry.get('sim_time',-1))-float(sim.time))>1e-7 or geometry.get('sequence')!=sim.sequence):
            raise ValueError('Native collision geometry does not match the measured physics tick')
        pairs=geometry.get('pairs',[])
        if len(pairs)!=2 or {p.get('link') for p in pairs}!=set(FINGER_LINKS):raise ValueError('Native geometry must cover both measured finger proxies')
        depths=[]
        for pair in pairs:
            distance=pair.get('signed_distance_m')
            if pair.get('object_id')!=self.condition['object_id'] or isinstance(distance,bool) or not isinstance(distance,(int,float)) or not np.isfinite(distance):
                raise ValueError('Native finger/object signed geometry is unavailable or nonfinite')
            depths.append(max(0.,-float(distance)))
        depth=max(depths);self.max_penetration=max(self.max_penetration,depth)
        self.geometry_violation=self.geometry_violation or depth>self.condition['max_penetration_m']+1e-7
        self.geometry=dict(schema='dorobot.g1-grasp-geometry.v1',native=copy.deepcopy(geometry),penetration_m=depth,
            max_observed_penetration_m=self.max_penetration,max_allowed_penetration_m=self.condition['max_penetration_m'],
            violation_latched=self.geometry_violation,quality_valid=not self.geometry_violation,
            semantics='Current exact native convex collision proxies; engineering quality gate, not hardware accuracy',
            sampling_semantics='Teacher and policy check every .02s (50 Hz); not continuous certification of every native .0025s substep')
        self.geometry_tick=tick

    def observe_geometry(self,sim):
        """Refresh paused diagnostics without moving the 10 Hz score clock."""
        self._geometry(sim)
        result=copy.deepcopy(self.last) if self.last is not None else dict(kind='pick-place',success=None,done=False)
        now=float(sim.time)
        result.update(sim_time=now,sim_seconds=max(0.,now-self.started),geometry_quality=copy.deepcopy(self.geometry),
            last_score_sim_time=self.previous_time if self.last is not None else None,
            score_is_current=self.last is not None and abs(now-self.previous_time)<=1e-8,
            diagnostic_only=True)
        sim.task_diagnostics=copy.deepcopy(result)
        return result

    def update(self,sim,*,valid_action=True,contacts=None,force_score=False):
        now=float(sim.time);elapsed=max(0.,now-self.started);dt=now-self.previous_time
        if dt<-1e-8:raise ValueError('Episode clock reset while pick-place evaluation was active')
        self._geometry(sim)
        immediate_geometry_failure=self.geometry_violation and (not self.last or self.last.get('success') is not False)
        crossing_deadline=self.previous_time-self.started<self.condition['timeout_seconds']-1e-8 and elapsed+1e-8>=self.condition['timeout_seconds']
        if self.last and not immediate_geometry_failure and (not force_score or dt<=1e-8) and dt<.1-1e-8 and not crossing_deadline:
            cached=copy.deepcopy(self.last);cached['geometry_quality']=copy.deepcopy(self.geometry)
            cached['sim_time']=now;cached['sim_seconds']=elapsed
            cached['last_score_sim_time']=self.previous_time;cached['score_is_current']=abs(now-self.previous_time)<=1e-8
            sim.task_diagnostics=copy.deepcopy(cached)
            return cached
        pose=np.asarray(sim.physics.world_from_objects[self.condition['object_id']],dtype=float)
        if pose.shape!=(4,4) or not np.isfinite(pose).all():raise ValueError('Pick-place object pose is nonfinite')
        velocity=float(np.linalg.norm(pose[:3,3]-self.previous_pose[:3,3])/dt) if dt>1e-8 else 0.
        angular=float(np.linalg.norm(rotation_vector(pose[:3,:3]@self.previous_pose[:3,:3].T))/dt) if dt>1e-8 else 0.
        if contacts is None:contacts=sim.physics.diagnostic_contacts()
        reset_invalid=(now==0. and sim.sequence==0 and contacts.get('available') is False and contacts.get('sample_valid') is False
            and contacts.get('source')=='nexus-debug-contact-impulses' and contacts.get('sim_time')==0.
            and 'sample_substep_ending_time' in contacts and contacts['sample_substep_ending_time'] is None and contacts.get('normal_contacts')==[]
            and contacts.get('reason')=='No solver contact sample exists after initialization/reset until a physics step completes')
        if contacts.get('available') is not True and not reset_invalid:
            raise ValueError('Native solver contact diagnostics are unavailable at the current tick')
        sample_valid=not reset_invalid
        if contacts.get('sample_valid') is False and not reset_invalid:
            raise ValueError('Native solver contact sample validity is inconsistent with the current tick')
        if (sample_valid and not contacts.get('available')) or 'normal_contacts' not in contacts:raise ValueError('Native pick-place contact diagnostics are unavailable; rebuild the canonical runtime')
        if abs(float(contacts['sim_time'])-now)>1e-7:raise ValueError('Contact diagnostics do not match the measured physics tick')
        pairs=[c for c in contacts['normal_contacts'] if c.get('other_object_id')==self.condition['object_id'] and c.get('normal_impulse',0)>1e-8]
        fingers={c['link'] for c in pairs if c['link'] in ('left_dex1_finger_link_1','left_dex1_finger_link_2')}
        bilateral=len(fingers)==2;lift=float(pose[2,3]-self.initial_z)
        scoring_gap=dt>.1+1e-7
        if bilateral and lift>=self.condition['min_lift_m'] and not scoring_gap:
            self.bilateral_lift_seconds+=max(0.,dt)
            if self.bilateral_lift_seconds+1e-9>=.1:self.lift_verified=True
        else:self.bilateral_lift_seconds=0.
        destination=np.asarray(self.context['placement_center'])
        distance=float(np.linalg.norm(pose[:2,3]-destination[:2]));height_error=abs(float(pose[2,3]-destination[2]))
        finger_positions=[float(sim.physics.positions[sim.names.index(f'left_dex1_finger_joint_{i}')]) for i in (1,2)]
        custom=getattr(sim,'robot_model',None)
        open_gripper=(custom.width(*finger_positions)>.06 if custom is not None else min(finger_positions)>.015)
        clearance=float(grasp_position(sim)[2])-float(pose[2,3]);clear=clearance>.03
        velocities=np.asarray(sim.physics.velocities)
        body_stable=bool(np.isfinite(velocities).all() and np.isfinite(sim.physics.positions).all() and np.max(np.abs(velocities))<.15)
        released=not fingers and open_gripper and clear
        eligible=bool(valid_action and not scoring_gap and not self.geometry_violation and self.lift_verified and distance<self.condition['tolerance_m'] and height_error<.008
            and released and velocity<.02 and angular<.2 and body_stable)
        self.held_seconds=self.held_seconds+max(0.,dt) if eligible else 0.
        # Only a continuously maintained completion achieved within the task
        # budget can remain successful. A past timeout cannot become a late
        # success, and a released object moved later cancels current success.
        if not eligible:self.completion_time=None
        if (eligible and self.completion_time is None and self.held_seconds+1e-9>=self.condition['hold_seconds']
                and elapsed<=self.condition['timeout_seconds']+1e-8):
            self.completion_time=now
            if self.first_completion_time is None:self.first_completion_time=now
        success=eligible and self.completion_time is not None
        timeout=elapsed+1e-8>=self.condition['timeout_seconds']
        self.last=dict(kind='pick-place',done=bool(success or timeout or self.geometry_violation),success=bool(success) if success or timeout or self.geometry_violation else None,
            reason='Collision-proxy penetration exceeded the engineering quality limit' if self.geometry_violation else 'Verified contact lift, placement, release and stable hold' if success else 'Task simulation budget exhausted' if timeout else 'Awaiting physical pick-place conditions',
            sim_time=now,sim_seconds=elapsed,held_seconds=self.held_seconds,distance_m=distance,height_error_m=height_error,
            last_score_sim_time=now,score_is_current=True,
            first_completion_sim_time=self.first_completion_time,current_completion_sim_time=self.completion_time,
            completion_deadline_sim_time=self.started+self.condition['timeout_seconds'],
            score_sample_interval_seconds=max(0.,dt),score_sample_gap=scoring_gap,
            lift_m=lift,lift_verified=self.lift_verified,bilateral_contact=bilateral,released=released,body_stable=body_stable,
            object_speed_mps=velocity,object_angular_speed_radps=angular,object_position=pose[:3,3].tolist(),
            velocity_semantics='pose-difference estimates at scoring ticks (normally 10 Hz, also terminal); not continuous native body-velocity readback',
            grasp_tcp_local_m=self.context.get('grasp_tcp_local_m',list(GRASP_TCP_LOCAL)),world_from_grasp_tcp=grasp_pose(sim).tolist(),
            grasp_tcp_clearance_m=clearance,grasp_frame_contract=self.context.get('grasp_frame_contract','dex1.contact-tip.v1'),
            geometry_quality=copy.deepcopy(self.geometry),
            contact_sample=dict(sim_time=contacts['sim_time'],sample_substep_seconds=contacts['sample_substep_seconds'],normal_contacts=pairs,
                solver_sample_valid=sample_valid,reset_semantics='No post-reset solver contact measurement exists until the first physics step'),
            physical_success_definition='Bilateral solver contact lift >= min_lift; placement XY/height; measured open jaws and no finger contact; TCP clear; stable object and robot hold; no observed collision-proxy penetration beyond the engineering quality limit')
        self.previous_pose=pose.copy();self.previous_time=now
        sim.task_diagnostics=copy.deepcopy(self.last)
        return copy.deepcopy(self.last)


def custom_grasp_phases(start, point, destination):
    """5-axis nearbench Cartesian path. Widths use the calibrated inner gap in metres."""
    hover = point + [-.025, 0., .055]
    lift = point + [0., 0., .055]
    above = destination + [0., 0., .055]
    withdraw = destination + [-.025, 0., .055]
    return [
        ('align', start, hover, 1., .075), ('approach', hover, point, .9, .075),
        ('pose-settle', point, point, .6, .075), ('close', point, point, 1.3, 0.),
        ('lift', point, lift, 1.5, 0.), ('transfer', lift, above, 1.3, 0.),
        ('lower', above, destination, 1.4, 0.), ('place-correct', destination, destination, .8, 0.),
        ('release', destination, destination, 1.4, .075),
        ('retreat', destination, withdraw, 1.1, .075), ('settle', withdraw, withdraw, 1.1, .075),
    ]


class GraspTeacher:
    """Cartesian waypoints with bounded joint PD requests, never object updates."""
    def __init__(self,sim,task,context):
        self.sim=sim;self.task=task;self.context=copy.deepcopy(context);self.evaluator=GraspEvaluator(task,context)
        profile=posture_profile(task);self.rotation=np.asarray(profile['rotation_world_from_gripper'])
        self.names=list(profile['ready_arm']);self.indices=np.asarray([sim.names.index(name) for name in self.names])
        self.desired=sim.physics.positions[self.indices].copy();self.integral=np.zeros(len(self.names))
        self.jaw_axis=profile.get('world_jaw_axis')
        self.task_offset = None
        if 'task_center_gripper_base_x_m' in profile:
            calibration_x = sim.robot_model.assembly['aperture']['reference_x_m']
            self.task_offset = (profile['task_center_gripper_base_x_m'] - calibration_x, 0., 0.)
        point=np.asarray(context['initial_object_pose'])[:3,3];destination=np.asarray(context['placement_center'])
        hover=point+[0.,0.,.04];lift=point+[0.,0.,.04];above=destination+[0.,0.,.04]
        start=self.task_position()
        self.phases=[('align',start,hover,.8,.0245),('approach',hover,point,.8,.0245),
            ('pose-settle',point,point,.6,.0245),('close',point,point,1.5,-.02),('lift',point,lift,1.4,-.02),('transfer',lift,above,1.4,-.02),
            ('lower',above,destination,1.4,-.02),('place-correct',destination,destination,.8,-.02),('release',destination,destination,1.5,.0245),
            ('retreat',destination,above,1.,.0245),('settle',above,above,1.,.0245)]
        if self.jaw_axis is not None:
            self.phases = custom_grasp_phases(start, point, destination)
        self.phase_index=0;self.phase_started=float(sim.time);self.previous_time=float(sim.time);self.failure=None
        self.next_plan=self.phase_started;self.last_plan_phase=None
        self.placement=destination;self.release_point=None
        self.placement_feedback = None
        if 'placement_controller' in profile:
            from g1_23_placement import MeasuredPlacement
            self.placement_feedback = MeasuredPlacement(sim.environment, destination)
            self.placement_start = self.phase_started + sum(
                phase[3] for phase in self.phases[:next(i for i,p in enumerate(self.phases) if p[0]=='lower')])

    def task_position(self):
        """Measured center used by this teacher for Cartesian motion and feedback."""
        if self.task_offset is None:
            return grasp_position(self.sim)
        device = grasp_pose(self.sim)
        return device[:3, 3] + device[:3, :3] @ self.task_offset

    def _timed_target(self, now):
        sim=self.sim
        while self.phase_index<len(self.phases)-1 and now-self.phase_started>=self.phases[self.phase_index][3]-1e-8:
            self.phase_started+=self.phases[self.phase_index][3];self.phase_index+=1
        name,start,end,duration,gripper=self.phases[self.phase_index]
        if self.phase_index==len(self.phases)-1 and now-self.phase_started>=duration:
            raise ValueError('Teacher motion profile ended without verified physical success')
        blend=np.clip((now-self.phase_started)/duration,0.,1.);point=(1-blend)*start+blend*end
        if name=='place-correct':
            actual=sim.physics.world_from_objects[self.evaluator.condition['object_id']][:3,3]
            point=self.task_position().copy();point[:2]+=np.clip(.5*(self.placement[:2]-actual[:2]),-.005,.005)
            point[2]=self.placement[2]
        elif name=='release' and self.release_point is not None:point=self.release_point.copy()
        elif name=='retreat' and self.release_point is not None:point=(1-blend)*self.release_point+blend*end
        return name, point, gripper

    def update(self):
        sim=self.sim;now=float(sim.time);dt=max(0.,now-self.previous_time);self.previous_time=now
        assessment=self.evaluator.update(sim)
        if assessment['done']:return dict(phase='completed' if assessment['success'] else 'failed',done=True,success=assessment['success'],reason=assessment['reason'],evaluation=assessment)
        if self.failure:return dict(phase='failed',done=True,success=False,reason=self.failure,evaluation=assessment)
        try:
            if self.placement_feedback is not None and now >= self.placement_start-1e-8:
                objects=sim.physics.world_from_objects
                name,point,gripper=self.placement_feedback.command(now,self.task_position(),objects['block'],objects['table'])
            else:
                name,point,gripper=self._timed_target(now)
            solution=dict(zip(self.names,self.desired.tolist()))
            if now+1e-8>=self.next_plan or name!=self.last_plan_phase:
                if self.jaw_axis is None:
                    solution=sim.ik_pose('left',point,self.rotation,initial=solution,local_point=GRASP_TCP_LOCAL)
                else:
                    solution=sim.ik_grasp_axis('left',point,self.jaw_axis,initial=solution,local_point=self.task_offset)
                self.desired=np.asarray([solution[n] for n in self.names]);self.next_plan=now+.1;self.last_plan_phase=name
                if name=='place-correct':self.release_point=point.copy()
            error=self.desired-sim.physics.positions[self.indices]
            self.integral=np.clip(self.integral+.4*dt*error,-.1,.1)
            torques=sim.physics.gravity_torques('left',solution)
            feedforward=np.asarray([torques[n] for n in self.names])/sim.physics.kp[self.indices]
            goal=np.clip(self.desired+np.clip(feedforward,-.2,.2)+self.integral,sim.ranges[self.indices,0],sim.ranges[self.indices,1])
            sim.command(dict(zip(self.names,goal.tolist()))|{'left_gripper':gripper})
        except ValueError as error:
            self.failure=str(error);sim.hold()
            return dict(phase='failed',done=True,success=False,reason=self.failure,evaluation=assessment)
        result=dict(phase=name,done=False,success=None,evaluation=assessment)
        if self.placement_feedback is not None and self.placement_feedback.last:
            result['placement_feedback']=self.placement_feedback.last.copy()
        return result

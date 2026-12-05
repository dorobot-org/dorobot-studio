"""Privileged LEFT Hand-E block teacher and measured endpoint evaluator.

This module never resets, steps, attaches or moves objects. The caller applies
the returned logical action/rates with the normal Simulation interface. The
teacher is a collection controller, not a learned policy or a readiness grant.
Endpoint scoring is distinct from all-substep solver qualification.
"""
from collections import deque
from copy import deepcopy

import numpy as np

from data_quality import validate_measured_pose
from environment_catalog import environment_contract
from joint_trajectory import JointPhase
from spatial import rotation_vector
from ur3_hand_e_adapter import MODEL_SHA256, ASSEMBLY_SHA256, finite
from ur3_hand_e_core import HandERuntimeModel
from ur3_hand_e_model import ACTION_NAMES, ARMS
from task_workflows import UR3_BLOCK_TEMPLATE, UR3_BLOCK_POSITIONS, resolve_workflow


SCENE = 'dual-ur3-hande-fixed-bench-25mm-v1'
TASK = 'dual-ur3-hande-block-pick-place-left-v1'
TEACHER = 'dual-ur3-hande-block-contact-left-v1'
PROTOCOL = 'dorobot.ur3-hand-e-block.endpoint-score.v1'
CONTROL_DT = .02
FINGERS = tuple(side + '_' + finger + '_finger'
                for side in ('left', 'right') for finger in ('left', 'right'))
ACTIVE_FINGERS = FINGERS[:2]
ROTATION = np.diag([1., -1., -1.])
STAGES = (
    ('settle', .4, .05), ('descend', 1.6, .05), ('close', 1.1, .020),
    ('lift', 1.6, .020), ('hold', .6, .020), ('translate', 1.4, .020),
    ('lower', 1.6, .020), ('release', 1.1, .05), ('withdraw', 1.5, .05),
    ('settle-after-release', .5, .05),
)


def _pose(value, label):
    result = np.asarray(value, dtype=float)
    if (result.shape != (4, 4) or not np.isfinite(result).all()
            or not np.allclose(result[3], [0., 0., 0., 1.], rtol=0., atol=1e-7)
            or not np.allclose(result[:3, :3].T @ result[:3, :3], np.eye(3), rtol=0., atol=1e-5)
            or not np.isclose(np.linalg.det(result[:3, :3]), 1., atol=1e-5)):
        raise ValueError('Expected a measured rigid ' + label)
    return result


def _identity(sim, task):
    model = getattr(sim, 'robot_model', None)
    if (not isinstance(model, HandERuntimeModel) or model.digest != MODEL_SHA256
            or model.assembly_sha256 != ASSEMBLY_SHA256 or tuple(model.action_names) != ACTION_NAMES
            or sim.physics.base_mode != 'fixed'):
        raise ValueError('Block teacher requires the exact fixed-base 14-action Hand-E pair')
    if sim.environment['id'] != SCENE:
        raise ValueError('Block teacher requires its independently qualified Hand-E bench')
    frozen_model = task.get('model_sha256', task.get('robot_contract', {}).get('model_sha256'))
    teacher_id = task.get('reference_teacher', {}).get('id', task.get('workflow', {}).get('teacher_id'))
    if (frozen_model != MODEL_SHA256
            or task.get('environment_contract') != environment_contract(sim.environment)
            or teacher_id != TEACHER):
        raise ValueError('Block task model, scene or teacher contract differs')
    if task.get('side', 'left') != 'left':
        raise ValueError('This teacher only qualifies the left arm')
    return model


def task_contract(sim):
    """Narrow binding for future workflow integration; does not save a task."""
    task = dict(id=TASK, side='left', model_sha256=MODEL_SHA256,
                environment_contract=environment_contract(sim.environment),
                reference_teacher=dict(id=TEACHER), evaluation_protocol=PROTOCOL)
    _identity(sim, task)
    return task


def setup_episode(sim, task, *, seed, index=0, position_index=None):
    """The sole authorized episode-boundary reset for the five discrete anchors.

    Runtime gates automatic collection before calling this helper. The finite
    qualification runner may exercise proposed anchors without granting a gate.
    No pose updates occur after this initial reset.
    """
    model = _identity(sim, task)
    workflow = resolve_workflow(task)
    if workflow['template_id'] != UR3_BLOCK_TEMPLATE:
        raise ValueError('UR3 episode setup requires its own block task template')
    if type(seed) is not int or not 0 <= seed < 2**32 or type(index) is not int or index < 0:
        raise ValueError('UR3 episode setup requires an unsigned seed and nonnegative index')
    choice = index % 5 if position_index is None else position_index
    if type(choice) is not int or not 0 <= choice < 5:
        raise ValueError('UR3 block position_index must be 0..4')
    pose = np.eye(4)
    pose[:3, 3] = UR3_BLOCK_POSITIONS[choice]
    sim.reset(joint_positions=model.prepared.targets(model.home_action), object_poses={'cube': pose.tolist()})
    if sim.time != 0. or sim.sequence != 0:
        raise ValueError('UR3 episode reset did not restore the simulation clock')
    if not np.allclose(_pose(sim.physics.world_from_objects['cube'],'reset cube pose'),pose,rtol=0.,atol=1e-7):
        raise ValueError('UR3 episode reset did not apply its selected physical start pose')
    context = observation_context(sim, task)
    context.update(seed=seed, index=index, position_index=choice, task_revision=task.get('revision'),
        generation_method='ur3-hand-e-native-contact-teacher', independent_demonstration=True,
        source_group=f'ur3-hande-block-left-anchor-{choice}',
        source_group_policy='fixed-physical-start-anchor-holdout.v1',
        reference_teacher=dict(id=TEACHER, learned_policy=False),
        initial_robot_positions=dict(zip(sim.names, sim.physics.positions.tolist(), strict=True)))
    return context


def observation_context(sim, task):
    """Capture an explicit episode start, without reset, IK or commands.

    Only the qualified 25 mm / 15 g cube and horizontal table are accepted.
    Initial-position variation belongs to a separately authorized episode reset.
    """
    _identity(sim, task)
    objects = {item['id']: item for item in sim.environment['objects']}
    cube, table = objects['cube'], objects['table']
    collision = cube['colliders']
    support = table['colliders']
    if (cube['motion'] != 'dynamic' or not np.isclose(cube.get('mass_kg', 0.), .015)
            or len(collision) != 1 or collision[0]['kind'] != 'box'
            or not np.allclose(collision[0]['size'], [.025] * 3, rtol=0., atol=1e-9)
            or not np.allclose(collision[0]['position'], [0.] * 3)
            or not np.allclose(collision[0]['rpy'], [0.] * 3)
            or table['motion'] != 'fixed' or len(support) != 1 or support[0]['kind'] != 'box'
            or not np.allclose(support[0]['rpy'], [0.] * 3)):
        raise ValueError('Block evaluator needs the exact 25 mm / 15 g cube and box support')
    measured = sim.physics.world_from_objects
    pose = _pose(measured['cube'], 'cube pose')
    table_pose = _pose(measured['table'], 'table pose')
    if not np.allclose(table_pose[:3, :3], np.eye(3), atol=1e-7):
        raise ValueError('Block evaluator requires a horizontal fixed table')
    if np.linalg.norm(pose[:3, 2] - [0., 0., 1.]) > .01:
        raise ValueError('Block teacher starts with an upright cube')
    marker = _pose(measured['marker'], 'target marker pose')
    table_center = table_pose[:3, 3] + np.asarray(support[0]['position'])
    table_half = np.asarray(support[0]['size']) / 2
    top = float(table_center[2] + table_half[2])
    destination = np.array([*marker[:2, 3], top + .0125])
    if np.any(np.abs(destination[:2] - table_center[:2]) + .0125 >= table_half[:2]):
        raise ValueError('Block target leaves the qualified support')
    return dict(schema='dorobot.ur3-hand-e-block-episode.v1', teacher_id=TEACHER,
                protocol=PROTOCOL, model_sha256=MODEL_SHA256, assembly_sha256=ASSEMBLY_SHA256,
                environment_contract=deepcopy(task['environment_contract']),
                initial_sim_time=float(sim.time), initial_sequence=int(sim.sequence),
                initial_object_pose=pose.tolist(), placement_center=destination.tolist(),
                table_top_m=top, table_center_xy_m=table_center[:2].tolist(),
                table_half_xy_m=table_half[:2].tolist(),
                generation_method='passive-native-episode-observation',
                scoring_scope='20 ms measured endpoints and final-substep contacts/SAT; not every physics substep')


def _context(sim, task, context):
    _identity(sim, task)
    if (context.get('schema') != 'dorobot.ur3-hand-e-block-episode.v1'
            or context.get('teacher_id') != TEACHER or context.get('protocol') != PROTOCOL
            or context.get('model_sha256') != MODEL_SHA256
            or context.get('assembly_sha256') != ASSEMBLY_SHA256
            or context.get('environment_contract') != task['environment_contract']):
        raise ValueError('Hand-E episode context differs from the selected task')
    _pose(context['initial_object_pose'], 'initial cube pose')
    expected = observation_context(sim, task)
    if any(context.get(key) != value for key, value in expected.items() if key != 'generation_method'):
        raise ValueError('Hand-E episode context must describe the actual initial native endpoint')


class HandEBlockEvaluator:
    """Observe contact lift, released stable placement and endpoint geometry.

    Thirty consecutive high endpoints with at least 25 bilateral samples qualify
    lift/hold. Twenty-five consecutive released stable endpoints qualify place.
    Duplicate endpoints add no time; skipped control ticks invalidate continuity.
    No support impulse is claimed: table support is a measured pose/geometry gate.
    """
    def __init__(self, sim, task, context, *, timeout_seconds=None):
        _context(sim, task, context)
        self.sim, self.task, self.context = sim, deepcopy(task), deepcopy(context)
        selected_timeout = task.get('workflow', {}).get('success', {}).get('timeout_seconds', 18.)
        self.timeout = finite(selected_timeout if timeout_seconds is None else timeout_seconds, 'episode timeout')
        if self.timeout <= 0:
            raise ValueError('Episode timeout must be positive')
        self.started = finite(context['initial_sim_time'], 'episode start')
        self.previous_time = self.started
        self.previous_sequence = context['initial_sequence']
        self.previous_pose = _pose(context['initial_object_pose'], 'initial cube pose').copy()
        self.high = deque(maxlen=30)
        self.placed = deque(maxlen=25)
        self.lift_verified = False
        self.lift_evidence = None
        self.geometry_violation = False
        self.invalid_action = False
        self.minimum_signed_distance = float('inf')
        self.geometry_quality = None
        self.geometry_tick = None
        self.last = None

    def _geometry(self):
        tick = (self.sim.time, self.sim.sequence)
        if tick == self.geometry_tick:
            return
        minimum = float('inf')
        samples = {}
        for object_id in ('cube', 'table'):
            sample = self.sim.physics.diagnostic_geometry(FINGERS, object_id)
            pairs = sample.get('pairs', [])
            if (sample.get('available') is not True
                    or sample.get('source') != 'parry-current-native-collision-proxy-sat-f64'
                    or sample.get('sequence') != self.sim.sequence
                    or abs(finite(sample.get('sim_time'), 'geometry time') - self.sim.time) > 1e-8
                    or len(pairs) != len(FINGERS) or {row.get('link') for row in pairs} != set(FINGERS)
                    or any(row.get('object_id') != object_id for row in pairs)):
                raise ValueError('Hand-E geometry must cover all four fingers at the current native tick')
            for row in pairs:
                validate_measured_pose(row.get('world_from_link'), 'UR3 measured finger pose')
                validate_measured_pose(row.get('world_from_object'), 'UR3 measured object pose')
            minimum = min(minimum, *(finite(row.get('signed_distance_m'), 'signed geometry') for row in pairs))
            samples[object_id] = deepcopy(sample)
        self.minimum_signed_distance = min(self.minimum_signed_distance, minimum)
        self.geometry_violation |= minimum < -.002 - 1e-7
        self.geometry_quality = dict(schema='dorobot.ur3-hand-e-block.geometry.v1',
            native_samples=samples, penetration_m=max(0., -minimum),
            max_observed_penetration_m=max(0., -self.minimum_signed_distance), max_allowed_penetration_m=.002,
            quality_valid=not self.geometry_violation, violation_latched=self.geometry_violation,
            sampling_semantics='Four finger proxies against cube and table at 20 ms measured endpoints; not every physics substep')
        self.geometry_tick = tick

    def _publish(self, value):
        value['geometry_quality'] = deepcopy(self.geometry_quality)
        self.sim.task_diagnostics = deepcopy(value)
        return deepcopy(value)

    def observe_geometry(self, sim=None):
        return self.update(sim)

    def update(self, sim=None, *, valid_action=True, force_score=False):
        if sim is not None and sim is not self.sim:
            raise ValueError('UR3 evaluator is bound to its own physics session')
        sim = self.sim
        _identity(sim, self.task)
        now, sequence = float(sim.time), int(sim.sequence)
        if now < self.previous_time - 1e-8 or sequence < self.previous_sequence:
            raise ValueError('Episode was reset while Hand-E scoring was active')
        if now == self.previous_time and sequence == self.previous_sequence:
            self._geometry()
            return self._publish(self.last if self.last is not None else dict(
                kind='pick-place', protocol=PROTOCOL, sim_time=now, sequence=sequence, sim_seconds=now-self.started,
                done=False, success=None, lift_verified=False, released=False, body_stable=True, held_seconds=0.,
                reason='Awaiting the first completed physics control period'))
        dt = now - self.previous_time
        if dt <= 0.:
            raise ValueError('Hand-E simulation sequence advanced without advancing time')
        continuous = sequence == self.previous_sequence + 1 and abs(dt - CONTROL_DT) <= 1e-8
        self.invalid_action |= not valid_action
        self._geometry()
        contacts = sim.physics.diagnostic_contacts()
        if (contacts.get('available') is not True or contacts.get('sample_valid') is not True
                or contacts.get('source') != 'nexus-debug-contact-impulses'
                or abs(finite(contacts.get('sim_time'), 'contact time') - now) > 1e-8
                or abs(finite(contacts.get('sample_substep_ending_time'), 'contact endpoint') - now) > 1e-8
                or abs(finite(contacts.get('sample_substep_seconds'), 'contact interval') - .0025) > 1e-9
                or not isinstance(contacts.get('normal_contacts'), list)):
            raise ValueError('Hand-E contact diagnostics do not match the measured physics tick')
        fingers = {row['link'] for row in contacts['normal_contacts']
                   if row.get('other_object_id') == 'cube' and row.get('link') in FINGERS
                   and finite(row.get('normal_impulse'), 'normal impulse') > 1e-8}
        bilateral = set(ACTIVE_FINGERS) <= fingers
        pose = _pose(sim.physics.world_from_objects['cube'], 'cube pose')
        point = pose[:3, 3]
        lift = float(point[2] - np.asarray(self.context['initial_object_pose'])[2, 3])
        speed = float(np.linalg.norm(point - self.previous_pose[:3, 3]) / dt)
        angular = float(np.linalg.norm(rotation_vector(pose[:3, :3] @ self.previous_pose[:3, :3].T)) / dt)
        if not continuous:
            self.high.clear()
            self.placed.clear()
        self.high.append((lift if continuous else float('-inf'), bilateral))
        if len(self.high) == 30 and all(high >= .05 for high, _ in self.high) and sum(contact for _, contact in self.high) >= 25:
            self.lift_verified = True
            self.lift_evidence = dict(high_endpoints=30, bilateral_endpoints=sum(contact for _, contact in self.high),
                minimum_rise_m=min(high for high, _ in self.high), sim_time=now, endpoint_period_s=CONTROL_DT)
        widths = sim.robot_model.logical(sim.names, sim.physics.positions)[12:]
        tcp = _pose(sim.physics.tcp_forward('left'), 'left task contact')[:3, 3]
        retreat = float(np.linalg.norm(tcp - point))
        released = not fingers and widths[0] >= .045 and retreat > .040
        target = np.asarray(self.context['placement_center'])
        xy_error = float(np.linalg.norm(point[:2] - target[:2]))
        half_extent = .0125 * np.abs(pose[2, :3]).sum()
        support_gap = float(point[2] - half_extent - self.context['table_top_m'])
        on_support = bool(np.all(np.abs(point[:2] - self.context['table_center_xy_m']) + .0125
                                 < np.asarray(self.context['table_half_xy_m'])))
        positions, velocities = np.asarray(sim.physics.positions), np.asarray(sim.physics.velocities)
        body_stable = bool(np.isfinite(positions).all() and np.isfinite(velocities).all()
                           and np.max(np.abs(velocities)) < .15)
        eligible = bool(continuous and not self.invalid_action and not self.geometry_violation and self.lift_verified
                        and released and xy_error <= .010 and abs(support_gap) <= .002 and on_support
                        and speed < .02 and angular < .2 and body_stable)
        if eligible:
            self.placed.append(point.copy())
        else:
            self.placed.clear()
        spread = max((float(np.linalg.norm(p - point)) for p in self.placed), default=0.)
        elapsed = now - self.started
        success = bool(len(self.placed) == 25 and spread < .001 and elapsed <= self.timeout + 1e-8)
        timeout = elapsed >= self.timeout - 1e-8
        self.last = dict(kind='pick-place', protocol=PROTOCOL, sim_time=now, sequence=sequence,
                         sim_seconds=elapsed, held_seconds=len(self.placed)*CONTROL_DT,
                         done=bool(success or timeout or self.geometry_violation or self.invalid_action),
                         success=success if success or timeout or self.geometry_violation or self.invalid_action else None,
                         reason='Measured contact lift and released stable placement' if success else
                         'Observed finger penetration exceeded 2 mm' if self.geometry_violation else
                         'Invalid action disqualified this episode' if self.invalid_action else
                         'Episode simulation budget exhausted' if timeout else 'Awaiting physical pick-place conditions',
                         lift_verified=self.lift_verified, lift_m=lift, bilateral_contact=bilateral,
                         lift_evidence=deepcopy(self.lift_evidence), contact_sample=deepcopy(contacts),
                         finger_contact=bool(fingers),
                         released=released, placement_error_xy_m=xy_error, support_gap_m=support_gap,
                         tcp_retreat_m=retreat, object_speed_mps=speed, object_angular_speed_radps=angular,
                         body_stable=body_stable, placement_endpoints=len(self.placed),
                         settle_displacement_m=spread, score_sample_gap=not continuous,
                         minimum_endpoint_signed_distance_m=self.minimum_signed_distance,
                         support_impulse_verified=False, scoring_scope=self.context['scoring_scope'])
        self.previous_pose, self.previous_time, self.previous_sequence = pose.copy(), now, sequence
        return self._publish(self.last)


class HandEBlockTeacher:
    """Frame-driven privileged collection commands; the caller owns stepping.

    IK is solved from current observed cube/TCP geometry at phase entry, using
    the qualified six-axis solver. JointPhase samples the previous commanded
    coordinates. Contact/pose guards govern advancement; phase times alone
    never establish success. An error returns no new command.
    """
    def __init__(self, sim, task, context):
        _context(sim, task, context)
        self.sim, self.task, self.context = sim, deepcopy(task), deepcopy(context)
        self.evaluator = HandEBlockEvaluator(sim, task, context)
        self.phase_index = 0
        self.phase = None
        self.started = float(sim.time)
        self.failure = None
        self.last_tick = None
        self.last = None
        self.carry_offset = None
        self.target = None
        self.rotation = None

    def _enter(self):
        sim = self.sim
        name, minimum, _ = STAGES[self.phase_index]
        cube = _pose(sim.physics.world_from_objects['cube'], 'cube pose')
        tcp = _pose(sim.physics.tcp_forward('left'), 'left task contact')
        destination = np.asarray(self.context['placement_center'])
        if name in ('settle', 'descend', 'close'):
            self.rotation = cube[:3, :3] @ ROTATION
            target = cube[:3, 3].copy()
            if name == 'settle':
                target[2] += .0825
        elif name == 'lift':
            self.carry_offset = tcp[:3, 3] - cube[:3, 3]
            target = cube[:3, 3] + self.carry_offset + [0., 0., .0825]
        elif name == 'hold':
            target = self.target.copy()
        elif name in ('translate', 'lower'):
            # Preserve the actual grasp offset rather than assume a centered load.
            self.carry_offset = tcp[:3, 3] - cube[:3, 3]
            target = destination + self.carry_offset
            if name == 'translate':
                target[2] += .0825
        elif name == 'release':
            target = self.target.copy()
        elif name == 'withdraw':
            target = tcp[:3, 3] + [0., 0., .1025]
        else:
            target = self.target.copy()
        solution = sim.ik_pose('left', target, self.rotation)
        applied = sim.action().tolist()
        goal = applied[:12]
        for index, joint in enumerate(ACTION_NAMES[:12]):
            if joint in ARMS['left']:
                goal[index] = solution[joint]
        self.phase = JointPhase.begin(sim.time, applied[:12], goal, .9)
        if self.phase.duration > minimum + 1.:
            raise ValueError('Dynamic Hand-E waypoint exceeds its bounded phase budget')
        self.started, self.target = float(sim.time), np.asarray(target)

    def _ready(self, assessment):
        name = STAGES[self.phase_index][0]
        sim = self.sim
        pose = _pose(sim.physics.tcp_forward('left'), 'left task contact')
        reached = np.linalg.norm(pose[:3, 3] - self.target) <= .008
        reached = bool(reached and np.linalg.norm(rotation_vector(self.rotation @ pose[:3, :3].T)) <= .04)
        width = sim.robot_model.logical(sim.names, sim.physics.positions)[12]
        if name in ('settle', 'descend'):
            return reached and width >= .045
        if name == 'close':
            return reached and width <= .028 and assessment.get('bilateral_contact', False)
        if name == 'hold':
            return reached and assessment['lift_verified']
        if name == 'release':
            return reached and width >= .045 and not assessment.get('finger_contact', True)
        return reached

    def update(self):
        tick = (float(self.sim.time), int(self.sim.sequence))
        if tick == self.last_tick:
            return deepcopy(self.last)
        assessment = self.evaluator.update()
        if assessment['done'] or self.failure:
            result = dict(phase='completed' if assessment['success'] else 'failed', done=True,
                          success=bool(assessment['success']), reason=self.failure or assessment['reason'], evaluation=assessment)
        else:
            try:
                if self.phase is None:
                    self._enter()
                name, minimum, opening = STAGES[self.phase_index]
                elapsed = self.sim.time - self.started
                if name != 'settle-after-release' and elapsed >= minimum - 1e-8 and self._ready(assessment):
                    self.phase_index += 1
                    self._enter()
                    name, minimum, opening = STAGES[self.phase_index]
                    elapsed = 0.
                if elapsed > minimum + 1. + 1e-8:
                    raise ValueError('Physical Hand-E phase guard did not pass: ' + name)
                _, arms = self.phase.sample(self.sim.time + CONTROL_DT)
                idle_opening = self.sim.robot_model.logical(self.sim.names, self.sim.physics.commanded)[13]
                action = arms + [opening, idle_opening]
                rates = [*self.phase.slew_rates, .07, .07]
                if np.any(np.asarray(rates) > np.asarray(self.sim.robot_model.action_rates) + 1e-9):
                    raise ValueError('Hand-E teacher rates exceed the selected operation')
                result = dict(phase=name, done=False, success=None, action=action, action_rates=rates,
                              evaluation=assessment, teacher_id=TEACHER, privileged=True,
                              target_task_contact_m=self.target.tolist())
            except (ValueError, KeyError) as error:
                self.failure = str(error)
                result = dict(phase='failed', done=True, success=False, reason=self.failure, evaluation=assessment)
        self.last_tick, self.last = tick, deepcopy(result)
        return result

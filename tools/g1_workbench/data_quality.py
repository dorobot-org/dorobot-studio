"""Validate recorded pick-place geometry evidence without loading a simulator.

Review decisions cannot replace missing or invalid native geometry. This checks
the recorded contract and its tick; it does not recompute collision distances.
"""
from collections.abc import Mapping, Sequence
import math


_SCHEMA = 'dorobot.g1-grasp-geometry.v1'
_SOURCE = 'parry-current-native-collision-proxy-sat-f64'
_METRIC = 'negative_convex_mtd_positive_separating_axis_gap'
_FINGERS = frozenset(('left_dex1_finger_link_1', 'left_dex1_finger_link_2'))
_PENETRATION_TOLERANCE = 1e-7


def _fail(message):
    raise ValueError('Pick-place geometry quality: ' + message)


def _mapping(value, name):
    if not isinstance(value, Mapping):
        _fail(name + ' is missing or is not an object')
    return value


def _finite(value, name):
    if type(value) not in (int, float):
        _fail(name + ' must be a finite number, not a boolean or string')
    try:
        result = float(value)
    except (OverflowError, ValueError):
        _fail(name + ' must be finite')
    if not math.isfinite(result):
        _fail(name + ' must be finite')
    return result


def _sequence(value, name):
    if type(value) is not int or value < 0:
        _fail(name + ' must be a nonnegative integer')
    return value


def validate_measured_pose(value, name):
    """Reject invalid measured SE(3) evidence without repairing or normalizing it.

    Live endpoint scoring and offline recording review use this same gate.
    """
    if (not isinstance(value, Sequence) or isinstance(value, (str, bytes))
            or len(value) != 4):
        _fail(name + ' must be a 4x4 SE(3) transform')
    matrix = []
    for row in value:
        if (not isinstance(row, Sequence) or isinstance(row, (str, bytes))
                or len(row) != 4):
            _fail(name + ' must be a 4x4 SE(3) transform')
        matrix.append([_finite(number, name) for number in row])
    if any(abs(number - expected) > 1e-8
           for number, expected in zip(matrix[3], (0., 0., 0., 1.))):
        _fail(name + ' must have homogeneous row [0, 0, 0, 1]')
    for i in range(3):
        for j in range(3):
            product = sum(matrix[k][i] * matrix[k][j] for k in range(3))
            if not math.isfinite(product) or abs(product - int(i == j)) > 1e-5:
                _fail(name + ' rotation must be orthonormal')
    a, b, c = (row[:3] for row in matrix[:3])
    determinant = (a[0] * (b[1]*c[2] - b[2]*c[1])
                   - a[1] * (b[0]*c[2] - b[2]*c[0])
                   + a[2] * (b[0]*c[1] - b[1]*c[0]))
    if not math.isfinite(determinant) or abs(determinant - 1.) > 1e-5:
        _fail(name + ' rotation must be proper (determinant +1)')


def validate_grasp_geometry(state, task):
    """Return None for valid evidence or non-pick-place tasks; otherwise raise.

    Pick-place tasks require an explicit frozen penetration limit. No legacy
    default or review flag may supply geometry that was not actually recorded.
    """
    workflow = task.get('workflow') if isinstance(task, Mapping) else None
    condition = workflow.get('success') if isinstance(workflow, Mapping) else None
    if not isinstance(condition, Mapping) or condition.get('kind') != 'pick-place':
        return
    if workflow.get('template_id')=='ur3-hande-block-left':
        return validate_ur3_grasp_geometry(state,task)
    state = _mapping(state, 'state')
    diagnostics = _mapping(state.get('task_diagnostics'), 'task_diagnostics')
    quality = _mapping(diagnostics.get('geometry_quality'), 'geometry_quality')
    if quality.get('schema') != _SCHEMA:
        _fail('unsupported or missing geometry schema')
    native = _mapping(quality.get('native'), 'native geometry')
    if native.get('available') is not True or native.get('source') != _SOURCE:
        _fail('native geometry is unavailable or has an unsupported source')
    if native.get('signed_metric') != _METRIC:
        _fail('native signed-distance metric is missing or unsupported')
    sim_time = _finite(state.get('sim_time'), 'state.sim_time')
    native_time = _finite(native.get('sim_time'), 'native.sim_time')
    if sim_time < 0. or native_time < 0. or abs(native_time - sim_time) > 1e-7:
        _fail('native geometry does not match the measured simulation time')
    if _sequence(native.get('sequence'), 'native.sequence') != _sequence(state.get('sequence'), 'state.sequence'):
        _fail('native geometry does not match the measured sequence')
    object_id = condition.get('object_id')
    if not isinstance(object_id, str) or not object_id:
        _fail('frozen task object_id is missing')
    pairs = native.get('pairs')
    if (not isinstance(pairs, Sequence) or isinstance(pairs, (str, bytes))
            or len(pairs) != 2):
        _fail('exactly two finger/object geometry pairs are required')
    seen = set()
    penetration = 0.
    for pair in pairs:
        pair = _mapping(pair, 'native geometry pair')
        link = pair.get('link')
        if not isinstance(link, str) or link not in _FINGERS or link in seen:
            _fail('each measured left finger must appear exactly once')
        seen.add(link)
        if pair.get('object_id') != object_id:
            _fail('geometry object differs from the frozen task object')
        distance = _finite(pair.get('signed_distance_m'), 'signed_distance_m')
        validate_measured_pose(pair.get('world_from_link'), 'world_from_link')
        validate_measured_pose(pair.get('world_from_object'), 'world_from_object')
        penetration = max(penetration, -distance)
    limit = _finite(condition.get('max_penetration_m'), 'task max_penetration_m')
    allowed = _finite(quality.get('max_allowed_penetration_m'), 'max_allowed_penetration_m')
    if not 0. < limit <= .002 or allowed != limit:
        _fail('allowed penetration must equal the frozen task limit and be at most 0.002 m')
    current = _finite(quality.get('penetration_m'), 'penetration_m')
    maximum = _finite(quality.get('max_observed_penetration_m'), 'max_observed_penetration_m')
    if current < 0. or not math.isclose(current, penetration, rel_tol=0., abs_tol=1e-9):
        _fail('reported penetration differs from the measured signed distances')
    if maximum < max(current, penetration) or maximum > allowed + _PENETRATION_TOLERANCE:
        _fail('observed penetration history is inconsistent or exceeds the task limit')
    if quality.get('violation_latched') is not False or quality.get('quality_valid') is not True:
        _fail('geometry violation is latched or quality is not explicitly valid')


def validate_grasp_terminal(episode,task,last_frame):
    workflow=task.get('workflow') if isinstance(task,Mapping) else None
    condition=workflow.get('success') if isinstance(workflow,Mapping) else None
    if not isinstance(condition,Mapping) or condition.get('kind')!='pick-place':return
    if workflow.get('template_id')=='ur3-hande-block-left':
        return validate_ur3_grasp_terminal(episode,task,last_frame)
    if episode.get('success') is not True:
        _fail('a recorded physical failure or ungraded pick-place episode cannot be relabelled as success')
    last_frame=_mapping(last_frame,'last recorded state')
    terminal=episode.get('terminal_assessment')
    if terminal is None:
        # Old complete successful recordings remain immutable. A legacy
        # pending/failed last frame cannot be promoted using review notes.
        state=last_frame
        assessment=_mapping(state.get('task_diagnostics'),'last recorded assessment')
    else:
        terminal=_mapping(terminal,'terminal_assessment')
        if terminal.get('schema')!='dorobot.g1-pick-place-terminal.v1':_fail('unsupported terminal assessment schema')
        assessment=_mapping(terminal.get('assessment'),'terminal assessment')
        terminal_time=_finite(terminal.get('sim_time'),'terminal sim_time')
        last_time=_finite(last_frame.get('sim_time'),'last recorded sim_time')
        if terminal_time<last_time-1e-7 or terminal_time>last_time+.100001:
            _fail('terminal assessment must follow the last regular sample by at most one sample period')
        terminal_sequence=_sequence(terminal.get('sequence'),'terminal sequence')
        if terminal_sequence<_sequence(last_frame.get('sequence'),'last recorded sequence'):
            _fail('terminal sequence precedes the last recorded state')
        if abs(_finite(assessment.get('sim_time'),'assessment sim_time')-terminal_time)>1e-7:
            _fail('terminal assessment clock differs from its measured tick')
        if not isinstance(terminal.get('final_reason'),str) or not terminal['final_reason'].strip():
            _fail('terminal reason is missing')
        state=dict(sim_time=terminal_time,sequence=terminal_sequence,task_diagnostics=assessment)
        previous=_mapping(last_frame.get('task_diagnostics'),'last recorded assessment')
        previous_quality=_mapping(previous.get('geometry_quality'),'last recorded geometry')
        current_quality=_mapping(assessment.get('geometry_quality'),'terminal geometry')
        if (_finite(current_quality.get('max_observed_penetration_m'),'terminal peak')+1e-9
                <_finite(previous_quality.get('max_observed_penetration_m'),'last recorded peak')):
            _fail('terminal geometry history dropped a previously measured peak')
    validate_grasp_geometry(state,task)
    if abs(_finite(assessment.get('sim_time'),'assessment sim_time')-_finite(state.get('sim_time'),'measured sim_time'))>1e-7:
        _fail('the physical assessment does not match its measured tick')
    if assessment.get('done') is not True or assessment.get('success') is not True:
        _fail('the final physical assessment has not completed successfully')
    for key in ('lift_verified','released','body_stable'):
        if assessment.get(key) is not True:_fail('the final assessment is missing '+key)
    if _finite(assessment.get('held_seconds'),'final stable hold')+1e-8<_finite(condition.get('hold_seconds'),'task stable hold'):
        _fail('the final assessment has not completed its stable hold')
    if 'current_completion_sim_time' in assessment:
        completion=_finite(assessment['current_completion_sim_time'],'completion sim_time')
        ending=_finite(assessment.get('sim_time'),'final sim_time')
        elapsed=_finite(assessment.get('sim_seconds'),'final elapsed simulation time')
        start=ending-elapsed
        if completion<start-1e-7 or completion>ending+1e-7 or completion-start>_finite(condition.get('timeout_seconds'),'task timeout')+1e-7:
            _fail('the current successful hold was not completed within the frozen task budget')


def validate_ur3_grasp_geometry(state,task):
    """Hand-E evidence keeps its own four-finger/two-object geometry contract."""
    state=_mapping(state,'UR3 state')
    diagnostics=_mapping(state.get('task_diagnostics'),'UR3 task diagnostics')
    quality=_mapping(diagnostics.get('geometry_quality'),'UR3 geometry quality')
    if quality.get('schema')!='dorobot.ur3-hand-e-block.geometry.v1':
        _fail('unsupported UR3 geometry schema')
    samples=_mapping(quality.get('native_samples'),'UR3 native geometry samples')
    if set(samples)!={'cube','table'}:_fail('UR3 geometry must cover both cube and table')
    fingers={'left_left_finger','left_right_finger','right_left_finger','right_right_finger'}
    penetration=0.
    for object_id,native in samples.items():
        native=_mapping(native,'UR3 native geometry')
        if (native.get('available') is not True or native.get('source')!=_SOURCE
                or native.get('signed_metric')!=_METRIC
                or abs(_finite(native.get('sim_time'),'UR3 geometry time')-_finite(state.get('sim_time'),'UR3 state time'))>1e-7
                or _sequence(native.get('sequence'),'UR3 geometry sequence')!=_sequence(state.get('sequence'),'UR3 state sequence')):
            _fail('UR3 native geometry is unavailable, stale or uses an unsupported metric')
        pairs=native.get('pairs')
        if (not isinstance(pairs,list) or len(pairs)!=4
                or {row.get('link') for row in pairs}!=fingers):
            _fail('UR3 geometry requires each of the four independent finger proxies')
        for pair in pairs:
            if pair.get('object_id')!=object_id:_fail('UR3 geometry object differs from its measured pair')
            validate_measured_pose(pair.get('world_from_link'),'UR3 measured finger pose')
            validate_measured_pose(pair.get('world_from_object'),'UR3 measured object pose')
            penetration=max(penetration,-_finite(pair.get('signed_distance_m'),'UR3 signed distance'))
    allowed=_finite(quality.get('max_allowed_penetration_m'),'UR3 allowed penetration')
    if allowed!=.002 or task['workflow']['success'].get('max_penetration_m')!=allowed:
        _fail('UR3 geometry must retain the frozen 2 mm penetration threshold')
    current=_finite(quality.get('penetration_m'),'UR3 current penetration')
    maximum=_finite(quality.get('max_observed_penetration_m'),'UR3 peak penetration')
    if (not math.isclose(current,penetration,abs_tol=1e-9,rel_tol=0.) or current<0.
            or maximum<current or maximum>allowed+_PENETRATION_TOLERANCE
            or quality.get('quality_valid') is not True or quality.get('violation_latched') is not False):
        _fail('UR3 measured geometry history is inconsistent or exceeds its limit')


def validate_ur3_grasp_terminal(episode,task,last_frame):
    if episode.get('success') is not True:_fail('UR3 physical failure cannot be relabelled as success')
    terminal=_mapping(episode.get('terminal_assessment'),'UR3 terminal assessment')
    if terminal.get('schema')!='dorobot.ur3-hand-e-block-terminal.v1':
        _fail('UR3 episode needs its separately identified terminal schema')
    assessment=_mapping(terminal.get('assessment'),'UR3 terminal physical assessment')
    ending=_finite(terminal.get('sim_time'),'UR3 terminal time')
    last_time=_finite(last_frame.get('sim_time'),'UR3 last regular frame time')
    sequence=_sequence(terminal.get('sequence'),'UR3 terminal sequence')
    if (ending<last_time-1e-7 or ending>last_time+.100001
            or sequence<_sequence(last_frame.get('sequence'),'UR3 last sequence')
            or abs(_finite(assessment.get('sim_time'),'UR3 assessment time')-ending)>1e-7
            or assessment.get('sequence')!=sequence):
        _fail('UR3 terminal assessment does not follow the last regular native sample')
    validate_ur3_grasp_geometry(dict(sim_time=ending,sequence=sequence,task_diagnostics=assessment),task)
    previous=_mapping(last_frame.get('task_diagnostics'),'UR3 last regular diagnostics')
    previous_peak=_finite(previous.get('geometry_quality',{}).get('max_observed_penetration_m'),'UR3 previous peak')
    if assessment['geometry_quality']['max_observed_penetration_m']+1e-9<previous_peak:
        _fail('UR3 terminal assessment dropped an observed penetration peak')
    if assessment.get('protocol')!='dorobot.ur3-hand-e-block.endpoint-score.v1':
        _fail('UR3 terminal endpoint protocol differs')
    for key in ('done','success','lift_verified','released','body_stable'):
        if assessment.get(key) is not True:_fail('UR3 terminal assessment is missing '+key)
    lift=_mapping(assessment.get('lift_evidence'),'UR3 lift/hold evidence')
    if (lift.get('high_endpoints')!=30 or not 25<=_sequence(lift.get('bilateral_endpoints'),'UR3 bilateral endpoints')<=30
            or _finite(lift.get('minimum_rise_m'),'UR3 lift rise')<.05 or lift.get('endpoint_period_s')!=.02):
        _fail('UR3 terminal assessment lacks the qualified bilateral lift/hold window')
    if (_finite(assessment.get('held_seconds'),'UR3 stable hold')+1e-8<.5
            or assessment.get('placement_endpoints')!=25
            or _finite(assessment.get('placement_error_xy_m'),'UR3 placement error')>.010
            or abs(_finite(assessment.get('support_gap_m'),'UR3 table gap'))>.002
            or _finite(assessment.get('tcp_retreat_m'),'UR3 TCP retreat')<=.040
            or _finite(assessment.get('settle_displacement_m'),'UR3 settle spread')>=.001
            or _finite(assessment.get('object_speed_mps'),'UR3 object speed')>=.02
            or _finite(assessment.get('object_angular_speed_radps'),'UR3 object angular speed')>=.2
            or not 0.<=_finite(assessment.get('sim_seconds'),'UR3 elapsed time')<=task['workflow']['success']['timeout_seconds']):
        _fail('UR3 terminal assessment did not meet released stable placement gates')
    if not isinstance(terminal.get('final_reason'),str) or not terminal['final_reason'].strip():
        _fail('UR3 terminal reason is missing')

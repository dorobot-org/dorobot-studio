"""Typed task intent and collection plans, independent of renderer and policy code.

Availability describes implemented collection/evaluation, not the presence of a
prop in a scene. An arbitrary language instruction is never a success oracle.
"""
import copy
import json
import math
import re

SCHEMA = 'dorobot.g1-task-workflow.v1'
LEGACY_GRASP_POSTURE = 'g1.nearbench-topdown.v2'
DEFAULT_GRASP_POSTURE = 'g1.nearbench-topdown-yaw-minus90.v1'
CUSTOM_23_GRASP_POSTURE = 'g1-23.custom-dex1-inclined-jaw-y.v1'
CUSTOM_23_PAD_CENTER_POSTURE = 'g1-23.custom-dex1-inclined-jaw-y.v2'
CUSTOM_23_PAD_CENTER_X_M = .122
CUSTOM_23_MEASURED_PLACEMENT_POSTURE = 'g1-23.custom-dex1-inclined-jaw-y.v3'
CUSTOM_23_QUALIFIED_GRASP_POSTURES = (CUSTOM_23_PAD_CENTER_POSTURE, CUSTOM_23_MEASURED_PLACEMENT_POSTURE)
GRASP_POSTURES = (LEGACY_GRASP_POSTURE, DEFAULT_GRASP_POSTURE, CUSTOM_23_GRASP_POSTURE,
                  CUSTOM_23_PAD_CENTER_POSTURE, CUSTOM_23_MEASURED_PLACEMENT_POSTURE)
UR3_BLOCK_TEMPLATE = 'ur3-hande-block-left'
UR3_BLOCK_TEACHER = 'dual-ur3-hande-block-contact-left-v1'
UR3_BLOCK_POSITIONS = ((.245, 0., .7925), (.247, 0., .7925), (.243, 0., .7925),
                       (.245, .002, .7925), (.245, -.002, .7925))
_TEMPLATES = {
    'reach-left': ('左臂到达', 'Left arm reach', 'left'),
    'reach-right': ('右臂到达', 'Right arm reach', 'right'),
    'pick-place-left': ('左臂真实抓放', 'Left arm contact pick and place', 'left'),
    'bimanual': ('双臂示教', 'Bimanual demonstration', None),
    'freeform': ('自定义示教', 'Custom demonstration', None),
    UR3_BLOCK_TEMPLATE: ('UR3 左臂木块抓放', 'UR3 left wooden-block pick and place', 'left'),
}


def _text(value, name, maximum=2000, empty=False):
    if not isinstance(value, str) or len(value) > maximum or (not empty and not value.strip()):
        raise ValueError(f'{name} must be a nonempty string of at most {maximum} characters')
    return value.strip()


def _exact(value, fields, name):
    if not isinstance(value, dict) or set(value) - set(fields):
        raise ValueError(f'{name} has unsupported fields')


def _number(value, name, low, high, integer=False):
    if (type(value) not in ((int,) if integer else (int, float))
            or not math.isfinite(value) or not low <= value <= high):
        raise ValueError(f'{name} must be {"an integer" if integer else "finite"} in {low}..{high}')
    return value if integer else float(value)


def instruction_side(instruction):
    instruction = instruction.lower() if isinstance(instruction, str) else ''
    left = bool(re.search(r'\bleft\b', instruction)) or '左' in instruction
    right = bool(re.search(r'\bright\b', instruction)) or '右' in instruction
    return 'left' if left and not right else 'right' if right and not left else None


def default_workflow(template_id='freeform', goal=None):
    if template_id not in _TEMPLATES:
        raise ValueError('Unknown task template')
    _, title, side = _TEMPLATES[template_id]
    if template_id == UR3_BLOCK_TEMPLATE:
        return dict(schema=SCHEMA, template_id=template_id, goal=goal or title, teacher_id=UR3_BLOCK_TEACHER,
            success=dict(kind='pick-place', side='left', object_id='cube', target_id='marker',
                min_lift_m=.05, max_penetration_m=.002, tolerance_m=.010, hold_seconds=.5, timeout_seconds=15.),
            collection=dict(method='agent', target_episodes=50, seed=42,
                variation=dict(object_positions_m=[list(point) for point in UR3_BLOCK_POSITIONS],
                               position_jitter_m=0., yaw_jitter_rad=0.)))
    if template_id=='pick-place-left':
        return dict(schema=SCHEMA,template_id=template_id,goal=goal or title,posture_profile=DEFAULT_GRASP_POSTURE,
            success=dict(kind='pick-place',side='left',object_id='block',target_id='placement-target',min_lift_m=.035,max_penetration_m=.002,
                tolerance_m=.015,hold_seconds=.3,timeout_seconds=15.),
            collection=dict(method='agent',target_episodes=50,seed=42,variation=dict(
                object_positions_m=[[.30,.14,.74],[.30,.17,.74],[.30,.20,.74],[.29,.23,.74],[.28,.26,.74]],
                position_jitter_m=.001,yaw_jitter_rad=.02)))
    reach = side is not None
    return dict(schema=SCHEMA, template_id=template_id, goal=goal or title,
                success=(dict(kind='reach', side=side, tolerance_m=.015, hold_seconds=.2, timeout_seconds=5.)
                         if reach else dict(kind='manual', description='Reviewer or external evaluator must verify the task outcome', timeout_seconds=45.)),
                collection=dict(method='agent' if reach else 'manual', target_episodes=50, seed=42,
                                # Keep new reach targets in front of the upper
                                # body: the earlier low offsets put the goal at
                                # the lower edge of the calibrated head image.
                                variation=(dict(target_offset_min_m=[.18, -.04, .15],
                                                target_offset_max_m=[.24, .04, .25]) if reach else {})))


def normalize_workflow(value, *, instruction=None, physics=None):
    # The inventory publishes frozen mappings/tuples. Validate a JSON-shaped
    # local copy instead of rejecting its arrays or mutating shared snapshots.
    if isinstance(value,dict):value=json.loads(json.dumps(value,allow_nan=False))
    if isinstance(value, dict) and value.get('template_id') == UR3_BLOCK_TEMPLATE:
        return _normalize_ur3_blocks(value, instruction)
    _exact(value, ('schema', 'template_id', 'goal', 'success', 'collection', 'posture_profile'), 'workflow')
    if value.get('schema', SCHEMA) != SCHEMA:
        raise ValueError('Unsupported task workflow schema')
    template = value.get('template_id', 'freeform')
    if template not in _TEMPLATES:
        raise ValueError('Unknown task template')
    result = default_workflow(template)
    # Only newly created templates opt in. A saved workflow without this field
    # keeps its original normalized serialization, revision and v2 behavior.
    result.pop('posture_profile',None)
    if 'posture_profile' in value:
        if template!='pick-place-left' or value['posture_profile'] not in GRASP_POSTURES:
            raise ValueError('Unsupported posture_profile for this task template')
        result['posture_profile']=value['posture_profile']
    result['goal'] = _text(value.get('goal', result['goal']), 'goal')
    side = _TEMPLATES[template][2]
    success = value.get('success', result['success'])
    if template=='pick-place-left':
        _exact(success,('kind','side','object_id','target_id','min_lift_m','max_penetration_m','tolerance_m','hold_seconds','timeout_seconds'),'success')
        if success.get('kind','pick-place')!='pick-place' or success.get('side','left')!='left':raise ValueError('Pick-place uses the left arm in its nearbench scene')
        if instruction is not None and instruction_side(instruction)=='right':raise ValueError('Pick-place instruction names the opposite arm')
        for name,expected in (('object_id','block'),('target_id','placement-target')):
            if success.get(name,expected)!=expected:raise ValueError('This pick-place template requires the nearbench block and placement-target')
        success=dict(kind='pick-place',side='left',object_id='block',target_id='placement-target',
            **{name:_number(success.get(name,result['success'][name]),name,low,high) for name,low,high in
                (('min_lift_m',.02,.08),('max_penetration_m',.0001,.002),('tolerance_m',.005,.04),('hold_seconds',.1,2.),('timeout_seconds',2.,120.))})
        if success['hold_seconds']>=success['timeout_seconds']:raise ValueError('Success hold time must be shorter than the episode timeout')
    elif side:
        _exact(success, ('kind', 'side', 'tolerance_m', 'hold_seconds', 'timeout_seconds'), 'success')
        if success.get('kind', 'reach') != 'reach' or success.get('side', side) != side:
            raise ValueError('Reach success condition must match the template arm')
        if instruction is not None and instruction_side(instruction) != side:
            raise ValueError('Reach instructions must name exactly the template left/right arm')
        success = dict(kind='reach', side=side,
                       tolerance_m=_number(success.get('tolerance_m', result['success']['tolerance_m']), 'tolerance_m', .001, .1),
                       hold_seconds=_number(success.get('hold_seconds', result['success']['hold_seconds']), 'hold_seconds', 0., 5.),
                       timeout_seconds=_number(success.get('timeout_seconds', result['success']['timeout_seconds']), 'timeout_seconds', .2, 120.))
        if success['hold_seconds'] >= success['timeout_seconds']:
            raise ValueError('Success hold time must be shorter than the episode timeout')
    else:
        _exact(success, ('kind', 'description', 'timeout_seconds'), 'success')
        if success.get('kind', 'manual') != 'manual':
            raise ValueError('This template has no implemented automatic success evaluator')
        success = dict(kind='manual', description=_text(success.get('description', result['success']['description']), 'success description'),
                       timeout_seconds=_number(success.get('timeout_seconds', 45.), 'timeout_seconds', .2, 3600.))
    # Execution can stop only on a physics tick. Validate before collection or
    # model allocation and preserve the requested value instead of rounding it.
    from physics_contract import physics_contract, normalize_physics_contract
    mode=physics.get('base_mode','fixed') if isinstance(physics,dict) else 'fixed'
    contract=physics_contract() if physics is None else normalize_physics_contract(physics,mode)
    timestep=contract['timestep'];timeout=success['timeout_seconds']
    if abs(round(timeout/timestep)*timestep-timeout)>1e-8:
        raise ValueError(f'timeout_seconds must be a multiple of the {timestep:g} s physics timestep (for example 5.0 or 0.25)')
    collection = value.get('collection', result['collection'])
    _exact(collection, ('method', 'target_episodes', 'seed', 'variation'), 'collection')
    target_count=_number(collection.get('target_episodes',50),'target_episodes',1,100000,True)
    method = collection.get('method', result['collection']['method'])
    if method not in ('agent', 'manual', 'external') or (method == 'agent' and not side):
        raise ValueError('Automatic collection is implemented only for supported single-arm tasks; choose manual or external')
    variation = collection.get('variation', result['collection']['variation'])
    fields = ('object_positions_m','position_jitter_m','yaw_jitter_rad') if template=='pick-place-left' else ('target_offset_min_m', 'target_offset_max_m') if side else ()
    _exact(variation, fields, 'variation')
    if template=='pick-place-left':
        variation={key:copy.deepcopy(variation.get(key,result['collection']['variation'][key])) for key in fields}
        points=variation['object_positions_m']
        if not isinstance(points,list) or len(points)!=5:raise ValueError('Pick-place collection requires five distinct initial positions')
        for point in points:
            if not isinstance(point,list) or len(point)!=3:raise ValueError('Object positions must be world XYZ vectors')
            for value in point:_number(value,'object position',-2.,2.)
            if not .25<=point[0]<=.33 or not .12<=point[1]<=.28 or abs(point[2]-.74)>1e-6:
                raise ValueError('Pick-place positions must remain on the supported nearbench tabletop')
        if len({tuple(point) for point in points})!=5:raise ValueError('Pick-place initial positions must be distinct')
        variation['position_jitter_m']=_number(variation['position_jitter_m'],'position_jitter_m',0.,.005)
        variation['yaw_jitter_rad']=_number(variation['yaw_jitter_rad'],'yaw_jitter_rad',0.,.1)
        if method=='agent' and target_count%5:raise ValueError('Pick-place target_episodes must be a multiple of five for balanced demonstrations')
    elif side:
        variation = {key: copy.deepcopy(variation.get(key, result['collection']['variation'][key])) for key in fields}
        for key, vector in variation.items():
            if not isinstance(vector, list) or len(vector) != 3:
                raise ValueError(f'{key} must have three metric offsets')
            variation[key] = [_number(number, key, -.25, .25) for number in vector]
        if any(lo > hi for lo, hi in zip(variation[fields[0]], variation[fields[1]])):
            raise ValueError('Target variation minimum exceeds maximum')
    result.update(success=success, collection=dict(method=method,
        target_episodes=target_count,
        seed=_number(collection.get('seed', 42), 'seed', 0, 2**32-1, True), variation=variation))
    return result


def _normalize_ur3_blocks(value, instruction):
    """Finite Hand-E anchors and evaluator thresholds cannot expand by editing."""
    reference = default_workflow(UR3_BLOCK_TEMPLATE)
    _exact(value, reference, 'UR3 workflow')
    if value.get('schema', SCHEMA) != SCHEMA or value.get('teacher_id') != UR3_BLOCK_TEACHER:
        raise ValueError('UR3 block workflow requires its separately identified contact teacher')
    if instruction is not None and instruction_side(instruction) == 'right':
        raise ValueError('UR3 block workflow uses the left arm')
    success = value.get('success', reference['success'])
    if success != reference['success']:
        raise ValueError('UR3 block success conditions must match the finite qualification protocol')
    collection = value.get('collection', reference['collection'])
    _exact(collection, reference['collection'], 'UR3 collection')
    if collection.get('method', 'agent') != 'agent':
        raise ValueError('Use the manual template for user-controlled Hand-E demonstrations')
    variation = collection.get('variation', reference['collection']['variation'])
    if variation != reference['collection']['variation']:
        raise ValueError('UR3 block teaching permits only the five fixed anchors with zero jitter/yaw')
    for point in variation['object_positions_m']:
        for coordinate in point:_number(coordinate,'UR3 object position',-2.,2.)
    for field in ('position_jitter_m','yaw_jitter_rad'):_number(variation[field],field,0.,0.)
    count = _number(collection.get('target_episodes', 50), 'target_episodes', 5, 100000, True)
    if count % 5:
        raise ValueError('UR3 block target_episodes must be a multiple of five for balanced anchors')
    reference['goal'] = _text(value.get('goal', reference['goal']), 'goal')
    reference['collection'].update(target_episodes=count,
        seed=_number(collection.get('seed', 42), 'seed', 0, 2**32-1, True))
    return reference


def resolve_workflow(task):
    """Return a view for legacy tasks without writing or relabelling their files."""
    if 'workflow' in task:
        return normalize_workflow(task['workflow'], instruction=task.get('instruction'),physics=task.get('physics_contract'))
    side = instruction_side(task.get('instruction'))
    workflow=default_workflow('reach-' + side if side else 'freeform', task.get('instruction') or 'Custom demonstration')
    if side:
        # Compatibility view only: do not tighten an existing checkpoint's
        # benchmark or relabel its task because new templates use stricter goals.
        workflow['success'].update(tolerance_m=.03,hold_seconds=0.,timeout_seconds=4.)
    return workflow


def task_semantics(task):
    workflow = resolve_workflow(task)
    return dict(**{key:workflow[key] for key in ('template_id','goal','success')},variation=copy.deepcopy(workflow['collection']['variation']),
                **({'posture_profile':workflow['posture_profile']} if 'posture_profile' in workflow else {}),
                **({'teacher_id':workflow['teacher_id']} if 'teacher_id' in workflow else {}))


def catalogue():
    return [dict(id=key, family='vla', title=en, label_zh=zh, label_en=en, available=True,
                 reason='Five-anchor physical qualification is pending' if key==UR3_BLOCK_TEMPLATE else '',
                 automatic_collection=side is not None and key!=UR3_BLOCK_TEMPLATE, automatic_evaluation=side is not None,
                 **({'environment_id':'g1-nearbench-blocks'} if key=='pick-place-left' else {}),
                 **({'environment_id':'dual-ur3-hande-fixed-bench-25mm-v1',
                     'robot_profile_id':'dual-ur3-hande-3cam-candidate-v1'} if key==UR3_BLOCK_TEMPLATE else {}),
                 workflow=default_workflow(key)) for key, (zh, en, side) in _TEMPLATES.items()]

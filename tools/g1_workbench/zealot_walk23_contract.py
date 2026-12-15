"""Portable robot, motion, controller and model identity for the bounded 23-axis task."""
import hashlib
import json
from pathlib import Path
import struct

import numpy as np

import zealot_walk23_stack as stack

RUNNER = 'zealot-g1-walk23'
CONTRACT = 'dorobot.zealot-g1-walk23.v2'
BACKEND = 'zealot-nexus'
WORKER_PROTOCOL = 'dorobot.zealot-walk23-worker.v2'
COMMAND = (.3, 0., 0.)
URDF = stack.base.ROOT / 'data/robot_profiles/g1-23dof/g1_23dof_rev_1_0.urdf'
QUALIFIED = stack.DATA / 'qualified-checkpoint.json'
sha256 = stack.sha


def reference_identity():
    from robot_identity import checked_source
    lock = stack.source_lock()
    body = json.loads((stack.DATA/'g1-23-import.json').read_bytes())
    checked_source(URDF.read_bytes(), body['source_sha256'], 'Walk23 body')
    sources = json.loads((URDF.parent/'sources.json').read_bytes())
    profile = json.loads((stack.DATA/'profile.json').read_bytes())
    camera = json.loads((stack.base.ROOT/'data/g1_workbench/assembly.json').read_bytes())['cameras']['head']
    recipes = [*stack.SOURCE.glob('*_generator.py'), stack.SOURCE/'requirements.txt',
               Path(__file__).with_name('zealot_walk23_generate.py')]
    generation = dict(sources={p.name:stack.source_digest(p) for p in recipes},
                      fitted_gait_parameters_sha256=stack.sha(stack.DATA/'gait-parameters.npz'))
    return dict(backend=BACKEND, source_lock=lock, generation=generation, checkpoint_tag=profile['checkpoint_tag'],
        engine=dict(id='haixuanTao.nexus',commit=lock['repos']['nexus'],backend='webgpu',
                    solver_iterations=8,time_substep_s=.000625,refresh=0),
        robot=dict(id=RUNNER,body='g1_23dof_rev_1_0',source_revision=sources['revision'],
                   urdf_sha256=body['source_sha256'],asset='g1-23-zealot.xml',sha256=body['asset_sha256'],
                   scalar_joints=23,rigid_bodies=24,generalized_dofs=29,gripper_count=0,
                   joint_order=body['joint_order'],assembled=False,cameras=['head'],
                   presentation_assets={v['path']:v['sha256'] for v in sources['files']},
                   observer=dict(camera='head',mount='d435_link',calibration=camera,policy_input=False)),
        collision=dict(asset='source-foot-spheres.json',sha256=lock['assets']['source-foot-spheres.json'],
                       feet=2,spheres_per_foot=4,radius_m=.005,ground='flat'),
        controller=dict(id='walk23.inverse-dynamics-position-velocity-pd.v2',physics_dt=.005,
            control_dt=.02,decimation=4,solver_iterations=8,profile=profile['profile'],
            reference_sha256=lock['assets']['walk23-reference.json'],frequency_hz=200,cycle_frames=160,
            torque_sha256=lock['assets']['torque-contract.json'],leg_order=body['joint_order'][:12],
            upper_nominal=11,root_dofs_unactuated=6,residual_clip=[-3,3],residual_scale_rad=.30,
            mechanical_faults=profile['mechanical_faults']),
        command=list(COMMAND),capabilities=['fixed-forward-0.3m-s-flat'],
        observation_dim=79,critic_observation_dim=90,actions=12,
        observations=dict(history=1,actor=['last_applied_residual12','body_command4','leg_angle12',
            'leg_rate12','projected_gravity3','phase_sin_cos2','body_gyro3','flat_step_cue5',
            'reference_leg_angle12','reference_leg_rate_x0.1_12','reference_support2'],
            critic_append=['body_linear_velocity3','body_angular_velocity3','flat_clean_step_cue5'],
            normalizers=['obs_norm','critic_norm'],normalization='Zealot saved Welford mean/m2/count'),
        physics_sha256=stack.digest([lock['repos']['nexus'],lock['files'],lock['assets']['g1-23-zealot.xml']]),
        threshold=profile['promotion'])


def scene_digest(identity=None):
    return stack.digest(identity or reference_identity())


def _load_weights(path):
    from safetensors.numpy import load as load_tensors
    path = Path(path)
    if path.stat().st_size > 8*1024*1024:
        raise ValueError('Oversized walk23 checkpoint')
    data = path.read_bytes()
    hsize, = struct.unpack('<Q', data[:8])
    if not 2 <= hsize <= min(1024*1024, len(data)-8):
        raise ValueError('Invalid SafeTensors header size')
    tag = json.loads((stack.DATA/'profile.json').read_bytes())['checkpoint_tag']
    if json.loads(data[8:8+hsize]).get('__metadata__',{}).get('dorobot_walk_contract') != tag:
        raise ValueError('Checkpoint requires a different native task or action clock')
    tensors = load_tensors(data)
    shapes = {'log_std':(12,), 'lr':(1,)}
    for label, widths in [('actor',[79,256,256,128,12]),('critic',[90,512,256,128,1])]:
        for i,(n,m) in enumerate(zip(widths,widths[1:])):
            shapes[label+'.w_'+str(i)] = (m,n)
            shapes[label+'.b_'+str(i)] = (m,)
    norm = {}
    for prefix,width in [('obs_norm',79),('critic_norm',90)]:
        for field,n in [('count',1),('mean',width),('m2',width)]:
            key = prefix+'.'+field
            shapes[key] = (n,)
        if any(k not in tensors for k in (prefix+'.m2',prefix+'.count')) or np.any(tensors[prefix+'.m2']<0) or np.any(tensors[prefix+'.count']<=0):
            raise ValueError('Walk23 model has invalid saved normalization statistics')
    if set(tensors) != set(shapes):
        raise ValueError('Walk23 checkpoint tensor names differ from the native schema')
    for k,shape in shapes.items():
        a = tensors.get(k)
        if a is None or a.shape != shape or a.dtype != np.float32 or not np.isfinite(a).all():
            raise ValueError(f'Walk23 tensor differs in shape, dtype or finiteness: {k}')
        if k.startswith(('obs_norm.','critic_norm.')):
            norm[k] = hashlib.sha256(a.astype('<f4',copy=False).tobytes()).hexdigest()
    return tensors, hashlib.sha256(data).hexdigest(), norm


def validate_weights(path):
    return _load_weights(path)[0]


def _qualification(digest):
    selected = json.loads(QUALIFIED.read_bytes())
    if selected['checkpoint_sha256'] == digest:
        return selected
    return dict(scope='This native checkpoint requires its own closed-loop evaluation.',evaluation=[])


def metadata(checkpoint, **fields):
    _, sha, norms = _load_weights(checkpoint)
    return dict(fields, contract=CONTRACT, runner=RUNNER, backend=BACKEND, reference=reference_identity(),
                command=list(COMMAND),checkpoint_sha256=sha,normalizer_tensor_sha256=norms,
                qualification=_qualification(sha),worker_protocol=WORKER_PROTOCOL)


def validate_metadata(value):
    if (value.get('contract') != CONTRACT or value.get('runner') != RUNNER or value.get('backend') != BACKEND
        or value.get('worker_protocol') != WORKER_PROTOCOL or value.get('command') != list(COMMAND)
        or value.get('reference') != reference_identity()
        or value.get('qualification') != _qualification(value.get('checkpoint_sha256'))):
        raise ValueError('Walk23 task, provenance or evaluation scope differs')
    return value


def load_metadata(checkpoint):
    path = Path(checkpoint)
    value = validate_metadata(json.loads(path.with_suffix('.json').read_bytes()))
    _, sha, norms = _load_weights(path)
    if sha != value.get('checkpoint_sha256') or norms != value.get('normalizer_tensor_sha256'):
        raise ValueError('Walk23 actor, critic or saved normalizer fingerprint differs')
    return value

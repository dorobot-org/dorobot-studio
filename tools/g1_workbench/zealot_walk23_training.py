"""Independent train-only recipe. The frozen v2 inference source and binary lock stay intact."""
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import sys

import zealot_walk23_stack as stack

RECIPE = 'dorobot.zealot-walk23-ppo.v3'
SOURCE = stack.SOURCE/'training-v3'
STAMP = stack.base.STACK/'walk23-training-v3.json'
MODES = ('fresh','warm_start','optimizer_resume_new_episodes')
DEFAULT_WARM_START_LR = 1e-4
LR_BOUNDS = (1e-5, 1e-2)
PRIOR_RECIPE_SHA256 = 'b7cd3d2b34b5797569f1b1b08696e3b31991dbb76b2e77b99dc753fa9d3604b1'
MEMBERS = ('policy.safetensors','optimizer.safetensors','continuation.json')
BINARY = 'dorobot_walk23_train_v3'


def identities():
    import zealot_walk23_contract as task
    identity = task.reference_identity()
    rule = {'sources':{p.name:stack.source_digest(p) for p in [*sorted(SOURCE.glob('*.rs')),
                  SOURCE/'learner.patch',Path(__file__)]},'recipe':RECIPE,'task':task.scene_digest(identity)}
    files = identity['source_lock']['files']
    reward = next(value for name,value in files.items() if name.endswith('/walk_members.rs'))
    contracts = dict(robot=stack.digest(identity['robot']),physics=identity['physics_sha256'],
                     collision=stack.digest(identity['collision']),controller=stack.digest(identity['controller']),
                     observations=stack.digest(identity['observations']),reference=identity['controller']['reference_sha256'],
                     reward=stack.digest([reward,files[next(k for k in files if k.endswith('/walk_contract.rs'))]]))
    return dict(recipe=RECIPE,recipe_sha256=stack.digest(rule),task_identity=rule['task'],contracts=contracts)


def executable():
    return stack.base.TARGET/'release'/(BINARY+('.exe' if os.name=='nt' else ''))


def _directory(ids):
    return stack.base.STACK/('walk23-learn-'+ids['recipe_sha256'][:12])


def valid_warm_start_lr(value):
    return type(value) in (float,int) and LR_BOUNDS[0] <= value <= LR_BOUNDS[1] and math.isfinite(value)


def _manifest(directory):
    directory=Path(directory)
    if (not directory.is_dir() or directory.is_symlink() or
            {p.name for p in directory.iterdir()}!=set(MEMBERS)|{'manifest.json'}):
        raise ValueError('Optimizer resume requires a complete v3 archive. A policy-only checkpoint supports warm_start.')
    for path in directory.iterdir():
        if path.is_symlink() or not path.is_file() or path.stat().st_size>16*1024*1024:
            raise ValueError('Invalid walk23 archive member type or size')
    value=json.loads((directory/'manifest.json').read_bytes())
    required=set(identities())|{'schema','seed','completed_updates','optimizer_step','schedule_horizon',
                                'run_mode','new_episodes_on_restore','files','optimizer_backend','source_sha256'}
    current=identities()
    prior=value.get('recipe_sha256')==PRIOR_RECIPE_SHA256
    if value.get('run_mode')=='warm_start' and not prior:
        required.add('warm_start_lr')
        if not valid_warm_start_lr(value.get('warm_start_lr')):
            raise ValueError('Invalid warm-start initial learning rate in archive')
    if (set(value)!=required or value['schema']!='dorobot.zealot-walk23-archive.v1'
            or any(value[k]!=v for k,v in current.items() if k!='recipe_sha256')
            or (not prior and value['recipe_sha256']!=current['recipe_sha256']) or value['run_mode'] not in MODES
            or value['new_episodes_on_restore'] is not True or set(value['files'])!=set(MEMBERS)
            or value['optimizer_backend']!='zealot-native-gpu-ppo'):
        raise ValueError('Archive recipe, physical task or member declaration differs')
    source=value['source_sha256']
    if ((source is None)!=(value['run_mode']=='fresh') or
        (source is not None and (not isinstance(source,str) or len(source)!=64 or any(c not in '0123456789abcdef' for c in source)))):
        raise ValueError('Walk23 archive source identity differs from its initialization mode')
    for k in ('seed','completed_updates','optimizer_step','schedule_horizon'):
        if type(value[k]) is not int:
            raise ValueError(f'Invalid walk23 archive counter {k}')
    n=value['completed_updates'];g=value['optimizer_step']
    if not (0<=value['seed']<2**32 and 1<=n<=value['schedule_horizon']<=500 and 4*n<=g<=20*n and g%4==0):
        raise ValueError('Invalid walk23 optimizer or schedule counters')
    if any(stack.sha(directory/name)!=h for name,h in value['files'].items()):
        raise ValueError('Walk23 archive member SHA-256 mismatch')
    return value


def validate_archive(directory):
    import numpy as np
    from safetensors.numpy import load_file
    import zealot_walk23_contract as task
    directory=Path(directory)
    value=_manifest(directory)
    weights=task.validate_weights(directory/'policy.safetensors')
    ts=load_file(str(directory/'optimizer.safetensors'))
    keys={'gstep','iter_done','rew_ema','best_ema','terrain'}
    for prefix,dims in [('actor',[79,256,256,128,12]),('critic',[90,512,256,128,1])]:
        width=prefix+'.dims';keys.add(width)
        if not np.array_equal(ts.get(width),dims):
            raise ValueError('Walk23 optimizer architecture differs')
        for i,(a,b) in enumerate(zip(dims,dims[1:])):
            for moment,shape in [('mw',(b,a)),('vw',(b,a)),('mb',(b,)),('vb',(b,))]:
                name=f'{prefix}.{moment}_{i}';keys.add(name)
                t=ts.get(name)
                if (t is None or t.shape!=shape or t.dtype!=np.float32 or not np.isfinite(t).all()
                    or (moment.startswith('v') and np.any(t<0))):
                    raise ValueError(f'Invalid optimizer moment {name}')
    if set(ts)!=keys or ts['terrain'].shape!=(0,3):
        raise ValueError('Walk23 optimizer fields or flat curriculum differ')
    for k,expected in [('gstep',value['optimizer_step']),('iter_done',value['completed_updates'])]:
        if ts[k].dtype!=np.float64 or ts[k].shape!=(1,) or ts[k][0]!=expected:
            raise ValueError('Walk23 optimizer counter does not match the archive')
    if any(ts[k].shape!=(1,) or ts[k].dtype!=np.float32 or not np.isfinite(ts[k]).all() for k in ('best_ema','rew_ema')):
        raise ValueError('Walk23 reward EMA is invalid')
    extra=json.loads((directory/'continuation.json').read_bytes())
    if set(extra)!={'adaptive_lr','log_std_adam_m','log_std_adam_v','exploration_lcg','env'}:
        raise ValueError('Walk23 continuation state is incomplete')
    for k in ('log_std_adam_m','log_std_adam_v'):
        t=np.asarray(extra[k],dtype=np.float32)
        if t.shape!=(12,) or not np.isfinite(t).all() or (k.endswith('_v') and np.any(t<0)):
            raise ValueError('Invalid walk23 exploration moments')
    lr=extra['adaptive_lr']
    if type(lr) not in (int,float) or not np.isfinite(lr) or lr<=0 or np.float32(lr)!=weights['lr'][0]:
        raise ValueError('Adaptive learning rate differs from the saved policy')
    def u64(n):return type(n) is int and 0<=n<2**64
    env=extra['env']
    if (not u64(extra['exploration_lcg']) or set(env)!={'global_step','command','motor_delay','arm'} or
        not u64(env['global_step']) or env['global_step']!=24*value['completed_updates'] or
        any(not isinstance(env[k],list) or len(env[k])!=256 or not all(map(u64,env[k])) for k in ('command','motor_delay','arm'))):
        raise ValueError('Walk23 random streams or environment counters differ')
    return value


def environment(seed,mode,source,updates,schedule_horizon,*,warm_start_lr=None):
    if mode not in MODES or type(updates) is not int or type(schedule_horizon) is not int or not 1<=updates<=schedule_horizon<=500:
        raise ValueError('Walk23 requires a supported training mode and absolute schedule horizon of 1..500 updates')
    if seed is not None and (type(seed) is not int or not 0<=seed<2**32):
        raise ValueError('Walk23 requires a uint32 seed')
    if (source is None)!=(mode=='fresh'):
        raise ValueError('Walk23 source must match the selected initialization mode')
    if source is not None:
        source=Path(source).resolve(strict=True)
        if mode=='warm_start':
            import zealot_walk23_contract as task
            task.load_metadata(source)
        else:
            archive=validate_archive(source)
            if (seed is not None and seed!=archive['seed'] or schedule_horizon!=archive['schedule_horizon'] or
                archive['completed_updates']+updates>schedule_horizon):
                raise ValueError('Optimizer resume must preserve seed, schedule horizon and remaining budget')
            seed=archive['seed']
    if type(seed) is not int or not 0<=seed<2**32:
        raise ValueError('Walk23 requires a uint32 training seed')
    env={k:v for k,v in stack.runtime_environment(231129,evaluation=False).items() if not k.startswith('WALK23_')}
    ids=identities()
    env.update(DOROBOT_TRAIN_SEED=str(seed),WALK23_TRAIN_MODE=mode,WALK23_SCHEDULE_HORIZON=str(schedule_horizon),
               WALK23_TRAIN_RECIPE_SHA256=ids['recipe_sha256'],WALK23_TASK_IDENTITY=ids['task_identity'],
               WALK23_CONTRACTS_JSON=json.dumps(ids['contracts'],sort_keys=True,separators=(',',':')))
    if mode=='warm_start':
        warm_start_lr=DEFAULT_WARM_START_LR if warm_start_lr is None else warm_start_lr
        if not valid_warm_start_lr(warm_start_lr):
            raise ValueError('Warm-start initial learning rate must be finite and in [0.00001, 0.01]')
        env['WALK23_WARM_START_LR']=str(warm_start_lr)
    elif warm_start_lr is not None:
        raise ValueError('A warm-start initial learning rate applies only to warm_start')
    if source is not None:env['WALK23_TRAIN_SOURCE']=str(source)
    return env


def current():
    try:
        rec=json.loads(STAMP.read_bytes()); ids=identities()
        return (rec['source']==ids and rec['binary_sha256']==stack.sha(executable()) and
                rec['tree']==stack.tree_state(_directory(ids)) and stack.current())
    except (OSError,ValueError,KeyError,RuntimeError,subprocess.SubprocessError):
        return False


def setup(*,sources_only=False):
    from manage import lock
    # The normal setup may use stock mise Python. Re-enter the project environment for safetensors and numpy.
    try:import safetensors, numpy
    except ModuleNotFoundError:
        py=stack.base.ROOT/('.venv-g1/Scripts/python.exe' if os.name=='nt' else '.venv-g1/bin/python')
        if not py.is_file():raise RuntimeError('Prepare the G1 project runtime before the walk23 learner')
        code=f'import zealot_walk23_training as t;t.setup(sources_only={bool(sources_only)!r})'
        return stack.base.run([str(py),'-B','-c',code],cwd=Path(__file__).parent,timeout=1800)
    stack.setup(sources_only=sources_only)
    with lock('zealot-setup'):
        ids=identities();dest=_directory(ids)
        source=stack.source_lock();_,core=stack.paths(source)
        if not dest.exists():
            from artifact_staging import publish_staging_directory
            with publish_staging_directory(stack.base.STACK,prefix='prepare-walk23-') as stage:
                tree=stage/'zealot'
                stack.prepare_one('zealot',tree,source,core)
                stack.base.run(['git','apply','--whitespace=nowarn',str(SOURCE/'learner.patch')],cwd=tree,capture=True)
                for f in SOURCE.glob('*.rs'):shutil.copyfile(f,tree/'src/biped'/f.name)
                receipt=dict(source=ids,tree=stack.tree_state(tree))
                (tree/'.git/walk23-recipe.json').write_text(json.dumps(receipt),encoding='utf8')
                tree.rename(dest)
        receipt=json.loads((dest/'.git/walk23-recipe.json').read_bytes())
        if receipt['source']!=ids or stack.tree_state(dest)!=receipt['tree']:
            raise ValueError('Walk23 learner tree has external changes')
        if sources_only:return ids
        if current():return json.loads(STAMP.read_bytes())
        env=environment(231129,'fresh',None,1,1)
        env['WALK23_PRIOR_RECIPE_SHA256']=PRIOR_RECIPE_SHA256
        log=stack.base.WORK/'walk23-training-v3-build.log'
        args=[shutil.which('mise'),'exec','--','cargo','build','--release','--locked','--manifest-path',
              str(dest/'Cargo.toml'),'--features',' '.join(source['features']),'--bin',BINARY]
        with log.open('wb') as f:
            result=subprocess.run(args,cwd=dest,env=env,stdout=f,stderr=subprocess.STDOUT)
        if result.returncode:
            raise RuntimeError(log.read_text(encoding='utf8',errors='replace')[-5500:])
        if identities()!=ids:
            raise RuntimeError('Walk23 training recipe changed during compilation')
        rec=dict(schema='dorobot.walk23-learner-build.v3',source=ids,tree=stack.tree_state(dest),
                 binary_sha256=stack.sha(executable()))
        pending=STAMP.with_suffix('.pending')
        pending.write_text(json.dumps(rec,indent=2)+'\n',encoding='utf8');pending.replace(STAMP)
        return rec

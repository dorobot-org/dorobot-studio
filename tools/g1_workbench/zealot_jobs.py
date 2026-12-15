"""Native Zealot jobs behind the existing workbench queue and worker entry."""
import json
import math
import os
from pathlib import Path
import queue
import re
import shutil
import subprocess
import threading
import time

import numpy as np
from safetensors.numpy import load_file

from dataset import atomic_json
import zealot_contract as contract
from zealot_probe import actor_header, baseline_environment, interactive_probe, validate_training_state
import zealot_stack as stack

PREFIX = 'DOROBOT_ZEALOT_TRAIN '
ROLLOUT_STEPS = 24


def integer(config, name, default, low, high):
    value = config.get(name, default)
    if type(value) is not int or not low <= value <= high:
        raise ValueError(f'{name} must be an integer in {low}..{high}')
    return value


def validate_weights(path):
    actor_header(path)
    values = load_file(str(path))
    for prefix, widths in (('actor', [395,256,256,128,12]), ('critic', [90,512,256,128,1])):
        for index, (a,b) in enumerate(zip(widths, widths[1:])):
            for key, shape in ((f'{prefix}.w_{index}', (b,a)), (f'{prefix}.b_{index}', (b,))):
                if key not in values or values[key].shape != shape:
                    raise ValueError(f'Unexpected Zealot tensor: {key}')
    for name, width in (('obs_norm',395), ('critic_norm',90)):
        for suffix, shape in (('mean',(width,)), ('m2',(width,)), ('count',(1,))):
            key = name+'.'+suffix
            if key not in values or values[key].shape != shape:
                raise ValueError(f'Unexpected Zealot normalizer: {key}')
        if values[name+'.count'][0] <= 0 or np.any(values[name+'.m2'] < 0):
            raise ValueError('Invalid saved Zealot normalization statistics')
    if values.get('log_std',np.empty(0)).shape != (12,):
        raise ValueError('Unexpected Zealot exploration dimensions')
    if not all(np.isfinite(value).all() for value in values.values()):
        raise ValueError('Nonfinite Zealot checkpoint tensors')
    return values


def copy_immutable(source, target):
    before = contract.sha256(source)
    shutil.copyfile(source, target)
    if contract.sha256(source) != before or contract.sha256(target) != before:
        raise ValueError('Checkpoint changed while copying; use an immutable saved model')


def validate_optimizer_state(weights,state):
    counters=validate_training_state(weights,state)
    for prefix,widths in (('actor',[395,256,256,128,12]),('critic',[90,512,256,128,1])):
        if not np.array_equal(state.get(prefix+'.dims'),widths):
            raise ValueError(f'Optimizer {prefix} architecture differs from the reference')
        for index,(a,b) in enumerate(zip(widths,widths[1:])):
            for moment in ('mw','vw','mb','vb'):
                value=state.get(f'{prefix}.{moment}_{index}')
                shape=(b,a) if moment.endswith('w') else (b,)
                if value is None or value.shape!=shape:
                    raise ValueError(f'Optimizer tensor dimensions differ: {prefix}.{moment}_{index}')
                if moment.startswith('v') and np.any(value<0):
                    raise ValueError('Optimizer second moments must be nonnegative')
    if np.asarray(state.get('rew_ema')).shape!=(1,) or np.asarray(state.get('best_ema')).shape!=(1,):
        raise ValueError('Invalid optimizer reward EMA state')
    terrain=np.asarray(state.get('terrain'))
    if terrain.ndim!=2 or terrain.shape[1]!=3 or np.any(terrain<0) or np.any(terrain!=np.floor(terrain)):
        raise ValueError('Invalid optimizer terrain curriculum state')
    return counters


def publish(out, model, *, source=None, final=True, **fields):
    value = contract.metadata(model, source=source, **fields)
    sidecar = Path(str(model)+'.train')
    value['optimizer_sha256'] = contract.sha256(sidecar) if sidecar.is_file() else None
    value['resume_modes'] = ['weights','optimizer'] if sidecar.is_file() else ['weights']
    atomic_json(model.with_suffix('.json'), value)
    atomic_json(out/'checkpoint.json',dict(directory=str(out.resolve()), relative_directory='.',
        artifact=model.name,training_step=value.get('training_step',0),final=final))
    return value


def training_parameters(config):
    for name in ('n_steps','n_epochs','batch_size','learning_rate','gamma','gae_lambda','clip_range','ent_coef'):
        if name in config:
            raise ValueError(f'{name} belongs to the old PPO adapter; choose the native Zealot recipe')
    count = integer(config,'num_envs',32,1,2048)
    if 'iterations' in config:
        iterations = integer(config,'iterations',1,1,1000000)
    else:
        requested = integer(config,'steps',10000,1,1000000000)
        iterations = math.ceil(requested/(count*ROLLOUT_STEPS))
    return dict(iterations=iterations,num_envs=count,rollout_steps=ROLLOUT_STEPS,
        requested_environment_steps=config.get('steps'),environment_steps=iterations*count*ROLLOUT_STEPS)


def train(config, out):
    p = training_parameters(config)
    seed = integer(config,'seed',42,0,2**32-1)
    if config.get('device','auto') not in ('auto','vulkan','metal','webgpu'):
        raise ValueError('Native Zealot uses WebGPU; Torch cpu/cuda/mps device choices do not apply')
    model = out/'policy.safetensors'
    mode = config.get('resume_mode','weights')
    if mode not in ('weights','optimizer'):
        raise ValueError('Zealot supports weights or optimizer continuation; exact full-state resume is unavailable')
    source = None
    initial_optimizer_step=None
    if config.get('checkpoint'):
        original = Path(config['checkpoint']).resolve(strict=True)
        source = contract.load_metadata(original)
        validate_weights(original)
        copy_immutable(original, model)
        if mode == 'optimizer':
            state = Path(str(original)+'.train')
            if not state.is_file() or source.get('optimizer_sha256') != contract.sha256(state):
                raise ValueError('Optimizer continuation requires the matching validated .train state')
            restored=validate_optimizer_state(load_file(str(original)),load_file(str(state)))
            initial_optimizer_step=restored['gstep']
            copy_immutable(state,Path(str(model)+'.train'))
    elif mode != 'weights':
        raise ValueError('Choose a checkpoint before requesting optimizer continuation')
    if (out/'cancel').exists():
        raise InterruptedError('Cancelled before native training started')
    env, profile = baseline_environment([0.,0.,0.],seed)
    # Training retains the source command sampler; never pin evaluation commands.
    env.pop('BIPED_EVAL_CMD'); profile.pop('BIPED_EVAL_CMD')
    env.pop('BIPED_DRIVE_SEED'); profile.pop('BIPED_DRIVE_SEED')
    settings = dict(DOROBOT_TRAIN_PARENT_PIPE='1',DOROBOT_TRAIN_PROGRESS='1',
                    DOROBOT_TRAIN_SEED=str(seed),DOROBOT_TRAIN_CANCEL_FILE=str(out/'cancel'))
    env.update(settings)
    atomic_json(out/'execution.json',dict(backend=contract.BACKEND,algorithm='Zealot PPO',
        reference=contract.reference_identity(),profile=profile,seed=seed,training_parameters=p,
        seed_semantics='Requested seed initializes both environment templates and native learner RNG',
        continuation='Weights or actor/critic Adam moments, EMA and terrain; RNG, live physics, log-std moments, schedule and adaptive LR restart',
        initial_optimizer_step=initial_optimizer_step,quality_status='not_evaluated'))
    atomic_json(out/'progress.json',dict(phase='preparing native Zealot',step=0,total=p['environment_steps']))
    events = queue.Queue(128)
    options = {'creationflags':subprocess.CREATE_NO_WINDOW} if os.name == 'nt' else {}
    started = time.monotonic()
    with (out/'native.stderr.log').open('wb') as stderr, (out/'native.stdout.log').open('wb') as log:
        process = subprocess.Popen([str(stack.executable('biped_train_gpu')),str(p['iterations']),
            str(p['num_envs']),str(model)],cwd=stack.STACK/'zealot',env=env,
            stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=stderr,**options)
        def read():
            try:
                while True:
                    line = process.stdout.readline(65537)
                    if not line: break
                    if len(line)>65536 or not line.endswith(b'\n'):
                        raise RuntimeError('Native training exceeded its log framing limit')
                    log.write(line); log.flush()
                    text = line.decode('utf-8',errors='replace')
                    if text.startswith(PREFIX):events.put(json.loads(text[len(PREFIX):]))
            except BaseException as error:events.put(error)
            finally:events.put(None)
        reader = threading.Thread(target=read,name='zealot-training-log',daemon=True)
        reader.start()
        latest = None
        try:
            while True:
                try: event = events.get(timeout=.2)
                except queue.Empty:
                    if process.poll() is not None and not reader.is_alive():break
                    continue
                if event is None:break
                if isinstance(event,BaseException):raise event
                if (type(event.get('iteration')) is not int or not 1<=event['iteration']<=p['iterations']
                        or event.get('num_envs')!=p['num_envs']
                        or event.get('environment_steps')!=event['iteration']*p['num_envs']*ROLLOUT_STEPS
                        or (latest and event['iteration']!=latest['iteration']+1)
                        or not math.isfinite(event.get('mean_reward',float('nan')))):
                    raise RuntimeError('Native training returned invalid or stale progress')
                latest = event
                atomic_json(out/'progress.json',dict(event,phase='native Zealot training',
                    step=event['environment_steps'],total=p['environment_steps'],elapsed=time.monotonic()-started))
            code = process.wait(timeout=10)
            if code:raise RuntimeError(f'Native Zealot trainer exited {code}; inspect native.stderr.log')
        finally:
            process.stdin.close()
            if process.poll() is None:
                try:process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.terminate()
                    try:process.wait(timeout=3)
                    except subprocess.TimeoutExpired:process.kill();process.wait(timeout=3)
            reader.join(timeout=3)
            process.stdout.close()
    cancelled = (out/'cancel').exists()
    if latest is None:
        if cancelled:raise InterruptedError('Cancelled before an optimizer iteration completed')
        raise RuntimeError('Trainer completed without a measured optimizer update')
    if not cancelled and latest['iteration']!=p['iterations']:
        raise RuntimeError('Trainer stopped before the requested budget was completed')
    counters = validate_optimizer_state(validate_weights(model),load_file(str(model)+'.train'))
    if counters['iter_done']!=latest['iteration'] or counters['gstep']!=latest['optimizer_step']:
        raise RuntimeError('Saved optimizer state differs from the completed training report')
    diagnostics = (out/'native.stdout.log').read_text(encoding='utf-8',errors='replace')
    if mode == 'optimizer':
        acknowledgements=re.findall(r'\[resume\] optimizer state restored from [^\n]* \(gstep (\d+),',diagnostics)
        if acknowledgements!=[str(initial_optimizer_step)] or counters['gstep']<=initial_optimizer_step:
            raise RuntimeError('Optimizer continuation did not restore and advance the exact source gstep')
    total = (source or {}).get('training_step',0)+latest['environment_steps']
    lineage=(dict(contract=source['contract'],checkpoint_sha256=source['checkpoint_sha256'],
                  optimizer_sha256=source.get('optimizer_sha256'),training_step=source.get('training_step',0))
             if source else None)
    value = publish(out,model,source=lineage,final=not cancelled,training_step=total,
        training_parameters=p,seed=seed,optimizer_counters=counters,algorithm='Zealot PPO',
        quality_status='not_evaluated',inference_only=False,resume_mode=mode)
    atomic_json(out/'training-summary.json',dict(training_step=total,optimizer_counters=counters,
        checkpoint_sha256=value['checkpoint_sha256'],cancelled=cancelled,elapsed=time.monotonic()-started))
    atomic_json(out/'progress.json',dict(phase='cancelled' if cancelled else 'completed',
        step=latest['environment_steps'],total=p['environment_steps'],elapsed=time.monotonic()-started))


def run(config):
    if not stack.current():
        raise RuntimeError('Pinned Zealot build is missing or stale; run the canonical zealot-setup action')
    out = Path(config['output']).resolve();out.mkdir(parents=True,exist_ok=True)
    if config['kind']=='locomotion_train':return train(config,out)
    original = Path(config['checkpoint']).resolve(strict=True)
    validate_weights(original)
    if config['kind']=='locomotion_import':
        if config.get('source_profile')!='zealot-v30-12':
            raise ValueError('Select the explicit zealot-v30-12 reference import profile')
        model = out/'policy.safetensors';copy_immutable(original,model)
        publish(out,model,source=dict(sha256=contract.sha256(original),profile='zealot-v30-12',
            original_training_build_verified=False),training_step=0,inference_only=True,quality_status='not_evaluated')
        atomic_json(out/'progress.json',dict(phase='imported; quality evaluation required',step=0,total=0))
        return
    if config['kind']!='locomotion_test':raise ValueError('Unsupported native Zealot job kind')
    manifest = contract.load_metadata(original)
    episodes = integer(config,'episodes',1,1,100)
    seed = integer(config,'seed',42,0,2**32-1)
    cases = config.get('evaluation_cases') or [dict(name='forward',command=[.3,0.,0.],seconds=10.)]
    if not isinstance(cases,list) or not 1<=len(cases)<=32 or len(cases)*episodes>1000:
        raise ValueError('Provide at most 32 cases and 1000 total episodes')
    results=[]
    for case in cases:
        for index in range(episodes):
            if (out/'cancel').exists():break
            report=interactive_probe(original,command=case['command'],seconds=case.get('seconds',10.),
                output=out/f'episode-{len(results):04d}',seed=seed+index)
            from zealot_scene import render_frame
            recorded=[];last=None
            with (out/f'episode-{len(results):04d}'/'states.jsonl').open(encoding='utf-8') as source:
                for frame_index,line in enumerate(source):
                    last=json.loads(line)
                    if frame_index%5==0:recorded.append(render_frame(last,manifest['reference']))
            if last is not None and (not recorded or last['sequence']!=recorded[-1]['sequence']):
                recorded.append(render_frame(last,manifest['reference']))
            atomic_json(out/f'rollout-{len(results):03d}.json',recorded)
            quality=report['quality']
            results.append(dict(case=case['name'],seed=seed+index,episode=index,
                quality=quality,success=quality['motion_tracking_pass'],survived=not report['terminal']))
            atomic_json(out/'progress.json',dict(phase='native Zealot evaluation',episodes=len(results),total=len(cases)*episodes))
    atomic_json(out/'evaluation.json',dict(contract=contract.CONTRACT,reference=manifest['reference'],
        checkpoint_sha256=manifest['checkpoint_sha256'],results=results,
        success_rate=float(np.mean([r['success'] for r in results])) if results else None,
        quality_summary=dict(motion_tracking_pass_rate=float(np.mean([r['success'] for r in results])) if results else None,
                             total_episodes=len(results),gait_certified=False),
        success_definition='Unchanged measured planar/yaw/tilt/duration/progress tracking gate; not gait certification',
        observation_mode='Original reference robot states; assembly cameras are not calibrated for this asset'))

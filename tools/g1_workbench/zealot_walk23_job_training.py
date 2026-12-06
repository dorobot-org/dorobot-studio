"""Queue configuration and process supervision for native walk23 training v3.

Native training owns optimizer/RNG serialization and archive validation.
"""
import json
import hashlib
import math
import os
from pathlib import Path
import queue
import shutil
import subprocess
import threading
import time

from artifact_staging import publish_staging_directory
from dataset import atomic_json
from native_profiles import validate_command
from native_ppo_profiles import STAND23,WALK23,STRAIGHT23,for_config,for_metadata

MODES=('fresh','warm_start','optimizer_resume_new_episodes')
SEED=231129
ENVS=256
ROLLOUT=24
PREFIX='DOROBOT_ZEALOT_TRAIN '


def capabilities(value):
    """Small metadata check; full state validation belongs to job submission."""
    sha256=for_metadata(value).core('contract').sha256
    result=dict(supports_warm_start=True,supports_resume=False,resume_modes=['warm_start'],
        resume_reason='Weights only; committed v3 optimizer/RNG state is absent. Use weight initialization.')
    if for_metadata(value).runner!=WALK23:
        result['resume_reason']='Weights only; same-recipe committed optimizer/RNG state is absent. Use weight initialization.'
        if value.get('inference_only'):result['resume_modes']=[]
    archive=value.get('training_archive')
    if not archive:return result
    try:
        path=Path(archive)/'manifest.json'
        if not path.is_file() or path.stat().st_size>65536:raise ValueError('Missing or oversized state manifest')
        if sha256(path)!=value.get('training_archive_manifest_sha256'):raise ValueError('State manifest SHA changed')
        manifest=json.loads(path.read_bytes())
        if (manifest.get('recipe')!=for_metadata(value).core('training').RECIPE
                or manifest.get('files',{}).get('policy.safetensors')!=value.get('checkpoint_sha256')
                or manifest.get('completed_updates')!=value.get('completed_iterations')
                or manifest.get('seed')!=value.get('seed')):
            raise ValueError('State manifest differs from the selected model')
        result.update(supports_resume=True,resume_modes=list(MODES[1:]),training_archive=str(Path(archive)),
            schedule_horizon=manifest['schedule_horizon'],
            resume_reason='Committed state present; fully verified on submission. Restored training starts new physical episodes.')
        if manifest['completed_updates']>=manifest['schedule_horizon']:
            result.update(supports_resume=False,resume_modes=['warm_start'],
                resume_reason='The committed state reached its absolute schedule horizon; use weight initialization for a new schedule.')
    except (OSError,ValueError,KeyError,TypeError) as error:result['resume_reason']='State unavailable: '+str(error)
    return result


def integer(config,name,default,low,high):
    value=config.get(name,default)
    if type(value) is not int or not low<=value<=high:
        raise ValueError(f'{name} must be an integer in {low}..{high}')
    return value


def parameters(config):
    contract=for_config(config).core('contract')
    training=for_config(config).core('training')
    validate_command(config.get('command'),for_config(config).runner)
    if isinstance(config.get('task'),dict):validate_command(config['task'].get('command'),for_config(config).runner)
    for name in ('steps','n_steps','n_epochs','batch_size','learning_rate','gamma','gae_lambda','clip_range','ent_coef','checkpoint_every'):
        if name in config:raise ValueError(f'{name} is not a walk23 v3 budget; use additional iterations and schedule_horizon')
    mode=config.get('resume_mode','fresh')
    if mode not in MODES:raise ValueError('Choose fresh, warm_start or optimizer_resume_new_episodes; full is not a supported mode')
    warm_lr=config.get('warm_start_lr')
    if mode=='warm_start':
        if warm_lr is None:warm_lr=training.DEFAULT_WARM_START_LR
        if type(warm_lr) not in (int,float) or not math.isfinite(warm_lr) or not 1e-5<=warm_lr<=1e-2:
            raise ValueError('warm_start_lr must be a finite number in 0.00001..0.01; bool is not accepted')
        warm_lr=float(warm_lr)
    elif warm_lr is not None:raise ValueError('warm_start_lr is configurable only for weight initialization')
    integer(config,'num_envs',ENVS,ENVS,ENVS)
    updates=integer(config,'iterations',500,1,500)
    if config.get('device','auto') not in ('auto','vulkan','metal','webgpu'):
        raise ValueError('Native walk23 training requires Auto (WebGPU)')
    completed=0;source=None;manifest=None;source_sha=None
    if mode=='optimizer_resume_new_episodes':
        if not config.get('source_archive'):raise ValueError('Optimizer continuation requires a committed v3 archive; old weights/.train support warm_start only')
        source=Path(config['source_archive']).resolve(strict=True)
        manifest=training.validate_archive(source)
        source_sha=contract.sha256(source/'manifest.json')
        seed=integer(config,'seed',manifest['seed'],0,2**32-1)
        horizon=integer(config,'schedule_horizon',manifest['schedule_horizon'],1,500)
        if seed!=manifest['seed'] or horizon!=manifest['schedule_horizon']:
            raise ValueError('Optimizer continuation inherits the archive seed and absolute schedule_horizon; neither can be reset')
        completed=manifest['completed_updates']
        if config.get('checkpoint'):
            checkpoint=Path(config['checkpoint']).resolve(strict=True)
            contract.load_metadata(checkpoint)
            if contract.sha256(checkpoint)!=manifest['files']['policy.safetensors']:
                raise ValueError('Selected model differs from the committed continuation archive')
    else:
        seed=integer(config,'seed',SEED,0,2**32-1)
        horizon=integer(config,'schedule_horizon',500,1,500)
        if config.get('source_archive'):raise ValueError('Only optimizer_resume_new_episodes consumes a state archive')
        if mode=='fresh':
            if config.get('checkpoint'):raise ValueError('Fresh training cannot consume a checkpoint; choose warm_start')
        else:
            if not config.get('checkpoint'):raise ValueError('Warm start requires an explicit valid v2 weights checkpoint')
            source=Path(config['checkpoint']).resolve(strict=True)
            contract.load_metadata(source)
            source_sha=contract.sha256(source)
    if completed+updates>horizon:
        raise ValueError('Completed updates plus additional iterations must not exceed the absolute schedule_horizon (maximum 500)')
    value=dict(recipe=training.RECIPE,initialization=mode,iterations=updates,num_envs=ENVS,rollout_steps=ROLLOUT,
        environment_steps=updates*ENVS*ROLLOUT,budget_unit='ppo_iterations',seed=seed,
        completed_updates_before=completed,completed_updates_after=completed+updates,
        schedule_horizon=horizon,source=str(source) if source else None,
        source_sha256=source_sha,optimizer_step_before=manifest['optimizer_step'] if manifest else 0,
        source_archive=manifest,archive_every_iterations=100,new_episodes_on_restore=mode=='optimizer_resume_new_episodes')
    if mode=='warm_start':value['warm_start_lr']=warm_lr
    if for_config(config).runner!=WALK23:value['profile']=for_config(config).runner
    return value


def freeze(config):
    training=for_config(config).core('training')
    p=parameters(config);identity=training.identities()
    if config.get('training_identity',identity)!=identity:raise ValueError('Queued walk23 training recipe or task identity changed')
    value=dict(config,seed=p['seed'],schedule_horizon=p['schedule_horizon'],training_identity=identity,
        resume_mode=p['initialization'])
    if p['initialization']=='warm_start':value['warm_start_lr']=p['warm_start_lr']
    if p['initialization']=='optimizer_resume_new_episodes':
        sha256=for_config(config).core('contract').sha256
        digest=sha256(Path(p['source'])/'manifest.json')
        if value.get('source_archive_manifest_sha256',digest)!=digest:
            raise ValueError('Queued continuation archive manifest changed')
        value['source_archive_manifest_sha256']=digest
    frozen=dict(parameters={k:v for k,v in p.items() if k!='source_archive'},identity=identity,
        device=config.get('device','auto'))
    digest=hashlib.sha256(json.dumps(frozen,sort_keys=True,separators=(',',':'),allow_nan=False).encode()).hexdigest()
    if config.get('training_configuration_sha256',digest)!=digest:
        raise ValueError('Queued walk23 training configuration changed after it was frozen')
    value['training_configuration_sha256']=digest
    return value


def _model_metadata(path,archive,p,role):
    contract=for_config(p).core('contract')
    training=for_config(p).core('training')
    manifest=training.validate_archive(archive)
    _archive_matches(manifest,p)
    if contract.sha256(path)!=manifest['files']['policy.safetensors']:
        raise ValueError('Inference copy differs from its committed native archive')
    remaining=manifest['completed_updates']<manifest['schedule_horizon']
    return contract.metadata(path,training_step=manifest['completed_updates']*ENVS*ROLLOUT,
        completed_iterations=manifest['completed_updates'],optimizer_step=manifest['optimizer_step'],
        seed=manifest['seed'],training_parameters={k:v for k,v in p.items() if k!='source_archive'},
        checkpoint_role=role,training_archive=str(Path(archive).resolve()),
        training_archive_manifest_sha256=contract.sha256(Path(archive)/'manifest.json'),
        training_recipe=training.RECIPE,schedule_horizon=manifest['schedule_horizon'],
        resume_modes=['warm_start','optimizer_resume_new_episodes'] if remaining else ['warm_start'],supports_resume=remaining,
        source=dict(kind=for_config(p).source_kind,profile=for_config(p).runner,sha256=p['source_sha256'],
            path=p['source'],resume=p['initialization'],seed=p['seed']),
        resume_semantics='Restore optimizer, normalizers and learner RNG; start new physical episodes',
        new_episodes_on_restore=True,quality_status='not_evaluated',inference_only=False)


def _archive_matches(manifest,p):
    if (manifest['seed']!=p['seed'] or manifest['schedule_horizon']!=p['schedule_horizon']
            or manifest['run_mode']!=p['initialization'] or manifest['recipe']!=p['recipe']
            or manifest['source_sha256']!=p['source_sha256']):
        raise ValueError('Committed training archive differs from this job seed, schedule, mode or frozen source')
    if p['initialization']=='warm_start' and manifest.get('warm_start_lr')!=p['warm_start_lr']:
        raise ValueError('Committed warm-start learning rate differs from the frozen job')


def publish_archives(out,p):
    training=for_config(p).core('training')
    contract=for_config(p).core('contract')
    results=[]
    for archive in sorted((out/'archives').glob('update-*')):
        if not archive.is_dir():continue
        manifest=training.validate_archive(archive)
        _archive_matches(manifest,p)
        completed=manifest['completed_updates']
        if not p['completed_updates_before']<completed<=p['completed_updates_after']:
            raise ValueError('Native archive update lies outside this job budget')
        destination=out/'checkpoints'/f'update-{completed:06d}'
        destination.parent.mkdir(parents=True,exist_ok=True)
        if destination.exists():raise ValueError('Inference archive copy already exists')
        with publish_staging_directory(destination.parent,prefix='.walk23-state-copy-') as stage:
            model=stage/'policy.safetensors';shutil.copyfile(archive/'policy.safetensors',model)
            value=_model_metadata(model,archive,p,'final_archive' if completed==p['completed_updates_after'] else 'intermediate')
            atomic_json(model.with_suffix('.json'),value);stage.rename(destination)
        results.append(dict(completed_updates=completed,archive=str(archive.resolve()),
            manifest_sha256=contract.sha256(archive/'manifest.json'),relative_directory=destination.relative_to(out).as_posix()))
    return results


def train(config,out):
    selected=for_config(config)
    training=selected.core('training')
    contract=selected.core('contract')
    config=freeze(config);p=parameters(config)
    if not training.current():
        selector={STAND23:'stand',WALK23:'walk',STRAIGHT23:'straight'}[selected.runner]
        raise RuntimeError(f'{selected.runner} training is missing or stale; run mise run robotics:native --rl {selector}')
    if (out/'cancel').exists():raise InterruptedError('Cancelled before native walk23 training')
    model=out/'policy.safetensors'
    if model.exists() or (out/'archives').exists():raise ValueError('Training requires a unique empty model output destination')
    env=training.environment(p['seed'],p['initialization'],p['source'],p['iterations'],p['schedule_horizon'],
        warm_start_lr=p.get('warm_start_lr'))
    env.update(DOROBOT_TRAIN_PARENT_PIPE='1',DOROBOT_TRAIN_PROGRESS='1',DOROBOT_TRAIN_CANCEL_FILE=str(out/'cancel'))
    atomic_json(out/'execution.json',dict(profile=for_config(config).runner,training_identity=config['training_identity'],
        training_parameters={k:v for k,v in p.items() if k!='source_archive'},quality_status='not_evaluated',
        continuation_semantics='Optimizer restore starts new physical episodes; no uninterrupted environment trajectory replay'))
    atomic_json(out/'progress.json',dict(phase='preparing native walk23',step=0,total=p['iterations'],unit='ppo_iterations',
        environment_steps=0,total_environment_steps=p['environment_steps'],num_envs=ENVS,rollout_steps=ROLLOUT,
        absolute_iteration=p['completed_updates_before'],schedule_horizon=p['schedule_horizon']))
    events=queue.Queue(128);started=time.monotonic();latest=None
    options={'creationflags':subprocess.CREATE_NO_WINDOW} if os.name=='nt' else {}
    with (out/'native.stderr.log').open('wb') as stderr,(out/'native.stdout.log').open('wb') as log:
        process=subprocess.Popen([str(training.executable()),str(p['iterations']),str(ENVS),str(model)],
            cwd=out,env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=stderr,**options)
        def read():
            try:
                while True:
                    line=process.stdout.readline(65537)
                    if not line:break
                    if len(line)>65536 or not line.endswith(b'\n'):raise RuntimeError('Native training exceeded its log framing limit')
                    log.write(line);log.flush()
                    if line.startswith(PREFIX.encode()):events.put(json.loads(line[len(PREFIX):]))
            except BaseException as error:events.put(error)
            finally:events.put(None)
        reader=threading.Thread(target=read,name='walk23-v3-training-log',daemon=True);reader.start()
        try:
            while True:
                try:event=events.get(timeout=.2)
                except queue.Empty:
                    if process.poll() is not None and not reader.is_alive():break
                    continue
                if event is None:break
                if isinstance(event,BaseException):raise event
                expected=(latest['iteration']+1 if latest else 1)
                absolute=p['completed_updates_before']+expected
                if (type(event.get('iteration')) is not int or event['iteration']!=expected or expected>p['iterations']
                        or event.get('total')!=p['iterations'] or event.get('num_envs')!=ENVS
                        or event.get('environment_steps')!=expected*ENVS*ROLLOUT
                        or event.get('absolute_iteration')!=absolute or event.get('absolute_environment_steps')!=absolute*ENVS*ROLLOUT
                        or event.get('schedule_horizon')!=p['schedule_horizon'] or event.get('seed')!=p['seed']
                        or event.get('run_mode')!=p['initialization'] or event.get('recipe')!=training.RECIPE
                        or type(event.get('optimizer_step')) is not int
                        or event['optimizer_step']<=(latest['optimizer_step'] if latest else p['optimizer_step_before'])
                        or not math.isfinite(event.get('mean_reward',float('nan')))):
                    raise RuntimeError('Native walk23 v3 returned invalid or stale measured progress')
                latest=event
                atomic_json(out/'progress.json',dict(event,phase='native walk23 training',step=expected,total=p['iterations'],
                    unit='ppo_iterations',total_environment_steps=p['environment_steps'],elapsed=time.monotonic()-started))
            code=process.wait(timeout=10)
            if code and not (out/'cancel').exists():
                stderr.flush()
                with (out/'native.stderr.log').open('rb') as stream:
                    stream.seek(max(0,stream.seek(0,2)-2048));detail=stream.read().decode('utf-8',errors='replace').strip()
                raise RuntimeError(f'Native walk23 trainer exited {code}: '+(detail or 'inspect native.stderr.log'))
        finally:
            process.stdin.close()
            if process.poll() is None:
                try:process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.terminate()
                    try:process.wait(timeout=3)
                    except subprocess.TimeoutExpired:process.kill();process.wait(timeout=3)
            reader.join(timeout=3);process.stdout.close()
    archives=publish_archives(out,p)
    if (out/'cancel').exists():raise InterruptedError('Training cancelled; committed state archives remain available, no final model declaration')
    if not latest or latest['iteration']!=p['iterations']:raise RuntimeError('Trainer stopped before the requested additional-update budget')
    final=out/'archives'/f"update-{p['completed_updates_after']:06d}"
    value=_model_metadata(model,final,p,'final')
    commit=training.validate_archive(final)
    if commit['optimizer_step']!=latest['optimizer_step']:raise ValueError('Final committed optimizer counter differs from measured progress')
    atomic_json(model.with_suffix('.json'),value)
    atomic_json(out/'checkpoint.json',dict(directory=str(out),relative_directory='.',artifact=model.name,training_step=value['training_step'],final=True))
    atomic_json(out/'training-summary.json',dict(training_parameters={k:v for k,v in p.items() if k!='source_archive'},
        completed_iterations=p['completed_updates_after'],job_completed_iterations=p['iterations'],optimizer_step=latest['optimizer_step'],
        intermediate_checkpoints=archives,final_archive=str(final),checkpoint_sha256=value['checkpoint_sha256'],quality_status='not_evaluated'))
    atomic_json(out/'progress.json',dict(latest,phase='completed',step=p['iterations'],total=p['iterations'],unit='ppo_iterations',
        total_environment_steps=p['environment_steps'],elapsed=time.monotonic()-started))

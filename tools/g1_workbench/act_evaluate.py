"""Finite experimental ACT scoring with existing transport and unchanged gates.

The physics owner imports no Torch. PolicySession spawns an ACT-only worker;
the worker never constructs native physics, rendering, or metadata inventory.
"""
import argparse
import copy
from functools import partial
import hashlib
import math
from pathlib import Path
import sys
import time
import traceback

import numpy as np

from act_baseline import (SCHEMA, RELEASE_SHA, DATASET_SHA, CAMERAS, WORK,
                          read_json, write_json, load_checkpoint, torch_setup,
                          DIAGNOSTIC_EPISODE,require_diagnostic_request)


def validate_policy_config(config, recipe):
    if (config['type'] != 'act' or recipe['chunk_size'] != 10 or recipe['n_action_steps'] != 2
            or config['chunk_size'] != recipe['chunk_size']
            or config['n_action_steps'] != recipe['n_action_steps']
            or config['temporal_ensemble_coeff'] is not None
            or set(config['input_features']) != {'observation.state',*[f'observation.images.camera{i}' for i in (1,2,3)]}
            or config['input_features']['observation.state']['shape'] != [12]
            or any(config['input_features'][f'observation.images.camera{i}']['shape'] != [3,480,640] for i in (1,2,3))
            or config['output_features']['action']['shape'] != [12]):
        raise ValueError('ACT saved policy recipe/dimensions differ')


def execution_override_spec(manifest, n_action_steps=None, *, diagnostic_episode=None):
    if n_action_steps is None:return None
    require_diagnostic_request(manifest,diagnostic_episode)
    if manifest.get('diagnostic_only') is not True:
        raise ValueError('Execution override is only an explicit single-episode diagnostic driver comparison')
    recipe=manifest['training_recipe'];chunk=recipe['chunk_size']
    if recipe['n_action_steps'] != 2 or chunk != 10:
        raise ValueError('Validate the unchanged source10/2 contract before deriving an execution override')
    if type(n_action_steps) is not int or not 1 <= n_action_steps <= chunk:
        raise ValueError('Execution override must be an integer in1..source chunk_size')
    return dict(schema='dorobot.act-derived-inference-override.v1',diagnostic_only=True,
                source_chunk_size=chunk,source_n_action_steps=2,n_action_steps=n_action_steps,
                model_weights_changed=False,source_checkpoint_config_changed=False,
                purpose='Single-episode deployment-driver comparison only; not a new training recipe')


def apply_execution_override(policy, manifest, n_action_steps=None, *, diagnostic_episode=None):
    spec=execution_override_spec(manifest,n_action_steps,diagnostic_episode=diagnostic_episode)
    if policy.config.chunk_size != 10 or policy.config.n_action_steps != 2 or policy.config.temporal_ensemble_coeff is not None:
        raise ValueError('Loaded policy must still match its validated source10/2 contract')
    if spec is not None:
        policy.config.n_action_steps=n_action_steps
        policy.reset()  # Rebuild the upstream deque with the actual derived capacity.
    capacity=policy._action_queue.maxlen
    if capacity != policy.config.n_action_steps or len(policy._action_queue):
        raise ValueError('ACT action queue did not reset to the effective execution horizon')
    execution=dict(chunk_size=policy.config.chunk_size,n_action_steps=policy.config.n_action_steps,
                   action_queue_capacity=capacity,source_recipe=dict(chunk_size=10,n_action_steps=2))
    if spec is not None:execution['inference_override']=spec
    return execution


def effective_evaluation_task(manifest, timeout_seconds=None, *, diagnostic_episode=None):
    """Derive a parent-only runtime budget; prediction retains the frozen task."""
    task=copy.deepcopy(manifest['task'])
    if timeout_seconds is None:return task,None
    require_diagnostic_request(manifest,diagnostic_episode)
    if manifest.get('diagnostic_only') is not True:
        raise ValueError('Evaluation budget override requires explicit single-episode diagnostic authorization')
    source=manifest['task']['workflow']['success']['timeout_seconds']
    if (source != 15. or type(timeout_seconds) not in (int,float) or not math.isfinite(timeout_seconds)
            or not source <= timeout_seconds <= 20.):
        raise ValueError('Diagnostic evaluation timeout must be finite and in the conservative15..20second range')
    task['workflow']['success']['timeout_seconds']=float(timeout_seconds)
    return task,dict(schema='dorobot.act-runtime-evaluation-budget-override.v1',diagnostic_only=True,
        source_timeout_seconds=source,effective_timeout_seconds=float(timeout_seconds),
        scope='Parent evaluator runtime budget only; frozen prediction task and model files unchanged',
        all_non_timeout_conditions_unchanged=True)


def validate_act_checkpoint(path, model_digest, expected_task=None):
    from robot_contracts import require_robot_match
    from physics_contract import require_physics_contract, physics_contract
    from scene_profiles import normalize_observation_contract
    from environment_catalog import normalize_environment_contract
    from task_workflows import task_semantics
    path = Path(path)
    manifest = read_json(path/'act-contract.json')
    if (manifest.get('schema') != SCHEMA or manifest.get('policy') != 'ACT'
            or manifest.get('language_conditioned') is not False
            or manifest.get('dataset_release_sha256') != RELEASE_SHA
            or manifest.get('dataset_sha256') != DATASET_SHA
            or manifest.get('model_sha256') != model_digest
            or manifest.get('action_label_source') != 'requested_target'
            or len(manifest.get('action_names',[])) != 12
            or manifest.get('cameras') != list(CAMERAS) or manifest.get('fps') != 10):
        raise ValueError('ACT checkpoint identity/data/action/camera contract mismatch')
    robot = require_robot_match(manifest,manifest['task'])
    if robot['action_names'] != manifest['action_names']:
        raise ValueError('ACT action ordering differs from the frozen robot')
    require_physics_contract(manifest['physics_contract'],physics_contract())
    for item in (manifest['task'],expected_task):
        if item is None:continue
        require_robot_match(manifest,item)
        if (item['id'] != manifest['task']['id'] or item['instruction'] != manifest['task']['instruction']
                or task_semantics(item) != task_semantics(manifest['task'])
                or normalize_observation_contract(item['observation_profile']) != normalize_observation_contract(manifest['observation_profile'])
                or normalize_environment_contract(item['environment_contract']) != normalize_environment_contract(manifest['environment_contract'])):
            raise ValueError('ACT task/camera/environment/success conditions differ')
        require_physics_contract(item['physics_contract'],manifest['physics_contract'])
    validate_policy_config(read_json(path/'config.json'),manifest['training_recipe'])
    return manifest


def act_worker(pipe, checkpoint, model_digest, device, expected_task=None, *, diagnostic_episode=None, execution_override=None):
    try:
        pipe.send(dict(kind='progress',phase='validating fixed-task ACT checkpoint'))
        manifest = validate_act_checkpoint(checkpoint,model_digest,expected_task)
        torch = torch_setup(threads=4)
        pipe.send(dict(kind='progress',phase='loading ACT visual/state model'))
        policy,pre,post,_ = load_checkpoint(checkpoint,device,diagnostic_episode=diagnostic_episode)
        effective=apply_execution_override(policy,manifest,execution_override,diagnostic_episode=diagnostic_episode)
        from policy_session import validate_live_input
        execution = dict(policy='ACT',language_conditioned=False,device=device,precision='float32',
                         native_scene_loaded=any(k in sys.modules for k in ('simulation','native_simulation')),
                         control_source='act-policy-derived-execution' if execution_override is not None else 'act-policy',**effective)
        if execution['native_scene_loaded']:
            raise RuntimeError('ACT worker unexpectedly imported a native scene module')
        if manifest.get('diagnostic_only'):
            execution.update(diagnostic_only=True,sampling_scope=manifest['sampling_scope'])
        pipe.send(dict(kind='ready',policy_kind='vla',execution=execution,task=manifest['task'],action_dimension=12))
        while True:
            message = pipe.recv()
            if message is None:break
            if message['kind'] == 'reset':
                policy.reset();pipe.send(dict(kind='reset',generation=message['generation']));continue
            value = message['value']
            validate_live_input(value,manifest,'vla')
            if value['instruction'] != manifest['task']['instruction']:
                raise ValueError('ACT fixed task instruction metadata differs')
            state = np.asarray(value['state'],dtype=np.float32)
            if state.shape != (12,) or not np.isfinite(state).all() or len(value['images']) != 3:
                raise ValueError('Invalid ACT state/camera count')
            batch = {'observation.state':torch.tensor(state)}
            for index,image in enumerate(value['images']):
                if image.dtype != np.uint8 or image.shape != (480,640,3):
                    raise ValueError('ACT camera RGB shape/dtype differs')
                batch[f'observation.images.camera{index+1}'] = torch.from_numpy(image).permute(2,0,1).float()/255.
            with torch.inference_mode():
                action = post(policy.select_action(pre(batch))).detach().cpu().numpy().reshape(-1)
            if action.shape != (12,) or not np.isfinite(action).all():
                raise ValueError('ACT returned invalid action vector')
            pipe.send(dict(kind='action',action=action.tolist(),sequence=value['sequence'],generation=message['generation']))
    except (EOFError,BrokenPipeError):pass
    except Exception as error:
        traceback.print_exc()
        try:pipe.send(dict(kind='error',error=str(error)))
        except (EOFError,BrokenPipeError,OSError):pass
    finally:pipe.close()


def single_episode_worker(pipe, checkpoint, model_digest, device, expected_task=None):
    return act_worker(pipe,checkpoint,model_digest,device,expected_task,diagnostic_episode=DIAGNOSTIC_EPISODE)


def wait_session(session, *, loading=False):
    while True:
        action = session.poll()
        if session.status == 'failed':raise RuntimeError(session.error)
        if loading and session.status == 'ready':return None
        if not loading and action is not None:return action
        time.sleep(.001 if not loading else .01)


def evaluate(checkpoint, output, *, episodes=5, device='cpu', seed=42, diagnostic_episode=None, execution_override=None,
             evaluation_timeout_override=None):
    if 'torch' in sys.modules:
        raise RuntimeError('Native evaluation owner must not import Torch')
    from policy_session import PolicySession
    from robot_contracts import model_for_profile, require_robot_match
    from environment_catalog import load_environment
    from simulation import Simulation
    from grasp_task import setup_episode, GraspEvaluator, PICK_PLACE_EVALUATION_PROTOCOL
    from policy_actions import project_policy_action
    from PIL import Image
    if not 1 <= episodes <= 5:
        raise ValueError('ACT experiment scores one through five fixed anchors')
    checkpoint = Path(checkpoint).resolve();output = Path(output).resolve()
    if not checkpoint.is_relative_to(WORK) or not output.is_relative_to(WORK):
        raise ValueError('ACT evaluation must remain inside the isolated workspace')
    if output.exists() and any(output.iterdir()):
        raise ValueError('Evaluation output must be empty')
    output.mkdir(parents=True,exist_ok=True)
    manifest = read_json(checkpoint/'act-contract.json')
    require_diagnostic_request(manifest,diagnostic_episode)
    if diagnostic_episode is not None and (not manifest.get('diagnostic_only') or episodes != 1 or seed != 42):
        raise ValueError('Single-episode diagnostic evaluation is one anchor0/seed42 trial only')
    manifest = validate_act_checkpoint(checkpoint,manifest['model_sha256'],manifest['task'])
    override=execution_override_spec(manifest,execution_override,diagnostic_episode=diagnostic_episode)
    control_source='act-policy-derived-execution' if override is not None else 'act-policy'
    task = manifest['task']
    evaluation_task,budget_override=effective_evaluation_task(manifest,evaluation_timeout_override,diagnostic_episode=diagnostic_episode)
    condition = evaluation_task['workflow']['success']
    if condition['kind'] != 'pick-place':raise ValueError('ACT baseline is only the frozen pick-place task')
    model = model_for_profile(manifest['robot_contract']['profile_id'])
    if model.digest != manifest['model_sha256']:raise ValueError('Native model asset digest changed')
    checkpoint_hashes = {}
    for name in ('model.safetensors','config.json','dataset-stats.json','act-contract.json'):
        with (checkpoint/name).open('rb') as stream:
            checkpoint_hashes[name] = hashlib.file_digest(stream,'sha256').hexdigest()
    (output/'evaluator-source.py').write_bytes(Path(__file__).read_bytes())
    write_json(output/'config.json',dict(schema=SCHEMA,checkpoint=str(checkpoint),episodes=episodes,device=device,seed=seed,
        source_sha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),physics_owner_imports_torch=False,
        checkpoint_sha256=checkpoint_hashes,
        act_contract_sha256=hashlib.sha256((checkpoint/'act-contract.json').read_bytes()).hexdigest(),
        protocol=PICK_PLACE_EVALUATION_PROTOCOL,control_period_seconds=.1,geometry_tick_seconds=.02,
        control_source=control_source,language_conditioned=False,teacher_fallback=False,
        source_recipe=dict(chunk_size=10,n_action_steps=2),inference_override=override,
        source_task=task,effective_condition=condition,evaluation_timeout_override=budget_override))
    if diagnostic_episode:
        config = read_json(output/'config.json')
        config.update(diagnostic_only=True,sampling_scope=manifest['sampling_scope'],formal_independent_score='Original ACT1000 remains0/5; this is one-episode overfit diagnosis')
        write_json(output/'config.json',config)
    results = [];session = None;sim = None
    try:
        # The existing bounded transport starts a child process, not a service.
        worker_target=(partial(act_worker,diagnostic_episode=diagnostic_episode,execution_override=execution_override)
                       if override is not None else single_episode_worker if diagnostic_episode else act_worker)
        session = PolicySession(checkpoint,model.digest,device,expected_task=task,_worker_target=worker_target)
        wait_session(session,loading=True)
        if override is not None and (session.execution.get('n_action_steps') != execution_override
                                     or session.execution.get('action_queue_capacity') != execution_override):
            raise ValueError('ACT worker reported an execution horizon different from the explicit override')
        if session.task['workflow']['success'] != task['workflow']['success']:
            raise ValueError('Prediction worker must retain the unchanged source task identity')
        sim = Simulation(observation_profile=manifest['observation_profile']['id'],
                         environment=load_environment(manifest['environment_contract']['id']),robot_model=model)
        for index in range(episodes):
            session.suspend()
            context = setup_episode(sim,task,seed=(seed+index)%2**32,index=index)
            evaluator = GraspEvaluator(evaluation_task,context)
            assessment = evaluator.update(sim,valid_action=True)
            trajectory = [];rejected = 0;latencies = [];projected_count = 0
            started = time.monotonic();timeout = condition['timeout_seconds']
            action_error = None
            for step in range(math.ceil(timeout/.1)):
                if assessment['done']:break
                if 'torch' in sys.modules:raise RuntimeError('Torch entered the native owner process')
                state = sim.state();require_robot_match(state,manifest)
                value = dict(sequence=sim.sequence,state=sim.observation().tolist(),
                    images=[sim.render(name) for name in CAMERAS],instruction=task['instruction'],
                    **{key:state.get(key) for key in ('physics_contract','observation_profile','environment_contract',
                                                      'robot_contract','sensor_sampling_contract')})
                tick = time.monotonic()
                if not session.submit(value):raise RuntimeError('ACT transport refused idle inference request')
                action = np.asarray(wait_session(session),dtype=np.float32)
                latencies.append((time.monotonic()-tick)*1000)
                action_error = None;projection = None
                try:
                    projected = project_policy_action(action,robot_model=sim.robot_model)
                    projection = projected['projection'];sim.apply_action(np.asarray(projected['action']))
                    projected_count += int(projection['clipped'])
                except ValueError as error:
                    rejected += 1;action_error = str(error)
                remaining = min(.1,max(0.,timeout-step*.1))
                while remaining > 1e-8:
                    dt = min(.02,remaining);sim.step(dt);remaining -= dt
                    assessment = evaluator.update(sim,valid_action=action_error is None)
                    if assessment['done']:break
                trajectory.append(dict(**sim.state(),policy_action=action.tolist(),valid_policy_action=action_error is None,
                                       action_error=action_error,action_projection=projection,
                                       controller_source=control_source))
                if step % 10 == 0:
                    write_json(output/'progress.json',dict(phase='evaluation',episode=index,total=episodes,step=step+1))
                if assessment['done']:break
            assessment = evaluator.update(sim,valid_action=action_error is None,force_score=True)
            result = dict(episode=index,seed=(seed+index)%2**32,success=bool(assessment['success']) if assessment['done'] else False,
                steps=len(trajectory),valid_actions=len(trajectory)-rejected,rejected_actions=rejected,projected_actions=projected_count,
                grasp=assessment,episode_context=context,evaluation_protocol=PICK_PLACE_EVALUATION_PROTOCOL,
                control_source=control_source,language_conditioned=False,sim_seconds=float(sim.time),
                wall_seconds=time.monotonic()-started,inference_ms_mean=float(np.mean(latencies)) if latencies else None)
            if diagnostic_episode:result.update(diagnostic_only=True,sampling_scope=manifest['sampling_scope'],
                                                 source_recipe=dict(chunk_size=10,n_action_steps=2),inference_override=override,
                                                 source_condition=task['workflow']['success'],effective_condition=condition,
                                                 evaluation_timeout_override=budget_override)
            results.append(result)
            write_json(output/f'rollout-{index:03d}.json',trajectory)
            Image.fromarray(sim.render()).save(output/f'rollout-{index:03d}.png')
            write_json(output/f'result-{index:03d}.json',result)
            print(f'ACT anchor {index}: success={result["success"]}, steps={len(trajectory)}',flush=True)
    finally:
        if session:session.close()
        if sim:sim.close()
    report = dict(schema=SCHEMA,policy='ACT',language_conditioned=False,control_source=control_source,
        training_step=manifest['training_step'],dataset_release_sha256=RELEASE_SHA,dataset_sha256=DATASET_SHA,
        results=results,successes=sum(row['success'] for row in results),episodes=len(results),
        protocol=PICK_PLACE_EVALUATION_PROTOCOL,unchanged_success_condition=condition,
        physics_owner_imports_torch='torch' in sys.modules,execution=session.execution,checkpoint_sha256=checkpoint_hashes)
    if diagnostic_episode:report.update(diagnostic_only=True,sampling_scope=manifest['sampling_scope'],formal_independent_score='Original ACT1000 remains0/5',
                                        source_recipe=dict(chunk_size=10,n_action_steps=2),inference_override=override)
    if budget_override is not None:
        report.pop('unchanged_success_condition')
        report.update(source_task=task,source_condition=task['workflow']['success'],effective_condition=condition,
                      evaluation_timeout_override=budget_override,prediction_worker_source_condition=session.task['workflow']['success'])
    write_json(output/'evaluation.json',report)
    write_json(output/'progress.json',dict(phase='completed',episodes=len(results),successes=report['successes']))
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('checkpoint',type=Path)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--episodes',type=int,default=5)
    parser.add_argument('--device',choices=('cpu','cuda'),default='cpu')
    args = parser.parse_args()
    result = evaluate(args.checkpoint,args.output,episodes=args.episodes,device=args.device)
    print(f'ACT: {result["successes"]}/{result["episodes"]}; full evidence: {args.output}')


if __name__ == '__main__':
    main()

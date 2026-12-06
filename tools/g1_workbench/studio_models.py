"""Studio model-provider registry; learning runs outside the physics owner.

ACT is visual/state conditioned. Instructions identify the frozen task and are
never advertised as ACT inputs. Legacy experiments retain their original bytes
and diagnostic scope; the provider does not promote them to general policies.
"""
import copy
import hashlib
import json
from pathlib import Path
import traceback

SCHEMA = 'dorobot.studio-act.v1'
LEGACY_SCHEMA = 'dorobot.g1-act-baseline.v1'
POLICY_SCHEMA = 'dorobot.studio-policy.v1'
VISUAL_POLICY_PROVIDERS = ('act', 'diffusion', 'vqbet', 'hil_serl')


def clocked_session_type():
    from policy_session import PolicySession
    class ClockedPolicySession(PolicySession):
        """At most one inference request at each physical control tick."""
        def submit(self,value):
            stamp=(self._generation,value['sequence'])
            if getattr(self,'_studio_submitted',None)==stamp:return False
            accepted=super().submit(value)
            if accepted:self._studio_submitted=stamp
            return accepted
    return ClockedPolicySession


def read(path):
    return json.loads(Path(path).read_text(encoding='utf-8'))


def contract(path):
    path = Path(path)
    if (path/'act-contract.json').is_file():
        manifest = read(path/'act-contract.json')
    elif (path/'policy-contract.json').is_file():
        manifest = read(path/'policy-contract.json')
    else:
        raise FileNotFoundError(f'Missing act-contract.json or policy-contract.json in {path}')
    config = read(path/'config.json')
    cfg_type = str(config.get('type', '')).lower()
    if manifest.get('schema') in (SCHEMA, LEGACY_SCHEMA):
        if cfg_type != 'act':
            raise ValueError('Unsupported ACT provider manifest')
    elif manifest.get('schema') == POLICY_SCHEMA:
        if cfg_type not in ('act', 'diffusion', 'vqbet', 'gaussian_actor'):
            raise ValueError(f'Unsupported multi-policy provider type: {cfg_type!r}')
    else:
        raise ValueError('Unsupported ACT/policy provider manifest')
    if manifest.get('language_conditioned') is not False:
        raise ValueError('Visual/state policy must declare language_conditioned=false')
    actions = manifest.get('action_names')
    robot = manifest.get('robot_contract', {})
    if not actions or actions != robot.get('action_names') or len(set(actions)) != len(actions):
        raise ValueError('Policy output schema differs from its frozen robot action order')
    state = config['input_features']['observation.state']['shape']
    output = config['output_features']['action']['shape']
    if len(state) != 1 or state[0] < 1 or output != [len(actions)]:
        raise ValueError('Policy input/output dimensions are invalid')
    cameras = manifest.get('cameras', [])
    mapping = manifest.get('input_cameras') or {name:f'observation.images.camera{i+1}' for i,name in enumerate(cameras)}
    if set(mapping) != set(cameras) or len(set(mapping.values())) != len(cameras):
        raise ValueError('Policy camera input mapping is invalid')
    for feature in mapping.values():
        shape = config['input_features'][feature]['shape']
        if len(shape) != 3 or shape[0] != 3 or min(shape) < 1:
            raise ValueError('Policy camera feature requires CHW RGB')
    if cfg_type == 'act':
        if config['n_action_steps'] > config['chunk_size'] or config['n_action_steps'] < 1:
            raise ValueError('ACT execution horizon exceeds its saved action chunk')
    elif cfg_type == 'diffusion':
        if config['n_action_steps'] > config['horizon'] or config['n_action_steps'] < 1:
            raise ValueError('Diffusion execution horizon exceeds its saved horizon')
    return manifest, config, mapping


def diagnostic_request(manifest, parameters):
    scope = manifest.get('sampling_scope', {})
    if scope.get('kind') == 'single-training-episode-overfit' and manifest.get('diagnostic_only') is not True:
        raise ValueError('Single-episode provenance must retain diagnostic_only')
    if manifest.get('diagnostic_only'):
        if parameters.get('fixed_example_mode') is not True:
            raise ValueError('This imported model requires explicit fixed_example_mode; generalization is unverified')
        if scope.get('episode_ids') != [parameters.get('diagnostic_episode')]:
            raise ValueError('Explicit diagnostic episode differs from retained model provenance')
    return copy.deepcopy(scope)


def validate(path, model_digest, expected_task, parameters):
    from robot_contracts import require_robot_match
    from physics_contract import require_physics_contract, physics_contract
    from scene_profiles import normalize_observation_contract
    from environment_catalog import normalize_environment_contract
    manifest, config, cameras = contract(path)
    diagnostic_request(manifest, parameters)
    if manifest['model_sha256'] != model_digest:
        raise ValueError('ACT morphology hash differs from the loaded scene')
    require_robot_match(manifest, expected_task)
    require_physics_contract(manifest['physics_contract'], physics_contract())
    for field, normalize in (('observation_profile',normalize_observation_contract),
                             ('environment_contract',normalize_environment_contract)):
        if normalize(manifest[field]) != normalize(expected_task[field]):
            raise ValueError('ACT '+field+' differs from selected runtime task')
    # ACT does not condition on language. Match actual targets and controller
    # semantics rather than letting a copied manifest self-validate by text.
    from studio_task_contract import require_same_physical_task
    require_same_physical_task(manifest['task'],expected_task)
    return manifest, config, cameras


def act_worker(pipe, checkpoint, model_digest, device, expected_task=None, *, parameters=None):
    """Spawn target for the existing bounded PolicySession transport (ACT / Diffusion / VQ-BET / HIL-SERL)."""
    parameters = parameters or {}
    try:
        pipe.send(dict(kind='progress', phase='validating policy provider contracts'))
        manifest, config, cameras = validate(checkpoint,model_digest,expected_task,parameters)
        import numpy as np
        import torch
        torch.set_num_threads(int(parameters.get('threads',4)))
        cfg_type = str(config.get('type', 'act')).lower()
        from policy_session import validate_live_input
        if cfg_type != 'act':
            from studio_multi_policy import MultiPolicyRunner
            runner = MultiPolicyRunner(Path(checkpoint), device, n_action_steps=parameters.get('n_action_steps'))
            runner.reset()
            all_scene_cams = list(manifest.get('robot_contract', {}).get('camera_channels') or ['head', 'left_wrist', 'right_wrist'])
            execution = dict(
                provider=f'lerobot-{runner.provider}',
                language_conditioned=False,
                device=device,
                source_n_action_steps=runner.source_n_action_steps,
                n_action_steps=runner.n_action_steps,
                chunk_size=runner.chunk_size,
                action_queue_capacity=runner.n_action_steps,
                input_state_dimension=config['input_features']['observation.state']['shape'][0],
                action_dimension=len(manifest['action_names']),
                diagnostic_only=manifest.get('diagnostic_only', False),
                sampling_scope=manifest.get('sampling_scope'),
                teacher_fallback=False,
            )
            pipe.send(dict(kind='ready', policy_kind='vla', execution=execution, task=manifest['task'],
                           action_dimension=len(manifest['action_names'])))
            while True:
                message = pipe.recv()
                if message is None:
                    break
                if message['kind'] == 'reset':
                    runner.reset()
                    pipe.send(dict(kind='reset', generation=message['generation']))
                    continue
                value = message['value']
                validate_live_input(value, manifest, 'vla')
                state = np.asarray(value['state'], dtype=np.float32)
                if state.shape != tuple(config['input_features']['observation.state']['shape']) or not np.isfinite(state).all():
                    raise ValueError('Policy state input schema mismatch')
                images_by_cam = dict(zip(all_scene_cams, value['images']))
                action = runner.select_action(state, images_by_cam)
                if action.shape != (len(manifest['action_names']),) or not np.isfinite(action).all():
                    raise ValueError('Policy output schema mismatch')
                pipe.send(dict(kind='action', action=action.tolist(), sequence=value['sequence'], generation=message['generation']))
            return
        from lerobot.configs import PreTrainedConfig
        from lerobot.policies.act.configuration_act import ACTConfig
        from lerobot.policies.act.modeling_act import ACTPolicy
        from lerobot.policies.act.processor_act import make_act_pre_post_processors
        from safetensors.torch import load_model
        saved = PreTrainedConfig.from_pretrained(checkpoint)
        if not isinstance(saved, ACTConfig):raise ValueError('Expected official LeRobot ACT config')
        saved.device = device
        saved.pretrained_backbone_weights = None
        policy = ACTPolicy(saved)
        load_model(policy,str(Path(checkpoint)/'model.safetensors'),strict=True)
        policy.to(device).eval()
        override = parameters.get('n_action_steps')
        if override is not None:
            if type(override) is not int or not 1 <= override <= saved.chunk_size:
                raise ValueError('n_action_steps must fit saved chunk_size')
            saved.n_action_steps = override
        policy.reset()
        pre,post = make_act_pre_post_processors(saved,read(Path(checkpoint)/'dataset-stats.json'))
        execution = dict(provider='lerobot-act',language_conditioned=False,device=device,
            source_n_action_steps=config['n_action_steps'],n_action_steps=saved.n_action_steps,
            chunk_size=saved.chunk_size,action_queue_capacity=policy._action_queue.maxlen,
            input_state_dimension=config['input_features']['observation.state']['shape'][0],
            action_dimension=len(manifest['action_names']),diagnostic_only=manifest.get('diagnostic_only',False),
            sampling_scope=manifest.get('sampling_scope'),teacher_fallback=False)
        pipe.send(dict(kind='ready',policy_kind='vla',execution=execution,task=manifest['task'],
                       action_dimension=len(manifest['action_names'])))
        while True:
            message = pipe.recv()
            if message is None:break
            if message['kind'] == 'reset':
                policy.reset();pipe.send(dict(kind='reset',generation=message['generation']));continue
            value = message['value']
            validate_live_input(value,manifest,'vla')
            state = np.asarray(value['state'],dtype=np.float32)
            if state.shape != tuple(config['input_features']['observation.state']['shape']) or not np.isfinite(state).all():
                raise ValueError('ACT state input schema mismatch')
            batch = {'observation.state':torch.tensor(state)}
            if len(value['images']) != len(cameras):raise ValueError('ACT camera count mismatch')
            for (camera,feature),image in zip(cameras.items(),value['images'],strict=True):
                chw = config['input_features'][feature]['shape']
                if image.dtype != np.uint8 or list(image.shape) != [chw[1],chw[2],chw[0]]:
                    raise ValueError('ACT camera input schema mismatch: '+camera)
                batch[feature] = torch.from_numpy(image).permute(2,0,1).float()/255.
            with torch.inference_mode():action=post(policy.select_action(pre(batch))).detach().cpu().numpy().reshape(-1)
            if action.shape != (len(manifest['action_names']),) or not np.isfinite(action).all():
                raise ValueError('ACT output schema mismatch')
            pipe.send(dict(kind='action',action=action.tolist(),sequence=value['sequence'],generation=message['generation']))
    except (EOFError,BrokenPipeError):pass
    except Exception as error:
        traceback.print_exc()
        try:pipe.send(dict(kind='error',error=str(error)))
        except (EOFError,BrokenPipeError,OSError):pass
    finally:pipe.close()


def identify(path):
    """Inspect supported providers without importing Torch or constructing scenes."""
    path=Path(path)
    if (path/'act-contract.json').is_file():
        manifest,_,_=contract(path)
        return 'act',manifest
    if (path/'policy-contract.json').is_file():
        manifest,_,_=contract(path)
        provider = str(manifest.get('provider') or manifest.get('policy') or 'diffusion').lower()
        return provider,manifest
    if (path/'g1-contract.json').is_file():return 'smolvla',read(path/'g1-contract.json')
    for candidate in (path.with_suffix('.json'),path/'model.json'):
        if candidate.is_file():return 'native',read(candidate)
    raise ValueError('No supported model contract found; import a portable model package')

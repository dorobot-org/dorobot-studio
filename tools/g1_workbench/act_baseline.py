"""Isolated fixed-task ACT experiment on the frozen G1 fifteen-episode bundle.

This adapter deliberately imports no scene/runtime/model builder. Preparation
checks original payload hashes; learning and inference run in a separate process.
ACT consumes RGB and robot state, and does not consume the task instruction.
"""
import argparse
import hashlib
import importlib.metadata
import json
import math
import os
from pathlib import Path, PurePosixPath
import random
import sys
import time
import uuid

import numpy as np

SCHEMA = 'dorobot.g1-act-baseline.v1'
RELEASE = 'g1-u1-v3-fifteen-20261130'
RELEASE_SHA = '342df42183e13fefe7159a2c606951c5e62c12e0dcc3b2c6a347c3c3399e8093'
DATASET_SHA = '0e0ec82b899c4f5d1339df74f3065490fda1a8e15686aab5e82e77536c685e6c'
CAMERAS = ('head', 'left_wrist', 'right_wrist')
PROJECT = Path(__file__).resolve().parents[2]
DEFAULT_BUNDLE = PROJECT / 'tmp/g1-block-delivery/fifteen-bundle-20261130/bundle'
WORK = PROJECT / 'tmp/act-baseline-20261130'
DIAGNOSTIC_EPISODE = '20261130-082055-6299ec6c'
DIAGNOSTIC_PARENT = WORK/'continuation-1000-r3/policy'
DIAGNOSTIC_UPDATE_BUDGET = 3000


def read_json(path):
    return json.loads(Path(path).read_text(encoding='utf-8'))


def _is_transient_sharing_conflict(error):
    return os.name == 'nt' and getattr(error,'winerror',None) in (5,32)


def write_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    pending = path.with_suffix(path.suffix + '.pending')
    pending.write_text(json.dumps(value, indent=2, allow_nan=False), encoding='utf-8')
    # Match the canonical dataset.atomic_json sharing behavior without importing
    # its scene dependencies into the isolated ACT process. Windows readers may
    # temporarily omit FILE_SHARE_DELETE; never unlink the old complete document.
    for attempt in range(20):
        try:
            os.replace(pending,path)
            break
        except PermissionError as error:
            if not _is_transient_sharing_conflict(error) or attempt == 19:
                raise
            time.sleep(min(.01*(attempt+1),.1))


def publish_directory(destination, save):
    """Publish an entirely closed checkpoint directory; retain partial evidence."""
    destination = Path(destination)
    if destination.exists():raise ValueError('Checkpoint already published: '+str(destination))
    pending = destination.with_name('.'+destination.name+'.'+uuid.uuid4().hex+'.pending')
    pending.mkdir(parents=True)
    save(pending)
    os.replace(pending,destination)


class ProgressWriter:
    def __init__(self, output):
        self.output = Path(output);self.disabled = False

    def write(self, value):
        if self.disabled:return
        try:write_json(self.output/'progress.json',value)
        except OSError as error:
            # A persistent status-file refusal must not discard trained weights.
            # Stop writing that file after one bounded publication failure.
            self.disabled = True
            record = dict(kind='progress_publication_disabled',error=str(error),
                          candidates='Open reader handle or antivirus interference; cause unconfirmed')
            print(json.dumps(record),file=sys.stderr,flush=True)
            with (self.output/'publication-errors.jsonl').open('a',encoding='utf-8') as stream:
                stream.write(json.dumps(record)+'\n')


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(',', ':'),
                                     ensure_ascii=False, allow_nan=False).encode()).hexdigest()


def safe_file(root, name):
    root = Path(root).resolve()
    relative = PurePosixPath(name)
    if relative.is_absolute() or '..' in relative.parts or '\\' in name or ':' in name:
        raise ValueError('Payload path must be relative')
    target = root.joinpath(*relative.parts)
    if not target.resolve().is_relative_to(root):
        raise ValueError('Payload path escapes bundle')
    current = target
    while current != root:
        if current.is_symlink() or current.is_junction():
            raise ValueError('Linked payload is unsupported')
        current = current.parent
    return target


def check_file(path, expected):
    if not path.is_file() or path.stat().st_size != expected['bytes']:
        raise ValueError('Missing/changed payload: ' + str(path))
    with path.open('rb') as stream:
        actual = hashlib.file_digest(stream, 'sha256').hexdigest()
    if actual != expected['sha256']:
        raise ValueError('Payload checksum mismatch: ' + str(path))


def requested_label(frame, robot):
    """Same requested joint goals and physical jaw-gap conversion as vla.py.

    Use the frozen assembly contract directly, avoiding the native model loader.
    """
    if frame['robot_contract'] != robot or frame['action_names'] != robot['action_names']:
        raise ValueError('Frame robot/action contract changed')
    model = robot['model_contract']
    coordinates = model['controller']
    names, values = frame['joint_names'], frame['target_positions']
    if (len(names) != len(coordinates) or len(values) != len(names)
            or len(set(names)) != len(names) or set(names) != {c['name'] for c in coordinates}
            or any(type(v) not in (float, int) for v in values)):
        raise ValueError('Invalid requested-target coordinates')
    targets = dict(zip(names, values, strict=True))
    for coordinate in coordinates:
        value = targets[coordinate['name']]
        if not math.isfinite(value) or not coordinate['lower']-1e-6 <= value <= coordinate['upper']+1e-6:
            raise ValueError('Requested target is nonfinite or outside joint bounds')
    action = [targets[name] for name in robot['action_names'][:-2]]
    for side in ('left', 'right'):
        action.append(model['aperture']['zero_slide_gap_m']
                      + targets[side+'_dex1_finger_joint_1'] + targets[side+'_dex1_finger_joint_2'])
    return np.asarray(action, dtype=np.float32)


class FrozenDataset:
    def __init__(self, bundle=DEFAULT_BUNDLE):
        self.root = Path(bundle).resolve()
        self.spec = read_json(self.root/'training-spec.json')
        self.release = read_json(self.root/f'workbench-data/datasets/{RELEASE}.json')
        release = self.release
        if (release.get('id') != RELEASE or release.get('release_sha256') != RELEASE_SHA
                or digest({k:v for k,v in release.items() if k != 'release_sha256'}) != RELEASE_SHA
                or release.get('dataset_sha256') != DATASET_SHA):
            raise ValueError('Experiment requires the exact released G1 fifteen-episode snapshot')
        if self.spec['dataset_release_sha256'] != RELEASE_SHA or self.spec['validation']['dataset_sha256'] != DATASET_SHA:
            raise ValueError('Bundle/release identity mismatch')
        manifest = read_json(self.root/'bundle-manifest.json')
        if manifest['schema'] != 'dorobot.g1-training-bundle.v1' or manifest['dataset_sha256'] != DATASET_SHA:
            raise ValueError('Invalid bundle integrity manifest')
        self.verified_files = 0
        for name, expected in manifest['files'].items():
            check_file(safe_file(self.root, name), expected)
            self.verified_files += 1
        self.robot = self.spec['robot_contract']
        self.splits = release['splits']
        if (len(self.robot['action_names']) != 12
                or self.spec['input_cameras'] != dict(zip(CAMERAS, ('camera1','camera2','camera3')))
                or {key:len(value) for key,value in self.splits.items()} != dict(train=9, validation=3, test=3)):
            raise ValueError('Unexpected action/camera/split contract')
        all_ids = sum(self.splits.values(), [])
        if len(set(all_ids)) != 15 or set(all_ids) != set(release['episodes']):
            raise ValueError('Splits must cover disjoint released episodes')
        for key, spec_key in (('train','training'),('validation','validation'),('test','test')):
            if self.splits[key] != self.spec['validation'][spec_key]:
                raise ValueError('Split differs from the SmolVLA validation snapshot')
        self.frames, self.labels = {}, {}
        for eid, item in release['episodes'].items():
            header = item['header']
            if header['fps'] != 10 or header['robot_contract'] != self.robot:
                raise ValueError('Episode robot/timing mismatch')
            for key in ('observation_profile','physics_contract','environment_contract'):
                if header[key] != self.spec[key]:
                    raise ValueError('Episode contract differs: '+key)
            directory = self.root/'workbench-data/episodes'/eid
            for name, expected in item['files'].items():
                # The export keeps the immutable frozen header in the release;
                # raw episode.json may have post-release export bookkeeping.
                check_file(safe_file(directory, name), expected)
            start, end = item['review']['frame_range']
            if not 0 <= start < end <= header['frames']:
                raise ValueError('Invalid reviewed frame range')
            frames = []
            for index in range(start, end):
                frame = read_json(directory/f'{index:06d}.json')
                for key in ('observation_profile','physics_contract','environment_contract'):
                    if frame[key] != self.spec[key]:
                        raise ValueError('Frame contract differs: '+key)
                state = np.asarray(frame['observation'], dtype=np.float32)
                if state.shape != (12,) or not np.isfinite(state).all():
                    raise ValueError('Invalid state vector')
                frame['_source_frame_index'] = index
                frames.append(frame)
            self.frames[eid] = frames
            self.labels[eid] = np.stack([requested_label(f, self.robot) for f in frames])
        self.stats = {}
        for key, values in (
            ('observation.state', np.asarray([f['observation'] for eid in self.splits['train'] for f in self.frames[eid]], dtype=np.float32)),
            ('action', np.concatenate([self.labels[eid] for eid in self.splits['train']]))):
            self.stats[key] = dict(mean=values.mean(0).tolist(), std=np.maximum(values.std(0), 1e-3).tolist())
        # ImageNet RGB normalization belongs to the frozen backbone recipe;
        # state/action statistics are fit strictly on the nine training episodes.
        for i in range(3):
            self.stats[f'observation.images.camera{i+1}'] = dict(mean=[.485,.456,.406], std=[.229,.224,.225])

    def sample(self, rng, chunk=10, split='train', *, eid=None, index=None, return_location=False):
        import torch
        from PIL import Image
        ids = self.splits[split]
        eid = eid if eid is not None else ids[int(rng.integers(len(ids)))]
        if eid not in ids:
            raise ValueError('Requested episode does not belong to sampling split')
        frames = self.frames[eid]
        index = index if index is not None else int(rng.integers(len(frames)))
        if type(index) is not int or not 0 <= index < len(frames) or type(chunk) is not int or chunk < 1:
            raise ValueError('Invalid frame/horizon')
        frame = frames[index]
        value = {'observation.state':torch.tensor(frame['observation'], dtype=torch.float32)}
        directory = self.root/'workbench-data/episodes'/eid
        for i, name in enumerate(CAMERAS):
            with Image.open(directory/f'{frame["_source_frame_index"]:06d}-{name}.png') as source:
                if source.mode != 'RGB' or source.size != (640,480):
                    raise ValueError('Camera RGB mode/dimensions changed')
                value[f'observation.images.camera{i+1}'] = torch.from_numpy(np.array(source)).permute(2,0,1).float()/255
        positions = np.arange(index, index+chunk)
        value['action'] = torch.tensor(self.labels[eid][np.minimum(positions,len(frames)-1)]).unsqueeze(0)
        value['action_is_pad'] = torch.tensor(positions >= len(frames)).unsqueeze(0)
        if return_location:
            return value,dict(episode_id=eid,selected_frame_index=index,source_frame_index=frame['_source_frame_index'])
        return value

    def manifest(self):
        return dict(schema=SCHEMA, policy='ACT', language_conditioned=False,
                    instruction_scope='One fixed wooden-block pick-place task; instruction is metadata only',
                    dataset_release_id=RELEASE, dataset_release_sha256=RELEASE_SHA, dataset_sha256=DATASET_SHA,
                    splits=self.splits, samples={key:sum(len(self.frames[eid]) for eid in ids) for key,ids in self.splits.items()},
                    verified_bundle_files=self.verified_files,
                    **{key:self.spec[key] for key in ('task','robot_contract','action_names','model_sha256',
                        'observation_profile','physics_contract','environment_contract')},
                    cameras=list(CAMERAS), fps=10, image_shape=[3,480,640],
                    action_label_source='requested_target',
                    normalization='train-only state/action mean/std (std floor .001); ImageNet RGB mean/std',
                    training_recipe=dict(action_label_source='requested_target', chunk_size=10,n_action_steps=2,
                        image_augmentation='none',sampling_strategy='uniform', temporal_ensemble_coeff=None,
                        batch_size=4,microbatch_size=1,learning_rate=1e-5,backbone_learning_rate=1e-5,
                        weight_decay=1e-4,scheduler='none',loss='upstream ACT masked L1 + 10*KL; per-sample accumulation'))


def torch_setup(seed=42, threads=4):
    import torch
    if importlib.metadata.version('lerobot') != '0.6.0':
        raise ValueError('ACT experiment requires installed pinned LeRobot 0.6.0')
    torch.set_num_threads(threads)
    torch.manual_seed(seed)
    random.seed(seed)
    np.random.seed(seed)
    torch.hub.set_dir(str(PROJECT/'.cache/torch'))
    return torch


def backbone_path():
    return PROJECT/'.cache/torch/checkpoints/resnet18-f37072fd.pth'


def setup_policy(device='cpu', *, random_backbone=False):
    from lerobot.configs import FeatureType, PolicyFeature
    from lerobot.policies.act.configuration_act import ACTConfig
    from lerobot.policies.act.modeling_act import ACTPolicy
    if not random_backbone and not backbone_path().is_file():
        raise ValueError('ImageNet backbone missing in project .cache/torch; prepare explicitly with --download-backbone')
    if not random_backbone:
        with backbone_path().open('rb') as stream:
            if not hashlib.file_digest(stream,'sha256').hexdigest().startswith('f37072fd'):
                raise ValueError('ImageNet backbone checksum prefix mismatch')
    features = {'observation.state':PolicyFeature(type=FeatureType.STATE,shape=(12,))}
    features.update({f'observation.images.camera{i+1}':PolicyFeature(type=FeatureType.VISUAL,shape=(3,480,640)) for i in range(3)})
    config = ACTConfig(device=device, input_features=features,
                       output_features={'action':PolicyFeature(type=FeatureType.ACTION,shape=(12,))},
                       chunk_size=10,n_action_steps=2,
                       pretrained_backbone_weights=None if random_backbone else 'ResNet18_Weights.IMAGENET1K_V1')
    return ACTPolicy(config).to(device)


def processors(policy, stats):
    from lerobot.policies.act.processor_act import make_act_pre_post_processors
    return make_act_pre_post_processors(policy.config, stats)


def require_diagnostic_request(manifest, episode=None):
    scope = manifest.get('sampling_scope',{})
    if scope.get('kind') == 'single-training-episode-overfit' and manifest.get('diagnostic_only') is not True:
        raise ValueError('Single-episode sampling scope must be marked diagnostic_only')
    if manifest.get('diagnostic_only'):
        if episode != DIAGNOSTIC_EPISODE or scope.get('episode_ids') != [episode]:
            raise ValueError('Single-episode diagnostic requires the same explicit diagnostic episode; not a formal policy')


def validate_resume_identity(source, current, source_stats, current_stats, batch_size, *, diagnostic_episode=None):
    require_diagnostic_request(source,diagnostic_episode)
    if source.get('diagnostic_only') and diagnostic_episode is None:
        raise ValueError('A single-episode diagnostic cannot silently resume as full-dataset training')
    if source.get('diagnostic_only') and source.get('sampling_scope',{}).get('episode_ids') != [diagnostic_episode]:
        raise ValueError('Diagnostic continuation cannot change the sampled episode')
    for key in ('dataset_release_sha256','dataset_sha256','splits','task','robot_contract','action_names',
                'model_sha256','observation_profile','physics_contract','environment_contract','cameras','fps'):
        if source.get(key) != current.get(key):
            raise ValueError('Full ACT continuation changed frozen '+key)
    if source_stats != current_stats:
        raise ValueError('Full ACT continuation changed normalization statistics')
    expected = dict(current['training_recipe'],batch_size=batch_size)
    if source.get('training_recipe') != expected:
        raise ValueError('Full ACT continuation changed the saved training recipe')


def diagnostic_sampling_scope(dataset, source, checkpoint, episode, steps):
    """The release/splits/stats remain frozen; only gradient sampling is restricted."""
    if episode is None:
        if source.get('diagnostic_only'):
            raise ValueError('Diagnostic checkpoints require explicit --diagnostic-episode continuation')
        return None,0
    if checkpoint is None:
        raise ValueError('Single-episode diagnosis requires full optimizer/RNG continuation, never fresh weights')
    if episode != DIAGNOSTIC_EPISODE or episode not in dataset.splits['train'] or len(dataset.frames[episode]) != 123:
        raise ValueError('This bounded diagnostic requires the exact123-frame training preset0 episode')
    if source.get('diagnostic_only'):
        scope = source.get('sampling_scope',{})
        completed = source.get('diagnostic_updates_completed')
        if (scope.get('episode_ids') != [episode] or scope.get('frame_count') != 123
                or scope.get('normalization_episode_ids') != dataset.splits['train']
                or type(completed) is not int or source.get('training_step') != 1000+completed):
            raise ValueError('Saved diagnostic sampling scope/step is inconsistent or changed')
        scope = json.loads(json.dumps(scope))
    else:
        if Path(checkpoint).resolve() != DIAGNOSTIC_PARENT.resolve() or source.get('training_step') != 1000:
            raise ValueError('Diagnostic must start from the exact completed ACT1000 full checkpoint')
        completed = 0
        scope = dict(kind='single-training-episode-overfit',episode_ids=[episode],frame_count=123,
            frozen_release_train_episode_ids=list(dataset.splits['train']),normalization_episode_ids=list(dataset.splits['train']),
            sampling='Uniform random frame within this one episode; all three original RGB streams; no augmentation',
            initial_parent_checkpoint=str(Path(checkpoint).resolve()),initial_parent_training_step=1000,
            additional_update_budget=DIAGNOSTIC_UPDATE_BUDGET)
    if type(steps) is not int or steps < 1 or completed+steps > DIAGNOSTIC_UPDATE_BUDGET:
        raise ValueError('Single-episode diagnostic may add at most3000 optimizer updates in total')
    return scope,completed


def sample_training(dataset, rng, diagnostic_episode=None):
    if diagnostic_episode is None:return dataset.sample(rng),None
    return dataset.sample(rng,eid=diagnostic_episode,return_location=True)


def probe(dataset, output, *, random_backbone=False):
    torch = torch_setup()
    started = time.monotonic()
    policy = setup_policy(random_backbone=random_backbone)
    pre, post = processors(policy, dataset.stats)
    batch = pre(dataset.sample(np.random.default_rng(42)))
    policy.train()
    with torch.no_grad():
        loss, metrics = policy(batch)
    if not torch.isfinite(loss):
        raise RuntimeError('ACT forward produced nonfinite loss')
    policy.eval();policy.reset()
    observation = {key:value for key,value in batch.items() if key not in ('action','action_is_pad')}
    with torch.no_grad():
        chunk = policy.predict_action_chunk(observation)
        action = post(policy.select_action(observation))
    if chunk.shape != (1,10,12) or action.shape != (1,12) or not torch.isfinite(action).all():
        raise RuntimeError('ACT inference output failed shape/finite check')
    report = dict(schema=SCHEMA,passed=True,device='cpu',steps=0,backbone='random smoke only' if random_backbone else 'ImageNet1K_V1',
                  parameter_count=sum(p.numel() for p in policy.parameters()),loss=float(loss),metrics=metrics,
                  chunk_shape=list(chunk.shape),action_shape=list(action.shape),action=action[0].tolist(),
                  elapsed_seconds=time.monotonic()-started,native_scene_loaded=any(k in sys.modules for k in ('simulation','native_simulation')),
                  policy_module_loaded='lerobot.policies.act.modeling_act',torch=torch.__version__,lerobot='0.6.0')
    write_json(Path(output)/'probe.json',report)
    return report


def load_checkpoint(directory, device='cpu', *, diagnostic_episode=None):
    """Static inference entry for a later, separate simulator scoring process."""
    import torch
    from lerobot.policies.act.modeling_act import ACTPolicy
    directory = Path(directory)
    manifest = read_json(directory/'act-contract.json')
    require_diagnostic_request(manifest,diagnostic_episode)
    if (manifest['schema'] != SCHEMA or manifest['dataset_release_sha256'] != RELEASE_SHA
            or manifest['language_conditioned'] is not False):
        raise ValueError('Unsupported ACT experiment checkpoint')
    # Construct without re-downloading initialization weights before strict load.
    from lerobot.policies.act.configuration_act import ACTConfig
    from lerobot.configs import PreTrainedConfig
    config = PreTrainedConfig.from_pretrained(directory)
    if not isinstance(config,ACTConfig):
        raise ValueError('Checkpoint is not ACT')
    config.device = device
    config.pretrained_backbone_weights = None
    policy = ACTPolicy(config)
    from safetensors.torch import load_model
    load_model(policy,str(directory/'model.safetensors'),strict=True)
    policy.to(device).eval();policy.reset()
    pre, post = processors(policy,read_json(directory/'dataset-stats.json'))
    return policy, pre, post, manifest


def train(dataset, output, *, steps=200, device='cuda', seed=42, batch_size=4, checkpoint=None, diagnostic_episode=None):
    """Finite fresh run; no background runtime, simulator, or package registration."""
    torch = torch_setup(seed)
    if type(steps) is not int or not 1 <= steps <= 2000 or not 1 <= batch_size <= 16:
        raise ValueError('Bounded baseline requires 1..2000 steps and batch 1..16')
    if device not in ('cpu','cuda') or device == 'cuda' and not torch.cuda.is_available():
        raise ValueError('Requested training device is unavailable')
    output = Path(output).resolve()
    if output.exists() and any(output.iterdir()):
        raise ValueError('Training output must be empty; retain prior run evidence')
    output.mkdir(parents=True,exist_ok=True)
    config = dict(kind='act_baseline_train',output=str(output),steps=steps,batch_size=batch_size,
                  microbatch_size=1,device=device,seed=seed,release_id=RELEASE,learning_rate=1e-5,
                  machine_telemetry_interval_seconds=5)
    if checkpoint:
        checkpoint = Path(checkpoint).resolve()
        if not checkpoint.is_relative_to(WORK.resolve()):
            raise ValueError('Continuation checkpoint must belong to this isolated experiment workspace')
        config['checkpoint'] = str(checkpoint)
    source_header = read_json(checkpoint/'act-contract.json') if checkpoint else {}
    sampling_scope,diagnostic_completed = diagnostic_sampling_scope(dataset,source_header,checkpoint,diagnostic_episode,steps)
    if sampling_scope:
        if batch_size != 4 or seed != 42:
            raise ValueError('Bounded single-episode diagnostic preserves effective batch4 and seed42')
        config.update(kind='act_single_episode_overfit_diagnostic',diagnostic_only=True,
                      sampling_scope=sampling_scope,diagnostic_updates_requested=steps,
                      diagnostic_updates_completed_before_run=diagnostic_completed)
    write_json(output/'config.json',config)
    (output/'adapter-source.py').write_bytes(Path(__file__).read_bytes())
    from machine_telemetry import machine_telemetry
    started = time.monotonic()
    with machine_telemetry(config):
        if checkpoint:
            policy,pre,post,source = load_checkpoint(checkpoint,device,diagnostic_episode=diagnostic_episode)
            validate_resume_identity(source,dataset.manifest(),read_json(checkpoint/'dataset-stats.json'),dataset.stats,batch_size,
                                     diagnostic_episode=diagnostic_episode)
        else:
            policy = setup_policy(device)
            pre, post = processors(policy,dataset.stats)
        optimizer = policy.config.get_optimizer_preset().build(policy.get_optim_params())
        rng = np.random.default_rng(seed)
        manifest = dataset.manifest()
        manifest['training_recipe']['batch_size'] = batch_size
        if sampling_scope:
            manifest.update(diagnostic_only=True,sampling_scope=sampling_scope,
                            diagnostic_updates_completed=diagnostic_completed,
                            diagnostic_updates_requested=steps,
                            formal_full_release_training=False)
        manifest['initialization'] = dict(backbone='ResNet18_Weights.IMAGENET1K_V1',
            backbone_sha256=hashlib.sha256(backbone_path().read_bytes()).hexdigest(),transformer='fresh random seed '+str(seed))
        manifest['source'] = dict(adapter_sha256=hashlib.sha256((output/'adapter-source.py').read_bytes()).hexdigest(),
            lerobot=importlib.metadata.version('lerobot'),torch=torch.__version__)
        source_step = 0
        if checkpoint:
            trainer = torch.load(checkpoint/'trainer.pt',map_location='cpu',weights_only=False)
            source_step = source['training_step']
            if trainer['step'] != source_step:
                raise ValueError('Source policy/trainer step differs')
            optimizer.load_state_dict(trainer['optimizer'])
            torch.set_rng_state(trainer['torch_rng'])
            if device == 'cuda':torch.cuda.set_rng_state_all(trainer['cuda_rng'])
            rng.bit_generator.state = trainer['numpy_rng'];random.setstate(trainer['python_rng'])
            manifest['initialization'] = source['initialization']
            manifest['continuation'] = dict(checkpoint=str(checkpoint),source_training_step=source_step,
                source_contract_sha256=hashlib.sha256((checkpoint/'act-contract.json').read_bytes()).hexdigest(),mode='full')
        write_json(output/'experiment.json',manifest)
        write_json(output/'dataset-stats.json',dataset.stats)
        progress = ProgressWriter(output)
        completed = 0
        def checkpoint_save(destination, completed_steps, *, recovery=False):
            record = dict(manifest,training_step=source_step+completed_steps,completed_steps=completed_steps,cancelled=False,recovery=recovery)
            if sampling_scope:record['diagnostic_updates_completed'] = diagnostic_completed+completed_steps
            def save(directory):
                policy.save_pretrained(directory);pre.save_pretrained(directory);post.save_pretrained(directory)
                write_json(directory/'act-contract.json',record)
                write_json(directory/'dataset-stats.json',dataset.stats)
                torch.save(dict(step=source_step+completed_steps,optimizer=optimizer.state_dict(),torch_rng=torch.get_rng_state(),
                    cuda_rng=torch.cuda.get_rng_state_all() if device=='cuda' else [],numpy_rng=rng.bit_generator.state,
                    python_rng=random.getstate()),directory/'trainer.pt')
            publish_directory(destination,save)
            print(json.dumps(dict(kind='checkpoint_published',training_step=source_step+completed_steps,path=str(destination))),flush=True)
        try:
            with (output/'steps.jsonl').open('x',encoding='utf-8') as stream:
                for step in range(1,steps+1):
                    tick = time.monotonic();policy.train();optimizer.zero_grad(set_to_none=True)
                    sums = {}
                    sampled_locations = []
                    for _ in range(batch_size):
                        sample,location = sample_training(dataset,rng,diagnostic_episode)
                        if location is not None:sampled_locations.append(location)
                        loss, metrics = policy(pre(sample))
                        if not torch.isfinite(loss):
                            raise RuntimeError('Nonfinite ACT training loss')
                        (loss/batch_size).backward()
                        for key,value in dict(loss=float(loss.detach()),**metrics).items():
                            sums[key] = sums.get(key,0.) + value/batch_size
                    grad = torch.nn.utils.clip_grad_norm_(policy.parameters(),10.)
                    if not torch.isfinite(grad):raise RuntimeError('Nonfinite ACT gradient')
                    optimizer.step();completed = step
                    row = dict(step=step,training_step=source_step+step,**sums,gradient_norm=float(grad),seconds=time.monotonic()-tick,
                               elapsed_seconds=time.monotonic()-started)
                    if sampling_scope:row['sampled_locations'] = sampled_locations
                    stream.write(json.dumps(row,allow_nan=False)+'\n');stream.flush()
                    progress.write(dict(phase='training',step=step,total=steps,**sums))
                    if source_step+step == 500 and step != steps:
                        checkpoint_save(output/'checkpoint-500',step)
                    if step == 1 or step % 10 == 0 or step == steps:print(json.dumps(row),flush=True)
            directory = output/'policy'
            checkpoint_save(directory,completed)
        except BaseException as error:
            failure = dict(error=str(error),completed_optimizer_steps=completed,training_step=source_step+completed)
            if not sampling_scope and completed and source_step+completed != 500 and not (output/'policy').is_dir():
                try:
                    checkpoint_save(output/'recovery-policy',completed,recovery=True)
                    failure['recovery_checkpoint'] = str(output/'recovery-policy')
                except BaseException as checkpoint_error:failure['recovery_error'] = str(checkpoint_error)
            try:write_json(output/'failure.json',failure)
            except OSError:print(json.dumps(failure),file=sys.stderr,flush=True)
            raise
        policy.eval()
        validation = []
        with torch.no_grad():
            for eid in dataset.splits['validation']:
                for index in (0,len(dataset.frames[eid])//2,len(dataset.frames[eid])-1):
                    _, metrics = policy(pre(dataset.sample(rng,split='validation',eid=eid,index=index)))
                    validation.append(dict(episode=eid,index=index,**metrics))
        summary = dict(schema=SCHEMA,completed_steps=steps,training_step=source_step+steps,device=device,elapsed_seconds=time.monotonic()-started,
                       validation=validation,validation_mean_l1=float(np.mean([r['l1_loss'] for r in validation])),
                       test_evaluated=False,simulator_evaluated=False,policy=str(directory))
        if sampling_scope:summary.update(diagnostic_only=True,sampling_scope=sampling_scope,
                                        diagnostic_updates_completed=diagnostic_completed+steps)
        write_json(output/'training-summary.json',summary)
        progress.write(dict(phase='completed',step=steps,total=steps))
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('mode',choices=('prepare','probe','train'))
    parser.add_argument('--bundle',type=Path,default=DEFAULT_BUNDLE)
    parser.add_argument('--output',type=Path)
    parser.add_argument('--random-backbone',action='store_true',help='CPU shape probe only; never a trained baseline')
    parser.add_argument('--download-backbone',action='store_true',help='Explicit official ImageNet download to project .cache/torch')
    parser.add_argument('--steps',type=int,default=200)
    parser.add_argument('--device',choices=('cpu','cuda'),default='cuda')
    parser.add_argument('--batch-size',type=int,default=4)
    parser.add_argument('--checkpoint',type=Path,help='Full ACT optimizer/RNG continuation; --steps counts additional updates')
    parser.add_argument('--diagnostic-episode',choices=(DIAGNOSTIC_EPISODE,),
                        help='Explicit bounded single-episode overfit diagnostic; preserves original nine-episode statistics')
    args = parser.parse_args()
    if args.random_backbone and args.mode != 'probe':
        parser.error('--random-backbone is supported only for a CPU probe')
    if args.diagnostic_episode and args.mode != 'train':
        parser.error('--diagnostic-episode is supported only for explicit full-continuation training')
    if args.download_backbone:
        torch_setup()
        from torchvision.models import ResNet18_Weights
        # Caller opts into this single official URL. Socket timeout bounds each
        # network read; an external process timeout may additionally bound total time.
        import socket
        socket.setdefaulttimeout(20)
        ResNet18_Weights.IMAGENET1K_V1.get_state_dict(progress=False,check_hash=True)
    dataset = FrozenDataset(args.bundle)
    output = args.output or WORK/args.mode
    if not output.resolve().is_relative_to(WORK.resolve()):
        parser.error('Experiment outputs must stay inside '+str(WORK))
    if args.mode == 'prepare':
        write_json(output/'experiment.json',dataset.manifest())
        write_json(output/'dataset-stats.json',dataset.stats)
        result = dict(passed=True,splits={k:len(v) for k,v in dataset.splits.items()},
                      samples=dataset.manifest()['samples'],verified_files=dataset.verified_files)
    elif args.mode == 'probe':
        result = probe(dataset,output,random_backbone=args.random_backbone)
    else:
        result = train(dataset,output,steps=args.steps,device=args.device,batch_size=args.batch_size,checkpoint=args.checkpoint,
                       diagnostic_episode=args.diagnostic_episode)
    print(json.dumps(result,indent=2))


if __name__ == '__main__':
    main()

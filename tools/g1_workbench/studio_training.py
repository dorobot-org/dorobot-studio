"""Official LeRobot ACT training on arbitrary immutable exported task bundles.

The parent facade owns cancellation; a separate finite process imports Torch.
No simulator or GUI is loaded by the learner. Checkpoints are append-only.
"""
import copy
import hashlib
import json
import math
import os
from pathlib import Path
import random
import subprocess
import sys
import time

from act_baseline import (FrozenDataset,check_file,safe_file,read_json,requested_label,
                          write_json,publish_directory,processors,torch_setup,
                          backbone_path,ProgressWriter,validate_resume_identity)
from studio_models import SCHEMA,LEGACY_SCHEMA
from robot_profiles import G1_23_ID,G1_23_ACTION_NAMES


def frozen_requested_label(frame,robot):
    """Known custom G1 mapping, using only its immutable controller contract."""
    model=robot.get('model_contract',{})
    expected=list(G1_23_ACTION_NAMES)
    if (robot.get('schema')!='dorobot.manipulation-robot.v1' or robot.get('profile_id')!=G1_23_ID
            or robot.get('state_dimension')!=12 or robot.get('action_units')!=['rad']*10+['m']*2
            or model.get('schema')!='dorobot.g1-23-custom-physics.v1'
            or model.get('profile')!=G1_23_ID or robot.get('action_names')!=expected or model.get('action_names')!=expected
            or model.get('state_dimension')!=12 or model.get('action_dimension')!=12
            or model.get('action_units')!=['rad']*10+['m']*2):
        raise ValueError('No qualified frozen requested-target ACT adapter for this robot profile/model/action contract; UR3 training is deferred')
    model_sha=hashlib.sha256(json.dumps(model,sort_keys=True,separators=(',',':')).encode()).hexdigest()
    if robot.get('model_sha256')!=model_sha:raise ValueError('Frozen requested-target model checksum changed')
    targets=frame.get('target_positions',[])
    if any(type(value) not in (int,float) for value in targets):raise ValueError('Requested-target positions must be numeric and not boolean')
    label=requested_label(frame,robot)
    aperture=model['aperture'];lower,upper=aperture['width_bounds_m']
    if not all(math.isfinite(value) and lower-1e-6<=value<=upper+1e-6 for value in label[-2:]):
        raise ValueError('Frozen requested-target aperture exceeds model bounds')
    return label


class BundleDataset(FrozenDataset):
    def __init__(self,bundle,*,release_id=None,cancelled=None):
        import numpy as np
        self.root=Path(bundle).resolve(strict=True)
        self.spec=read_json(self.root/'training-spec.json')
        integrity=read_json(self.root/'bundle-manifest.json')
        self.verified_files=0
        for name,expected in integrity['files'].items():
            if cancelled and cancelled():raise InterruptedError('ACT cancelled while validating immutable input; no optimizer existed')
            check_file(safe_file(self.root,name),expected);self.verified_files+=1
        releases=list((self.root/'workbench-data/datasets').glob('*.json'))
        if release_id:releases=[p for p in releases if p.stem==release_id]
        if len(releases)!=1:raise ValueError('Select exactly one immutable dataset release in the training bundle')
        self.release=read_json(releases[0]);self.splits=self.release['splits']
        from data_releases import _digest
        if self.release['release_sha256']!=_digest({k:v for k,v in self.release.items() if k!='release_sha256'}):
            raise ValueError('Dataset release checksum changed')
        if self.spec['dataset_release_sha256']!=self.release['release_sha256'] or integrity['dataset_sha256']!=self.release['dataset_sha256']:
            raise ValueError('Training bundle/release identity mismatch')
        all_ids=sum(self.splits.values(),[])
        if len(all_ids)!=len(set(all_ids)) or set(all_ids)!=set(self.release['episodes']) or not self.splits['train']:
            raise ValueError('Dataset splits must be disjoint and cover all released episodes')
        self.robot=self.spec['robot_contract'];self.frames={};self.labels={}
        cameras=self.spec['input_cameras']
        self.camera_names=list(cameras)
        if not self.camera_names or len(set(self.camera_names))!=len(self.camera_names):
            raise ValueError('Training requires distinct named input cameras')
        for name in self.camera_names:safe_file(self.root,name)
        state_dimension=None
        for eid,item in self.release['episodes'].items():
            if cancelled and cancelled():raise InterruptedError('ACT cancelled before loading episode; no optimizer existed')
            header=item['header']
            if header['robot_contract']!=self.robot:raise ValueError('Dataset robot contract mismatch')
            directory=self.root/'workbench-data/episodes'/eid
            for name,expected in item['files'].items():check_file(safe_file(directory,name),expected)
            start,end=item['review']['frame_range'];frames=[]
            if not 0<=start<end<=header['frames']:raise ValueError('Invalid episode review range')
            for index in range(start,end):
                frame=read_json(directory/f'{index:06d}.json')
                for field in ('physics_contract','environment_contract','observation_profile'):
                    if frame[field]!=self.spec[field]:raise ValueError('Frozen frame contract changed: '+field)
                state=np.asarray(frame['observation'],dtype=np.float32)
                if state.ndim!=1 or not state.size or not np.isfinite(state).all():raise ValueError('Invalid state input')
                if state_dimension is None:state_dimension=state.size
                if state.size!=state_dimension:raise ValueError('State input dimension varies across frames')
                if state.size!=self.robot['state_dimension']:raise ValueError('State input dimension differs from frozen robot contract')
                frame['_source_frame_index']=index;frames.append(frame)
            self.frames[eid]=frames
            self.labels[eid]=np.stack([frozen_requested_label(frame,self.robot) for frame in frames])
        self.state_dimension=int(state_dimension)
        self.stats={}
        for key,values in (('observation.state',np.asarray([frame['observation'] for eid in self.splits['train'] for frame in self.frames[eid]],dtype=np.float32)),
                           ('action',np.concatenate([self.labels[eid] for eid in self.splits['train']]))):
            self.stats[key]=dict(mean=values.mean(0).tolist(),std=np.maximum(values.std(0),1e-3).tolist())
        for index in range(len(self.camera_names)):
            self.stats[f'observation.images.camera{index+1}']=dict(mean=[.485,.456,.406],std=[.229,.224,.225])

    def sample(self,rng,chunk=10,split='train',*,eid=None,index=None,return_location=False):
        """The baseline sampling contract, using the bundle's camera ordering."""
        import numpy as np
        import torch
        from PIL import Image
        ids=self.splits[split]
        eid=eid if eid is not None else ids[int(rng.integers(len(ids)))]
        if eid not in ids:raise ValueError('Requested episode does not belong to sampling split')
        frames=self.frames[eid];index=index if index is not None else int(rng.integers(len(frames)))
        if type(index) is not int or not 0<=index<len(frames) or type(chunk) is not int or chunk<1:
            raise ValueError('Invalid frame/horizon')
        frame=frames[index];directory=self.root/'workbench-data/episodes'/eid
        value={'observation.state':torch.tensor(frame['observation'],dtype=torch.float32)}
        for i,name in enumerate(self.camera_names):
            with Image.open(safe_file(directory,f'{frame["_source_frame_index"]:06d}-{name}.png')) as source:
                if source.mode!='RGB' or source.size!=(640,480):raise ValueError('Camera RGB mode/dimensions changed')
                value[f'observation.images.camera{i+1}']=torch.from_numpy(np.array(source)).permute(2,0,1).float()/255
        positions=np.arange(index,index+chunk)
        value['action']=torch.tensor(self.labels[eid][np.minimum(positions,len(frames)-1)]).unsqueeze(0)
        value['action_is_pad']=torch.tensor(positions>=len(frames)).unsqueeze(0)
        if return_location:return value,dict(episode_id=eid,selected_frame_index=index,source_frame_index=frame['_source_frame_index'])
        return value

    def manifest(self):
        value={key:copy.deepcopy(self.spec[key]) for key in ('task','robot_contract','action_names','model_sha256','observation_profile','physics_contract','environment_contract')}
        value.update(schema=SCHEMA,policy='ACT',language_conditioned=False,action_label_source='requested_target',
            cameras=self.camera_names,input_cameras={name:f'observation.images.camera{i+1}' for i,name in enumerate(self.camera_names)},
            fps=10,image_shape=[3,480,640],dataset_release_id=self.release['id'],dataset_release_sha256=self.release['release_sha256'],
            dataset_sha256=self.release['dataset_sha256'],splits=self.splits,training_only_normalization=True,
            input_schema=dict(state_dimension=self.state_dimension,cameras=self.camera_names),
            output_schema=dict(action_names=self.robot['action_names'],action_dimension=len(self.robot['action_names'])),
            verified_bundle_files=self.verified_files)
        return value


def training_parameters(parameters):
    """Validate before loading data or allocating a model; never coerce booleans."""
    value=dict(parameters)
    for name,default,lower,upper in (('steps',200,1,1000000),('threads',4,1,256),
            ('seed',42,0,2**32-1),('batch_size',4,1,256),('microbatch_size',1,1,256),
            ('chunk_size',10,1,100),('n_action_steps',2,1,100)):
        number=value.setdefault(name,default)
        if type(number) is not int or not lower<=number<=upper:
            raise ValueError(f'{name} must be an integer in {lower}..{upper}')
    if value['microbatch_size']>value['batch_size']:raise ValueError('microbatch_size must not exceed batch_size')
    if value['n_action_steps']>value['chunk_size']:raise ValueError('n_action_steps must not exceed chunk_size')
    for name,default,lower,upper in (('learning_rate',1e-5,0.,1.),('backbone_learning_rate',1e-5,0.,1.),('weight_decay',1e-4,-1.,1.)):
        number=value.setdefault(name,default)
        if type(number) not in (float,int) or not math.isfinite(number) or not lower<number<=upper:
            raise ValueError(f'Invalid {name}')
    if value['weight_decay']<0:raise ValueError('weight_decay must be nonnegative')
    if type(value.setdefault('random_backbone',False)) is not bool:raise ValueError('random_backbone must be boolean')
    checkpoint=value.get('checkpoint');mode=value.get('resume_mode')
    if checkpoint:
        if mode!='full':raise ValueError('Select resume_mode=full explicitly with the complete checkpoint directory')
        if value['random_backbone']:raise ValueError('Full continuation cannot select a fresh random backbone')
    elif mode not in (None,'fresh'):
        raise ValueError('Full continuation requires an explicit complete checkpoint directory')
    if value.get('diagnostic_episode') is not None:raise ValueError('Studio full-release training cannot change to single-episode diagnostic scope')
    return value


def resolve_device(torch,requested='auto'):
    cuda=torch.cuda.is_available()
    mps=getattr(getattr(torch,'backends',None),'mps',None)
    mps=bool(mps and mps.is_available())
    if requested=='auto':return 'cuda' if cuda else 'mps' if mps else 'cpu'
    if requested not in ('cpu','cuda','mps') or requested=='cuda' and not cuda or requested=='mps' and not mps:
        raise ValueError('Requested ACT device is unavailable: '+str(requested))
    return requested


def training_recipe(parameters):
    # Keep the successful Nexus baseline recipe verbatim for full continuation.
    return dict(action_label_source='requested_target',chunk_size=parameters['chunk_size'],n_action_steps=parameters['n_action_steps'],
        image_augmentation='none',sampling_strategy='uniform',temporal_ensemble_coeff=None,
        batch_size=parameters['batch_size'],microbatch_size=parameters['microbatch_size'],
        learning_rate=parameters['learning_rate'],backbone_learning_rate=parameters['backbone_learning_rate'],
        weight_decay=parameters['weight_decay'],scheduler='none',
        loss='upstream ACT masked L1 + 10*KL; per-sample accumulation' if parameters['microbatch_size']==1 else 'upstream ACT masked L1 + 10*KL; weighted microbatch accumulation')


def initialization(parameters):
    if parameters['random_backbone']:
        return dict(backbone='random',backbone_sha256=None,transformer='fresh random seed '+str(parameters['seed']))
    path=backbone_path()
    if not path.is_file():
        raise ValueError('ImageNet ResNet18 cache missing: '+str(path)+'; prepare the verified cache explicitly or select random_backbone=true')
    with path.open('rb') as stream:sha=hashlib.file_digest(stream,'sha256').hexdigest()
    if not sha.startswith('f37072fd'):raise ValueError('ImageNet ResNet18 cache checksum prefix mismatch: '+str(path))
    return dict(backbone='ResNet18_Weights.IMAGENET1K_V1',backbone_sha256=sha,
                backbone_cache=str(path),transformer='fresh random seed '+str(parameters['seed']))


def resume_contract(directory,current,stats,batch_size):
    directory=Path(directory).resolve(strict=True)
    for name in ('act-contract.json','dataset-stats.json','config.json','model.safetensors','trainer.pt'):
        if not (directory/name).is_file():raise ValueError('Incomplete full ACT checkpoint: missing '+name)
    source=read_json(directory/'act-contract.json')
    if source.get('schema') not in (SCHEMA,LEGACY_SCHEMA) or source.get('policy')!='ACT' or source.get('language_conditioned') is not False:
        raise ValueError('Full continuation requires an official ACT checkpoint')
    if source.get('sampling_scope') or source.get('diagnostic_only'):
        raise ValueError('Diagnostic checkpoint scope cannot become Studio full-release training')
    validate_resume_identity(source,current,read_json(directory/'dataset-stats.json'),stats,batch_size)
    for name in ('input_schema','output_schema','input_cameras','image_shape'):
        if name in source and source[name]!=current[name]:raise ValueError('Full ACT continuation changed '+name)
    if type(source.get('training_step')) is not int or source['training_step']<0 or not source.get('initialization'):
        raise ValueError('Checkpoint has no complete step/initialization provenance')
    return directory,source


def microbatch(dataset,rng,chunk,size,torch):
    samples=[dataset.sample(rng,chunk=chunk) for _ in range(size)]
    # The baseline sampler already batches action/padding, while processors add
    # the batch axis to individual state/images. Batch every field explicitly.
    return {key:(torch.cat if key in ('action','action_is_pad') else torch.stack)([sample[key] for sample in samples],dim=0)
            for key in samples[0]}


def learn(config):
    import numpy as np
    from lerobot.configs import FeatureType,PolicyFeature,PreTrainedConfig
    from lerobot.policies.act.configuration_act import ACTConfig
    from lerobot.policies.act.modeling_act import ACTPolicy
    from machine_telemetry import machine_telemetry
    output=Path(config['output']).resolve();parameters=training_parameters(config['parameters'])
    if (output/'experiment.json').exists() or (output/'policy').exists():raise ValueError('Training output already contains run evidence; choose a new job')
    torch=torch_setup(parameters['seed'],parameters['threads'])
    device=resolve_device(torch,parameters.get('device','auto'));steps=parameters['steps'];chunk=parameters['chunk_size']
    progress=ProgressWriter(output)
    telemetry=dict(parameters,output=str(output),kind='studio_act_train',device=device)
    with machine_telemetry(telemetry):
        dataset=BundleDataset(config['bundle'],release_id=parameters.get('release_id'),cancelled=lambda:(output/'cancel').exists())
        manifest=dataset.manifest();manifest['training_recipe']=training_recipe(parameters)
        checkpoint=None;source=None
        if parameters.get('checkpoint'):
            checkpoint,source=resume_contract(parameters['checkpoint'],manifest,dataset.stats,parameters['batch_size'])
        features={'observation.state':PolicyFeature(type=FeatureType.STATE,shape=(dataset.state_dimension,))}
        features.update({f'observation.images.camera{i+1}':PolicyFeature(type=FeatureType.VISUAL,shape=(3,480,640)) for i in range(len(dataset.camera_names))})
        outputs={'action':PolicyFeature(type=FeatureType.ACTION,shape=(len(dataset.robot['action_names']),))}
        if checkpoint:
            saved=PreTrainedConfig.from_pretrained(checkpoint)
            if not isinstance(saved,ACTConfig) or saved.input_features!=features or saved.output_features!=outputs:
                raise ValueError('Checkpoint ACT state/action/camera dimensions differ from bundle')
            if saved.chunk_size!=chunk or saved.n_action_steps!=parameters['n_action_steps']:
                raise ValueError('Checkpoint ACT horizon differs from the requested recipe')
            if (saved.optimizer_lr!=parameters['learning_rate'] or saved.optimizer_lr_backbone!=parameters['backbone_learning_rate']
                    or saved.optimizer_weight_decay!=parameters['weight_decay'] or saved.temporal_ensemble_coeff is not None):
                raise ValueError('Checkpoint ACT optimizer/configuration differs from the requested recipe')
            saved.device=device;saved.pretrained_backbone_weights=None
            manifest['initialization']=source['initialization']
        else:
            manifest['initialization']=initialization(parameters)
            saved=ACTConfig(device=device,input_features=features,output_features=outputs,chunk_size=chunk,
                n_action_steps=parameters['n_action_steps'],pretrained_backbone_weights=None if parameters['random_backbone'] else 'ResNet18_Weights.IMAGENET1K_V1',
                optimizer_lr=parameters['learning_rate'],optimizer_lr_backbone=parameters['backbone_learning_rate'],optimizer_weight_decay=parameters['weight_decay'])
        policy=ACTPolicy(saved).to(device)
        if checkpoint:
            from safetensors.torch import load_model
            load_model(policy,str(checkpoint/'model.safetensors'),strict=True)
        pre,post=processors(policy,dataset.stats)
        optimizer=policy.config.get_optimizer_preset().build(policy.get_optim_params())
        rng=np.random.default_rng(parameters['seed']);source_step=0
        if checkpoint:
            trainer=torch.load(checkpoint/'trainer.pt',map_location='cpu',weights_only=False)
            required={'step','optimizer','torch_rng','cuda_rng','numpy_rng','python_rng'}
            if not required.issubset(trainer) or trainer['step']!=source['training_step']:
                raise ValueError('Full checkpoint is missing optimizer/RNG state or policy/trainer steps differ')
            source_device=trainer.get('device','cuda' if len(trainer['cuda_rng']) else 'cpu')
            if source_device!=device:raise ValueError('Full RNG continuation requires the same device backend: '+source_device)
            if device=='cuda' and len(trainer['cuda_rng'])!=torch.cuda.device_count():raise ValueError('CUDA RNG device count changed')
            if device=='mps' and 'mps_rng' not in trainer:raise ValueError('Full MPS checkpoint lacks RNG state')
            optimizer.load_state_dict(trainer['optimizer']);torch.set_rng_state(trainer['torch_rng'])
            if device=='cuda':torch.cuda.set_rng_state_all(trainer['cuda_rng'])
            if device=='mps':torch.mps.set_rng_state(trainer['mps_rng'])
            rng.bit_generator.state=trainer['numpy_rng'];random.setstate(trainer['python_rng'])
            source_step=trainer['step']
            manifest['continuation']=dict(checkpoint=str(checkpoint),source_training_step=source_step,mode='full',
                source_contract_sha256=hashlib.sha256((checkpoint/'act-contract.json').read_bytes()).hexdigest())
        manifest.update(training_device=device,quality_assessed=False,simulator_evaluated=False,
                        source=dict(adapter_sha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),torch=torch.__version__,lerobot='0.6.0'))
        write_json(output/'experiment.json',manifest)
        completed=0;cancelled=False;last_loss=None;started=time.monotonic()
        def checkpoint_save(destination,*,recovery=False):
            def save(directory):
                policy.save_pretrained(directory);pre.save_pretrained(directory);post.save_pretrained(directory)
                write_json(directory/'dataset-stats.json',dataset.stats)
                write_json(directory/'act-contract.json',dict(manifest,training_step=source_step+completed,
                    completed_steps=completed,cancelled=cancelled,recovery=recovery))
                state=dict(optimizer=optimizer.state_dict(),step=source_step+completed,device=device,torch_rng=torch.get_rng_state(),
                    cuda_rng=torch.cuda.get_rng_state_all() if device=='cuda' else [],numpy_rng=rng.bit_generator.state,python_rng=random.getstate())
                if device=='mps':state['mps_rng']=torch.mps.get_rng_state()
                torch.save(state,directory/'trainer.pt')
            publish_directory(destination,save)
            write_json(output/'checkpoint.json',dict(directory=str(destination),training_step=source_step+completed,complete=True,cancelled=cancelled))
        def summary(phase,path=None,error=None):
            result=dict(provider='lerobot-act',phase=phase,training_step=source_step+completed,completed_steps=completed,
                requested_steps=steps,checkpoint=str(path) if path else None,checkpoint_saved=bool(path),cancelled=cancelled,
                language_conditioned=False,final_loss=last_loss,quality_assessed=False,simulator_evaluated=False,
                device=device,dataset_release_sha256=dataset.release['release_sha256'],elapsed_seconds=time.monotonic()-started)
            if error is not None:result['error']=str(error)
            write_json(output/'training-summary.json',result)
            progress.write(dict(phase=phase,step=completed,total=steps,training_step=source_step+completed))
            return result
        try:
            with (output/'steps.jsonl').open('x',encoding='utf-8') as stream:
                for step in range(1,steps+1):
                    # Cancellation is acknowledged at optimizer boundaries so
                    # the checkpoint always contains a complete update and RNG.
                    if (output/'cancel').exists():cancelled=True;break
                    policy.train();optimizer.zero_grad(set_to_none=True);tick=time.monotonic();sums={}
                    for offset in range(0,parameters['batch_size'],parameters['microbatch_size']):
                        size=min(parameters['microbatch_size'],parameters['batch_size']-offset)
                        loss,metrics=policy(pre(microbatch(dataset,rng,chunk,size,torch)))
                        if not torch.isfinite(loss):raise RuntimeError('ACT loss became nonfinite')
                        weight=size/parameters['batch_size'];(loss*weight).backward()
                        for key,value in dict(metrics,loss=float(loss.detach().cpu())).items():
                            sums[key]=sums.get(key,0.)+float(value)*weight
                    grad=torch.nn.utils.clip_grad_norm_(policy.parameters(),10.)
                    if not torch.isfinite(grad):raise RuntimeError('ACT gradient became nonfinite')
                    optimizer.step();completed=step;last_loss=sums['loss']
                    row=dict(step=step,training_step=source_step+completed,gradient_norm=float(grad),seconds=time.monotonic()-tick,**sums)
                    stream.write(json.dumps(row,allow_nan=False)+'\n');stream.flush()
                    progress.write(dict(phase='training',step=step,total=steps,**sums))
            cancelled=cancelled or (output/'cancel').exists()
            destination=output/'policy';checkpoint_save(destination)
            return summary('cancelled' if cancelled else 'completed',destination)
        except BaseException as error:
            # A failed update has no valid optimizer-boundary RNG snapshot.
            # Never publish its partially consumed state as a resumable policy.
            summary('failed',error=error)
            raise


class ProgressObserver:
    """Optional telemetry must not cancel an otherwise healthy learner."""
    def __init__(self, output, publish):
        self.path=Path(output)/'progress.json';self.publish=publish
        self.last=None;self.failures=0;self.failure_started=None;self.disabled=False

    def diagnostic(self,kind,error=None):
        record=dict(kind=kind,path=str(self.path),failures=self.failures,
            duration_seconds=time.monotonic()-self.failure_started if self.failure_started is not None else 0.,
            learner_status='Still supervised; progress observation is not a training outcome')
        if error is not None:record.update(error=str(error),errno=error.errno,winerror=getattr(error,'winerror',None))
        print(json.dumps(record,ensure_ascii=False),file=sys.stderr,flush=True)

    def poll(self):
        if self.disabled:return
        try:value=self.path.read_text(encoding='utf-8')
        except FileNotFoundError:return  # Not published yet; do not stat then open.
        except PermissionError as error:
            self.failures+=1
            if self.failure_started is None:
                self.failure_started=time.monotonic()
                self.diagnostic('progress_read_retrying',error)
                self.publish('Training continues; progress file is temporarily unreadable. Retrying observation.')
            if self.failures>=10:
                self.disabled=True
                self.diagnostic('progress_observation_disabled',error)
                self.publish('Training continues; progress observation disabled after 10 consecutive read refusals. Final output will be verified independently.')
            return
        if self.failures:
            self.diagnostic('progress_read_recovered')
            self.failures=0;self.failure_started=None
        if value!=self.last:
            self.last=value;self.publish(value)


def terminal_receipt(path,exit_code,*,required=True):
    """Independent terminal proof; never substitute the last progress snapshot."""
    path=Path(path)
    for attempt in range(5):
        try:
            value=read_json(path)
            if not isinstance(value,dict):raise ValueError('Terminal receipt must be a JSON object')
            return value
        except FileNotFoundError as error:
            if not required:return {}
            failure=error;break
        except PermissionError as error:
            failure=error
            if attempt<4:
                time.sleep(.01*(attempt+1));continue
            break
        except (OSError,ValueError) as error:
            failure=error;break
    error=RuntimeError(f'Training worker exited with code {exit_code}, but its terminal receipt cannot be verified: {path}: {failure}')
    error.evidence=dict(worker_exit_code=exit_code,terminal_receipt=str(path),terminal_read_error=str(failure))
    raise error from failure


def run_training(bundle,output,parameters,progress,cancel):
    provider=str(parameters.get('provider','act')).lower()
    if provider=='smolvla':return run_original_training(bundle,output,parameters,progress,cancel)
    if provider not in ('act','diffusion','vqbet','hil_serl'):
        raise ValueError('Unknown training provider; choose act, diffusion, vqbet, hil_serl, or smolvla')
    output=Path(output)
    output.mkdir(parents=True,exist_ok=False)
    write_json(output/'config.json',dict(bundle=str(bundle),output=str(output),parameters=parameters))
    script=Path(__file__) if provider=='act' else Path(__file__).with_name('studio_multi_policy.py')
    with (output/'worker.log').open('w',encoding='utf-8') as log:
        process=subprocess.Popen([sys.executable,str(script),str(output/'config.json')],stdout=log,stderr=subprocess.STDOUT)
        try:
            observer=ProgressObserver(output,progress)
            while process.poll() is None:
                if cancel.is_set():(output/'cancel').touch(exist_ok=True)
                observer.poll()
                time.sleep(.1)
            if cancel.is_set():
                summary=output/'training-summary.json'
                evidence=terminal_receipt(summary,process.returncode,required=False) or dict(checkpoint_saved=False)
                evidence=dict(evidence,worker_exit_code=process.returncode)
                error=InterruptedError('ACT training worker acknowledged cancellation')
                error.evidence=evidence
                raise error
            if process.returncode:
                summary=output/'training-summary.json';evidence=terminal_receipt(summary,process.returncode,required=False)
                evidence=dict(evidence,worker_exit_code=process.returncode)
                error=RuntimeError('ACT worker failed: '+str(evidence.get('error','no complete worker summary'))+'; inspect '+str(output/'worker.log'))
                error.evidence=evidence;raise error
            return terminal_receipt(output/'training-summary.json',process.returncode)
        finally:
            if process.poll() is None:
                (output/'cancel').touch(exist_ok=True)
                try:process.wait(timeout=15)
                except subprocess.TimeoutExpired:process.terminate();process.wait(timeout=5)


def run_original_training(bundle,output,parameters,progress,cancel):
    """Preserve our published-bundle SmolVLA adapters and resume semantics."""
    output=Path(output);output.parent.mkdir(parents=True,exist_ok=True)
    if output.exists():raise ValueError('Training output is immutable; choose a new job')
    command=[sys.executable,str(Path(__file__).with_name('train_bundle.py')),str(bundle),'--output',str(output),'--device',parameters.get('device','auto')]
    for key in ('steps','batch_size','microbatch_size','checkpoint','resume_mode','machine_telemetry_interval_seconds'):
        if parameters.get(key) is not None:command.extend(['--'+key.replace('_','-'),str(parameters[key])])
    with output.with_suffix('.log').open('w',encoding='utf-8') as log:
        process=subprocess.Popen(command,stdout=log,stderr=subprocess.STDOUT)
        try:
            observer=ProgressObserver(output,progress)
            while process.poll() is None:
                if cancel.is_set() and output.is_dir():(output/'cancel').touch(exist_ok=True)
                observer.poll()
                time.sleep(.1)
            receipt=terminal_receipt(output/'checkpoint.json',process.returncode,required=not cancel.is_set() and process.returncode==0)
            checkpoint=Path(receipt['directory']) if receipt.get('directory') else None
            result=dict(provider='smolvla',checkpoint=str(checkpoint) if checkpoint else None,checkpoint_saved=bool(checkpoint and checkpoint.is_dir()),
                training_step=receipt.get('training_step'),quality_assessed=False,job=terminal_receipt(output/'job.json',process.returncode,required=False) or None)
            if cancel.is_set():
                error=InterruptedError('Original SmolVLA worker acknowledged cancellation');error.evidence=result;raise error
            if process.returncode:
                error=RuntimeError('SmolVLA training failed; inspect '+str(output.with_suffix('.log')))
                error.evidence=dict(result,worker_exit_code=process.returncode);raise error
            if not result['checkpoint_saved']:raise RuntimeError('SmolVLA worker ended without a complete checkpoint receipt')
            return result
        finally:
            if process.poll() is None:
                if output.is_dir():(output/'cancel').touch(exist_ok=True)
                try:process.wait(timeout=15)
                except subprocess.TimeoutExpired:process.terminate();process.wait(timeout=5)


if __name__=='__main__':
    configuration=read_json(sys.argv[1])
    try:learn(configuration)
    except InterruptedError as error:
        write_json(Path(configuration['output'])/'training-summary.json',dict(phase='cancelled',cancelled=True,checkpoint_saved=False,training_step=0,quality_assessed=False,message=str(error)))
    except BaseException as error:
        summary=Path(configuration['output'])/'training-summary.json'
        if not summary.exists():write_json(summary,dict(phase='failed',cancelled=False,checkpoint_saved=False,training_step=0,quality_assessed=False,error=str(error)))
        raise

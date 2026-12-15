"""Portable flat G1 PPO jobs and explicit GOSIM actor warm-start conversion.

The imported actor is checked against a separate NumPy safetensors reference.
The old asymmetric critic/optimizer and old physics are NOT imported.
"""
import hashlib
import json
import time
from pathlib import Path

import numpy as np
import torch
from torch import nn
from stable_baselines3 import PPO
from stable_baselines3.common.callbacks import BaseCallback
from stable_baselines3.common.torch_layers import BaseFeaturesExtractor
from stable_baselines3.common.vec_env import DummyVecEnv

from dataset import atomic_json
from devices import execution_profile
from locomotion_env import CONTRACT, LocomotionEnv, validated_config, scene_fingerprint
from physics_contract import physics_contract, require_physics_contract


class FrozenObservation(BaseFeaturesExtractor):
    """Checkpoint-owned Welford normalization; immutable during PPO updates."""
    def __init__(self, observation_space):
        super().__init__(observation_space, features_dim=395)
        self.register_buffer('mean',torch.zeros(395))
        self.register_buffer('std',torch.ones(395))

    def forward(self, observations):
        return ((observations-self.mean)/self.std).clamp(-5.,5.)


def inspect_legacy(path, profile):
    from safetensors.numpy import load_file
    weights=load_file(str(path))
    if profile not in ('gosim-v30-12','gosim-arm18-v2'):
        raise ValueError('Legacy safetensors requires explicit profile gosim-v30-12 or gosim-arm18-v2')
    actions=12 if profile=='gosim-v30-12' else 18
    widths=[395,256,256,128,actions]
    for index,(a,b) in enumerate(zip(widths,widths[1:])):
        for key,shape in [(f'actor.w_{index}',(b,a)),(f'actor.b_{index}',(b,))]:
            if key not in weights or weights[key].shape!=shape or not np.isfinite(weights[key]).all():
                raise ValueError(f'Legacy actor contract mismatch: {key}')
    for key,shape in [('obs_norm.mean',(395,)),('obs_norm.m2',(395,)),('obs_norm.count',(1,)),('log_std',(actions,))]:
        if key not in weights or weights[key].shape!=shape or not np.isfinite(weights[key]).all():raise ValueError(f'Invalid {key}')
    count=float(weights['obs_norm.count'][0])
    if count<=0 or (weights['obs_norm.m2']<0).any():raise ValueError('Invalid Welford normalization state')
    if (weights['log_std'] < -10).any() or (weights['log_std'] > 5).any():raise ValueError('Invalid policy exploration standard deviation')
    if actions==18:
        if 'gosim.arm_config' not in weights:raise ValueError('18-action model needs gosim.arm_config v2')
        arm=weights['gosim.arm_config'].astype(float).tolist()
        cfg=validated_config(dict(actions=18,upper_feedback='actual',arm_config=arm))
    else:
        if 'gosim.arm_config' in weights:raise ValueError('Unexpected arm contract on the selected 12-action profile')
        cfg=validated_config(dict(actions=12,upper_feedback='targets',arm_config=[2.,.2,.35,1.28,0.]))
    return weights,cfg


def reference_actor(weights, observations):
    value=np.clip((np.asarray(observations,dtype=np.float64)-weights['obs_norm.mean'])/
                  np.sqrt(np.maximum(weights['obs_norm.m2']/float(weights['obs_norm.count'][0]),1e-8)),-5.,5.)
    for index in range(4):
        value=value@weights[f'actor.w_{index}'].astype(np.float64).T+weights[f'actor.b_{index}']
        if index<3:
            negative=value<0;value[negative]=np.expm1(value[negative])
    return value


def import_actor(model, weights):
    policy=model.policy
    layers=[layer for layer in policy.mlp_extractor.policy_net if isinstance(layer,nn.Linear)]+[policy.action_net]
    with torch.no_grad():
        for index,layer in enumerate(layers):
            layer.weight.copy_(torch.from_numpy(weights[f'actor.w_{index}']))
            layer.bias.copy_(torch.from_numpy(weights[f'actor.b_{index}']))
        policy.features_extractor.mean.copy_(torch.from_numpy(weights['obs_norm.mean']))
        variance=np.maximum(weights['obs_norm.m2']/float(weights['obs_norm.count'][0]),1e-8)
        policy.features_extractor.std.copy_(torch.from_numpy(np.sqrt(variance)))
        policy.log_std.copy_(torch.from_numpy(weights['log_std']))
    rng=np.random.default_rng(31415)
    sample=np.concatenate([np.zeros((1,395)),rng.normal(0,.3,(8,395)),rng.normal(0,3,(8,395))]).astype(np.float32)
    with torch.no_grad():
        actual=policy.get_distribution(torch.from_numpy(sample).to(model.device)).distribution.mean.cpu().numpy()
    expected=reference_actor(weights,sample)
    maximum=float(np.max(np.abs(actual-expected)))
    if not np.isfinite(actual).all() or maximum>2e-4:raise ValueError(f'Imported actor differs from source reference: {maximum}')
    return dict(cases=len(sample),maximum_absolute_error=maximum,tolerance=2e-4,
                scope='deterministic normalized actor parity, not physics transfer or old training resume')


def bounded(config,name,default,lo,hi,integer=False):
    value=config.get(name,default)
    if integer and (isinstance(value,bool) or not isinstance(value,int)):raise ValueError(f'{name} must be an integer')
    if not isinstance(value,(int,float)) or not np.isfinite(value) or not lo<=value<=hi:raise ValueError(f'Invalid {name}')
    return int(value) if integer else float(value)


def parameters(config):
    p=dict(steps=bounded(config,'steps',4096,128,10000000,True),
           num_envs=bounded(config,'num_envs',2,1,32,True),
           n_steps=bounded(config,'n_steps',128,32,2048,True),
           batch_size=bounded(config,'batch_size',64,8,8192,True),
           n_epochs=bounded(config,'n_epochs',5,1,20,True),
           learning_rate=bounded(config,'learning_rate',3e-4,1e-6,1e-2),
           gamma=bounded(config,'gamma',.99,.8,.9999),
           gae_lambda=bounded(config,'gae_lambda',.95,.5,1.),
           clip_range=bounded(config,'clip_range',.2,.01,.5),
           ent_coef=bounded(config,'ent_coef',.005,0.,.1),
           checkpoint_every=bounded(config,'checkpoint_every',1024,128,10000000,True))
    if p['batch_size']>p['num_envs']*p['n_steps']:raise ValueError('PPO batch size exceeds collected rollout size')
    return p


def load_manifest(path):
    sidecar=path.with_suffix('.json')
    if not sidecar.is_file():raise ValueError('A portable policy requires its matching .json contract')
    manifest=json.loads(sidecar.read_text(encoding='utf-8'))
    require_physics_contract(manifest.get('physics_contract'),physics_contract('floating'),'floating')
    if manifest.get('contract')!=CONTRACT:raise ValueError('This checkpoint belongs to a different task/controller')
    return manifest


def run(config):
    out=Path(config['output']);out.mkdir(parents=True,exist_ok=True)
    if config['kind'] not in ('locomotion_train','locomotion_test','locomotion_import'):raise ValueError('Unknown locomotion job kind')
    train=config['kind']=='locomotion_train';importing=config['kind']=='locomotion_import'
    seed=bounded(config,'seed',42,0,2**32-1,True)
    execution=dict(execution_profile(config.get('device','auto'),torch=torch),precision='float32')
    torch.set_num_threads(2);torch.manual_seed(seed);np.random.seed(seed)
    atomic_json(out/'progress.json',dict(phase='preparing locomotion model',step=0,total=config.get('steps',4096)))
    atomic_json(out/'execution.json',dict(execution,physics_contract=physics_contract('floating'),learning_algorithm='stable-baselines3 PPO'))
    checkpoint=Path(config['checkpoint']).resolve(strict=True) if config.get('checkpoint') else None
    if importing and (checkpoint is None or checkpoint.suffix!='.safetensors'):
        raise ValueError('Actor import requires a .safetensors file and an explicit legacy profile; no training is performed')
    legacy=None;source=None
    if checkpoint and checkpoint.suffix=='.safetensors':
        original_sha=hashlib.sha256(checkpoint.read_bytes()).hexdigest()
        legacy,task=inspect_legacy(checkpoint,config.get('legacy_profile'))
        if hashlib.sha256(checkpoint.read_bytes()).hexdigest()!=original_sha:
            raise ValueError('Source actor changed while reading; retry from an immutable snapshot')
        source=dict(path=str(checkpoint),sha256=original_sha,
                    kind=config['legacy_profile'],resume='actor/normalizer warm start; new critic and optimizer',
                    transfer_validation='unvalidated cross-simulator import; actor parity does not establish task performance')
        if importing:
            provenance_path=checkpoint.with_name('provenance.json')
            provenance=dict(source_build_provenance_verified=False,
                            scope='Weights and actor conventions only; original training executable/physics is not verified')
            if provenance_path.is_file():
                document=json.loads(provenance_path.read_text(encoding='utf-8'))
                matches=[item for item in document.get('files',[]) if item.get('file')==checkpoint.name]
                if matches:
                    if len(matches)!=1 or matches[0].get('sha256')!=source['sha256']:
                        raise ValueError('Actor provenance SHA differs from the selected source weights')
                    provenance=dict(document)
            source.update(kind='legacy_actor_import',legacy_profile=config['legacy_profile'],
                          original_actor_contract=dict(observation_dim=395,history_frames=5,
                              actor_widths=[395,256,256,128,task['actions']],actions=task['actions'],
                              upper_feedback=task['upper_feedback'],arm_config=list(task['arm_config']),
                              normalization='Saved Welford mean/m2/count; clip5',
                              scope='Explicit legacy actor conventions only; original physics and rewards are not inferred'),
                          provenance=provenance,
                          resume='Conversion only: actor/normalizer copied, critic untrained, no optimizer update',
                          transfer_validation='Imported candidate awaiting independent Nexus quality evaluation')
        overrides=config.get('task',{})
        if any(k in overrides for k in ('actions','upper_feedback','arm_config')):
            raise ValueError('Legacy actor observation/action/arm contract cannot be overridden')
        task=validated_config(dict(task,**overrides))
    elif checkpoint:
        source=load_manifest(checkpoint);task=validated_config(source['task'])
        if config.get('task') and validated_config(config['task'])!=task:
            raise ValueError('Continuation task differs from the checkpoint; start a new experiment instead')
    else:
        if not train:raise ValueError('Choose a baseline or intermediate locomotion checkpoint')
        task=validated_config(config.get('task',{}))
    scene,assets=scene_fingerprint()
    if checkpoint and legacy is None and (source['model_sha256']!=scene or source['assets_sha256']!=assets):
        raise ValueError('Checkpoint scene/mesh revision differs from the current assembled robot')
    p=parameters(config)
    if checkpoint and legacy is None and train:
        # SB3 retains its saved rollout/optimizer hyperparameters. Only the requested
        # additional budget, env count and publication cadence may differ.
        previous=source['ppo']
        for name in ('n_steps','batch_size','n_epochs','learning_rate','gamma','gae_lambda','clip_range','ent_coef'):
            if name in config and p[name]!=previous[name]:raise ValueError(f'Continuation must preserve {name}')
            p[name]=previous[name]
        if p['batch_size']>p['num_envs']*p['n_steps']:raise ValueError('Continuation environment count is too small for the saved PPO batch size')
    count=p['num_envs'] if train else 1
    env=DummyVecEnv([lambda i=i:LocomotionEnv(task,seed+i) for i in range(count)])
    physics=env.envs[0].physics
    atomic_json(out/'execution.json',dict(execution,physics_contract=physics_contract('floating'),physics_engine=physics.identity,
        learning_algorithm='stable-baselines3 PPO',self_contacts='disabled by current Nexus Python URDF loader; no self-collision safety claim'))
    manifest=dict(contract=CONTRACT,model_sha256=scene,assets_sha256=assets,task=task,ppo=p,
                  controller_parameters=env.envs[0].controller_parameters(),
                  observation_dim=395,observation_layout='79 fields x 5 oldest-to-newest history; see locomotion_env.py',
                  actions=task['actions'],algorithm='stable-baselines3 PPO 2.7.1',physics_contract=physics_contract('floating'),physics_engine=physics.identity,
                  reward_semantics=dict(effort='Clipped native-PD demand estimate from final measured q/dq, not measured motor or solver force',comparison='Old MuJoCo/GOSIM reward scores are not directly comparable'),
                  self_contacts='disabled by current Nexus Python URDF loader; no self-collision safety claim',
                  execution=execution,seed=seed,source=source,
                  scope='flat assembled G1 velocity tracking; new physics/reward profile, not GOSIM benchmark equivalence',
                  normalization='fixed checkpoint mean/std with clip 5; identity mean/std for a fresh policy')
    if importing:
        manifest.update(inference_only=True,critic_state='untrained',learner_updates=0,
                        quality_status='unverified_actor_import',
                        import_warning='Actor conversion is not Nexus training, gait validation, or sim-to-real certification')
    elif train and checkpoint and legacy is None and source.get('inference_only'):
        manifest.update(inference_only=False,critic_state='initially untrained imported-checkpoint critic',
                        warm_start_warning='This explicit training job starts from an inference-only actor import; critic/optimizer had no training updates')
    if checkpoint and legacy is None:
        manifest['continuation']='Saved PPO weights and optimizer; reset environments and requested RNG seed, not exact trajectory resume'
    atomic_json(out/'locomotion-contract.json',manifest)
    try:
        if checkpoint and legacy is None and source.get('controller_parameters')!=manifest['controller_parameters']:
            raise ValueError('Checkpoint native-PD gains/effort limits differ from this locomotion controller')
        if checkpoint and legacy is None:
            model=PPO.load(str(checkpoint),env=env,device=execution['device'])
            if model.observation_space.shape!=(395,) or model.action_space.shape!=(task['actions'],):
                raise ValueError('Saved PPO dimensions disagree with the task contract')
            if not isinstance(model.policy.features_extractor,FrozenObservation):raise ValueError('Unexpected policy normalizer type')
            model.set_random_seed(seed)
        else:
            model=PPO('MlpPolicy',env,device=execution['device'],seed=seed,
                      n_steps=p['n_steps'],batch_size=p['batch_size'],n_epochs=p['n_epochs'],
                      learning_rate=p['learning_rate'],gamma=p['gamma'],gae_lambda=p['gae_lambda'],
                      clip_range=p['clip_range'],ent_coef=p['ent_coef'],verbose=0,
                      policy_kwargs=dict(net_arch=dict(pi=[256,256,128],vf=[512,256,128]),
                          activation_fn=nn.ELU,features_extractor_class=FrozenObservation,log_std_init=-.7))
            if legacy is not None:atomic_json(out/'actor-import-parity.json',import_actor(model,legacy))
        if importing:
            save_checkpoint(model,out,'policy',manifest,True)
            atomic_json(out/'progress.json',dict(phase='imported actor; independent quality evaluation required',step=0,total=0,
                learner_updates=0,inference_only=True,critic_state='untrained'))
        elif train:train_model(model,env,out,manifest,p)
        else:evaluate_model(model,task,out,config,seed,manifest)
    finally:env.close()


def save_checkpoint(model,out,name,manifest,final):
    pending=out/f'{name}.pending.zip';target=out/f'{name}.zip'
    model.save(pending)
    for attempt in range(20):
        try:pending.replace(target);break
        except PermissionError:
            if attempt==19:raise
            time.sleep(min(.01*(attempt+1),.1))
    metadata=dict(manifest,training_step=model.num_timesteps)
    atomic_json(target.with_suffix('.json'),metadata)
    atomic_json(out/'checkpoint.json',dict(directory=str(out.resolve()),relative_directory='.',
                                         artifact=target.name,training_step=model.num_timesteps,final=final))


def train_model(model,env,out,manifest,p):
    initial=model.num_timesteps;started=time.monotonic();next_checkpoint=initial+p['checkpoint_every']
    class Progress(BaseCallback):
        def _on_step(self):
            nonlocal next_checkpoint
            if self.n_calls%8==0:
                atomic_json(out/'progress.json',dict(phase='locomotion training',step=self.num_timesteps-initial,
                    total=p['steps'],lifetime_steps=self.num_timesteps,elapsed=time.monotonic()-started,
                    mean_reward=float(np.mean(self.locals['rewards']))))
            if self.num_timesteps>=next_checkpoint:
                save_checkpoint(model,out,'intermediate',manifest,False);next_checkpoint+=p['checkpoint_every']
            return not (out/'cancel').exists()
    model.learn(total_timesteps=p['steps'],callback=Progress(),reset_num_timesteps=False)
    save_checkpoint(model,out,'policy',manifest,True)
    atomic_json(out/'progress.json',dict(phase='cancelled' if (out/'cancel').exists() else 'completed',
        step=model.num_timesteps-initial,total=p['steps'],lifetime_steps=model.num_timesteps,elapsed=time.monotonic()-started))


def evaluation_protocol(config, task, episodes):
    """Evaluation commands/horizon never mutate the saved training task."""
    cases=config.get('evaluation_cases')
    if cases is None:
        return [dict(name='checkpoint_task',command=None,seconds=task['episode_seconds'])]
    if not isinstance(cases,list) or not 1<=len(cases)<=32 or len(cases)*episodes>1000:
        raise ValueError('Expected 1..32 evaluation cases and at most 1000 episodes')
    result=[]
    for index,case in enumerate(cases):
        if not isinstance(case,dict):raise ValueError('Evaluation case must be an object')
        command=np.asarray(case.get('command',task['command']),dtype=float)
        if command.shape!=(3,) or not np.isfinite(command).all() or (np.abs(command)>2.).any():
            raise ValueError('Evaluation command requires three finite values within +/-2')
        name=case.get('name',f'case_{index+1}')
        if not isinstance(name,str) or not name.strip() or len(name)>100:raise ValueError('Invalid evaluation case name')
        seconds=bounded(case,'seconds',task['episode_seconds'],.2,60.)
        result.append(dict(name=name,command=command.tolist(),seconds=seconds))
    return result


def measured_quality(samples, command, survived, duration, initial_position, initial_yaw, quality):
    """Tracking quality only. Contacts/running/dynamic stability need other evidence."""
    thresholds=dict(planar_rmse=bounded(quality,'planar_rmse',.15,.01,1.),
                    yaw_rmse=bounded(quality,'yaw_rmse',.15,.01,1.),
                    minimum_seconds=bounded(quality,'minimum_seconds',10.,1.,60.),
                    stationary_drift=bounded(quality,'stationary_drift',.25,.01,2.),
                    tilt_degrees=bounded(quality,'tilt_degrees',30.,5.,60.))
    if not samples:
        return dict(motion_tracking_pass=False,gait_certified=False,failure_reasons=['no_measured_steps'],thresholds=thresholds)
    command=np.asarray(command,dtype=float);vel=np.asarray([s['body_velocity'] for s in samples])
    planar=float(np.sqrt(np.mean(np.sum((vel[:,3:5]-command[:2])**2,axis=1))))
    yaw=float(np.sqrt(np.mean((vel[:,2]-command[2])**2)))
    displacement=np.asarray(samples[-1]['pelvis_position'])-np.asarray(initial_position)
    c,s=np.cos(initial_yaw),np.sin(initial_yaw)
    local_xy=np.array([[c,s],[-s,c]])@displacement[:2]
    speed=float(np.linalg.norm(command[:2]));progress=float(local_xy@command[:2]/speed) if speed>1e-8 else None
    tilt=float(max(s['tilt_degrees'] for s in samples));reasons=[]
    # Keep raw angular-rate error visible: gait oscillation and cumulative
    # heading drift are different phenomena. A fixed one-second moving mean
    # is diagnostic only and never silently relaxes the raw acceptance gate.
    window=min(50,len(samples))
    yaw_smoothed=np.convolve(vel[:,2],np.ones(window)/window,mode='valid')
    headings=np.unwrap(np.asarray([initial_yaw]+[sample.get('pelvis_yaw',initial_yaw) for sample in samples]))[1:]
    heading_errors=headings-(initial_yaw+command[2]*np.arange(1,len(samples)+1)*.02)
    if not survived:reasons.append('did_not_survive')
    if duration+1e-8<thresholds['minimum_seconds']:reasons.append('insufficient_duration')
    if planar>thresholds['planar_rmse']:reasons.append('planar_velocity_error')
    if yaw>thresholds['yaw_rmse']:reasons.append('yaw_rate_error')
    if tilt>thresholds['tilt_degrees']:reasons.append('excessive_tilt')
    if speed<.01 and float(np.linalg.norm(displacement[:2]))>thresholds['stationary_drift']:reasons.append('stationary_drift')
    # A straight-command policy cannot pass by shuffling in place. Curving
    # commands need path/heading tracking rather than a straight-line gate.
    if speed>=.05 and abs(command[2])<.05 and progress<speed*duration*.5:reasons.append('insufficient_forward_progress')
    saturation=[s['pd_saturation_fraction'] for s in samples if s.get('pd_saturation_fraction') is not None]
    return dict(motion_tracking_pass=not reasons,gait_certified=False,failure_reasons=reasons,thresholds=thresholds,
                planar_velocity_rmse_m_s=planar,yaw_rate_rmse_rad_s=yaw,mean_body_velocity=vel.mean(axis=0).tolist(),
                yaw_rate_1s_mean_rmse_rad_s=float(np.sqrt(np.mean((yaw_smoothed-command[2])**2))),
                heading_tracking_rmse_rad=float(np.sqrt(np.mean(heading_errors**2))),
                final_heading_error_rad=float(heading_errors[-1]),
                world_displacement_xyz_m=displacement.tolist(),initial_body_displacement_xy_m=local_xy.tolist(),
                progress_along_command_m=progress,minimum_pelvis_height_m=float(min(s['pelvis_height'] for s in samples)),
                maximum_tilt_degrees=tilt,mean_pd_saturation_fraction=float(np.mean(saturation)) if saturation else None,
                pd_effort_semantics='Native-PD demand estimate, not measured motor force' if saturation else 'Not recorded by this backend',
                gait_scope='Velocity/heading tracking only; this gate does not certify stepping, running or push recovery')


def contact_summary(samples):
    valid=[s for s in samples if s.get('available') and all(side in s.get('feet',{}) for side in ('left','right'))]
    result=dict(available=bool(valid),requested_samples=len(samples),valid_samples=len(valid),sample_period_seconds=.1,
                scope='Sparse last-physics-substep impulses; airborne sample fraction is not continuous flight timing or running certification')
    if valid:
        result.update(left_contact_samples=sum(s['feet']['left']['in_contact'] for s in valid),
                      right_contact_samples=sum(s['feet']['right']['in_contact'] for s in valid),
                      both_airborne_samples=sum(not s['feet']['left']['in_contact'] and not s['feet']['right']['in_contact'] for s in valid),
                      double_support_samples=sum(s['feet']['left']['static_support_contact'] and s['feet']['right']['static_support_contact'] for s in valid),
                      maximum_last_substep_normal_impulse_ns={side:max(s['feet'][side]['normal_impulse'] for s in valid) for side in ('left','right')})
    return result


def evaluate_model(model,task,out,config,seed,manifest):
    episodes=bounded(config,'episodes',5,1,100,True);results=[]
    cases=evaluation_protocol(config,task,episodes)
    quality=config.get('quality',{})
    if not isinstance(quality,dict):raise ValueError('Quality thresholds must be an object')
    # Validate thresholds before creating physics or writing partial reports.
    measured_quality([],task['command'],False,0.,[0.,0.,0.],0.,quality)
    total=len(cases)*episodes
    for case in cases:
        if (out/'cancel').exists():break
        evaluation_task=validated_config(dict(task,episode_seconds=case['seconds']))
        env=LocomotionEnv(evaluation_task,seed)
        try:
            for index in range(episodes):
                if (out/'cancel').exists():break
                options={'command':case['command']} if case['command'] is not None else None
                observation,_=env.reset(seed=seed+index,options=options)
                trajectory=[env.snapshot()];errors=[];samples=[];contacts=[];returns=0.;info={};fallen=False
                initial=np.asarray(env.physics.transforms['pelvis']);initial_position=initial[:3,3].copy()
                initial_yaw=float(np.arctan2(initial[1,0],initial[0,0]))
                while True:
                    if (out/'cancel').exists():break
                    action,_=model.predict(observation,deterministic=True)
                    observation,reward,fallen,timeout,info=env.step(action)
                    returns+=reward;errors.append(info['tracking_error']);samples.append(info)
                    if env.count%5==0 or fallen or timeout:
                        trajectory.append(env.snapshot())
                        if config.get('diagnostic_contacts') and hasattr(env.physics,'diagnostic_contacts'):
                            contacts.append(env.physics.diagnostic_contacts())
                    if fallen or timeout:break
                completed=bool(errors and not (out/'cancel').exists())
                rmse=float(np.sqrt(np.mean(np.square(errors)))) if errors else None
                survived=completed and not fallen;duration=env.count*task['dt']
                metrics=measured_quality(samples,env.command,survived,duration,initial_position,initial_yaw,quality)
                result=dict(episode=len(results),case=case['name'],case_seed=index,seed=seed+index,command=env.command.tolist(),survived=survived,
                    success=bool(survived and rmse<=task['tracking_tolerance']),tracking_rmse=rmse,
                    duration=duration,terminal_reason=env.last_reason,return_=returns,
                    displacement=info.get('displacement',0.),steps=env.count,quality=metrics,
                    contact_diagnostics=dict(requested=bool(config.get('diagnostic_contacts')),samples=contacts,
                        available=contact_summary(contacts)['available'],summary=contact_summary(contacts),
                        scope='Sparse last-substep impulse readback; cannot certify continuous flight intervals'))
                results.append(result)
                atomic_json(out/f'rollout-{len(results)-1:03d}.json',trajectory)
                atomic_json(out/'progress.json',dict(phase='locomotion evaluation',episodes=len(results),total=total))
        finally:env.close()
    quality_summary=dict(motion_tracking_pass_rate=float(np.mean([r['quality']['motion_tracking_pass'] for r in results])) if results else None,
        duration_eligible_episodes=sum(r['duration']>=quality.get('minimum_seconds',10.) for r in results),
        tracking_passed_episodes=sum(r['quality']['motion_tracking_pass'] for r in results),total_episodes=len(results),
        gait_certified=False,scope='Separate measured tracking gate; historical planar success is retained for comparison',
        contact_diagnostic_episodes=sum(r['contact_diagnostics']['available'] for r in results))
    atomic_json(out/'evaluation.json',dict(contract=CONTRACT,base_mode='floating',results=results,
        physics_contract=manifest['physics_contract'],physics_engine=manifest['physics_engine'],
        reward_semantics=manifest['reward_semantics'],self_contacts=manifest['self_contacts'],
        success_rate=float(np.mean([r['success'] for r in results])) if results else None,
        survival_rate=float(np.mean([r['survived'] for r in results])) if results else None,
        success_definition=f'Historical gate: survive full episode and planar velocity RMSE <= {task["tracking_tolerance"]} m/s; excludes yaw/gait quality',
        quality_summary=quality_summary,evaluation_protocol=dict(cases=cases,seeds=[seed+i for i in range(episodes)],quality=quality),
        observation_mode='Recorded measured state playback; not live physics or policy control',source=manifest['source']))

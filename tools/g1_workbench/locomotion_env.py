"""Flat-ground G1 locomotion adapter over the assembled Dimforge Nexus robot.

Observation/controller conventions follow Nexus tools/training/g1_env.py and
GOSIM's velocity_flat.rs / arm_control.rs. This is a new simulation/learning
profile, not a bit-identical recreation of GOSIM physics or rewards. Native
Nexus PD replaces the old explicit torque loop; old evaluation scores do not
carry over. The effort penalty is a PD demand estimate, not solver feedback.
"""
import hashlib
import json
from pathlib import Path

import gymnasium as gym
from gymnasium import spaces
import numpy as np

from assets import ASSETS
from nexus_model import model_contract, home_position
from physics_contract import physics_contract
from locomotion_templates import task_templates

CONTRACT = 'dorobot.g1-flat-locomotion.v2'
LEGS = [f'{side}_{part}_joint' for side in ('left', 'right') for part in
        ('hip_pitch', 'hip_roll', 'hip_yaw', 'knee', 'ankle_pitch', 'ankle_roll')]
ARMS = [f'{side}_{part}_joint' for side in ('left', 'right') for part in
        ('shoulder_pitch', 'shoulder_roll', 'elbow')]
UPPER = ['waist_yaw_joint', 'waist_roll_joint', 'waist_pitch_joint'] + [
    f'{side}_{part}_joint' for side in ('left', 'right') for part in
    ('shoulder_pitch', 'shoulder_roll', 'shoulder_yaw', 'elbow', 'wrist_roll')]
DEFAULT_LEGS = np.array([-.1, 0., 0., .3, -.2, 0.]*2)
CAMERAS = ('head', 'left_wrist', 'right_wrist')


def validated_config(config):
    result = dict(actions=18, upper_feedback='actual', arm_config=[2., .2, .35, 1., .15],
                  action_scale=.5, dt=.02, timestep=.0025, episode_seconds=10.,
                  command=[.3, 0., 0.], command_jitter=[.1, .05, .1],
                  fall_height=.45, max_tilt_degrees=70., tracking_tolerance=.25,
                  reward=dict(velocity=2., yaw=.5, upright=.5, posture=.1,
                              effort=.01, action_rate=.01, fall=5.))
    unknown = set(config)-set(result)
    if unknown: raise ValueError(f'Unknown locomotion task fields: {sorted(unknown)}')
    result.update(config)
    if result['actions'] not in (12, 18): raise ValueError('Locomotion requires 12 or 18 actions')
    if result['upper_feedback'] not in ('actual', 'targets'): raise ValueError('Unknown upper-body feedback contract')
    arm = np.asarray(result['arm_config'], dtype=float)
    low, high = np.array([2., -.2, 0., .5, 0.]), np.array([2., .6, .6, 1.28, .3])
    if arm.shape!=(5,) or not np.isfinite(arm).all() or (arm<low).any() or (arm>high).any():
        raise ValueError('Expected bounded GOSIM v2 arm configuration [2,pitch,roll,elbow,scale]')
    for name, lo, hi in [('action_scale', .05, 1.), ('episode_seconds', .2, 60.),
                         ('fall_height', .2, .7), ('max_tilt_degrees', 20., 85.),
                         ('tracking_tolerance', .01, 1.)]:
        value=float(result[name])
        if not np.isfinite(value) or not lo<=value<=hi: raise ValueError(f'Invalid {name}')
        result[name]=value
    if result['dt']!=.02 or result['timestep']!=.0025: raise ValueError('This contract requires 50 Hz control / 400 Hz physics')
    for name in ('command', 'command_jitter'):
        value=np.asarray(result[name], dtype=float)
        if value.shape!=(3,) or not np.isfinite(value).all() or (np.abs(value)>1.).any(): raise ValueError(f'Invalid {name}')
        if name=='command_jitter' and (value<0).any(): raise ValueError('Command jitter must be nonnegative')
        result[name]=value.tolist()
    weights=result['reward']
    if set(weights)!=set(('velocity','yaw','upright','posture','effort','action_rate','fall')):
        raise ValueError('Reward terms must retain their explicit names')
    if not all(isinstance(v,(float,int)) and np.isfinite(v) and 0<=v<=100 for v in weights.values()):
        raise ValueError('Invalid reward coefficient')
    return result


def scene_fingerprint():
    """Nexus URDF/mesh/controller identity, never an old MJCF identity."""
    contract,digest=model_contract('floating')
    assets=hashlib.sha256(json.dumps(contract['assets'],sort_keys=True,separators=(',',':')).encode()).hexdigest()
    return digest,assets


class LocomotionEnv(gym.Env):
    metadata={'render_modes':[]}

    def __init__(self, config=None, seed=42, *, physics_factory=None,environment=None):
        self.config=validated_config(config or {})
        if physics_factory is None:
            from nexus_physics import NexusPhysics
            physics_factory=NexusPhysics
        from environment_catalog import load_environment,environment_contract
        self.environment=load_environment('flat') if environment is None else environment
        self.environment_contract=environment_contract(self.environment)
        self.physics=physics_factory(base_mode='floating',timestep=self.config['timestep'],environment=self.environment) if self.environment['id']!='flat' else physics_factory(base_mode='floating',timestep=self.config['timestep'])
        self.digest=self.physics.digest;self.names=list(self.physics.names)
        self.ranges=np.asarray(self.physics.ranges,dtype=float)
        self.physics_contract=physics_contract('floating')
        self.leg_ids=np.array([self.names.index(n) for n in LEGS])
        self.upper_ids=np.array([self.names.index(n) for n in UPPER])
        self.arm_ids=np.array([self.names.index(n) for n in ARMS])
        self.kp=[]; self.kd=[]; self.effort=[]
        for n in self.names:
            if 'knee' in n: gains=(200.,5.,139.)
            elif 'hip' in n:gains=(100.,2.5,88.)
            elif 'ankle' in n:gains=(40.,2.,50.)
            elif 'waist_yaw' in n:gains=(300.,5.,88.)
            elif 'waist' in n:gains=(300.,5.,50.)
            elif 'shoulder_pitch' in n:gains=(90.,2.,25.)
            elif 'shoulder_roll' in n:gains=(60.,1.,25.)
            elif 'shoulder' in n:gains=(20.,.4,25.)
            elif 'elbow' in n:gains=(60.,1.,25.)
            elif 'wrist' in n:gains=(4.,.2,25.)
            elif 'finger' in n:gains=(100.,1.,20.)
            else:raise ValueError(f'No explicit PD rule for {n}')
            kp,kd,effort=gains; self.kp.append(kp);self.kd.append(kd);self.effort.append(effort)
        self.kp,self.kd,self.effort=map(np.asarray,(self.kp,self.kd,self.effort))
        self.physics.set_gains(self.kp,self.kd,self.effort)
        self.action_space=spaces.Box(-20.,20.,shape=(self.config['actions'],),dtype=np.float32)
        self.observation_space=spaces.Box(-np.inf,np.inf,shape=(395,),dtype=np.float32)
        self.initial_seed=seed; self.seed_counter=0
        self.reset(seed=seed)

    def reset(self, *, seed=None, options=None):
        super().reset(seed=seed)
        self.targets=np.array([home_position(n) for n in self.names])
        self.targets[self.leg_ids]=DEFAULT_LEGS
        _,pitch,roll,elbow,_=self.config['arm_config']
        for i,n in enumerate(self.names):
            if 'shoulder_pitch' in n:self.targets[i]=pitch
            elif 'shoulder_roll' in n:self.targets[i]=roll if n.startswith('left') else -roll
            elif 'elbow' in n:self.targets[i]=elbow
        yaw=float(self.np_random.uniform(-.1,.1))
        self.physics.reset(joint_positions=dict(zip(self.names,self.targets.tolist())),base_yaw=yaw)
        self.count=0; self.phase=0.; self.actions=[np.zeros(self.config['actions']),np.zeros(self.config['actions'])]
        self.previous_q=np.array(self.physics.positions,copy=True);self.previous_upper=self.targets[self.upper_ids].copy()
        self.history=[];self.last_reward={}; self.last_terminal=False; self.last_reason=''
        self.command=np.asarray((options or {}).get('command',self.config['command']),dtype=float)
        if not options or 'command' not in options:
            jitter=np.asarray(self.config['command_jitter']);self.command=self.command+self.np_random.uniform(-jitter,jitter)
        if self.command.shape!=(3,) or not np.isfinite(self.command).all():raise ValueError('Expected finite velocity command')
        self.base_start=np.asarray(self.physics.transforms['pelvis'])[:3,3].copy()
        self.observation=self._observe()
        return self.observation.copy(),{}

    def _observe(self):
        c=self.config; q=np.asarray(self.physics.positions);frame=np.zeros(79)
        frame[:12]=self.actions[0][:12] if self.count>=2 else 0.
        frame[12:15]=self.command
        frame[16:28]=q[self.leg_ids]-DEFAULT_LEGS
        frame[28:40]=(q[self.leg_ids]-self.previous_q[self.leg_ids])/c['dt'] if self.count else 0.
        rotation=np.asarray(self.physics.transforms['pelvis'])[:3,:3]
        frame[40:43]=rotation.T@[0.,0.,-1.]
        speed=float(np.linalg.norm(self.command))
        if speed>=.1:
            period=max(.4,.8+(.55-.8)*max(0.,(min(speed,.5)-.1)/.4))
            self.phase=(max(0,self.count-1)*c['dt']/period)%1.
        frame[43:45]=[np.sin(2*np.pi*self.phase),np.cos(2*np.pi*self.phase)]
        frame[45:48]=rotation.T@np.asarray(self.physics.angular_velocities['pelvis'])
        # Flat task: all five step-cue fields remain zero/invalid.
        upper=q[self.upper_ids] if c['upper_feedback']=='actual' else self.targets[self.upper_ids]
        previous=self.previous_q[self.upper_ids] if c['upper_feedback']=='actual' else self.previous_upper
        frame[53:66]=upper
        delta=(upper-previous+np.pi)%(2*np.pi)-np.pi if c['upper_feedback']=='actual' else upper-previous
        frame[66:79]=delta/c['dt'] if self.count else 0.
        self.history=[frame.copy() for _ in range(5)] if not self.history else self.history[1:]+[frame]
        return np.concatenate(self.history).astype(np.float32)

    def velocity(self):
        rotation=np.asarray(self.physics.transforms['pelvis'])[:3,:3]
        return np.concatenate([rotation.T@np.asarray(self.physics.angular_velocities['pelvis']),
                               rotation.T@np.asarray(self.physics.linear_velocities['pelvis'])])

    def controller_parameters(self):
        return dict(joint_names=list(self.names),kp=self.kp.tolist(),kd=self.kd.tolist(),effort=self.effort.tolist())

    def step(self, action):
        c=self.config;action=np.asarray(action,dtype=float)
        if action.shape!=(c['actions'],) or not np.isfinite(action).all():raise ValueError('Invalid locomotion action')
        previous_action=self.actions[-1].copy();self.previous_q=np.array(self.physics.positions,copy=True)
        self.previous_upper=self.targets[self.upper_ids].copy()
        self.targets[self.leg_ids]=DEFAULT_LEGS+c['action_scale']*action[:12]
        if c['actions']==18:
            _,pitch,roll,elbow,scale=c['arm_config']
            self.targets[self.arm_ids]=np.array([pitch,roll,elbow,pitch,-roll,elbow])+scale*np.clip(action[12:],-1.,1.)
        self.targets=np.clip(self.targets,self.ranges[:,0],self.ranges[:,1])
        self.physics.command(dict(zip(self.names,self.targets.tolist())))
        self.physics.step(c['dt'])
        q=np.asarray(self.physics.positions);velocity_q=np.asarray(self.physics.velocities)
        if not np.isfinite(q).all() or not np.isfinite(velocity_q).all():raise RuntimeError('Nonfinite locomotion state')
        torque_demand=np.clip(self.kp*(self.targets-q)-self.kd*velocity_q,-self.effort,self.effort)
        self.count+=1
        self.actions=[self.actions[-1],action.copy()]
        pelvis=np.asarray(self.physics.transforms['pelvis'])
        velocity=self.velocity();upright=float(pelvis[2,2])
        fallen=bool(pelvis[2,3]<c['fall_height'] or upright<np.cos(np.radians(c['max_tilt_degrees'])))
        timeout=self.count*c['dt']>=c['episode_seconds']
        terms=dict(velocity=float(np.exp(-np.sum((velocity[3:5]-self.command[:2])**2)/.25)),
                   yaw=float(np.exp(-(velocity[2]-self.command[2])**2/.25)),upright=max(0.,upright),
                   posture=-float(np.mean((q[self.leg_ids]-DEFAULT_LEGS)**2)),
                   effort=-float(np.mean((torque_demand/self.effort)**2)),
                   action_rate=-float(np.mean((action-previous_action)**2)),fall=-float(fallen))
        self.last_reward={k:float(v*c['reward'][k]) for k,v in terms.items()}
        self.last_terminal=fallen or timeout;self.last_reason='fall' if fallen else 'episode limit' if timeout else ''
        self.observation=self._observe()
        error=float(np.linalg.norm(velocity[3:5]-self.command[:2]))
        return self.observation.copy(),sum(self.last_reward.values()),fallen,timeout,dict(
            fallen=fallen,tracking_error=error,body_velocity=velocity.tolist(),reward_terms=self.last_reward,
            pelvis_position=pelvis[:3,3].tolist(),pelvis_yaw=float(np.arctan2(pelvis[1,0],pelvis[0,0])),
            pelvis_height=float(pelvis[2,3]),tilt_degrees=float(np.degrees(np.arccos(np.clip(upright,-1.,1.)))),
            pd_saturation_fraction=float(np.mean(np.abs(torque_demand)>=self.effort*.999)),
            pd_effort_semantics='Clipped native-PD demand estimate, not measured motor or solver force',
            displacement=float(np.linalg.norm(pelvis[:2,3]-self.base_start[:2])))

    def snapshot(self):
        transforms={name:np.asarray(matrix).tolist() for name,matrix in self.physics.transforms.items()}
        return dict(schema='dorobot.g1-runtime.v1',model_sha256=self.digest,base_mode='floating',
                    physics_contract=self.physics_contract,physics_engine=self.physics.identity,
                    environment_contract=dict(self.environment_contract),
                    world_from_objects={key:value.tolist() for key,value in getattr(self.physics,'world_from_objects',{}).items()},
                    sim_time=float(self.physics.time),sequence=self.count,joint_names=self.names,
                    joint_positions=np.asarray(self.physics.positions).tolist(),commanded_positions=self.targets.tolist(),
                    world_from_links=transforms,world_from_optical={n:transforms[f'{n}_camera_optical'] for n in CAMERAS},
                    policy_action=self.actions[-1].tolist(),observation=self.observation.tolist(),
                    command=self.command.tolist(),terminal=self.last_terminal,terminal_reason=self.last_reason,
                    reward_terms=self.last_reward,body_velocity=self.velocity().tolist(),
                    source='measured locomotion rollout; snapshot replay is not live control')

    def close(self): self.physics.close()

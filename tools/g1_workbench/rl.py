"""Portable PPO reach task. Explicitly distinct from the legacy GOSIM locomotion contract."""
import json
from pathlib import Path
import gymnasium as gym
from gymnasium import spaces
import numpy as np
from simulation import Simulation
from dataset import atomic_json
from devices import execution_profile
from physics_contract import physics_contract, require_physics_contract

CONTRACT='dorobot.g1-reach-ppo.v2'


class ReachEnv(gym.Env):
    metadata={'render_modes':[]}
    def __init__(self):
        self.sim=Simulation(render=False)
        self.action_space=spaces.Box(-1,1,shape=(7,),dtype=np.float32)
        self.observation_space=spaces.Box(-np.inf,np.inf,shape=(23,),dtype=np.float32)
        self.steps=0

    def observation(self):
        q=self.sim.observation()[:7]
        vel=np.asarray(self.sim.physics.velocities)[self.sim.action_ids[:7]]
        pose=np.array(self.sim.pose('left')['position']); target=np.array(self.sim.target['position'])
        return np.concatenate([q,vel,pose,target,target-pose]).astype(np.float32)

    def reset(self,seed=None,options=None):
        super().reset(seed=seed); self.sim.reset(); self.steps=0
        home=np.array(self.sim.pose('left')['position'])
        target=home+self.np_random.uniform([.03,-.035,.025],[.10,.035,.12])
        self.sim.target=dict(side='left',position=target.tolist())
        return self.observation(),{}

    def step(self,action):
        ids=self.sim.action_ids[:7]; current=np.asarray(self.sim.physics.commanded)[ids]
        ranges=np.asarray(self.sim.physics.ranges)[ids]
        action=np.asarray(action,dtype=float)
        if action.shape!=(7,) or not np.isfinite(action).all():raise ValueError('Reach action must contain seven finite joint deltas')
        targets=np.clip(current+np.clip(action,-1,1)*.04,ranges[:,0],ranges[:,1])
        self.sim.command(dict(zip([self.sim.names[i] for i in ids],targets.tolist())))
        self.sim.step(.1); self.steps+=1
        distance=float(np.linalg.norm(np.array(self.sim.pose('left')['position'])-self.sim.target['position']))
        success=distance<.025
        reward=-distance-.002*float(np.sum(np.square(action)))+float(success)
        return self.observation(),reward,success,self.steps>=100,dict(distance=distance,success=success)

    def close(self): self.sim.close()


def run(config):
    import torch
    from stable_baselines3 import PPO
    from stable_baselines3.common.callbacks import BaseCallback
    out=Path(config['output']);out.mkdir(parents=True,exist_ok=True)
    if config['kind'] not in ('rl_train','rl_test'):raise ValueError('Unknown reach job kind')
    seed=config.get('seed',42)
    if type(seed)!=int or not 0<=seed<2**32:raise ValueError('seed must be an integer in 0..2**32-1')
    execution=dict(execution_profile(config.get('device','auto'),torch=torch),precision='float32',physics_contract=physics_contract(),learning_algorithm='stable-baselines3 PPO')
    atomic_json(out/'execution.json',execution);torch.set_num_threads(2)
    env=ReachEnv()
    execution['physics_engine']=env.sim.physics.identity
    atomic_json(out/'execution.json',execution)
    try:return _run(config,env,execution,out,seed,PPO,BaseCallback)
    finally:env.close()


def _run(config,env,execution,out,seed,PPO,BaseCallback):
    checkpoint=config.get('checkpoint')
    if checkpoint:
        path=Path(checkpoint).resolve()
        manifest=json.loads(path.with_suffix('.json').read_text(encoding='utf-8'))
        require_physics_contract(manifest.get('physics_contract'),physics_contract())
        if manifest['contract']!=CONTRACT or manifest['model_sha256']!=env.sim.digest: raise ValueError('Checkpoint task/model contract mismatch')
        model=PPO.load(str(path),env=env,device=execution['device'])
    else:
        if config['kind']=='rl_test': raise ValueError('Select a trained PPO checkpoint')
        model=PPO('MlpPolicy',env,device=execution['device'],seed=seed,n_steps=128,batch_size=64,n_epochs=5,verbose=1)
    metadata=dict(contract=CONTRACT,model_sha256=env.sim.digest,physics_contract=physics_contract(),physics_engine=env.sim.physics.identity,algorithm='stable-baselines3 PPO',seed=seed,
                  scope='fixed-base left-arm reach; not GOSIM locomotion',observation_dim=23,action_dim=7,execution=execution)
    def save(name,final):
        pending=out/f'{name}.pending.zip';target=out/f'{name}.zip'
        model.save(pending);pending.replace(target)
        atomic_json(target.with_suffix('.json'),dict(metadata,training_step=model.num_timesteps))
        atomic_json(out/'checkpoint.json',dict(schema='dorobot.g1-checkpoint.v1',directory=str(out.resolve()),
            relative_directory='.',artifact=target.name,training_step=model.num_timesteps,final=final))
    if config['kind']=='rl_train':
        steps=config.get('steps',4096)
        if type(steps)!=int or not 128<=steps<=10000000: raise ValueError('steps must be an integer between 128 and 10000000')
        initial_steps=model.num_timesteps
        class Progress(BaseCallback):
            def _on_step(self):
                if self.num_timesteps%128==0:
                    atomic_json(out/'progress.json',dict(phase='training',step=self.num_timesteps-initial_steps,total=steps,lifetime_steps=self.num_timesteps))
                if self.num_timesteps%1024==0:
                    save('intermediate',False)
                return not (out/'cancel').exists()
        model.learn(total_timesteps=steps,callback=Progress(),reset_num_timesteps=False)
        save('policy',True)
        atomic_json(out/'progress.json',dict(phase='cancelled' if (out/'cancel').exists() else 'completed',step=model.num_timesteps-initial_steps,total=steps,lifetime_steps=model.num_timesteps))
        atomic_json(out/'training-summary.json',dict(requested_steps=steps,completed_steps=model.num_timesteps-initial_steps,
            training_step=model.num_timesteps,checkpoint=str((out/'policy.zip').resolve()),cancelled=(out/'cancel').exists(),execution=execution,
            continuation='Saved PPO weights/optimizer; reset environments, not exact trajectory resume'))
    else:
        count=config.get('episodes',10)
        if type(count)!=int or not 1<=count<=1000: raise ValueError('episodes must be an integer in 1..1000')
        results=[]
        for index in range(count):
            if (out/'cancel').exists(): break
            obs,_=env.reset(seed=seed+index); trajectory=[]; reward_sum=0
            info=dict(distance=float(np.linalg.norm(obs[-3:])),success=False)
            for _ in range(100):
                if (out/'cancel').exists():break
                action,_=model.predict(obs,deterministic=True)
                obs,reward,done,truncated,info=env.step(action); reward_sum+=reward
                trajectory.append(dict(**env.sim.state(),policy_action=action.tolist()))
                if done or truncated: break
            results.append(dict(seed=seed+index,return_=reward_sum,**info,steps=len(trajectory)))
            atomic_json(out/f'rollout-{index:03d}.json',trajectory)
            atomic_json(out/'progress.json',dict(phase='evaluation',episodes=index+1,total=count))
        atomic_json(out/'evaluation.json',dict(contract=CONTRACT,results=results,physics_contract=metadata['physics_contract'],physics_engine=metadata['physics_engine'],
            success_definition='Fixed-base left-arm reach: final TCP distance < 0.025 m within 100 steps',
            success_rate=float(np.mean([r['success'] for r in results])) if results else None))

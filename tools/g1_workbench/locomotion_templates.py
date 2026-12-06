"""Pure recipe metadata for runtime-only installations; no learning imports."""

def task_templates(*,straight_promotion=None,stand_promotion=None):
    """Executable recipe metadata, never a claim that a trained model passes it.

    Overrides deliberately omit legacy-owned action/arm/observation fields.
    Each launch records these independent reward settings in its own contract.
    """
    reward=dict(velocity=2.,yaw=2.,upright=.5,posture=.1,effort=.01,action_rate=.01,fall=5.)
    definitions=[
        ('rl-standing','Standing','站立',[0.,0.,0.],[0.,0.,0.],
         [('standing',[0.,0.,0.])]),
        ('rl-velocity','Flat velocity tracking','平地速度跟随',[.3,0.,0.],[.2,.1,.25],
         [('forward_slow',[.3,0.,0.]),('forward',[.6,0.,0.]),('backward',[-.2,0.,0.]),
          ('left',[0.,.2,0.]),('right',[0.,-.2,0.])]),
        ('rl-turning','In-place turning','原地转向',[0.,0.,.5],[.02,.02,0.],
         [('turn_left',[0.,0.,.5]),('turn_right',[0.,0.,-.5])])]
    result=[]
    for key,title,zh,command,jitter,cases in definitions:
        task=dict(episode_seconds=20.,command=command,command_jitter=jitter,reward=dict(reward))
        result.append(dict(id=key,family='rl',title=title,label_en=title,label_zh=zh,available=True,
            trained_model_available=False,reason='',task=task,
            evaluation_cases=[dict(name=name,command=cmd,seconds=20.) for name,cmd in cases],
            scope='Independent candidate recipe; requires measured multi-seed qualification, not a certified baseline'))
    result.append(dict(id='rl-acceleration-running',family='rl',title='Acceleration and running',
        label_en='Acceleration and running',label_zh='加速与跑步',available=False,trained_model_available=False,
        reason='The v2 task has no within-episode command ramp, training commands are limited to 1 m/s, and sparse contacts cannot certify flight timing.',
        task=None,evaluation_cases=[],scope='Planned contract extension; no running policy is claimed'))
    for recipe in result:
        recipe['config']=dict(steps=10000,num_envs=1,n_steps=256,batch_size=64,n_epochs=4,device='auto',checkpoint_every=5000,task=recipe['task']) if recipe['available'] else None
    import os
    from pathlib import Path
    # This catalog runs on the owner thread. Full source/artifact verification
    # belongs to the isolated job, not a subprocess scan on every UI snapshot.
    root=Path(__file__).resolve().parents[2]
    stamp=root/'.cache/zealot-stack/build.json'
    worker=root/'target/zealot/release'/('dorobot_g1_worker.exe' if os.name=='nt' else 'dorobot_g1_worker')
    ready=stamp.is_file() and worker.is_file()
    result.append(dict(id='rl-zealot-reference',family='rl',title='Zealot reference flat locomotion',
        label_en='Zealot reference · flat locomotion',label_zh='Zealot 原版参考 · 平地行走',
        available=ready,trained_model_available=False,
        reason='' if ready else 'Prepare the native backend with mise run g1:zealot-setup',
        task=dict(command=[.3,0.,0.],episode_seconds=10.),
        config=dict(backend='zealot-nexus',steps=10000,num_envs=32,device='auto'),
        evaluation_cases=[dict(name='forward',command=[.3,0.,0.],seconds=10.)],
        scope='Original 25-joint source reference, not the 33-joint assembly; policy quality requires independent evaluation'))
    walk23_stamp=root/'.cache/zealot-stack/walk23-build.json'
    suffix='.exe' if os.name=='nt' else ''
    walk23_ready=walk23_stamp.is_file() and all((root/'target/zealot/release'/('dorobot_walk23_'+kind+suffix)).is_file() for kind in ('worker','eval'))
    training_ready=(root/'.cache/zealot-stack/walk23-training-v3.json').is_file() and (root/'target/zealot/release'/('dorobot_walk23_train_v3'+suffix)).is_file()
    result.append(dict(id='rl-zealot-walk23',family='rl',title='G1 23-axis bare robot · reference-action RL correction',
        label_en='G1 23-axis · RL correction · flat 0.3 m/s',label_zh='G1 23轴裸机 · 参考动作RL修正 · 平地0.3m/s',
        available=walk23_ready and training_ready,trained_model_available=False,
        supports_resume=True,supports_multiple_training_seeds=True,reproduction_seed=231129,
        initialization_modes=['fresh','warm_start','optimizer_resume_new_episodes'],
        reason='' if walk23_ready and training_ready else 'Prepare with mise run g1:zealot-setup --profile zealot-g1-walk23 --training',
        task=dict(command=[.3,0.,0.],episode_seconds=10.),
        config=dict(backend='zealot-nexus',profile='zealot-g1-walk23',iterations=500,num_envs=256,
            seed=231129,device='auto',resume_mode='fresh',schedule_horizon=500,command=[.3,0.,0.]),
        evaluation_cases=[dict(name='forward',command=[.3,0.,0.],seconds=10.)],
        scope='23-axis bare robot, one head observer; fixed flat command [0.3,0,0]. Additional PPO updates × 256 environments × 24 transitions. Fresh/warm start accept uint32 seeds; optimizer continuation inherits seed and absolute schedule horizon and starts new physical episodes. Committed archives every 100 global updates and at job end. Existing gates do not certify strict straight walking; lateral/heading drift remain.'))
    from native_ppo_profiles import STRAIGHT23,binding
    spec=binding(STRAIGHT23);promotion=spec.promotion() if straight_promotion is None else dict(straight_promotion)
    result.append(dict(id='rl-zealot-straight23',family='rl',title='G1 23-axis bare robot · flat straight walking 0.3 m/s',
        label_en='G1 23-axis · straight walking · flat 0.3 m/s',label_zh='G1 23轴裸机 · 平地直行0.3m/s',
        available=promotion['available'],reason=promotion['reason'],promotion_readiness=promotion,
        trained_model_available=False,supports_resume=True,supports_multiple_training_seeds=True,reproduction_seed=231129,
        initialization_modes=['fresh','warm_start','optimizer_resume_new_episodes'],
        task=dict(command=[.3,0.,0.],episode_seconds=10.),
        config=dict(backend='zealot-nexus',profile=STRAIGHT23,iterations=500,num_envs=256,
            seed=231129,device='auto',resume_mode='fresh',schedule_horizon=500,command=[.3,0.,0.]),
        evaluation_cases=[dict(name='forward',command=[.3,0.,0.],seconds=10.)],
        scope='Independent 82 actor / 92 critic / 12 residual-action task; fixed flat command [0.3,0,0]. '
            'Each additional PPO update contains 256 × 24 = 6144 transitions. Fresh/warm start accept uint32 seeds. '
            'Only verified same-recipe archives restore optimizer/RNG state; restoration starts new physical episodes. '
            'Deployment weights support weight initialization only. Source qualification covers two retained 10-second cases; '
            'newly trained models require separate evaluation. This is not running or hardware certification.'))
    from native_ppo_profiles import STAND23
    stand=binding(STAND23);readiness=stand.promotion() if stand_promotion is None else dict(stand_promotion)
    result.append(dict(id='rl-zealot-stand23',family='rl',title='G1 23-axis native standing',
        label_en='Native standing',label_zh='原生站立',
        available=readiness['available'],reason=readiness.get('reason',''),promotion_readiness=readiness,
        trained_model_available=False,quality_status='not_evaluated',supports_resume=True,
        supports_multiple_training_seeds=True,reproduction_seed=231129,
        initialization_modes=['fresh','warm_start','optimizer_resume_new_episodes'],
        task=dict(command=[0.,0.,0.],episode_seconds=10.),
        config=dict(backend='zealot-nexus',profile=STAND23,iterations=500,num_envs=256,
            seed=231129,device='auto',resume_mode='fresh',schedule_horizon=500,command=[0.,0.,0.]),
        evaluation_cases=[dict(name='standing',command=[0.,0.,0.],seconds=10.)],
        scope='No bundled base checkpoint; train a new model or import a matching stand23 checkpoint. '
            'Review the selected model\'s evaluation reports for measured quality. '
            'Independent native 23-axis standing task, 79 actor / 90 critic / 12 residual actions. '
            'Fixed zero command, static reference and capped inverse-dynamics PD efforts. '
            'A matching compiled backend enables training; no standing model is qualified by compilation. '
            'Evaluate each new checkpoint for ten seconds with velocity/yaw/tilt/stationary drift and survival gates.'))
    return result

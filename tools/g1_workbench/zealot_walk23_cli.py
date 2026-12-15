"""Finite probe implementation behind manage.py's existing canonical action."""
import argparse
import json
from pathlib import Path


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    from native_ppo_profiles import PPO_RUNNERS,WALK23,binding
    parser.add_argument('--profile',choices=PPO_RUNNERS,default=WALK23)
    parser.add_argument('--checkpoint',type=Path)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--seed',type=int)
    parser.add_argument('--training',action='store_true')
    parser.add_argument('--initialization',choices=('fresh','warm_start','optimizer_resume_new_episodes'),default='fresh')
    parser.add_argument('--source-archive',type=Path)
    parser.add_argument('--iterations',type=int,default=500)
    parser.add_argument('--schedule-horizon',type=int)
    parser.add_argument('--warm-start-lr',type=float)
    parser.add_argument('--validate-only',action='store_true')
    args=parser.parse_args()
    if args.output.exists():raise ValueError('Choose a new finite-probe output directory')
    if args.training:
        from zealot_walk23_jobs import freeze_configuration,run
        config=dict(kind='locomotion_train',backend='zealot-nexus',profile=args.profile,
            output=str(args.output.resolve()),iterations=args.iterations,num_envs=256,resume_mode=args.initialization)
        for key,value in (('seed',args.seed),('schedule_horizon',args.schedule_horizon),('checkpoint',args.checkpoint),('source_archive',args.source_archive),('warm_start_lr',args.warm_start_lr)):
            if value is not None:config[key]=str(value.resolve()) if isinstance(value,Path) else value
        config=freeze_configuration(config,'locomotion_train')
        if args.validate_only:
            from zealot_walk23_job_training import parameters
            p=parameters(config)
            print(json.dumps(dict(valid=True,profile=config['profile'],mode=p['initialization'],
                seed=p['seed'],additional_iterations=p['iterations'],schedule_horizon=p['schedule_horizon'],
                completed_updates_before=p['completed_updates_before'],completed_updates_after=p['completed_updates_after'],
                environment_steps=p['environment_steps'],source=p['source'],source_sha256=p['source_sha256'],
                warm_start_lr=p.get('warm_start_lr'),
                training_configuration_sha256=config['training_configuration_sha256'],
                training_identity=config['training_identity']),ensure_ascii=False,allow_nan=False))
            return
        return run(config)
    if not args.checkpoint:raise ValueError('Finite evaluation requires --checkpoint')
    evaluate=binding(args.profile).core('native').evaluate
    report,_=evaluate(args.checkpoint,42 if args.seed is None else args.seed,args.output,timeout=90)
    from dataset import atomic_json
    atomic_json(args.output/'evaluation.json',report)
    print(json.dumps(report,ensure_ascii=False,allow_nan=False))


if __name__=='__main__':main()

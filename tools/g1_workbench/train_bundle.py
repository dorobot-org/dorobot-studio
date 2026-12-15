"""Portable offline-data runner. Model downloads are explicit pinned setup dependencies."""
import argparse
import hashlib
import json
import time
from pathlib import Path, PurePosixPath
from dataset import atomic_json, Store, identifier
from simulation import ACTION_NAMES, CAMERAS
from scene_profiles import normalize_observation_contract
from physics_contract import normalize_physics_contract, require_physics_contract
from environment_catalog import normalize_environment_contract
from measurement_provenance import FIELD as MEASUREMENT_FIELD, provenance_from, require_provenance_match
from robot_contracts import resolve_robot_contract, require_robot_match,profile_id,data_physics,verify_hand_e_bundle_assets
from robot_profiles import UR3_HAND_E_ID


def verify_bundle(root,*,return_prepared_model=False):
    root=Path(root).resolve()
    spec=json.loads((root/'training-spec.json').read_text(encoding='utf-8'))
    prepared=(verify_hand_e_bundle_assets(root,spec) if profile_id(spec)==UR3_HAND_E_ID else None)
    provenance=provenance_from(spec)
    if MEASUREMENT_FIELD in spec or 'measurement_provenance' in spec.get('validation',{}):
        require_provenance_match(provenance,provenance_from(spec['validation'],'measurement_provenance'))
    robot=resolve_robot_contract(spec,verify_model=True,prepared_model=prepared)
    data_physics(spec)
    if spec.get('schema')!='dorobot.g1-smolvla.v1' or spec.get('action_names')!=robot['action_names']:
        raise ValueError('Unsupported training bundle action/schema contract')
    if spec.get('input_cameras')!=dict(zip(CAMERAS,['camera1','camera2','camera3'])):
        raise ValueError('Training bundle camera mapping differs from this runner')
    identifier(spec['task']['id'])
    for item in (spec['task'],spec['validation']):
        require_robot_match(item,spec,verify_model=True,prepared_model=prepared)
        data_physics(item)
    profile=normalize_observation_contract(spec.get('observation_profile'))
    if any(normalize_observation_contract(item.get('observation_profile'))!=profile for item in (spec['task'],spec['validation'])):
        raise ValueError('Training bundle camera observation profiles disagree')
    for item in (spec['task'],spec['validation']):require_physics_contract(item.get('physics_contract'),spec.get('physics_contract'))
    environment=normalize_environment_contract(spec.get('environment_contract'))
    if any(normalize_environment_contract(item.get('environment_contract'))!=environment for item in (spec['task'],spec['validation'])):
        raise ValueError('Training bundle environment contracts disagree')
    manifest_path=root/'bundle-manifest.json'; warnings=[]
    if profile_id(spec)==UR3_HAND_E_ID and not manifest_path.is_file():raise ValueError('Hand-E bundles require a complete integrity manifest')
    if MEASUREMENT_FIELD not in spec:warnings.append('Legacy training measurement provenance is unreported; no measurement phase is inferred')
    if manifest_path.exists():
        manifest=json.loads(manifest_path.read_text(encoding='utf-8'))
        if manifest.get('schema')!='dorobot.g1-training-bundle.v1':raise ValueError('Unsupported integrity manifest')
        for name,expected in manifest['files'].items():
            relative=PurePosixPath(name); path=(root/relative).resolve()
            if relative.is_absolute() or '..' in relative.parts or not path.is_relative_to(root):raise ValueError('Bundle payload path escapes its directory')
            if profile_id(spec)==UR3_HAND_E_ID:
                from ur3_hand_e_model import safe_file
                path=safe_file(root,name)
            if not path.is_file() or path.stat().st_size!=expected['bytes']:raise ValueError(f'Missing/changed bundle file: {name}')
            with path.open('rb') as stream:actual=hashlib.file_digest(stream,'sha256').hexdigest()
            if actual!=expected['sha256']:raise ValueError(f'Bundle checksum mismatch: {name}')
        if manifest.get('dataset_sha256')!=spec['validation'].get('dataset_sha256'):raise ValueError('Bundle manifest/spec dataset mismatch')
    else:warnings.append('Legacy bundle has no content manifest; data validation still runs before training')
    if not (root/'workbench-data/episodes').is_dir():raise ValueError('Missing extracted episode data')
    return (spec,warnings,prepared) if return_prepared_model else (spec,warnings)


def training_recipe_options(training):
    # Bundles exported before explicit recipes trained executed setpoints with
    # a 50-frame prediction / 10-frame execution horizon. Preserve that meaning.
    legacy='action_label_source' not in training
    result=dict(action_label_source=training.get('action_label_source','slewed_command'),
                chunk_size=training.get('chunk_size',50 if legacy else 10),
                n_action_steps=training.get('n_action_steps',10 if legacy else 2))
    if 'scheduler' in training:result['scheduler']=training['scheduler']
    if 'sampling_strategy' in training:result['sampling_strategy']=training['sampling_strategy']
    if 'image_augmentation' in training:result['image_augmentation']=training['image_augmentation']
    return result


def initialization_options(training,checkpoint=None,resume_mode='auto'):
    checkpoint=Path(checkpoint) if checkpoint else None
    has_trainer=bool(checkpoint and (checkpoint/'trainer.pt').is_file())
    if resume_mode=='full' and not has_trainer:
        raise ValueError('Full continuation requires trainer.pt; choose weights for initialization')
    if checkpoint and has_trainer and resume_mode!='weights':
        contract=json.loads((checkpoint/'g1-contract.json').read_text(encoding='utf-8'))
        # A bundle describes fresh initialization. Full continuation inherits
        # the selected checkpoint, just like the native application's UI.
        recipe=contract.get('training_recipe',{})
        return dict(batch_size=recipe.get('batch_size',1),
                    microbatch_size=recipe.get('microbatch_size',1))
    return dict(training_recipe_options(training),batch_size=training.get('batch_size',1),
                microbatch_size=training.get('microbatch_size',1),
                learning_rate=training.get('learning_rate',1e-4))


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('bundle',type=Path,nargs='?',default=Path('.'))
    p.add_argument('--device',choices=['auto','mps','cuda','cpu'],default='auto')
    p.add_argument('--steps',type=int);p.add_argument('--batch-size',type=int)
    p.add_argument('--microbatch-size',type=int,help='Parallel samples per forward/backward; defaults to the bundle or full-continuation checkpoint recipe')
    p.add_argument('--checkpoint',type=Path);p.add_argument('--output',type=Path)
    p.add_argument('--resume-mode',choices=('auto','weights','full'))
    p.add_argument('--machine-telemetry-interval-seconds',type=float,default=5,help='Job machine sampling interval (2..60 seconds)')
    p.add_argument('--validate-only',action='store_true')
    p.add_argument('--qualify-hand-e-adapter',action='store_true',help='Verified five-anchor release only: two fresh CPU optimizer updates, real inference and one bounded native policy control probe; never publishes readiness')
    args=p.parse_args(); root=args.bundle.resolve(); spec,warnings,prepared=verify_bundle(root,return_prepared_model=True)
    if args.qualify_hand_e_adapter:
        if (args.validate_only or args.checkpoint or args.resume_mode or args.device not in ('auto','cpu')
                or args.steps not in (None,2) or args.batch_size not in (None,1)
                or args.microbatch_size not in (None,1)):
            raise ValueError('Hand-E qualification requires exactly two fresh CPU updates with batch/microbatch one')
        args.device='cpu';args.steps=2;args.batch_size=1;args.microbatch_size=1
    if args.validate_only:
        if spec.get('release_id'):
            from data_releases import DataWorkspace
            report=DataWorkspace(root/'workbench-data').validate_release(spec['release_id'],prepared_model=prepared)
        else:report=Store(root/'workbench-data').validate(spec['task']['id'],prepared_model=prepared)
        if spec['validation'].get('dataset_sha256') and report['dataset_sha256']!=spec['validation']['dataset_sha256']:
            report['errors'].append('Dataset differs from exported snapshot');report['valid']=False
        report['bundle_warnings']=warnings
        (root/'tmp').mkdir(exist_ok=True);atomic_json(root/'tmp/bundle-validation.json',report)
        print(json.dumps(dict(valid=report['valid'],episodes=report['episodes'],samples=report['samples'],errors=report['errors'],warnings=report['warnings']+warnings),indent=2))
        return 0 if report['valid'] else 1
    steps=args.steps if args.steps is not None else spec['training']['steps']
    options=initialization_options(spec['training'],args.checkpoint,args.resume_mode or 'auto')
    batch=args.batch_size if args.batch_size is not None else options.pop('batch_size')
    options.pop('batch_size',None)
    microbatch=args.microbatch_size if args.microbatch_size is not None else options.pop('microbatch_size',1)
    options.pop('microbatch_size',None)
    from training_batches import batch_options
    batch_options(dict(batch_size=batch,microbatch_size=microbatch))
    if not isinstance(steps,int) or not 1<=steps<=1000000 or not isinstance(batch,int) or not 1<=batch<=64:raise ValueError('Invalid step/batch budget')
    out=args.output.resolve() if args.output else root/'training-output'
    if out.exists():raise ValueError('Output already exists; use --output with a fresh directory, and --checkpoint to continue')
    if args.checkpoint and not args.checkpoint.is_dir():raise ValueError('Checkpoint must be a complete model directory')
    if args.resume_mode and not args.checkpoint:raise ValueError('--resume-mode requires --checkpoint')
    out.mkdir(parents=True);config=dict(kind='vla_train',task_id=spec['task']['id'],data_root=str(root/'workbench-data'),output=str(out),
        device=args.device,steps=steps,batch_size=batch,microbatch_size=microbatch,seed=spec['training'].get('seed',42),
        dataset_sha256=spec['validation'].get('dataset_sha256'),
        observation_profile=normalize_observation_contract(spec.get('observation_profile')),
        physics_contract=normalize_physics_contract(spec.get('physics_contract')),
        environment_contract=normalize_environment_contract(spec.get('environment_contract')))
    config.update(options)
    config['machine_telemetry_interval_seconds']=args.machine_telemetry_interval_seconds
    if MEASUREMENT_FIELD in spec:config[MEASUREMENT_FIELD]=provenance_from(spec)
    if args.checkpoint:config['checkpoint']=str(args.checkpoint.resolve())
    if args.resume_mode:config['resume_mode']=args.resume_mode
    if spec.get('release_id'):
        config.update(release_id=spec['release_id'],dataset_release_sha256=spec.get('dataset_release_sha256'))
    qualification=None
    if args.qualify_hand_e_adapter:
        from hand_e_adapters import qualification_for_bundle
        qualification=qualification_for_bundle(root,spec,prepared,out)
        config.update(checkpoint_count=0,qualification_only=True)
    atomic_json(out/'config.json',config)
    job=dict(schema='dorobot.g1-bundle-job.v1',kind='vla_train',status='running',created=time.time(),config=config,bundle_warnings=warnings)
    atomic_json(out/'job.json',job)
    from machine_telemetry import machine_telemetry
    telemetry=machine_telemetry(config)
    telemetry.__enter__()
    try:
        from vla import run
        run(config,**({'prepared_model':prepared} if prepared is not None else {}),
            **({'_adapter_qualification':qualification} if qualification is not None else {}))
        if qualification is not None and not (out/'cancel').exists():
            from hand_e_adapters import bounded_policy_probe
            bounded_policy_probe(qualification,spec['task'])
            job.update(qualification_only=True,learned_policy_success=False)
        job.update(status='cancelled' if (out/'cancel').exists() else 'completed',finished=time.time(),exit_code=0)
    except BaseException as error:
        job.update(status='interrupted' if isinstance(error,KeyboardInterrupt) else 'failed',error=str(error),finished=time.time())
        atomic_json(out/'job.json',job);raise
    finally:telemetry.__exit__(None,None,None)
    atomic_json(out/'job.json',job)
    print(f'Training {job["status"]}; reports/checkpoints: {out}')
    return 0


if __name__=='__main__':raise SystemExit(main())

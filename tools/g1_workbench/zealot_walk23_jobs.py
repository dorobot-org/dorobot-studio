"""Walk23 queue jobs; native modules own learning state, physics and scoring."""
import json
from pathlib import Path
import shutil

from dataset import atomic_json
from native_profiles import WALK23, validate_command
from native_ppo_profiles import for_config

PREFIX = 'DOROBOT_ZEALOT_TRAIN '
SEED = 231129
ENVS = 256
ROLLOUT = 24
MEASURED_FIELDS = (
    'actual_seconds', 'control_ticks', 'terminal', 'fell', 'zero_resets',
    'alternating_touchdowns', 'legacy_strict_pass', 'max_abs_heading_rad',
    'max_abs_cross_track_m', 'final_signed_heading_rad', 'final_signed_cross_track_m',
    'normalized_path_peak', 'rate_max_reconstruction_error_mps',
    'native_trace_sha256',
)


def integer(config, name, default, low, high):
    value = config.get(name, default)
    if type(value) is not int or not low <= value <= high:
        raise ValueError(f'{name} must be an integer in {low}..{high}')
    return value


def training_parameters(config):
    from zealot_walk23_job_training import parameters
    return parameters(config)


def evaluation_parameters(config):
    episodes=integer(config,'episodes',1,1,100)
    seed=integer(config,'seed',42,0,2**32-1)
    if seed+episodes-1>2**32-1:raise ValueError('Evaluation seed range exceeds uint32')
    cases=config.get('evaluation_cases')
    runner=for_config(config).runner
    if cases is None:cases=[dict(name='standing' if runner=='zealot-g1-stand23' else 'forward',command=validate_command(runner=runner),seconds=10.)]
    if not isinstance(cases,list) or len(cases)!=1 or not isinstance(cases[0],dict):
        raise ValueError('The selected native task evaluates one fixed-command flat-ground case')
    case=cases[0];validate_command(case.get('command'),runner)
    if case.get('seconds',10.)!=10.:raise ValueError('Walk23 batch evaluation fixes a 10 simulation-second protocol')
    return episodes,seed,case


def freeze_configuration(config, kind):
    """Freeze each queued native identity before a worker can start."""
    contract=for_config(config).core('contract')
    from environment_catalog import normalize_environment_contract
    value=dict(config,command=validate_command(config.get('command'),for_config(config).runner))
    if normalize_environment_contract(value.get('environment_contract'))['id']!='flat':
        raise ValueError('Walk23 supports only its frozen flat-ground environment')
    if kind=='locomotion_train':
        from zealot_walk23_job_training import freeze
        value=freeze(value)
    if kind=='locomotion_test':evaluation_parameters(value)
    identity=contract.reference_identity()
    if value.get('native_contract',contract.CONTRACT)!=contract.CONTRACT or value.get('native_reference',identity)!=identity:
        raise ValueError('Queued walk23 robot, reference, controller, reward or observations changed')
    if value.get('checkpoint'):
        checkpoint=Path(value['checkpoint']).resolve(strict=True)
        model=contract.load_metadata(checkpoint)
        for name,digest in (('native_checkpoint_sha256',model['checkpoint_sha256']),
                            ('native_model_contract_sha256',contract.sha256(checkpoint.with_suffix('.json')))):
            if value.get(name,digest)!=digest:raise ValueError('Queued walk23 checkpoint or model contract changed')
            value[name]=digest
    return dict(value,native_contract=contract.CONTRACT,native_reference=identity)


def train(config,out):
    from zealot_walk23_job_training import train as train_native
    try:return train_native(config,out)
    except InterruptedError:raise
    except Exception as error:
        progress=out/'progress.json'
        value=json.loads(progress.read_bytes()) if progress.is_file() else {}
        atomic_json(progress,dict(value,phase='failed',error=str(error)))
        raise


def run(config):
    stack=for_config(config).core('stack')
    contract=for_config(config).core('contract')
    from environment_catalog import normalize_environment_contract
    config=freeze_configuration(config,config['kind'])
    if config['kind']!='locomotion_import':
        promotion=for_config(config).promotion()
        if not promotion['available']:raise ValueError(promotion['reason'])
    validate_command(config.get('command'),for_config(config).runner)
    if normalize_environment_contract(config.get('environment_contract'))['id']!='flat':
        raise ValueError('Walk23 requires its frozen flat-ground environment')
    if config['kind']=='locomotion_train': training_parameters(config)
    if not stack.current():
        raise RuntimeError('Walk23 build is missing or stale; run zealot-setup --profile zealot-g1-walk23')
    out = Path(config['output']).resolve(); out.mkdir(parents=True, exist_ok=True)
    if config['kind']=='locomotion_train': return train(config, out)
    original = Path(config['checkpoint']).resolve(strict=True)
    manifest = contract.load_metadata(original)
    contract.validate_weights(original)
    if config['kind']=='locomotion_import':
        if config.get('source_profile')!=for_config(config).runner: raise ValueError('Select the explicit 23-axis native import profile')
        model = out/'policy.safetensors'
        before = contract.sha256(original); shutil.copyfile(original, model)
        if contract.sha256(original)!=before or contract.sha256(model)!=before:
            raise ValueError('Walk23 checkpoint changed during import')
        # Preserve the exact frozen source identity and declaration, not new training provenance.
        imported=dict(manifest,resume_modes=[],supports_resume=False,inference_only=True)
        for key in ('training_archive','training_archive_manifest_sha256'):imported.pop(key,None)
        atomic_json(model.with_suffix('.json'),imported)
        atomic_json(out/'checkpoint.json', dict(directory=str(out), relative_directory='.', artifact=model.name,
            training_step=manifest.get('training_step',0), final=True))
        atomic_json(out/'progress.json', dict(phase='imported; evaluation remains separate', step=0, total=0))
        return
    if config['kind']!='locomotion_test': raise ValueError('Unsupported native walk23 job kind')
    episodes,seed,case=evaluation_parameters(config)
    evaluate=for_config(config).core('native').evaluate
    results=[]
    for index in range(episodes):
        if (out/'cancel').exists(): raise InterruptedError('Walk23 evaluation cancelled')
        report, frames = evaluate(original, seed+index, out/f'episode-{index:04d}', cancel_file=out/'cancel', timeout=90)
        atomic_json(out/f'episode-{index:04d}'/'report.json', report)
        atomic_json(out/f'rollout-{index:03d}.json', frames)
        quality=report['quality']
        results.append(dict(case=case.get('name','forward'),seed=seed+index,episode=index,
            quality=quality, strict_pass=report['strict_pass'], success=report['strict_pass'], survived=not report['terminal'],
            native_report=f'episode-{index:04d}/report.json',
            **{name:report[name] for name in MEASURED_FIELDS if name in report}))
        atomic_json(out/'progress.json', dict(phase='native walk23 evaluation',episodes=len(results),total=episodes))
    rate=sum(bool(r['success']) for r in results)/len(results)
    summary=dict(strict_pass_rate=rate,
        motion_tracking_pass_rate=sum(bool(r['quality']['motion_tracking_pass']) for r in results)/len(results),
        survival_rate=sum(bool(r['survived']) for r in results)/len(results),
        total_episodes=len(results),gait_certified=False)
    # Keep the native measurements visible in the bounded batch/model summary.
    # Never infer a missing measurement or replace the scorer's combined gate.
    for name,aggregate in (('actual_seconds',min),('max_abs_heading_rad',max),('max_abs_cross_track_m',max)):
        if all(name in result for result in results):
            summary['min_actual_seconds' if name=='actual_seconds' else name]=aggregate(r[name] for r in results)
    for source,target in (('terminal','terminal_episodes'),('fell','fall_episodes'),('zero_resets','zero_reset_episodes')):
        if all(source in result for result in results):summary[target]=sum(bool(r[source]) for r in results)
    atomic_json(out/'evaluation.json', dict(contract=contract.CONTRACT,runner=for_config(config).runner,reference=manifest['reference'],
        checkpoint_sha256=manifest['checkpoint_sha256'],results=results,success_rate=rate,
        quality_summary=summary,
        evaluation_protocol=dict(cases=[case],seeds=list(range(seed,seed+episodes)),seconds=10.,
            automatic_reset=False),
        success_definition=for_config(config).success_definition,
        observation_mode='23-axis bare robot; one head observer, actor uses proprioception'))

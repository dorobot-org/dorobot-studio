"""Fresh, weights-only warm start and optimizer continuation for native straight23 PPO."""
import json
from pathlib import Path
import subprocess
import zealot_straight23_stack as stack
from zealot_walk23_training import MODES,DEFAULT_WARM_START_LR,LR_BOUNDS,valid_warm_start_lr,MEMBERS

STAMP=stack.STAMP
RECIPE=stack.RECIPE
BINARY=stack.NAMES['train']
identities=stack.identities
current=stack.current
setup=stack.setup


def executable():
    return stack.executable('train')


def validate_archive(directory):
    """The native CPU loader checks every Adam/normalizer/RNG tensor and logical counter."""
    source=Path(directory)
    if source.is_symlink() or not source.is_dir() or {p.name for p in source.iterdir()}!=set(MEMBERS)|{'manifest.json'}:
        raise ValueError('Optimizer resume requires a committed straight23 archive; a policy file supports warm_start')
    if any(p.is_symlink() or not p.is_file() or p.stat().st_size>16*1024*1024 for p in source.iterdir()):
        raise ValueError('Unexpected straight23 archive member')
    manifest=json.loads((source/'manifest.json').read_bytes())
    if any(manifest.get(k)!=v for k,v in identities().items()):
        raise ValueError('Archive belongs to a different straight23 training recipe or task')
    if not current():raise RuntimeError('Prepare the matching straight23 native build to validate optimizer state')
    proc=subprocess.run([str(executable()),'verify-archive',str(source.resolve())],cwd=stack.ROOT,
                        stdin=subprocess.DEVNULL,capture_output=True,timeout=30)
    if proc.returncode or json.loads(proc.stdout)!=manifest:
        raise ValueError('Invalid committed straight23 optimizer, policy, continuation, or counter state')
    return manifest


def environment(seed,mode,source,updates,schedule_horizon,*,warm_start_lr=None):
    if mode not in MODES or type(updates) is not int or type(schedule_horizon) is not int or not 1<=updates<=schedule_horizon<=500:
        raise ValueError('Straight23 requires 1..500 absolute schedule updates')
    if seed is not None and (type(seed) is not int or not 0<=seed<2**32):
        raise ValueError('Straight23 requires a uint32 training seed')
    if (source is None)!=(mode=='fresh'):raise ValueError('Training source differs from selected initialization mode')
    if source is not None:
        source=Path(source).resolve(strict=True)
        if mode=='warm_start':
            import zealot_straight23_contract as task
            task.load_metadata(source)
        else:
            state=validate_archive(source)
            if ((seed is not None and seed!=state['seed']) or schedule_horizon!=state['schedule_horizon']
                or state['completed_updates']+updates>schedule_horizon):
                raise ValueError('Optimizer continuation must preserve seed, horizon and remaining update budget')
            seed=state['seed']
    if seed is None:raise ValueError('Fresh and warm starts require an explicit uint32 seed')
    env=stack.runtime_environment(seed,False)
    env.update(WALK23_TRAIN_MODE=mode,WALK23_SCHEDULE_HORIZON=str(schedule_horizon))
    if mode=='warm_start':
        rate=DEFAULT_WARM_START_LR if warm_start_lr is None else warm_start_lr
        if not valid_warm_start_lr(rate):raise ValueError('Warm-start learning rate must be finite and in [0.00001,0.01]')
        env['WALK23_WARM_START_LR']=str(rate)
    elif warm_start_lr is not None:raise ValueError('Only warm_start accepts an initial learning rate')
    if source is not None:env['WALK23_TRAIN_SOURCE']=str(source)
    return env


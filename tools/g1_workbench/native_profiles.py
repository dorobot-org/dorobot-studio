"""Explicit native runner dispatch. Missing profile retains the historical route."""
import importlib
import json
from pathlib import Path
from native_ppo_profiles import WALK23,STRAIGHT23,STAND23,PPO_RUNNERS,binding

REFERENCE25 = 'zealot-g1-reference25'
RUNNERS = (REFERENCE25, *PPO_RUNNERS)
COMMAND23 = [.3, 0., 0.]


def profile(value=None):
    value = REFERENCE25 if value is None else value
    if value not in RUNNERS:
        raise ValueError('Unknown native Zealot profile; no automatic fallback is permitted')
    return value


def contract_module(runner):
    runner=profile(runner)
    return binding(runner).core('contract') if runner in PPO_RUNNERS else importlib.import_module('zealot_contract')


def checkpoint_contract(checkpoint, *, tensors=True):
    path = Path(checkpoint)
    value = json.loads(path.with_suffix('.json').read_text(encoding='utf-8'))
    # Historical policy.json declares its contract rather than a runner.
    contracts={binding(r).contract_name:r for r in PPO_RUNNERS}
    contracts['dorobot.zealot-g1-reference25.v1']=REFERENCE25
    if value.get('contract') not in contracts:raise ValueError('Unknown native checkpoint contract; no task inference by tensor width')
    runner=contracts[value['contract']]
    module = contract_module(runner)
    if tensors:return module, module.load_metadata(path)
    module.validate_metadata(value)
    if value.get('checkpoint_sha256')!=module.sha256(path):
        raise ValueError('Native checkpoint SHA differs from its model contract')
    return module, value


def validate_command(command=None,runner=WALK23):
    expected=[0.,0.,0.] if runner==STAND23 else COMMAND23
    if command is not None and (not isinstance(command, list) or len(command) != 3
            or any(type(v) not in (int, float) for v in command) or command != expected):
        raise ValueError(f'The selected 23-axis profile supports only flat-ground command {expected} m/s, m/s, rad/s')
    return list(expected)


def job_runner(config):
    runner = profile(config.get('profile'))
    return importlib.import_module('zealot_walk23_jobs' if runner in PPO_RUNNERS else 'zealot_jobs').run

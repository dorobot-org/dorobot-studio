"""Bounded native session using the common process/pipe lifecycle.

The Zealot environment owns every physical state; this adapter owns only IPC.
Original trainer/drive stdout remains available for source comparisons.
"""
import json
import math
from pathlib import Path

import numpy as np

from native_simulation import NativeSimulation, PROTOCOL
import zealot_walk23_stack as stack
import zealot_walk23_contract as contract

PREFIX = b'DOROBOT_ZEALOT '
WIRE_PROTOCOL = contract.WORKER_PROTOCOL


def _bindings():
    data = json.loads((stack.DATA/'walk23-reference.json').read_bytes())
    return {k:data[k] for k in ('joint_names','body_names')}

BINDINGS = _bindings()
EXPECTED_HELLO = dict(observation_dim=79, critic_observation_dim=90, action_dim=12, dt=.02,
                      body_count=24, physical_joints=23,
                      checkpoint_tag=json.loads((stack.DATA/'profile.json').read_bytes())['checkpoint_tag'])


def validate_state(frame, previous, op, command):
    """Reject corrupt, stale or wrongly assembled frames before publication."""
    for name, minimum in (('epoch', 1), ('sequence', 0)):
        if type(frame.get(name)) is not int or frame[name] < minimum:
            raise ValueError(f'Invalid Zealot {name}')
    for name in ('terminal', 'fell', 'terminal_pose_retained'):
        if type(frame.get(name)) is not bool:
            raise ValueError(f'Invalid Zealot {name}')
    if not frame['terminal_pose_retained'] or (frame['fell'] and not frame['terminal']):
        raise ValueError('Zealot terminal-state contract differs')
    shapes = dict(base_position=(3,), base_rotation_xyzw=(4,), joint_positions=(23,),
                  body_positions=(24, 3), body_rotations_xyzw=(24, 4),
                  observation=(79,), critic_observation=(90,), policy_action=(12,), command=(3,), applied_residual=(12,), foot_force_native_n=(2,))
    for name, shape in shapes.items():
        if name=='foot_force_native_n' and frame['sequence']==0 and frame.get(name) is None:
            continue
        value = np.asarray(frame.get(name), dtype=float)
        if value.shape != shape or not np.isfinite(value).all():
            raise ValueError(f'Invalid Zealot {name} shape or numbers')
        if 'rotation' in name and not np.all(np.abs(np.linalg.norm(value, axis=-1) - 1.) < .002):
            raise ValueError(f'Invalid Zealot {name} quaternion')
    for name, count in (('joint_names', 23), ('body_names', 24)):
        values = frame.get(name)
        if (not isinstance(values, list) or len(values) != count
                or any(not isinstance(v, str) or not v for v in values) or len(set(values)) != count):
            raise ValueError(f'Invalid Zealot {name}')
        if previous and values != previous[name]:
            raise ValueError('Zealot physical frame binding changed during the session')
    if frame['joint_names'] != BINDINGS['joint_names'] or frame['body_names'] != BINDINGS['body_names']:
        raise ValueError('Measured joint/body bindings differ from the frozen 23-hinge task')
    applied = np.clip(frame['policy_action'], -3, 3)
    if any(not np.array_equal(applied, row) for row in (
        frame['applied_residual'], frame['observation'][:12], frame['critic_observation'][:12])):
        raise ValueError('Published residual differs from the applied control')
    for name in ('reward', 'sim_time'):
        if type(frame.get(name)) not in (int, float) or not math.isfinite(frame[name]):
            raise ValueError(f'Invalid Zealot {name}')
    if abs(frame['sim_time'] - frame['sequence'] * .02) > 1e-8:
        raise ValueError('Zealot physical clock differs from its control sequence')
    if not np.allclose(frame['command'], command, rtol=0, atol=1e-7):
        raise ValueError('Zealot command differs from the requested control')
    if previous:
        epoch, sequence = previous['epoch'], previous['sequence']
        expected = (epoch + 1, 0) if op == 'reset' else (epoch, sequence + int(op == 'step'))
        if (frame['epoch'], frame['sequence']) != expected:
            raise ValueError('Stale or uncorrelated Zealot physical frame')
    elif (frame['epoch'], frame['sequence']) != (1, 0):
        raise ValueError('Zealot session did not start at its initial physical state')


class NativeWalk23(NativeSimulation):
    def __init__(self, checkpoint, *, command=contract.COMMAND, seed=42):
        if list(command) != list(contract.COMMAND):
            raise ValueError('Walk23 supports the fixed 0.3 m/s forward command')
        checkpoint = Path(checkpoint).resolve(strict=True)
        contract.load_metadata(checkpoint)
        if not stack.current():
            raise RuntimeError('The walk23 native build is missing or stale')
        self.command, self._previous = list(command), None
        env = stack.runtime_environment(seed, evaluation=True)
        self.profile = dict(json.loads((stack.DATA/'profile.json').read_bytes())['profile'], seed=seed)
        super().__init__(_command=[str(stack.executable('worker')),str(checkpoint)],
                         _environment=env, _cwd=stack.base.ROOT)
        try:
            self.initial_state = self.request('state')
        except BaseException:
            self._abort()
            raise

    def request(self, op, args=None, *, timeout=60):
        result = super().request(op, args, timeout=timeout)
        if op != 'close':
            try:
                validate_state(result, self._previous, op, self.command)
            except (ValueError, TypeError, KeyError) as error:
                self._abort()
                raise RuntimeError(f'Invalid measured Zealot state: {error}') from error
            self._previous = result
        return result

    @staticmethod
    def _exchange(process, requests, responses):
        ready = False
        try:
            while True:
                payload = requests.get()
                if payload is None:
                    return
                message = json.loads(payload)
                if message['op'] == 'close':
                    message['op'] = 'shutdown'
                process.stdin.write((json.dumps(message, allow_nan=False) + '\n').encode())
                process.stdin.flush()
                while True:
                    line = process.stdout.readline(1024 * 1024 + 1)
                    if not line:
                        raise RuntimeError('Zealot closed its response pipe')
                    if len(line) > 1024 * 1024 or not line.endswith(b'\n'):
                        raise RuntimeError('Zealot response exceeds its framing limit')
                    if not line.startswith(PREFIX):
                        # Source environment startup messages share stdout.
                        # They are not acknowledgements or simulation frames.
                        continue
                    value = json.loads(line[len(PREFIX):])
                    if value.get('kind') == 'ready':
                        if ready or value.get('protocol') != WIRE_PROTOCOL or value.get('pid') != process.pid:
                            raise RuntimeError('Unexpected Zealot process handshake')
                        if any(value.get(k) != v for k,v in EXPECTED_HELLO.items()):
                            raise RuntimeError('Zealot actor/control handshake differs from the model contract')
                        ready = True
                        continue
                    if not ready:
                        raise RuntimeError('Zealot frame preceded its process handshake')
                    break
                result = dict(protocol=PROTOCOL, id=value.get('id'), ok=value.get('kind') != 'error')
                if result['ok']:
                    if value.get('kind') not in ('state', 'closed'):
                        raise RuntimeError('Unexpected Zealot frame kind')
                    result['result'] = value
                else:
                    text = value.get('error', 'Zealot worker failed')
                    result['error'] = dict(kind='validation' if text == 'terminal session requires explicit reset' else 'backend', message=text)
                responses.put((result, None))
        except BaseException as error:
            responses.put(error)


def evaluate(checkpoint, seed, output, cancel_file=None, timeout=90):
    """Run one finite native actor evaluation and retain its readings for audit."""
    import subprocess
    import time
    from zealot_walk23_quality import records, score
    from zealot_walk23_scene import render_frame

    checkpoint = Path(checkpoint).resolve(strict=True)
    metadata = contract.load_metadata(checkpoint)
    if not stack.current():
        raise RuntimeError('Walk23 native build is missing or stale')
    if not math.isfinite(timeout) or timeout <= 0:
        raise ValueError('Walk23 evaluation requires a finite positive timeout')
    env = stack.runtime_environment(seed, evaluation=True)
    env['DOROBOT_23_EFFORT_TRACE'] = '1'
    output = Path(output)
    output.mkdir(parents=True,exist_ok=True)
    raw = output/f'native-{seed}.jsonl'
    cancel = Path(cancel_file) if cancel_file else None
    if cancel and cancel.exists():
        raise InterruptedError('Walk23 evaluation was cancelled')
    with raw.open('xb') as log:
        child = subprocess.Popen([str(stack.executable('eval')),str(checkpoint),str(seed)],
                                  env=env,cwd=stack.base.ROOT,stdin=subprocess.DEVNULL,
                                  stdout=log,stderr=subprocess.STDOUT)
        try:
            deadline = time.monotonic()+timeout
            while child.poll() is None:
                if cancel and cancel.exists():
                    raise InterruptedError('Walk23 evaluation was cancelled')
                if time.monotonic() >= deadline:
                    raise TimeoutError('Walk23 native evaluation exceeded its time budget')
                time.sleep(.05)
            if child.returncode:
                raise RuntimeError(f'Walk23 evaluator exited {child.returncode}. See {raw}')
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)
    rows = records(raw)
    report = score(rows,seed)
    frames = []
    previous = None
    for row in rows['TRACE']:
        action = row['action'] or [0.]*12
        state = dict(row,epoch=1,command=list(contract.COMMAND),policy_action=action,
                     applied_residual=np.clip(action,-3,3).tolist(),joint_names=BINDINGS['joint_names'],
                     foot_force_native_n=row['foot_force_native_n'],
                     terminal_pose_retained=True,sim_time=row['sequence']*.02)
        validate_state(state,previous,'step' if previous else 'state',list(contract.COMMAND))
        frames.append(render_frame(state,metadata['reference']))
        previous = state
    report.update(checkpoint_sha256=metadata['checkpoint_sha256'],source_lock=metadata['reference']['source_lock'],
                  native_trace=str(raw),native_trace_sha256=stack.sha(raw))
    return report, frames

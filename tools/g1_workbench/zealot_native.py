"""Bounded native session using the common process/pipe lifecycle.

The Zealot environment owns every physical state; this adapter owns only IPC.
Original trainer/drive stdout remains available for source comparisons.
"""
import json
import math
from pathlib import Path

import numpy as np

from native_simulation import NativeSimulation, PROTOCOL
from zealot_probe import actor_header, baseline_environment
import zealot_stack as stack

PREFIX = b'DOROBOT_ZEALOT '
WIRE_PROTOCOL = 'dorobot.zealot-worker.v1'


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
    shapes = dict(base_position=(3,), base_rotation_xyzw=(4,), joint_positions=(12,),
                  body_positions=(26, 3), body_rotations_xyzw=(26, 4),
                  observation=(395,), critic_observation=(90,), policy_action=(12,), command=(3,))
    for name, shape in shapes.items():
        value = np.asarray(frame.get(name), dtype=float)
        if value.shape != shape or not np.isfinite(value).all():
            raise ValueError(f'Invalid Zealot {name} shape or numbers')
        if 'rotation' in name and not np.all(np.abs(np.linalg.norm(value, axis=-1) - 1.) < .002):
            raise ValueError(f'Invalid Zealot {name} quaternion')
    for name, count in (('joint_names', 12), ('body_names', 26)):
        values = frame.get(name)
        if (not isinstance(values, list) or len(values) != count
                or any(not isinstance(v, str) or not v for v in values) or len(set(values)) != count):
            raise ValueError(f'Invalid Zealot {name}')
        if previous and values != previous[name]:
            raise ValueError('Zealot physical frame binding changed during the session')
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


class NativeZealot(NativeSimulation):
    def __init__(self, checkpoint, *, command=(.3, 0., 0.), seed=42, substep_refresh=0):
        command = np.asarray(command, dtype=float)
        if command.shape != (3,) or not np.isfinite(command).all() or (np.abs(command) > 1).any():
            raise ValueError('Zealot requires three finite commanded velocities within +/-1')
        if type(seed) is not int or not 0 <= seed <= 2**32 - 1:
            raise ValueError('Zealot seed must be an unsigned 32-bit integer')
        self.command, self._previous = command.tolist(), None
        if not stack.current():
            raise RuntimeError('Pinned Zealot is missing or stale; run the canonical zealot-setup action')
        checkpoint = Path(checkpoint).resolve(strict=True)
        actor_header(checkpoint)
        env, self.profile = baseline_environment(self.command, seed, substep_refresh=substep_refresh)
        super().__init__(_command=[str(stack.executable('dorobot_g1_worker')), str(checkpoint)],
                         _environment=env, _cwd=stack.STACK / 'zealot')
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
                        if value.get('observation_dim') != 395 or value.get('action_dim') != 12 or value.get('dt') != .02:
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

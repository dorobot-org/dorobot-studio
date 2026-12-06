"""Finite source-built Zealot baseline; not a service or a gait certification."""
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import struct
import subprocess
import time
import uuid

import numpy as np

from dataset import atomic_json
import zealot_stack as stack


def actor_header(path):
    with Path(path).open('rb') as source:
        size = source.read(8)
        if len(size) != 8:
            raise ValueError('Incomplete safetensors header')
        length = struct.unpack('<Q', size)[0]
        if not 2 <= length <= 16 * 1024 * 1024:
            raise ValueError('Invalid safetensors header size')
        value = json.loads(source.read(length))
    if value.get('actor.w_0', {}).get('shape') != [256, 395] or value.get('actor.w_3', {}).get('shape') != [12, 128]:
        raise ValueError('The initial Zealot baseline requires the original 395-input, 12-action actor')
    return value


def baseline_environment(command, seed=42, *, substep_refresh=0):
    # Source snapshots include presence-based experiment switches. Construct a
    # fresh profile rather than attempting to turn such switches off with "0".
    if type(substep_refresh) is not int or substep_refresh not in (0, 1):
        raise ValueError('Substep refresh must be the explicit diagnostic value 0 or 1')
    env = stack.build_environment()
    for name in list(env):
        if name.startswith(('BIPED_', 'NEXUS_', 'KHAL_', 'CUDA_OXIDE_')):
            env.pop(name)
    xml = stack.STACK / 'zealot/assets/robots/unitree_g1_29dof.xml'
    if not xml.is_file():
        raise ValueError('Pinned Zealot full-body G1 asset is missing')
    profile = dict(KHAL_BACKEND='webgpu', DOROBOT_GPU_DIAGNOSTICS='1', NEXUS_SMALL_SORT='1', NEXUS_SUBSTEP_REFRESH='0',
                   BIPED_ROBOT='g1_29dof_agile', BIPED_MJCF=str(xml),
                   BIPED_OBS_HISTORY='5', BIPED_DECIMATION='4', BIPED_SOLVER_ITERS='8',
                   BIPED_GPU_OBS='0', BIPED_TERRAIN='0', BIPED_PUSH_VEL='0',
                   BIPED_PUSH_ANGVEL='0', BIPED_OBS_NOISE='0', BIPED_MOTOR_DELAY='0,0',
                   BIPED_EVAL_CMD=','.join(str(v) for v in command), BIPED_DRIVE_SEED=str(seed))
    profile['NEXUS_SUBSTEP_REFRESH'] = str(substep_refresh)
    env.update(profile)
    return env, profile


def summarize_rollout(value, command, seconds):
    """Pose-difference measurements only; never label these as native gyro data."""
    dt = value.get('dt')
    if not isinstance(dt, (float, int)) or abs(dt - .02) > 1e-8:
        raise ValueError('Unexpected Zealot control interval')
    base = np.asarray(value.get('base'), dtype=float)
    joints = np.asarray(value.get('joints'), dtype=float)
    expected = round(seconds / dt) + 1
    if base.shape != (expected, 7) or joints.shape != (expected, 12):
        raise ValueError('Incomplete Zealot measured trajectory')
    if not np.isfinite(base).all() or not np.isfinite(joints).all():
        raise ValueError('Nonfinite Zealot measured trajectory')
    norm = np.linalg.norm(base[:, 3:], axis=1)
    if not np.all(np.abs(norm - 1) < .002):
        raise ValueError('Invalid measured base quaternion')
    resets = value.get('resets')
    if (not isinstance(resets, list) or len(set(resets)) != len(resets)
            or any(type(step) is not int or not 0 <= step < expected - 1 for step in resets)):
        raise ValueError('Invalid Zealot reset history')
    x, y, z, w = (base[:, i] / norm for i in range(3, 7))
    yaw = np.unwrap(np.arctan2(2 * (w * z + x * y), 1 - 2 * (y * y + z * z)))
    velocity = np.diff(base[:, :2], axis=0) / dt
    rate = np.diff(yaw) / dt
    c, s = np.cos(yaw[1:]), np.sin(yaw[1:])
    local_velocity = np.column_stack((c * velocity[:, 0] + s * velocity[:, 1],
                                      -s * velocity[:, 0] + c * velocity[:, 1]))
    valid = np.ones(expected - 1, dtype=bool)
    valid[resets] = False  # Never difference across a reset teleport.
    planar = float(np.sqrt(np.mean(np.sum((local_velocity[valid] - command[:2]) ** 2, axis=1)))) if valid.any() else None
    yaw_rmse = float(np.sqrt(np.mean((rate[valid] - command[2]) ** 2))) if valid.any() else None
    return dict(frames=expected, dt=dt, reset_count=len(resets), reset_steps=resets,
                interrupted=bool(resets), finite=True, planar_velocity_rmse_m_s=planar,
                pose_yaw_rate_rmse_rad_s=yaw_rmse,
                net_displacement_m=None if resets else (base[-1, :3] - base[0, :3]).tolist(),
                minimum_base_height_m=float(base[:, 2].min()),
                surviving_pose_segments_only=True, terminal_pose_retained=False,
                scope='Rounded source-drive poses; interrupted runs omit terminal poses; not native gyro or gait qualification',
                gait_certified=False)


def validate_training_state(tensors, state):
    if not all(np.isfinite(value).all() for value in tensors.values()):
        raise RuntimeError('Nonfinite trained policy tensors')
    for key, value in state.items():
        # The source trainer deliberately uses -inf until its best-policy
        # warm-up has finished. This is bookkeeping, never a network parameter.
        if key == 'best_ema' and value.shape == (1,) and np.isneginf(value[0]):
            continue
        if not np.isfinite(value).all():
            raise RuntimeError(f'Nonfinite optimizer state: {key}')
    counters = {}
    for key in ('gstep', 'iter_done'):
        value = np.asarray(state.get(key))
        if value.shape != (1,) or not np.isfinite(value[0]) or value[0] < 1 or value[0] != round(value[0]):
            raise RuntimeError(f'Invalid completed optimizer counter: {key}')
        counters[key] = int(value[0])
    moments = [value for key, value in state.items() if key.startswith('actor.mw_')]
    if not moments or not any(np.any(value != 0) for value in moments):
        raise RuntimeError('The saved actor has no nonzero optimizer moments')
    return dict(**counters, best_reward_initialized=bool(np.isfinite(state['best_ema']).all()))


def probe(checkpoint, *, command=(.3, 0., 0.), seconds=2., output=None, seed=42):
    command = np.asarray(command, dtype=float)
    if command.shape != (3,) or not np.isfinite(command).all() or (np.abs(command) > 1).any():
        raise ValueError('Baseline command requires three finite velocities within +/-1')
    if not math.isfinite(seconds) or not .2 <= seconds <= 20 or abs(seconds / .02 - round(seconds / .02)) > 1e-6:
        raise ValueError('Baseline duration must be 0.2..20s in control intervals')
    if not stack.current():
        raise RuntimeError('Zealot build is missing or stale; run the canonical zealot-setup action first')
    source = Path(checkpoint).resolve(strict=True)
    actor_header(source)
    digest = hashlib.sha256(source.read_bytes()).hexdigest()
    models = stack.STACK / 'models'
    models.mkdir(exist_ok=True)
    model = models / (digest + '.safetensors')
    if not model.exists():
        pending = model.with_suffix('.pending')
        shutil.copyfile(source, pending)
        if hashlib.sha256(pending.read_bytes()).hexdigest() != digest:
            raise ValueError('Source model changed during import')
        pending.replace(model)
    if hashlib.sha256(model.read_bytes()).hexdigest() != digest:
        raise ValueError('Cached original model differs from its identity')
    destination = Path(output).resolve() if output else stack.WORK / ('probe-' + uuid.uuid4().hex[:12])
    if not destination.is_relative_to(stack.ROOT.resolve()):
        raise ValueError('Zealot probe output must stay in this project')
    destination.mkdir(parents=True, exist_ok=False)
    env, profile = baseline_environment(command.tolist(), seed)
    args = [str(stack.executable('biped_drive')), *map(str, command), str(seconds), str(model),
            str(destination / 'drive.csv'), str(destination / 'drive.json')]
    report = dict(schema='dorobot.zealot-reference-probe.v1', phase='running',
                  source=stack.source_identity(), model_sha256=digest,
                  robot_asset_sha256=hashlib.sha256(Path(profile['BIPED_MJCF']).read_bytes()).hexdigest(),
                  profile=profile, command=command.tolist(), seconds=seconds,
                  training_performed=False, model_success_certified=False)
    atomic_json(destination / 'report.json', report)
    started = time.monotonic()
    try:
        with (destination / 'stdout.log').open('wb') as stdout, (destination / 'stderr.log').open('wb') as stderr:
            result = subprocess.run(args, cwd=stack.STACK / 'zealot', env=env,
                                    stdout=stdout, stderr=stderr, timeout=180, check=False,
                                    **({'creationflags': subprocess.CREATE_NO_WINDOW} if os.name == 'nt' else {}))
        report['exit_code'] = result.returncode
        if result.returncode:
            raise RuntimeError(f'Zealot reference exited {result.returncode}; inspect {destination / "stderr.log"}')
        value = json.loads((destination / 'drive.json').read_text(encoding='utf-8'))
        report['measurements'] = summarize_rollout(value, command, seconds)
        diagnostics = (destination / 'stderr.log').read_text(encoding='utf-8', errors='replace')
        report['adapter_diagnostics'] = [line for line in diagnostics.splitlines() if line.startswith('[dorobot-gpu]')]
        report['phase'] = 'completed'
    except Exception as error:
        report.update(phase='failed', error=str(error))
        raise
    finally:
        report['wall_seconds'] = time.monotonic() - started
        atomic_json(destination / 'report.json', report)
    print(json.dumps(dict(output=str(destination), **report), indent=2))
    return report


def training_probe(*, output=None):
    """One real rollout/PPO update followed by complete-checkpoint reload.

    Fresh random weights are used only to test optimization and persistence.
    They are never published as a useful locomotion model.
    """
    from safetensors.numpy import load_file
    if not stack.current():
        raise RuntimeError('Zealot build is missing or stale; run zealot-setup first')
    destination = Path(output).resolve() if output else stack.WORK / ('training-' + uuid.uuid4().hex[:12])
    if not destination.is_relative_to(stack.ROOT.resolve()):
        raise ValueError('Zealot training-probe output must stay in this project')
    destination.mkdir(parents=True, exist_ok=False)
    model = destination / 'smoke.safetensors'
    env, profile = baseline_environment([.3, 0., 0.])
    env['BIPED_RESET_VEL'] = '0'
    env['BIPED_CUTILE_GEMM'] = '0'
    profile.update(BIPED_RESET_VEL='0', BIPED_CUTILE_GEMM='0')
    report = dict(schema='dorobot.zealot-training-probe.v1', phase='running',
                  source=stack.source_identity(), profile=profile,
                  iterations_per_launch=1, num_envs=32, model_success_certified=False, launches=[])
    atomic_json(destination / 'report.json', report)
    started = time.monotonic()
    try:
        for mode in ('fresh', 'resume'):
            before = hashlib.sha256(model.read_bytes()).hexdigest() if model.exists() else None
            with (destination / f'{mode}.stdout.log').open('wb') as stdout, (destination / f'{mode}.stderr.log').open('wb') as stderr:
                result = subprocess.run([str(stack.executable('biped_train_gpu')), '1', '32', str(model)],
                                        cwd=stack.STACK / 'zealot', env=env, stdout=stdout, stderr=stderr,
                                        timeout=180, check=False,
                                        **({'creationflags': subprocess.CREATE_NO_WINDOW} if os.name == 'nt' else {}))
            if result.returncode:
                raise RuntimeError(f'Zealot {mode} update exited {result.returncode}; see its stderr log')
            sidecar = Path(str(model) + '.train')
            if not model.is_file() or not sidecar.is_file():
                raise RuntimeError('Zealot did not save both weights and optimizer state')
            tensors, state = load_file(str(model)), load_file(str(sidecar))
            counters = validate_training_state(tensors, state)
            text = (destination / f'{mode}.stdout.log').read_text(encoding='utf-8', errors='replace')
            if mode == 'resume' and 'optimizer state restored' not in text:
                raise RuntimeError('Resume did not acknowledge actual optimizer restoration')
            after = hashlib.sha256(model.read_bytes()).hexdigest()
            if mode == 'resume' and after == before:
                raise RuntimeError('Resumed optimizer did not change the checkpoint')
            if mode == 'resume' and counters['gstep'] <= report['launches'][-1]['optimizer_counters']['gstep']:
                raise RuntimeError('Resumed optimizer did not advance its restored step')
            report['launches'].append(dict(mode=mode, exit_code=result.returncode, weights_sha256=after,
                optimizer_sha256=hashlib.sha256(sidecar.read_bytes()).hexdigest(), finite=True,
                optimizer_counters=counters,
                optimizer_tensors=sorted(state), stdout=f'{mode}.stdout.log', stderr=f'{mode}.stderr.log'))
        report['phase'] = 'completed'
    except Exception as error:
        report.update(phase='failed', error=str(error))
        raise
    finally:
        report['wall_seconds'] = time.monotonic() - started
        atomic_json(destination / 'report.json', report)
    print(json.dumps(dict(output=str(destination), **report), indent=2))
    return report


def interactive_probe(checkpoint, *, command=(.3, 0., 0.), seconds=10., output=None, substep_refresh=0, seed=42):
    """Measure the live worker, preserving terminal frames and source observations."""
    from zealot_native import NativeZealot
    from locomotion import measured_quality
    command = np.asarray(command, dtype=float)
    if command.shape != (3,) or not np.isfinite(command).all() or (np.abs(command) > 1).any():
        raise ValueError('Invalid reference command')
    if not math.isfinite(seconds) or not .2 <= seconds <= 20:
        raise ValueError('Reference duration must be 0.2..20s')
    destination = Path(output).resolve() if output else stack.WORK / ('interactive-' + uuid.uuid4().hex[:12])
    if not destination.is_relative_to(stack.ROOT.resolve()):
        raise ValueError('Reference output must stay in this project')
    destination.mkdir(parents=True, exist_ok=False)
    report = dict(schema='dorobot.zealot-interactive-probe.v1', phase='running',
                  command=command.tolist(), seconds=seconds, seed=seed, source=stack.source_identity(),
                  training_performed=False, model_success_certified=False)
    atomic_json(destination / 'report.json', report)
    native = None
    started = time.monotonic()
    try:
        native = NativeZealot(checkpoint, command=command.tolist(), substep_refresh=substep_refresh,seed=seed)
        report['profile'] = native.profile
        report['diagnostic_variant'] = bool(substep_refresh)
        initial = native.initial_state
        blocks = np.asarray(initial['observation']).reshape(5, 79)
        expected = np.array([*command, 0.])
        if not np.allclose(blocks[:, 12:16], expected, atol=1e-7, rtol=0):
            raise RuntimeError('Initial history does not contain the exact commanded velocity')
        samples = []
        def heading(frame):
            x, y, z, w = frame['base_rotation_xyzw']
            return math.atan2(2 * (w * z + x * y), 1 - 2 * (y * y + z * z))
        with (destination / 'states.jsonl').open('w', encoding='utf-8') as output_stream:
            output_stream.write(json.dumps(initial, allow_nan=False) + '\n')
            for index in range(round(seconds / .02)):
                frame = native.request('step')
                if frame['sequence'] != index + 1 or frame['epoch'] != initial['epoch']:
                    raise RuntimeError('Interactive state sequence or reset generation changed')
                output_stream.write(json.dumps(frame, allow_nan=False) + '\n')
                critic = frame['critic_observation']
                x, y, z, w = frame['base_rotation_xyzw']
                tilt = math.degrees(math.acos(float(np.clip(1 - 2 * (x * x + y * y), -1, 1))))
                samples.append(dict(body_velocity=critic[82:85] + critic[79:82],
                    pelvis_position=frame['base_position'], pelvis_height=frame['base_position'][2],
                    pelvis_yaw=heading(frame), tilt_degrees=tilt))
                if frame['terminal']:
                    break
        report['quality'] = measured_quality(samples, command, not frame['terminal'], frame['sim_time'],
            initial['base_position'], heading(initial), {})
        report.update(phase='completed', initial_command_history_verified=True, frames=len(samples) + 1,
            terminal=frame['terminal'], fell=frame['fell'], terminal_pose_retained=True,
            net_displacement_m=(np.array(frame['base_position']) - initial['base_position']).tolist())
    except Exception as error:
        report.update(phase='failed', error=str(error))
        raise
    finally:
        if native:
            native.close()
            report['native_exit_code'] = native.process.returncode
            report['native_log'] = str(native.log_path)
        report['wall_seconds'] = time.monotonic() - started
        atomic_json(destination / 'report.json', report)
    print(json.dumps(dict(output=str(destination), **report), indent=2))
    return report


if __name__ == '__main__':
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--checkpoint', type=Path)
    parser.add_argument('--training', action='store_true')
    parser.add_argument('--interactive', action='store_true')
    parser.add_argument('--substep-refresh', type=int, choices=(0, 1), default=0,
                        help='Explicit interactive physics diagnostic; 0 is the locked baseline')
    parser.add_argument('--command', type=float, nargs=3, default=[.3, 0., 0.])
    parser.add_argument('--seconds', type=float, default=2.)
    parser.add_argument('--output', type=Path)
    args = parser.parse_args()
    if args.training:
        training_probe(output=args.output)
    elif args.interactive and args.checkpoint:
        interactive_probe(args.checkpoint, command=args.command, seconds=args.seconds, output=args.output,
                          substep_refresh=args.substep_refresh)
    elif args.checkpoint:
        probe(args.checkpoint, command=args.command, seconds=args.seconds, output=args.output)
    else:
        parser.error('Supply --checkpoint or --training')

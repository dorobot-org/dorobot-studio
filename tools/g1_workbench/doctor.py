"""Finite, reproducible runtime probe. Does not start a server or alter recordings."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import importlib.metadata
import json
import platform
import sys
import time
import traceback
from pathlib import Path

from identity import ROOT, source_revision


def physics_probe(out):
    import numpy as np
    from PIL import Image
    from simulation import Simulation, CAMERAS
    simulation = Simulation()
    try:
        start = simulation.observation().copy()
        simulation.command({'left_elbow_joint': 1.0, 'right_elbow_joint': 1.0})
        durations=[]
        begin=time.perf_counter()
        for _ in range(100):
            before=time.perf_counter();simulation.step();durations.append(time.perf_counter()-before)
        control_wall=time.perf_counter()-begin
        assert np.isfinite(simulation.physics.positions).all(), 'Nonfinite physics state'
        assert simulation.observation()[3] - start[3] > .1, 'Left elbow did not move'
        assert simulation.observation()[10] - start[10] > .1, 'Right elbow did not move'
        state, images, depths = simulation.capture()
        camera_results = {}
        for camera in CAMERAS:
            rgb, depth = images[camera], depths[camera]
            assert rgb.shape == (480, 640, 3) and rgb.dtype == np.uint8
            assert rgb.std() > 1, f'{camera}: blank RGB frame'
            assert depth.shape == (480, 640) and depth.dtype == np.float32
            assert np.isfinite(depth).all() and (depth > 0).any(), f'{camera}: no valid depth'
            Image.fromarray(rgb).save(out / f'{camera}.png')
            np.save(out / f'{camera}-depth.npy', depth)
            camera_results[camera] = dict(rgb_shape=list(rgb.shape),
                                         valid_depth_fraction=float((depth > 0).mean()),
                                         min_positive_depth=float(depth[depth > 0].min()))
        Image.fromarray(simulation.render()).save(out / 'overview.png')
        renderer=simulation.renderer.info()
        return dict(status='passed', engine=simulation.physics.identity, scene_sha256=simulation.digest,
                    cameras=camera_results, renderer=renderer, control='both measured elbows',
                    control_wall_seconds=control_wall,simulated_seconds=simulation.time,
                    control_step_ms_p50=float(np.percentile(durations,50)*1000),
                    control_step_ms_p95=float(np.percentile(durations,95)*1000),
                    realtime_factor=simulation.time/control_wall,
                    physics_thread='worker (same ownership pattern as runtime)', state=state)
    finally:
        simulation.close()


def torch_probe(device, out):
    import torch
    from devices import execution_profile
    torch.set_num_threads(2)
    execution = execution_profile(device, torch=torch)
    selected = execution['device']
    model = torch.nn.Sequential(torch.nn.Linear(16, 32), torch.nn.Tanh(), torch.nn.Linear(32, 16)).to(selected)
    optimizer = torch.optim.AdamW(model.parameters())
    x = torch.ones(2, 16, device=selected)
    before = model(x).detach().cpu()
    loss = model(x).square().mean()
    loss.backward(); optimizer.step()
    after = model(x).detach().cpu()
    assert torch.isfinite(after).all() and not torch.equal(before, after)
    torch.save(model.cpu().state_dict(), out / 'device-probe.pt')
    restored = torch.nn.Sequential(torch.nn.Linear(16, 32), torch.nn.Tanh(), torch.nn.Linear(32, 16))
    restored.load_state_dict(torch.load(out / 'device-probe.pt', weights_only=True, map_location='cpu'))
    torch.testing.assert_close(restored.to(selected)(x).detach().cpu(), after)
    return dict(status='passed', execution=execution, loss=float(loss.detach().cpu()),
                scope='small MLP optimizer step and checkpoint reload; not VLA compatibility')


def vla_probe(checkpoint, device, out):
    import torch
    import numpy as np
    from PIL import Image
    from devices import execution_profile
    from simulation import ACTION_NAMES, CAMERAS
    from vla import setup_policy, CONTRACT
    from lerobot.policies.smolvla.processor_smolvla import make_smolvla_pre_post_processors
    path = Path(checkpoint).resolve()
    manifest = json.loads((path/'g1-contract.json').read_text(encoding='utf-8'))
    physics = json.loads((out/'report.json').read_text(encoding='utf-8'))['physics']
    if manifest['schema'] != CONTRACT or manifest['action_names'] != ACTION_NAMES or manifest['model_sha256'] != physics['scene_sha256']:
        raise ValueError('Checkpoint does not match this scene/action contract')
    policy = setup_policy(device, path)
    stats = json.loads((path/'dataset-stats.json').read_text(encoding='utf-8'))
    stats = {key: {name: torch.tensor(value, dtype=torch.float32) for name, value in fields.items()} for key, fields in stats.items()}
    pre, post = make_smolvla_pre_post_processors(policy.config, stats)
    def observation():
        state = physics['state']['observation']
        value = {'task': manifest['task']['instruction'], 'observation.state': torch.tensor(state, dtype=torch.float32)}
        for index, camera in enumerate(CAMERAS):
            array = np.array(Image.open(out/f'{camera}.png').convert('RGB'), copy=True)
            value[f'observation.images.camera{index+1}'] = torch.from_numpy(array).permute(2, 0, 1).float()/255.
        return value
    with torch.inference_mode():
        policy.reset()
        action = post(policy.select_action(pre(observation()))).detach().cpu().reshape(-1)
    assert action.numel() == 16 and torch.isfinite(action).all()
    # One real flow-matching optimization step checks backward kernels too. This is
    # a compatibility probe on the observed pose, not a training or task-success run.
    value = observation()
    value['action'] = torch.tensor(physics['state']['action'], dtype=torch.float32).repeat(1, policy.config.chunk_size, 1)
    value['action_is_pad'] = torch.zeros(1, policy.config.chunk_size, dtype=torch.bool)
    policy.train()
    optimizer = torch.optim.AdamW([p for p in policy.parameters() if p.requires_grad], lr=1e-4)
    loss, _ = policy(pre(value))
    assert torch.isfinite(loss)
    loss.backward(); torch.nn.utils.clip_grad_norm_(policy.parameters(), 10); optimizer.step()
    return dict(status='passed', execution=execution_profile(device, torch=torch),
                checkpoint=str(path), action=action.tolist(), loss=float(loss.detach().cpu()),
                scope='actual three-image/language inference and one flow-loss optimizer step; no task-success claim')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--device', default='auto', choices=['auto', 'cpu', 'mps', 'cuda'])
    parser.add_argument('--checkpoint', type=Path)
    args = parser.parse_args()
    out = ROOT/'tmp/g1-workbench/nexus-migration/compatibility'/sys.platform/args.device
    out.mkdir(parents=True, exist_ok=True)
    report = dict(platform=platform.platform(), machine=platform.machine(), python=sys.version,
                  source_revision=source_revision(), tested_at=time.strftime('%Y-%m-%dT%H:%M:%S%z'),
                  is_wsl='microsoft' in platform.release().lower(),
                  scope='finite backend probe; native GUI and other operating systems are not verified')
    report['packages'] = {name: importlib.metadata.version(name) for name in ('numpy', 'Pillow')}
    failed = False
    def save():
        (out/'report.json').write_text(json.dumps(report, indent=2, allow_nan=False)+'\n', encoding='utf-8')
    for name, call in [('physics', lambda: physics_probe(out)), ('torch', lambda: torch_probe(args.device, out))]:
        try:
            if name == 'torch':
                try: importlib.metadata.version('torch')
                except importlib.metadata.PackageNotFoundError:
                    report[name] = dict(status='not_installed', reason='Optional training environment has not been installed')
                    continue
                report[name] = call()
            else:
                with ThreadPoolExecutor(max_workers=1) as executor:
                    report[name] = executor.submit(call).result()
        except Exception as error:
            traceback.print_exc(); report[name] = dict(status='failed', error=str(error)); failed = True
        save()
    if args.checkpoint:
        try: report['vla'] = vla_probe(args.checkpoint, args.device, out)
        except Exception as error:
            traceback.print_exc(); report['vla'] = dict(status='failed', error=str(error)); failed = True
    report['result'] = 'failed' if failed else 'passed_installed_components'
    save()
    print(json.dumps({k: v for k, v in report.items() if k not in ('physics', 'vla')}, indent=2))
    print(f'Evidence: {out}')
    return int(failed)


if __name__ == '__main__': sys.exit(main())

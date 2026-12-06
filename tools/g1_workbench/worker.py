"""Canonical isolated worker entry: JSON configuration is retained next to its results."""
import argparse
import json
import os
from pathlib import Path
import threading
import time

PARENT_GRACE_SECONDS=15


def watch_parent(config,descriptor):
    """EOF is ownership loss, without looking up or signalling a reusable PID."""
    finished=threading.Event()
    if descriptor is None:return finished
    def watch():
        try:
            while os.read(descriptor,1):pass
        except OSError:pass
        finally:os.close(descriptor)
        if finished.is_set():return
        output=Path(config['output'])
        try:
            (output/'cancel').touch()
            pending=output/'parent-disconnect.json.pending'
            pending.write_text(json.dumps(dict(reason='Owning runtime control pipe closed',time=time.time(),
                grace_seconds=PARENT_GRACE_SECONDS)),encoding='utf-8')
            pending.replace(output/'parent-disconnect.json')
        finally:
            # Cooperative training saves its last complete checkpoint. A hung
            # import/driver is bounded too; terminate only this worker itself.
            if not finished.wait(PARENT_GRACE_SECONDS):os._exit(70)
    threading.Thread(target=watch,name='g1-worker-parent',daemon=True).start()
    return finished


def main():
    p=argparse.ArgumentParser(); p.add_argument('--config',required=True)
    parent=p.add_mutually_exclusive_group();parent.add_argument('--parent-fd',type=int);parent.add_argument('--parent-handle',type=int)
    args=p.parse_args()
    config=json.loads(Path(args.config).read_text(encoding='utf-8'))
    descriptor=args.parent_fd
    if args.parent_handle is not None:
        import msvcrt
        descriptor=msvcrt.open_osfhandle(args.parent_handle,os.O_RDONLY)
    finished=watch_parent(config,descriptor)
    from machine_telemetry import machine_telemetry
    try:
        with machine_telemetry(config):run_job(config)
    finally:finished.set()


def run_job(config):
    # Limit CPU contention with UI and simulation. The GPU is selected by the training configuration.
    os.environ.setdefault('OMP_NUM_THREADS','2')
    if config['kind']=='task_package':
        from task_packages import export_task_package as run
    elif config['kind'].startswith('rl_'):
        from rl import run
    elif config['kind']=='dataset_release':
        from workflow_snapshots import run_release as run
    elif config['kind'].startswith('locomotion_'):
        if config.get('backend') == 'zealot-nexus':
            from native_profiles import job_runner
            run=job_runner(config)
        else:
            if config.get('backend') not in (None,'sb3-nexus'):
                raise ValueError('Unknown locomotion backend; no automatic fallback is permitted')
            from locomotion import run
    else:
        from vla import run
    try:
        if config['kind']=='vla_test':
            from dataset import Store
            from robot_contracts import is_hand_e
            task=config.get('task_snapshot') or Store(config['data_root']).task(config['task_id'])
            if is_hand_e(task):
                from hand_e_adapters import validate_task
                from ur3_hand_e_release import published_model,require_task_operation,default_operation
                validate_task(task)
                operation=require_task_operation(task,default_operation())
                if config.get('operation_contract',operation)!=operation:raise ValueError('Hand-E evaluation operation differs from frozen task')
                config=dict(config,operation_contract=operation)
                run(config,runtime_model=published_model(operation=operation))
            else:run(config)
        else:run(config)
    except InterruptedError:
        if not (Path(config['output'])/'cancel').exists():raise
        from dataset import atomic_json
        atomic_json(Path(config['output'])/'progress.json',dict(phase='cancelled'))
    except Exception as error:
        from dataset import atomic_json
        atomic_json(Path(config['output'])/'error.json',dict(type=type(error).__name__,message=str(error)))
        raise


if __name__=='__main__': main()

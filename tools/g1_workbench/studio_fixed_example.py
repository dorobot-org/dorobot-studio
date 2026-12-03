"""Explicit, measured preparation for retained single-example diagnostics.

This is a scene operation, never a skill or task-success assessment. It reuses
the original episode initializer without running a teacher or a policy.
"""
import copy


def require_fixed_example(manifest, parameters):
    from studio_models import diagnostic_request
    diagnostic_request(manifest, parameters)
    scope = manifest.get('sampling_scope') or {}
    if (manifest.get('diagnostic_only') is not True
            or scope.get('kind') != 'single-training-episode-overfit'
            or len(scope.get('episode_ids', [])) != 1):
        raise ValueError('Fixed-example preparation requires a retained single-episode diagnostic model')
    task = manifest['task']
    workflow = task['workflow']
    variation = workflow['collection']['variation']
    if (manifest['physics_contract']['base_mode'] != 'fixed'
            or workflow['success']['kind'] != 'pick-place'
            or variation['position_jitter_m'] != 0
            or variation['yaw_jitter_rad'] != 0):
        raise ValueError('Fixed-example preparation requires the frozen fixed-base, zero-jitter pick-place domain')
    return scope


def prepare_fixed_example(runtime, task, manifest, parameters):
    from studio_task_contract import require_same_physical_task
    require_fixed_example(manifest, parameters)
    require_same_physical_task(manifest['task'], task)
    return _prepare_initial_state(runtime, task, diagnostic_episode=parameters['diagnostic_episode'])


def prepare_task_initial_state(runtime, task, parameters):
    """Explicit first task sample, independent of any model/diagnostic metadata."""
    if parameters.get('confirmed_task_initial_state') is not True:
        raise ValueError('Confirm the explicit task initial-state reset first')
    workflow = task['workflow']
    variation = workflow['collection']['variation']
    if (task.get('robot_contract', {}).get('profile_id') != 'g1-23dof-rev-1-0-dex1-3cam-candidate-v1'
            or task.get('physics_contract', {}).get('base_mode') != 'fixed'
            or workflow.get('template_id') != 'pick-place-left'
            or workflow['success']['kind'] != 'pick-place'
            or variation['position_jitter_m'] != 0 or variation['yaw_jitter_rad'] != 0):
        raise ValueError('Task preparation supports only the adapted fixed G1 woodblock zero-jitter task')
    return _prepare_initial_state(runtime, task, preparation='task-first-example')


def _prepare_initial_state(runtime, task, *, diagnostic_episode=None, preparation='fixed-diagnostic-example'):
    from grasp_task import setup_episode, posture_profile
    import numpy as np
    if (runtime.running or runtime.collection or runtime.store.active or runtime.modules.active
            or getattr(runtime.modules, 'future', None) or getattr(runtime, 'collection_stopping', False)
            or runtime.native_motion or runtime.policy is not None
            or runtime.studio_evaluator is not None or runtime.studio_home is not None
            or getattr(runtime, 'lease', None) or getattr(runtime, 'agent', None)
            or getattr(runtime, 'replay', None) or getattr(runtime, 'observer', None)):
        raise ValueError('Stop all controllers/capture and unload the model before explicit fixed-example preparation')
    if runtime.sim.physics.base_mode != 'fixed':
        raise ValueError('Fixed-example preparation requires the loaded fixed-base scene')
    seed = task['workflow']['collection']['seed']
    # Clear the old assessment before setup can change even part of the world.
    runtime.studio_outcome = None
    evidence = dict(prepared=False, scene_reset=None, scene_reset_attempted=True,
        teacher_fallback=False, teacher_executed=False,
        simulation_only=True, diagnostic_episode=diagnostic_episode, preparation=preparation,
        seed=seed, index=0, position_index=0,
        task_success=None)
    def measure():
        condition = task['workflow']['success']
        expected = np.asarray(task['workflow']['collection']['variation']['object_positions_m'][0], dtype=float)
        actual = np.asarray(runtime.sim.physics.world_from_objects[condition['object_id']], dtype=float)[:3, 3]
        measured = dict(zip(runtime.sim.names, runtime.sim.physics.positions))
        ready = posture_profile(task)['ready_arm']
        position_error = float(np.linalg.norm(actual - expected))
        joint_error = max(abs(float(measured[name]) - value) for name, value in ready.items())
        finite = lambda value: float(value) if np.isfinite(value) else None
        measurement = dict(object_position_error_m=finite(position_error), maximum_joint_error_rad=finite(joint_error),
            object_position_tolerance_m=.001, joint_tolerance_rad=.02,
            object_position_m=[finite(value) for value in actual], sim_time=finite(runtime.sim.time), sequence=int(runtime.sim.sequence))
        return measurement, position_error, joint_error
    try:
        context = setup_episode(runtime.sim, task, seed=seed, index=0, position_index=0)
        evidence.update(scene_reset=True, initialization=copy.deepcopy(context))
        evidence['measurement'], position_error, joint_error = measure()
        if (not np.isfinite(position_error) or not np.isfinite(joint_error)
                or position_error > .001 or joint_error > .02):
            raise ValueError('Explicit fixed-example preparation failed measured initial-pose tolerances')
    except Exception as error:
        if 'measurement' not in evidence:
            try:evidence['measurement'] = measure()[0]
            except Exception as measurement_error:evidence['measurement_error'] = str(measurement_error)
        error.evidence = dict(getattr(error, 'evidence', {}), **evidence)
        raise
    return dict(evidence, prepared=True,
        message='Scene explicitly initialized and measured; task success remains unassessed')

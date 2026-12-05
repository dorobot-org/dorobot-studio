"""Hand-E data capability checks and one bounded, local adapter qualification.

Qualification uses the production learner and policy transport. It never grants
catalogue readiness and never certifies learned task quality.
"""
import json
import hashlib
import math
import os
from pathlib import Path

from ur3_hand_e_model import canonical


def validate_task(task, *, prepared_model=None):
    from robot_contracts import resolve_robot_contract, data_physics, validate_hand_e_operation
    from scene_profiles import is_rgbd_sensor_profile
    from task_workflows import resolve_workflow, UR3_BLOCK_TEMPLATE
    from ur3_hand_e_release import MODEL_SHA256, ASSEMBLY_SHA256, ENVIRONMENT_ID
    robot = resolve_robot_contract(task, verify_model=True, prepared_model=prepared_model)
    operation = validate_hand_e_operation(task.get('operation_contract'), robot)
    data_physics(task)
    if (robot['model_sha256'] != MODEL_SHA256 or operation['assembly_sha256'] != ASSEMBLY_SHA256
            or operation['environment_contract'] != task.get('environment_contract')
            or operation['physics_contract'] != task.get('physics_contract')
            or not is_rgbd_sensor_profile(task.get('observation_profile'))):
        raise ValueError('Hand-E training task/model/operation/physics/camera identity differs')
    workflow = resolve_workflow(task)
    if workflow['success']['kind'] == 'pick-place' and (workflow['template_id'] != UR3_BLOCK_TEMPLATE
            or task['environment_contract']['id'] != ENVIRONMENT_ID):
        raise ValueError('Hand-E pick-place requires its own frozen block teacher/evaluator contract')
    return robot, operation


def validate_policy_task(task):
    """Portable metadata validation; no local asset discovery during import."""
    from task_workflows import resolve_workflow, UR3_BLOCK_TEMPLATE
    from robot_contracts import resolve_robot_contract, validate_hand_e_operation, data_physics
    from ur3_hand_e_release import ENVIRONMENT_ID
    workflow = resolve_workflow(task)
    if workflow['success']['kind'] != 'pick-place':
        return
    if workflow['template_id'] != UR3_BLOCK_TEMPLATE:
        raise ValueError('Hand-E pick-place requires its own frozen block teacher/evaluator contract')
    operation = validate_hand_e_operation(task.get('operation_contract'), resolve_robot_contract(task))
    data_physics(task)
    if (workflow['template_id'] != UR3_BLOCK_TEMPLATE or task['environment_contract']['id'] != ENVIRONMENT_ID
            or operation['environment_contract'] != task['environment_contract']
            or operation['physics_contract'] != task['physics_contract']):
        raise ValueError('Hand-E pick-place requires its own frozen block teacher/evaluator contract')


_ISSUER = object()


class _Qualification:
    def __init__(self, issuer, root, task, prepared, output):
        if issuer is not _ISSUER:
            raise ValueError('Use the canonical verified bundle qualification entry')
        self.root = Path(root).resolve()
        self.output = Path(output).resolve()
        self.task_bytes = canonical(task)
        self.prepared = prepared

    def training(self, config, task, prepared):
        expected = dict(kind='vla_train', device='cpu', steps=2, batch_size=1, microbatch_size=1)
        if (any(config.get(k) != v for k, v in expected.items()) or config.get('checkpoint')
                or prepared is not self.prepared or canonical(task) != self.task_bytes
                or Path(config['data_root']).resolve() != self.root/'workbench-data'
                or Path(config['output']).resolve() != self.output):
            raise ValueError('Hand-E qualification is limited to its verified bundle and two fresh CPU updates')
        validate_task(task, prepared_model=prepared)

    def policy(self, checkpoint, task, scene, device):
        from robot_contracts import require_hand_e_scene
        if (device != 'cpu' or canonical(task) != self.task_bytes
                or Path(checkpoint).resolve() != self.output/'policy'):
            raise ValueError('Hand-E qualification policy must be the just-trained CPU checkpoint')
        def read(name):
            from ur3_hand_e_model import safe_file
            return json.loads(safe_file(self.output, name).read_text(encoding='utf-8'))
        summary = read('training-summary.json')
        expected = dict(requested_steps=2, completed_steps=2, training_step=2,
                        batch_size=1, microbatch_size=1, samples=2, requested_samples=2)
        if (any(summary.get(k) != v for k, v in expected.items()) or summary.get('cancelled') is not False
                or summary.get('execution', {}).get('device') != 'cpu'
                or Path(summary.get('checkpoint', '')).resolve() != self.output/'policy'):
            raise ValueError('Hand-E qualification requires two completed actual optimizer updates')
        config = read('config.json')
        self.training(config, task, self.prepared)
        spec = json.loads((self.root/'training-spec.json').read_text(encoding='utf-8'))
        manifest = read('policy/g1-contract.json')
        if (canonical(spec['task']) != self.task_bytes or canonical(config.get('task_snapshot')) != self.task_bytes
                or canonical(manifest.get('task')) != self.task_bytes
                or config.get('qualification_only') is not True
                or manifest.get('device') != 'cpu' or manifest.get('execution', {}).get('device') != 'cpu'
                or manifest.get('completed_steps') != 2 or manifest.get('training_step') != 2
                or manifest.get('cancelled') is not False
                or any(key in manifest for key in ('resume', 'source_checkpoint', 'source_training_step'))
                or any(manifest.get('training_recipe', {}).get(k) != v for k, v in
                       dict(batch_size=1, microbatch_size=1, additional_steps=2, requested_samples=2).items())
                or any(manifest.get(k) != v for k, v in dict(dataset_sha256=spec['validation']['dataset_sha256'],
                       dataset_release_id=spec['release_id'], dataset_release_sha256=spec['dataset_release_sha256']).items())):
            raise ValueError('Hand-E qualification checkpoint differs from its fresh verified CPU training run')
        metrics = read('metrics.json')
        if (not isinstance(metrics, list) or len(metrics) != 2
                or any(record.get('step') != index or record.get('lifetime_step') != index
                       or record.get('batch_size') != 1 or record.get('microbatch_size') != 1
                       or any(type(record.get(k)) not in (int, float) or not math.isfinite(record[k])
                              for k in ('loss', 'gradient_norm', 'learning_rate'))
                       for index, record in enumerate(metrics, 1))):
            raise ValueError('Hand-E qualification requires both finite actual CPU update records')
        validate_task(task, prepared_model=self.prepared)
        require_hand_e_scene(task, scene)

    def policy_launch_claims(self, checkpoint, task, scene, device):
        """Freeze this launch only; these claims never become checkpoint metadata.

        The child independently revalidates the portable bundle/release and all
        bytes below. A serialized approval flag or an issuer object is not proof.
        Hashing large weights happens only at this bounded qualification boundary.
        """
        self.policy(checkpoint, task, scene, device)
        from ur3_hand_e_model import safe_file
        files = ['training-summary.json', 'config.json', 'metrics.json']
        for directory, dirs, names in os.walk(self.output/'policy', followlinks=False):
            for name in dirs:
                node = Path(directory)/name
                if node.is_symlink() or node.is_junction():
                    raise ValueError('Hand-E qualification checkpoint cannot contain linked directories')
            files.extend((Path(directory)/name).relative_to(self.output).as_posix() for name in names)
        snapshot = {}
        for name in sorted(files):
            path = safe_file(self.output, name)
            with path.open('rb') as stream:
                snapshot[name] = hashlib.file_digest(stream, 'sha256').hexdigest()
        bundle = {}
        for name in ('training-spec.json', 'bundle-manifest.json'):
            bundle[name] = hashlib.sha256(safe_file(self.root, name).read_bytes()).hexdigest()
        return canonical(dict(schema='dorobot.hand-e-policy-launch.v1', root=str(self.root),
            output=str(self.output), checkpoint=str(Path(checkpoint).resolve()), device=device,
            task=task, scene=scene, files=snapshot, bundle=bundle))


def verify_policy_launch_claims(claims, checkpoint, task, scene, device):
    """Child-side qualification: reconstruct authority from verified local bytes."""
    if type(claims) is not bytes:
        raise ValueError('Invalid Hand-E qualification launch proof')
    try:
        value = json.loads(claims)
        if (value['schema'] != 'dorobot.hand-e-policy-launch.v1' or device != 'cpu'
                or value['device'] != device or value['checkpoint'] != str(Path(checkpoint).resolve())
                or canonical(value['task']) != canonical(task) or canonical(value['scene']) != canonical(scene)):
            raise ValueError('Hand-E qualification launch identity differs')
        from train_bundle import verify_bundle
        root = Path(value['root'])
        spec, _, prepared = verify_bundle(root, return_prepared_model=True)
        context = qualification_for_bundle(root, spec, prepared, Path(value['output']))
        actual = context.policy_launch_claims(checkpoint, task, scene, device)
        if claims != actual:
            raise ValueError('Hand-E qualification launch proof bytes changed')
    except (KeyError, TypeError, json.JSONDecodeError) as error:
        raise ValueError('Invalid Hand-E qualification launch proof') from error


def qualification_for_bundle(root, spec, prepared, output):
    """Only the canonical CLI calls this after full bundle and release validation."""
    from data_releases import DataWorkspace
    validate_task(spec['task'], prepared_model=prepared)
    if spec['task']['observation_profile']['id'] != 'nexus-balanced-rgbd-v3':
        raise ValueError('New Hand-E adapter qualification requires actual corrected RGB-D v3 captures')
    if prepared is None or not spec.get('release_id'):
        raise ValueError('Hand-E qualification requires an actual reviewed immutable release')
    workspace = DataWorkspace(Path(root)/'workbench-data')
    report = workspace.validate_release(spec['release_id'], prepared_model=prepared)
    if not report['valid'] or report['dataset_sha256'] != spec['validation']['dataset_sha256']:
        raise ValueError('Hand-E qualification dataset validation failed')
    release = workspace.release(spec['release_id'])
    if len(release['episodes']) < 5:
        raise ValueError('Hand-E qualification requires all five actual anchor recordings')
    positions = set()
    for entry in release['episodes'].values():
        header = entry['header']; context = header.get('collection_context') or {}
        if (header.get('fixture') or header.get('success') is not True
                or context.get('generation_method') != 'ur3-hand-e-native-contact-teacher'
                or context.get('reference_teacher', {}).get('learned_policy') is not False):
            raise ValueError('Hand-E qualification requires actual successful native captures, not fixtures')
        positions.add(context.get('position_index'))
    if positions != set(range(5)):
        raise ValueError('Hand-E qualification requires five independent actual anchors')
    return _Qualification(_ISSUER, root, spec['task'], prepared, output)


def bounded_policy_probe(context, task):
    """One real same-tick prediction and five 20 ms controls; no teacher motion."""
    import time
    from dataset import atomic_json
    from simulation import Simulation
    from ur3_hand_e_factory import model_for_operation
    from robot_contracts import hand_e_selected_scene
    from module_runtime import hand_e_prediction_input
    from policy_session import PolicySession
    from policy_actions import project_policy_action
    _, operation = validate_task(task, prepared_model=context.prepared)
    model = model_for_operation(operation, prepared_directory=context.prepared.asset_root,
                                environment=operation['environment'],observation_profile=task['observation_profile']['id'])
    sim = Simulation(observation_profile=task['observation_profile']['id'], environment=operation['environment'], robot_model=model)
    session = None
    try:
        sim.reset()
        scene = hand_e_selected_scene(sim)
        session = PolicySession(context.output/'policy', model.digest, 'cpu', task,
                                expected_scene=scene, _adapter_qualification=context)
        deadline = time.monotonic()+300
        while session.status == 'loading' and time.monotonic() < deadline:
            session.poll(); time.sleep(.01)
        if session.status != 'ready':
            raise RuntimeError(session.error or 'Hand-E qualification policy loading timed out')
        value = hand_e_prediction_input(sim, task['instruction'])
        # Retain exactly the RGB bytes supplied to the production policy worker.
        from PIL import Image
        image_evidence = {}
        for name, rgb in zip(value['camera_names'], value['images'], strict=True):
            relative = 'qualification-input-'+name+'.png'
            Image.fromarray(rgb).save(context.output/relative)
            image_evidence[name] = dict(path=relative, shape=list(rgb.shape),
                rgb_sha256=hashlib.sha256(rgb.tobytes()).hexdigest(),
                minimum=int(rgb.min()),maximum=int(rgb.max()))
        if not session.submit(value):
            raise RuntimeError('Hand-E qualification prediction was not accepted')
        action = None; deadline = time.monotonic()+60
        while action is None and session.status == 'ready' and time.monotonic() < deadline:
            action = session.poll(); time.sleep(.01)
        if action is None:
            raise RuntimeError(session.error or 'Hand-E qualification prediction timed out')
        projected = project_policy_action(action, robot_model=model)
        before = dict(sequence=sim.sequence, sim_time=sim.time)
        sim.apply_action(projected['action'])
        controls = []
        for _ in range(5):
            sim.step(.02); controls.append(sim.state())
        evidence = dict(schema='dorobot.hand-e-adapter-qualification.v1', device='cpu',
            training_steps=2, learned_policy_success=False, task_success=None,
            source='actual-upstream-policy', teacher_motion_used=False,
            task=task, input_tick=before, scene=scene, action=action,
            input_state=value['state'],input_cameras=image_evidence,
            input_world_from_optical=value['world_from_optical'],
            projection=projected['projection'], controls=controls,
            evidence='Adapter execution only; no learned grasp quality claim')
        atomic_json(context.output/'hand-e-adapter-qualification.json', evidence)
        return evidence
    finally:
        if session is not None:session.close()
        sim.close()

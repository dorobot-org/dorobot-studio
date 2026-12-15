"""Compile job-local capture intent without rewriting static or historical tasks."""
import copy
import hashlib
import json
import math
import uuid

from task_workflows import normalize_workflow, resolve_workflow


def _sha(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(',', ':'),
                                    ensure_ascii=False, allow_nan=False).encode()).hexdigest()


def prepare_capture_plan(native_task, parameters, *, capture_id=None, external_controller=None,
                         existing_episodes=()):
    """Return effective_task, plan and ordered (route, payload) start_commands.

    effective_task is an unchanged detached copy, retaining the native task ID.
    execution_workflow is job-local; never write it back through studio/task/bind.
    capture_id should be the immutable Studio job ID; omitted IDs are unique.
    external_controller is an existing controller source observed by the caller,
    never an unverified field copied from UI parameters.
    """
    workflow = resolve_workflow(native_task)
    method = parameters.get('method', workflow['collection']['method'])
    if method not in ('agent', 'manual', 'external'):
        raise ValueError('Capture method must be agent, manual or external')
    episodes = parameters.get('episodes', workflow['collection']['target_episodes'])
    if type(episodes) is not int or not 1 <= episodes <= 100000:
        raise ValueError('Capture episodes must be an integer in 1..100000')
    timeout = workflow['success']['timeout_seconds']
    if 'timeout_sim_s' in parameters:
        legacy = parameters['timeout_sim_s']
        if (type(legacy) not in (int, float) or not math.isfinite(legacy)
                or legacy != timeout):
            raise ValueError('Capture timeout must match the frozen Task.conditions timeout; select a new task version to change it')
    if method == 'external' and (not isinstance(external_controller, str)
                                 or not external_controller.strip() or external_controller == 'manual'):
        raise ValueError('External capture requires an already configured and connected external controller')
    workflow['collection']['method'] = method
    existing_episodes = list(existing_episodes)
    counts = [0] * 5
    for episode in existing_episodes:
        position = (episode.get('collection_context') or {}).get('position_index')
        if (episode.get('task', {}).get('id') == native_task['id']
                and episode.get('status') == 'saved' and episode.get('success') is True
                and type(position) is int and 0 <= position < 5):
            counts[position] += 1
    # The existing pick/place teacher requires balanced five-anchor quotas.
    # Its admission workflow must retain that scope; agent/start separately
    # receives the exact number of new successes requested by this job.
    if method == 'agent':
        workflow['collection']['target_episodes'] = (
            (max(counts) + (episodes + 4) // 5) * 5
            if workflow['success']['kind'] == 'pick-place' else episodes)
    workflow = normalize_workflow(workflow, instruction=native_task['instruction'],
                                  physics=native_task.get('physics_contract'))
    stop_on_failure = parameters.get('stop_on_failure', False)
    if type(stop_on_failure) is not bool:
        raise ValueError('stop_on_failure must be boolean')
    source_ref = copy.deepcopy(native_task.get('studio_source_ref'))
    plan = dict(schema='dorobot.studio-capture-plan.v1', capture_id=capture_id or uuid.uuid4().hex,
                method=method, episodes=episodes, timeout_sim_s=timeout,
                source_task_id=native_task['id'], source_task_ref=source_ref,
                source_task_sha256=_sha(native_task), workflow=copy.deepcopy(workflow),
                task_id=native_task['id'], baseline_episode_ids=sorted({episode['id'] for episode in existing_episodes}),
                baseline_position_successes=counts,
                stop_on_failure=stop_on_failure,
                external_controller=external_controller if method == 'external' else None)
    if not isinstance(plan['capture_id'], str) or not plan['capture_id']:
        raise ValueError('Capture job identity must be a nonempty string')
    plan['sha256'] = _sha(plan)
    effective = copy.deepcopy(native_task)
    commands = [('collection/start', dict(task_id=effective['id']))]
    if method == 'agent':
        commands.append(('agent/start', dict(episodes=episodes, side=workflow['success']['side'],
                        seed=workflow['collection']['seed'], workflow=copy.deepcopy(workflow),
                        stop_on_failure=stop_on_failure)))
    return dict(effective_task=effective, execution_workflow=copy.deepcopy(workflow),
                plan=plan, start_commands=commands)


def is_auto_capture_done(snapshot, baseline_episode_ids, plan):
    """True only after enough new saved successes and an idle durable writer.

    False means keep waiting. Runtime/writer failure raises; manual/external
    always require explicit End. Once True, the caller must collection/stop and
    wait for collection_stopping to clear before publishing its DatasetRecord.
    """
    if plan['method'] != 'agent':
        return False
    if snapshot.get('error'):
        raise RuntimeError(str(snapshot['error']))
    sampling = snapshot.get('sampling') or {}
    if sampling.get('error') or sampling.get('phase') == 'failed':
        raise RuntimeError(str(sampling.get('error') or 'Capture writer failed'))
    terminal = snapshot.get('capture_result') or {}
    if (terminal.get('task_id') == plan['task_id']
            and terminal.get('phase') in ('failed', 'completion_failed', 'stopped')):
        raise RuntimeError(terminal.get('error') or 'Automatic capture stopped before successful completion')
    if snapshot.get('agent') is not None or snapshot.get('episode') is not None or sampling.get('phase') != 'idle':
        return False
    baseline = set(baseline_episode_ids) | set(plan['baseline_episode_ids'])
    # Episodes in the inventory are read from finalized episode.json files.
    # Counting only the original task ID and excluding the baseline prevents a
    # previous job's saved recordings from satisfying this operation.
    successes = {episode['id'] for episode in snapshot.get('episodes', [])
                 if episode.get('id') not in baseline
                 and episode.get('task', {}).get('id') == plan['task_id']
                 and episode.get('status') == 'saved' and episode.get('success') is True
                 and episode.get('finished') is not None and episode.get('frames', 0) > 0}
    return len(successes) >= plan['episodes']

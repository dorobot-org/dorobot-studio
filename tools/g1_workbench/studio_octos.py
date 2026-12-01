"""One finite Octos kernel run, with real Dora transport to the existing Owner.

The Owner executor pumps authenticated IPC on its own thread. Neither Dora node
constructs another Owner, engine, controller, model, or agent loop.
"""
import hashlib
import hmac
import json
import math
import os
from pathlib import Path
import queue
import secrets
import shlex
import socket
import subprocess
import sys
import threading
import time
import uuid

from octos_nodes.common import MAX_BYTES, encode, receive

PROJECT = Path(__file__).resolve().parents[2]
TIERS = ('observe', 'safe_motion', 'full_actuation', 'emergency_override')


def dora_arguments(*arguments):
    """Dora splits args with shell words on every OS, not Win32 quoting.

    Quote each literal argument, retaining extended/UNC paths and POSIX names
    without interpreting or changing the already selected filesystem target.
    """
    return shlex.join([os.fspath(argument) for argument in arguments])


def fingerprint(resources):
    return hashlib.sha256(json.dumps(resources, sort_keys=True, ensure_ascii=False, allow_nan=False,
        separators=(',', ':')).encode('utf-8')).hexdigest()


def validate_schema(schema, arguments):
    # The sidecar advertises the original skill schema. Validation at the
    # physical execution boundary remains authoritative, including nested rules.
    check_local_schema(schema)
    from jsonschema.validators import validator_for
    validator = validator_for(schema)
    validator.check_schema(schema)
    validator(schema).validate(arguments)
    if not isinstance(arguments, dict):
        raise ValueError('Skill arguments must be an object')


def check_local_schema(schema):
    """Skill validation may resolve only in-document schema references."""
    if isinstance(schema, dict):
        for key, value in schema.items():
            if key in ('$ref', '$dynamicRef', '$recursiveRef') and (not isinstance(value, str) or not value.startswith('#')):
                raise ValueError('Skill schema references must stay within this document')
            if key == '$id' and isinstance(value, str) and not value.startswith('#'):
                raise ValueError('Skill schema $id must stay within this document')
            check_local_schema(value)
    elif isinstance(schema, list):
        for value in schema:
            check_local_schema(value)


def build_tools(owner, context, agent):
    from studio_runtime import ref_key, resource
    tools = []
    for reference in agent['skills']:
        if ref_key(reference) not in owner.loaded_skills:
            continue
        skill = resource(context['resources'], 'skill_instances', reference)
        definition = resource(context['resources'], 'skill_definitions', skill['definition'])
        task = resource(context['resources'], 'tasks', definition['task'])
        if (task.get('configuration') or {}).get('native_operation') in ('prepare_fixed_example','prepare_task_initial_state'):
            raise ValueError('Fixed-example scene preparation cannot be registered as an Agent tool')
        tier = (definition.get('parameters') or {}).get('safety_tier', 'safe_motion')
        if tier not in TIERS:
            raise ValueError('Unknown skill safety tier')
        tools.append(dict(name='skill_' + hashlib.sha256(ref_key(reference).encode()).hexdigest()[:16],
            description=definition['meta'].get('description') or definition['meta']['name'],
            input_schema=definition['call_schema'], skill_ref=reference, safety_tier=tier))
    return tools


def require_idle_controller(owner):
    runtime = owner.runtime
    if runtime is not None and (getattr(runtime, 'running', False) or getattr(runtime, 'collection', None)
            or getattr(getattr(runtime, 'store', None), 'active', None)
            or getattr(getattr(runtime, 'modules', None), 'active', None)
            or getattr(runtime, 'native_motion', None)):
        raise ValueError('Another controller or capture owns this robot')


def measured_observations(receipts):
    observations = {}
    for receipt in receipts:
        if 'evidence' in receipt.get('result', {}):
            observations['task_observation'] = receipt['result']['evidence']
    return observations


class OwnerRun:
    """Run-scoped capability, replay cache, and irreversible failure/cancel gate."""
    def __init__(self, owner, context, tools, run_id, nonce, deadline_unix, allowed_safety_tier='safe_motion'):
        if allowed_safety_tier not in TIERS:
            raise ValueError('Unknown Agent allowed_safety_tier')
        self.owner, self.context = owner, context
        self.tools = {item['name']: item for item in tools}
        self.run_id, self.nonce = run_id, nonce
        self.revision = fingerprint(context['resources'])
        self.deadline_unix = deadline_unix
        self.allowed_safety_tier = allowed_safety_tier
        self.receipts, self.cache = [], {}
        self.failed = False
        self.closed = False
        self.fault = None

    def envelope(self, message, *, ok=False, code='OWNER_REJECTED', msg='', data=None):
        return dict(run_id=self.run_id, call_id=message.get('call_id'), correlation_id=message.get('correlation_id'),
            resource_revision=self.revision, ok=ok, code=code, msg=msg, data=data)

    def handle(self, message):
        from studio_runtime import json_copy, ref_key, resource
        from studio_skill_gate import skill_is_enabled
        if (not isinstance(message, dict) or message.get('protocol_version') != 1
                or message.get('run_id') != self.run_id or message.get('resource_revision') != self.revision
                or not hmac.compare_digest(str(message.get('nonce', '')), self.nonce)):
            raise ValueError('Owner IPC identity mismatch')
        call_id = message.get('call_id')
        if (not isinstance(call_id, str) or not 1 <= len(call_id) <= 128
                or message.get('correlation_id') != call_id):
            raise ValueError('Invalid Dora call/correlation identity')
        digest = hashlib.sha256(encode(message)).hexdigest()
        if call_id in self.cache:
            previous, response = self.cache[call_id]
            if previous != digest:
                raise ValueError('Replayed call_id changed its request')
            return response
        if len(self.cache) >= 256:
            raise ValueError('Owner run call budget exceeded')
        if self.closed or self.failed or self.fault:
            response = self.envelope(message, code='RUN_LATCHED', msg='No new controls after failure, cancellation, or uncertainty',
                data=dict(success=None, status='not_executed', skipped=True))
            self.cache[call_id] = (digest, response)
            return response
        self.owner.check()
        if time.time() >= min(self.deadline_unix, float(message.get('deadline_unix', 0))):
            raise TimeoutError('Owner request deadline expired before dispatch')
        if fingerprint(self.context['resources']) != self.revision:
            raise ValueError('Run resource revision changed')
        active = getattr(self.owner, 'active', None)
        if active is not None and any(active.get(key) != self.context.get(key) for key in ('job_id', 'generation')):
            raise ValueError('Another job owns the Studio controller')
        tool = self.tools.get(message.get('tool_name'))
        if tool is None:
            raise ValueError('Tool is outside the frozen Agent allowed skill set')
        if TIERS.index(tool['safety_tier']) > TIERS.index(self.allowed_safety_tier):
            raise ValueError('Agent safety tier does not authorize this skill')
        reference = tool['skill_ref']
        if not skill_is_enabled(self.context['resources'], reference):
            raise ValueError('Skill is disabled by its canonical activation gate')
        if ref_key(reference) not in self.owner.loaded_skills:
            raise ValueError('Skill is no longer loaded')
        skill = resource(self.context['resources'], 'skill_instances', reference)
        definition = resource(self.context['resources'], 'skill_definitions', skill['definition'])
        if definition['call_schema'] != tool['input_schema']:
            raise ValueError('Frozen skill input schema changed')
        arguments = message.get('arguments')
        validate_schema(tool['input_schema'], arguments)
        if arguments.get('real_hardware'):
            raise ValueError('Only simulation operations are supported')
        require_idle_controller(self.owner)
        nested = json_copy(self.context)
        nested['request'].update(operation='invoke_skill', skill=reference, parameters=dict(arguments=arguments))
        # Reserve before invoking. An exception is terminal uncertainty, never a
        # reason to execute a duplicate again or manufacture a measured failure.
        self.cache[call_id] = (digest, self.envelope(message, code='CALL_IN_PROGRESS', msg='Call already dispatched'))
        record = dict(call_id=call_id, correlation_id=call_id, tool_name=message['tool_name'], skill=reference,
            arguments=arguments, resource_revision=self.revision)
        try:
            success, evidence, summary = self.owner.execute(nested)
            if success is not None and type(success) is not bool:
                raise ValueError('Owner returned an invalid measured success value')
            receipt = dict(success=success, evidence=evidence, message=summary)
            record['result'] = receipt
            if success is False:
                self.failed = True
            response = self.envelope(message, ok=success is not False, code='TASK_FAILED' if success is False else '0',
                msg=summary, data=receipt)
            self.cache[call_id] = (digest, response)
            self.receipts.append(record)
            self.owner.check()
            return response
        except Exception as error:
            self.fault = error
            record.setdefault('result', dict(success=None, status='unknown', error=str(error), error_type=type(error).__name__))
            if record not in self.receipts:
                self.receipts.append(record)
            response = self.envelope(message, code='OWNER_ERROR', msg=str(error), data=record['result'])
            self.cache[call_id] = (digest, response)
            return response

    def stop_controls(self, reason):
        self.closed = True
        runtime = self.owner.runtime
        if runtime is None:
            return dict(stopped=True, resident=False)
        receipt = None
        if not getattr(runtime, 'stop', threading.Event()).is_set():
            try:
                receipt = runtime.request('studio/stop', dict(reason=reason))
            except Exception:
                # A broken request channel cannot acknowledge physical stop.
                # Existing Owner closure still joins the resident controller.
                pass
        if not isinstance(receipt, dict) or receipt.get('stopped') is not True:
            # Existing Owner shutdown joins its controller and must acknowledge
            # closure before this operation releases ownership.
            self.owner._close_runtime()
            return dict(stopped=True, resident=False, shutdown_required=True)
        return receipt


def _read_sidecar(process, events):
    try:
        for line in iter(lambda: process.stdout.readline(MAX_BYTES + 2), b''):
            if len(line) > MAX_BYTES or not line.endswith(b'\n'):
                raise ValueError('Invalid or oversized Octos protocol frame')
            events.put(json.loads(line))
    except Exception as error:
        events.put(error)
    finally:
        events.put(None)


def _finish_process(process, *, timeout=3):
    if process is None:
        return
    try:
        process.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        if os.name == 'nt':
            # Only the exact Popen-owned process tree may be reaped.
            subprocess.run(['taskkill', '/PID', str(process.pid), '/T', '/F'], stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL, timeout=5, check=False,
                creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
        else:
            import signal
            os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            if os.name != 'nt':
                import signal
                os.killpg(process.pid, signal.SIGKILL)
            process.kill()
            process.wait(timeout=3)


def run_octos_agent(owner, context, agent):
    """Delegate to the real Octos loop and derive outcome solely from Owner receipts."""
    from studio_agent import evaluate_rules, validate_rules
    parameters = agent.get('parameters') or {}
    api_key_env = parameters.get('api_key_env')
    if api_key_env is not None:
        if not isinstance(api_key_env, str):
            raise ValueError('Agent api_key_env must be text or null')
        api_key_env = api_key_env.strip() or None
    rules = parameters.get('rules')
    validate_rules(rules)
    owner.check()
    require_idle_controller(owner)
    timeout = float(parameters.get('timeout_seconds', 120))
    if not math.isfinite(timeout) or not 1 <= timeout <= 3600:
        raise ValueError('Agent timeout_seconds must be in 1..3600')
    rounds = parameters.get('maximum_tool_rounds', 8)
    if type(rounds) is not int or not 1 <= rounds <= 16:
        raise ValueError('Agent maximum_tool_rounds must be in 1..16')
    sim_budget = parameters.get('timeout_sim_s', 30)
    if type(sim_budget) not in (int, float) or not math.isfinite(sim_budget) or not 0 < sim_budget <= 3600:
        raise ValueError('Agent timeout_sim_s must be positive and at most 3600')
    allowed_tier = parameters.get('allowed_safety_tier', 'safe_motion')
    if allowed_tier not in TIERS:
        raise ValueError('Unknown Agent allowed_safety_tier')
    tools = build_tools(owner, context, agent)
    # Validate before any child processes start; no weaker schema fallback.
    for tool in tools:
        from jsonschema.validators import validator_for
        check_local_schema(tool['input_schema'])
        validator_for(tool['input_schema']).check_schema(tool['input_schema'])
    binary = PROJECT / 'target' / 'octos' / 'release' / ('dorobot-octos-runtime.exe' if os.name == 'nt' else 'dorobot-octos-runtime')
    if not binary.is_file():
        raise FileNotFoundError('Build the Studio Octos runtime with the documented --agent setup first: ' + str(binary))
    # All job material is inside this checkout; bind port zero so existing
    # local services and their ports remain untouched.
    run_id = uuid.uuid4().hex
    job_dir = PROJECT / 'tmp' / 'robotics' / 'octos' / run_id
    job_dir.mkdir(parents=True, exist_ok=False)
    nonce = secrets.token_hex(32)
    deadline = time.time() + timeout
    deadline_monotonic = time.monotonic() + timeout
    run = OwnerRun(owner, context, tools, run_id, nonce, deadline, allowed_tier)
    session_path = job_dir / 'session.json'
    stop_path = job_dir / 'stop'
    logs, dora, sidecar, terminal = [], None, None, None
    event_queue = queue.Queue()
    reader = None
    old_budget = owner.execution_budget
    owner.execution_budget = dict(started_sim=float(owner.runtime.sim.time) if owner.runtime else 0.,
        timeout_sim_s=sim_budget, deadline_monotonic=deadline_monotonic)
    stop_receipt = None
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
            listener.bind(('127.0.0.1', 0))
            listener.listen(4)
            listener.settimeout(.025)
            settings = dict(protocol_version=1, run_id=run_id, resource_revision=run.revision, nonce=nonce,
                deadline_unix=deadline, ipc_port=listener.getsockname()[1], tools=tools)
            config_path = job_dir / 'config.json'
            config_path.write_bytes(encode(settings))
            if os.name != 'nt':
                config_path.chmod(0o600)
            nodes_dir = Path(__file__).resolve().parent / 'octos_nodes'
            nodes = [dict(id='http_bridge', path=sys.executable, args=dora_arguments(nodes_dir / 'bridge.py'),
                inputs=dict(response='owner_adapter/response'), outputs=['request']),
                dict(id='owner_adapter', path=sys.executable, args=dora_arguments(nodes_dir / 'owner_adapter.py'),
                    inputs=dict(request='http_bridge/request'), outputs=['response'])]
            for node in nodes:
                node['env'] = dict(DOROBOT_OCTOS_CONFIG=str(config_path), PYTHONUNBUFFERED='1')
            dataflow = job_dir / 'dataflow.yml'
            # JSON is a YAML subset and preserves Windows backslashes exactly.
            dataflow.write_text(json.dumps(dict(nodes=nodes)), encoding='utf-8')
            creation = dict(creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0)) if os.name == 'nt' else dict(start_new_session=True)
            dora_log = (job_dir / 'dora.log').open('wb')
            logs.append(dora_log)
            dora = subprocess.Popen(['mise', 'exec', 'github:dora-rs/dora@1.0.1', '--', 'dora', 'run', str(dataflow),
                '--stop-after', str(int(math.ceil(timeout))) + 's', '--exit-when-nodes-finish'],
                cwd=PROJECT, stdin=subprocess.DEVNULL, stdout=dora_log, stderr=subprocess.STDOUT, **creation)
            ready_path = job_dir / 'bridge-ready.json'
            adapter_ready_path = job_dir / 'owner-adapter-ready.json'
            while not (ready_path.is_file() and adapter_ready_path.is_file()):
                owner.check()
                if dora.poll() is not None:
                    raise RuntimeError('Dora bridge exited before ready; inspect ' + str(job_dir / 'dora.log'))
                if time.monotonic() >= min(deadline_monotonic, deadline_monotonic - timeout + 20):
                    raise TimeoutError('Dora bridge did not become ready')
                time.sleep(.025)
            ready = json.loads(ready_path.read_text(encoding='utf-8'))
            adapter_ready = json.loads(adapter_ready_path.read_text(encoding='utf-8'))
            if ready.get('run_id') != run_id or adapter_ready.get('run_id') != run_id:
                raise ValueError('Dora bridge ready identity mismatch')
            base_url = agent['endpoint'].rstrip('/')
            if base_url.endswith('/chat/completions'):
                base_url = base_url[:-len('/chat/completions')]
            startup = dict(protocol_version=1, run_id=run_id, session_id=run_id,
                request=dict(message=(context['request'].get('parameters') or {}).get('message', 'Describe available simulation capabilities.'),
                    system_prompt=agent.get('system_prompt', 'Use only available tools; never invent task completion.'),
                    provider=agent.get('provider') or parameters.get('provider', 'openai-compatible'), model=agent['model'], base_url=base_url,
                    api_key_env=api_key_env, max_iterations=rounds,
                    timeout_seconds=max(1, int(deadline_monotonic - time.monotonic())), allowed_safety_tier=allowed_tier),
                tools=tools, bridge_base_url=ready['base_url'], session_path=str(session_path), resource_revision=run.revision)
            sidecar_log = (job_dir / 'octos-stderr.log').open('wb')
            logs.append(sidecar_log)
            sidecar = subprocess.Popen([str(binary)], cwd=PROJECT, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=sidecar_log, **creation)
            sidecar.stdin.write(encode(startup) + b'\n')
            sidecar.stdin.flush()
            reader = threading.Thread(target=_read_sidecar, args=(sidecar, event_queue), daemon=True)
            reader.start()
            while terminal is None:
                owner.check()
                if run.fault:
                    raise run.fault
                if time.monotonic() >= deadline_monotonic:
                    raise TimeoutError('Octos/Dora Agent run budget ended')
                if dora.poll() is not None:
                    raise RuntimeError('Dora dataflow exited before the Agent terminal receipt')
                try:
                    connection, _ = listener.accept()
                except socket.timeout:
                    connection = None
                if connection:
                    with connection:
                        message = {}
                        try:
                            message = receive(connection, min(1, max(.001, deadline_monotonic - time.monotonic())))
                            response = run.handle(message)
                        except (ValueError, KeyError, TypeError, OSError) as error:
                            response = run.envelope(message,
                                code='OWNER_REJECTED', msg=str(error),
                                data=dict(success=None, status='not_executed', skipped=True))
                        try:
                            connection.sendall(encode(response) + b'\n')
                        except OSError:
                            # The actual receipt remains cached. A disconnected
                            # caller may not cause the physical action to repeat.
                            run.closed = True
                            raise ConnectionError('Owner result consumer disconnected; run closed')
                while True:
                    try:
                        event = event_queue.get_nowait()
                    except queue.Empty:
                        break
                    if isinstance(event, Exception):
                        raise event
                    if event is None:
                        if terminal is None:
                            raise RuntimeError('Octos sidecar closed without terminal receipt')
                        break
                    if event.get('protocol_version') != 1 or event.get('run_id') != run_id:
                        raise ValueError('Octos sidecar protocol identity mismatch')
                    if event.get('type') == 'terminal':
                        terminal = event
                    elif event.get('type') == 'ready':
                        owner.emit(context, 'progress', progress=None, message='Octos Agent connected through the Dora dataflow')
                    elif event.get('type') == 'progress':
                        owner.emit(context, 'progress', progress=None, message='Octos Agent is evaluating measured skill feedback')
                    else:
                        raise ValueError('Unknown Octos sidecar protocol event')
            if run.fault:
                raise run.fault
            owner.check()
            if terminal.get('status') != 'completed':
                raise RuntimeError('Octos Agent ended ' + str(terminal.get('status')) + ': ' + str(terminal.get('error', '')))
            observations = measured_observations(run.receipts)
            outcome = evaluate_rules(rules, observations)
            evidence = dict(engine='octos', transport='dora-rs', run_id=run_id, resource_revision=run.revision,
                trace=run.receipts, reply=terminal.get('reply'), rules=rules, observations=observations,
                outcome='success' if outcome is True else 'not_met' if outcome is False else 'unassessed',
                simulation_only=True, session_path=str(session_path), transport_evidence_dir=str(job_dir),
                provider_metadata=terminal.get('provider_metadata'), token_usage=terminal.get('token_usage'))
            (job_dir / 'receipt.json').write_text(json.dumps(evidence, ensure_ascii=False, allow_nan=False), encoding='utf-8')
            return outcome, evidence, 'Octos Agent finished; outcome evaluated from measured Owner task observations'
    except BaseException as error:
        # Persist actual receipts before attempting stop, including when the
        # stop channel is broken and controller ownership must remain locked.
        failure_evidence = dict(getattr(error, 'evidence', {}), engine='octos', transport='dora-rs', run_id=run_id,
            trace=run.receipts, resource_revision=run.revision, outcome='unassessed', simulation_only=True,
            transport_evidence_dir=str(job_dir), session_path=str(session_path), error=str(error),
            error_type=type(error).__name__, stop_confirmed=False)
        observations = measured_observations(run.receipts)
        measured_outcome = evaluate_rules(rules, observations)
        failure_evidence.update(observations=observations, rules=rules,
            outcome='not_met' if measured_outcome is False else 'unassessed')
        receipt_path = job_dir / 'receipt.json'
        receipt_path.write_text(json.dumps(failure_evidence, ensure_ascii=False, allow_nan=False), encoding='utf-8')
        try:
            stop_receipt = run.stop_controls('Octos/Dora run cancelled or failed; stop controls before release')
        except Exception as stop_error:
            failure_evidence['stop_error'] = str(stop_error)
            receipt_path.write_text(json.dumps(failure_evidence, ensure_ascii=False, allow_nan=False), encoding='utf-8')
            failure = RuntimeError(str(error) + '; Owner stop remains unconfirmed: ' + str(stop_error)
                + '; restart the Studio runtime before another operation')
            failure.evidence = failure_evidence
            raise failure from error
        failure_evidence.update(stop_receipt=stop_receipt, stop_confirmed=stop_receipt.get('stopped') is True)
        error.evidence = failure_evidence
        receipt_path.write_text(json.dumps(failure_evidence, ensure_ascii=False, allow_nan=False), encoding='utf-8')
        if (run.failed and measured_outcome is False and isinstance(error, Exception)
                and not isinstance(error, InterruptedError)):
            return False, failure_evidence, 'Measured task failed; Octos feedback ended before completion and Owner confirmed stopped control'
        raise
    finally:
        run.closed = True
        stop_path.touch()
        if sidecar and sidecar.poll() is None and sidecar.stdin:
            try:
                sidecar.stdin.write(encode(dict(type='cancel', run_id=run_id)) + b'\n')
                sidecar.stdin.flush()
                sidecar.stdin.close()
            except OSError:
                pass
        _finish_process(sidecar)
        _finish_process(dora)
        if reader:
            reader.join(timeout=1)
        for stream in logs:
            stream.close()
        owner.execution_budget = old_budget

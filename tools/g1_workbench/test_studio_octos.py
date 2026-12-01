"""CPU boundary checks. These tests do not claim a live Dora transport pass."""
import copy
from contextlib import nullcontext
import importlib.util
import io
import json
import os
from pathlib import Path
import shlex
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

from octos_nodes.common import MAX_BYTES, encode, receive
from octos_nodes.bridge import decode_tool_route
from studio_octos import OwnerRun, PROJECT, build_tools, check_local_schema, dora_arguments, fingerprint, run_octos_agent, validate_schema


class DoraArguments(unittest.TestCase):
    def test_literal_paths_and_quotes_roundtrip_without_platform_reinterpretation(self):
        for path in [r'\\?\C:\robot workspace\中文\bridge.py',r'C:\robot workspace\bridge.py',
            r'\\server\robot share\bridge.py',r'\\?\UNC\server\robot share\bridge.py',
            "/opt/robot workspace/owner's bridge.py",'/tmp/a"b/bridge.py']:
            arguments=[path,'--label',"中文 'quoted' $literal; `data`"]
            self.assertEqual(shlex.split(dora_arguments(*arguments)),arguments)
        broken='"'+r'\\?\C:\robot workspace\bridge.py'+'"'
        self.assertNotEqual(shlex.split(broken),[r'\\?\C:\robot workspace\bridge.py'])

    def test_decoded_script_path_runs_as_a_finite_real_child_with_spaces_unicode_and_apostrophe(self):
        scratch=PROJECT/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="octos argv 中文 ' ",dir=scratch) as directory:
            script=Path(directory)/"owner's fixture.py"
            script.write_text('import json,sys;print(json.dumps(sys.argv[1:],ensure_ascii=False))',encoding='utf-8')
            path=str(script.resolve())
            if os.name=='nt' and not path.startswith('\\\\?\\'):path='\\\\?\\'+path
            expected=['中文 label',"a'b",r'\\server\share\literal']
            decoded=shlex.split(dora_arguments(path,*expected))
            result=subprocess.run([sys.executable,*decoded],capture_output=True,timeout=5,
                env=dict(os.environ,PYTHONIOENCODING='utf-8'))
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertEqual(json.loads(result.stdout.decode('utf-8')),expected)


def fixture():
    reference = dict(id='home', version=1)
    definition = dict(id='definition', version=1)
    resources = dict(skill_instances={'home@1':dict(meta=dict(reference=reference), definition=definition, enabled=True)},
        skill_definitions={'definition@1':dict(meta=dict(reference=definition, name='Home'), task=dict(id='task',version=1),call_schema=dict(
            type='object', properties={}, additionalProperties=False))},
        tasks={'task@1':dict(meta=dict(reference=dict(id='task',version=1)),configuration=dict(native_operation='home'))})
    context = dict(job_id='job', generation=1, resources=resources, request=dict(operation='test_agent'))
    owner = SimpleNamespace(loaded_skills={'home@1':{}}, runtime=None, active=context,
        check=Mock(), execute=Mock(return_value=(True, dict(assessment=dict(success=True)), 'Measured done')),
        _close_runtime=Mock())
    tools = build_tools(owner, context, dict(skills=[reference]))
    run = OwnerRun(owner, context, tools, 'run', 'secret', time.time() + 60)
    message = dict(protocol_version=1, run_id='run', call_id='call', correlation_id='call', resource_revision=run.revision,
        nonce='secret', tool_name=tools[0]['name'], arguments={}, deadline_unix=run.deadline_unix)
    return owner, context, run, message


class OwnerBoundary(unittest.TestCase):
    def handle(self, run, message):
        with patch('studio_octos.validate_schema'):
            return run.handle(message)

    def test_explicit_scene_preparation_cannot_be_registered_as_a_tool(self):
        owner, context, _, _ = fixture()
        for operation in ('prepare_fixed_example','prepare_task_initial_state'):
            context['resources']['tasks']['task@1']['configuration']['native_operation'] = operation
            with self.assertRaisesRegex(ValueError, 'cannot be registered'):
                build_tools(owner, context, dict(skills=[dict(id='home',version=1)]))
        owner.execute.assert_not_called()

    def test_valid_dispatch_uses_original_owner_and_exact_reference(self):
        owner, context, run, message = fixture()
        result = self.handle(run, message)
        self.assertTrue(result['ok'])
        nested = owner.execute.call_args.args[0]
        self.assertEqual(nested['request']['operation'], 'invoke_skill')
        self.assertEqual(nested['request']['skill'], dict(id='home', version=1))
        self.assertEqual(nested['job_id'], context['job_id'])
        self.assertIsNot(nested, context)
        self.assertEqual(result['data']['evidence']['assessment']['success'], True)

    def test_identical_call_replay_returns_receipt_without_second_action(self):
        owner, _, run, message = fixture()
        first = self.handle(run, message)
        self.assertEqual(self.handle(run, copy.deepcopy(message)), first)
        owner.execute.assert_called_once()

    def test_distinct_octos_call_ids_may_repeat_identical_arguments(self):
        owner, _, run, message = fixture()
        self.handle(run, message)
        self.handle(run, dict(message, call_id='different', correlation_id='different'))
        self.assertEqual(owner.execute.call_count, 2)

    def test_call_id_with_changed_payload_cannot_repeat_action(self):
        owner, _, run, message = fixture()
        self.handle(run, message)
        message['arguments'] = dict(changed=True)
        with self.assertRaisesRegex(ValueError, 'changed'):self.handle(run, message)
        owner.execute.assert_called_once()

    def test_failure_latch_spans_all_later_provider_rounds(self):
        owner, _, run, message = fixture()
        owner.execute.return_value = (False, dict(assessment=dict(success=False)), 'Measured failed')
        first = self.handle(run, message)
        for index in range(3):
            next_call = dict(message, call_id='next' + str(index), correlation_id='next' + str(index))
            result = self.handle(run, next_call)
            self.assertEqual(result['code'], 'RUN_LATCHED')
            self.assertIsNone(result['data']['success'])
            self.assertTrue(result['data']['skipped'])
        self.assertFalse(first['data']['success'])
        owner.execute.assert_called_once()

    def test_unknown_exception_never_becomes_measured_false(self):
        owner, _, run, message = fixture()
        error = RuntimeError('Control acknowledgement unknown')
        owner.execute.side_effect = error
        response = self.handle(run, message)
        self.assertIs(run.fault, error)
        self.assertIsNone(response['data']['success'])
        self.assertEqual(response['data']['status'], 'unknown')
        self.assertFalse(run.failed)
        self.handle(run, dict(message, call_id='later', correlation_id='later'))
        owner.execute.assert_called_once()

    def test_unassessed_owner_result_stays_unassessed(self):
        owner, _, run, message = fixture()
        owner.execute.return_value = (None, dict(assessment=dict(success=None)), 'Unknown')
        result = self.handle(run, message)
        self.assertIsNone(result['data']['success'])
        self.assertIsNone(result['data']['evidence']['assessment']['success'])

    def test_cancellation_before_dispatch_does_not_act(self):
        owner, _, run, message = fixture()
        owner.check.side_effect = InterruptedError('Cancelled')
        with self.assertRaises(InterruptedError):self.handle(run, message)
        owner.execute.assert_not_called()

    def test_identity_revision_and_correlation_rejected(self):
        for field, value in [('nonce', 'wrong'), ('run_id', 'old'), ('resource_revision', 'old'),
                ('protocol_version', 2), ('correlation_id', 'other')]:
            with self.subTest(field=field):
                owner, _, run, message = fixture()
                message[field] = value
                with self.assertRaises(ValueError):self.handle(run, message)
                owner.execute.assert_not_called()

    def test_changed_resources_unloaded_and_disabled_rejected(self):
        for change in ('revision', 'unloaded', 'disabled'):
            with self.subTest(change=change):
                owner, context, run, message = fixture()
                if change == 'revision':context['resources']['new'] = {}
                if change == 'unloaded':owner.loaded_skills.clear()
                if change == 'disabled':
                    context['resources']['skill_activation'] = dict(home=False)
                    run.revision = message['resource_revision'] = fingerprint(context['resources'])
                with self.assertRaises(ValueError):self.handle(run, message)
                owner.execute.assert_not_called()

    def test_allowed_set_safety_and_control_ownership_rejected(self):
        for change in ('tool', 'safety', 'owner', 'controller', 'hardware'):
            with self.subTest(change=change):
                owner, _, run, message = fixture()
                if change == 'tool':message['tool_name'] = 'unlisted'
                if change == 'safety':run.tools[message['tool_name']]['safety_tier'] = 'full_actuation'
                if change == 'owner':owner.active = dict(job_id='other', generation=1)
                if change == 'controller':owner.runtime = SimpleNamespace(running=True)
                if change == 'hardware':message['arguments'] = dict(real_hardware=True)
                with self.assertRaises(ValueError):self.handle(run, message)
                owner.execute.assert_not_called()

    def test_deadline_is_checked_before_physical_dispatch(self):
        owner, _, run, message = fixture()
        message['deadline_unix'] = time.time() - 1
        with self.assertRaises(TimeoutError):self.handle(run, message)
        owner.execute.assert_not_called()

    def test_cancel_requires_owner_stop_receipt_before_closing(self):
        owner, _, run, message = fixture()
        owner.runtime = SimpleNamespace(stop=threading.Event(), request=Mock(return_value=dict(stopped=True)))
        receipt = run.stop_controls('cancelled')
        self.assertTrue(receipt['stopped']);self.assertTrue(run.closed)
        owner.runtime.request.assert_called_once_with('studio/stop', dict(reason='cancelled'))
        self.assertEqual(self.handle(run, message)['code'], 'RUN_LATCHED')
        owner.execute.assert_not_called()

    def test_unconfirmed_stop_requires_existing_owner_shutdown(self):
        owner, _, run, _ = fixture()
        owner.runtime = SimpleNamespace(stop=threading.Event(), request=Mock(return_value={}))
        self.assertTrue(run.stop_controls('cancel')['shutdown_required'])
        owner._close_runtime.assert_called_once()

    def test_broken_stop_channel_requires_controller_join(self):
        owner, _, run, _ = fixture()
        owner.runtime = SimpleNamespace(stop=threading.Event(), request=Mock(side_effect=ConnectionError('lost')))
        self.assertTrue(run.stop_controls('cancel')['shutdown_required'])
        owner._close_runtime.assert_called_once()

    def test_stop_flag_alone_is_not_a_shutdown_acknowledgement(self):
        owner, _, run, _ = fixture()
        stopped = threading.Event();stopped.set()
        owner.runtime = SimpleNamespace(stop=stopped, request=Mock())
        self.assertTrue(run.stop_controls('cancel')['shutdown_required'])
        owner.runtime.request.assert_not_called();owner._close_runtime.assert_called_once()

    def test_cancel_after_result_retains_actual_receipt(self):
        owner, _, run, message = fixture()
        owner.check.side_effect = [None, InterruptedError('cancelled after completion')]
        response = self.handle(run, message)
        self.assertIsInstance(run.fault, InterruptedError)
        self.assertTrue(run.receipts[0]['result']['success'])
        self.assertTrue(response['data']['success'])
        self.assertEqual(response['code'], 'OWNER_ERROR')


class LocalSchema(unittest.TestCase):
    def test_external_reference_cannot_fetch_network_or_files(self):
        for reference in ('https://example.invalid/schema', 'file:///private/schema', 'other.json', ''):
            with self.subTest(reference=reference):
                with self.assertRaises(ValueError):check_local_schema(dict(properties=dict(x={'$ref':reference})))
        check_local_schema({'$defs':dict(x=dict(type='integer')), 'properties':dict(x={'$ref':'#/$defs/x'})})

    @unittest.skipUnless(importlib.util.find_spec('jsonschema'), 'jsonschema installed by --agent setup')
    def test_actual_jsonschema_enforces_nested_types_and_local_refs(self):
        schema = dict(type='object', required=['pose'], additionalProperties=False,
            properties=dict(pose={'$ref':'#/$defs/pose'}),
            **{'$defs':dict(pose=dict(type='object', required=['x'], additionalProperties=False,
                properties=dict(x=dict(type='number', minimum=0, maximum=1))))})
        validate_schema(schema, dict(pose=dict(x=.5)))
        for arguments in (dict(pose=dict(x=2)), dict(pose=dict(x=True)), dict(pose={}), dict(pose=dict(x=.5), extra=1)):
            with self.subTest(arguments=arguments):
                with self.assertRaises(Exception):validate_schema(schema, arguments)


class BoundedIPC(unittest.TestCase):
    def test_wall_budget_stops_original_owner_while_waiting_inside_skill(self):
        from studio_runtime import Owner
        owner = Owner.__new__(Owner)
        owner.stop = threading.Event();owner.cancel = threading.Event()
        owner.runtime = SimpleNamespace(stop=threading.Event(), sim=SimpleNamespace(time=0),
            request=Mock(return_value=dict(stopped=True)))
        owner.execution_budget = dict(started_sim=0, timeout_sim_s=300, deadline_monotonic=time.monotonic() - 1)
        with self.assertRaisesRegex(TimeoutError, 'confirmed stopped'):owner.check()
        owner.runtime.request.assert_called_once_with('studio/stop', dict(reason='Agent wall-clock budget exhausted'))

    def test_receives_utf8_json_without_pickle(self):
        first, second = socket.socketpair()
        with first, second:
            first.sendall(encode(dict(message='测量')) + b'\n')
            self.assertEqual(receive(second, .1), dict(message='测量'))

    def test_disconnect_timeout_and_extra_frames_are_bounded(self):
        first, second = socket.socketpair()
        with first, second:
            with self.assertRaises(TimeoutError):receive(second, .01)
            first.sendall(b'{}\n{}\n')
            with self.assertRaises(ValueError):receive(second, .1)
        first, second = socket.socketpair()
        first.close()
        with second:
            with self.assertRaises(ConnectionError):receive(second, .1)

    def test_oversized_and_nonfinite_payloads_rejected(self):
        with self.assertRaises(ValueError):encode(dict(x='x' * MAX_BYTES))
        with self.assertRaises(ValueError):encode(dict(x=float('nan')))

    def test_official_tool_call_identity_survives_http_path(self):
        call_id = 'call_owner_123'
        self.assertEqual(decode_tool_route('/tools/home/' + call_id.encode().hex()), ('home', call_id))
        for route in ('/tools/home', '/tools/home/', '/tools/home/ZZ', '/tools/home/00/extra'):
            with self.subTest(route=route):
                with self.assertRaises(ValueError):decode_tool_route(route)


class ParentLifecycle(unittest.TestCase):
    def capture_actual_startup(self, parameters):
        """Exercise production startup construction, intercepting its child stdin."""
        owner, context, _, _ = fixture()
        owner.execution_budget = None
        agent = dict(skills=[dict(id='home', version=1)], endpoint='http://model.invalid/v1', model='fixture',
            parameters=dict(rules=dict(source='task_observation', path='assessment.success', operator='eq', value=True), **parameters))
        captured = []
        class CaptureStdin:
            def write(self, frame):
                payload = json.loads(frame)
                if 'request' in payload:captured.append(payload)
                raise BrokenPipeError('CPU startup frame captured; no sidecar executed')
            def flush(self):pass
            def close(self):pass
        class FakeProcess:
            def __init__(self):self.returncode=None;self.stdin=CaptureStdin()
            def poll(self):return self.returncode
            def wait(self, timeout=None):self.returncode=0;return 0
        temp_root = PROJECT / 'tmp' / 'robotics'
        temp_root.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='octos-startup-cpu-', dir=temp_root) as directory:
            project = Path(directory)
            binary = project/'target'/'octos'/'release'/('dorobot-octos-runtime.exe' if __import__('os').name=='nt' else 'dorobot-octos-runtime')
            binary.parent.mkdir(parents=True);binary.touch()
            def popen(command, **kwargs):
                if command[0]=='mise':
                    dataflow=Path(next(value for value in command if value.endswith('dataflow.yml')))
                    settings=json.loads((dataflow.parent/'config.json').read_text())
                    (dataflow.parent/'bridge-ready.json').write_text(json.dumps(dict(run_id=settings['run_id'],base_url='http://127.0.0.1:1/cpu-fixture')))
                    (dataflow.parent/'owner-adapter-ready.json').write_text(json.dumps(dict(run_id=settings['run_id'])))
                return FakeProcess()
            with patch('studio_octos.PROJECT',project),patch('studio_octos.subprocess.Popen',side_effect=popen):
                with self.assertRaisesRegex(BrokenPipeError,'startup frame captured'):run_octos_agent(owner,context,agent)
        owner.execute.assert_not_called()
        self.assertEqual(len(captured),1)
        return captured[0]

    def test_unconfigured_api_key_env_is_none_in_actual_startup(self):
        self.assertIsNone(self.capture_actual_startup({})['request']['api_key_env'])

    def test_actual_ui_empty_key_payload_and_whitespace_are_none_in_startup(self):
        ui_parameters=dict(scene=dict(id='scene-fixture',version=1),task=dict(id='task',version=1),
            device=dict(id='robot-fixture',version=1),instruction='Return Home',api_key_env='',arguments={},
            timeout_seconds=120,maximum_tool_rounds=8,timeout_sim_s=30,allowed_safety_tier='safe_motion')
        self.assertIsNone(self.capture_actual_startup(ui_parameters)['request']['api_key_env'])
        for value in (None,' ','\t\r\n'):
            with self.subTest(value=value):
                self.assertIsNone(self.capture_actual_startup(dict(api_key_env=value))['request']['api_key_env'])
        self.assertEqual(ui_parameters['api_key_env'],'')

    def test_invalid_optional_key_types_fail_before_any_child_starts(self):
        for value in (False,0,[],{}):
            with self.subTest(value=value):
                owner,context,_,_=fixture()
                agent=dict(skills=[],parameters=dict(api_key_env=value))
                with patch('studio_octos.subprocess.Popen') as popen:
                    with self.assertRaisesRegex(ValueError,'api_key_env must be text or null'):
                        run_octos_agent(owner,context,agent)
                    popen.assert_not_called()
                owner.execute.assert_not_called()

    def test_explicit_key_name_is_trimmed_in_startup_without_environment_lookup(self):
        name='DOROBOT_TEST_EXPLICIT_MISSING_KEY_719'
        self.assertEqual(self.capture_actual_startup(dict(api_key_env='  '+name+'\t'))['request']['api_key_env'],name)

    def test_explicit_missing_api_key_env_is_preserved_for_rust_strict_check(self):
        name='DOROBOT_TEST_EXPLICIT_MISSING_KEY_719'
        with patch.dict('os.environ',{},clear=True):
            self.assertEqual(self.capture_actual_startup(dict(api_key_env=name))['request']['api_key_env'],name)

    def test_feedback_error_retains_measured_failure_and_reaps_both_owned_processes(self):
        self.feedback_error_fixture()

    def test_unconfirmed_stop_preserves_exception_evidence_and_durable_receipt(self):
        self.feedback_error_fixture(RuntimeError('Resident engine did not acknowledge shutdown'))

    def feedback_error_fixture(self, stop_error=None):
        """CPU parent lifecycle only: mocked Popen, no Dora or model is launched."""
        owner, context, _, _ = fixture()
        owner.execution_budget = None
        owner.emit = Mock()
        owner.execute.return_value = (False, dict(assessment=dict(success=False), residual=.03), 'Measured failure')
        agent = dict(skills=[dict(id='home', version=1)], endpoint='http://model.invalid/v1', model='fixture',
            parameters=dict(rules=dict(source='task_observation', path='assessment.success', operator='eq', value=True)))
        done = threading.Event()
        client_errors, processes, clients = [], [], []

        class FakeProcess:
            def __init__(self, output=None):
                self.returncode = None
                self.stdin = io.BytesIO()
                self.stdout = output
            def poll(self):return self.returncode
            def wait(self, timeout=None):self.returncode = 0;return 0

        class ProtocolReader:
            def __init__(self, settings):self.count = 0;self.settings = settings
            def readline(self, limit):
                self.count += 1
                if self.count == 1:kind, fields = 'ready', {}
                elif self.count == 2:
                    if not done.wait(3):raise TimeoutError('CPU fixture IPC did not complete')
                    kind, fields = 'terminal', dict(status='error', error='Provider feedback timed out')
                else:return b''
                return encode(dict(protocol_version=1, run_id=self.settings['run_id'], type=kind, **fields)) + b'\n'

        temp_root = PROJECT / 'tmp' / 'robotics'
        temp_root.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='octos-parent-cpu-', dir=temp_root) as directory:
            project = Path(directory)
            binary = project / 'target' / 'octos' / 'release' / ('dorobot-octos-runtime.exe' if __import__('os').name == 'nt' else 'dorobot-octos-runtime')
            binary.parent.mkdir(parents=True);binary.touch()
            settings_holder = {}
            def popen(command, **kwargs):
                if command[0] == 'mise':
                    dataflow = Path(next(value for value in command if value.endswith('dataflow.yml')))
                    settings = json.loads((dataflow.parent / 'config.json').read_text())
                    settings_holder.update(settings)
                    (dataflow.parent / 'bridge-ready.json').write_text(json.dumps(dict(run_id=settings['run_id'], base_url='http://127.0.0.1:1/cpu-fixture')))
                    (dataflow.parent / 'owner-adapter-ready.json').write_text(json.dumps(dict(run_id=settings['run_id'])))
                    process = FakeProcess()
                else:
                    settings = settings_holder
                    def invoke_once():
                        try:
                            message = dict(protocol_version=1, run_id=settings['run_id'], resource_revision=settings['resource_revision'],
                                nonce=settings['nonce'], call_id='cpu-call', correlation_id='cpu-call', tool_name=settings['tools'][0]['name'],
                                arguments={}, deadline_unix=settings['deadline_unix'])
                            with socket.create_connection(('127.0.0.1', settings['ipc_port']), timeout=2) as connection:
                                connection.sendall(encode(message) + b'\n')
                                receive(connection, 2)
                        except Exception as error:client_errors.append(error)
                        finally:done.set()
                    client = threading.Thread(target=invoke_once);clients.append(client);client.start()
                    process = FakeProcess(ProtocolReader(settings))
                processes.append(process)
                return process
            stop_patch = patch('studio_octos.OwnerRun.stop_controls',side_effect=stop_error) if stop_error else nullcontext()
            with patch('studio_octos.PROJECT', project), patch('studio_octos.subprocess.Popen', side_effect=popen), stop_patch:
                if stop_error:
                    with self.assertRaisesRegex(RuntimeError,'restart the Studio runtime') as raised:
                        run_octos_agent(owner, context, agent)
                    evidence=raised.exception.evidence
                    self.assertIsInstance(raised.exception.__cause__,RuntimeError)
                    self.assertEqual(evidence['stop_error'],str(stop_error))
                    success=False
                else:
                    success, evidence, _ = run_octos_agent(owner, context, agent)
            for client in clients:client.join(timeout=1)
            self.assertEqual(client_errors, [])
            self.assertFalse(success)
            self.assertEqual(evidence['outcome'], 'not_met')
            self.assertEqual(evidence['stop_confirmed'],stop_error is None)
            self.assertEqual(evidence['observations']['task_observation']['residual'], .03)
            self.assertIn('Provider feedback timed out', evidence['error'])
            self.assertEqual([process.returncode for process in processes], [0, 0])
            self.assertIsNone(owner.execution_budget)
            owner.execute.assert_called_once()
            receipt = json.loads((Path(evidence['transport_evidence_dir']) / 'receipt.json').read_text())
            self.assertEqual(receipt,evidence)
            self.assertEqual(receipt['outcome'], 'not_met')
            self.assertFalse(receipt['trace'][0]['result']['success'])


if __name__ == '__main__':
    unittest.main()

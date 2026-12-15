"""Exercise real subprocess pipes and cleanup; fixture has no physics model."""
from pathlib import Path
import gc
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch
import weakref

from native_simulation import NativeSimulation, NativeValidationError, ROOT


FIXTURE = '''import json,sys,time
mode=sys.argv[1]
if mode=='blocked-write':
    time.sleep(30)
    sys.exit()
for line in sys.stdin:
    value=json.loads(line)
    if mode=='solver-delay' and value['op'] in ('slew','step'):
        time.sleep(value['args']['delay'])
    if mode=='timeout':time.sleep(30)
    if mode=='eof':sys.exit()
    if mode=='malformed':
        print('{bad',flush=True)
        continue
    response=dict(protocol=value['protocol'],id=value['id'],ok=True,result=dict(op=value['op']))
    if mode=='wrong-id':response['id']+=1
    if mode=='nonfinite':response['result']['value']=float('nan')
    if mode.startswith('binary'):
        payload=bytes([0,10,13,255,123,125])
        length=len(payload) if mode!='binary-oversize' else 67108865
        response['binary']=dict(schema='dorobot.sensor-bytes.v1',length=length)
        sys.stdout.buffer.write(json.dumps(response).encode()+bytes([10]))
        if mode=='binary-short':
            sys.stdout.buffer.write(payload[:2]);sys.stdout.buffer.flush();sys.exit()
        if mode!='binary-oversize':sys.stdout.buffer.write(payload)
        sys.stdout.buffer.flush()
        if value['op']=='close':break
        continue
    if value['op']=='reject':
        response.update(ok=False,error=dict(kind='validation',message='invalid target'))
    print(json.dumps(response),flush=True)
    if value['op']=='close':break
'''


class PipeContract(unittest.TestCase):
    def setUp(self):
        base = ROOT/'tmp/rust-runtime/tests'
        base.mkdir(parents=True, exist_ok=True)
        self.directory = tempfile.TemporaryDirectory(dir=base)
        self.script = Path(self.directory.name)/'protocol_fixture.py'
        self.script.write_text(FIXTURE, encoding='utf-8')
        self.children = []

    def tearDown(self):
        for child in self.children:
            child.close()
            self.assertIsNotNone(child.process.poll())
            self.assertFalse(child._io.is_alive())
        self.directory.cleanup()

    def child(self, mode='ok'):
        value = NativeSimulation(_command=[sys.executable, '-u', str(self.script), mode])
        self.children.append(value)
        return value

    def test_correlated_commands_and_graceful_close(self):
        child = self.child()
        self.assertEqual(child.request('read'), dict(op='read'))
        self.assertEqual(child.request('step', dict(dt=.02)), dict(op='step'))
        self.assertEqual(child._id, 2)
        child.close()
        child.close()
        with self.assertRaisesRegex(RuntimeError, 'closed'):
            child.request('read')

    def test_metal_first_solver_dispatch_has_a_bounded_cold_compilation_budget(self):
        for platform, override, first_timeout in [('darwin', {}, 180), ('win32', {}, 60),
                                                  ('darwin', {'timeout':2}, 2)]:
            child = self.child()
            with self.subTest(platform=platform), patch('native_simulation.sys.platform', platform), \
                    patch.object(child._responses, 'get', wraps=child._responses.get) as receive:
                self.assertEqual(child.request('read'), {'op':'read'})
                self.assertEqual(child.request('slew', **override), {'op':'slew'})
                self.assertEqual(child.request('step'), {'op':'step'})
                child.request('read', timeout=.5)
                self.assertEqual([call.kwargs['timeout'] for call in receive.call_args_list],
                                 [60, first_timeout, 60, .5])

    def test_delayed_solver_pipe_aborts_at_cold_and_steady_state_deadlines(self):
        # Scale both observation deadlines equally: 60s -> .18s, 180s -> .54s.
        # The child still writes its actual response through the OS pipe.
        for first_delay in (.30, .75):
            child = self.child('solver-delay')
            child.request('read')
            receive = child._responses.get
            with self.subTest(first_delay=first_delay), patch('native_simulation.sys.platform', 'darwin'), \
                    patch.object(child._responses, 'get', side_effect=lambda timeout: receive(timeout=timeout*.003)):
                if first_delay == .30:
                    self.assertEqual(child.request('slew', {'delay':first_delay}), {'op':'slew'})
                    operation = 'step'
                else:
                    operation = 'slew'
                with self.assertRaisesRegex(RuntimeError, f'{operation} timed out'):
                    child.request(operation, {'delay':first_delay})
                self.assertIsNotNone(child.process.poll())
                self.assertFalse(child._io.is_alive())

    def test_rejected_request_does_not_destroy_usable_session(self):
        child = self.child()
        with self.assertRaisesRegex(NativeValidationError, 'invalid target'):
            child.request('reject')
        self.assertEqual(child.request('read'), dict(op='read'))

    def test_eof_invalid_json_nonfinite_and_wrong_id_close_child(self):
        for mode in ('eof', 'malformed', 'nonfinite', 'wrong-id'):
            with self.subTest(mode=mode):
                child = self.child(mode)
                with self.assertRaises((RuntimeError, ValueError)):
                    child.request('read', timeout=2)
                self.assertIsNotNone(child.process.poll())
                self.assertFalse(child._io.is_alive())

    def test_response_and_blocked_write_deadlines_terminate_child(self):
        for mode in ('timeout', 'blocked-write'):
            with self.subTest(mode=mode):
                child = self.child(mode)
                with self.assertRaisesRegex(RuntimeError, 'timed out'):
                    child.request('read', dict(payload='x'*1048576), timeout=.2)
                self.assertIsNotNone(child.process.poll())
                self.assertFalse(child._io.is_alive())

    def test_wrong_thread_cannot_mutate_or_close_session(self):
        child = self.child()
        errors = []
        def foreign():
            for call in (lambda: child.request('step'), child.close):
                try:
                    call()
                except RuntimeError as error:
                    errors.append(str(error))
        thread = threading.Thread(target=foreign)
        thread.start(); thread.join(2)
        self.assertEqual(len(errors), 2)
        self.assertTrue(all('owning thread' in value for value in errors))
        self.assertEqual(child.request('read'), dict(op='read'))

    def test_nonfinite_command_rejected_before_pipe_write(self):
        child = self.child()
        with self.assertRaises(ValueError):
            child.request('command', dict(value=float('nan')))
        self.assertEqual(child.request('read'), dict(op='read'))

    def test_binary_newline_bytes_do_not_desynchronize_next_response(self):
        child=self.child('binary')
        for _ in range(2):
            self.assertEqual(child.request('read'),dict(op='read',_binary_payload=bytes([0,10,13,255,123,125])))

    def test_invalid_binary_length_and_torn_payload_abort_owned_child(self):
        for mode in ('binary-oversize','binary-short'):
            with self.subTest(mode=mode):
                child=self.child(mode)
                with self.assertRaises(RuntimeError):child.request('read',timeout=1)
                self.assertIsNotNone(child.process.poll())

    def test_lost_owner_does_not_leave_an_idle_child_alive(self):
        child = self.child()
        child.request('read')
        process, worker = child.process, child._io
        self.children.remove(child)
        reference = weakref.ref(child)
        del child
        gc.collect()
        self.assertIsNone(reference())
        self.assertIsNotNone(process.poll())
        self.assertFalse(worker.is_alive())


if __name__ == '__main__':
    unittest.main()

"""Progress IO isolation with real finite CPU children, never Torch/GPU training."""
import contextlib
import errno
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

import studio_training as training

CHILD = r'''
import json,os,sys,time
from pathlib import Path
sys.path.insert(0,'tools/g1_workbench')
from act_baseline import write_json
output=Path(sys.argv[1]);output.mkdir(parents=True,exist_ok=True)
mode=sys.argv[2];step=0;cancelled=False
for step in range(1,31):
    if (output/'cancel').exists():cancelled=True;break
    write_json(output/'progress.json',dict(phase='training',step=step,total=30));time.sleep(.05)
policy=output/'policy';policy.mkdir()
(policy/'cpu-fixture.txt').write_text('Not a model; CPU supervision test only')
summary=dict(phase='cancelled' if cancelled else 'completed',checkpoint=str(policy),
    checkpoint_saved=True,training_step=step,cancelled=cancelled)
(output/'checkpoint.json').write_text(json.dumps(dict(directory=str(policy),training_step=step)),encoding='utf-8')
(output/'training-summary.json').write_text('{' if mode=='corrupt' else json.dumps(summary),encoding='utf-8')
'''


class ProgressSupervisionTest(unittest.TestCase):
    def setUp(self):
        base=Path(__file__).resolve().parents[2]/'tmp/studio-training-progress-tests'
        base.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=base);self.addCleanup(self.temp.cleanup)
        self.root=Path(self.temp.name);self.children=[]
        self.addCleanup(self.reap)

    def reap(self):
        for child in self.children:
            if child.poll() is None:child.kill()
            child.wait(timeout=3)

    def run_child(self,*,refusals=0,persistent=False,cancel_requested=False,mode='ok',provider='act',terminal_refused=False):
        output=self.root/'training';messages=[];diagnostics=io.StringIO();cancel=threading.Event()
        actual_popen=subprocess.Popen;actual_read=Path.read_text;calls=0
        def spawn(command,**kwargs):
            child=actual_popen([sys.executable,'-u','-c',CHILD,str(output),mode],**kwargs)
            self.children.append(child);return child
        def read(path,*args,**kwargs):
            nonlocal calls
            if path==output/'progress.json':
                calls+=1
                if persistent or calls<=refusals:
                    raise PermissionError(errno.EACCES,'isolated progress read refusal',str(path))
            if terminal_refused and path==output/'training-summary.json':
                raise PermissionError(errno.EACCES,'isolated terminal read refusal',str(path))
            return actual_read(path,*args,**kwargs)
        def publish(value):
            messages.append(value)
            if cancel_requested:cancel.set()
        try:
            with patch.object(training.subprocess,'Popen',side_effect=spawn),patch.object(Path,'read_text',read),contextlib.redirect_stderr(diagnostics):
                result=training.run_training(self.root/'bundle',output,dict(provider=provider),publish,cancel)
        except Exception as error:
            error.test_observation=dict(output=output,messages=messages,diagnostics=diagnostics.getvalue(),calls=calls)
            log=output.with_suffix('.log') if provider=='smolvla' else output/'worker.log'
            if log.exists():error.add_note(actual_read(log,encoding='utf-8'))
            raise
        self.assertEqual(self.children[0].returncode,0)
        return result,output,messages,diagnostics.getvalue(),calls

    def test_transient_progress_read_refusal_recovers_without_cancelling_real_child(self):
        result,output,messages,logs,calls=self.run_child(refusals=3)
        self.assertEqual(result['phase'],'completed');self.assertFalse((output/'cancel').exists())
        self.assertIn('progress_read_retrying',logs);self.assertIn('progress_read_recovered',logs)
        self.assertNotIn('progress_observation_disabled',logs)
        self.assertTrue(any('"step"' in message for message in messages));self.assertGreater(calls,3)
        record=json.loads(logs.splitlines()[0]);self.assertEqual(record['errno'],errno.EACCES)
        self.assertEqual(record['path'],str(output/'progress.json'))

    def test_persistent_refusal_disables_only_observation_after_exact_finite_budget(self):
        result,output,messages,logs,calls=self.run_child(persistent=True)
        self.assertEqual(result['phase'],'completed');self.assertFalse((output/'cancel').exists())
        self.assertEqual(calls,10)
        self.assertEqual(logs.count('progress_observation_disabled'),1)
        self.assertTrue(any('Training continues' in message and 'disabled' in message for message in messages))

    def test_user_cancel_still_reaches_child_and_returns_a_cancellation_receipt(self):
        with self.assertRaises(InterruptedError) as raised:self.run_child(refusals=1,cancel_requested=True)
        self.assertTrue(raised.exception.evidence['cancelled'])
        self.assertEqual(raised.exception.evidence['worker_exit_code'],0)
        self.assertTrue((raised.exception.test_observation['output']/'cancel').exists())
        self.assertEqual(self.children[0].returncode,0)

    def test_successful_process_with_corrupt_terminal_json_is_never_a_training_pass(self):
        with self.assertRaisesRegex(RuntimeError,'terminal receipt cannot be verified') as raised:self.run_child(mode='corrupt')
        self.assertEqual(raised.exception.evidence['worker_exit_code'],0)
        self.assertFalse((raised.exception.test_observation['output']/'cancel').exists())

    def test_terminal_read_permission_failure_is_bounded_and_keeps_exit_code(self):
        with self.assertRaisesRegex(RuntimeError,'terminal receipt cannot be verified') as raised:self.run_child(terminal_refused=True)
        self.assertEqual(raised.exception.evidence['worker_exit_code'],0)
        self.assertFalse((raised.exception.test_observation['output']/'cancel').exists())

    def test_smolvla_uses_the_same_nonfatal_observer_with_real_cpu_child(self):
        result,output,messages,logs,calls=self.run_child(refusals=2,provider='smolvla')
        self.assertEqual(result['provider'],'smolvla');self.assertTrue(result['checkpoint_saved'])
        self.assertFalse((output/'cancel').exists());self.assertIn('progress_read_recovered',logs)

    def test_terminal_receipt_retries_only_permission_errors_and_returns_actual_json(self):
        path=self.root/'terminal.json';path.write_text('{"phase":"completed"}')
        actual=Path.read_text;calls=0
        def read(candidate,*args,**kwargs):
            nonlocal calls
            calls+=1
            if calls<3:raise PermissionError(errno.EACCES,'isolated transient refusal')
            return actual(candidate,*args,**kwargs)
        with patch.object(Path,'read_text',read),patch.object(training.time,'sleep'):
            self.assertEqual(training.terminal_receipt(path,0),dict(phase='completed'))
        self.assertEqual(calls,3)


if __name__=='__main__':unittest.main()

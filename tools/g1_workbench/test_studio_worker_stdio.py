"""Finite CPU-only stdio boundary tests; no simulator/model allocation."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT/'tools'))
import studio_robotics_worker as worker

CPU_BIND_FIXTURE = r'''
import sys
from pathlib import Path
from types import SimpleNamespace
sys.path.insert(0,'tools');sys.path.insert(0,'tools/g1_workbench')
import studio_runtime
from studio_robotics_worker import main
class CpuBindingOwner:
    def __init__(self,root,emit):
        self.emit_raw=emit
        self.runtime=studio_runtime.StudioRuntime.__new__(studio_runtime.StudioRuntime)
        (root/'tasks').mkdir(parents=True)
        self.runtime.store=SimpleNamespace(root=root,active=None)
        self.runtime.inventory=None
    def submit(self,context):
        task=context['request']['task_document']
        native=dict(id='utf8-fixture-task',title=task['meta']['name'],
            description=task['meta']['description'],source_task=task)
        result=studio_runtime.StudioRuntime._command(self.runtime,'studio/task/bind',dict(task=native))
        print('中文 stdout 日志 🦾',flush=True)
        print('中文 stderr 日志 🦾',file=sys.stderr,flush=True)
        print('diagnostic path: \udca1',file=sys.stderr,flush=True)
        self.emit_raw(dict(event='completed',evidence=result,stdin_encoding=sys.stdin.encoding,
            stdin_errors=sys.stdin.errors,stdout_encoding=sys.stdout.encoding,stderr_encoding=sys.stderr.encoding))
    def close(self):pass
studio_runtime.Owner=CpuBindingOwner
main()
'''


class WorkerStdio(unittest.TestCase):
    def environment(self,directory):
        return dict(os.environ,DOROBOT_ROBOTICS_DATA_ROOT=directory,
            PYTHONUTF8='0',PYTHONIOENCODING='cp936:surrogateescape')

    def test_fresh_byte_pipe_preserves_bilingual_task_in_real_native_binding_json_and_events(self):
        scratch=ROOT/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            task=dict(meta=dict(reference=dict(id='task-utf8',version=1),name='木块 Capture—站立 🦾',
                description='审阅并发布；Keep original 中文 / English\n第二行'),configuration=dict(instruction='将木块放到目标 Place block'))
            command=dict(command='submit',request=dict(request_id='utf8-request',job_id='utf8-job',generation=1,
                request=dict(task_document=task)))
            process=subprocess.Popen([sys.executable,'-u','-c',CPU_BIND_FIXTURE],cwd=ROOT,
                stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,env=self.environment(directory))
            stdout,stderr=process.communicate((json.dumps(command,ensure_ascii=False)+'\n').encode('utf-8'),timeout=15)
            self.assertEqual(process.returncode,0,stderr.decode('utf-8'))
            self.assertNotIn('Traceback',stderr.decode('utf-8'))
            event=json.loads(stdout.decode('utf-8'))
            persisted=(Path(directory)/'tasks/utf8-fixture-task.json').read_bytes()
            native=json.loads(persisted.decode('utf-8'))
            self.assertEqual(native['source_task'],task)
            self.assertEqual(event['evidence']['task'],native)
            self.assertIn(task['meta']['name'].encode('utf-8'),persisted)
            self.assertIn(task['meta']['name'].encode('utf-8'),stdout)
            self.assertIn('中文 stdout 日志 🦾',stderr.decode('utf-8'))
            self.assertIn('中文 stderr 日志 🦾',stderr.decode('utf-8'))
            self.assertIn('diagnostic path: \\udca1',stderr.decode('utf-8'))
            self.assertEqual(event['stdin_errors'],'strict')
            for key in ('stdin_encoding','stdout_encoding','stderr_encoding'):self.assertEqual(event[key],'utf-8')
            self.assertEqual(json.loads((Path(directory)/'worker-status.json').read_text(encoding='utf-8'))['phase'],'stopped')

    def test_invalid_utf8_is_rejected_strictly_and_status_and_version_stay_finite(self):
        scratch=ROOT/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            entry=[sys.executable,str(ROOT/'tools/studio_robotics_worker.py')]
            environment=self.environment(directory)
            process=subprocess.Popen(entry,cwd=ROOT,stdin=subprocess.PIPE,stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,env=environment)
            stdout,stderr=process.communicate(b'{"command":"\xff"}\n',timeout=15)
            self.assertNotEqual(process.returncode,0)
            self.assertEqual(stdout,b'')
            self.assertIn('UnicodeDecodeError',stderr.decode('utf-8'))
            status=Path(directory)/'worker-status.json'
            document=json.loads(status.read_text(encoding='utf-8'));self.assertEqual(document['phase'],'stopped')
            document['message']='已停止 Stopped 🦾';status.write_text(json.dumps(document,ensure_ascii=False),encoding='utf-8')
            for flag in ('--version','--status'):
                result=subprocess.run(entry+[flag],cwd=ROOT,capture_output=True,env=environment,timeout=5)
                self.assertEqual(result.returncode,0,result.stderr.decode('utf-8'))
                if flag=='--version':self.assertEqual(result.stdout.decode('utf-8').strip(),worker.VERSION)
                else:self.assertEqual(json.loads(result.stdout.decode('utf-8')),document)

    def test_multiline_control_rejections_and_eof_do_not_create_business_pass(self):
        scratch=ROOT/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            environment=os.environ.copy();environment['DOROBOT_ROBOTICS_DATA_ROOT']=directory
            lines=[dict(command='control',protocol_version=1,request_id='control-'+str(index),job_id='missing',generation=index,control='cancel') for index in (1,2)]
            process=subprocess.Popen([sys.executable,str(ROOT/'tools/studio_robotics_worker.py')],
                stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,encoding='utf-8',env=environment,cwd=ROOT)
            stdout,stderr=process.communicate(''.join(json.dumps(value)+'\n' for value in lines),timeout=15)
            self.assertEqual(process.returncode,0,stderr)
            events=[json.loads(line) for line in stdout.splitlines()]
            self.assertEqual([event['event'] for event in events],['control_rejected','control_rejected'])
            self.assertEqual([event['request_id'] for event in events],['control-1','control-2'])
            status=json.loads((Path(directory)/'worker-status.json').read_text(encoding='utf-8'))
            self.assertEqual(status['phase'],'stopped')
            self.assertGreater(status['pid'],0);self.assertGreater(status['parent_pid'],0)
            self.assertNotEqual(status['pid'],status['parent_pid'])
            self.assertTrue(status['pid']==process.pid or status['parent_pid']==process.pid)
            self.assertEqual(Path(status['data_root']).resolve(),Path(directory).resolve())
            self.assertFalse((Path(directory)/'runtime').exists())

    def test_non_windows_boundary_does_not_call_windows_api(self):
        with patch('ctypes.WinDLL',create=True) as library,patch.object(worker.os,'name','posix'):
            self.assertIsNone(worker.isolate_child_stdin());library.assert_not_called()


if __name__=='__main__':unittest.main()

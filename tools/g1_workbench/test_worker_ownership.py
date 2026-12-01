"""Crash a disposable Jobs owner, never the user runtime; no training/model IO."""
import json
import os
from pathlib import Path
import signal
import site
import subprocess
import sys
import tempfile
import time
import unittest

TOOLS=Path(__file__).resolve().parent
BASE=TOOLS.parents[1]/'tmp/g1-workbench/tests'


def owner(directory):
    import jobs
    from dataset import Store
    directory=Path(directory)
    store=Store(directory/'data');store.save_task('verification','Ownership check','Move the left gripper.')
    # Only replace the algorithm entry for deterministic blocking. Jobs.start's
    # real inherited control pipe and worker.watch_parent remain unchanged.
    jobs.__file__=str(directory/'jobs.py')
    manager=jobs.Jobs(directory/'jobs')
    job=manager.start('validate',dict(task_id='verification'),store.root)
    (directory/'owner.json').write_text(json.dumps(dict(pid=os.getpid(),job=job)),encoding='utf-8')
    time.sleep(30)


class WorkerOwnership(unittest.TestCase):
    def exercise(self,cooperative):
        BASE.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=BASE) as temporary:
            directory=Path(temporary)
            wrapper=f'''import sys,json,time,types,os
from pathlib import Path
sys.path.insert(0,{str(TOOLS)!r})
import worker
worker.PARENT_GRACE_SECONDS=.5
def algorithm(config):
    output=Path(config['output'])
    (output/'algorithm-started.json').write_text(json.dumps(dict(pid=os.getpid())),encoding='utf-8')
    while True:
        if {cooperative!r} and (output/'cancel').exists():
            (output/'cancel-ack').write_text('cooperative',encoding='utf-8');return
        time.sleep(.02)
sys.modules['vla']=types.SimpleNamespace(run=algorithm)
worker.main()
'''
            (directory/'worker.py').write_text(wrapper,encoding='utf-8')
            child_pid=None;child_handle=None;process=None;output=None
            with (directory/'owner.log').open('wb') as log:
                try:
                    process=subprocess.Popen([sys._base_executable,str(Path(__file__).resolve()),'--owner',str(directory)],
                        stdout=log,stderr=subprocess.STDOUT,stdin=subprocess.DEVNULL,
                        env=dict(os.environ,PYTHONPATH=os.pathsep.join(site.getsitepackages())),
                        creationflags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0)
                    deadline=time.monotonic()+10
                    while time.monotonic()<deadline:
                        reports=list((directory/'jobs').glob('*/algorithm-started.json'))
                        if reports:break
                        if process.poll() is not None:self.fail((directory/'owner.log').read_text(encoding='utf-8'))
                        time.sleep(.02)
                    self.assertTrue(reports,'Worker did not enter the controlled algorithm')
                    output=reports[0].parent;child_pid=json.loads(reports[0].read_text(encoding='utf-8'))['pid']
                    if os.name=='nt':
                        import ctypes
                        from ctypes import wintypes
                        kernel=ctypes.WinDLL('kernel32',use_last_error=True)
                        kernel.OpenProcess.argtypes=[wintypes.DWORD,wintypes.BOOL,wintypes.DWORD];kernel.OpenProcess.restype=wintypes.HANDLE
                        kernel.WaitForSingleObject.argtypes=[wintypes.HANDLE,wintypes.DWORD]
                        kernel.TerminateProcess.argtypes=[wintypes.HANDLE,wintypes.UINT]
                        kernel.CloseHandle.argtypes=[wintypes.HANDLE]
                        child_handle=kernel.OpenProcess(0x100001,False,child_pid);self.assertTrue(child_handle)
                    process.kill();process.wait(timeout=4)  # abrupt exit: no Jobs.close()
                    deadline=time.monotonic()+5
                    while time.monotonic()<deadline:
                        if os.name=='nt':
                            if kernel.WaitForSingleObject(child_handle,20)==0:break
                        else:
                            command=subprocess.run(['ps','-p',str(child_pid),'-o','command='],capture_output=True,text=True).stdout
                            if str(directory/'worker.py') not in command:break
                        time.sleep(.02)
                    else:self.fail('Worker outlived its owner and grace period')
                    self.assertTrue((output/'cancel').is_file())
                    report=json.loads((output/'parent-disconnect.json').read_text(encoding='utf-8'))
                    self.assertIn('control pipe closed',report['reason'])
                    self.assertEqual((output/'cancel-ack').exists(),cooperative)
                finally:
                    if process and process.poll() is None:process.kill();process.wait(timeout=4)
                    if child_handle:
                        if kernel.WaitForSingleObject(child_handle,0)!=0:kernel.TerminateProcess(child_handle,1);kernel.WaitForSingleObject(child_handle,4000)
                        kernel.CloseHandle(child_handle)
                    elif child_pid and os.name!='nt':
                        command=subprocess.run(['ps','-p',str(child_pid),'-o','command='],capture_output=True,text=True).stdout
                        if str(directory/'worker.py') in command:os.killpg(child_pid,signal.SIGKILL)

    def test_parent_crash_requests_cancel_and_allows_checkpoint_cleanup(self):self.exercise(True)
    def test_parent_crash_terminates_a_stuck_algorithm_after_grace(self):self.exercise(False)


if __name__=='__main__':
    if len(sys.argv)>1 and sys.argv[1]=='--owner':owner(sys.argv[2])
    else:unittest.main()

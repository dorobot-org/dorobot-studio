"""Fresh-interpreter Windows regression, without a renderer or GPU initialization."""
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[2]
CHILD = r'''
import json,os,sys,threading,time
sys.path.insert(0,'tools/g1_workbench')
import display_worker as engine
assert 'numpy' not in sys.modules
commands=engine.CommandPipe(sys.stdin.fileno())
identity=dict(workspace='rl',owner='cpu-fixture',epoch=1,environment='fixture')
first=dict(identity=identity,pid=os.getpid(),slot=(os.getpid()<<32)+1,size=[320,240],input=1,camera={})
if sys.argv[1]=='old':
    inputs=engine.DisplayInputs(first)
    reader=threading.Thread(target=inputs.camera_reader,args=(commands,))
    reader.start();time.sleep(.1)
    print('reader-blocked-before-import',flush=True)
    import rendering
    inputs.finish(engine.DisplayEnded('cpu-fixture-complete'));commands.join(reader)
else:
    class Complete(Exception):pass
    def report(stage):
        if stage=='scene_recipe':raise Complete()
    try:engine.run(sys.stdout,first,commands,startup_report=report)
    except Complete:pass
print(json.dumps(dict(imported='numpy' in sys.modules,finished=True)),flush=True)
'''


@unittest.skipUnless(os.name == 'nt', 'Windows CRT stdin descriptor lock regression')
class ImportOrderTest(unittest.TestCase):
    def start(self, mode):
        return subprocess.Popen([sys.executable,'-u','-c',CHILD,mode],cwd=ROOT,
            stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,
            env=dict(os.environ,G1_TRACE_DISPLAY_STARTUP='0'))

    def finish(self, child):
        if not child.stdin.closed:
            child.stdin.close()
        if child.poll() is None:
            child.kill()
        child.wait(timeout=3)
        child.stdout.close();child.stderr.close()

    def test_old_order_blocks_until_stdin_closes_and_production_order_finishes_with_pipe_open(self):
        old=self.start('old')
        try:
            self.assertEqual(old.stdout.readline().strip(),b'reader-blocked-before-import')
            with self.assertRaises(subprocess.TimeoutExpired):old.wait(timeout=2)
            old.stdin.close()
            self.assertEqual(old.wait(timeout=5),0,old.stderr.read())
            self.assertEqual(json.loads(old.stdout.read()),dict(imported=True,finished=True))
        finally:self.finish(old)
        current=self.start('new')
        try:
            # Keep stdin open: production import ordering and cancellation must
            # complete without the parent releasing the blocked descriptor.
            self.assertEqual(current.wait(timeout=5),0,current.stderr.read())
            self.assertFalse(current.stdin.closed)
            self.assertEqual(json.loads(current.stdout.read()),dict(imported=True,finished=True))
        finally:self.finish(current)


class ImportFailureTest(unittest.TestCase):
    def test_import_failure_does_not_start_or_join_an_unstarted_reader(self):
        import builtins
        import display_worker as engine
        original = builtins.__import__
        def fail(name, *args, **kwargs):
            if name == 'assets':raise ImportError('isolated import failure')
            return original(name, *args, **kwargs)
        first = dict(identity=dict(workspace='rl',epoch=1),pid=os.getpid(),
            slot=(os.getpid()<<32)+1,size=[320,240])
        commands = Mock()
        with patch.object(builtins,'__import__',side_effect=fail), patch.object(engine.threading.Thread,'start') as start:
            with self.assertRaisesRegex(ImportError,'isolated import failure'):
                engine.run(None,first,commands)
        start.assert_not_called()
        commands.join.assert_not_called()


if __name__ == '__main__':unittest.main()

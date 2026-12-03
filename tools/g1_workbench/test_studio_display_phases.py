"""CPU protocol tests; the renderer and command reader are isolated fixtures."""
import contextlib
import faulthandler
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import display_worker as engine
import presentation_native
import presentation_scene
import rendering
from studio_robotics_display import report_phase, startup_report, StartupStackTrace


class StartupStackTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.base = Path(__file__).resolve().parents[2]/'tmp/g1-workbench/display-stack-tests'
        cls.base.mkdir(parents=True, exist_ok=True)

    def test_disabled_has_no_file_and_enabled_cancels_and_closes_idempotently(self):
        with tempfile.TemporaryDirectory(dir=self.base) as directory:
            root = Path(directory)
            with patch.dict(os.environ, {'G1_TRACE_DISPLAY_STARTUP':'0','DOROBOT_ROBOTICS_DATA_ROOT':directory}):
                with patch.object(faulthandler, 'dump_traceback_later') as schedule:
                    with StartupStackTrace():
                        pass
                    schedule.assert_not_called()
            self.assertFalse((root/'logs').exists())
            with patch.dict(os.environ, {'G1_TRACE_DISPLAY_STARTUP':'1','DOROBOT_ROBOTICS_DATA_ROOT':directory}):
                with patch.object(faulthandler, 'dump_traceback_later') as schedule, patch.object(faulthandler, 'cancel_dump_traceback_later') as cancel:
                    with self.assertRaisesRegex(RuntimeError, 'fixture failure'):
                        with StartupStackTrace() as diagnostic:
                            handle = diagnostic.file
                            schedule.assert_called_once_with(10,repeat=False,file=handle,exit=False)
                            diagnostic.close()  # Same callback used after the first successful frame.
                            self.assertTrue(handle.closed)
                            diagnostic.close()
                            raise RuntimeError('fixture failure')
                    cancel.assert_called_once()

    def test_invalid_root_and_redirected_logs_are_rejected_in_isolated_fixtures(self):
        with patch.dict(os.environ, {'G1_TRACE_DISPLAY_STARTUP':'1','DOROBOT_ROBOTICS_DATA_ROOT':'relative-fixture'}):
            with self.assertRaisesRegex(ValueError, 'absolute'):
                with StartupStackTrace():
                    pass
        with tempfile.TemporaryDirectory(dir=self.base) as directory:
            with patch.dict(os.environ, {'G1_TRACE_DISPLAY_STARTUP':'1','DOROBOT_ROBOTICS_DATA_ROOT':directory}):
                with patch.object(Path, 'is_junction', return_value=True):
                    with self.assertRaisesRegex(ValueError, 'cannot be a link'):
                        with StartupStackTrace():
                            pass
            self.assertEqual(list(Path(directory).iterdir()), [])

    def test_real_ten_second_stack_capture_is_once_and_contains_all_cpu_threads(self):
        root = Path(__file__).resolve().parents[2]
        with tempfile.TemporaryDirectory(dir=self.base) as directory:
            script = """
import sys,threading,time
sys.path.insert(0,'tools');sys.path.insert(0,'tools/g1_workbench')
from studio_robotics_display import StartupStackTrace
stop=threading.Event();worker=threading.Thread(target=stop.wait,name='cpu-stack-fixture');worker.start()
try:
    with StartupStackTrace():time.sleep(10.3)
finally:stop.set();worker.join()
"""
            process = subprocess.run([sys.executable,'-c',script],cwd=root,
                env=dict(os.environ,G1_TRACE_DISPLAY_STARTUP='1',DOROBOT_ROBOTICS_DATA_ROOT=directory),
                capture_output=True,timeout=15)
            self.assertEqual(process.returncode,0,process.stderr)
            logs = list((Path(directory)/'logs').glob('display-startup-*.log'))
            self.assertEqual(len(logs),1)
            content = logs[0].read_text()
            self.assertEqual(content.count('Timeout (0:00:10)!'),1)
            self.assertIn('threading.py',content)
            self.assertIn('most recent call first',content)


class StartupPhaseTest(unittest.TestCase):
    def test_older_desktop_does_not_receive_unnegotiated_stage_packets(self):
        protocol = io.StringIO()
        first = {'identity':{'epoch':1}}
        self.assertIsNone(startup_report(protocol, first))
        self.assertEqual(protocol.getvalue(), '')
        for unsupported in [0, 2, '1']:
            self.assertIsNone(startup_report(protocol, dict(first, startup_phase_protocol=unsupported)))
        report = startup_report(protocol, dict(first, startup_phase_protocol=1))
        report('python_imports')
        self.assertEqual([json.loads(line)['phase'] for line in protocol.getvalue().splitlines()],
            ['command_received','python_imports'])

    def test_phase_packets_are_line_framed_and_duplicate_stages_are_suppressed(self):
        identity = dict(epoch=1, workspace='rl', owner='fixture')
        protocol = io.StringIO()
        trace = engine.StartupTrace(identity, 7, lambda stage: report_phase(protocol, identity, stage))
        trace.begin('native_load')
        trace.begin('native_load')
        trace.begin('prepare_display_device')
        packets = [json.loads(line) for line in protocol.getvalue().splitlines()]
        self.assertEqual([p['phase'] for p in packets], ['native_load', 'prepare_display_device'])
        self.assertTrue(all(p['kind'] == 'startup_phase' and p['identity'] == identity for p in packets))
        # Existing non-Studio consumers retain their original stdout contract.
        engine.StartupTrace(identity, 7).begin('native_load')

    def test_real_run_reports_before_cpu_fixture_operations_and_preserves_cleanup(self):
        for first_frame in (False, True):
            with self.subTest(first_frame=first_frame):
                self.run_fixture(first_frame)

    def run_fixture(self, first_frame):
        identity = dict(workspace='rl', pid=42, epoch=1, owner='fixture', environment='fixture')
        protocol = io.StringIO()
        stages = []
        closed = threading.Event()

        def report(stage):
            stages.append(stage)
            report_phase(protocol, identity, stage)

        class Inputs(engine.DisplayInputs):
            def camera_reader(self, commands):
                self.stop.wait(2)

            def fetch(self, *args):
                self_test.assertEqual(stages[-1], 'scene_recipe')
                return 200, json.dumps(dict(identity=identity, contract={'sha256':'fixture'},
                    scene={'assets':{}})).encode()

            def pose_reader(self, *args):
                with self.condition:
                    self.pose = ({'serial':1, 'follow_anchor':None}, SimpleNamespace(sequence=0,sim_time=0.))
                    self.condition.notify_all()

        class Native:
            @staticmethod
            def prepare_gpu_display(**kwargs):
                self_test.assertEqual(stages[-1], 'prepare_display_device')
                return {'adapter_id':[1,0], 'adapter_id_kind':'cpu-fixture'}

        class Renderer:
            def __init__(self, *args, **kwargs):
                self_test.assertEqual(stages[-1], 'scene_construct')

            def render(self, *args, **kwargs):
                self_test.assertEqual(stages[-1], 'first_render_and_export')
                if first_frame:
                    return dict(adapter_id=[1,0],adapter_id_kind='cpu-fixture',gpu_slot=(42<<32)+1)
                raise RuntimeError('expected CPU fixture stop')

            def close(self):
                closed.set()

        self_test = self
        first = dict(identity=identity, slot=(42<<32)+1, pid=42, size=[320,240],
            input=1, input_ms=123, camera=dict(lookat=[0,0,0], distance=1, azimuth=0, elevation=0,
                appearance='day', show_grid=False))
        commands = SimpleNamespace(join=lambda thread: thread.join(2))
        def complete():
            self.assertEqual(json.loads(protocol.getvalue().splitlines()[-1])['frame'],1)
            self.assertFalse(closed.is_set())
            raise RuntimeError('expected CPU fixture stop')
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.object(engine, 'DisplayInputs', Inputs))
            stack.enter_context(patch.object(presentation_native, 'load', return_value=SimpleNamespace(PresentationRenderer=Native)))
            stack.enter_context(patch.object(presentation_scene, 'PresentationScene', Renderer))
            stack.enter_context(patch.object(rendering, 'SceneDescription', side_effect=lambda **kwargs: SimpleNamespace(**kwargs)))
            with self.assertRaisesRegex(RuntimeError, 'expected CPU fixture stop'):
                engine.run(protocol, first, commands, startup_report=report,
                    startup_complete=complete if first_frame else None)
        self.assertTrue(closed.is_set())
        self.assertEqual(stages, ['python_imports', 'scene_recipe', 'native_load',
            'prepare_display_device', 'scene_construct', 'waiting_pose', 'first_render_and_export'])
        self.assertEqual([p['phase'] for line in protocol.getvalue().splitlines()
            if (p:=json.loads(line)).get('kind')=='startup_phase'], stages)


if __name__ == '__main__':
    unittest.main()

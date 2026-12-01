"""Shutdown waits through an acknowledged server's draining period."""
from contextlib import nullcontext
import unittest
from unittest.mock import patch
from unittest.mock import MagicMock
from pathlib import Path
import sys
import os
import subprocess
import ctypes
import manage
from processes import owns_reported_process


class Shutdown(unittest.TestCase):
    def test_newly_spawned_service_accepts_without_loading_default_robot(self):
        identity={'pid':17,'service_phase':'accepting','workspaces':{'manipulation':{'phase':'not_loaded'}}}
        process=MagicMock(pid=17);process.poll.return_value=None
        with patch.object(manage,'lock',return_value=nullcontext()),patch.object(manage,'state',side_effect=[None,identity]),patch.object(manage,'check_owner') as check,patch.object(manage,'environment',return_value={}),patch.object(manage,'require_python',return_value='mock-python'),patch('presentation_native.ensure_built'),patch('native_simulation.ensure_built'),patch.object(manage.windows_graphics,'prepare',return_value=('mock-python',{})),patch.object(manage,'spawn',return_value=(process,'fixture logs')),patch.object(manage,'api') as request:
            manage.start()
        check.assert_called_once();request.assert_not_called()

    def test_accepting_service_can_be_reused_before_any_workspace_starts(self):
        value={'pid':123,'service_phase':'accepting','workspaces':{}}
        with patch.object(manage,'lock',return_value=nullcontext()),patch.object(manage,'state',return_value=value),patch.object(manage,'check_owner') as check,patch.object(manage,'spawn') as spawn:
            manage.start()
        check.assert_called_once();spawn.assert_not_called()

    def test_legacy_state_is_used_only_when_health_is_missing(self):
        missing=manage.HTTPError('mock://runtime/health',404,'Not found',{},None)
        with patch.object(manage,'api',side_effect=[missing,{'pid':123}]) as api:
            self.assertEqual(manage.state(),{'pid':123})
        self.assertEqual([call.args[0] for call in api.call_args_list],['health','state'])

    def test_draining_http_response_is_not_a_stop_failure_or_exit_proof(self):
        owned={'pid':123}
        with patch.object(manage,'lock',return_value=nullcontext()), \
             patch.object(manage,'state',side_effect=[owned,RuntimeError('HTTP draining'),owned,None]) as state, \
             patch.object(manage,'check_owner'),patch.object(manage,'api') as api, \
             patch.object(manage.time,'sleep'):
            manage.stop()
        self.assertEqual(state.call_count,4)
        api.assert_called_once_with('shutdown',{})

    def test_replacement_is_never_shutdown(self):
        with patch.object(manage,'lock',return_value=nullcontext()), \
             patch.object(manage,'state',side_effect=[{'pid':123},{'pid':456}]), \
             patch.object(manage,'check_owner'),patch.object(manage,'api') as api:
            with self.assertRaisesRegex(RuntimeError,'replacement'):
                manage.stop()
        api.assert_called_once_with('shutdown',{})

    def test_foreign_owner_fails_before_shutdown(self):
        with patch.object(manage,'lock',return_value=nullcontext()), \
             patch.object(manage,'state',return_value={'pid':123}), \
             patch.object(manage,'check_owner',side_effect=RuntimeError('foreign owner')), \
             patch.object(manage,'api') as api:
            with self.assertRaisesRegex(RuntimeError,'foreign owner'):
                manage.stop()
        api.assert_not_called()


class StartupProbe(unittest.TestCase):
    @unittest.skipUnless(os.name=='nt','Windows venv redirector ownership')
    def test_venv_redirector_accepts_only_its_live_expected_interpreter(self):
        process=subprocess.Popen([str(manage.python_path()),'-c',
            'import os,sys;print(os.getpid(),flush=True);sys.stdin.read()'],
            stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
        try:
            pid=int(process.stdout.readline())
            self.assertTrue(owns_reported_process(process,pid,redirect_executable=sys._base_executable))
            self.assertFalse(owns_reported_process(process,os.getpid(),redirect_executable=sys._base_executable))
            if pid!=process.pid:
                self.assertFalse(owns_reported_process(process,pid,redirect_executable='C:/unrelated/python.exe'))
        finally:
            process.stdin.close();process.wait(timeout=5);process.stdout.close()
        self.assertFalse(owns_reported_process(process,pid,redirect_executable=sys._base_executable))

    def test_only_owned_startup_can_wait_through_native_gil_stall(self):
        socket=MagicMock()
        socket.__enter__.return_value.connect_ex.return_value=0
        with patch.object(manage,'api',side_effect=TimeoutError('native preparation')), \
             patch.object(manage.socket,'socket',return_value=socket):
            with self.assertRaisesRegex(RuntimeError,'occupied'):
                manage.state()
            self.assertIsNone(manage.state(starting_owned=True))

    def test_startup_does_not_accept_an_incompatible_response(self):
        with patch.object(manage,'api',return_value=['foreign']):
            with self.assertRaisesRegex(RuntimeError,'incompatible'):
                manage.state(starting_owned=True)


class ConsoleSession(unittest.TestCase):
    def kernel(self, session=0, succeeds=True):
        kernel=MagicMock()
        def query(pid, result):
            self.assertEqual(pid, os.getpid())
            result._obj.value=session
            return succeeds
        kernel.ProcessIdToSessionId.side_effect=query
        return kernel

    def test_session_zero_rejects_both_entries_before_any_start_or_spawn(self):
        for action in ('console','_console'):
            with self.subTest(action=action), \
                 patch.object(manage.sys,'platform','win32'), \
                 patch.object(ctypes,'WinDLL',return_value=self.kernel(),create=True), \
                 patch.object(sys,'argv',['manage.py',action]), \
                 patch.object(manage.os,'chdir'), \
                 patch.object(manage.shutil,'which',return_value='mise'), \
                 patch.object(manage,'lock') as lock, \
                 patch.object(manage,'start') as start, \
                 patch.object(manage,'spawn') as spawn, \
                 patch.object(manage.subprocess,'call') as call:
                with self.assertRaisesRegex(RuntimeError,'Session 0'):
                    manage.main()
                lock.assert_not_called();start.assert_not_called()
                spawn.assert_not_called();call.assert_not_called()

    def test_non_windows_does_not_load_windows_api(self):
        with patch.object(manage.sys,'platform','linux'), \
             patch.object(ctypes,'WinDLL',create=True) as dll:
            manage.require_interactive_console_session()
        dll.assert_not_called()

    def test_session_one_allows_supervisor_without_claiming_window_ready(self):
        process=MagicMock();process.poll.return_value=None
        with patch.object(manage.sys,'platform','win32'), \
             patch.object(ctypes,'WinDLL',return_value=self.kernel(session=1),create=True), \
             patch.object(sys,'argv',['manage.py','console']), \
             patch.object(manage.os,'chdir'), \
             patch.object(manage.shutil,'which',return_value='mise'), \
             patch.object(manage,'lock',return_value=nullcontext()), \
             patch.object(manage,'spawn',return_value=(process,'fixture logs')) as spawn, \
             patch.object(manage.time,'sleep'),patch('builtins.print') as output:
            manage.main()
        spawn.assert_called_once()
        self.assertIn('supervisor started',output.call_args.args[0])
        self.assertIn('native window readiness has not been confirmed',output.call_args.args[0])

    def test_windows_api_failure_stops_before_launch(self):
        for action in ('console','_console'):
            with self.subTest(action=action), \
                 patch.object(manage.sys,'platform','win32'), \
                 patch.object(ctypes,'WinDLL',return_value=self.kernel(succeeds=False),create=True), \
                 patch.object(ctypes,'get_last_error',return_value=5,create=True), \
                 patch.object(ctypes,'WinError',return_value=OSError('session query failed'),create=True), \
                 patch.object(sys,'argv',['manage.py',action]), \
                 patch.object(manage.os,'chdir'), \
                 patch.object(manage.shutil,'which',return_value='mise'), \
                 patch.object(manage,'start') as start,patch.object(manage,'spawn') as spawn:
                with self.assertRaisesRegex(OSError,'session query failed'):
                    manage.main()
                start.assert_not_called();spawn.assert_not_called()


class SetupScope(unittest.TestCase):
    def test_offline_training_installs_training_requirements_without_native_builds(self):
        with patch.object(manage,'python_path',return_value=Path(sys.executable)), \
             patch.object(manage,'environment',return_value={}), \
             patch.object(manage.subprocess,'run',return_value=MagicMock(returncode=0)) as run, \
             patch('presentation_native.ensure_built') as presentation, \
             patch('native_simulation.ensure_built') as simulation:
            manage.setup(offline_training=True)
        presentation.assert_not_called();simulation.assert_not_called()
        commands=[call.args[0] for call in run.call_args_list]
        self.assertTrue(any(str(Path(manage.__file__).with_name('requirements.txt')) in command for command in commands))
        self.assertTrue(any(command[-2:]==['pip','check'] for command in commands))

    def test_normal_runtime_setup_keeps_both_canonical_native_builds(self):
        with patch.object(manage,'python_path',return_value=Path(sys.executable)), \
             patch.object(manage,'environment',return_value={}), \
             patch.object(manage.subprocess,'run',return_value=MagicMock(returncode=0)), \
             patch('presentation_native.ensure_built') as presentation, \
             patch('native_simulation.ensure_built') as simulation:
            manage.setup()
        presentation.assert_called_once_with(sys.executable,{})
        simulation.assert_called_once_with(sys.executable,{})


class OfflineTrainingEntry(unittest.TestCase):
    def invoke(self,arguments):
        with patch.object(sys,'argv',['manage.py','train-bundle','test-bundle',*arguments]), \
             patch.object(manage,'require_python',return_value=sys.executable), \
             patch.object(manage,'environment',return_value={}), \
             patch.object(manage.os,'chdir'), \
             patch.object(manage.subprocess,'call',return_value=0) as call:
            self.assertEqual(manage.main(),0)
        return call.call_args.args[0]

    def test_canonical_entry_forwards_explicit_microbatch_and_resume_mode(self):
        command=self.invoke(['--batch-size','7','--microbatch-size','3','--resume-mode','weights','--validate-only'])
        for flag,value in (('--batch-size','7'),('--microbatch-size','3'),('--resume-mode','weights')):
            self.assertEqual(command[command.index(flag)+1],value)
        self.assertIn('--validate-only',command)

    def test_legacy_entry_does_not_inject_overrides_into_checkpoint_recipe(self):
        command=self.invoke([])
        self.assertNotIn('--batch-size',command)
        self.assertNotIn('--microbatch-size',command)
        self.assertNotIn('--resume-mode',command)


if __name__=='__main__':unittest.main()

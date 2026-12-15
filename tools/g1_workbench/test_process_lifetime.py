"""Finite Windows Job lifetime regression; no runtime or business service starts."""
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


ROOT = Path(__file__).resolve().parents[2]
WORK = ROOT / 'tmp/g1-workbench/process-lifetime'
NO_WINDOW = 0x08000000
BREAKAWAY = 0x01000000
WAIT_OBJECT_0 = 0
WAIT_TIMEOUT = 258


if os.name == 'nt':
    class BasicLimits(ctypes.Structure):
        _fields_ = [('PerProcessUserTimeLimit', ctypes.c_longlong), ('PerJobUserTimeLimit', ctypes.c_longlong),
                    ('LimitFlags', wintypes.DWORD), ('MinimumWorkingSetSize', ctypes.c_size_t),
                    ('MaximumWorkingSetSize', ctypes.c_size_t), ('ActiveProcessLimit', wintypes.DWORD),
                    ('Affinity', ctypes.c_size_t), ('PriorityClass', wintypes.DWORD), ('SchedulingClass', wintypes.DWORD)]

    class IoCounters(ctypes.Structure):
        _fields_ = [(name, ctypes.c_ulonglong) for name in ('ReadOperationCount', 'WriteOperationCount',
                    'OtherOperationCount', 'ReadTransferCount', 'WriteTransferCount', 'OtherTransferCount')]

    class ExtendedLimits(ctypes.Structure):
        _fields_ = [('BasicLimitInformation', BasicLimits), ('IoInfo', IoCounters),
                    ('ProcessMemoryLimit', ctypes.c_size_t), ('JobMemoryLimit', ctypes.c_size_t),
                    ('PeakProcessMemoryUsed', ctypes.c_size_t), ('PeakJobMemoryUsed', ctypes.c_size_t)]

    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    for name, arguments, result in (
        ('CreateJobObjectW', [ctypes.c_void_p, wintypes.LPCWSTR], wintypes.HANDLE),
        ('QueryInformationJobObject', [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD)], wintypes.BOOL),
        ('SetInformationJobObject', [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD], wintypes.BOOL),
        ('AssignProcessToJobObject', [wintypes.HANDLE, wintypes.HANDLE], wintypes.BOOL),
        ('OpenProcess', [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD], wintypes.HANDLE),
        ('GetCurrentProcess', [], wintypes.HANDLE),
        ('IsProcessInJob', [wintypes.HANDLE, wintypes.HANDLE, ctypes.POINTER(wintypes.BOOL)], wintypes.BOOL),
        ('TerminateProcess', [wintypes.HANDLE, wintypes.UINT], wintypes.BOOL),
        ('WaitForSingleObject', [wintypes.HANDLE, wintypes.DWORD], wintypes.DWORD),
        ('CloseHandle', [wintypes.HANDLE], wintypes.BOOL),
    ):
        function = getattr(kernel, name)
        function.argtypes = arguments
        function.restype = result


def checked(value):
    if not value:
        raise ctypes.WinError(ctypes.get_last_error())
    return value


def in_job(process, job=None):
    answer = wintypes.BOOL()
    checked(kernel.IsProcessInJob(process, job, ctypes.byref(answer)))
    return bool(answer.value)


def host_allows_job_breakaway():
    if not in_job(kernel.GetCurrentProcess()):
        return True
    limits = ExtendedLimits()
    returned = wintypes.DWORD()
    if not kernel.QueryInformationJobObject(None, 9, ctypes.byref(limits), ctypes.sizeof(limits), ctypes.byref(returned)):
        return False
    if not (limits.BasicLimitInformation.LimitFlags & (0x0800 | 0x1000)):
        return False
    # Nested ancestor Job Objects can still deny CREATE_BREAKAWAY_FROM_JOB with WinError 5.
    try:
        probe = subprocess.Popen(
            [sys._base_executable, '-c', 'pass'],
            cwd=ROOT,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            creationflags=NO_WINDOW | BREAKAWAY,
        )
    except PermissionError as error:
        if getattr(error, 'winerror', None) == 5:
            return False
        raise
    probe.wait(timeout=4)
    return True


def helper(directory, mode):
    """The parent assigns this process to its Job before releasing stdin."""
    assert sys.stdin.readline().strip() == 'go'
    directory = Path(directory)
    import manage
    manage.WORK = directory
    ready = directory/'child-ready.json'
    child_code = ('import json,os,time; from pathlib import Path; '
                  f'Path({str(ready)!r}).write_text(json.dumps(dict(pid=os.getpid())),encoding="utf-8"); '
                  'time.sleep(15)')
    command = [sys._base_executable, '-u', '-c', child_code]
    result = dict(helper_pid=os.getpid(), helper_in_job=in_job(kernel.GetCurrentProcess()))
    try:
        if mode != 'legacy':
            process, _ = manage.spawn(command, 'child')
        else:
            with (directory/'child-stdout.log').open('wb') as stdout, (directory/'child-stderr.log').open('wb') as stderr:
                process = subprocess.Popen(command, cwd=ROOT, stdin=subprocess.DEVNULL,
                                           stdout=stdout, stderr=stderr, creationflags=NO_WINDOW)
        result.update(pid=process.pid, child_in_any_job=in_job(int(process._handle)))
    except Exception as error:
        result.update(pid=None, error_type=type(error).__name__, error=str(error),
                      cause_winerror=getattr(error.__cause__, 'winerror', None))
    (directory/'spawn.json').write_text(json.dumps(result, indent=2), encoding='utf-8')
    # A benign Job does not kill this helper on close; the parent releases it
    # explicitly. Other cases close a terminating Job while it is still blocked.
    sys.stdin.readline()


@unittest.skipUnless(os.name == 'nt', 'Windows Job Object behavior')
class ProcessLifetime(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not host_allows_job_breakaway():
            raise unittest.SkipTest(
                'Host Windows Job Object disallows CREATE_BREAKAWAY_FROM_JOB; '
                'verify locally with: python -m unittest -v tools/g1_workbench/test_process_lifetime.py'
            )

    def exercise(self, mode, should_survive, flags=0x2800, rejected=False):
        WORK.mkdir(parents=True, exist_ok=True)
        directory = Path(tempfile.mkdtemp(prefix=mode+'-', dir=WORK))
        job = child_handle = None
        process = None
        evidence = dict(mode=mode, directory=str(directory), job_flags=flags,
                        launcher_in_job=in_job(kernel.GetCurrentProcess()))
        stdout = (directory/'helper-stdout.log').open('wb')
        stderr = (directory/'helper-stderr.log').open('wb')
        try:
            job = checked(kernel.CreateJobObjectW(None, None))
            limits = ExtendedLimits()
            limits.BasicLimitInformation.LimitFlags = flags
            checked(kernel.SetInformationJobObject(job, 9, ctypes.byref(limits), ctypes.sizeof(limits)))
            # A real interpreter avoids a virtualenv redirector spawning before
            # assignment. Escape any CI/tool Job so this test owns the hierarchy.
            process = subprocess.Popen([sys._base_executable, str(Path(__file__).resolve()),
                                        '--job-helper', str(directory), mode], cwd=ROOT,
                                       stdin=subprocess.PIPE, stdout=stdout, stderr=stderr,
                                       creationflags=NO_WINDOW | BREAKAWAY)
            checked(kernel.AssignProcessToJobObject(job, int(process._handle)))
            process.stdin.write(b'go\n')
            process.stdin.flush()
            deadline = time.monotonic()+6
            while time.monotonic() < deadline:
                if (directory/'spawn.json').exists() and (rejected or (directory/'child-ready.json').exists()):
                    break
                if process.poll() is not None:
                    self.fail('Helper exited before spawn: '+(directory/'helper-stderr.log').read_text(encoding='utf-8'))
                time.sleep(.02)
            self.assertTrue((directory/'spawn.json').exists(), 'Helper did not publish its owned child PID')
            result = json.loads((directory/'spawn.json').read_text(encoding='utf-8'))
            evidence.update(result)
            self.assertTrue(result['helper_in_job'])
            if rejected:
                self.assertIsNone(result['pid'])
                self.assertEqual(result['error_type'], 'RuntimeError')
                self.assertEqual(result['cause_winerror'], 5)
                self.assertIn('refused independent background startup', result['error'])
                self.assertFalse((directory/'child-ready.json').exists())
                checked(kernel.CloseHandle(job))
                job = None
                process.wait(timeout=4)
                self.assertFalse((directory/'child-ready.json').exists())
                evidence.update(launcher_job_closed=True, helper_exit=process.returncode,
                                child_was_not_created=True, passed=True)
                return
            child_handle = checked(kernel.OpenProcess(0x00100000 | 0x1000 | 0x0001, False, result['pid']))
            evidence['child_in_launcher_job'] = in_job(child_handle, job)
            self.assertEqual(evidence['child_in_launcher_job'], mode == 'legacy' or flags == 0)
            self.assertEqual(kernel.WaitForSingleObject(child_handle, 0), WAIT_TIMEOUT)
            if flags == 0:
                process.stdin.write(b'finish\n')
                process.stdin.flush()
                process.wait(timeout=4)
                self.assertEqual(process.returncode, 0)
                evidence['helper_exited_before_job_close'] = True
            checked(kernel.CloseHandle(job))
            job = None
            evidence['launcher_job_closed'] = True
            process.wait(timeout=4)
            wait_result = kernel.WaitForSingleObject(child_handle, 1200 if should_survive else 4000)
            evidence.update(helper_exit=process.returncode, child_alive_after_job_close=wait_result == WAIT_TIMEOUT)
            self.assertEqual(wait_result, WAIT_TIMEOUT if should_survive else WAIT_OBJECT_0)
            evidence['passed'] = True
        finally:
            if job:
                kernel.CloseHandle(job)
            if process is not None:
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=4)
                if process.stdin:
                    process.stdin.close()
            # Even a failure between child spawn and helper's report is cleaned
            # through the child's independently published PID.
            if not child_handle and (directory/'child-ready.json').exists():
                pid = json.loads((directory/'child-ready.json').read_text(encoding='utf-8'))['pid']
                child_handle = kernel.OpenProcess(0x00100000 | 0x0001, False, pid)
            if child_handle:
                if kernel.WaitForSingleObject(child_handle, 0) == WAIT_TIMEOUT:
                    checked(kernel.TerminateProcess(child_handle, 0))
                self.assertEqual(kernel.WaitForSingleObject(child_handle, 4000), WAIT_OBJECT_0)
                kernel.CloseHandle(child_handle)
                evidence['owned_child_stopped'] = True
            stdout.close()
            stderr.close()
            (directory/'result.json').write_text(json.dumps(evidence, indent=2), encoding='utf-8')

    def test_canonical_spawn_survives_its_launchers_job(self):
        self.exercise('canonical', True)

    def test_legacy_no_window_child_is_killed_with_launchers_job(self):
        self.exercise('legacy', False)

    def test_benign_job_allows_child_to_outlive_helper_without_breakaway(self):
        self.exercise('canonical-benign', True, flags=0)

    def test_restricted_terminating_job_refuses_spawn_without_a_child(self):
        self.exercise('canonical-restricted', False, flags=0x2000, rejected=True)


if __name__ == '__main__':
    if len(sys.argv) > 1 and sys.argv[1] == '--job-helper':
        helper(*sys.argv[2:])
    else:
        unittest.main()

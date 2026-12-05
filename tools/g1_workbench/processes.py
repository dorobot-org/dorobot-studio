"""Terminate only a subprocess tree owned by the caller."""
import os
import signal
import subprocess


def owns_reported_process(process, reported_pid, *, redirect_executable=None):
    """Accept the live child itself, or Windows venv's verified direct child.

    Keep the launcher alive, verify creation ordering and the interpreter's
    executable. A matching project/port response alone does not prove ownership.
    """
    if type(reported_pid) is not int or reported_pid<=0 or process.poll() is not None:return False
    if reported_pid==process.pid:return True
    if os.name!='nt' or redirect_executable is None:return False
    import ctypes
    from ctypes import wintypes
    class Entry(ctypes.Structure):
        _fields_=[('size',wintypes.DWORD),('usage',wintypes.DWORD),('pid',wintypes.DWORD),
            ('heap',ctypes.c_size_t),('module',wintypes.DWORD),('threads',wintypes.DWORD),
            ('parent',wintypes.DWORD),('priority',wintypes.LONG),('flags',wintypes.DWORD),
            ('name',wintypes.WCHAR*260)]
    kernel=ctypes.WinDLL('kernel32',use_last_error=True)
    kernel.CreateToolhelp32Snapshot.argtypes=[wintypes.DWORD,wintypes.DWORD]
    kernel.CreateToolhelp32Snapshot.restype=wintypes.HANDLE
    kernel.Process32FirstW.argtypes=[wintypes.HANDLE,ctypes.POINTER(Entry)]
    kernel.Process32NextW.argtypes=[wintypes.HANDLE,ctypes.POINTER(Entry)]
    kernel.OpenProcess.argtypes=[wintypes.DWORD,wintypes.BOOL,wintypes.DWORD]
    kernel.OpenProcess.restype=wintypes.HANDLE
    kernel.CloseHandle.argtypes=[wintypes.HANDLE]
    kernel.QueryFullProcessImageNameW.argtypes=[wintypes.HANDLE,wintypes.DWORD,wintypes.LPWSTR,ctypes.POINTER(wintypes.DWORD)]
    kernel.GetProcessTimes.argtypes=[wintypes.HANDLE,*([ctypes.POINTER(wintypes.FILETIME)]*4)]
    snapshot=kernel.CreateToolhelp32Snapshot(2,0)
    if snapshot==ctypes.c_void_p(-1).value:raise ctypes.WinError(ctypes.get_last_error())
    entry=Entry();entry.size=ctypes.sizeof(entry);parent=None
    try:
        valid=kernel.Process32FirstW(snapshot,ctypes.byref(entry))
        while valid:
            if entry.pid==reported_pid:parent=entry.parent;break
            valid=kernel.Process32NextW(snapshot,ctypes.byref(entry))
    finally:kernel.CloseHandle(snapshot)
    if parent!=process.pid:return False
    handles=[]
    try:
        times=[]
        for pid in (process.pid,reported_pid):
            handle=kernel.OpenProcess(0x1000,False,pid)
            if not handle:return False
            handles.append(handle)
            values=[wintypes.FILETIME() for _ in range(4)]
            if not kernel.GetProcessTimes(handle,*(ctypes.byref(v) for v in values)):return False
            times.append((values[0].dwHighDateTime<<32)|values[0].dwLowDateTime)
        name=ctypes.create_unicode_buffer(32768);length=wintypes.DWORD(len(name))
        if not kernel.QueryFullProcessImageNameW(handles[1],0,name,ctypes.byref(length)):return False
        return (process.poll() is None and times[1]>=times[0]
            and os.path.normcase(os.path.abspath(name.value))==os.path.normcase(os.path.abspath(redirect_executable)))
    finally:
        for handle in handles:kernel.CloseHandle(handle)


def background_options():
    """Detach from a terminating launch job; retain harmless desktop jobs."""
    if os.name != 'nt':
        return {'start_new_session': True}
    import ctypes
    from ctypes import wintypes

    class Limits(ctypes.Structure):
        _fields_ = [('process_time', ctypes.c_int64), ('job_time', ctypes.c_int64),
                    ('flags', wintypes.DWORD), ('min_working', ctypes.c_size_t),
                    ('max_working', ctypes.c_size_t), ('process_limit', wintypes.DWORD),
                    ('affinity', ctypes.c_size_t), ('priority', wintypes.DWORD),
                    ('scheduling', wintypes.DWORD)]

    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    kernel.GetCurrentProcess.restype = wintypes.HANDLE
    kernel.IsProcessInJob.argtypes = [wintypes.HANDLE, wintypes.HANDLE, ctypes.POINTER(wintypes.BOOL)]
    kernel.QueryInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.c_void_p]
    in_job = wintypes.BOOL()
    if not kernel.IsProcessInJob(kernel.GetCurrentProcess(), None, ctypes.byref(in_job)):
        raise ctypes.WinError(ctypes.get_last_error())
    flags = subprocess.CREATE_NO_WINDOW
    if in_job.value:
        limits = Limits()
        if not kernel.QueryInformationJobObject(None, 2, ctypes.byref(limits), ctypes.sizeof(limits), None):
            raise ctypes.WinError(ctypes.get_last_error())
        # KILL_ON_JOB_CLOSE, BREAKAWAY_OK, SILENT_BREAKAWAY_OK. A benign
        # scheduler/desktop job with none of these forbids explicit breakaway
        # but does not terminate its children when its launcher returns.
        if limits.flags & (0x2000 | 0x0800 | 0x1000):
            flags |= subprocess.CREATE_BREAKAWAY_FROM_JOB
    return {'creationflags': flags}


def terminate_owned(process, timeout=10):
    if process.poll() is not None:return
    if os.name=='nt':
        # A Windows virtualenv executable may be a redirector with a Python child.
        subprocess.run(['taskkill','/PID',str(process.pid),'/T','/F'],
                       stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,timeout=timeout)
    else:
        # Workers launched here own a session; never signal the caller's group.
        try:os.killpg(process.pid,signal.SIGTERM)
        except ProcessLookupError:pass
    try:process.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        if os.name!='nt':
            try:os.killpg(process.pid,signal.SIGKILL)
            except ProcessLookupError:pass
        else:process.kill()
        process.wait(timeout=timeout)

"""Optional Windows graphics preferences scoped to project executables.

The normal venv executable redirects to the shared mise interpreter on Windows.
Copying that interpreter's small executable (not its DLLs or installation) into
the venv gives Windows a project-specific executable identity. Its DLL directory
is added only to the spawned child's PATH; pyvenv.cfg still selects dependencies.
"""
import hashlib
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import time

CHOICES = ('auto', 'high-performance', 'power-saving')
NATIVE_EXECUTABLE = Path(__file__).resolve().parents[2]/'.cache/native-simulation/win32/nexus-sim-runtime.exe'


def validate(preference, platform=None):
    if preference not in CHOICES:
        raise ValueError(f'Unknown graphics preference: {preference}')
    if (platform or sys.platform) != 'win32' and preference != 'auto':
        raise ValueError('--graphics high-performance/power-saving is Windows-only; use auto on this platform.')
    return preference


def dedicated_python(venv_python):
    # Keep the interpreter basename: CPython derives sys._base_executable from
    # pyvenv.cfg's home plus this basename when spawning multiprocessing workers.
    # A sibling of Scripts still finds the same pyvenv.cfg one directory above.
    return Path(venv_python).parent.parent / 'g1-graphics/python.exe'


def legacy_dedicated_python(venv_python):
    """Previous local launcher path, accepted for shutdown only during migration."""
    return Path(venv_python).with_name('g1-python.exe')


def venv_base(venv_python, env):
    result = subprocess.run([str(venv_python), '-I', '-c',
        'import json,sys;print(json.dumps(dict(prefix=sys.prefix,base_prefix=sys.base_prefix,base_executable=sys._base_executable)))'],
        env=env, capture_output=True, text=True, check=True, timeout=15,
        creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
    value = json.loads(result.stdout)
    prefix = Path(value['prefix']).resolve()
    base = Path(value['base_executable']).resolve()
    if (prefix != Path(venv_python).resolve().parent.parent
            or prefix == Path(value['base_prefix']).resolve()
            or base.parent != Path(value['base_prefix']).resolve()
            or base.name.lower() != 'python.exe' or not base.is_file()):
        raise RuntimeError('Graphics launcher could not verify this project venv and its base interpreter; rerun g1:setup.')
    return base


def executable_in_use(executable):
    """Query executable identities without terminating or changing any process."""
    import ctypes
    from ctypes import wintypes
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    psapi = ctypes.WinDLL('psapi', use_last_error=True)
    kernel.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
    kernel.QueryFullProcessImageNameW.argtypes = (wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD))
    pids = (wintypes.DWORD * 65536)(); size = wintypes.DWORD()
    if not psapi.EnumProcesses(pids, ctypes.sizeof(pids), ctypes.byref(size)):
        raise ctypes.WinError(ctypes.get_last_error())
    expected = os.path.normcase(os.path.abspath(executable))
    for pid in pids[:size.value // ctypes.sizeof(wintypes.DWORD)]:
        handle = kernel.OpenProcess(0x1000, False, pid)
        if not handle:
            continue
        try:
            name = ctypes.create_unicode_buffer(32768); length = wintypes.DWORD(len(name))
            if kernel.QueryFullProcessImageNameW(handle, 0, name, ctypes.byref(length)):
                if os.path.normcase(name.value) == expected:
                    return True
        finally:
            kernel.CloseHandle(handle)
    return False


def sync_executable(base, target):
    digest = lambda path: hashlib.sha256(path.read_bytes()).digest()
    if target.is_symlink():
        raise RuntimeError('The project graphics executable must not be a symlink to a shared interpreter.')
    if target.is_file() and digest(target) == digest(base):
        return
    if executable_in_use(target):
        raise RuntimeError('Project graphics interpreter is running; stop its G1 runtime/workers before updating it.')
    target.parent.mkdir(parents=True, exist_ok=True)
    pending = target.with_suffix('.exe.pending')
    try:
        shutil.copyfile(base, pending)
        if digest(pending) != digest(base):
            raise RuntimeError('Base interpreter changed during graphics launcher preparation; retry after toolchain setup finishes.')
        pending.replace(target)
    finally:
        pending.unlink(missing_ok=True)


def set_preference(target, preference):
    import winreg
    try:
        with winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER,
                r'Software\Microsoft\DirectX\UserGpuPreferences', 0, winreg.KEY_SET_VALUE) as key:
            winreg.SetValueEx(key, str(target.absolute()), 0, winreg.REG_SZ,
                             'GpuPreference=2;' if preference == 'high-performance' else 'GpuPreference=1;')
    except OSError as error:
        raise RuntimeError(f'Could not set graphics preference for project executable {target}: {error}. '
                           'No shared Python preference was changed; retry with --graphics auto.') from error


def prepare(venv_python, preference, env):
    validate(preference)
    if preference == 'auto':
        return str(venv_python), dict(env)
    base = venv_base(venv_python, env)
    target = dedicated_python(venv_python)
    if target.resolve() == base:
        raise RuntimeError('Refusing to set graphics preference on the shared base interpreter.')
    sync_executable(base, target)
    set_preference(target, preference)
    child_env = dict(env)
    child_env['PATH'] = str(base.parent) + os.pathsep + child_env.get('PATH', '')
    return str(target), child_env


def prepare_native(executable, preference):
    """Apply the same preference to the exact project-owned Rust executable.

    Remember the previous per-executable value. Auto restores it only while the
    registry still contains our recorded value; user edits always take priority.
    """
    validate(preference)
    target = Path(executable).absolute()
    if sys.platform != 'win32':
        return str(target)
    attest = None
    if target != NATIVE_EXECUTABLE:
        from native_collision_build import EXE, current
        if not Path(executable).is_absolute() or target != EXE:
            raise RuntimeError('Native graphics preference requires the canonical project executable')
        attest = current
    if target.resolve() != target or any(
            getattr(path.lstat(), 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            for path in (target, *target.parents)):
        raise RuntimeError('Native graphics preference requires the canonical project executable')
    if attest is not None and not attest():
        raise RuntimeError('Native graphics preference requires a current attested contact executable')
    from manage import lock
    deadline = time.monotonic()+5
    with ExitStack() as stack:
        while True:
            try:
                stack.enter_context(lock('native-graphics-preference'))
                break
            except RuntimeError as error:
                if time.monotonic() >= deadline:
                    raise RuntimeError('Timed out waiting to prepare the native graphics preference') from error
                time.sleep(.05)
        return _prepare_native(target, preference)


def _prepare_native(target, preference):
    stamp = target.with_name('graphics.json')
    original_record = stamp.read_bytes() if stamp.is_file() else None
    try:
        record = json.loads(original_record) if original_record is not None else None
        if (not isinstance(record,dict) or record.get('schema') != 'dorobot.native-graphics.v1'
                or record.get('executable') != str(target) or not isinstance(record.get('applied'),dict)
                or record['applied'].get('value') not in ('GpuPreference=1;','GpuPreference=2;')
                or type(record['applied'].get('type')) is not int
                or not (record.get('original') is None or
                        (isinstance(record['original'],dict) and isinstance(record['original'].get('value'),str)
                         and type(record['original'].get('type')) is int
                         and record['original']['type']==record['applied']['type']))):
            record = None
    except (ValueError, TypeError):
        record = None
    if preference == 'auto' and record is None:
        return str(target)
    import winreg
    try:
        with winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER,
                r'Software\Microsoft\DirectX\UserGpuPreferences', 0,
                winreg.KEY_QUERY_VALUE | winreg.KEY_SET_VALUE) as key:
            try:
                value, kind = winreg.QueryValueEx(key, str(target))
                current = dict(value=value,type=kind)
            except FileNotFoundError:
                current = None
            owned = record is not None and record['applied'].get('type') == winreg.REG_SZ and current == record['applied']
            if preference == 'auto':
                if owned:
                    previous = record['original']
                    if previous is None:
                        winreg.DeleteValue(key, str(target))
                    else:
                        winreg.SetValueEx(key,str(target),0,previous['type'],previous['value'])
                stamp.unlink(missing_ok=True)
                return str(target)
            if current is not None and (current['type'] != winreg.REG_SZ or not isinstance(current['value'],str)):
                raise RuntimeError('The native executable has a graphics registry value of an unsupported type')
            applied = dict(value='GpuPreference=2;' if preference == 'high-performance' else 'GpuPreference=1;',type=winreg.REG_SZ)
            metadata = dict(schema='dorobot.native-graphics.v1',executable=str(target),
                            original=record['original'] if owned else current,applied=applied)
            # Persist ownership before changing the registry so a failed disk
            # write cannot leave an untracked preference behind.
            pending = stamp.with_suffix('.json.pending')
            pending.write_text(json.dumps(metadata,indent=2)+'\n',encoding='utf-8')
            pending.replace(stamp)
            try:
                winreg.SetValueEx(key,str(target),0,winreg.REG_SZ,applied['value'])
            except OSError:
                if original_record is None:
                    stamp.unlink(missing_ok=True)
                else:
                    stamp.write_bytes(original_record)
                raise
    except OSError as error:
        raise RuntimeError(f'Could not prepare graphics preference for native executable {target}: {error}') from error
    return str(target)

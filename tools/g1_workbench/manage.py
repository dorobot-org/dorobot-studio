"""Canonical lifecycle entry on macOS, Windows and Linux; invoked through mise."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

from identity import ROOT, SCHEMA, source_revision, physics_backend_preference
from processes import background_options, terminate_owned, owns_reported_process
import windows_graphics
from native_ppo_profiles import PPO_RUNNERS,STAND23

PORT = 4781
STARTUP_TIMEOUT_SECONDS = 180
URL = f'http://127.0.0.1:{PORT}/api/'
DATA = ROOT / 'workbench-data'
WORK = ROOT / 'tmp/g1-workbench' / sys.platform


def validate_ui_backend(backend, platform=None):
    supported = {'win32': ('auto', 'd3d11'), 'darwin': ('auto', 'metal'),
                 'linux': ('auto', 'gl', 'vulkan')}
    platform = platform or sys.platform
    if backend not in supported.get(platform, ('auto',)):
        raise ValueError(f'UI backend {backend!r} is not supported on {platform}; choose '
                         + ', '.join(supported.get(platform, ('auto',))))
    return backend


def environment_path():
    name = '.venv-g1' if os.name == 'nt' else f'.venv-g1-{sys.platform}'
    return ROOT / name


def python_path():
    return environment_path() / ('Scripts/python.exe' if os.name == 'nt' else 'bin/python')


def environment(graphics=None):
    env = os.environ.copy()
    temporary = WORK / 'temp'
    temporary.mkdir(parents=True, exist_ok=True)
    env.update(TMP=str(temporary), TEMP=str(temporary), TMPDIR=str(temporary),
               PIP_CACHE_DIR=str(ROOT / '.cache/pip'), UV_CACHE_DIR=str(ROOT / '.cache/uv'),
               HF_HOME=str(ROOT / '.cache/huggingface'), PYTHONUNBUFFERED='1',
               CARGO_TARGET_DIR=str(ROOT / 'target' if os.name == 'nt' else ROOT / 'target' / sys.platform))
    # Keep fatal Python/Windows exception tracebacks in managed stderr logs.
    env['PYTHONFAULTHANDLER'] = '1'
    # Do not inherit another project's Python environment.
    env.pop('PYTHONHOME', None)
    env.pop('PYTHONPATH', None)
    env['G1_GRAPHICS'] = graphics or os.environ.get('G1_GRAPHICS', 'auto')
    return env


def api(operation, payload=None):
    request = Request(URL + operation,
                      data=None if payload is None else json.dumps(payload).encode(),
                      headers={'Content-Type': 'application/json'})
    with urlopen(request, timeout=3) as response:
        return json.load(response)


def state(*, starting_owned=False):
    try:
        try:value=api('health')
        except HTTPError as error:
            # An older project-owned runtime can still be identified and stopped.
            if error.code!=404:raise
            value=api('state')
    except (URLError, TimeoutError, OSError, ValueError) as error:
        with socket.socket() as probe:
            probe.settimeout(.5)
            occupied = probe.connect_ex(('127.0.0.1', PORT)) == 0
        if occupied:
            # Only the just-spawned child may temporarily hold the GIL while
            # its native backend compiles first-step kernels. The pre-spawn
            # port/ownership check remains strict, as do all status/stop calls.
            if starting_owned:return None
            raise RuntimeError(f'Port {PORT} is occupied but has no valid G1 response: {error}')
        return None
    if not isinstance(value, dict):
        raise RuntimeError(f'Port {PORT} returned an incompatible response')
    return value


def check_owner(value, current=False, graphics=None):
    graphics = graphics or os.environ.get('G1_GRAPHICS', 'auto')
    owned = {str(python_path().absolute())}
    if os.name == 'nt':
        owned.add(str(windows_graphics.dedicated_python(python_path()).absolute()))
        owned.add(str(windows_graphics.legacy_dedicated_python(python_path()).absolute()))
    if (value.get('schema') != SCHEMA
            or value.get('project_root') != str(ROOT)
            or value.get('platform') != sys.platform
            or value.get('data_root') != str(DATA.resolve())
            or value.get('executable') not in owned):
        raise RuntimeError(f'Port {PORT} belongs to a different runtime/project/configuration; '
                           'refusing to reuse or stop it. Inspect its own startup entry.')
    expected = python_path() if graphics == 'auto' else windows_graphics.dedicated_python(python_path())
    if current and (value.get('graphics', 'auto') != graphics or value.get('executable') != str(expected.absolute())):
        raise RuntimeError('The running G1 runtime uses a different --graphics configuration/interpreter. '
                           'Finish work, run g1:stop, then start with the intended --graphics option.')
    if current and value.get('source_revision') != source_revision():
        raise RuntimeError('The running G1 runtime uses older code. Finish any recording/job, '
                           'then run mise run g1:stop followed by '
                           'mise exec -- python tools/g1_workbench/manage.py start.')
    if current and (value.get('render_context') != 'nexus-headless' or value.get('physics_backend') != physics_backend_preference()):
        raise RuntimeError('The running runtime uses a different Nexus backend configuration; '
                           'finish work and stop/start with the intended environment.')


@contextmanager
def lock(name):
    WORK.mkdir(parents=True, exist_ok=True)
    with (WORK / f'{name}.lock').open('a+b') as handle:
        try:
            # Reading a locked byte itself raises PermissionError on Windows.
            if os.fstat(handle.fileno()).st_size == 0:
                handle.write(b'0'); handle.flush()
            handle.seek(0)
            if os.name == 'nt':
                import msvcrt
                msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl
                fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as error:
            raise RuntimeError(f'G1 {name} is already running; reuse the existing instance.') from error
        try:
            yield
        finally:
            if os.name == 'nt':
                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)


def spawn(command, name, env=None):
    logs = WORK / name
    logs.mkdir(parents=True, exist_ok=True)
    with (logs/'stdout.log').open('wb') as stdout, (logs/'stderr.log').open('wb') as stderr:
        # A hidden window alone does not detach a process from its launcher's
        # Windows Job Object. Terminal/automation cleanup could otherwise kill
        # the runtime after start() already reported success. Only these two
        # persistent lifecycle processes detach; training children stay owned
        # by the runtime. See Microsoft's Job Objects / process creation flags.
        kwargs = background_options()
        try:
            process = subprocess.Popen(command, cwd=ROOT, env=environment() if env is None else env, stdin=subprocess.DEVNULL,
                                       stdout=stdout, stderr=stderr, **kwargs)
        except OSError as error:
            if os.name == 'nt' and getattr(error, 'winerror', None) == 5:
                raise RuntimeError('Windows refused independent background startup. Use the documented '
                                   'mise exec entry from a desktop terminal; the current launcher may forbid '
                                   'leaving its process job. No temporary background fallback was started.') from error
            raise
    return process, logs


def require_python():
    python = python_path()
    if not python.is_file():
        raise RuntimeError('Missing project environment. Run mise run g1:setup first.')
    return str(python)


def start(graphics=None):
    graphics = windows_graphics.validate(graphics or os.environ.get('G1_GRAPHICS', 'auto'))
    with lock('startup'):
        value = state()
        if value:
            check_owner(value, current=True, graphics=graphics)
            if value.get('service_phase')!='accepting':
                raise RuntimeError(f'Runtime is not accepting workspace requests: {value.get("service_phase") or value.get("phase")}')
            print(f'Reusing {URL} (PID {value["pid"]})'); return
        from presentation_native import ensure_built
        ensure_built(require_python(),environment(graphics))
        from native_simulation import ensure_built as ensure_simulation
        ensure_simulation(require_python(),environment(graphics))
        python, env = windows_graphics.prepare(require_python(), graphics, environment(graphics))
        process, logs = spawn([python, '-u', str(Path(__file__).with_name('runtime.py')),
                               '--data', str(DATA)], 'runtime', env)
        # A cold native Metal/WebGPU driver may compile its first kernels
        # for tens of seconds. Keep readiness bounded without treating that
        # first-use compilation as a failed cross-platform launch.
        deadline = time.monotonic() + STARTUP_TIMEOUT_SECONDS
        phase = None
        try:
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError(f'Runtime exited with {process.returncode}; see {logs}')
                value = state(starting_owned=True)
                if value:
                    check_owner(value, current=True, graphics=graphics)
                    if value.get('pid') != process.pid:
                        base=windows_graphics.venv_base(require_python(),env) if os.name=='nt' and graphics=='auto' else None
                        if not owns_reported_process(process,value.get('pid'),redirect_executable=base):
                            raise RuntimeError('Runtime port was replaced during startup; refusing to reuse it')
                    if value.get('service_phase') != phase:
                        phase=value.get('service_phase')
                        print(f'G1 startup: {phase}; logs: {logs}',flush=True)
                    if value.get('service_phase')=='accepting':
                        print(f'G1 runtime accepting workspace requests: {URL} | PID {value["pid"]} | logs: {logs}')
                        print(f'Graphics preference: {graphics}')
                        if graphics != 'auto': print('Windows applies this preference to the project Python and Rust executables; inspect actual adapter diagnostics in g1:status.')
                        return
                    if value.get('phase') == 'failed':
                        raise RuntimeError(str(value.get('error')))
                time.sleep(.2)
            raise RuntimeError(f'Runtime readiness timed out; see {logs}')
        except BaseException:
            terminate_owned(process)
            raise


def stop():
    with lock('startup'):
        value = state()
        if value is None:
            print('G1 runtime is stopped.'); return
        check_owner(value)
        print(api('shutdown', {}))
        deadline = time.monotonic() + 40
        last_error = None
        while time.monotonic() < deadline:
            try:
                current = state()
            except RuntimeError as error:
                # An acknowledged shutdown closes HTTP while renderer/worker
                # cleanup may still own the listening socket. Keep waiting for
                # a free port; never treat a broken response as proof of exit.
                last_error = str(error)
                time.sleep(.2)
                continue
            if current is None:
                print('G1 runtime and its owned workers stopped.'); return
            check_owner(current)
            if current.get('pid') != value.get('pid'):
                raise RuntimeError('A replacement runtime owns the port; it was not stopped.')
            time.sleep(.2)
        raise RuntimeError('Runtime shutdown timed out; inspect its logs. No unrelated process was killed.'
                           + (f' Last response: {last_error}' if last_error else ''))


def setup(training=False, wheel='auto', orchestration=False, offline_training=False):
    training = training or offline_training
    python = python_path()
    if not python.exists():
        subprocess.run([sys.executable, '-m', 'venv', str(environment_path())], check=True, env=environment())
    command = [str(python), '-m', 'pip', 'install']
    subprocess.run(command + ['-r', str(Path(__file__).with_name('requirements-runtime.txt'))],
                   check=True, env=environment())
    if training:
        if sys.platform == 'darwin' and wheel == 'cuda':
            raise ValueError('CUDA wheels are not a macOS profile; use auto or cpu.')
        # Do not change an existing Torch install implicitly. A fresh portable setup
        # defaults to PyPI on Mac and CPU elsewhere; CUDA is an explicit opt-in.
        check = subprocess.run([str(python), '-c', 'import torch, torchvision'],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if wheel != 'auto' or check.returncode:
            index = [] if sys.platform == 'darwin' else ['--index-url', 'https://download.pytorch.org/whl/' + ('cu128' if wheel == 'cuda' else 'cpu')]
            subprocess.run(command + ['torch==2.9.1', 'torchvision==0.24.1'] + index,
                           check=True, env=environment())
        subprocess.run(command + ['-r', str(Path(__file__).with_name('requirements.txt'))],
                       check=True, env=environment())
    if orchestration:
        subprocess.run(command + ['-r', str(Path(__file__).with_name('requirements-orchestration.txt'))],check=True,env=environment())
    subprocess.run([str(python), '-m', 'pip', 'check'], check=True, env=environment())
    if offline_training:
        print(f'Offline SmolVLA training environment ready: {python}. Validate the extracted bundle before training.')
        return
    from presentation_native import ensure_built
    ensure_built(str(python),environment())
    from native_simulation import ensure_built as ensure_simulation
    ensure_simulation(str(python),environment())
    print(f'Environment ready: {python}. Prepare model assets as described in README.md.')


def require_interactive_console_session():
    """Reject Session 0; a nonzero session alone does not prove GUI readiness."""
    if sys.platform != 'win32':
        return
    import ctypes
    from ctypes import wintypes
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    kernel.ProcessIdToSessionId.argtypes = [wintypes.DWORD, ctypes.POINTER(wintypes.DWORD)]
    kernel.ProcessIdToSessionId.restype = wintypes.BOOL
    session = wintypes.DWORD()
    if not kernel.ProcessIdToSessionId(os.getpid(), ctypes.byref(session)):
        raise ctypes.WinError(ctypes.get_last_error())
    if session.value == 0:
        raise RuntimeError('The native console cannot display in Windows Session 0. '
                           'Run tools/windows/Start-G1Console.ps1 from a terminal on '
                           'your signed-in Windows desktop. No console or runtime was started.')


def console(ui_backend='auto'):
    require_interactive_console_session()
    # Keep the advisory lock in a supervisor until the one native window exits.
    with lock('console'):
        start()
        env = environment()
        env['MAKEPAD_HAL_BACKEND'] = validate_ui_backend(ui_backend)
        if sys.platform in ('win32','darwin'):
            env['NEXUS_DISPLAY_PYTHON']=require_python()
            env['NEXUS_DISPLAY_WORKER']=str(ROOT/'tools/g1_workbench/display_worker.py')
        print(f'UI backend preference: {ui_backend}; actual adapter diagnostics: console stderr.log', flush=True)
        return subprocess.call([shutil.which('mise'), 'exec', '--', 'cargo', 'run',
                                '--release', '--locked', '-p', 'nexus-g1-workbench'],
                               cwd=ROOT, env=env)


def assets():
    python = require_python()
    scripts = Path(__file__).parent
    subprocess.run([python, str(scripts/'assets.py')], check=True, env=environment())
    meshes = ROOT/'data/g1_workbench/meshes'
    if not all((meshes/f'dex1_d405_mount_{i}.stl').is_file() for i in range(2)):
        cad = ROOT / ('.venv-assets' if os.name == 'nt' else f'.venv-assets-{sys.platform}')
        cad_python = cad / ('Scripts/python.exe' if os.name == 'nt' else 'bin/python')
        if not cad_python.exists():
            subprocess.run([sys.executable, '-m', 'venv', str(cad)], check=True, env=environment())
        subprocess.run([str(cad_python), '-m', 'pip', 'install', 'cadquery-ocp==7.8.1.1.post1'],
                       check=True, env=environment())
        subprocess.run([str(cad_python), str(scripts/'bracket.py')], check=True, env=environment())
    subprocess.run([python, str(scripts/'assembly.py')], check=True, env=environment())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['setup', 'zealot-setup', 'zealot-probe', 'assets', 'start', 'stop', 'status', 'console', 'doctor', 'train-bundle', 'dora-probe', '_console'])
    parser.add_argument('bundle', nargs='?', type=Path)
    parser.add_argument('--training', action='store_true')
    parser.add_argument('--sources-only', action='store_true', help='Prepare pinned Zealot sources without compiling or running them')
    parser.add_argument('--profile', choices=('zealot-g1-reference25',*PPO_RUNNERS), default='zealot-g1-reference25',
                        help='Explicit native robot profile for zealot-setup or zealot-probe')
    parser.add_argument('--seed', type=int, help='Native seed (uint32): default 42 for evaluation, 231129 for fresh/warm training; inherited for optimizer restore')
    parser.add_argument('--initialization',choices=('fresh','warm_start','optimizer_resume_new_episodes'),default='fresh')
    parser.add_argument('--iterations',type=int,default=500,help='Additional walk23 PPO updates, 1..500')
    parser.add_argument('--schedule-horizon',type=int,help='Absolute walk23 schedule horizon, max. 500; inherited on optimizer restore')
    parser.add_argument('--source-archive',type=Path,help='Committed walk23 v3 state archive for optimizer continuation')
    parser.add_argument('--warm-start-lr',type=float,help='Walk23 weight-initialization LR only: 1e-5..1e-2 (default 1e-4)')
    parser.add_argument('--interactive', action='store_true', help='Probe the live Zealot state/control worker')
    parser.add_argument('--substep-refresh', type=int, choices=(0, 1), default=0,
                        help='Interactive Zealot diagnostic only; locked baseline is 0')
    parser.add_argument('--command', type=float, nargs=3, help='Finite Zealot reference velocity command')
    parser.add_argument('--seconds', type=float, default=2., help='Finite Zealot reference duration')
    parser.add_argument('--offline-training', action='store_true',
                        help='Setup Python dependencies for offline SmolVLA data training')
    parser.add_argument('--orchestration', action='store_true')
    parser.add_argument('--run', action='store_true')
    parser.add_argument('--read-only', action='store_true')
    parser.add_argument('--wheel', choices=['auto', 'cpu', 'cuda'], default='auto')
    parser.add_argument('--device', choices=['auto', 'mps', 'cuda', 'cpu'], default='auto')
    parser.add_argument('--graphics', choices=windows_graphics.CHOICES, default=os.environ.get('G1_GRAPHICS', 'auto'))
    parser.add_argument('--ui-backend', choices=('auto', 'gl', 'vulkan', 'metal', 'd3d11'),
                        default=os.environ.get('MAKEPAD_HAL_BACKEND', 'auto'),
                        help='Native console backend; separate from simulation GPU and training device')
    parser.add_argument('--checkpoint', type=Path)
    parser.add_argument('--steps', type=int)
    parser.add_argument('--batch-size', type=int)
    parser.add_argument('--microbatch-size', type=int)
    parser.add_argument('--resume-mode', choices=('auto','weights','full'))
    parser.add_argument('--output', type=Path)
    parser.add_argument('--validate-only', action='store_true')
    parser.add_argument('--qualify-hand-e-adapter', action='store_true')
    args = parser.parse_args()
    if args.command is None:args.command=[0.,0.,0.] if args.profile==STAND23 else [.3,0.,0.]
    windows_graphics.validate(args.graphics)
    os.environ['G1_GRAPHICS'] = args.graphics
    if not shutil.which('mise'):
        raise RuntimeError('mise is required; use the documented mise tasks.')
    os.chdir(ROOT)
    if args.profile!='zealot-g1-reference25' and args.action not in ('zealot-setup','zealot-probe'):
        raise ValueError('--profile selects only zealot-setup or zealot-probe; service start is workspace-driven')
    if args.action == 'setup': setup(args.training, args.wheel,args.orchestration,args.offline_training)
    elif args.action == 'zealot-setup':
        if args.profile in PPO_RUNNERS:
            from native_ppo_profiles import binding
            setup_zealot=binding(args.profile).core('training' if args.training else 'stack').setup
        else:
            from zealot_stack import setup as setup_zealot
        setup_zealot(sources_only=args.sources_only)
    elif args.action == 'zealot-probe':
        if args.profile in PPO_RUNNERS:
            if args.substep_refresh or args.interactive:
                raise ValueError('Walk23 probe uses the fixed finite native evaluation; train through the existing job queue')
            from native_profiles import validate_command
            validate_command(args.command,args.profile)
            if args.training:
                if args.resume_mode is not None or any(value is not None for value in (args.steps,args.batch_size,args.microbatch_size)):
                    raise ValueError('Walk23 uses --initialization and --iterations; legacy --resume-mode/--steps/batch options are not supported')
                if args.device!='auto':raise ValueError('Native walk23 training requires --device auto (WebGPU)')
                if not args.output:raise ValueError('Finite walk23 training requires a new --output directory')
                command=[require_python(),str(Path(__file__).with_name('zealot_walk23_cli.py')),'--training',
                    '--profile',args.profile,'--output',str(args.output.resolve()),'--initialization',args.initialization,'--iterations',str(args.iterations)]
                for flag,value in (('--seed',args.seed),('--schedule-horizon',args.schedule_horizon),
                                   ('--checkpoint',args.checkpoint),('--source-archive',args.source_archive),('--warm-start-lr',args.warm_start_lr)):
                    if value is not None:command.extend([flag,str(value)])
                if args.validate_only:command.append('--validate-only')
                return subprocess.call(command,cwd=ROOT,env=environment())
            if not args.checkpoint or not args.output:
                raise ValueError('Walk23 probe requires --checkpoint and a new --output directory')
            if args.seconds!=10.:
                raise ValueError('Walk23 evaluation fixes --seconds 10')
            from native_profiles import validate_command
            validate_command(args.command,args.profile)
            command=[require_python(),str(Path(__file__).with_name('zealot_walk23_cli.py')),
                '--profile',args.profile,'--checkpoint',str(args.checkpoint.resolve()),'--output',str(args.output.resolve()),'--seed',str(42 if args.seed is None else args.seed)]
            return subprocess.call(command,cwd=ROOT,env=environment())
        if not args.checkpoint and not args.training:
            raise ValueError('The Zealot reference requires an explicit original --checkpoint')
        command = [require_python(), str(Path(__file__).with_name('zealot_probe.py'))]
        if args.training:
            command.append('--training')
        else:
            command.extend(['--checkpoint', str(args.checkpoint.resolve()), '--seconds', str(args.seconds),
                            '--command', *map(str, args.command)])
            if args.interactive:
                command.extend(['--interactive', '--substep-refresh', str(args.substep_refresh)])
            elif args.substep_refresh:
                raise ValueError('Substep refresh diagnostics require --interactive')
        if args.output:
            command.extend(['--output', str(args.output.resolve())])
        return subprocess.call(command, cwd=ROOT, env=environment())
    elif args.action == 'assets': assets()
    elif args.action == 'start': start()
    elif args.action == 'stop': stop()
    elif args.action == 'status':
        value = state()
        if value: check_owner(value)
        print(json.dumps(value or {'phase': 'stopped'}, indent=2, ensure_ascii=False))
    elif args.action == '_console': return console(args.ui_backend)
    elif args.action == 'console':
        require_interactive_console_session()
        validate_ui_backend(args.ui_backend)
        with lock('console'): pass
        process, logs = spawn([sys.executable, str(Path(__file__).resolve()), '_console',
                               '--ui-backend', args.ui_backend], 'console')
        time.sleep(.3)
        if process.poll() not in (None, 0):
            raise RuntimeError(f'Console startup failed; inspect {logs}')
        print(f'G1 console supervisor started (build may take time); native window readiness '
              f'has not been confirmed. Logs: {logs}. Close the native window to stop it.')
    elif args.action == 'doctor':
        from native_simulation import ensure_built as ensure_simulation
        ensure_simulation(require_python(), environment(args.graphics))
        python, env = windows_graphics.prepare(require_python(), args.graphics, environment(args.graphics))
        return subprocess.call([python, str(Path(__file__).with_name('doctor.py')),
                                '--device', args.device] + (['--checkpoint', str(args.checkpoint.resolve())] if args.checkpoint else []), cwd=ROOT, env=env)
    elif args.action == 'dora-probe':
        command=[require_python(),str(Path(__file__).with_name('dora_probe.py'))]
        if args.run:command.append('--run')
        if args.read_only:command.append('--read-only')
        if args.output:command.extend(['--output',str(args.output.resolve())])
        if args.run:command=[shutil.which('mise'),'exec','github:dora-rs/dora[matching=dora-cli-]@1.0.1','--',*command]
        return subprocess.call(command,cwd=ROOT,env=environment())
    elif args.action == 'train-bundle':
        command=[require_python(),str(Path(__file__).with_name('train_bundle.py')),
                 str((args.bundle or ROOT).resolve()),'--device',args.device]
        for name in ('steps','batch_size','microbatch_size','resume_mode','checkpoint','output'):
            value=getattr(args,name)
            if value is not None:
                command.extend(['--'+name.replace('_','-'),str(value.resolve() if isinstance(value,Path) else value)])
        if args.validate_only:command.append('--validate-only')
        if args.qualify_hand_e_adapter:command.append('--qualify-hand-e-adapter')
        return subprocess.call(command,cwd=ROOT,env=environment())
    return 0


if __name__ == '__main__':
    try: sys.exit(main())
    except (RuntimeError, ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f'G1: {error}', file=sys.stderr); sys.exit(1)

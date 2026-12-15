"""Build and own the pinned Rust simulation executable over private JSONL pipes."""
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import queue
import shutil
import subprocess
import sys
import threading
import time
import uuid

ROOT = Path(__file__).resolve().parents[2]
CRATE = ROOT/'crates/nexus-sim-runtime'
TARGET = ROOT/'target/rust-sim'
OUTPUT = ROOT/'.cache/native-simulation'/sys.platform
EXECUTABLE = OUTPUT/('nexus-sim-runtime.exe' if os.name == 'nt' else 'nexus-sim-runtime')
STAMP = OUTPUT/'build.json'
PROTOCOL = 'dorobot.nexus-sim.v1'
MAX_MESSAGE = 16*1024*1024
MAX_RESPONSE = 64*1024*1024
SOLVER_OBSERVATION_SCHEMA = 'dorobot.nexus-solver-observation.v3'
OBSERVATION_TERMINAL_EVIDENCE = 'executed-and-observed-counts-retain-complete-rows'
OBSERVATION_BANK_IDENTITY = 'nine-stable-wgpu-handles-and-proven-first-step-color-uniform-allocation'


class NativeValidationError(ValueError):
    """A rejected request leaves the native session available for correction."""


class NativeObservationStopped(RuntimeError):
    """The owner has stopped. result retains every verified sample before the failure."""
    def __init__(self, result):
        super().__init__(f"Observed control stopped at {result['stopped']}")
        self.result = result


def _check_observation_result(result, *, terminal=False):
    rows = result.get('substeps')
    expected, executed, observed = (result.get(key) for key in
                                    ('requested_substeps', 'executed_substeps', 'observed_substeps'))
    start, last = result.get('start_tick'), result.get('last_completed_physics_tick')
    if (result.get('schema') != SOLVER_OBSERVATION_SCHEMA
            or any(type(x) is not int for x in (expected, executed, observed, start, last))
            or not 1 <= expected <= 8 or not 0 <= observed <= executed <= expected
            or start < 0 or last != start + executed or not isinstance(rows, list)
            or len(rows) != observed or not isinstance(result.get('buffer_descriptors'), list)
            or any(not isinstance(row, dict) or type(row.get('tick')) is not int
                   or row['tick'] != start + i for i, row in enumerate(rows, 1))):
        raise RuntimeError('Invalid native observed interval')
    stop = result.get('stopped')
    if terminal:
        if (result.get('complete') is not False or result.get('owner_invalidated') is not True
                or 'snapshot' not in result or result['snapshot'] is not None or not isinstance(stop, dict)
                or not isinstance(stop.get('phase'), str) or not isinstance(stop.get('reason'), str)
                or type(stop.get('tick')) is not int
                or stop['tick'] != last + int(stop.get('failed_step_completion_unconfirmed') is True)):
            raise RuntimeError('Invalid terminal observation evidence')
        return
    if (result.get('complete') is not True or result.get('owner_invalidated') is not False
            or observed != expected or stop is not None or not isinstance(result.get('snapshot'), dict)):
        raise RuntimeError('Incomplete native observed interval')


def fingerprint():
    digest = hashlib.sha256(f'{sys.platform}:{platform.machine()}'.encode())
    vendor=[]
    vendor_root=ROOT/'vendor/kiss3d'
    if vendor_root.is_symlink() or vendor_root.is_junction():raise ValueError('Linked native vendor root')
    for current,directories,files in os.walk(vendor_root,followlinks=False):
        folder=Path(current)
        for name in directories:
            candidate=folder/name
            if candidate.is_symlink() or candidate.is_junction():raise ValueError('Linked native vendor directory')
        for name in files:
            candidate=folder/name
            if candidate.is_symlink():raise ValueError('Linked native vendor file')
            vendor.append(candidate)
    for path in [ROOT/'mise.toml', Path(__file__).with_name('rust_toolchain.py'),
                 CRATE/'Cargo.toml', CRATE/'Cargo.lock', CRATE/'build.rs',
                 *sorted((CRATE/'src').rglob('*')),
                 *sorted(vendor),
                 ROOT/'crates/nexus-editor-grid/Cargo.toml',
                 *sorted((ROOT/'crates/nexus-editor-grid/src').rglob('*'))]:
        if path.is_file():
            digest.update(path.relative_to(ROOT).as_posix().encode())
            digest.update(path.read_bytes())
        elif path.name in ('Cargo.toml', 'Cargo.lock'):
            raise FileNotFoundError(path)
    return digest.hexdigest()


def _contact_builder(variant):
    if variant is None:
        return None
    import native_collision_build
    if variant != native_collision_build.VARIANT:
        raise ValueError(f'Unknown native simulation variant: {variant!r}')
    return native_collision_build


def current(*, variant=None):
    contact = _contact_builder(variant)
    if contact is not None:
        return contact.current()
    try:
        record = json.loads(STAMP.read_text(encoding='utf-8'))
        return (record.get('profile') == 'release' and record['source_sha256'] == fingerprint()
                and record['artifact_sha256'] == hashlib.sha256(EXECUTABLE.read_bytes()).hexdigest())
    except (OSError, ValueError, KeyError):
        return False


def ensure_built(python=None, environment=None, *, variant=None):
    contact = _contact_builder(variant)
    if contact is not None:
        return contact.build_locked(environment)
    from manage import lock
    with lock('native-simulation-build'):
        if current():
            return
        source = fingerprint()
        mise = shutil.which('mise')
        if not mise:
            raise RuntimeError('mise is required to build the native simulation runtime')
        work = ROOT/'tmp/rust-runtime'
        work.mkdir(parents=True, exist_ok=True)
        from rust_toolchain import ensure_rust_toolchain, rust_build_env
        ensure_rust_toolchain(ROOT, CRATE)
        env = rust_build_env(ROOT, environment)
        print('Building the pinned Rust simulation runtime (first setup may take a few minutes).', flush=True)
        subprocess.run([mise, 'exec', '--', 'cargo', 'build', '--release', '--locked',
                        '--manifest-path', str(CRATE/'Cargo.toml'), '--target-dir', str(TARGET)]
                       + (['--features', 'metal'] if sys.platform == 'darwin' else []),
                       cwd=ROOT, env=env, check=True)
        if fingerprint() != source:
            raise RuntimeError('Native simulation source changed during compilation; rerun the canonical startup entry')
        OUTPUT.mkdir(parents=True, exist_ok=True)
        pending = EXECUTABLE.with_suffix('.pending')
        shutil.copy2(TARGET/'release'/EXECUTABLE.name, pending)
        pending.replace(EXECUTABLE)
        record = dict(profile='release', source_sha256=source,
                      artifact_sha256=hashlib.sha256(EXECUTABLE.read_bytes()).hexdigest())
        pending = STAMP.with_suffix('.pending')
        pending.write_text(json.dumps(record, indent=2)+'\n', encoding='utf-8')
        pending.replace(STAMP)


def _finite(value):
    if isinstance(value, float) and not math.isfinite(value):
        raise ValueError('JSON messages must contain finite numbers')
    if isinstance(value, dict):
        for item in value.values():
            _finite(item)
    elif isinstance(value, list):
        for item in value:
            _finite(item)


class NativeSimulation:
    """One thread-owned child; a bounded I/O transaction includes pipe writes."""
    def __init__(self, *, variant=None, _command=None, _environment=None, _cwd=None):
        contact = _contact_builder(variant)
        if contact is not None and _command is not None:
            raise ValueError('A selected contact variant must use its attested executable')
        executable = contact.EXE if contact is not None else EXECUTABLE
        self._physics_build = contact.required_physics_build() if contact is not None else None
        self._physics_build_verified = False
        self._observation_verified = False
        if _command is None and not current(variant=variant):
            if contact is not None:
                raise RuntimeError(f'Contact simulation is missing or stale; build native_simulation.py --variant {variant}')
            raise RuntimeError('Native simulation is missing or stale; use mise run g1:setup or the canonical G1 startup entry')
        if _command is None:
            from windows_graphics import prepare_native
            prepare_native(executable, os.environ.get('G1_GRAPHICS','auto'))
        self._owner = threading.current_thread()
        self._closed = False
        self._close_requested = False
        self._close_acknowledged = False
        self._forced_termination = False
        self._trace_root = None
        trace_root = os.environ.get('DOROBOT_ROBOTICS_NATIVE_TRACE_ROOT')
        if trace_root:
            directory = Path(trace_root).resolve()
            if not directory.is_relative_to(ROOT.resolve()):raise ValueError('Native diagnostic traces must stay inside the project')
            directory.mkdir(parents=True,exist_ok=True);self._trace_root=directory
        self._process_started = time.time()
        self._id = 0
        self._awaiting_first_solver_step = True
        self._requests, self._responses = queue.Queue(1), queue.Queue(1)
        work = ROOT/'tmp/rust-runtime'
        work.mkdir(parents=True, exist_ok=True)
        self.log_path = work/f'simulation-{uuid.uuid4().hex}.stderr.log'
        self._log = self.log_path.open('wb')
        try:
            self.process = subprocess.Popen(_command or [str(executable), '--stdio'], cwd=_cwd or ROOT, env=_environment,
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self._log,
                creationflags=subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0)
        except BaseException:
            self._log.close()
            raise
        self._io = threading.Thread(target=self._exchange,
            args=(self.process, self._requests, self._responses), name='nexus-sim-pipes', daemon=True)
        self._io.start()
        self._record_process('started')

    def _record_process(self,phase):
        directory=getattr(self,'_trace_root',None)
        if directory is None:return
        process=getattr(self,'process',None)
        if process is None:return
        value=dict(phase=phase,pid=process.pid,parent_pid=os.getpid(),owner_thread=self._owner.name,
            started=self._process_started,recorded=time.time(),exit_code=process.poll(),
            close_requested=self._close_requested,close_acknowledged=self._close_acknowledged,
            forced_termination=self._forced_termination,stderr=str(self.log_path))
        try:
            path=directory/(str(process.pid)+'-'+phase+'.json')
            path.write_text(json.dumps(value,indent=2),encoding='utf-8')
        except OSError as error:print('Native diagnostic receipt: '+str(error),file=sys.stderr,flush=True)

    @staticmethod
    def _exchange(process, requests, responses):
        try:
            while True:
                payload = requests.get()
                if payload is None:
                    return
                process.stdin.write(payload)
                process.stdin.flush()
                response = process.stdout.readline(MAX_RESPONSE+1)
                if not response:
                    raise RuntimeError('Native simulation closed its response pipe')
                if len(response) > MAX_RESPONSE or not response.endswith(b'\n'):
                    raise RuntimeError('Native simulation response exceeds the message limit')
                decoded=json.loads(response)
                binary=None
                if 'binary' in decoded:
                    descriptor=decoded['binary'];length=descriptor.get('length') if isinstance(descriptor,dict) else None
                    if (decoded.get('ok') is not True or not isinstance(descriptor,dict) or descriptor.get('schema')!='dorobot.sensor-bytes.v1'
                            or type(length) is not int or not 0<length<=MAX_RESPONSE):
                        raise RuntimeError('Invalid native binary frame descriptor')
                    binary=process.stdout.read(length)
                    if len(binary)!=length:raise RuntimeError('Truncated native binary frame')
                responses.put((decoded,binary))
        except BaseException as error:
            responses.put(error)

    def _check_owner(self):
        if threading.current_thread() is not self._owner:
            raise RuntimeError('Native simulation must remain on its owning thread')
        if self._closed:
            raise RuntimeError('Native simulation is closed')

    def request(self, op, args=None, *, timeout=None):
        self._check_owner()
        if op in ('solver_observation_info', 'slew_observed'):
            spec = args if op == 'solver_observation_info' else (args or {}).get('observation')
            if self._physics_build is None or not isinstance(spec, dict) or spec.get('schema') != SOLVER_OBSERVATION_SCHEMA:
                raise NativeValidationError('Solver observations require a selected contact build and its explicit observer schema')
            if not self._observation_verified:
                capability = self.request('solver_observation_capability', timeout=timeout)
                if (capability.get('physics_build') != self._physics_build or capability.get('schema') != SOLVER_OBSERVATION_SCHEMA
                        or capability.get('backend') != 'webgpu' or capability.get('max_steps') != 8
                        or capability.get('terminal_evidence') != OBSERVATION_TERMINAL_EVIDENCE
                        or capability.get('bank_identity') != OBSERVATION_BANK_IDENTITY):
                    self._abort()
                    raise RuntimeError('Native solver observer capabilities differ from the requested protocol')
                self._observation_verified = True
        if op == 'init':
            expected = (args or {}).get('physics_build')
            if expected != self._physics_build:
                raise NativeValidationError('Init physics_build must match the explicitly selected native executable')
            if expected is not None and not self._physics_build_verified:
                # A historical executable cannot qualify by ignoring a new init field.
                actual = self.request('physics_build', timeout=timeout)
                if actual.get('physics_build') != expected:
                    self._abort()
                    raise RuntimeError('Selected native executable reports a different numerical build')
                self._physics_build_verified = True
        first_solver_step = self._awaiting_first_solver_step and op in ('step', 'slew', 'slew_observed')
        if timeout is None:
            # Metal compiles solver kernels on first dispatch, after init has
            # returned. The canonical startup supervisor also bounds readiness.
            timeout = 180 if first_solver_step and sys.platform == 'darwin' else 60
        self._id += 1
        payload = (json.dumps(dict(protocol=PROTOCOL, id=self._id, op=op, args=args or {}),
                              allow_nan=False, separators=(',', ':'))+'\n').encode('utf-8')
        if len(payload) > MAX_MESSAGE:
            raise ValueError('Native simulation request exceeds the message limit')
        self._requests.put_nowait(payload)
        try:
            raw = self._responses.get(timeout=timeout)
            if isinstance(raw, BaseException):
                raise raw
            result,binary=raw
            _finite(result)
            if (not isinstance(result, dict) or result.get('protocol') != PROTOCOL
                    or type(result.get('id')) is not int or result['id'] != self._id
                    or type(result.get('ok')) is not bool):
                raise RuntimeError('Native simulation returned an invalid or uncorrelated response')
            if not result['ok']:
                error = result.get('error')
                if not isinstance(error, dict) or not isinstance(error.get('message'), str):
                    raise RuntimeError('Native simulation returned an invalid error response')
                if op == 'slew_observed' and error.get('kind') == 'runtime' and isinstance(error.get('observation'), dict):
                    observation = error['observation']
                    _check_observation_result(observation, terminal=True)
                    self._abort()
                    raise NativeObservationStopped(observation)
                if error.get('kind') in ('validation', 'invalid_request', 'invalid_argument'):
                    raise NativeValidationError(error['message'])
                raise RuntimeError(error['message'])
            if not isinstance(result.get('result'), dict):
                raise RuntimeError('Native simulation returned an invalid result')
            if op == 'slew_observed':
                _check_observation_result(result['result'])
            if first_solver_step:
                self._awaiting_first_solver_step = False
            if binary is not None:result['result']['_binary_payload']=binary
            return result['result']
        except (NativeValidationError, NativeObservationStopped):
            raise
        except BaseException as error:
            self._abort()
            if isinstance(error, queue.Empty):
                raise RuntimeError(f'Native simulation {op} timed out; see {self.log_path}') from error
            if isinstance(error, (KeyboardInterrupt, SystemExit)):
                raise
            raise RuntimeError(f'{error}; native simulation log: {self.log_path}') from error

    def _abort(self):
        if self._closed:
            return
        self._closed = True
        if self.process.poll() is None:
            self._forced_termination = True
            self.process.terminate()
            try:
                self.process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=2)
        self._record_process('exited')
        try:
            self._requests.put_nowait(None)
        except queue.Full:
            pass
        self._io.join(timeout=2)
        for pipe in (self.process.stdin, self.process.stdout):
            pipe.close()
        self._log.close()

    def close(self):
        if self._closed:
            return
        self._check_owner()
        self._close_requested = True
        try:
            result=self.request('close', timeout=5)
            self._close_acknowledged=result.get('closed') is True
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
        finally:
            self._abort()

    def __del__(self):
        # The pipe worker retains the process/queues, never this owner. A lost
        # adapter therefore cannot keep an idle simulation child alive forever.
        if hasattr(self, '_io'):
            try:
                self._abort()
            except BaseException:
                pass


if __name__ == '__main__':
    import argparse
    parser = argparse.ArgumentParser(description='Build the selected native runtime without starting it.')
    parser.add_argument('--variant', help='Explicit collision variant. Omit for the original runtime.')
    ensure_built(variant=parser.parse_args().variant)

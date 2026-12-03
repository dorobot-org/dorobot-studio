"""Private console child. Read local camera input on stdin and export GPU frames.

The backend publishes detached poses. It owns neither this process nor its slot.
The console closes stdin on retirement and owns the complete process tree.
"""
import http.client
import json
import os
from pathlib import Path
import socket
import sys
import threading
import time
import traceback


def join_console_job():
    """Enroll the real Windows interpreter, including when a venv redirector launched it."""
    name=os.environ.get('NEXUS_DISPLAY_JOB')
    if not name:return
    import ctypes
    from ctypes import wintypes
    kernel=ctypes.WinDLL('kernel32',use_last_error=True)
    kernel.OpenJobObjectW.argtypes=[wintypes.DWORD,wintypes.BOOL,wintypes.LPCWSTR]
    kernel.OpenJobObjectW.restype=wintypes.HANDLE
    kernel.GetCurrentProcess.restype=wintypes.HANDLE
    kernel.AssignProcessToJobObject.argtypes=[wintypes.HANDLE,wintypes.HANDLE]
    kernel.CloseHandle.argtypes=[wintypes.HANDLE]
    job=kernel.OpenJobObjectW(1,False,name)  # JOB_OBJECT_ASSIGN_PROCESS
    if not job:raise ctypes.WinError(ctypes.get_last_error())
    try:
        if not kernel.AssignProcessToJobObject(job,kernel.GetCurrentProcess()):
            raise ctypes.WinError(ctypes.get_last_error())
    finally:kernel.CloseHandle(job)


class CommandPipe:
    """One reader at a time owns this byte buffer, including the opening command."""

    def __init__(self, fd):
        self.fd = fd
        if os.name == 'nt':
            import msvcrt
            msvcrt.setmode(fd,os.O_BINARY)
        self.pending = bytearray()

    def read(self, stop=None):
        while stop is None or not stop.is_set():
            end = self.pending.find(b'\n')
            if end >= 0:
                if end + 1 > 8192:
                    raise ValueError('Oversized local camera command')
                line = bytes(self.pending[:end])
                del self.pending[:end + 1]
                command = json.loads(line.decode('utf-8'))
                if not isinstance(command,dict):
                    raise ValueError('Local display command must be an object')
                return command
            if len(self.pending) >= 8192:
                raise ValueError('Oversized local camera command')
            if stop is not None and os.name != 'nt':
                import select
                if not select.select([self.fd], [], [], .05)[0]:
                    continue
            block = os.read(self.fd, 8192)
            if not block:
                if self.pending:
                    raise ValueError('Truncated local camera command')
                return None
            self.pending.extend(block)
        return None

    def join(self, thread):
        if os.name != 'nt' or not thread.is_alive():
            thread.join()
            return
        # Anonymous Windows pipes use synchronous ReadFile. Cancel the reader's
        # outstanding call, including a read that races with the stop flag.
        import ctypes
        from ctypes import wintypes
        kernel = ctypes.WinDLL('kernel32', use_last_error=True)
        kernel.OpenThread.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
        kernel.OpenThread.restype = wintypes.HANDLE
        kernel.CancelSynchronousIo.argtypes = (wintypes.HANDLE,)
        kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
        handle = kernel.OpenThread(1, False, thread.native_id)  # THREAD_TERMINATE
        if not handle:
            if thread.is_alive():
                raise ctypes.WinError(ctypes.get_last_error())
            thread.join()
            return
        try:
            while thread.is_alive():
                if not kernel.CancelSynchronousIo(handle) and ctypes.get_last_error() != 1168:
                    raise ctypes.WinError(ctypes.get_last_error())
                thread.join(.02)
        finally:
            kernel.CloseHandle(handle)


class DisplayEnded(Exception):
    """An intentional end to this verified display identity."""


class StartupTrace:
    def __init__(self, identity, slot, report=None):
        self.enabled = os.environ.get('G1_TRACE_DISPLAY_STARTUP') == '1'
        self.context = dict(pid=os.getpid(), epoch=identity['epoch'], workspace=identity['workspace'], slot=slot)
        self.report = report
        self.last_stage = None

    def begin(self, stage):
        if self.report is not None and stage != self.last_stage:
            self.last_stage = stage
            self.report(stage)

    def phase(self, label, started, **fields):
        if self.enabled:
            print('G1_DISPLAY_PHASE '+json.dumps(dict(self.context, phase=label,
                  completed_ms=time.time_ns()/1e6, elapsed_ms=(time.perf_counter()-started)*1000, **fields)),
                  file=sys.stderr, flush=True)


class DisplayInputs:
    def __init__(self, initial):
        self.condition = threading.Condition()
        self.stop = threading.Event()
        self.end = None
        self.sockets = set()
        self.camera = initial
        self.pose = None
        self.ack = 0
        self.presenting = False
        self.slot = initial['slot']
        self.size = initial['size']
        self.retire = None
        self.pid = initial['pid']

    def finish(self, reason):
        with self.condition:
            if self.stop.is_set():
                return
            self.end = reason
            self.stop.set()
            sockets = tuple(self.sockets)
            self.condition.notify_all()
        for connection in sockets:
            try:
                connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def check(self):
        if self.stop.is_set():
            raise self.end

    def camera_reader(self, commands):
        try:
            while not self.stop.is_set():
                command = commands.read(self.stop)
                if command is None:
                    self.finish(DisplayEnded('parent_eof'))
                    return
                with self.condition:
                    if 'ack' in command:
                        self.ack = command['ack']
                        self.presenting = self.slot is not None
                    if 'retire' in command:
                        if command['retire'] != self.slot:
                            raise ValueError('Cannot retire another display slot')
                        self.retire = self.slot
                        self.presenting = False
                    if 'slot' in command:
                        if self.slot is not None or 'size' not in command:
                            raise ValueError('Previous display slot is still held')
                        if sys.platform=='win32' and command['slot']>>32 != self.pid:
                            raise ValueError('Replacement slot belongs to a different window process')
                        self.slot, self.size = command['slot'], command['size']
                    if 'camera' in command:
                        self.camera = command
                    self.condition.notify()
        except Exception as error:
            self.finish(error)

    def fetch(self, connection, path, headers, limit):
        self.check()
        if connection.sock is None:
            connection.connect()
        sock = connection.sock
        # Only loopback connection establishment uses the short timeout.
        # Shutdown can interrupt headers AND body, including HTTP/1.0 bodies
        # whose socket http.client has detached from HTTPConnection.
        sock.settimeout(3)
        with self.condition:
            self.check()
            self.sockets.add(sock)
        try:
            connection.request('GET', path, headers=headers)
            response = connection.getresponse()
            data = response.read(limit+1)
            self.check()
            if len(data)>limit:
                raise ValueError('Oversized display response')
            return response.status, data
        except (OSError,http.client.HTTPException):
            self.check()
            raise
        finally:
            with self.condition:
                self.sockets.discard(sock)

    def pose_reader(self, identity, contract, path, trace):
        from display_pose import unpack_pose
        connection = http.client.HTTPConnection('127.0.0.1', 4781, timeout=1)
        serial = 0
        started = time.perf_counter()
        try:
            while not self.stop.is_set():
                headers = {'X-Nexus-Owner':identity['owner'], 'X-Nexus-Epoch':str(identity['epoch']),
                           'X-Nexus-Presenting':str(int(self.presenting)), 'X-Nexus-Serial':str(serial)}
                status, data = self.fetch(connection,path+'/pose',headers,1024*1024)
                if status == 204:
                    continue
                if status == 409:
                    # This identity already obtained its valid scene. Verify
                    # that the scene owner also retired before treating 409 as normal.
                    status, _ = self.fetch(connection,path+'/scene',headers,4*1024*1024)
                    if status == 409:
                        self.finish(DisplayEnded('stale_epoch'))
                        return
                    raise RuntimeError(f'Display pose rejected an established scene (409, scene {status})')
                if status != 200:
                    raise RuntimeError(f'Display pose stream ended ({status})')
                header, snapshot = unpack_pose(data, identity, contract)
                if serial == 0:
                    trace.phase('first_pose',started)
                serial = header['serial']
                with self.condition:
                    self.pose = (header, snapshot)
                    self.condition.notify()
        except Exception as error:
            self.finish(error)
        finally:
            connection.close()


def run(output, first, commands, startup_report=None, startup_complete=None):
    identity, slot = first['identity'], first['slot']
    if (identity['workspace'] not in ('manipulation','rl','showcase') or
            (sys.platform=='win32' and slot >> 32 != first['pid'])):
        raise ValueError('Invalid display session')
    inputs = DisplayInputs(first)
    trace = StartupTrace(identity,slot,startup_report)
    camera_thread = threading.Thread(target=inputs.camera_reader,args=(commands,),name='display-camera')
    camera_started = False
    pose_thread = None
    renderer = None
    try:
        started = time.perf_counter()
        trace.begin('python_imports')
        from assets import ROOT
        from rendering import OrbitView, SceneDescription
        from presentation_scene import PresentationScene
        from presentation_native import load
        import numpy as np
        trace.phase('python_imports',started)
        # NumPy's extension initialization can inspect the Windows CRT stdin
        # descriptor. Complete imports before another thread blocks in _read
        # on that descriptor; releasing the GIL does not release its CRT lock.
        camera_thread.start()
        camera_started = True
        path = f"/api/workspaces/{identity['workspace']}/display"
        connection = http.client.HTTPConnection('127.0.0.1', 4781, timeout=1)
        try:
            started = time.perf_counter()
            trace.begin('scene_recipe')
            status, data = inputs.fetch(connection,path+'/scene',{'X-Nexus-Owner':identity['owner'],
                                       'X-Nexus-Epoch':str(identity['epoch'])},4*1024*1024)
            if status != 200:
                raise RuntimeError(f'Display scene unavailable ({status})')
            recipe = json.loads(data)
            trace.phase('scene_response',started)
        finally:
            connection.close()
        if recipe['identity'] != identity or recipe['contract']['sha256'] != identity['environment']:
            raise ValueError('Display scene identity mismatch')
        scene = recipe['scene']
        from local_paths import confined_path
        try:
            scene['assets'] = {k:confined_path(v,ROOT) for k,v in scene['assets'].items()}
        except ValueError as error:
            raise ValueError('Display scene references an external project asset') from error
        pose_thread = threading.Thread(target=inputs.pose_reader,args=(identity,recipe['contract'],path,trace),name='display-pose')
        pose_thread.start()
        inputs.check()
        started = time.perf_counter()
        trace.begin('native_load')
        native = load().PresentationRenderer
        trace.phase('native_load',started)
        inputs.check()
        started = time.perf_counter()
        trace.begin('prepare_display_device')
        adapter = native.prepare_gpu_display(gpu_slot=slot)
        trace.phase('prepare_display_device',started)
        inputs.check()
        started = time.perf_counter()
        trace.begin('scene_construct')
        renderer = PresentationScene(SceneDescription(**scene),native_factory=native,startup_phase=trace.phase if trace.enabled else None)
        trace.phase('scene_construct',started)
        trace.begin('waiting_pose')
        previous = None
        frame = 0
        while True:
            with inputs.condition:
                inputs.condition.wait_for(lambda: inputs.stop.is_set() or inputs.retire or
                    (inputs.slot is not None and inputs.pose is not None and inputs.ack == frame
                     and (inputs.pose[0]['serial'], inputs.camera['input']) != previous))
                inputs.check()
                if inputs.retire is not None:
                    retired = inputs.retire
                    renderer.native.retire_gpu_slot(retired)
                    inputs.slot = inputs.retire = None
                    inputs.ack = frame
                    previous = None
                    output.write(json.dumps(dict(retired=retired,identity=identity))+'\n')
                    output.flush()
                    continue
                slot, size = inputs.slot, inputs.size
                (header, snapshot), command = inputs.pose, inputs.camera
            previous = (header['serial'], command['input'])
            camera = command['camera']
            target = np.asarray(camera['lookat'])
            if camera.get('follow_offset') is not None and header['follow_anchor'] is not None:
                target = np.asarray(header['follow_anchor']) + camera['follow_offset']
            view = OrbitView(lookat=target, distance=camera['distance'], azimuth=camera['azimuth'],
                             elevation=camera['elevation'], appearance=camera['appearance'],
                             viewport_size=tuple(size), show_grid=camera['show_grid'])
            started = time.perf_counter()
            if frame == 0:
                trace.begin('first_render_and_export')
            result = renderer.render(snapshot, 'overview', view, False, gpu_slot=slot, pose_serial=header['serial'])
            if frame == 0:
                trace.phase('first_render_and_export',started,gpu_export_ms=result.get('gpu_export_ms'))
            if (result['adapter_id'] != adapter['adapter_id'] or
                    result['adapter_id_kind']!=adapter['adapter_id_kind'] or result['gpu_slot'] != slot):
                raise RuntimeError('Display output lost its window adapter or slot')
            frame += 1
            output.write(json.dumps(dict(result, identity=identity, frame=frame, input=command['input'],
                pose=header['serial'], sequence=snapshot.sequence, sim_time=snapshot.sim_time,
                input_ms=command['input_ms'], completed_ms=time.time_ns()/1e6))+'\n')
            output.flush()
            if frame == 1 and startup_complete is not None:
                startup_complete()
    except DisplayEnded as reason:
        return str(reason)
    finally:
        inputs.finish(DisplayEnded('worker_closed'))
        try:
            if renderer is not None:
                renderer.close()
        finally:
            if camera_started:
                commands.join(camera_thread)
            if pose_thread is not None:
                pose_thread.join()


if __name__ == '__main__':
    # Native libraries may write to stdout. Reserve a separate descriptor for
    # the protocol, then send all ordinary Python/native logging to stderr.
    with os.fdopen(os.dup(1),'w',encoding='utf-8') as protocol:
        os.dup2(2,1)
        first = None
        try:
            join_console_job()
            commands = CommandPipe(sys.stdin.fileno())
            first = commands.read()
            if first is not None:
                ended = run(protocol,first,commands)
                if ended == 'stale_epoch':
                    protocol.write(json.dumps(dict(ended=ended,identity=first['identity']))+'\n')
                    protocol.flush()
        except Exception as error:
            traceback.print_exc()
            if isinstance(first,dict) and isinstance(first.get('identity'),dict):
                try:
                    protocol.write(json.dumps(dict(ended='failure',identity=first['identity'],
                        detail=f'{type(error).__name__}: {error}'[:512]))+'\n')
                    protocol.flush()
                except BrokenPipeError:
                    pass
            sys.exit(1)

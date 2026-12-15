"""Real child/anonymous-pipe lifetime tests with a socketpair HTTP peer and a CPU renderer."""
import contextlib
import http.client
import json
import os
from pathlib import Path
import runpy
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from types import SimpleNamespace
from unittest.mock import patch

HERE=Path(__file__).resolve().parent
ROOT=HERE.parents[1]
IDENTITY=dict(workspace='rl',owner='fixture-owner',epoch=7,model='test-model',environment='test-contract')

def command(pid):
    return dict(identity=IDENTITY,pid=pid,slot=(pid<<32)+1,size=[320,240],input=1,input_ms=123,
                camera=dict(lookat=[0,0,0],distance=1,azimuth=0,elevation=0,appearance='light',show_grid=False))

def wait_file(path):
    deadline=time.monotonic()+5
    while time.monotonic()<deadline:
        if path.exists():return
        time.sleep(.01)
    raise TimeoutError(path.name)

def child_fixture(mode, directory):
    if mode=='ignore_eof':
        from display_worker import join_console_job
        join_console_job()
        sys.stdin.buffer.readline()
        (directory/'interpreter').write_text(str(os.getpid()),encoding='ascii')
        time.sleep(8)
        return
    import presentation_scene
    import presentation_native
    import rendering
    # No listening endpoint. Each real HTTP request gets a connected socket pair.
    peers=[]
    renderer_ready=threading.Event()
    counter={'scene':0,'pose':0}
    def serve(peer):
        with peer:
            peer.settimeout(5)
            data=b''
            while b'\r\n\r\n' not in data:
                chunk=peer.recv(4096)
                if not chunk:return
                data+=chunk
            scene=b'/display/scene ' in data
            key='scene' if scene else 'pose'
            counter[key]+=1
            status=200
            if scene:
                if mode=='initial409' or (mode=='stale' and counter[key]>1):status=409
                body=json.dumps(dict(identity=IDENTITY,contract={'sha256':IDENTITY['environment']},scene={'assets':{}})).encode()
            else:
                renderer_ready.wait(3)
                if mode in ('stale','active409'):status=409
                if mode=='bad500':status=500
                header=dict(identity=IDENTITY,links=[],objects=[],serial=1,sequence=0,sim_time=0,
                            joints={},marker={},follow_anchor=None)
                h=json.dumps(header).encode()
                body=struct.pack('<I',len(h))+h
                if mode=='badpose':body=b'!bad'
            if (mode=='slow_scene' and scene) or (mode in ('eof','crash','main_error','bad_command') and not scene and (counter[key]>1 or mode!='main_error')):
                # Include HTTP/1.0 Connection: close to exercise detached body sockets.
                peer.sendall(b'HTTP/1.0 200 OK\r\nContent-Length: 900\r\n\r\np')
                (directory/'blocked').touch()
                try:peer.recv(1)
                except OSError:pass
                return
            peer.sendall(f'HTTP/1.0 {status} X\r\nContent-Length: {len(body)}\r\n\r\n'.encode()+body)
    def connect(connection):
        connection.sock, peer=socket.socketpair()
        thread=threading.Thread(target=serve,args=(peer,))
        peers.append(thread);thread.start()
    class Native:
        @staticmethod
        def prepare_gpu_display(gpu_slot):return {'adapter_id':[1,0],'adapter_id_kind':'fixture'}
    class Renderer:
        def __init__(self,*args,**kw):
            self.native=Native()
            (directory/'constructed').touch()
            renderer_ready.set()
        def render(self,*args,**kwargs):raise RuntimeError('fixture render failure')
        def close(self):(directory/'closed').touch()
    (directory/'interpreter').write_text(str(os.getpid()),encoding='ascii')
    try:
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.object(http.client.HTTPConnection,'connect',connect))
            stack.enter_context(patch.object(presentation_native,'load',return_value=SimpleNamespace(PresentationRenderer=Native)))
            stack.enter_context(patch.object(presentation_scene,'PresentationScene',Renderer))
            stack.enter_context(patch.object(rendering,'SceneDescription',side_effect=lambda **kw:SimpleNamespace(**kw)))
            runpy.run_path(str(HERE/'display_worker.py'),run_name='__main__')
    finally:
        for peer in peers:peer.join(5)

def start_fixture(mode,directory,**kwargs):
    return subprocess.Popen([sys.executable,'-X','utf8','-u','-B',str(Path(__file__).resolve()),'--child',mode,str(directory)],
        stdin=subprocess.PIPE,env=dict(os.environ,G1_TRACE_DISPLAY_STARTUP='1'),**kwargs)

def crash_parent(directory):
    # The supervising test retains the read end. EOF then proves the actual
    # orphan interpreter released its inherited pipe, even through a venv shim.
    worker=start_fixture('crash',directory,stdout=sys.stdout.buffer,stderr=sys.stderr.buffer)
    worker.stdin.write(json.dumps(command(os.getpid())).encode()+b'\n');worker.stdin.flush()
    wait_file(directory/'blocked')
    (directory/'parent-running').touch()
    time.sleep(10)

class DisplayWorkerLifetimeTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.base=ROOT/'tmp/g1-workbench/display-lifetime-tests'
        cls.base.mkdir(parents=True,exist_ok=True)

    def case(self,mode,expected_error=None):
        with tempfile.TemporaryDirectory(dir=self.base) as temp:
            d=Path(temp)
            proc=start_fixture(mode,d,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
            try:
                first=json.dumps(command(os.getpid()),ensure_ascii=False).encode()+b'\n'
                proc.stdin.write(first[:17]);proc.stdin.flush()
                proc.stdin.write(first[17:]);proc.stdin.flush()
                if mode in ('slow_scene','eof','bad_command'):
                    wait_file(d/'blocked')
                if mode in ('slow_scene','eof'):
                    proc.stdin.close()
                if mode=='bad_command':
                    proc.stdin.write(b'x'*8193);proc.stdin.flush()
                started=time.monotonic()
                # In particular the 409/error paths must terminate with stdin still open.
                status=proc.wait(timeout=5)
                self.assertLess(time.monotonic()-started,2.)
                stdout=proc.stdout.read();stderr=proc.stderr.read()
                self.assertNotIn(b'Fatal Python error',stderr)
                self.assertEqual(status,1 if expected_error else 0,stderr)
                if expected_error:self.assertIn(expected_error,stderr)
                else:self.assertNotIn(b'Traceback',stderr)
                if mode=='stale':
                    self.assertEqual(json.loads(stdout),dict(ended='stale_epoch',identity=IDENTITY))
                elif expected_error:
                    failed=json.loads(stdout)
                    self.assertEqual(failed['ended'],'failure')
                    self.assertEqual(failed['identity'],IDENTITY)
                    self.assertTrue(failed['detail'])
                else:self.assertEqual(stdout,b'')
                self.assertEqual((d/'constructed').exists(),(d/'closed').exists())
                return stderr
            finally:
                if proc.poll() is None:proc.kill()
                proc.wait()
                for stream in (proc.stdin,proc.stdout,proc.stderr):stream.close()

    def test_normal_close_interrupts_pose_body_and_scene_initialization(self):
        for mode in ('slow_scene','eof'):
            with self.subTest(mode=mode):self.case(mode)

    def test_verified_retirement_and_active_protocol_faults(self):
        self.case('stale')
        for mode,error in [('active409',b'409, scene 200'),('initial409',b'scene unavailable (409)'),
                           ('bad500',b'pose stream ended (500)'),('badpose',b'Traceback'),
                           ('main_error',b'fixture render failure'),('bad_command',b'Oversized local camera command')]:
            with self.subTest(mode=mode):self.case(mode,error)

    def test_framing_handles_utf8_split_oversize_and_truncated_tail(self):
        from display_worker import CommandPipe
        reader,writer=os.pipe()
        try:
            commands=CommandPipe(reader)
            message=json.dumps({'name':'相机'},ensure_ascii=False).encode()+b'\n'
            at=message.index('相'.encode())+1
            def send():
                os.write(writer,message[:at]);time.sleep(.02)
                os.write(writer,message[at:]+b'{"partial"');os.close(writer)
            thread=threading.Thread(target=send);thread.start()
            self.assertEqual(commands.read(),{'name':'相机'})
            with self.assertRaisesRegex(ValueError,'Truncated'):commands.read()
            thread.join()
        finally:os.close(reader)

    def test_parent_death_closes_the_pipe_and_releases_child_resources(self):
        with tempfile.TemporaryDirectory(dir=self.base) as temp:
            d=Path(temp)
            parent=subprocess.Popen([sys._base_executable,'-X','utf8','-u','-B',str(Path(__file__).resolve()),
                                     '--parent',str(d),sys.executable],stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
            try:
                wait_file(d/'parent-running')
                parent.kill()
                combined,_=parent.communicate(timeout=2)
                self.assertTrue((d/'closed').exists())
                self.assertNotIn(b'Fatal Python error',combined)
            finally:
                if parent.poll() is None:parent.kill()
                parent.wait()
                if not (d/'closed').exists() and (d/'interpreter').is_file():
                    import signal
                    try:os.kill(int((d/'interpreter').read_text()),signal.SIGTERM)
                    except ProcessLookupError:pass
                parent.stdout.close()

if __name__=='__main__':
    if sys.argv[1:2]==['--child']:child_fixture(sys.argv[2],Path(sys.argv[3]))
    elif sys.argv[1:2]==['--parent']:
        sys.executable=sys.argv[3]
        crash_parent(Path(sys.argv[2]))
    else:unittest.main()

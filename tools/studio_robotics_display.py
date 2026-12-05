"""Studio-owned renderer-only worker; recipe/pose arrive through local files.

The render loop and GPU slot retirement protocol are shared with our existing
display engine. No physics object or Nexus application connection is created.
"""
import json
import errno
import os
from pathlib import Path
import sys
import time
import traceback

PROJECT = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(PROJECT/'tools/g1_workbench'))
import display_worker as engine
from local_paths import confined_path, same_real_path


class StartupStackTrace:
    """One opt-in Python stack capture; no renderer, process or GPU ownership."""
    def __init__(self):
        self.file = None

    def __enter__(self):
        if os.environ.get('G1_TRACE_DISPLAY_STARTUP') != '1':
            return self
        import faulthandler
        root = Path(os.environ.get('DOROBOT_ROBOTICS_DATA_ROOT', PROJECT/'workbench-data/robotics'))
        if not root.is_absolute():
            raise ValueError('Display diagnostic data root must be absolute')
        root = root.resolve(strict=True)
        if not root.is_dir():
            raise ValueError('Display diagnostic data root is not a directory')
        logs = root/'logs'
        # Refuse a redirected logs directory, rather than creating diagnostic
        # output through a junction/symlink outside the current data root.
        if logs.is_symlink() or logs.is_junction():
            raise ValueError('Display diagnostic logs directory cannot be a link')
        logs.mkdir(exist_ok=True)
        if not same_real_path(logs.resolve(strict=True).parent, root):
            raise ValueError('Display diagnostic logs directory escaped its data root')
        path = logs/f'display-startup-{os.getpid()}-{time.time_ns()}.log'
        self.file = path.open('xb')
        try:
            self.file.write(f'Display startup Python stacks; pid={os.getpid()}; timeout=10s; once\n'.encode())
            self.file.flush()
            faulthandler.dump_traceback_later(10, repeat=False, file=self.file, exit=False)
        except BaseException:
            self.file.close()
            self.file = None
            raise
        return self

    def close(self):
        if self.file is not None:
            import faulthandler
            try:
                faulthandler.cancel_dump_traceback_later()
            finally:
                self.file.close()
                self.file = None

    def __exit__(self, *args):
        self.close()


def report_phase(protocol, identity, stage):
    protocol.write(json.dumps(dict(kind='startup_phase',phase=stage,identity=identity))+'\n')
    protocol.flush()


def startup_report(protocol, first):
    # The desktop executable and Python files can be updated independently.
    # An older reader must never receive a newly introduced packet kind.
    if first.get('startup_phase_protocol') != 1:
        return None
    def report(stage):
        report_phase(protocol,first['identity'],stage)
    report('command_received')
    return report


class PoseSnapshotReader:
    """Retain the last pose during a bounded Windows read-sharing refusal."""
    def __init__(self,path):
        self.path=path;self.failures=0;self.started=None
        self.last_notice=None;self.notice=False

    def diagnostic(self,kind,error=None):
        record=dict(kind=kind,filename=str(self.path),timestamp_unix_ms=time.time_ns()/1e6,
            attempts=self.failures,elapsed_seconds=time.monotonic()-self.started)
        if error is not None:record.update(errno=error.errno,winerror=getattr(error,'winerror',None),error=str(error))
        print('G1_DISPLAY_POSE_READ '+json.dumps(record,ensure_ascii=False),file=sys.stderr,flush=True)

    def read(self):
        try:data=self.path.read_bytes()
        except PermissionError as error:
            code=getattr(error,'winerror',None)
            if os.name!='nt' or not (code in (5,32,33) or (code is None and error.errno==errno.EACCES)):
                raise
            now=time.monotonic();self.failures+=1
            if self.started is None:
                self.started=now
                self.notice=self.last_notice is None or now-self.last_notice>=1.
                if self.notice:
                    self.diagnostic('pose_read_retrying',error);self.last_notice=now
            # The existing 8ms stop-aware pose tick performs the next read.
            # Do not turn a persistent refusal into an indefinitely stale view.
            if self.failures>=25 or now-self.started>=.25:
                self.diagnostic('pose_read_failed',error)
                failure=PermissionError(error.errno,
                    f'Display pose remained unreadable after {self.failures} attempts; winerror={code}; '
                    f'timestamp_unix_ms={time.time_ns()/1e6}',str(self.path))
                raise failure from error
            return None
        if self.failures and self.notice:self.diagnostic('pose_read_recovered')
        self.failures=0;self.started=None;self.notice=False
        return data


class LocalDisplayInputs(engine.DisplayInputs):
    def __init__(self, first):
        super().__init__(first)
        identity=first['identity']
        self.recipe_path=self.checked(identity['recipe_path'])
        self.pose_path=self.checked(identity['pose_path'])
        root=os.environ.get('DOROBOT_ROBOTICS_DATA_ROOT',PROJECT/'workbench-data/robotics')
        self.interest_path=confined_path(identity['interest_path'],root,strict=False)
        if not same_real_path(self.interest_path.parent,self.pose_path.parent):raise ValueError('Display lease belongs to another session')

    @staticmethod
    def checked(value):
        root=os.environ.get('DOROBOT_ROBOTICS_DATA_ROOT',PROJECT/'workbench-data/robotics')
        try:return confined_path(value,root)
        except ValueError as error:raise ValueError('Display path is outside Studio robotics data root') from error

    def fetch(self, connection, path, headers, limit):
        self.check()
        if not path.endswith('/scene'):raise ValueError('Only local scene recipes are readable')
        data=self.recipe_path.read_bytes()
        if len(data)>limit:raise ValueError('Oversized local scene recipe')
        return 200,data

    def pose_reader(self,identity,contract,path,trace):
        from display_pose import unpack_pose
        serial=0
        started=time.perf_counter()
        heartbeat=0.
        reader=PoseSnapshotReader(self.pose_path)
        try:
            while not self.stop.wait(.008):
                if time.monotonic()-heartbeat>.5:
                    self.interest_path.touch(exist_ok=True);heartbeat=time.monotonic()
                try:data=reader.read()
                except FileNotFoundError:
                    self.finish(engine.DisplayEnded('stale_epoch'));return
                if data is None:continue
                if len(data)>1024*1024:raise ValueError('Oversized local display pose')
                try:header,snapshot=unpack_pose(data,identity,contract)
                except ValueError:
                    self.finish(engine.DisplayEnded('stale_epoch'));return
                if header['serial']==serial:continue
                if serial==0:trace.phase('first_pose',started)
                serial=header['serial']
                with self.condition:
                    self.pose=(header,snapshot)
                    self.condition.notify()
        except Exception as error:self.finish(error)


def main():
    engine.DisplayInputs=LocalDisplayInputs
    with os.fdopen(os.dup(1),'w',encoding='utf-8') as protocol:
        os.dup2(2,1)
        first=None
        try:
            engine.join_console_job()
            commands=engine.CommandPipe(sys.stdin.fileno())
            first=commands.read()
            if first is not None:
                report = startup_report(protocol, first)
                with StartupStackTrace() as diagnostic:
                    ended=engine.run(protocol,first,commands,startup_report=report,startup_complete=diagnostic.close)
                if ended=='stale_epoch':
                    protocol.write(json.dumps(dict(ended='stale_epoch',identity=first['identity']))+'\n');protocol.flush()
        except Exception as error:
            traceback.print_exc()
            protocol.write(json.dumps(dict(ended='failure',detail=f'{type(error).__name__}: {error}'[:512],
                identity=first.get('identity') if isinstance(first,dict) else None))+'\n');protocol.flush()
            raise


if __name__=='__main__':main()

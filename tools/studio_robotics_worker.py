"""Canonical Studio robotics subprocess, protocol v1 JSON lines on stdin/stdout.

Studio starts this process only for an explicit load/train/run request. It owns
one persistent engine, receives submit/control/shutdown on stdin, logs to stderr,
and closes its owned workers on EOF. --version and --status are finite readers.
"""
import argparse
import json
import os
from pathlib import Path
import sys
import threading
import traceback

PROJECT=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(PROJECT/'tools/g1_workbench'))
VERSION='studio-robotics-v1'


def configure_stdio():
    """The Rust protocol is UTF-8 regardless of the Windows console code page."""
    sys.stdin.reconfigure(encoding='utf-8',errors='strict')
    sys.stdout.reconfigure(encoding='utf-8',errors='strict')
    # Tracebacks can contain OS paths with surrogate escapes. Preserve their
    # diagnostic spelling in logs without changing any business input/output.
    sys.stderr.reconfigure(encoding='utf-8',errors='backslashreplace')


def isolate_child_stdin():
    """MP children use private pipes, never Studio's synchronous control stream.

    Keep Python's existing fd0 for this owner. On Windows, replace only the
    process standard handle inherited during child interpreter startup. A child
    must not initialize stdio on the same synchronous pipe being read here.
    The open NUL file is retained until all owned children have shut down.
    """
    if os.name!='nt':return None
    import ctypes
    import msvcrt
    from ctypes import wintypes
    null=open(os.devnull,'rb')
    kernel=ctypes.WinDLL('kernel32',use_last_error=True)
    kernel.SetStdHandle.argtypes=[wintypes.DWORD,wintypes.HANDLE]
    kernel.SetStdHandle.restype=wintypes.BOOL
    if not kernel.SetStdHandle(wintypes.DWORD(-10),msvcrt.get_osfhandle(null.fileno())):
        null.close();raise ctypes.WinError(ctypes.get_last_error())
    return null


def main():
    configure_stdio()
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--version',action='store_true')
    parser.add_argument('--status',action='store_true')
    parser.add_argument('--data-root',type=Path,default=Path(os.environ.get('DOROBOT_ROBOTICS_DATA_ROOT',PROJECT/'workbench-data/robotics')))
    args=parser.parse_args()
    if args.version:print(VERSION);return
    if args.status:
        state=args.data_root/'worker-status.json'
        print(state.read_text(encoding='utf-8') if state.is_file() else json.dumps(dict(runtime_version=VERSION,phase='not_started')))
        return
    # Preserve protocol fd before redirecting Python/native stdout. Imported
    # engine startup, Rust builds and child libraries cannot corrupt JSON lines.
    with os.fdopen(os.dup(1),'w',encoding='utf-8',errors='strict',newline='\n') as protocol:
        sys.stdout.flush();os.dup2(2,1)
        sys.stdout.reconfigure(encoding='utf-8',errors='backslashreplace')
        child_stdin=isolate_child_stdin()
        if os.environ.get('DOROBOT_ROBOTICS_TRACE_HANG'):
            import faulthandler
            faulthandler.dump_traceback_later(float(os.environ['DOROBOT_ROBOTICS_TRACE_HANG']),repeat=True)
        emit_lock=threading.Lock()
        def emit(value):
            line=json.dumps(value,ensure_ascii=False,allow_nan=False,separators=(',',':'))
            with emit_lock:protocol.write(line+'\n');protocol.flush()
        from studio_runtime import Owner
        owner=Owner(args.data_root,emit)
        args.data_root.mkdir(parents=True,exist_ok=True)
        from dataset import atomic_json
        status=args.data_root/'worker-status.json'
        # Windows venv's python.exe may delegate to the runtime interpreter.
        # Preserve the actual direct launch-parent identity for the owning
        # Supervisor's shutdown receipt instead of equating two different PIDs.
        identity=dict(runtime_version=VERSION,pid=os.getpid(),parent_pid=os.getppid(),
                      project_root=str(PROJECT),data_root=str(args.data_root.resolve()))
        atomic_json(status,dict(identity,phase='resident'))
        try:
            for line in sys.stdin:
                command=None
                try:
                    command=json.loads(line)
                    kind=command.get('command')
                    if kind=='submit':owner.submit(command['request'])
                    elif kind=='control':owner.control(command)
                    elif kind=='shutdown':
                        if command.get('protocol_version')!=1:raise ValueError('Unsupported shutdown protocol')
                        break
                    else:raise ValueError('Unknown worker command')
                except Exception as error:
                    traceback.print_exc()
                    context=command.get('request') if command and command.get('command')=='submit' else command
                    if context and all(name in context for name in ('request_id','job_id','generation')):
                        if command.get('command')=='control':
                            owner.emit(context,'control_rejected',message=str(error))
                        else:owner.emit(context,'failed',message=str(error))
        finally:
            owner.close()
            atomic_json(status,dict(identity,phase='stopped'))
            if child_stdin is not None:child_stdin.close()


if __name__=='__main__':main()

"""Standard-library process lock shared by finite builds and runtime management."""
from contextlib import contextmanager
import os
from pathlib import Path
import sys

WORK = Path(__file__).resolve().parents[2]/'tmp/g1-workbench'/sys.platform


@contextmanager
def lock(name, *, directory=None):
    work = WORK if directory is None else Path(directory)
    work.mkdir(parents=True, exist_ok=True)
    with (work/f'{name}.lock').open('a+b') as handle:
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

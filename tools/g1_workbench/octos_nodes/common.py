"""Bounded JSON messages for the job-owned Dora bridge nodes."""
import json
import importlib.metadata
import os
from pathlib import Path
import time

MAX_BYTES = 1024 * 1024


def sdk():
    if importlib.metadata.version('dora-rs') != '1.0.1':
        raise RuntimeError('Studio Octos transport requires dora-rs==1.0.1')
    import pyarrow as pa
    from dora import Node
    return pa, Node


def encode(value):
    data = json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(',', ':')).encode('utf-8')
    if len(data) > MAX_BYTES:
        raise ValueError('Octos bridge message exceeds 1 MiB')
    return data


def receive(connection, timeout):
    deadline = time.monotonic() + timeout
    chunks = bytearray()
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError('Owner IPC frame deadline exceeded')
        connection.settimeout(remaining)
        chunk = connection.recv(min(65536, MAX_BYTES + 1 - len(chunks)))
        if not chunk:
            raise ConnectionError('Owner IPC disconnected before its receipt')
        chunks.extend(chunk)
        if len(chunks) > MAX_BYTES:
            raise ValueError('Owner IPC message exceeds 1 MiB')
        if b'\n' in chunk:
            line, extra = bytes(chunks).split(b'\n', 1)
            if extra:
                raise ValueError('Only one Owner IPC frame is allowed per connection')
            value = json.loads(line)
            if not isinstance(value, dict):
                raise ValueError('Owner IPC frame must be an object')
            return value


def config():
    path = Path(os.environ['DOROBOT_OCTOS_CONFIG']).resolve()
    value = json.loads(path.read_text(encoding='utf-8'))
    value['job_dir'] = str(path.parent)
    return value


def expired(settings):
    return time.time() >= settings['deadline_unix'] or (Path(settings['job_dir']) / 'stop').exists()


def trace(settings, event, message=None, **fields):
    # Per-node files avoid competing writers. Never persist the capability.
    record = dict(time_unix=time.time(), event=event, run_id=settings['run_id'], **fields)
    if message:
        for key in ('call_id', 'correlation_id', 'resource_revision', 'tool_name'):
            if key in message:
                record[key] = message[key]
    with (Path(settings['job_dir']) / (settings['node_name'] + '.jsonl')).open('a', encoding='utf-8') as stream:
        stream.write(json.dumps(record, ensure_ascii=False, allow_nan=False) + '\n')


def result(message, *, ok=False, code='BRIDGE_ERROR', msg='', data=None):
    return {key: message[key] for key in ('run_id', 'call_id', 'correlation_id', 'resource_revision')} | dict(
        ok=ok, code=code, msg=msg, data=data)

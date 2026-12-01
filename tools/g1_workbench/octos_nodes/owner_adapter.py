"""Dora INPUT to authenticated job-local IPC; never constructs a Studio Owner."""
import hmac
import json
from pathlib import Path
import socket
import time

try:
    from .common import config, encode, expired, receive, result, sdk, trace
except ImportError:
    from common import config, encode, expired, receive, result, sdk, trace


def main():
    pa, Node = sdk()

    settings = config()
    settings['node_name'] = 'owner-adapter'
    node = Node()
    trace(settings, 'ready')
    ready_path = Path(settings['job_dir']) / 'owner-adapter-ready.json'
    ready_temp = ready_path.with_suffix('.tmp')
    ready_temp.write_text(json.dumps(dict(run_id=settings['run_id'])), encoding='utf-8')
    ready_temp.replace(ready_path)
    while not expired(settings):
        event = node.try_recv()
        if not event:
            time.sleep(.01)
            continue
        if event['type'] == 'STOP':
            break
        if event['type'] != 'INPUT' or event['id'] != 'request':
            continue
        values = event['value'].to_pylist()
        if len(values) != 1 or not isinstance(values[0], str):
            raise ValueError('Expected one Arrow UTF8 Dora request')
        message = json.loads(values[0])
        if (message.get('run_id') != settings['run_id'] or message.get('resource_revision') != settings['resource_revision']
                or not hmac.compare_digest(str(message.get('nonce', '')), settings['nonce'])):
            trace(settings, 'rejected_request')
            continue
        trace(settings, 'dora_receive', message)
        try:
            remaining = min(settings['deadline_unix'], message['deadline_unix']) - time.time()
            if remaining <= 0:
                raise TimeoutError('Dora request expired before Owner dispatch')
            with socket.create_connection(('127.0.0.1', settings['ipc_port']), timeout=min(2, remaining)) as connection:
                connection.sendall(encode(message) + b'\n')
                response = receive(connection, max(.001, remaining))
            trace(settings, 'owner_receipt', message, receipt=response.get('data'))
        except (OSError, ValueError, KeyError) as error:
            response = result(message, code='OWNER_IPC_ERROR', msg=str(error))
            trace(settings, 'owner_ipc_error', message, error=str(error))
        if expired(settings):
            trace(settings, 'late_response', message)
            break
        node.send_output('response', pa.array([encode(response).decode('utf-8')]))
        trace(settings, 'dora_send', response)
    trace(settings, 'stopped')


if __name__ == '__main__':
    main()

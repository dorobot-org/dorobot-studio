"""Local HTTP front end; every tool invocation traverses Dora before Owner IPC."""
import hmac
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import queue
import threading
import time
try:
    from .common import MAX_BYTES, config, encode, expired, sdk, trace
except ImportError:
    from common import MAX_BYTES, config, encode, expired, sdk, trace


def decode_tool_route(route):
    """The Rust wrapper preserves Octos ToolContext.tool_id in the URL path."""
    parts = (route or '').split('/')
    if len(parts) != 4 or parts[1] != 'tools' or not parts[2]:
        raise ValueError('Tool route requires its Octos call identity')
    if not parts[3] or len(parts[3]) > 1024:
        raise ValueError('Invalid encoded Octos tool call identity')
    call_id = bytes.fromhex(parts[3]).decode('utf-8')
    if not 1 <= len(call_id) <= 128:
        raise ValueError('Invalid Octos tool call identity')
    return parts[2], call_id


def main():
    # Importing the SDK is deliberately mandatory: there is no direct-IPC fallback.
    pa, Node = sdk()

    settings = config()
    settings['node_name'] = 'bridge'
    node = Node()
    outbound = queue.Queue(maxsize=32)
    pending = {}
    lock = threading.Lock()
    stopped = threading.Event()
    prefix = '/' + settings['nonce']
    tools = {item['name']: item for item in settings['tools']}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def respond(self, status, value):
            body = encode(value)
            self.send_response(status)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass

        def route(self):
            parts = self.path.split('/')
            if len(parts) < 3 or not hmac.compare_digest(parts[1], settings['nonce']):
                return None
            return '/' + '/'.join(parts[2:])

        def do_GET(self):
            if self.route() != '/tools':
                return self.respond(404, dict(ok=False, code='NOT_FOUND', msg='Unknown route', data=None))
            self.respond(200, dict(tools=[{key: item[key] for key in ('name', 'description', 'input_schema', 'safety_tier')}
                for item in tools.values()]))

        def do_POST(self):
            if stopped.is_set() or expired(settings):
                return self.respond(200, dict(ok=False, code='RUN_CLOSED', msg='Run is closed', data=None))
            try:
                name, call_id = decode_tool_route(self.route())
                if name not in tools:
                    return self.respond(404, dict(ok=False, code='NOT_FOUND', msg='Unknown tool', data=None))
                size = int(self.headers.get('Content-Length', '0'))
                if not 0 < size <= MAX_BYTES:
                    raise ValueError('Expected bounded JSON request body')
                self.connection.settimeout(5)
                body = json.loads(self.rfile.read(size))
                if set(body) != {'args'} or not isinstance(body['args'], dict):
                    raise ValueError('Expected {args: object}')
                message = dict(protocol_version=1, run_id=settings['run_id'], call_id=call_id,
                    correlation_id=call_id, resource_revision=settings['resource_revision'], nonce=settings['nonce'],
                    tool_name=name, arguments=body['args'], deadline_unix=settings['deadline_unix'])
                trace(settings, 'http_receive', message)
                ready = threading.Event()
                slot = dict(ready=ready, response=None)
                with lock:
                    old_slot = pending.get(call_id)
                    if old_slot:
                        if old_slot['message'] != message:
                            raise ValueError('Replayed Octos call_id changed its request')
                        slot = old_slot
                        trace(settings, 'http_replay', message)
                    else:
                        if len(pending) >= 256:
                            raise ValueError('Bridge call budget exceeded')
                        slot['message'] = message
                        outbound.put_nowait(message)
                        pending[call_id] = slot
                remaining = max(0, settings['deadline_unix'] - time.time())
                if not slot['ready'].wait(remaining):
                    raise TimeoutError('Dora/Owner round trip exceeded run deadline')
                self.respond(200, slot['response'])
                trace(settings, 'http_response', message)
            except (ValueError, UnicodeError, TypeError, KeyError, TimeoutError, queue.Full) as error:
                self.respond(200, dict(ok=False, code='BRIDGE_ERROR', msg=str(error), data=None))

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, kwargs=dict(poll_interval=.05), daemon=True)
    thread.start()
    ready_path = Path(settings['job_dir']) / 'bridge-ready.json'
    temp = ready_path.with_suffix('.tmp')
    temp.write_text(json.dumps(dict(run_id=settings['run_id'], base_url=f'http://127.0.0.1:{server.server_port}{prefix}')), encoding='utf-8')
    temp.replace(ready_path)
    trace(settings, 'ready')
    try:
        while not expired(settings):
            try:
                message = outbound.get_nowait()
            except queue.Empty:
                message = None
            if message:
                trace(settings, 'dora_send', message)
                node.send_output('request', pa.array([encode(message).decode('utf-8')]))
            event = node.try_recv()
            if event:
                if event['type'] == 'STOP':
                    break
                if event['type'] == 'INPUT' and event['id'] == 'response':
                    values = event['value'].to_pylist()
                    if len(values) != 1 or not isinstance(values[0], str):
                        raise ValueError('Expected one Arrow UTF8 Dora response')
                    response = json.loads(values[0])
                    if (response.get('run_id') != settings['run_id'] or response.get('resource_revision') != settings['resource_revision']
                            or response.get('correlation_id') != response.get('call_id')):
                        trace(settings, 'rejected_response')
                        continue
                    trace(settings, 'dora_receive', response, receipt=response.get('data'))
                    with lock:
                        slot = pending.get(response.get('call_id'))
                        if slot:
                            if slot['ready'].is_set():
                                trace(settings, 'duplicate_response', response)
                            else:
                                slot['response'] = {key: response[key] for key in ('ok', 'code', 'msg', 'data')}
                                slot['ready'].set()
                        else:
                            trace(settings, 'late_response', response)
            else:
                stopped.wait(.01)
    finally:
        stopped.set()
        with lock:
            for slot in pending.values():
                slot['response'] = dict(ok=False, code='RUN_CLOSED', msg='Dora bridge stopped', data=None)
                slot['ready'].set()
        server.shutdown()
        server.server_close()
        thread.join(timeout=1)
        trace(settings, 'stopped')


if __name__ == '__main__':
    main()

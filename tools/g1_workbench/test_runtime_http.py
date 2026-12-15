"""Finite ephemeral HTTP fixtures: framing, keepalive and disconnect isolation."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import http.client
from http.server import ThreadingHTTPServer
import json
import socket
import threading
from types import SimpleNamespace
import unittest
from runtime import http_handler


class HttpConnections(unittest.TestCase):
    def test_scoped_state_camera_and_command_resolve_the_same_owner(self):
        from types import SimpleNamespace
        rl=SimpleNamespace(lock=threading.Lock(),snapshot={'workspace':'rl'},images={'head':b'rl-head'})
        rl.request=lambda op,p:dict(operation=op,workspace='rl',**p)
        class Sessions:
            def resolve(self,role):
                if role!='rl':raise ValueError('Unknown business workspace')
                return rl
        self.runtime.workspace_sessions=Sessions()
        with self.connection() as c:
            c.request('GET','/api/workspaces/rl/state');response=c.getresponse()
            self.assertEqual(json.loads(response.read()),{'workspace':'rl'})
            c.request('GET','/api/workspaces/rl/frame/head');response=c.getresponse()
            self.assertEqual(response.read(),b'rl-head')
            c.request('GET','/api/state');response=c.getresponse()
            self.assertEqual(json.loads(response.read()),{'phase':'paused'})
            c.request('POST','/api/workspaces/rl/view',json.dumps({'azimuth':20}),{'Content-Type':'application/json'})
            response=c.getresponse();value=json.loads(response.read())
            self.assertEqual(value,dict(operation='view',workspace='rl',azimuth=20))
            c.request('GET','/api/workspaces/unknown/state');response=c.getresponse()
            self.assertEqual(response.status,404);response.read()
    def setUp(self):
        self.runtime=SimpleNamespace(lock=threading.Lock(),snapshot={'phase':'paused'},images={'overview':b'png-bytes'})
        self.runtime.request=lambda op,p:dict(operation=op,**p)
        handler=http_handler(lambda:self.runtime);handler.log_message=lambda *_:None
        self.server=ThreadingHTTPServer(('127.0.0.1',0),handler)
        self.thread=threading.Thread(target=self.server.serve_forever,daemon=True);self.thread.start()
        self.port=self.server.server_address[1]
    def tearDown(self):
        self.server.shutdown();self.server.server_close();self.thread.join()
    def connection(self):return closing(http.client.HTTPConnection('127.0.0.1',self.port,timeout=2))

    def test_state_conditional_response_has_no_body_and_changes_with_publication(self):
        self.runtime.snapshot_etag='"state-1-1"'
        with self.connection() as c:
            c.request('GET','/api/state');r=c.getresponse()
            tag=r.getheader('ETag');self.assertEqual(tag,'"state-1-1"');self.assertEqual(json.loads(r.read())['phase'],'paused')
            sock=c.sock
            c.request('GET','/api/state',headers={'If-None-Match':tag});r=c.getresponse()
            self.assertEqual(r.status,304);self.assertEqual(r.read(),b'');self.assertIs(c.sock,sock)
            self.runtime.snapshot={'phase':'running'};self.runtime.snapshot_etag='"state-1-2"'
            c.request('GET','/api/state',headers={'If-None-Match':tag});r=c.getresponse()
            self.assertEqual(r.status,200);self.assertEqual(r.getheader('ETag'),'"state-1-2"')
            self.assertEqual(json.loads(r.read())['phase'],'running')

    def test_conditional_overview_wait_wakes_for_new_frame_and_invalidation(self):
        import numpy as np
        from display_frame import OverviewFrame
        entered=threading.Event()
        class ObservedCondition(threading.Condition):
            def wait(self,timeout=None):entered.set();return super().wait(timeout)
        self.runtime.frame_ready=ObservedCondition(self.runtime.lock)
        first=OverviewFrame(np.zeros((3,4,3),np.uint8));second=OverviewFrame(np.ones((3,4,3),np.uint8))
        self.runtime.images['overview']=first
        def fetch(tag):
            with self.connection() as c:
                c.request('GET','/api/frame/overview-rgb',headers={'If-None-Match':tag,'X-G1-Wait-Ms':'250'})
                r=c.getresponse();return r.status,r.read()
        with ThreadPoolExecutor(1) as worker:
            pending=worker.submit(fetch,first.etag);self.assertTrue(entered.wait(1))
            with self.runtime.frame_ready:
                self.runtime.images['overview']=second;self.runtime.frame_ready.notify_all()
            self.assertEqual(pending.result(1),(200,second.raw))
            entered.clear();pending=worker.submit(fetch,second.etag);self.assertTrue(entered.wait(1))
            with self.runtime.frame_ready:
                self.runtime.images.clear();self.runtime.frame_ready.notify_all()
            self.assertEqual(pending.result(1)[0],404)

    def test_conditional_overview_wait_is_bounded_and_invalid_values_are_rejected(self):
        import time,numpy as np
        from display_frame import OverviewFrame
        self.runtime.frame_ready=threading.Condition(self.runtime.lock)
        frame=OverviewFrame(np.zeros((3,4,3),np.uint8));self.runtime.images['overview']=frame
        with self.connection() as c:
            started=time.monotonic();c.request('GET','/api/frame/overview-rgb',headers={'If-None-Match':frame.etag,'X-G1-Wait-Ms':'25'})
            r=c.getresponse();self.assertEqual(r.status,304);self.assertEqual(r.read(),b'')
            self.assertLess(time.monotonic()-started,1)
            for value in ('-1','251','not-a-number'):
                c.request('GET','/api/frame/overview-rgb',headers={'X-G1-Wait-Ms':value})
                r=c.getresponse();self.assertEqual(r.status,400);r.read()

    def test_state_png_and_post_share_one_connection(self):
        with self.connection() as c:
            c.connect();local=c.sock.getsockname();sock=c.sock
            for _ in range(10):
                c.request('GET','/api/state');r=c.getresponse();self.assertEqual(r.version,11)
                self.assertEqual(json.loads(r.read())['phase'],'paused')
                c.request('GET','/api/frame/overview');r=c.getresponse();self.assertEqual(r.read(),b'png-bytes')
                c.request('POST','/api/view',json.dumps({'azimuth':3}),{'Content-Type':'application/json'})
                r=c.getresponse();self.assertEqual(json.loads(r.read())['operation'],'view')
                self.assertIs(c.sock,sock);self.assertEqual(c.sock.getsockname(),local)

    def test_raw_overview_and_legacy_png_share_exact_pixels_on_persistent_connection(self):
        import io
        import numpy as np
        from PIL import Image
        from display_frame import OverviewFrame
        pixels=np.array([[[255,0,0],[0,255,0]],[[0,0,255],[12,34,56]]],np.uint8)
        frame=OverviewFrame(pixels);self.runtime.images['overview']=frame
        self.runtime.snapshot_wire=b'{"phase":"paused","preview_transport":{"overview_rgb":1}}'
        with self.connection() as c:
            c.request('GET','/api/state');self.assertEqual(c.getresponse().read(),self.runtime.snapshot_wire)
            c.request('GET','/api/frame/overview-rgb');response=c.getresponse()
            self.assertEqual(response.getheader('Content-Type'),'application/octet-stream')
            etag=response.getheader('ETag');self.assertTrue(etag)
            self.assertEqual(response.read(),frame.raw);self.assertIsNone(frame._png)
            sock=c.sock
            c.request('GET','/api/frame/overview-rgb',headers={'If-None-Match':etag});response=c.getresponse()
            self.assertEqual(response.status,304);self.assertEqual(response.read(),b'')
            self.assertIsNone(response.getheader('Content-Length'));self.assertIs(c.sock,sock)
            c.request('GET','/api/frame/overview');response=c.getresponse()
            self.assertEqual(response.getheader('Content-Type'),'image/png')
            np.testing.assert_array_equal(np.array(Image.open(io.BytesIO(response.read()))),pixels)
            changed=OverviewFrame(pixels[:,::-1]);self.runtime.images['overview']=changed
            c.request('GET','/api/frame/overview-rgb',headers={'If-None-Match':etag});response=c.getresponse()
            self.assertEqual(response.status,200);self.assertNotEqual(response.getheader('ETag'),etag)
            self.assertEqual(response.read(),changed.raw);self.assertIs(c.sock,sock)
            c.request('GET','/api/frame/head-rgba');self.assertEqual(c.getresponse().status,404)

    def test_dora_runtime_client_reuses_connection_and_keeps_post_errors(self):
        from dora_task_node import RuntimeClient
        client=RuntimeClient(f'http://127.0.0.1:{self.port}/api')
        try:
            client.call('state');sock=client.connection.sock
            for _ in range(10):
                self.assertEqual(client.call('view',{'azimuth':3})['operation'],'view')
                self.assertEqual(client.call('state')['phase'],'paused')
                self.assertIs(client.connection.sock,sock)
            calls=[]
            def fail(op,p):calls.append(op);raise ValueError('rejected operation')
            self.runtime.request=fail
            with self.assertRaisesRegex(ValueError,'rejected operation'):client.call('view',{})
            self.assertEqual(calls,['view'])
            self.assertEqual(client.call('state')['phase'],'paused')
        finally:client.close()

    def test_rejected_unread_body_closes_stream_and_next_client_works(self):
        with self.connection() as c:
            c.request('POST','/api/view','{}',{'Content-Type':'text/plain'})
            r=c.getresponse();self.assertEqual(r.status,400);self.assertEqual(r.getheader('Connection'),'close');r.read()
            self.assertIsNone(c.sock)
            c.request('GET','/api/state');r=c.getresponse();self.assertEqual(r.status,200);r.read()
        with self.connection() as c:
            c.request('POST','/api/view','{}',{'Content-Type':'application/json','Origin':'https://untrusted'})
            r=c.getresponse();self.assertEqual(r.status,403);self.assertEqual(r.getheader('Connection'),'close');r.read()

    def test_concurrent_clients_do_not_mix_responses(self):
        def client(number):
            with self.connection() as c:
                for _ in range(8):
                    c.request('POST','/api/view',json.dumps({'client':number}),{'Content-Type':'application/json'})
                    r=c.getresponse();self.assertEqual(json.loads(r.read())['client'],number)
        with ThreadPoolExecutor(6) as pool:list(pool.map(client,range(6)))

    def test_disconnect_and_invalid_framing_do_not_break_server(self):
        self.runtime.images['large']=b'x'*(2*1024*1024)
        with socket.create_connection(('127.0.0.1',self.port),timeout=2) as s:
            s.sendall(f'GET /api/frame/large HTTP/1.1\r\nHost: 127.0.0.1:{self.port}\r\n\r\n'.encode())
        with self.connection() as c:
            c.request('POST','/api/view','{}',{'Content-Type':'application/json','Transfer-Encoding':'chunked'})
            r=c.getresponse();self.assertEqual(r.status,400);self.assertEqual(r.getheader('Connection'),'close');r.read()
            c.request('GET','/api/frame/overview');self.assertEqual(c.getresponse().read(),b'png-bytes')


if __name__=='__main__':unittest.main()

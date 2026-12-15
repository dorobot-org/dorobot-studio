"""Finite test provider. Native modes request only explicitly leased actions."""
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler
import json
import hashlib
from pathlib import Path
import sys
import time

jobs={};events=[]
def native_request(job):
    return dict(request_id='native-1',operation='move_end_effector' if job['mode'] in ('native_move','observation_move') else 'home',
        arguments={'side':'left','translation':[.01,0,0],'rotation':[0,0,0]} if job['mode'] in ('native_move','observation_move') else {},token=job['token'])
def observation_request(job):return dict(request_id='observation-'+str(job['observations']+1),token=job['token'])
def audit(body):
    value=json.loads(json.dumps(body))
    for item in value.get('inputs',[]):
        payload=item.get('payload',{})
        if item.get('source',{}).get('kind')=='camera_rgb':
            item['payload_sha256']=hashlib.sha256(json.dumps(payload,sort_keys=True).encode()).hexdigest()
            item['payload']={k:v for k,v in payload.items() if k not in ('base64','data')}
    return value
class Handler(BaseHTTPRequestHandler):
    def log_message(self,*args):pass
    def send(self,value,status=200):
        body=json.dumps(value).encode();self.send_response(status);self.send_header('Content-Length',str(len(body)));self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(body)
    def do_GET(self):
        from urllib.parse import urlsplit,parse_qs
        path=urlsplit(self.path)
        if path.path=='/health':return self.send({'schema':'dorobot.external-operator.v1','ready':True})
        if path.path=='/badhealth/health':return self.send({'schema':'other','ready':True})
        if path.path=='/fixture/slow':
            for byte in b'HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}':
                try:self.connection.sendall(bytes([byte]));time.sleep(.05)
                except OSError:break
            return
        if path.path=='/status':
            run_id=parse_qs(path.query)['run_id'][0];job=jobs[run_id];job['polls']+=1
            if job['mode']=='bad_id':return self.send({'run_id':'stale-previous-run','phase':'completed','result':{'answer':999}})
            if job['mode']=='fail':return self.send({'run_id':run_id,'phase':'failed','error':'fixture failed'})
            if job['mode']=='bad_result':return self.send({'run_id':run_id,'phase':'completed','result':{'answer':'not an integer'}})
            if job['mode']=='observation_move' and job['phase']=='running':
                if job['observations']==0:return self.send({'run_id':run_id,'phase':'running','observation_request':observation_request(job)})
                if job['native_completed']<2:return self.send({'run_id':run_id,'phase':'running','native_request':native_request(job)})
                if job['observations']<2:return self.send({'run_id':run_id,'phase':'running','observation_request':observation_request(job)})
                job['phase']='completed'
            if job['mode']=='native_move' and job['phase']=='running':
                if job['native_completed']<2:return self.send({'run_id':run_id,'phase':'running','native_request':native_request(job)})
                job['phase']='completed'
            if job['phase']=='running' and job['mode'] not in ('timeout','cancel_unconfirmed','native_move','observation_move') and job['polls']>=2:job['phase']='completed'
            return self.send({'run_id':run_id,'phase':job['phase'],'result':{'answer':job['count']+1}})
        if path.path=='/fixture/events':return self.send({'events':events})
        self.send({'error':'unknown path'},404)
    def do_POST(self):
        body=json.loads(self.rfile.read(int(self.headers['Content-Length'])));events.append({'path':self.path,'body':audit(body)})
        if self.path in ('/load','/unload'):return self.send({'operation_id':body['operation_id'],'phase':'ready' if self.path=='/load' else 'unloaded'})
        if self.path=='/run':
            jobs[body['run_id']]={'phase':'running','mode':body['arguments']['mode'],'count':body['arguments']['count'],'polls':0,'native_completed':0,'observations':0,'token':body.get('control',{}).get('token')}
            reply={'run_id':body['run_id'],'phase':'running'}
            if body['arguments']['mode'] in ('native','native_move'):reply['native_request']=native_request(jobs[body['run_id']])
            if body['arguments']['mode']=='observation_move':reply['observation_request']=observation_request(jobs[body['run_id']])
            return self.send(reply)
        if self.path=='/native-result':
            if body['phase']=='completed':jobs[body['run_id']]['native_completed']+=1
            return self.send({'run_id':body['run_id'],'phase':'running'})
        if self.path=='/observation-result':
            if body['phase']=='completed':jobs[body['run_id']]['observations']+=1
            return self.send({'run_id':body['run_id'],'phase':'running'})
        if self.path=='/cancel':
            job=jobs[body['run_id']]
            if job['mode']=='cancel_unconfirmed':return self.send({'run_id':body['run_id'],'phase':'running'})
            job['phase']='cancelled';return self.send({'run_id':body['run_id'],'phase':'cancelled'})
        if self.path=='/fixture/allow-cancel':jobs[body['run_id']]['mode']='timeout';return self.send({'ok':True})
        self.send({'error':'unknown path'},404)

server=ThreadingHTTPServer(('127.0.0.1',0),Handler)
ready=Path(sys.argv[1]);temporary=ready.with_suffix('.pending');temporary.write_text('http://127.0.0.1:'+str(server.server_port),encoding='utf-8');temporary.replace(ready)
server.serve_forever()

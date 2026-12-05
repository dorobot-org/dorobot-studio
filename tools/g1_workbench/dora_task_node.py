"""Dora JSON request/result adapter for the existing loopback G1 runtime.

Transport API: https://dora-rs.ai/dora/languages/python
No simulator, model loader, package importer or LLM provider lives in this node.
"""
import argparse
import http.client
import json
from pathlib import Path
import time
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler

ROOT=Path(__file__).resolve().parents[2]
OPERATIONS=frozenset(('catalog','native/execute','module/load','module/run','module/pause','module/unload'))
MAX_REQUEST_BYTES=65536


class NoRedirect(HTTPRedirectHandler):
    """Shared by the configurable orchestration provider client."""
    def redirect_request(self,*args,**kwargs):return None


class RuntimeClient:
    def __init__(self,url='http://127.0.0.1:4781/api',timeout=20):
        parsed=urlsplit(url)
        if (parsed.scheme!='http' or parsed.hostname not in ('127.0.0.1','localhost')
                or parsed.username or parsed.password or parsed.query or parsed.fragment
                or parsed.path.rstrip('/')!='/api'):
            raise ValueError('Runtime URL must be http://127.0.0.1:<port>/api or localhost; redirects/proxies are disabled')
        self.url=url.rstrip('/');self.timeout=timeout
        self.connection=http.client.HTTPConnection(parsed.hostname,parsed.port or 80,timeout=timeout)

    def close(self):self.connection.close()

    def call(self,operation,arguments=None):
        data=None if arguments is None else json.dumps(arguments,allow_nan=False).encode('utf-8')
        if data is not None and len(data)>MAX_REQUEST_BYTES:raise ValueError('Runtime request exceeds 65536 bytes')
        # Direct loopback connection: no proxy/redirect behavior. Only reads may
        # retry once after an idle connection closes; never repeat a POST.
        for attempt in range(2 if data is None else 1):
            try:
                self.connection.request('GET' if data is None else 'POST','/api/'+operation,body=data,headers={'Content-Type':'application/json'})
                response=self.connection.getresponse()
                length=response.getheader('Content-Length')
                if length is None or not length.isdigit() or int(length)>8*1024*1024:raise ValueError('Runtime response needs bounded Content-Length')
                body=response.read(int(length)+1)
                if len(body)!=int(length):raise ValueError('Runtime response was truncated')
                if response.status!=200:raise ValueError(f'Runtime rejected request (HTTP {response.status}): '+body[:65536].decode('utf-8',errors='replace'))
                value=json.loads(body);break
            except (OSError,http.client.HTTPException):
                self.close()
                if data is not None or attempt:raise
            except Exception:
                self.close();raise
        if not isinstance(value,dict):raise ValueError('Runtime returned a non-object response')
        if 'error' in value and operation!='state':raise ValueError(str(value['error']))
        return value


def decode_payload(array):
    import pyarrow as pa
    if not isinstance(array,pa.Array) or not pa.types.is_string(array.type) or len(array)!=1:
        raise ValueError('Expected exactly one JSON string in an Arrow string[1] array')
    text=array[0].as_py()
    if not isinstance(text,str) or len(text.encode('utf-8'))>MAX_REQUEST_BYTES:
        raise ValueError('Request must be one non-null JSON string of at most 65536 bytes')
    def invalid(value):raise ValueError(f'Nonfinite JSON number: {value}')
    return json.loads(text,parse_constant=invalid)


class Adapter:
    def __init__(self,client,audit):
        self.client=client;self.audit=Path(audit)
        self.audit.parent.mkdir(parents=True,exist_ok=True)

    def record(self,value):
        with self.audit.open('a',encoding='utf-8') as stream:
            stream.write(json.dumps(dict(time=time.time(),**value),ensure_ascii=False,allow_nan=False)+'\n')
            stream.flush()

    def handle(self,request,metadata_id=None):
        request_id=request.get('request_id') if isinstance(request,dict) else None
        response=dict(request_id=request_id,status='error')
        try:
            if not isinstance(request,dict):raise ValueError('Request must be a JSON object')
            if not isinstance(request_id,str) or not request_id or len(request_id)>128:raise ValueError('request_id must be a nonempty string of at most 128 characters')
            if metadata_id is not None and metadata_id!=request_id:raise ValueError('Metadata request_id does not match the JSON request_id')
            if set(request)-{'request_id','operation','arguments'}:raise ValueError('Unknown request fields')
            operation=request.get('operation');arguments=request.get('arguments',{})
            if not isinstance(operation,str) or not isinstance(arguments,dict):raise ValueError('operation must be a string and arguments must be an object')
            if len(json.dumps(request,allow_nan=False).encode('utf-8'))>MAX_REQUEST_BYTES:raise ValueError('Request exceeds 65536 bytes')
            # Persist intent before an HTTP operation. Never retry an uncertain
            # mutation after a timeout: the runtime may already have accepted it.
            self.record(dict(event='request',request=request))
            if operation not in OPERATIONS:
                response.update(status='idle',result=dict(executed=False,reason='Unknown or disallowed operation; no action was executed',operation=operation))
            elif operation=='catalog':
                if arguments:raise ValueError('catalog takes no arguments')
                state=self.client.call('state')
                response.update(status='ok',result=dict(native_operations=state.get('native_operations',[]),modules=state.get('modules',[]),
                    module_session=state.get('module_session'),module_operation=state.get('module_operation'),native_operation=state.get('native_operation')))
            else:
                response.update(status='ok',result=self.client.call(operation,arguments))
        except Exception as error:
            response.update(status='error',error=str(error))
        self.record(dict(event='response',response=response))
        return response

    def process(self,array,metadata=None):
        request_id=(metadata or {}).get('request_id')
        try:return self.handle(decode_payload(array),request_id)
        except (ValueError,TypeError,json.JSONDecodeError) as error:
            response=dict(request_id=request_id if isinstance(request_id,str) else None,status='error',error=str(error))
            self.record(dict(event='response',response=response));return response


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--runtime-url',default='http://127.0.0.1:4781/api')
    parser.add_argument('--audit',type=Path,default=ROOT/'tmp/g1-workbench/dora-adapter/audit.jsonl')
    args=parser.parse_args()
    import pyarrow as pa
    from dora import Node
    adapter=Adapter(RuntimeClient(args.runtime_url),args.audit);node=Node()
    for event in node:
        if event['type']=='INPUT' and event['id']=='request':
            response=adapter.process(event['value'],event.get('metadata'))
            metadata={'request_id':response['request_id']} if isinstance(response['request_id'],str) else {}
            node.send_output('result',pa.array([json.dumps(response,ensure_ascii=False,allow_nan=False)],type=pa.string()),metadata)
        elif event['type']=='ERROR':raise RuntimeError(f'Dora event error: {event}')
        elif event['type']=='STOP' or (event['type']=='INPUT_CLOSED' and event['id']=='request'):break


if __name__=='__main__':main()

"""Generate/run a finite three-node Dora request -> adapter -> verifier probe.

This uses deterministic requests, not a live LLM. No simulator is started here.
"""
import argparse
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import time
import uuid
from dora_task_node import ROOT,RuntimeClient,decode_payload


def write_json(path,value):
    path.write_text(json.dumps(value,indent=2,ensure_ascii=False,allow_nan=False)+'\n',encoding='utf-8')


def requests(read_only=False):
    values=[]
    for index in range(10):
        operation='catalog' if read_only or index%2==0 else 'native/execute'
        arguments={} if operation=='catalog' else {'operation':'pause','arguments':{}}
        if index==9:operation='unknown-probe-command';arguments={}
        values.append(dict(request_id=f'probe-{index:02d}',operation=operation,arguments=arguments))
    return values


def source(out):
    import pyarrow as pa
    from dora import Node
    node=Node()
    for request in json.loads((out/'requests.json').read_text(encoding='utf-8')):
        node.send_output('request',pa.array([json.dumps(request)],type=pa.string()),{'request_id':request['request_id']})
        time.sleep(.05)
    # The finite source stays alive until its receiver has counted every result.
    # In Dora 1.0.1, exiting a fast source can close a direct transport while
    # requests are still buffered downstream. This file is probe-local evidence,
    # not a second production transport or an acknowledgement of robot success.
    deadline=time.monotonic()+60
    while time.monotonic()<deadline:
        try:
            report=json.loads((out/'report.json').read_text(encoding='utf-8'))
            if not report['valid']:raise RuntimeError('Dora result verification failed')
            return
        except (FileNotFoundError,json.JSONDecodeError):time.sleep(.02)
    raise TimeoutError('Verifier did not account for all ten requests before the probe deadline')


def verifier(out):
    from dora import Node
    node=Node();responses=[];errors=[]
    expected=json.loads((out/'requests.json').read_text(encoding='utf-8'))
    for event in node:
        if event['type']=='INPUT' and event['id']=='result':
            response=decode_payload(event['value'])
            if event.get('metadata',{}).get('request_id')!=response.get('request_id'):errors.append('Lost request_id metadata')
            responses.append(response);write_json(out/'responses.json',responses)
            if len(responses)>=len(expected):break
        elif event['type']=='ERROR':errors.append(str(event));break
        elif event['type']=='STOP' or (event['type']=='INPUT_CLOSED' and event['id']=='result'):break
    actual={response.get('request_id'):response for response in responses}
    if len(responses)!=len(expected) or len(actual)!=len(expected):errors.append('Missing or duplicate results')
    for request in expected:
        response=actual.get(request['request_id'],{})
        wanted='idle' if request['operation']=='unknown-probe-command' else 'ok'
        if response.get('status')!=wanted:errors.append(f'{request["request_id"]}: expected {wanted}, got {response}')
        if wanted=='idle' and response.get('result',{}).get('executed') is not False:errors.append('Unknown operation was not explicitly idle')
    report=dict(valid=not errors,requests=len(expected),responses=len(responses),errors=errors,
                scope='Real Dora channel and loopback runtime API; deterministic requests, no live LLM')
    write_json(out/'report.json',report)
    if errors:raise RuntimeError(str(errors))


def generate(out,url,read_only):
    import yaml
    RuntimeClient(url) # Validate before writing a graph that can issue commands.
    out.mkdir(parents=True,exist_ok=False)
    write_json(out/'requests.json',requests(read_only))
    # Dora parses YAML args with shell-style quoting on every platform, including
    # Windows. Win32 list2cmdline leaves unquoted backslashes that Dora consumes.
    def argv(parts):return shlex.join(parts)
    script=str(Path(__file__).resolve());adapter=str(Path(__file__).with_name('dora_task_node.py').resolve())
    nodes=[
        dict(id='request',path=sys.executable,args=argv([script,'--role','request','--output',str(out)]),outputs=['request']),
        dict(id='adapter',path=sys.executable,args=argv([adapter,'--runtime-url',url,'--audit',str(out/'audit.jsonl')]),
             inputs={'request':{'source':'request/request','queue_size':64}},outputs=['result']),
        dict(id='verifier',path=sys.executable,args=argv([script,'--role','verifier','--output',str(out)]),
             inputs={'result':{'source':'adapter/result','queue_size':64}}),
    ]
    (out/'dataflow.yml').write_text(yaml.safe_dump({'nodes':nodes},sort_keys=False),encoding='utf-8')
    write_json(out/'probe-config.json',dict(runtime_url=url,read_only=read_only,python=sys.executable))
    return out/'dataflow.yml'


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--role',choices=['request','verifier'])
    parser.add_argument('--output',type=Path)
    parser.add_argument('--runtime-url',default='http://127.0.0.1:4781/api')
    parser.add_argument('--read-only',action='store_true',help='Nine catalogue reads and one unknown command; compatible with pre-module runtimes')
    parser.add_argument('--run',action='store_true',help='Run the finite dataflow now; no background daemon is started')
    parser.add_argument('--dora',type=Path,help='Dora CLI managed by mise; defaults to dora on PATH')
    args=parser.parse_args()
    if args.role:
        if not args.output:parser.error('--role requires --output')
        return source(args.output) if args.role=='request' else verifier(args.output)
    out=(args.output or ROOT/'tmp/g1-workbench/dora-probes'/(time.strftime('%Y%m%d-%H%M%S')+'-'+uuid.uuid4().hex[:6])).resolve()
    if not out.is_relative_to(ROOT/'tmp'):raise ValueError('Probe output must stay under this project tmp directory')
    graph=generate(out,args.runtime_url,args.read_only)
    print(f'Dora probe graph: {graph}',flush=True)
    if not args.run:return 0
    cli=str(args.dora.resolve()) if args.dora else shutil.which('dora')
    if not cli:raise ValueError('Dora CLI missing; activate github:dora-rs/dora version 1.0.1 with mise')
    from processes import terminate_owned
    env=os.environ.copy();env['PATH']=str(Path(sys.executable).parent)+os.pathsep+env.get('PATH','')
    temporary=out/'temp';temporary.mkdir();env.update(TEMP=str(temporary),TMP=str(temporary),TMPDIR=str(temporary))
    with (out/'dora.log').open('wb') as log:
        process=subprocess.Popen([cli,'run',str(graph),'--stop-after','75s'],cwd=out,env=env,stdin=subprocess.DEVNULL,stdout=log,stderr=subprocess.STDOUT,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0,start_new_session=os.name!='nt')
        try:code=process.wait(timeout=90)
        except subprocess.TimeoutExpired:
            terminate_owned(process);write_json(out/'run.json',dict(status='failed',error='Dora probe timed out after 90 seconds'));raise
        finally:
            if process.poll() is None:terminate_owned(process)
    report_path=out/'report.json';report=json.loads(report_path.read_text(encoding='utf-8')) if report_path.exists() else {}
    valid=code==0 and report.get('valid') is True
    write_json(out/'run.json',dict(status='completed' if valid else 'failed',exit_code=code,report=report))
    print(json.dumps(dict(valid=valid,output=str(out),exit_code=code)),flush=True)
    return 0 if valid else 1


if __name__=='__main__':raise SystemExit(main())

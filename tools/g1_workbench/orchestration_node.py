"""Finite Dora source -> sequential executor -> reporter, with measured completion.

Only the approved plan enters this graph. Provider requests never run here.
"""
import argparse
import json
from pathlib import Path
import time
from dataset import atomic_json
from dora_task_node import RuntimeClient,decode_payload
from orchestration_contract import dispatch_request


class Cancelled(Exception):pass


def cancelled(directory):return (Path(directory)/'cancel.json').exists()


def completion(step,before,ack,state):
    """None means still pending. Return a measured result, or raise on failure."""
    if state.get('phase')=='failed':raise ValueError('Runtime failed during execution: '+str(state.get('error')))
    if state.get('pid')!=before.get('pid'):raise ValueError('Runtime restarted during execution')
    # A POST acknowledgement and an older published snapshot are not completion.
    if state.get('control_revision',0)<=before.get('control_revision',0):return None
    if step['kind']=='operator':
        operation=state.get('operator_operation') or {};session=state.get('operator_session') or {}
        if step['operation'] in ('load','unload'):
            if operation.get('operation_id')!=ack.get('operation_id'):return None
            if operation.get('phase')=='failed':raise ValueError(operation.get('error') or 'External operator lifecycle failed')
            if operation.get('phase')!='completed':return None
            if step['operation']=='unload':
                return dict(phase='completed',unloaded=True,operation_id=ack['operation_id']) if not session.get('loaded') else None
            return session if session.get('id')==step['operator_id'] and session.get('phase')=='ready' and session.get('loaded') else None
        if not ack.get('run_id') or session.get('run_id')!=ack['run_id'] or session.get('id')!=step['operator_id']:return None
        if session.get('phase')=='failed':raise ValueError(session.get('error') or 'External operator failed; inspect its report and cancellation status')
        terminal=('cancelled','completed') if step['operation']=='cancel' else ('completed',)
        if session.get('phase')=='cancelled' and step['operation']=='run':raise ValueError('External operator was cancelled before completion')
        return session if session.get('phase') in terminal and not session.get('control_owned') else None
    if step['kind']=='native':
        op=step['operation']
        if op in ('home','pause'):
            return dict(phase='completed',runtime_phase=state.get('phase')) if state.get('phase')=='paused' else None
        expected=(ack.get('operation') or before.get('native_operation') or {}).get('id')
        motion=state.get('native_operation') or {}
        if not expected or motion.get('id')!=expected:return None
        if motion.get('phase') in ('failed','cancelled'):raise ValueError(motion.get('message') or 'Native motion failed')
        return motion if motion.get('phase')=='completed' else None
    op=step['operation'];session=state.get('module_session');operation=state.get('module_operation') or {}
    if op=='load':
        if operation.get('id')!=ack.get('operation_id'):return None
        if operation.get('phase')=='failed':raise ValueError(operation.get('error') or 'Module load failed')
    if op=='unload':return dict(phase='completed',unloaded=True) if session is None else None
    if not session or session.get('id')!=step['module_id']:return None
    if session.get('phase')=='failed':raise ValueError(session.get('error') or 'Module execution failed')
    target={'load':'ready','run':'completed','pause':'paused'}[op]
    if session.get('phase')==target:
        return dict(session,completion_semantics='Execution lifecycle ended; task success is only what the result explicitly reports')
    return None


def execute_sequence(approved,client,directory,emit,*,clock=time.monotonic,sleep=time.sleep):
    """Injectable loop used both by the real Dora node and deterministic failure tests."""
    results=[]
    def check():
        if cancelled(directory):raise Cancelled('Execution cancelled; no later step was dispatched')
    phase='completed';error=None
    try:
        for index,step in enumerate(approved['plan']['steps']):
            check();before=client.call('state');dispatch_request(step,before);check()
            row=dict(index=index,phase='running',operation=step['kind']+'/'+step['operation'],started=time.time(),message='Waiting for measured completion')
            results.append(row);emit(dict(phase='executing',steps=results))
            deadline=clock()+step['timeout_seconds']
            ack=client.call('orchestration/dispatch',dict(id=approved['id'],token=approved['token'],index=index))
            row['acknowledgement']=ack
            while True:
                check()
                if clock()>=deadline:raise TimeoutError('Step timed out before measured completion')
                measured=completion(step,before,ack,client.call('state'))
                if measured is not None:break
                sleep(.05)
            check()
            message='Measured native action completion confirmed'
            if step['kind']=='module':
                message='Module lifecycle state confirmed; this does not certify task goal success'
                if (measured.get('result') or {}).get('reason')=='Configured time budget ended':
                    message='Configured execution time ended; task goal success has not been evaluated'
            elif step['kind']=='operator':message='External operator lifecycle confirmed; native actions require a registered control lease and measured completion'
            row.update(phase='completed',completed=time.time(),result=measured,message=message)
            emit(dict(phase='executing',steps=results))
    except Cancelled as failure:phase='cancelled';error=str(failure)
    except Exception as failure:phase='failed';error=str(failure)
    if phase!='completed' and results and results[-1]['phase']=='running':results[-1].update(phase=phase,error=error)
    report=dict(schema='dorobot.execution-report.v1',id=approved['id'],phase=phase,steps=results,error=error,
                completed=time.time(),transport='Dora 1.0.1 nodes',message='Requested operation lifecycles completed; consult step results for task outcomes' if phase=='completed' else error)
    emit(report);return report


def main():
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--role',choices=('source','executor','reporter'),required=True)
    parser.add_argument('--directory',type=Path,required=True);parser.add_argument('--runtime-url',required=True)
    args=parser.parse_args();directory=args.directory
    from dora import Node
    import pyarrow as pa
    node=Node()
    def send(port,value):node.send_output(port,pa.array([json.dumps(value,ensure_ascii=False,allow_nan=False)],type=pa.string()),{'request_id':value.get('id','progress')})
    if args.role=='source':
        approved=json.loads((directory/'approved.json').read_text(encoding='utf-8'));send('plan',approved)
        until=time.monotonic()+sum(s['timeout_seconds'] for s in approved['plan']['steps'])+45
        while not (directory/'execution.json').exists() and time.monotonic()<until:time.sleep(.05)
        if not (directory/'execution.json').exists():raise TimeoutError('Dora reporter did not finish')
    elif args.role=='executor':
        for event in node:
            if event['type']=='INPUT' and event['id']=='plan':
                approved=decode_payload(event['value'])
                execute_sequence(approved,RuntimeClient(args.runtime_url,timeout=18),directory,lambda report:send('result',dict(report,id=approved['id'])))
                deadline=time.monotonic()+5
                while not (directory/'execution.json').exists() and time.monotonic()<deadline:time.sleep(.02)
                break
            if event['type']=='ERROR':raise RuntimeError(str(event))
    else:
        for event in node:
            if event['type']=='INPUT' and event['id']=='result':
                report=decode_payload(event['value']);atomic_json(directory/'progress.json',report)
                if report['phase'] in ('completed','failed','cancelled'):
                    atomic_json(directory/'execution.json',report);break
            if event['type']=='ERROR':raise RuntimeError(str(event))


if __name__=='__main__':main()

"""Real subprocess + HTTP lifecycle regression; all evidence stays in project tmp."""
import json
import hashlib
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch
import external_operators as implementation
from external_operators import ExternalOperators, validate_arguments, _http

HERE=Path(__file__).resolve().parent
WORK=HERE.parents[1]/'tmp'/'g1-workbench'/'external-operator-tests'

class Runtime:
    def __init__(self,root):self.root=root;self.owner=threading.get_ident();self.revoked=[];self.native_requests=[];self.sequence=0;self.sources=[]
    def capture_operator_inputs(self,sources):
        assert threading.get_ident()==self.owner,'capture must happen on the physics owner'
        return [dict(source=source,captured_at=time.time(),sim_time=.5,payload={'positions':[1,2,3]} if source['kind']=='robot_state' else {'encoding':'png/base64','data':'dGVzdA=='}) for source in sources]
    def grant_operator_control(self,entry,run_id):
        assert threading.get_ident()==self.owner
        self.sources=entry['input_sources']
        return dict(run_id=run_id,token='fixture-private-token',capabilities=entry['native_capabilities'],transport='poll-native-v1',observation=dict(transport='poll-observation-v1',max_hz=2,sources=self.sources))
    def revoke_operator_control(self,run_id):
        assert threading.get_ident()==self.owner
        self.revoked.append(run_id)
    def request(self,operation,payload):
        self.native_requests.append((operation,payload))
        if operation=='operator/native/revoke':
            self.revoked.append(payload['run_id']);return dict(request_id=payload['request_id'],phase='cancelled')
        if operation=='operator/observe':
            if payload['run_id'] in self.revoked:raise ValueError('Run lease has been revoked')
            self.sequence+=1
            inputs=[dict(source=source,captured_at=time.time(),sim_time=self.sequence*.5,payload={'positions':[self.sequence,2,3]} if source['kind']=='robot_state' else {'encoding':'png/base64','data':'frame-'+str(self.sequence)}) for source in self.sources]
            return dict(request_id=payload['request_id'],phase='completed',sequence=self.sequence,captured_at=time.time(),consistency='fixture-owner-snapshot',inputs=inputs)
        return dict(request_id=payload['request_id'],phase='completed',result={'fixture':'native acknowledged'})

class OperatorsTest(unittest.TestCase):
    def setUp(self):
        WORK.mkdir(parents=True,exist_ok=True);self.tmp=tempfile.TemporaryDirectory(dir=WORK);self.addCleanup(self.tmp.cleanup);self.root=Path(self.tmp.name)
        ready=self.root/'endpoint.txt'
        self.process=subprocess.Popen([sys.executable,str(HERE/'fixtures'/'external_operator.py'),str(ready)],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
        self.addCleanup(self.stop_fixture)
        deadline=time.monotonic()+4
        while not ready.exists():
            if self.process.poll() is not None or time.monotonic()>deadline:self.fail('fixture did not start')
            time.sleep(.01)
        self.endpoint=ready.read_text(encoding='utf-8');self.adapter=ExternalOperators(Runtime(self.root/'data'))
        self.addCleanup(self.adapter.close)
        self.metadata=dict(id='test',title='Test task',description='Synthetic arithmetic HTTP task',version='1',endpoint=self.endpoint,timeout_seconds=3,
            input_schema={'type':'object','properties':{'mode':{'type':'string','enum':['ok','fail','bad_id','bad_result','timeout','cancel_unconfirmed','native','native_move','observation_move']},'count':{'type':'integer','minimum':0,'maximum':10}},'required':['mode','count'],'additionalProperties':False},
            output_schema={'type':'object','properties':{'answer':{'type':'integer'}},'required':['answer'],'additionalProperties':False},input_sources=[])
    def stop_fixture(self):
        if self.process.poll() is None:self.process.terminate()
        self.process.wait(timeout=4)
    def wait(self,timeout=12):
        deadline=time.monotonic()+timeout
        while self.adapter.future:
            self.adapter.poll()
            if time.monotonic()>deadline:self.fail('operation did not settle')
            time.sleep(.01)
        return self.adapter.state()
    def load(self,**changes):
        self.metadata.update(changes);entry=self.adapter.command('operator/register',self.metadata);self.assertFalse(entry['enabled'])
        self.adapter.command('operator/enable',{'id':'test','enabled':True});ack=self.adapter.command('operator/load',{'id':'test'});result=self.wait();self.assertEqual(result['phase'],'ready');self.assertEqual(result['operation_id'],ack['operation_id']);return result
    def run_task(self,mode='ok'):
        return self.adapter.command('operator/run',{'id':'test','arguments':{'mode':mode,'count':3}})
    def test_real_http_lifecycle_keeps_enable_load_run_and_unload_distinct(self):
        entry=self.adapter.command('operator/register',self.metadata)
        with self.assertRaises(ValueError):self.adapter.command('operator/load',{'id':'test'})
        self.adapter.command('operator/enable',{'id':'test','enabled':True});self.assertIsNone(self.adapter.state())
        self.adapter.command('operator/load',{'id':'test'});self.assertEqual(self.wait()['phase'],'ready')
        ack=self.run_task();result=self.wait();self.assertEqual(result['run_id'],ack['run_id']);self.assertEqual(result['phase'],'completed');self.assertEqual(result['result'],{'answer':4})
        with self.assertRaises(ValueError):self.adapter.command('operator/enable',{'id':'test','enabled':False})
        unload=self.adapter.command('operator/unload',{'id':'test'});self.assertFalse(self.wait()['loaded']);self.assertEqual(self.adapter.operation()['operation_id'],unload['operation_id'])
        reloaded=ExternalOperators(Runtime(self.root/'data'));self.assertTrue(reloaded.list()[0]['enabled']);self.assertIsNone(reloaded.state());reloaded.close()
        self.adapter.command('operator/enable',{'id':'test','enabled':False});self.adapter.command('operator/remove',{'id':'test'});self.assertEqual(self.adapter.list(),[])
    def test_snapshot_provenance_is_bounded_and_capture_stays_on_owner(self):
        self.load(input_sources=[{'kind':'robot_state'},{'kind':'camera_rgb','camera':'head'}]);self.run_task();result=self.wait()
        self.assertEqual(len(result['provenance']),2);self.assertNotIn('dGVzdA==',json.dumps(result));self.assertNotIn('payload',json.dumps(result['provenance']))
        request=json.loads((Path(result['directory'])/'request.json').read_text());self.assertEqual(request['inputs'][1]['payload']['encoding'],'png/base64')
    def test_wrong_run_id_failure_and_invalid_output_cannot_become_completed(self):
        self.load()
        for mode in ['bad_id','bad_result','fail']:
            self.run_task(mode);result=self.wait();self.assertEqual(result['phase'],'failed');self.assertFalse(result['control_owned'])
    def test_timeout_cancels_remote_before_releasing_control(self):
        self.load(timeout_seconds=1);ack=self.run_task('timeout');result=self.wait();self.assertEqual(result['phase'],'failed');self.assertEqual(result['reason'],'run_timeout');self.assertFalse(result['control_owned'])
        events=_http(self.endpoint,'/fixture/events')['events'];self.assertTrue(any(e['path']=='/cancel' and e['body']['run_id']==ack['run_id'] for e in events))
    def test_cancel_is_explicit_and_unconfirmed_stop_keeps_ownership_until_retry(self):
        self.load(timeout_seconds=30);ack=self.run_task('cancel_unconfirmed')
        deadline=time.monotonic()+3
        while not any(e['path']=='/run' and e['body']['run_id']==ack['run_id'] for e in _http(self.endpoint,'/fixture/events')['events']):
            if time.monotonic()>deadline:self.fail('Provider did not accept the run')
            time.sleep(.01)
        self.adapter.command('operator/cancel',{'id':'test'});self.assertEqual(self.adapter.state()['phase'],'cancelling')
        result=self.wait();self.assertEqual(result['reason'],'cancel_unconfirmed');self.assertTrue(result['control_owned'])
        with self.assertRaises(ValueError):self.adapter.command('operator/unload',{'id':'test'})
        with self.assertRaises(ValueError):self.run_task()
        _http(self.endpoint,'/fixture/allow-cancel',{'run_id':ack['run_id']});self.adapter.command('operator/cancel',{'id':'test'});result=self.wait();self.assertEqual(result['phase'],'cancelled');self.assertFalse(result['control_owned'])
        self.adapter.command('operator/unload',{'id':'test'});self.assertFalse(self.wait()['loaded'])
    def test_loaded_contract_cannot_change_endpoint_and_restart_requires_cleanup(self):
        self.load()
        with self.assertRaises(ValueError):self.adapter.command('operator/configure',{'id':'test','config':dict(self.metadata,endpoint='http://127.0.0.1:9')})
        restored=ExternalOperators(Runtime(self.root/'data'));self.assertEqual(restored.state()['reason'],'runtime_restarted');self.assertTrue(restored.state()['loaded']);restored.close()
    def test_bad_health_and_bad_schema_fail_without_running(self):
        self.metadata['endpoint']+='/badhealth';self.adapter.command('operator/register',self.metadata);self.adapter.command('operator/enable',{'id':'test','enabled':True});self.adapter.command('operator/load',{'id':'test'});result=self.wait();self.assertEqual(result['phase'],'failed');self.assertFalse(result['loaded'])
        with self.assertRaises(ValueError):validate_arguments({'type':'object','patternProperties':{}},{})
        with self.assertRaises(ValueError):validate_arguments(self.metadata['input_schema'],{'mode':'ok','count':True})
        with self.assertRaises(ValueError):validate_arguments(self.metadata['input_schema'],{'mode':'ok','count':2,'endpoint':'http://elsewhere'})
    def test_corrupt_metadata_does_not_crash_runtime_or_silently_forget_ownership(self):
        directory=self.root/'corrupt'/'operators';directory.mkdir(parents=True);(directory/'registry.json').write_text('{bad');(directory/'session.json').write_text('{bad')
        adapter=ExternalOperators(Runtime(self.root/'corrupt'));self.assertEqual(adapter.state()['reason'],'configuration_error');self.assertTrue(adapter.state()['control_owned']);adapter.close()
    def test_explicit_native_lease_uses_owner_queue_and_never_writes_token_to_audit(self):
        self.load(native_capabilities=['home']);ack=self.run_task('native');result=self.wait();self.assertEqual(result['phase'],'completed')
        self.assertEqual(self.adapter.runtime.native_requests[0][0],'operator/native');self.assertIn(ack['run_id'],self.adapter.runtime.revoked)
        request=(Path(result['directory'])/'request.json').read_text();self.assertNotIn('fixture-private-token',request);self.assertIn('<redacted>',request)
        events=_http(self.endpoint,'/fixture/events')['events'];feedback=next(e['body'] for e in events if e['path']=='/native-result');self.assertEqual(feedback['phase'],'completed');self.assertNotIn('token',feedback)
    def test_slow_headers_are_stopped_by_total_http_deadline(self):
        start=time.monotonic()
        with self.assertRaises(Exception):_http(self.endpoint,'/fixture/slow',timeout=.2)
        self.assertLess(time.monotonic()-start,1.0)
    def test_native_failure_cannot_be_overridden_by_provider_success(self):
        self.load(native_capabilities=['home'])
        self.adapter.runtime.request=lambda operation,payload:dict(phase='failed',error='measured target not reached')
        self.run_task('native');result=self.wait()
        self.assertEqual(result['phase'],'failed');self.assertIn('Native action did not complete',result['error'])
        events=_http(self.endpoint,'/fixture/events')['events'];self.assertTrue(any(e['path']=='/cancel' for e in events))
    def test_native_move_fixture_requires_two_measured_acknowledgements_for_same_request(self):
        self.load(native_capabilities=['move_end_effector']);self.run_task('native_move');self.assertEqual(self.wait()['phase'],'completed')
        events=_http(self.endpoint,'/fixture/events')['events'];feedback=[e['body'] for e in events if e['path']=='/native-result']
        self.assertEqual(len(feedback),2);self.assertEqual(feedback[0]['request_id'],feedback[1]['request_id'])
        self.assertTrue(all(e['phase']=='completed' for e in feedback))
    def test_pull_observation_fixture_receives_fresh_groups_before_and_after_native_actions(self):
        self.load(native_capabilities=['move_end_effector'],input_sources=[{'kind':'robot_state'},{'kind':'camera_rgb','camera':'head'}])
        ack=self.run_task('observation_move');result=self.wait();self.assertEqual(result['phase'],'completed');self.assertEqual(result['observations']['count'],2)
        events=_http(self.endpoint,'/fixture/events')['events'];feedback=[e['body'] for e in events if e['path']=='/observation-result']
        self.assertEqual([x['sequence'] for x in feedback],[1,2]);self.assertNotEqual(feedback[0]['inputs'][0]['payload'],feedback[1]['inputs'][0]['payload'])
        self.assertNotEqual(feedback[0]['inputs'][1]['payload_sha256'],feedback[1]['inputs'][1]['payload_sha256'])
        audit=(Path(result['directory'])/'observations.jsonl').read_text();self.assertNotIn('frame-',audit);self.assertNotIn('fixture-private-token',audit);self.assertIn('sha256',audit)
        for item in map(json.loads,audit.splitlines()):
            raw=(Path(result['directory'])/item['archive']['path']).read_bytes()
            self.assertEqual(len(raw),item['archive']['bytes']);self.assertEqual(hashlib.sha256(raw).hexdigest(),item['archive']['sha256'])
            self.assertIn('frame-',raw.decode());self.assertNotIn('fixture-private-token',raw.decode())
        with self.assertRaises(ValueError):self.adapter.runtime.request('operator/observe',dict(run_id=ack['run_id'],request_id='late',token='fixture-private-token'))
    def test_fixture_cancelled_run_stays_cancelled_across_repeated_status_queries(self):
        for mode in ('ok','native_move','observation_move'):
            run_id='cancel-regression-'+mode
            _http(self.endpoint,'/run',dict(run_id=run_id,arguments=dict(mode=mode,count=3),control=dict(token='test-only')))
            self.assertEqual(_http(self.endpoint,'/cancel',dict(run_id=run_id))['phase'],'cancelled')
            for _ in range(4):self.assertEqual(_http(self.endpoint,'/status?run_id='+run_id)['phase'],'cancelled')

    def observation_task(self):
        self.load(native_capabilities=['move_end_effector'],input_sources=[{'kind':'robot_state'},{'kind':'camera_rgb','camera':'head'}])

    def test_observation_archive_duplicate_is_idempotent_and_changed_content_rejected(self):
        self.observation_task();ack=self.run_task('observation_move');result=self.wait()
        directory=Path(result['directory']);log=(directory/'observations.jsonl').read_bytes()
        metadata=json.loads(log.splitlines()[-1]);observation=json.loads((directory/metadata['archive']['path']).read_bytes())
        before=self.adapter._audit_bytes
        for _ in range(3):self.assertEqual(self.adapter._archive_observation(ack['run_id'],observation,threading.Event()),metadata)
        self.assertEqual(self.adapter._audit_bytes,before);self.assertEqual((directory/'observations.jsonl').read_bytes(),log)
        self.assertEqual(len(list((directory/'observations').glob('*.json'))),2)
        self.assertEqual(before,(directory/'request.json').stat().st_size+sum(p.stat().st_size for p in (directory/'observations').glob('*.json')))
        observation['inputs'][0]['payload']['positions'][0]=-999
        with self.assertRaisesRegex(ValueError,'changed'):self.adapter._archive_observation(ack['run_id'],observation,threading.Event())

    def test_initial_input_archive_limit_prevents_remote_run(self):
        self.load()
        with patch.object(implementation,'MAX_RUN_INPUT_BYTES',1):
            ack=self.run_task();result=self.wait()
        self.assertEqual(result['phase'],'failed');self.assertIn('1 GiB',result['error']);self.assertFalse(result['control_owned'])
        self.assertIn(ack['run_id'],self.adapter.runtime.revoked)
        self.assertFalse(any(e['path']=='/run' for e in _http(self.endpoint,'/fixture/events')['events']))

    def test_observation_limit_cancels_remote_without_sending_unsaved_group(self):
        self.observation_task();original=self.adapter._archive_observation
        def capped(run_id,value,event):
            # The initial request has consumed this deliberately tiny test budget.
            with patch.object(implementation,'MAX_RUN_INPUT_BYTES',self.adapter._audit_bytes):return original(run_id,value,event)
        with patch.object(self.adapter,'_archive_observation',side_effect=capped):
            ack=self.run_task('observation_move');result=self.wait()
        self.assertEqual(result['phase'],'failed');self.assertIn('1 GiB',result['error']);self.assertFalse(result['control_owned'])
        events=_http(self.endpoint,'/fixture/events')['events'];self.assertTrue(any(e['path']=='/cancel' for e in events))
        self.assertFalse(any(e['path'] in ('/observation-result','/native-result') for e in events));self.assertIn(ack['run_id'],self.adapter.runtime.revoked)

    def test_observation_disk_failure_is_visible_and_cancels_before_delivery(self):
        self.observation_task();original=implementation._write
        def full(path,value):
            if Path(path).parent.name=='observations':raise OSError('fixture disk full')
            return original(path,value)
        with patch.object(implementation,'_write',side_effect=full):
            ack=self.run_task('observation_move');result=self.wait()
        self.assertEqual(result['phase'],'failed');self.assertIn('disk full',result['error']);self.assertFalse(result['control_owned'])
        events=_http(self.endpoint,'/fixture/events')['events'];self.assertTrue(any(e['path']=='/cancel' for e in events))
        self.assertFalse(any(e['path']=='/observation-result' for e in events));self.assertIn(ack['run_id'],self.adapter.runtime.revoked)

    def test_cancel_after_archiving_never_delivers_the_observation(self):
        self.observation_task();original=implementation._write
        def cancel_after_write(path,value):
            original(path,value)
            if Path(path).parent.name=='observations':self.adapter.cancel_event.set()
        with patch.object(implementation,'_write',side_effect=cancel_after_write):
            ack=self.run_task('observation_move');result=self.wait()
        self.assertEqual(result['phase'],'cancelled');self.assertFalse(result['control_owned']);self.assertIn(ack['run_id'],self.adapter.runtime.revoked)
        self.assertEqual(len(list((Path(result['directory'])/'observations').glob('*.json'))),1)
        events=_http(self.endpoint,'/fixture/events')['events'];self.assertFalse(any(e['path']=='/observation-result' for e in events))

    def test_final_audit_failure_does_not_crash_owner_or_hide_error(self):
        self.load();original=implementation._write
        def full(path,value):
            if Path(path).name=='result.json' or (Path(path).name=='session.json' and value.get('phase') in implementation.TERMINAL):raise OSError('fixture audit unavailable')
            return original(path,value)
        with patch.object(implementation,'_write',side_effect=full):self.run_task();result=self.wait()
        self.assertEqual(result['phase'],'failed');self.assertEqual(result['reason'],'audit_write_failed');self.assertFalse(result['control_owned'])
        self.assertIn('could not be saved',result['error']);self.assertEqual(self.adapter.operation()['phase'],'failed')

if __name__=='__main__':unittest.main(verbosity=2)

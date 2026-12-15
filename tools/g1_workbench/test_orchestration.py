import copy
import json
import subprocess
import sys
from pathlib import Path
import tempfile
import threading
import time
import unittest
from unittest.mock import patch
from orchestration import Orchestrator,post_json
from orchestration_contract import SCHEMA,DEFAULT_CONFIG,config,validate_plan,UnknownOperation,fingerprint,dispatch_request,planner_messages,compatible_module
from physics_contract import physics_contract
from scene_profiles import observation_contract
from orchestration_node import execute_sequence,completion

ROOT=Path(__file__).resolve().parents[2]


def native(op='home',arguments=None):return dict(kind='native',operation=op,arguments=arguments or {},timeout_seconds=2)
def plan(*steps):return dict(schema=SCHEMA,title='Test plan',reason='Explicit test',steps=list(steps))
def state():return dict(pid=123,phase='paused',control_revision=0,model_sha256='scene',native_operations=[dict(id=op,available=True,input_schema={}) for op in ('home','pause','resume','move_end_effector')],modules=[],module_session=None,module_operation=None)


def nexus_module(module_id='right',runner='smolvla'):
    mode='fixed' if runner=='smolvla' else 'floating'
    model=dict(contract_schema='dorobot.g1-smolvla.v1' if mode=='fixed' else 'dorobot.g1-flat-locomotion.v2',
               physics_contract=physics_contract(mode),scene_sha256='module-specific-scene')
    if mode=='fixed':model['observation_profile']=observation_contract('nexus-balanced-v1')
    return dict(id=module_id,runner=runner,enabled=True,config={'timeout_seconds':10},
                manifest=dict(runner=runner,model=model,task={'instruction':'Use right arm'}))


def legacy_module():
    # The installed g1-left-reach-vla package predates physics/profile fields.
    item=nexus_module('g1-left-reach-vla')
    item['manifest']['model']=dict(contract_relative='model/g1-contract.json',
        contract_schema='dorobot.g1-smolvla.v1',
        contract_sha256='acc30857dba340e492ccbe3790d1147d94da7dced7609f8782cc76dc665c0a24',
        scene_sha256='c925d1fde1ce5af72cf54bd8d84c90783f1de355b2f18b71a76d395d7719e7dc')
    return item


class FakeRuntime:
    def __init__(self,root):self.root=Path(root);self.lock=threading.Lock();self.snapshot=state();self.control_revision=0;self.calls=[]
    def request(self,op,p):self.calls.append((op,p));return dict(message='Stopped')
    def publish(self):pass


class ContractTests(unittest.TestCase):
    def test_strict_boundaries_unknown_and_frozen_task(self):
        s=state();self.assertEqual(validate_plan(plan(native()),s)['steps'][0]['operation'],'home')
        with self.assertRaises(UnknownOperation):validate_plan(plan(native('shell')),s)
        for args in [dict(side='left',translation=[True,0,0],rotation=[0,0,0]),dict(side='left',translation=[.1,.1,0],rotation=[0,0,0]),dict(side='left',translation=[float('nan'),0,0],rotation=[0,0,0])]:
            with self.assertRaises(ValueError):validate_plan(plan(native('move_end_effector',args)),s)
        with self.assertRaises(ValueError):validate_plan(plan(dict(native(),url='http://example')),s)
        module=nexus_module();s['modules']=[module]
        step=dict(kind='module',operation='run',module_id='right',timeout_seconds=15,task_description='Use left arm')
        with self.assertRaises(ValueError):validate_plan(plan(step),s)
        step['task_description']='Use right arm';self.assertEqual(validate_plan(plan(step),s)['steps'][0],step)
        module['enabled']=False
        with self.assertRaises(UnknownOperation):validate_plan(plan(step),s)

    def test_camera_does_not_stale_approval_but_manual_control_and_module_config_do(self):
        s=state();before=fingerprint(s);s['overview_view']={'azimuth':42};s['sim_time']=100
        self.assertEqual(fingerprint(s),before);s['control_revision']=1;self.assertNotEqual(fingerprint(s),before)
        s=state();s['modules']=[nexus_module('m')];s['modules'][0]['config']['device']='cpu';before=fingerprint(s)
        s['modules'][0]['config']['device']='cuda';self.assertNotEqual(fingerprint(s),before)

    def test_catalogue_filters_legacy_and_accepts_floating_module_in_fixed_host(self):
        s=state();s['physics_contract']=physics_contract('fixed')
        s['modules']=[legacy_module(),nexus_module(),nexus_module('walk','g1-locomotion')]
        before=copy.deepcopy(s)
        catalogue=json.loads(planner_messages('run',s)[0]['content'].splitlines()[-1])
        self.assertEqual([m['id'] for m in catalogue['modules']],['right','walk'])
        for module_id in ('right','walk'):
            step=dict(kind='module',operation='load',module_id=module_id)
            self.assertEqual(dispatch_request(step,s),('module/load',{'id':module_id}))
        self.assertEqual(s,before)

    def test_forged_or_stale_plan_cannot_dispatch_incompatible_module(self):
        bad=[legacy_module()]
        for field,value in [('physics_contract',physics_contract('fixed',legacy=True)),
                            ('physics_contract',dict(physics_contract(),engine={'id':'dimforge.nexus','version':'0.4.0'})),
                            ('physics_contract',physics_contract('floating')),
                            ('observation_profile',None),
                            ('observation_profile',observation_contract('balanced-v1')),
                            ('observation_profile',{'id':'nexus-balanced-v1','visual_revision':'stale'}),
                            ('contract_schema','dorobot.g1-smolvla.v999')]:
            item=nexus_module();item['manifest']['model'][field]=value;bad.append(item)
        item=nexus_module('walk','g1-locomotion');item['manifest']['model']['contract_schema']='dorobot.g1-flat-locomotion.v1';bad.append(item)
        item=nexus_module();item['runner']='g1-locomotion';bad.append(item)
        for item in bad:
            with self.subTest(model=item['manifest']['model']):
                s=state();s['modules']=[item]
                self.assertEqual(json.loads(planner_messages('run',s)[0]['content'].splitlines()[-1])['modules'],[])
                for operation in ('load','run','pause','unload'):
                    step=dict(kind='module',operation=operation,module_id=item['id'])
                    with self.assertRaises(UnknownOperation):validate_plan(plan(step),s)
                    with self.assertRaises(UnknownOperation):dispatch_request(step,s)
        s=state();s['modules']=[nexus_module()]
        approved=validate_plan(plan(dict(kind='module',operation='load',module_id='right')),s)['steps'][0]
        s['modules'][0]['manifest']['model']['physics_contract']=physics_contract(legacy=True)
        with self.assertRaises(UnknownOperation):dispatch_request(approved,s)

    def test_capability_gate_imports_no_compute_or_model_reader(self):
        script="""import sys
from orchestration_contract import compatible_module
from physics_contract import physics_contract
from scene_profiles import observation_contract
module={'enabled':True,'manifest':{'runner':'smolvla','model':{'contract_schema':'dorobot.g1-smolvla.v1','physics_contract':physics_contract(),'observation_profile':observation_contract('nexus-balanced-v1')}}}
assert compatible_module(module)
assert not set(('torch','numpy','nexus','nexus_model','task_packages','mujoco')) & set(sys.modules)
"""
        result=subprocess.run([sys.executable,'-c',script],cwd=Path(__file__).parent,capture_output=True,text=True,timeout=15)
        self.assertEqual(result.returncode,0,result.stderr)

    def test_config_rejects_embedded_secrets_and_unknown_fields(self):
        for change in ({'llm_url':'http://secret:token@example/x'},{'asr_url':'http://host/path?token=secret'},{'request_timeout_seconds':True},{'api_key':'secret'}):
            with self.assertRaises(ValueError):config(dict(DEFAULT_CONFIG,**change))
        self.assertEqual(config(DEFAULT_CONFIG),DEFAULT_CONFIG)

    def test_current_catalogue_blocks_unavailable_action(self):
        s=state();s['native_operations'][0]['available']=False
        with self.assertRaises(ValueError):dispatch_request(native(),s)

    def test_ack_and_unrelated_operation_are_never_completion(self):
        before=state();step=native('move_end_effector');ack={'operation':{'id':'ours','phase':'running'}}
        current=copy.deepcopy(before);current['native_operation']={'id':'ours','phase':'completed'}
        self.assertIsNone(completion(step,before,ack,current))
        current['control_revision']=1;current['native_operation']['id']='other';self.assertIsNone(completion(step,before,ack,current))
        current['native_operation']['id']='ours';self.assertEqual(completion(step,before,ack,current)['phase'],'completed')
        current['native_operation']['phase']='failed'
        with self.assertRaises(ValueError):completion(step,before,ack,current)


class ControllerTests(unittest.TestCase):
    def setUp(self):
        base=ROOT/'tmp/g1-workbench/orchestration-tests';base.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=base);self.runtime=FakeRuntime(self.temp.name);self.owned=[]
    def tearDown(self):
        for item in self.owned:item.close();item.executor.shutdown(wait=True)
        self.temp.cleanup()
    def make(self,provider=None,**kwargs):
        provider=provider or (lambda *args:dict(choices=[{'message':{'content':json.dumps(plan(native()))}}]))
        item=Orchestrator(self.runtime,provider=provider,dependencies={'dora':True,'cli':'fixture'},**kwargs);self.owned.append(item);return item
    def wait(self,item):
        item.future.result(timeout=5);return item.state()['active']

    def test_provider_failure_saved_without_execution(self):
        def fail(*args):raise TimeoutError('Provider unavailable')
        item=self.make(fail);item.command('orchestration/plan',{'text':'home'});report=self.wait(item)
        self.assertEqual(report['phase'],'failed');self.assertEqual(self.runtime.calls,[])
        self.assertTrue((Path(report['directory'])/'report.json').is_file())

    def test_bad_saved_settings_do_not_break_runtime_and_can_be_repaired(self):
        directory=self.runtime.root/'orchestration';directory.mkdir();(directory/'providers.json').write_text('{bad json')
        item=self.make();self.assertIsNotNone(item.state()['configuration_error'])
        with self.assertRaisesRegex(ValueError,'configuration'):item.command('orchestration/plan',{'text':'home'})
        item.command('orchestration/configure',DEFAULT_CONFIG)
        item.command('orchestration/plan',{'text':'home'});self.assertEqual(self.wait(item)['phase'],'review')

    def test_unknown_plan_idle_never_runs(self):
        item=self.make(lambda *args:dict(choices=[{'message':{'content':json.dumps(plan(native('unknown')))}}]))
        item.command('orchestration/plan',{'text':'unknown'});report=self.wait(item)
        self.assertEqual(report['phase'],'idle')
        with self.assertRaises(ValueError):item.command('orchestration/execute',{'id':report['id'],'plan_sha256':'anything'})
        self.assertEqual(self.runtime.calls,[])

    def test_provider_inventing_legacy_capability_is_idle_without_action(self):
        self.runtime.snapshot['modules']=[legacy_module()]
        proposed=plan(dict(kind='module',operation='load',module_id='g1-left-reach-vla'))
        item=self.make(lambda *args:dict(choices=[{'message':{'content':json.dumps(proposed)}}]))
        item.command('orchestration/plan',{'text':'Use left arm'});report=self.wait(item)
        self.assertEqual(report['phase'],'idle');self.assertEqual(self.runtime.calls,[])
        self.assertTrue(self.runtime.snapshot['modules'][0]['enabled'])

    def test_stale_and_hash_mismatch_rejected_before_dora(self):
        item=self.make();item.command('orchestration/plan',{'text':'home'});report=self.wait(item)
        with self.assertRaises(ValueError):item.command('orchestration/execute',{'id':report['id'],'plan_sha256':'wrong'})
        self.runtime.control_revision=2
        with self.assertRaisesRegex(ValueError,'stale'):item.command('orchestration/execute',{'id':report['id'],'plan_sha256':report['plan_sha256']})

    def test_dependency_failure_does_not_prevent_planning_but_blocks_execution(self):
        item=self.make();item.dependencies={'dora':False,'error':'Dora missing'};item.command('orchestration/plan',{'text':'home'});report=self.wait(item)
        self.assertEqual(report['phase'],'review')
        with self.assertRaisesRegex(ValueError,'Dora missing'):item.command('orchestration/execute',{'id':report['id'],'plan_sha256':report['plan_sha256']})

    def test_cancel_during_provider_call_and_parallel_requests(self):
        entered=threading.Event();release=threading.Event()
        def provider(*args):entered.set();release.wait(3);return dict(choices=[{'message':{'content':json.dumps(plan(native()))}}])
        item=self.make(provider);request=item.command('orchestration/plan',{'text':'home'});self.assertTrue(entered.wait(2))
        with self.assertRaises(ValueError):item.command('orchestration/plan',{'text':'another'})
        item.command('orchestration/cancel',{'id':request['id']});release.set();report=self.wait(item)
        self.assertEqual(report['phase'],'cancelled');self.assertEqual(self.runtime.calls,[])

    def test_dispatch_is_ordered_and_cancel_stops_later_actions(self):
        item=self.make();item.active=dict(id='run',phase='executing',plan=plan(native(),native()),directory=str(Path(self.temp.name)/'run'))
        item.token='approved';sent=[]
        item.dispatch({'id':'run','token':'approved','index':0},lambda op,p:sent.append(op) or {})
        with self.assertRaises(ValueError):item.dispatch({'id':'run','token':'approved','index':0},lambda *a:sent.append('duplicate'))
        item.cancel_event.set()
        with self.assertRaises(Exception):item.dispatch({'id':'run','token':'approved','index':1},lambda *a:sent.append('after cancel'))
        self.assertEqual(sent,['native/execute']);item.active['phase']='cancelled'

    def test_cancelled_provider_response_cannot_replace_a_new_request(self):
        entered=threading.Event();release=threading.Event()
        def provider(url,payload,timeout):
            if payload['messages'][-1]['content']=='old':entered.set();release.wait(3)
            return dict(choices=[{'message':{'content':json.dumps(plan(native()))}}])
        item=self.make(provider);old=item.command('orchestration/plan',{'text':'old'});old_future=item.future
        self.assertTrue(entered.wait(2));item.command('orchestration/cancel',{'id':old['id']})
        self.assertEqual(item.state()['active']['phase'],'cancelled')
        new=item.command('orchestration/plan',{'text':'new'});report=self.wait(item)
        self.assertEqual(report['id'],new['id']);self.assertEqual(report['phase'],'review')
        release.set();old_future.result(timeout=3)
        self.assertEqual(item.state()['active']['id'],new['id']);self.assertEqual(item.state()['active']['phase'],'review')
        old_report=json.loads((item.runs/old['id']/'report.json').read_text(encoding='utf-8'))
        self.assertEqual(old_report['phase'],'cancelled')

    def test_late_provider_failure_does_not_undo_cancellation(self):
        entered=threading.Event();release=threading.Event()
        def provider(*args):entered.set();release.wait(3);raise TimeoutError('late failure')
        item=self.make(provider);request=item.command('orchestration/plan',{'text':'cancel me'})
        self.assertTrue(entered.wait(2));item.command('orchestration/cancel',{'id':request['id']});release.set()
        self.assertEqual(self.wait(item)['phase'],'cancelled')

    def test_state_returns_detached_copy_during_updates(self):
        item=self.make();item.command('orchestration/plan',{'text':'home'});self.wait(item)
        failures=[]
        def read():
            for _ in range(100):
                value=item.state();value['active']['plan']['steps'].clear()
                if len(item.state()['active']['plan']['steps'])!=1:failures.append(True)
        threads=[threading.Thread(target=read) for _ in range(4)]
        for thread in threads:thread.start()
        for thread in threads:thread.join()
        self.assertFalse(failures)

    def test_sequence_timeout_or_cancel_never_sends_the_second_step(self):
        directory=Path(self.temp.name);ticks=[0.];calls=[]
        approved=dict(id='test',token='token',plan=plan(native('move_end_effector',{'side':'left','translation':[.01,0,0],'rotation':[0,0,0]}),native()))
        class Client:
            def call(inner,op,p=None):
                if op=='state':return dict(state(),control_revision=len(calls),native_operation={'id':'motion','phase':'running'})
                calls.append(p);return {'operation':{'id':'motion'}}
        report=execute_sequence(approved,Client(),directory,lambda value:None,clock=lambda:ticks[0],sleep=lambda delta:ticks.__setitem__(0,ticks[0]+1))
        self.assertEqual(report['phase'],'failed');self.assertEqual(len(calls),1);self.assertIn('timed out',report['error'])
        calls.clear();ticks[0]=0
        def cancel(delta):(directory/'cancel.json').write_text('{}')
        report=execute_sequence(approved,Client(),directory,lambda value:None,sleep=cancel)
        self.assertEqual(report['phase'],'cancelled');self.assertEqual(len(calls),1)

    def test_module_waits_for_ready_and_run_terminal(self):
        before=state();before['module_session']=None
        step=dict(kind='module',operation='load',module_id='m');ack={'operation_id':'load-1'}
        current=dict(before,control_revision=1,module_operation={'id':'load-1','phase':'completed'},module_session={'id':'m','phase':'loading'})
        self.assertIsNone(completion(step,before,ack,current));current['module_session']['phase']='ready'
        self.assertEqual(completion(step,before,ack,current)['phase'],'ready')
        step['operation']='run';current['module_session']['phase']='running';self.assertIsNone(completion(step,before,{},current))
        current['module_session'].update(phase='completed',result={'reason':'Configured time budget ended'})
        measured=completion(step,before,{},current)
        self.assertEqual(measured['phase'],'completed');self.assertEqual(measured['result']['reason'],'Configured time budget ended')
        self.assertIn('task success is only',measured['completion_semantics'])


if __name__=='__main__':unittest.main()

import copy
import unittest
from orchestration_contract import SCHEMA,validate_plan,dispatch_request,fingerprint,planner_messages
from orchestration_node import completion


def state():return dict(pid=1,phase='paused',control_revision=0,native_operations=[dict(id='home',available=True)],operators=[dict(id='analyze',enabled=True,title='Analyze robot',description='Return typed analysis only',timeout_seconds=600,endpoint='http://private-address:99',input_schema=dict(type='object',properties={'description':dict(type='string',maxLength=100)},required=['description'],additionalProperties=False),output_schema=dict(type='object',properties={'answer':dict(type='string')},required=['answer'],additionalProperties=False))])
def step(operation='run'):return dict(kind='operator',operation=operation,operator_id='analyze',arguments={'description':'Inspect left wrist'} if operation=='run' else {},timeout_seconds=630)
def plan(*steps):return dict(schema=SCHEMA,title='External result',reason='',steps=list(steps))


class ExternalPlanTests(unittest.TestCase):
    def test_typed_external_arguments_and_endpoint_never_come_from_llm(self):
        s=state();self.assertEqual(validate_plan(plan(step()),s)['steps'][0],step())
        malicious=step();malicious['arguments']['endpoint']='http://other'
        with self.assertRaises(ValueError):validate_plan(plan(malicious),s)
        malicious=step();malicious['endpoint']='http://other'
        with self.assertRaises(ValueError):validate_plan(plan(malicious),s)
        prompt=planner_messages('inspect robot',s)[0]['content']
        self.assertNotIn('private-address',prompt);self.assertIn('operator_id',prompt)

    def test_registry_change_stales_approved_plan(self):
        s=state();before=fingerprint(s);s['operators'][0]['endpoint']='http://changed';self.assertNotEqual(before,fingerprint(s))

    def test_unconfirmed_remote_stop_blocks_new_actions_but_allows_cancel(self):
        s=state();s['operator_session']=dict(id='analyze',phase='failed',loaded=True,control_owned=True,run_id='r')
        with self.assertRaises(ValueError):dispatch_request(dict(kind='native',operation='home',arguments={},timeout_seconds=15),s)
        operation,payload=dispatch_request(step('cancel'),s)
        self.assertEqual(operation,'operator/cancel');self.assertEqual(payload,{'id':'analyze'})

    def test_each_run_waits_for_matching_uuid_not_old_completed_state(self):
        before=state();current=copy.deepcopy(before);current['control_revision']=1
        current['operator_session']=dict(id='analyze',run_id='old',phase='completed',loaded=True,control_owned=False,result={'answer':'old'})
        self.assertIsNone(completion(step(),before,{'run_id':'new'},current))
        current['operator_session'].update(run_id='new',phase='running',control_owned=True)
        self.assertIsNone(completion(step(),before,{'run_id':'new'},current))
        current['operator_session'].update(phase='completed',control_owned=False,result={'answer':'new'})
        self.assertEqual(completion(step(),before,{'run_id':'new'},current)['result'],{'answer':'new'})

    def test_load_unload_require_matching_lifecycle_ack(self):
        before=state();current=dict(before,control_revision=1,operator_operation={'operation_id':'old','phase':'completed'},operator_session={'id':'analyze','loaded':True,'phase':'ready'})
        self.assertIsNone(completion(step('load'),before,{'operation_id':'new'},current))
        current['operator_operation']['operation_id']='new';self.assertEqual(completion(step('load'),before,{'operation_id':'new'},current)['phase'],'ready')
        self.assertIsNone(completion(step('unload'),before,{'operation_id':'new'},current))
        current['operator_session']['loaded']=False
        self.assertTrue(completion(step('unload'),before,{'operation_id':'new'},current)['unloaded'])


if __name__=='__main__':unittest.main()

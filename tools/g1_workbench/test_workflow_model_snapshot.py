"""Published inventory -> interactive model admission, without policy processes."""
import copy
import json
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import Mock,patch

from assets import ROOT
from environment_catalog import load_environment,environment_contract
from metadata_inventory import freeze,thaw,FrozenDict
from robot_contracts import freeze_robot_contract,resolve_robot_contract
from robot_profiles import G1_23_ID
from scene_profiles import observation_contract
from workflow_runtime import Workflows


class ModelSnapshot(unittest.TestCase):
    def g1(self):
        # Metadata-only model; no native factory, model import, device or weights.
        model=SimpleNamespace(profile=G1_23_ID,contract={'fixture':'metadata-only'},digest='a'*64,sensor_sampling={})
        robot=freeze_robot_contract(model)
        value=dict(id='g1-fixture',status='available',family='vla',runner='smolvla',checkpoint='unused',
                   robot_profile_id=G1_23_ID,robot_contract=robot,model_sha256=model.digest,
                   action_names=copy.deepcopy(robot['action_names']),
                   environment_contract=environment_contract(load_environment('g1-nearbench-blocks')),
                   observation_profile=observation_contract('nexus-balanced-rgbd-v3'))
        return model,value

    def workflow(self,value):
        published=freeze({'models':[value]})
        work=Workflows.__new__(Workflows)
        work.runtime=SimpleNamespace(inventory=SimpleNamespace(get_snapshot=lambda:SimpleNamespace(workflow=published)))
        return work,published

    def test_g1_published_tuples_become_detached_lists_and_real_contract_passes(self):
        _,value=self.g1();work,published=self.workflow(value)
        before=json.dumps(published,sort_keys=True)
        self.assertIsInstance(published['models'][0]['robot_contract'],FrozenDict)
        with self.assertRaisesRegex(ValueError,'action layout'):
            resolve_robot_contract(dict(published['models'][0]))
        selected=work.model(value['id'])
        self.assertEqual(resolve_robot_contract(selected),value['robot_contract'])
        self.assertIs(type(selected),dict)
        self.assertIs(type(selected['robot_contract']['action_names']),list)
        selected['action_names'].reverse();selected['robot_contract']['model_contract']['fixture']='changed'
        self.assertEqual(json.dumps(published,sort_keys=True),before)
        with self.assertRaises(TypeError):published['models'][0]['status']='changed'

    def test_interactive_load_reaches_background_with_real_g1_admission(self):
        native,value=self.g1();work,published=self.workflow(value)
        modules=SimpleNamespace(active=None,check_control_available=Mock(),require_idle_operation=Mock(),background=Mock(return_value={'operation_id':'load-fixture'}))
        work.runtime.modules=modules;work.runtime.native_motion=None;work.runtime.collection=False;work.runtime.running=False
        work.runtime.sim=SimpleNamespace(environment_contract=value['environment_contract'],
            scene_description=SimpleNamespace(observation_profile='nexus-balanced-rgbd-v3'),robot_model=native,digest=native.digest)
        work.pending_model=None
        with patch('robot_profiles.require_policy_profile'),patch('robot_contracts.data_model',return_value=native):
            ack=work.load_model({'id':value['id'],'device':'cpu','timeout_seconds':120})
        self.assertEqual(ack,{'operation_id':'load-fixture'})
        modules.background.assert_called_once();self.assertEqual(modules.background.call_args.args[0],'load')
        self.assertEqual(work.selected_model,value['id'])
        self.assertIsInstance(published['models'][0]['action_names'],tuple)

    def test_wrong_order_layout_hash_and_frozen_model_still_rejected(self):
        for mutation in (lambda v:v['action_names'].reverse(),
                         lambda v:v['robot_contract']['action_names'].pop(),
                         lambda v:v.__setitem__('model_sha256','c'*64)):
            _,value=self.g1();mutation(value);work,_=self.workflow(value)
            with self.assertRaises(ValueError):resolve_robot_contract(work.model(value['id']))
        native,value=self.g1();value['robot_contract']['model_contract']['fixture']='wrong'
        work,_=self.workflow(value)
        with patch('robot_contracts.data_model',return_value=native),self.assertRaisesRegex(ValueError,'model or sensor'):
            resolve_robot_contract(work.model(value['id']),verify_model=True)

    def test_exact_hand_e_published_contract_when_explicit_fixture_assets_exist(self):
        from ur3_hand_e_adapter import ASSEMBLY_SHA256
        asset=ROOT/'tmp/ur3-hande-product/qualification/a'/ASSEMBLY_SHA256
        if not (asset/'assembly.json').is_file():self.skipTest('Explicit local 9bfd metadata assets absent')
        from ur3_hand_e_model import HandECandidateModel
        native=HandECandidateModel(asset);robot=freeze_robot_contract(native)
        value=dict(id='hand-e-fixture',status='available',robot_contract=robot,action_names=copy.deepcopy(robot['action_names']))
        work,published=self.workflow(value)
        self.assertEqual(len(work.model(value['id'])['action_names']),14)
        self.assertEqual(resolve_robot_contract(work.model(value['id'])),robot)
        self.assertIsInstance(published['models'][0]['robot_contract']['model_contract']['physical_state_names'],tuple)
        value['robot_contract']['model_contract']['physical_state_names'].reverse()
        work,_=self.workflow(value)
        with self.assertRaisesRegex(ValueError,'exact 9bfd'):resolve_robot_contract(work.model(value['id']))

    def test_thaw_normal_json_and_snapshot_remain_independent(self):
        value={'nested':[{'items':[1,None,True,'text']} ]}
        for source in (value,freeze(value)):
            selected=thaw(source);selected['nested'][0]['items'].append(2)
            self.assertEqual(json.loads(json.dumps(source)),value)


if __name__=='__main__':unittest.main()

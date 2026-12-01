"""CPU fixtures for metadata publication; never starts a simulator or a service."""
from copy import deepcopy
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from environment_catalog import catalog_contract
from metadata_inventory import freeze
from robot_profiles import UR3_HAND_E_ID, require_capture_scope
from task_workflows import UR3_BLOCK_TEMPLATE, default_workflow
from workflow_runtime import Workflows


class TeacherInventorySnapshot(unittest.TestCase):
    def profile(self):
        return dict(id=UR3_HAND_E_ID,available=True,status='ready',
            readiness=dict(automatic_teacher=True),
            automatic_teacher_scope=dict(qualified=True,positions_tested=5,reason=''))

    def owner(self,profile,*,ready=True,error=None):
        rows=[] if profile is None else [profile]
        resources=freeze(dict(robot_profiles=rows))
        snapshot=SimpleNamespace(workflow=resources,ready=ready,error=error,issues=())
        inventory=SimpleNamespace(get_snapshot=Mock(return_value=snapshot))
        owner=object.__new__(Workflows)
        owner.runtime=SimpleNamespace(workspace='manipulation',inventory=inventory,
            sim=SimpleNamespace(robot_model=SimpleNamespace(profile=UR3_HAND_E_ID),
                environment_contract=catalog_contract('dual-ur3-hande-fixed-bench-25mm-v1')))
        owner.batches=SimpleNamespace(snapshot=lambda:dict(batches=[],active_batch_id=None,worker_limit=1))
        owner.browser=SimpleNamespace(state=lambda:{})
        owner.operation=None;owner.error=None;owner.selected_model=None;owner.pending_model=None
        return owner,resources,inventory

    def choice(self,owner):
        # Sensor/native and filesystem qualification entry points are forbidden.
        with patch('ur3_hand_e_teacher_gate.status',side_effect=AssertionError('owner qualification I/O')), \
             patch('ur3_hand_e_teacher_gate.qualification',side_effect=AssertionError('owner qualification I/O')), \
             patch('robot_profiles.get_profile',side_effect=AssertionError('owner profile I/O')), \
             patch('workcell_catalog.catalogue',return_value=[]):
            result=owner.snapshot([],[])
        return next(row for row in result['templates'] if row['id']==UR3_BLOCK_TEMPLATE)

    def test_uses_published_qualification_without_revalidation_or_mutation(self):
        owner,resources,inventory=self.owner(self.profile());before=deepcopy(resources)
        choice=self.choice(owner)
        self.assertTrue(choice['automatic_collection'])
        self.assertEqual(choice['qualification_scope']['positions_tested'],5)
        self.assertEqual(resources,before)
        inventory.get_snapshot.assert_called_once_with()

    def test_missing_pending_unavailable_denied_or_unready_metadata_fails_closed(self):
        for case in ('missing','scope','pending','unavailable','denied','not-ready','readiness','scope-false','snapshot-error'):
            profile=self.profile();ready=True;error=None
            if case=='missing':profile=None
            elif case=='scope':profile.pop('automatic_teacher_scope')
            elif case=='pending':profile['status']='metadataPending'
            elif case=='unavailable':profile['available']=False
            elif case=='denied':profile.update(status='unavailable',reason='Access denied',issue=dict(kind='permissionDenied'))
            elif case=='not-ready':ready=False
            elif case=='readiness':profile['readiness']['automatic_teacher']=False
            elif case=='scope-false':profile['automatic_teacher_scope']['qualified']=False
            elif case=='snapshot-error':error='Access denied to metadata root'
            owner,resources,_=self.owner(profile,ready=ready,error=error);before=deepcopy(resources)
            with self.subTest(case=case):
                choice=self.choice(owner)
                self.assertFalse(choice['automatic_collection'])
                self.assertFalse(choice['qualification_scope']['qualified'])
                self.assertEqual(resources,before)

    def test_legacy_without_inventory_retains_direct_status(self):
        owner,resources,_=self.owner(self.profile());owner.runtime.inventory=None
        owner.resources=lambda:resources
        with patch('ur3_hand_e_teacher_gate.status',return_value=dict(qualified=True)) as status, \
             patch('workcell_catalog.catalogue',return_value=[]):
            choice=next(row for row in owner.snapshot([],[])['templates'] if row['id']==UR3_BLOCK_TEMPLATE)
        self.assertTrue(choice['automatic_collection']);status.assert_called_once_with()

    def test_command_admission_still_requires_fresh_qualification(self):
        task=dict(robot_profile_id=UR3_HAND_E_ID,workflow=default_workflow(UR3_BLOCK_TEMPLATE))
        environment=dict(id='dual-ur3-hande-fixed-bench-25mm-v1')
        with patch('ur3_hand_e_teacher_gate.require_qualified',side_effect=ValueError('fresh guard')) as guard:
            with self.assertRaisesRegex(ValueError,'fresh guard'):
                require_capture_scope(task,environment,automatic=True)
        guard.assert_called_once_with()


if __name__=='__main__':unittest.main()

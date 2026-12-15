"""Selected physical tasks cannot be replaced by checkpoint metadata."""
import copy
import unittest
from types import SimpleNamespace
from unittest.mock import Mock,patch

from studio_runtime import Owner
from studio_task_contract import selected_workflow,require_same_physical_task
from studio_models import validate
from task_workflows import default_workflow,CUSTOM_23_MEASURED_PLACEMENT_POSTURE


class PhysicalTaskBindings(unittest.TestCase):
    def definitions(self):
        workflow=default_workflow('pick-place-left');workflow['posture_profile']=CUSTOM_23_MEASURED_PLACEMENT_POSTURE
        workflow['collection'].update(seed=98105,target_episodes=15)
        workflow['collection']['variation'].update(position_jitter_m=0.,yaw_jitter_rad=0.)
        source=dict(id='legacy-model-task',title='Original',instruction='Use the left arm to place the block.',workflow=workflow)
        selected=dict(meta=dict(reference=dict(id='selected-task',version=1),name='Selected',description='Display description'),
            configuration=dict(template_id='pick-place-left',workflow=copy.deepcopy(workflow)),
            conditions=dict(timeout_sim_s=30.,xy_tolerance_mm=30.,minimum_lift_mm=35.,continuous_stable_s=.3,maximum_penetration_mm=2.))
        return source,selected

    def owner(self):
        owner=Owner.__new__(Owner);owner.model_ref=dict(id='model',version=1)
        owner.runtime=SimpleNamespace(request=Mock())
        return owner

    def test_only_completion_gates_and_display_labels_change_source_stays_exact(self):
        source,selected=self.definitions();before=copy.deepcopy(source);owner=self.owner()
        selected['meta'].update(name='Renamed',description='Another display description')
        selected['configuration']['instruction']='Please place the block using the left arm.'
        actual=owner.bind_task(dict(request=dict(model=owner.model_ref)),selected,model_manifest=dict(task=source))
        self.assertEqual(actual['workflow']['success']['timeout_seconds'],30.)
        self.assertEqual(actual['workflow']['success']['tolerance_m'],.03)
        self.assertEqual(actual['title'],'Renamed')
        self.assertEqual(actual['instruction'],selected['configuration']['instruction'])
        self.assertEqual(actual['studio_model_source_task'],before);self.assertEqual(source,before)
        self.assertEqual(actual['workflow'],selected_workflow(selected))

    def test_changed_object_target_side_domain_or_posture_rejected_before_binding(self):
        for field in ('object','target','side','variation','seed','posture'):
            with self.subTest(field=field):
                source,selected=self.definitions();owner=self.owner();workflow=selected['configuration']['workflow']
                if field=='object':workflow['success']['object_id']='other-block'
                elif field=='target':workflow['success']['target_id']='other-target'
                elif field=='side':
                    selected['configuration']['template_id']='reach-right';workflow=default_workflow('reach-right')
                    selected['configuration']['workflow']=workflow
                elif field=='variation':workflow['collection']['variation']['position_jitter_m']=.001
                elif field=='seed':workflow['collection']['seed']=42
                else:workflow['posture_profile']='another-posture'
                with self.assertRaises(ValueError):owner.bind_task(dict(request=dict(model=owner.model_ref)),selected,model_manifest=dict(task=source))
                owner.runtime.request.assert_not_called()

    def test_template_only_default_does_not_inherit_checkpoint_domain_to_self_validate(self):
        source,selected=self.definitions();selected['configuration'].pop('workflow')
        owner=self.owner()
        with self.assertRaisesRegex(ValueError,'collection.seed|collection.variation'):
            owner.bind_task(dict(request=dict(model=owner.model_ref)),selected,model_manifest=dict(task=source))
        owner.runtime.request.assert_not_called()

    def test_legacy_ids_and_narrative_are_not_physical_identity(self):
        source,selected=self.definitions()
        actual=dict(id='different-core-derived-id',instruction='Please use the left arm.',workflow=selected_workflow(selected))
        require_same_physical_task(source,actual)
        actual['workflow']['collection'].update(method='manual',target_episodes=50)
        require_same_physical_task(source,actual)

    def test_reach_target_position_domain_remains_frozen(self):
        source=dict(instruction='Reach with the left arm',workflow=default_workflow('reach-left'))
        selected=copy.deepcopy(source)
        selected['workflow']['collection']['variation']['target_offset_min_m'][0]+=.01
        with self.assertRaisesRegex(ValueError,'target_offset_min_m'):require_same_physical_task(source,selected)

    def test_act_provider_checks_physical_goal_even_when_instruction_is_identical(self):
        source,core=self.definitions();expected=dict(source,workflow=selected_workflow(core),observation_profile={},environment_contract={})
        expected['workflow']['success']['target_id']='new-target'
        manifest=dict(task=source,model_sha256='robot-hash',physics_contract={},observation_profile={},environment_contract={})
        with patch('studio_models.contract',return_value=(manifest,{},{})),patch('robot_contracts.require_robot_match'),patch('physics_contract.require_physics_contract'),patch('scene_profiles.normalize_observation_contract',side_effect=lambda value:value),patch('environment_catalog.normalize_environment_contract',side_effect=lambda value:value):
            with self.assertRaisesRegex(ValueError,'placement-target|success.target_id'):validate('unused','robot-hash',expected,{})


if __name__=='__main__':unittest.main()

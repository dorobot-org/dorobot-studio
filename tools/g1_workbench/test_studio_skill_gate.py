"""Stable activation gates apply to historical config refs and nested calls."""
import copy
import unittest
from unittest.mock import Mock

from studio_skill_gate import skill_is_enabled
from studio_agent import run_sequence,dependency_issues
import test_studio_agent as agent_fixtures


class SkillActivation(unittest.TestCase):
    def records(self):
        return dict(skill_instances={f'skill@{version}':dict(meta=dict(reference=dict(id='skill',version=version)),enabled=enabled)
            for version,enabled in ((1,True),(2,True),(10,False))})

    def test_latest_numeric_revision_migrates_one_stable_gate(self):
        resources=self.records()
        self.assertFalse(skill_is_enabled(resources,dict(id='skill',version=1)))
        resources['skill_activation']={'skill':True}
        self.assertTrue(skill_is_enabled(resources,dict(id='skill',version=10)))
        self.assertFalse(skill_is_enabled(resources,dict(id='skill',version=9)))
        resources['skill_activation']['skill']=False
        self.assertFalse(skill_is_enabled(resources,dict(id='skill',version=2)))

    def test_disabled_old_loaded_skill_cannot_invoke_but_can_unload(self):
        owner,context,reference=agent_fixtures.OrchestrationContracts().native_owner()
        context['resources']['skill_activation']={'skill':False}
        with self.assertRaisesRegex(ValueError,'activation gate'):owner.execute(context)
        owner.runtime.request.assert_not_called()
        context['request']['operation']='unload_skill'
        owner.execute(context)
        self.assertFalse(owner.loaded_skills)

    def test_removed_identity_blocks_all_versions_and_nested_dependencies(self):
        resources=self.records();resources['skill_activation']={'skill':True}
        resources['removed_skill_ids']=['skill']
        for version in (1,2,10):self.assertFalse(skill_is_enabled(resources,dict(id='skill',version=version)))
        owner,context,reference=agent_fixtures.OrchestrationContracts().native_owner()
        context['resources']['removed_skill_ids']=[reference['id']]
        with self.assertRaisesRegex(ValueError,'activation gate'):owner.execute(context)
        owner.runtime.request.assert_not_called()

    def test_nested_orchestration_rechecks_current_context_gate(self):
        owner,context,reference=agent_fixtures.OrchestrationContracts().native_owner()
        context['resources']['skill_activation']={'skill':True}
        def invoke(nested):
            context['resources']['skill_activation']['skill']=False
            return True,dict(assessment=dict(success=True)),'Measured'
        owner.execute=Mock(side_effect=invoke)
        step=dict(skill=reference,arguments={},simulation_stub=False)
        with self.assertRaisesRegex(ValueError,'activation gate'):
            run_sequence(owner,context,dict(parameters=dict(timeout_sim_s=30),steps=[step,copy.deepcopy(step)]))
        self.assertEqual(owner.execute.call_count,1)


if __name__=='__main__':unittest.main()

"""Ready means discarded cold-start dynamics have been reset, not timed out."""
from types import SimpleNamespace
import unittest
import numpy as np
from module_runtime import prepare_locomotion


class ModulePreparation(unittest.TestCase):
    def test_cold_step_finishes_before_ready_and_does_not_consume_first_observation(self):
        calls=[]
        class Env:
            physics=SimpleNamespace(time=0.)
            count=0;last_terminal=False
            def reset(self,**kwargs):
                calls.append(('reset',kwargs));self.physics.time=0.;self.count=0;self.last_terminal=False
                return np.array([1.,2.]),{}
            def step(self,action):
                calls.append(('step',action));self.physics.time=.02;self.count=1;self.last_terminal=True
        predictor=SimpleNamespace(predict=lambda observation:observation*2)
        observation,preparation=prepare_locomotion(Env(),predictor,[.8,0,0])
        self.assertEqual([c[0] for c in calls],['reset','step','reset'])
        self.assertEqual(calls[0][1],calls[-1][1]);np.testing.assert_equal(observation,[1.,2.])
        self.assertTrue(preparation['restored_initial_state']);self.assertEqual(preparation['discarded_steps'],1)

    def test_failed_reset_cannot_publish_ready(self):
        class Env:
            physics=SimpleNamespace(time=0.);count=0;last_terminal=False
            resets=0
            def reset(self,**kwargs):self.resets+=1;return np.array([float(self.resets)]),{}
            def step(self,action):pass
        with self.assertRaisesRegex(ValueError,'restore'):
            prepare_locomotion(Env(),SimpleNamespace(predict=lambda x:x),[0,0,0])

if __name__=='__main__':unittest.main()

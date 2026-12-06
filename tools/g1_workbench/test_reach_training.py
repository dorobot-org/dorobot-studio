"""Finite CPU PPO learner with real GPU physics; opt-in, no shared service."""
from test_support import requires_gpu_test
import json
from pathlib import Path
import tempfile
import unittest


@requires_gpu_test
class ReachTraining(unittest.TestCase):
    def test_cpu_checkpoint_can_continue_and_publish_real_test_report(self):
        from rl import run
        root=Path(__file__).resolve().parents[2]/'tmp/g1-workbench/tests';root.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=root) as temporary:
            output=Path(temporary)
            config=dict(kind='rl_train',device='cpu',steps=128,seed=731)
            run(dict(config,output=str(output/'first')))
            first=json.loads((output/'first/checkpoint.json').read_text(encoding='utf-8'))
            self.assertTrue(first['final']);self.assertEqual(first['training_step'],128)
            checkpoint=Path(first['directory'])/first['artifact']
            self.assertTrue(checkpoint.is_file())
            run(dict(config,output=str(output/'continued'),checkpoint=str(checkpoint)))
            continued=json.loads((output/'continued/checkpoint.json').read_text(encoding='utf-8'))
            self.assertEqual(continued['training_step'],256)
            summary=json.loads((output/'continued/training-summary.json').read_text(encoding='utf-8'))
            self.assertEqual(summary['execution']['device'],'cpu');self.assertEqual(summary['completed_steps'],128)
            run(dict(kind='rl_test',device='cpu',episodes=1,seed=731,output=str(output/'test'),
                     checkpoint=str(Path(continued['directory'])/continued['artifact'])))
            evaluation=json.loads((output/'test/evaluation.json').read_text(encoding='utf-8'))
            self.assertEqual(len(evaluation['results']),1)
            self.assertIn(evaluation['success_rate'],(0.,1.))
            self.assertTrue(json.loads((output/'test/rollout-000.json').read_text(encoding='utf-8')))
            # This tests a measured result, not that 256 timesteps solved the task.


if __name__=='__main__':unittest.main()

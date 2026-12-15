"""Real bounded worker failure/frozen-job checks; no service or training starts."""
import json
from pathlib import Path
import tempfile
import time
import unittest
from dataset import Store
from jobs import Jobs


class JobResults(unittest.TestCase):
    def test_worker_validation_failure_reaches_ui_and_preserves_frozen_task(self):
        root=Path(__file__).resolve().parents[2]/'tmp/g1-workbench/tests';root.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=root) as temporary:
            path=Path(temporary);store=Store(path/'data');task=store.save_task('verification','验证','Move the right gripper to the target.')
            jobs=Jobs(path/'jobs')
            try:
                started=jobs.start('validate',dict(task_id='verification',task_snapshot={'id':'injected'},episode_ids=['injected']),store.root)
                store.save_task('verification','Renamed after start','Move the left gripper to the target.')
                deadline=time.monotonic()+20
                while jobs.process and time.monotonic()<deadline:jobs.poll();time.sleep(.02)
                self.assertIsNone(jobs.process,'Finite validation worker did not finish')
                result=jobs.list()[0]
                self.assertEqual(result['status'],'failed')
                self.assertIn('No saved episodes',result['error'])
                self.assertFalse(result['validation']['valid'])
                self.assertEqual(result['config']['task_snapshot'],task)
                self.assertEqual(result['config']['episode_ids'],[])
                error=json.loads((path/'jobs'/started['id']/'error.json').read_text(encoding='utf-8'))
                self.assertEqual(error['message'],result['error'])
                self.assertEqual(store.task('verification')['instruction'],'Move the left gripper to the target.')
            finally:jobs.close()


if __name__=='__main__':unittest.main()

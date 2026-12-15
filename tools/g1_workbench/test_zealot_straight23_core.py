"""CPU-only tests for the source-migration publication boundary."""
import copy
import json
from pathlib import Path
import platform
import sys
import tempfile
import unittest
from unittest.mock import patch

import zealot_straight23_contract as contract
import zealot_straight23_stack as stack


class Straight23PublicationTests(unittest.TestCase):
    def setUp(self):
        scratch=stack.ROOT/'tmp'
        scratch.mkdir(exist_ok=True)
        self.area=tempfile.TemporaryDirectory(prefix='straight23-receipt-test-',dir=scratch)
        self.addCleanup(self.area.cleanup)
        self.data=Path(self.area.name)
        self.origin=stack.origin()
        (self.data/'policy-origin.json').write_text(json.dumps(self.origin),encoding='utf8')
        self.target={'task_identity':'test-only','recipe':'cpu-test-only'}
        self.scoring={'test-only':'0'*64}
        self.bins={k:('1'*64) for k in stack.NAMES}
        t=dict(platform=sys.platform,machine=platform.machine().lower(),native=self.bins,run_receipt_sha256='2'*64,
               results=[dict(seed=r['seed'],source_trace_sha256=r['trace_sha256'],target_trace_sha256='3'*64,
                             equal_record_counts=dict(TRACE=501,EFFORT=2000,CONTACT=500,SPHERE=1),
                             equal_record_sha256={k:'4'*64 for k in ['TRACE','EFFORT','CONTACT','SPHERE']},
                             strict_pass=True) for r in self.origin['results']])
        self.record=dict(schema='dorobot.straight23-source-migration.v1',source_evidence_sha256=self.origin['evidence_sha256'],
                         weights_sha256=self.origin['weights_sha256'],target=self.target,scoring=self.scoring,
                         targets=[t],release_approved=False)
        from contextlib import ExitStack
        patches=self.enterContext(ExitStack())
        patches.enter_context(patch.object(stack,'DATA',self.data))
        patches.enter_context(patch.object(stack,'STAMP',self.data/'build.json'))
        patches.enter_context(patch.object(stack,'identities',return_value=self.target))
        patches.enter_context(patch.object(contract,'scoring_identity',return_value=self.scoring))

    def write(self,r):
        (self.data/'native-migration.json').write_text(json.dumps(r),encoding='utf8')

    def test_missing_evidence_and_unrelated_weights(self):
        self.assertEqual(contract.promotion_readiness()['status'],'newSourcePendingMigration')
        self.assertEqual(contract.qualification('5'*64)['status'],'notEvaluated')

    def test_failed_or_truncated_migration_cannot_release(self):
        r=copy.deepcopy(self.record)
        r['release_approved']=True
        r['targets'][0]['results'][1]['equal_record_counts']['TRACE']=500
        self.write(r)
        self.assertFalse(contract.promotion_readiness()['available'])
        with self.assertRaises(ValueError):contract.qualification(self.origin['weights_sha256'])

    def test_release_requires_review_and_local_artifact_match(self):
        self.write(self.record)
        self.assertEqual(contract.promotion_readiness()['status'],'migrationVerifiedPendingRelease')
        self.assertFalse(contract.promotion_readiness()['available'])
        self.record['release_approved']=True
        self.write(self.record)
        stack.STAMP.write_text(json.dumps(dict(source=self.target,artifacts=self.bins)),encoding='utf8')
        with patch.object(stack,'executable',side_effect=lambda k:self.data/k):
            for k in self.bins:(self.data/k).write_bytes(k.encode())
            self.assertFalse(contract.promotion_readiness()['available'])
            hashes={k:stack.sha(self.data/k) for k in self.bins}
            self.record['targets'][0]['native']=hashes
            self.write(self.record)
            stack.STAMP.write_text(json.dumps(dict(source=self.target,artifacts=hashes)),encoding='utf8')
            self.assertTrue(contract.promotion_readiness()['available'])

if __name__=='__main__':unittest.main()

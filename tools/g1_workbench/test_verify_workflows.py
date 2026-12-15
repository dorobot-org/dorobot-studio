"""Verification must refuse to consume a user's paused or pending operation."""
import sys
import unittest
from verify_workflows import Verification
from identity import ROOT,SCHEMA,source_revision


class VerificationOwnership(unittest.TestCase):
    def test_preflight_rejects_active_and_paused_user_work_before_any_write(self):
        base=dict(schema=SCHEMA,project_root=str(ROOT),platform=sys.platform,source_revision=source_revision(),phase='paused',jobs=[])
        for work in ({'collection':True},{'policy':{'status':'ready'}},{'module_session':{'phase':'paused'}},
                     {'native_operation':{'phase':'paused'}},{'orchestration':{'active':{'phase':'review'}}},
                     {'orchestration':{'active':{'phase':'executing'}}}):
            verifier=Verification.__new__(Verification);verifier.report={'source_revision':base['source_revision']}
            verifier.state=lambda:dict(base,**work)
            verifier.record=lambda *a,**k:self.fail('No mutation/evidence write should precede refusal')
            with self.subTest(work=work),self.assertRaisesRegex(ValueError,'user work'):verifier.preflight()

    def test_stale_runtime_is_rejected_before_creating_verification_tasks(self):
        verifier=Verification.__new__(Verification);verifier.report={'source_revision':'new'}
        verifier.state=lambda:dict(schema=SCHEMA,project_root=str(ROOT),platform=sys.platform,source_revision='old',phase='paused')
        with self.assertRaisesRegex(ValueError,'stale'):verifier.preflight()


if __name__=='__main__':unittest.main()

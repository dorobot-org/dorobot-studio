"""Reproducible canonical URDF/calibration preparation; no legacy engine required."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import numpy as np
import assembly
from assets import ROOT,ASSETS


class AssemblyPreparation(unittest.TestCase):
    def cameras(self):
        frames=json.loads((ASSETS/'sources/official-frames.json').read_text(encoding='utf-8'))
        return assembly.camera_calibration(assembly.cameras_from_d405_bracket(frames))

    def test_intrinsics_are_engine_independent_and_retain_current_calibration(self):
        cameras=self.cameras();previous=json.loads((ASSETS/'assembly.json').read_text(encoding='utf-8'))['cameras']
        self.assertEqual(set(cameras),set(previous))
        for name,spec in cameras.items():
            prior=previous[name]
            self.assertEqual({k:v for k,v in spec.items() if k!='intrinsics'},{k:v for k,v in prior.items() if k!='intrinsics'})
            np.testing.assert_allclose(spec['intrinsics'],prior['intrinsics'],rtol=0,atol=1e-9)
            self.assertEqual((spec['width'],spec['height']),(640,480))
            np.testing.assert_allclose(spec['intrinsics'],[[337.20964008990796,0,320],[0,432.97146126514167,240],[0,0,1]],rtol=0,atol=1e-9)
        with self.assertRaises(ValueError):assembly.camera_calibration({'test':dict(cameras['head'],vfov=180)})

    def test_recipe_reproduces_canonical_urdf_and_refuses_structural_overwrite(self):
        base=ROOT/'tmp/g1-workbench/tests';base.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=base) as folder:
            candidate=Path(folder)/'g1.urdf';assembly.build_urdf(self.cameras(),candidate)
            expected=(ASSETS/'g1_workbench.urdf').read_bytes().replace(b'\r\n',b'\n')
            self.assertEqual(candidate.read_bytes(),expected)
            candidate.write_bytes(expected.replace(b'\n',b'\r\n'));before=candidate.read_bytes()
            assembly.build_urdf(self.cameras(),candidate);self.assertEqual(candidate.read_bytes(),before)
            altered=before.replace(b'name="g1_workbench_dex1_rgbd"',b'name="changed"');candidate.write_bytes(altered)
            with self.assertRaisesRegex(ValueError,'original preserved'):assembly.build_urdf(self.cameras(),candidate)
            self.assertEqual(candidate.read_bytes(),altered)

    def test_default_preparation_never_regenerates_legacy_mjcf(self):
        files=[ASSETS/'g1_workbench.urdf',ASSETS/'flat_fixed.xml',ASSETS/'flat_floating.xml']
        previous={p:p.read_bytes() for p in files if p.exists()}
        with patch.object(assembly,'build_mjcf',side_effect=AssertionError('Legacy exporter was called')),redirect_stdout(io.StringIO()):assembly.main([])
        self.assertEqual(previous,{p:p.read_bytes() for p in previous})
        manifest=json.loads((ASSETS/'assembly.json').read_text(encoding='utf-8'))
        self.assertEqual({m['base_mode'] for m in manifest['models']},{'fixed','floating'})
        self.assertTrue(all(m['physics_contract']['engine']['id']=='dimforge.nexus' for m in manifest['models']))
        with self.assertRaisesRegex(ValueError,'cannot overwrite canonical'):
            assembly.build_mjcf(files[0],self.cameras(),False,output_directory=ASSETS)


if __name__=='__main__':unittest.main()

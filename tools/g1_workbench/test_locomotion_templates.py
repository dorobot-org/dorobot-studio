"""Runtime recipe metadata must work without site packages or training wheels."""
import json
from pathlib import Path
import subprocess
import sys
import unittest


class PureLocomotionTemplates(unittest.TestCase):
    def test_runtime_only_import_without_site_packages(self):
        path=str(Path(__file__).with_name('locomotion_templates.py'))
        script=('import runpy,json,sys,pathlib; sys.path.insert(0,str(pathlib.Path(sys.argv[1]).parent)); module=runpy.run_path(sys.argv[1]); '
                'recipes=module["task_templates"](); '
                'assert not ({"torch","gymnasium","numpy","nexus3d","safetensors"} & set(sys.modules)); '
                'print(json.dumps(recipes))')
        result=subprocess.run([sys.executable,'-I','-S','-c',script,path],check=True,
                              capture_output=True,text=True,encoding='utf-8',timeout=10)
        recipes=json.loads(result.stdout)
        by_id={recipe['id']:recipe for recipe in recipes}
        self.assertEqual(len(by_id),8)
        for key in ('rl-standing','rl-velocity','rl-turning'):
            recipe=by_id[key]
            self.assertEqual(recipe['config']['task'],recipe['task'])
            self.assertEqual(recipe['config']['num_envs'],1)
            self.assertFalse(recipe['trained_model_available'])
        self.assertIsNone(by_id['rl-acceleration-running']['config'])
        native=by_id['rl-zealot-reference']
        self.assertEqual(native['config']['backend'],'zealot-nexus')
        self.assertEqual(native['config']['num_envs'],32)
        self.assertFalse(native['trained_model_available'])
        walk=by_id['rl-zealot-walk23']
        self.assertEqual(walk['config']['iterations'],500)
        self.assertEqual(walk['config']['num_envs'],256)
        self.assertEqual(walk['config']['seed'],231129)
        self.assertNotIn('steps',walk['config'])
        self.assertEqual(walk['task']['command'],[.3,0.,0.])
        self.assertFalse(walk['trained_model_available'])
        straight=by_id['rl-zealot-straight23']
        self.assertEqual(straight['config']['profile'],'zealot-g1-walk23-straight')
        self.assertEqual(straight['config']['iterations']*256*24,3072000)
        self.assertEqual(straight['available'],straight['promotion_readiness']['available'])
        self.assertFalse(straight['trained_model_available'])
        stand=by_id['rl-zealot-stand23']
        self.assertEqual(stand['config']['profile'],'zealot-g1-stand23')
        self.assertEqual(stand['config']['command'],[0.,0.,0.])
        self.assertEqual(stand['evaluation_cases'],[dict(name='standing',command=[0.,0.,0.],seconds=10.)])
        self.assertFalse(stand['trained_model_available'])


if __name__=='__main__':unittest.main()

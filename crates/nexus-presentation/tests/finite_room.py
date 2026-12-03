"""Actual workshop/G1 first-frame regression. No server, physics or GUI."""
import argparse
import importlib.machinery
import importlib.util
import json
from pathlib import Path
import sys

import numpy as np
from PIL import Image


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--module', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--scene', default='workshop-four-stations',
                        choices=['workshop-four-stations','workshop-four-stations-realistic'])
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    root = Path(__file__).resolve().parents[3]
    sys.path.insert(0, str(root / 'tools/g1_workbench'))
    from presentation_scene import PresentationScene
    from assets import ASSETS
    from nexus_model import model_contract, forward_kinematics, scene_document, home_position
    from environment_catalog import load_environment, environment_contract
    from environment_runtime import object_matrix
    from rendering import SceneDescription, SceneSnapshot, OrbitView

    loader = importlib.machinery.ExtensionFileLoader('nexus_presentation', str(args.module.resolve()))
    spec = importlib.util.spec_from_loader('nexus_presentation', loader)
    native = importlib.util.module_from_spec(spec)
    loader.exec_module(native)
    _, digest = model_contract()
    environment = load_environment(args.scene)
    q = {j.attrib['name']: home_position(j.attrib['name']) for j in scene_document().findall('joint')
         if j.attrib['type'] != 'fixed'}
    poses = forward_kinematics(q)
    cameras = json.loads((ASSETS / 'assembly.json').read_text(encoding='utf8'))['cameras']
    scene = SceneDescription(digest, {'urdf': ASSETS / 'g1_workbench.urdf'}, cameras, environment=environment)
    snapshot = SceneSnapshot(digest, 0, 0., q, {k: v.tolist() for k, v in poses.items()},
        {name: poses[name + '_camera_optical'].tolist() for name in cameras}, None,
        environment=dict(contract=environment_contract(environment),
                         world_from_objects={o['id']: object_matrix(o).tolist() for o in environment['objects']}))
    renderer = PresentationScene(scene, native_factory=native.PresentationRenderer)
    try:
        view = OrbitView(lookat=np.array([0., 0., .9]), distance=15.5, elevation=-32., azimuth=135.)
        # Deliberately no caller-side warmup: this exact call used to return
        # clear RGB with nonempty AOVs on a newly assembled complex scene.
        first, labels = renderer.render(snapshot, 'overview', view, True, True)
        assert np.unique(first.rgb.reshape(-1, 3), axis=0).shape[0] > 256
        foreground = labels != 0
        assert np.count_nonzero(foreground) > labels.size // 4
        assert np.all(first.depth[foreground] > 0)
        robot = (labels > 0) & (labels < 1000)
        assert np.count_nonzero(robot) > 200
        assert np.unique(first.rgb[robot], axis=0).shape[0] > 16
        first_info = renderer.native.info()
        assert first_info['warmup_count'] == 1
        assert first_info['render_pass_count'] == 2
        second, second_labels = renderer.render(snapshot, 'overview', view, True, True)
        second_info = renderer.native.info()
        assert second_info['warmup_count'] == 1
        assert second_info['render_pass_count'] == 3
        np.testing.assert_array_equal(first.rgb, second.rgb)
        np.testing.assert_array_equal(first.depth, second.depth)
        np.testing.assert_array_equal(labels, second_labels)
        Image.fromarray(first.rgb).save(args.output / 'first-room-rgb.png')
        checks = ['first_rgb_has_scene_colors', 'first_seg_has_scene_geometry', 'first_depth_matches_foreground',
                  'first_robot_mask_nonempty', 'first_robot_rgb_nonempty', 'first_warmup_once', 'first_two_rgb_passes',
                  'steady_has_no_extra_warmup', 'steady_one_rgb_pass', 'first_steady_rgb_equal',
                  'first_steady_depth_equal', 'first_steady_seg_equal']
        report = dict(passed=len(checks), checks=checks, environment=environment_contract(environment),
                      first_call_rgb_nonempty=True, first_call_depth_seg_nonempty=True,
                      first_matches_steady_frame=True, first=first_info, second=second_info,
                      rgb_shape=list(first.rgb.shape), foreground_pixels=int(foreground.sum()),
                      robot_pixels=int(robot.sum()))
        (args.output / 'room-report.json').write_text(json.dumps(report, indent=2), encoding='utf8')
        print(json.dumps(report))
    finally:
        renderer.close()


if __name__ == '__main__':
    main()

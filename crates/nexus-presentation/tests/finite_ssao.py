"""Finite AO regression: flat grazing floor versus genuine box/floor contact.

One renderer in one owning process; no GUI/server. The AO-off frames are
diagnostic references only. The renderer finishes with AO enabled.
"""
import argparse
import importlib.machinery
import importlib.util
import json
from pathlib import Path

import numpy as np
from PIL import Image


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--module', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    loader = importlib.machinery.ExtensionFileLoader('nexus_presentation', str(args.module.resolve()))
    spec = importlib.util.spec_from_loader('nexus_presentation', loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    renderer = module.PresentationRenderer(1280, 960)
    checks = []

    def check(name, value):
        if not value:
            raise AssertionError(name)
        checks.append(name)

    def render(width=1280, height=960, appearance='day', eye=(0., 1.55, 3.2)):
        frame = renderer.render(width, height, list(eye), [0., 1., 0.], [0., 1., 0.],
                                np.deg2rad(45.), .05, 30., appearance, True, True)
        return dict(rgb=np.frombuffer(frame['rgb'], np.uint8).reshape(height, width, 3),
                    depth=frame['depth'], labels=np.frombuffer(frame['segmentation'], np.uint32).reshape(height, width))

    try:
        check('ao_enabled_by_default', renderer.info()['ssao'] is True)
        # Constant ambient/albedo isolate real AO from light shadows, normal
        # textures, mip levels, exposure adaptation and IBL reflections.
        renderer.configure_lighting(dict(lights=[], ambient=.8, environment=0., background=[.05]*3),
                                    dict(lights=[], ambient=.25, environment=0., background=[.02]*3))
        floor = [[-6., 0., 8.], [6., 0., 8.], [6., 0., -8.], [-6., 0., -8.]]
        renderer.add_mesh('floor', floor, [[0, 1, 2], [0, 2, 3]], normals=[[0., 1., 0.]]*4,
                          rgba=[.45, .45, .45, 1.], casts_shadows=False, segmentation_id=101)
        flat_on = render()
        renderer.set_ssao_enabled(False)
        check('ao_explicit_quality_switch', renderer.info()['ssao'] is False)
        flat_off = render()
        check('ao_switch_preserves_flat_geometry', flat_on['depth'] == flat_off['depth'] and
              np.array_equal(flat_on['labels'], flat_off['labels']))
        difference = flat_off['rgb'].astype(float).mean(axis=2) - flat_on['rgb'].astype(float).mean(axis=2)
        region = np.zeros(difference.shape, bool)
        region[672:912, 128:1152] = True
        region &= flat_on['labels'] == 101
        rows = np.array([difference[y, region[y]].mean() for y in range(672, 912)
                         if region[y].sum() > 500])
        check('grazing_floor_roi_is_visible', len(rows) > 200)
        span = float(np.percentile(rows, 95) - np.percentile(rows, 5))
        row_step = float(np.max(np.abs(np.diff(rows))))
        check('isolated_floor_has_no_false_ao', float(difference[region].mean()) < 1.0)
        check('grazing_floor_has_no_dark_row_bands', span < .75 and row_step < 1.0)
        Image.fromarray(flat_on['rgb']).save(args.output / 'flat-ao-on.png')
        Image.fromarray(flat_off['rgb']).save(args.output / 'flat-ao-off-reference.png')

        # A real box touches the plane. Ambient occlusion must remain present
        # outside its silhouette; removing the effect would fail this check.
        vertices = [[x, y, z] for y in [0., .45] for z in [-.225, .225] for x in [-.225, .225]]
        triangles = [[0, 1, 3], [0, 3, 2], [4, 6, 7], [4, 7, 5],
                     [0, 4, 5], [0, 5, 1], [2, 3, 7], [2, 7, 6],
                     [0, 2, 6], [0, 6, 4], [1, 5, 7], [1, 7, 3]]
        renderer.add_mesh('contact-box', vertices, triangles, rgba=[.35, .35, .35, 1.],
                          casts_shadows=False, segmentation_id=102)
        contact_off = render()
        renderer.set_ssao_enabled(True)
        contact_on = render()
        contact_difference = contact_off['rgb'].astype(float).mean(axis=2) - contact_on['rgb'].astype(float).mean(axis=2)
        contact_mask = contact_on['labels'] == 101
        dark_contact_pixels = int(np.count_nonzero(contact_mask & (contact_difference > 1.)))
        check('genuine_contact_ao_is_retained', dark_contact_pixels > 20)
        check('ao_switch_preserves_contact_geometry', contact_on['depth'] == contact_off['depth'] and
              np.array_equal(contact_on['labels'], contact_off['labels']))
        Image.fromarray(contact_on['rgb']).save(args.output / 'contact-ao-on.png')
        Image.fromarray(contact_off['rgb']).save(args.output / 'contact-ao-off-reference.png')
        resized = render(640, 480)
        check('ao_resize_still_renders_geometry', resized['rgb'].shape == (480, 640, 3) and
              np.count_nonzero(resized['labels'] == 102) > 50)
        night = render(640, 480, 'night')
        check('night_keeps_geometry_and_ao_enabled', renderer.info()['ssao'] is True and
              np.array_equal(night['labels'], resized['labels']) and not np.array_equal(night['rgb'], resized['rgb']))
        yawed = render(640, 480, eye=(1.1, 1.55, 3.2))
        check('view_rotation_updates_geometric_normals', np.count_nonzero(yawed['labels'] == 102) > 50 and
              not np.array_equal(yawed['labels'], resized['labels']))
        report = dict(passed=len(checks), checks=checks, flat_row_darkening_span=span,
                      flat_max_row_step=row_step, contact_darkened_pixels=dark_contact_pixels,
                      info=renderer.info())
        (args.output / 'ssao-report.json').write_text(json.dumps(report, indent=2), encoding='utf8')
        print(json.dumps(report))
    finally:
        renderer.close()


if __name__ == '__main__':
    main()

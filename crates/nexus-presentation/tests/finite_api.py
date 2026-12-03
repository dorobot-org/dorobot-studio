"""Finite native GPU/API probe; one renderer in one disposable owning process.

Run with the project mise Python and explicit module/output paths. This opens no
window or service. The caller must check process exit status as well as JSON.
"""
import argparse
import importlib.machinery
import importlib.util
import json
import io
import hashlib
from pathlib import Path

import numpy as np
from PIL import Image


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--module', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--materials', type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    loader = importlib.machinery.ExtensionFileLoader('nexus_presentation', str(args.module.resolve()))
    spec = importlib.util.spec_from_loader('nexus_presentation', loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    results = []

    def check(name, condition):
        if not condition:
            raise AssertionError(name)
        results.append(name)

    def rejects(name, kind, fn):
        try:
            fn()
        except kind:
            results.append(name)
        else:
            raise AssertionError(name)

    rejects('invalid_dimensions_before_gpu', ValueError, lambda: module.PresentationRenderer(0, 240))
    material = None
    hdr = None
    if args.materials:
        catalog = json.loads(args.materials.read_text(encoding='utf8'))
        hdr = str(args.materials.parent / catalog['environment']['file'])
        material = catalog['materials']['wood']
    renderer = module.PresentationRenderer(320, 240, hdr)
    rejects('one_renderer_per_worker', RuntimeError, lambda: module.PresentationRenderer(32, 32))
    vertices = [[-0.7, -0.7, 0], [0.7, -0.7, 0], [0.7, 0.7, 0], [-0.7, 0.7, 0]]
    triangles = [[0, 1, 2], [0, 2, 3]]
    uvs = [[0, 0], [1, 0], [1, 1], [0, 1]]
    normals = [[0, 0, 1]] * 4
    renderer.add_mesh('quad', vertices, triangles, uvs=uvs, normals=normals,
                      rgba=[0.4, 0.35, 0.25, 1], segmentation_id=37)
    rejects('duplicate_key', ValueError, lambda: renderer.add_mesh('quad', vertices, triangles))
    rejects('index_bounds', ValueError, lambda: renderer.add_mesh('bad', vertices, [[0, 1, 9]]))
    rejects('uv_length', ValueError, lambda: renderer.add_mesh('bad', vertices, triangles, uvs=[[0, 0]]))
    rejects('material_range', ValueError, lambda: renderer.add_mesh('bad', vertices, triangles, metallic=2))

    def render(width=320, height=240, appearance='day', depth=True, segmentation=True):
        return renderer.render(width, height, [0, 0, 3], [0, 0, 0], [0, 1, 0], 0.8, 0.01, 10,
                               appearance, depth, segmentation)

    first = render()
    check('first_generation_warms_once', renderer.info()['warmup_count'] == 1 and renderer.info()['render_pass_count'] == 2)
    rgb = np.frombuffer(first['rgb'], dtype=np.uint8).reshape(240, 320, 3)
    depth = np.frombuffer(first['depth'], dtype=np.float32).reshape(240, 320)
    labels = np.frombuffer(first['segmentation'], dtype=np.uint32).reshape(240, 320)
    check('packed_rgb24', len(first['rgb']) == 320 * 240 * 3)
    check('actual_shaded_geometry', len(np.unique(rgb.reshape(-1, 3), axis=0)) > 16)
    check('optical_z_metric_depth', np.max(np.abs(depth[labels == 37] - 3)) < 1e-4)
    check('segmentation_id', labels[120, 160] == 37)
    check('zero_aux_background', depth[0, 0] == 0 and labels[0, 0] == 0)
    Image.fromarray(rgb).save(args.output / 'quad-day.png')
    transform = np.eye(4, dtype=np.float32)
    transform[0, 3] = 0.9
    renderer.set_transform('quad', transform.ravel().tolist())
    moved = render()
    check('transform_frame_has_no_warmup', renderer.info()['warmup_count'] == 1 and renderer.info()['render_pass_count'] == 3)
    moved_labels = np.frombuffer(moved['segmentation'], dtype=np.uint32).reshape(240, 320)
    check('rowmajor_dynamic_transform', np.where(moved_labels == 37)[1].mean() > np.where(labels == 37)[1].mean() + 35)
    rejects('matrix_affine_validation', ValueError, lambda: renderer.set_transform('quad', [0] * 16))
    renderer.set_visible('quad', False)
    hidden = render()
    check('hide_affects_same_frame_aux', not np.frombuffer(hidden['segmentation'], dtype=np.uint32).any())
    hidden_warmups = renderer.info()['warmup_count']
    renderer.set_visible('quad', False)
    render()
    check('unchanged_visibility_does_not_warm', renderer.info()['warmup_count'] == hidden_warmups)
    renderer.set_visible('quad', True)
    renderer.set_transform('quad', np.eye(4).ravel().tolist())
    resized = render(400, 260)
    check('resize_rgb_and_aux', len(resized['rgb']) == 400*260*3 and len(resized['depth']) == 400*260*4)
    resized_warmups = renderer.info()['warmup_count']
    render(400, 260)
    check('same_size_frame_does_not_warm', renderer.info()['warmup_count'] == resized_warmups)
    night = render(appearance='night', depth=False, segmentation=False)
    check('aux_opt_in_only', night['depth'] is None and night['segmentation'] is None)
    check('appearance_actual_pixels', first['rgb'] != night['rgb'])
    Image.frombytes('RGB', (320, 240), night['rgb']).save(args.output / 'quad-night.png')

    check('remove_mesh', renderer.remove_mesh('quad'))
    check('remove_missing_mesh', not renderer.remove_mesh('quad'))
    empty = render(depth=False, segmentation=False)
    check('hdri_lights_without_background_photo', len(np.unique(
        np.frombuffer(empty['rgb'], dtype=np.uint8).reshape(-1, 3), axis=0)) == 1)
    # Three visible vertices beyond index 65535 detect accidental u16 truncation.
    high_vertices = [[0, 0, 0]] * 70000 + vertices[:3]
    renderer.add_mesh('high-index', high_vertices, [[70000, 70001, 70002]], segmentation_id=53)
    high = render()
    check('real_u32_mesh_indices', np.count_nonzero(np.frombuffer(high['segmentation'], dtype=np.uint32) == 53) > 1000)
    renderer.remove_mesh('high-index')

    count_before_invalid = renderer.info()['mesh_count']
    rejects('normal_strength_range', ValueError, lambda: renderer.add_mesh(
        'invalid-strength', vertices, triangles, normal_strength=-.1))
    rejects('normal_strength_finite', ValueError, lambda: renderer.add_mesh(
        'invalid-strength', vertices, triangles, normal_strength=float('nan')))
    rejects('roughness_scale_range', ValueError, lambda: renderer.add_mesh(
        'invalid-strength', vertices, triangles, roughness_scale=0))
    check('invalid_surface_parameters_are_atomic', renderer.info()['mesh_count'] == count_before_invalid)

    if material:
        paths = {k: str(args.materials.parent / material[k]) for k in ('base_color', 'normal', 'roughness')}
        renderer.add_mesh('wood', vertices, triangles, uvs=uvs, normals=normals,
                          texture_path=paths['base_color'], normal_path=paths['normal'],
                          roughness_path=paths['roughness'], metallic=0.0, segmentation_id=67)
        wood = render()
        Image.frombytes('RGB', (320, 240), wood['rgb']).save(args.output / 'wood-pbr.png')
        wood_pixels = np.frombuffer(wood['rgb'], dtype=np.uint8).reshape(-1, 3)[
            np.frombuffer(wood['segmentation'], dtype=np.uint32) == 67]
        check('real_asset_material_chain', len(np.unique(wood_pixels, axis=0)) > 16)
        renderer.remove_mesh('wood')

        original_hashes = {key: hashlib.sha256(Path(path).read_bytes()).hexdigest()
                           for key, path in paths.items()}

        def variant_images(left, right):
            # Both variants retain their GPU textures simultaneously. If the
            # cache ignores strength/scale, the second will reuse wrong pixels.
            common = dict(uvs=uvs, normals=normals, rgba=[.45, .45, .45, 1], metallic=.75,
                          texture_path=paths['base_color'], normal_path=paths['normal'],
                          roughness_path=paths['roughness'], segmentation_id=79, casts_shadows=False)
            for key, parameters in [('variant-left', left), ('variant-right', right)]:
                renderer.add_mesh(key, vertices, triangles, **(common | parameters))
            try:
                renderer.set_visible('variant-right', False)
                a = render(depth=False, segmentation=False)['rgb']
                renderer.set_visible('variant-left', False)
                renderer.set_visible('variant-right', True)
                b = render(depth=False, segmentation=False)['rgb']
                return a, b
            finally:
                renderer.remove_mesh('variant-left')
                renderer.remove_mesh('variant-right')

        a, b = variant_images({}, dict(normal_strength=1., roughness_scale=1.))
        check('default_surface_scales_preserve_pixels', a == b)
        a, b = variant_images(dict(normal_strength=0.), dict(normal_path=None))
        check('zero_normal_strength_uses_geometric_normal', a == b)
        a, b = variant_images(dict(normal_strength=.2), dict(normal_strength=1.8))
        check('normal_strength_changes_pixels_and_cache_identity', a != b)
        a, b = variant_images(dict(normal_strength=0., roughness_scale=.2),
                              dict(normal_strength=0., roughness_scale=1.8))
        check('roughness_scale_changes_pixels_and_cache_identity', a != b)
        no_maps = dict(texture_path=None, normal_path=None, roughness_path=None)
        a, b = variant_images(no_maps | dict(roughness_scale=.3),
                              no_maps | dict(roughness_scale=1.5))
        check('roughness_scale_applies_to_scalar_without_map', a != b)
        check('original_material_assets_unchanged', original_hashes == {
            key: hashlib.sha256(Path(path).read_bytes()).hexdigest() for key, path in paths.items()})

    # Fixed geometry, independent per-mesh PBR factors and emission must alter RGB.
    samples = []
    for key, metallic, roughness, emissive in [('matte', 0, .85, [0, 0, 0]),
                                               ('metal', 1, .1, [0, 0, 0]),
                                               ('emissive', 0, .85, [2, .1, .1])]:
        renderer.add_mesh(key, vertices, triangles, normals=normals, rgba=[.4, .4, .4, 1],
                          metallic=metallic, roughness=roughness, emissive=emissive)
        sample = render(depth=False, segmentation=False)
        samples.append(sample['rgb'])
        renderer.remove_mesh(key)
    check('pbr_and_emission_change_pixels', len(set(samples)) == 3)
    # Reusing a removed key must not hit a global name cache with old pixels.
    texture_samples = []
    for color in [(255, 20, 10), (10, 30, 255)]:
        encoded = io.BytesIO()
        Image.new('RGB', (4, 4), color).save(encoded, format='PNG')
        renderer.add_mesh('reused', vertices, triangles, uvs=uvs, normals=normals,
                          texture_bytes=encoded.getvalue())
        texture_samples.append(render(depth=False, segmentation=False)['rgb'])
        renderer.remove_mesh('reused')
    check('removed_key_gets_new_texture', texture_samples[0] != texture_samples[1])
    check('removed_mesh_releases_texture_owner', renderer.info()['live_cached_textures'] == 0)
    # Scene-authored lighting: a cool directional day key, warm local night
    # spot, and a bounded point fill. No renderer room coordinates are involved.
    day_rig = dict(lights=[dict(kind='directional', direction=[0, -.4, -1],
        color=[.65, .85, 1.], intensity=3., shadows=True)], ambient=0., environment=0.)
    night_rig = dict(lights=[dict(kind='spot', position=[0, 0, 2], direction=[0, 0, -1],
        color=[1., .48, .12], intensity=4., range=4., inner_angle=.25, outer_angle=.65, shadows=True),
        dict(kind='point', position=[1, 0, 1.5], color=[.2, .3, 1.], intensity=.2, range=2.5)],
        ambient=.005, environment=0.)
    renderer.configure_lighting(day_rig, night_rig)
    check('bounded_configured_lights', renderer.info()['day_light_count'] == 1 and
          renderer.info()['night_light_count'] == 2 and renderer.info()['night_shadow_casters'] == 1)
    renderer.add_mesh('lit-surface', vertices, triangles, normals=normals,
                      rgba=[.4, .4, .4, 1], casts_shadows=False, segmentation_id=71)
    day_lit = render()
    warmed = renderer.info()['warmup_count']
    repeated = render()
    check('steady_rig_reuses_nodes_and_pipeline', warmed == renderer.info()['warmup_count'] and
          day_lit['rgb'] == repeated['rgb'])
    rejects('raster_area_light_rejected', ValueError, lambda: renderer.configure_lighting(
        dict(lights=[dict(kind='area')]), night_rig))
    rejects('light_count_budget', ValueError, lambda: renderer.configure_lighting(
        dict(lights=[dict(kind='point')] * 9), night_rig))
    rejects('weighted_shadow_atlas_budget', ValueError, lambda: renderer.configure_lighting(
        dict(lights=[dict(kind='directional', shadows=True)] * 3), night_rig))
    rejects('point_shadow_budget', ValueError, lambda: renderer.configure_lighting(
        day_rig, dict(lights=[dict(kind='point', shadows=True)])))
    rejects('invalid_spot_cones', ValueError, lambda: renderer.configure_lighting(
        day_rig, dict(lights=[dict(kind='spot', inner_angle=.8, outer_angle=.4)])))
    for field, value in [('contrast', float('nan')), ('contrast', 2.),
                         ('saturation', -1.), ('shadow_softness', .5),
                         ('shadow_softness', 2.1)]:
        rejects(f'invalid_finish_{field}_{value}', ValueError, lambda: renderer.configure_lighting(
            day_rig, night_rig | {field: value}))
    after_invalid = render()
    check('invalid_rig_does_not_mutate_scene', day_lit['rgb'] == after_invalid['rgb'] and
          warmed == renderer.info()['warmup_count'])
    night_lit = render(appearance='night')
    check('local_night_lighting_changes_surface',
          np.any(np.frombuffer(day_lit['rgb'], np.uint8).reshape(240, 320, 3)[120, 160] !=
                 np.frombuffer(night_lit['rgb'], np.uint8).reshape(240, 320, 3)[120, 160]))
    check('lighting_does_not_change_depth_or_labels', day_lit['depth'] == night_lit['depth'] and
          day_lit['segmentation'] == night_lit['segmentation'])
    renderer.remove_mesh('lit-surface')
    # The realistic room needs a four-cascade sun plus four task-light spots.
    budget_day = dict(lights=[dict(kind='directional', shadows=True),
                             dict(kind='directional', intensity=.2, shadows=False)] +
                     [dict(kind='spot', position=[x, 0, 2], direction=[0, 0, -1], shadows=True)
                      for x in [-.6, -.2, .2, .6]])
    budget_night = dict(lights=[dict(kind='spot', position=[x, 0, 2], direction=[0, 0, -1], shadows=True)
                               for x in [-.8, -.4, 0, .4, .8]])
    renderer.configure_lighting(budget_day, budget_night)
    budget_info = renderer.info()
    check('pcf_uses_undilated_optimized_kernel', budget_info['shadow_softness_pcf'] == 1.0 and
          budget_info['shadow_resolution'] == 2048)
    check('day_dir_and_four_spots_fit_eight_layers', budget_info['shadow_atlas_layers'] == 8 and
          budget_info['day_light_count'] == 6 and budget_info['day_shadow_requested_layers'] == 8)
    check('night_five_shadow_spots_fit_budget', budget_info['night_shadow_requested_layers'] == 5)

    # Two real shadow maps must darken a receiver outside the blocker silhouette.
    # Only light shadow flags differ; geometry, camera, depth and labels stay put.
    spots = [dict(kind='spot', position=[x, 0, 2], direction=[0, 0, -1], intensity=2.,
                  range=4., inner_angle=.3, outer_angle=.85, shadows=True) for x in [-.7, .7]]
    shadow_rig = dict(lights=spots, ambient=0., environment=0.)
    renderer.configure_lighting(shadow_rig, shadow_rig)
    renderer.add_mesh('shadow-receiver', vertices, triangles, normals=normals,
                      rgba=[.5, .5, .5, 1], casts_shadows=False, segmentation_id=83)
    blocker = [[x * .22, y * .22, .4] for x, y, _ in vertices]
    renderer.add_mesh('shadow-blocker', blocker, triangles, normals=normals,
                      rgba=[.2, .2, .2, 1], casts_shadows=True, segmentation_id=84)
    with_shadows = render()
    soft_rig = shadow_rig | dict(shadow_softness=1.8)
    renderer.configure_lighting(soft_rig, soft_rig)
    soft_shadows = render()
    check('wide_pcf_preserves_depth_and_labels', with_shadows['depth'] == soft_shadows['depth'] and
          with_shadows['segmentation'] == soft_shadows['segmentation'])
    soft_rgb = np.frombuffer(soft_shadows['rgb'], np.uint8).reshape(240, 320, 3)
    sharp_rgb = np.frombuffer(with_shadows['rgb'], np.uint8).reshape(240, 320, 3)
    receiver_soft = np.frombuffer(soft_shadows['segmentation'], np.uint32).reshape(240, 320) == 83
    check('wide_pcf_changes_actual_receiver_edges',
          np.count_nonzero(receiver_soft & np.any(soft_rgb != sharp_rgb, axis=2)) > 25)
    check('active_softness_is_reported', abs(renderer.info()['shadow_softness_pcf'] - 1.8) < 1e-5)
    Image.fromarray(soft_rgb).save(args.output / 'two-spot-soft-shadows.png')
    unshadowed_rig = shadow_rig | dict(lights=[light | dict(shadows=False) for light in spots])
    renderer.configure_lighting(unshadowed_rig, unshadowed_rig)
    without_shadows = render()
    shadow_rgb = np.frombuffer(with_shadows['rgb'], np.uint8).reshape(240, 320, 3)
    clear_rgb = np.frombuffer(without_shadows['rgb'], np.uint8).reshape(240, 320, 3)
    receiver = np.frombuffer(with_shadows['segmentation'], np.uint32).reshape(240, 320) == 83
    darkened = clear_rgb.astype(np.float32).mean(axis=2) - shadow_rgb.astype(np.float32).mean(axis=2)
    check('multiple_spot_maps_cast_actual_shadows', np.count_nonzero(receiver & (darkened > 3)) > 25)
    check('shadow_flags_preserve_geometry_aovs', with_shadows['depth'] == without_shadows['depth'] and
          with_shadows['segmentation'] == without_shadows['segmentation'])
    Image.fromarray(shadow_rgb).save(args.output / 'two-spot-shadows.png')
    Image.fromarray(clear_rgb).save(args.output / 'two-spot-no-shadows.png')
    renderer.remove_mesh('shadow-blocker')
    renderer.remove_mesh('shadow-receiver')
    info = renderer.info()
    renderer.close()
    renderer.close()
    check('close_idempotent', renderer.info()['closed'])
    rejects('closed_render_rejected', RuntimeError, render)
    rejects('closed_worker_cannot_rebuild', RuntimeError, lambda: module.PresentationRenderer(32, 32))
    report = {'passed': len(results), 'checks': results, 'info': info, 'hdr': hdr}
    (args.output / 'report.json').write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf8')
    print(json.dumps(report, ensure_ascii=False))


if __name__ == '__main__':
    main()

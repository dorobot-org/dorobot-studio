"""Versioned visual stages. These settings do not alter the physics MJCF.

Overview profiles are presentation only. A sensor profile is a separate dataset
contract and must never be inferred from a checkpoint's physical model hash.
"""
import hashlib
import json

LEGACY = 'legacy-v1'
BALANCED = 'balanced-v1'
LEGACY_SENSOR_PROFILE = 'nexus-balanced-v1'
RGBD_V2_SENSOR_PROFILE = 'nexus-balanced-rgbd-v2'
RGBD_V3_SENSOR_PROFILE = 'nexus-balanced-rgbd-v3'
DEFAULT_SENSOR_PROFILE = RGBD_V3_SENSOR_PROFILE
SENSOR_PROFILES = (LEGACY_SENSOR_PROFILE, RGBD_V2_SENSOR_PROFILE, RGBD_V3_SENSOR_PROFILE)

def linear_rgba(hex_color):
    """Display palette values become linear native-renderer material inputs."""
    values=[int(hex_color[index:index+2],16)/255 for index in (0,2,4)]
    return [value/12.92 if value<=.04045 else ((value+.055)/1.055)**2.4 for value in values]+[1.]


# Presentation lighting is separate from the frozen sensor recipe below.
OVERVIEW_APPEARANCES = {
    'day': {
        'background': linear_rgba('b8c1cc'),
        'floor_rgba': linear_rgba('727b86'),
        'ambient': .28,
        'ambient_color': [.90, .93, 1.],
        'grid_major': linear_rgba('596576'),
        'grid_minor': linear_rgba('687384'),
        'axis_x': linear_rgba('a15454'),
        'axis_y': linear_rgba('54805e'),
    },
    'night': {
        'background': linear_rgba('20242b'),
        'floor_rgba': linear_rgba('303741'),
        'ambient': .18,
        'ambient_color': [.70, .78, .92],
        'grid_major': linear_rgba('465361'),
        'grid_minor': linear_rgba('38424f'),
        'axis_x': linear_rgba('99585b'),
        'axis_y': linear_rgba('568568'),
    },
}
# Frozen sensor-appearance recipe. A later change requires a new profile id;
# its hash is independently checked by datasets, policies and deployment packs.
OBSERVATION_PROFILES = {
    'nexus-balanced-v1': {
        # Frozen calibration provenance: Python 0.3.0 is the same upstream
        # release as Rust 0.7.0. Renaming it would invalidate recorded hashes.
        'recipe_revision': 1, 'engine': 'dimforge-nexus3d-0.3.0',
        'projection': 'square-pixel-native-to-calibrated-pinhole-ray-remap-v1',
        'rgb_sampling': 'bilinear', 'depth_sampling': 'nearest-optical-z',
        'segmentation_sampling': 'nearest',
        'ambient': .65, 'ambient_color': [.82, .85, .90],
        'background': [.82, .87, .92, 1.],
        'directional_light': [-.4, .6, -1.],
        'floor_rgba': [.55, .59, .63, 1.],
        'shadow_resolution': 1024, 'shadow_layers': 4,
        'shadow_softness_pcf_texels': 1.5, 'antialiasing': 4,
        'first_cascade_m': 2., 'shadow_distance_m': 8.,
    },
    BALANCED: {
        'recipe_revision': 1,
        'sky_top': [.68, .75, .83], 'sky_bottom': [.92, .93, .95],
        'floor': [.58, .59, .60, 1],
        'ambient': [.40, .40, .40], 'headlight': [.08, .08, .08],
        'key': [.30, .29, .27], 'fill': [.16, .18, .20], 'rim': [.12, .13, .15],
        'specular': 0., 'shininess': .1, 'reflectance': 0.,
        'key_position': [2, -3, 5], 'key_direction': [-.4, .6, -1],
        'fill_position': [1, 4, 3], 'fill_direction': [-.3, -1, -.5],
        'rim_position': [-3, -1, 4], 'rim_direction': [1, .2, -.8],
    },
}

# Preserve the complete v1 recipe/hash. Only explicit v2 observations opt into
# the corrected GPU clip-depth convention; calibration and near/far stay fixed.
OBSERVATION_PROFILES[RGBD_V2_SENSOR_PROFILE] = dict(OBSERVATION_PROFILES[LEGACY_SENSOR_PROFILE],
    recipe_revision=2, projection='square-pixel-webgpu-zero-to-one-to-calibrated-pinhole-v2',
    projection_clip_space='webgpu-zero-to-one-v2')

# New tasks use v3. Explicit v1/v2 observations retain their frozen recipes.
# Camera calibration near/far retain their original depth
# validity meaning; they no longer remove visible foreground geometry in v3.
# Geometry is rendered once to its nearest surface before depth is masked.
OBSERVATION_PROFILES[RGBD_V3_SENSOR_PROFILE] = dict(OBSERVATION_PROFILES[RGBD_V2_SENSOR_PROFILE],
    recipe_revision=3,
    rgb_geometric_clip_m=[.005,10.],
    depth_valid_range='camera-calibration-near-far',
    depth_invalid_value=0,
    depth_invalid_semantics='nearest-surface optical-Z outside inclusive physical range becomes zero; no farther-surface substitution',
    segmentation_visibility='nearest visible RGB surface; independent of depth validity')


def observation_contract(name):
    if name == LEGACY:
        return {'id': LEGACY, 'visual_revision': LEGACY}
    if not isinstance(name, str) or name not in OBSERVATION_PROFILES:
        raise ValueError(f'Unknown observation profile: {name!r}')
    encoded = json.dumps(OBSERVATION_PROFILES[name], sort_keys=True, separators=(',', ':')).encode()
    return {'id': name, 'visual_revision': hashlib.sha256(encoded).hexdigest()}


def normalize_observation_contract(value):
    if value is None:
        return observation_contract(LEGACY)
    if not isinstance(value, dict) or set(value) != {'id', 'visual_revision'}:
        raise ValueError('Observation profile must contain only id and visual_revision')
    expected = observation_contract(value['id'])
    if value != expected:
        raise ValueError('Observation profile revision does not match the installed recipe')
    return expected


def is_rgbd_sensor_profile(value):
    """Accept only the registered v2/v3 name or its exact frozen contract."""
    names=(RGBD_V2_SENSOR_PROFILE,RGBD_V3_SENSOR_PROFILE)
    if isinstance(value,str):return value in names
    return isinstance(value,dict) and any(value==observation_contract(name) for name in names)


PROFILES = {
    'vla-lab-v1': {
        'sky_top': [.68, .75, .83], 'sky_bottom': [.92, .93, .95],
        'floor': [.79, .79, .78, 1], 'grid': [.70, .71, .72, 1],
        'accent': [.19, .44, .57, 1], 'grid_step': .5, 'grid_extent': 6,
        'key': [.30, .29, .27], 'fill': [.17, .18, .20], 'rim': [.12, .13, .15],
        'headlight': [.08, .08, .08], 'ambient': [.42, .42, .43],
        'haze': [.91, .92, .94, 1],
        'lookat': [.06, 0, .75], 'distance': 2.6, 'azimuth': 135., 'elevation': -16.,
    },
    'rl-arena-v1': {
        'sky_top': [.58, .69, .80], 'sky_bottom': [.86, .90, .94],
        'floor': [.65, .70, .74, 1], 'grid': [.49, .56, .61, 1],
        'accent': [.19, .43, .43, 1], 'grid_step': 1., 'grid_extent': 12,
        'key': [.32, .31, .29], 'fill': [.17, .19, .21], 'rim': [.12, .14, .16],
        'headlight': [.08, .08, .08], 'ambient': [.41, .42, .44],
        'haze': [.80, .85, .90, 1],
        'lookat': [0, 0, .65], 'distance': 3.5, 'azimuth': 135., 'elevation': -18.,
    },
}


def profile(name, base_mode='fixed'):
    if name == 'auto':
        name = 'rl-arena-v1' if base_mode == 'floating' else 'vla-lab-v1'
    if name == LEGACY:
        return {'id': LEGACY, 'visual_revision': LEGACY}
    if name not in PROFILES:
        raise ValueError(f'Unknown scene profile: {name}')
    settings = PROFILES[name]
    canonical = json.dumps({'schema': 'dorobot.visual-stage.v1', 'recipe_revision': 4, 'settings': settings}, sort_keys=True, separators=(',', ':'))
    return {'id': name, 'visual_revision': hashlib.sha256(canonical.encode()).hexdigest()}


def default_view(name='auto', base_mode='fixed'):
    from rendering import OrbitView
    import numpy as np
    selected = profile(name, base_mode)['id']
    if selected == LEGACY:
        return OrbitView()
    settings = PROFILES[selected]
    return OrbitView(np.asarray(settings['lookat'], dtype=float), settings['distance'], settings['azimuth'], settings['elevation'])

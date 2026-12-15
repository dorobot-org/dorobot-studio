"""Compile immutable Studio resources into the existing engine-neutral scene.

All positions are metres and rotation arrays are roll/pitch/yaw in radians.
Instances place entire objects, while each shape keeps its local pose.  The
principal pose is an offset from its pinned robot assembly: only identity is
currently supported by the native robot adapter. No filenames or code execute.
"""
from copy import deepcopy
import hashlib
import json
import math
import re

from environment_catalog import load_environment, validate_environment_document, environment_contract


SCHEMA = 'dorobot.studio-scene.v1'
_ID = re.compile(r'[a-z][a-z0-9]*(?:-[a-z0-9]+)*\Z')
_FIXED = {'g1u1-fixed-dex1-3cam', 'g1-23dof-rev-1-0-dex1-3cam-candidate-v1',
          'dual-ur3-hande-3cam-candidate-v1'}
_FLOATING = {'zealot-g1-stand23', 'zealot-g1-walk23', 'zealot-g1-walk23-straight'}
_SENSORS = {'nexus-balanced-v1', 'nexus-balanced-rgbd-v2', 'nexus-balanced-rgbd-v3'}


def _keys(value, required, optional, label):
    if not isinstance(value, dict) or not required <= value.keys() or value.keys() - required - optional:
        raise ValueError(label + ' has missing or unsupported fields')


def _reference(value, label):
    _keys(value, {'id', 'version'}, set(), label)
    if not isinstance(value['id'], str) or not value['id'].strip():
        raise ValueError(label + '.id must be nonempty text')
    if type(value['version']) is not int or value['version'] < 1:
        raise ValueError(label + '.version must be a positive integer')
    return deepcopy(value)


def _vector(value, label):
    if not isinstance(value, list) or len(value) != 3 or any(
        isinstance(v, bool) or not isinstance(v, (int, float)) or not math.isfinite(v) for v in value):
        raise ValueError(label + ' must contain three finite SI numbers')
    return [float(v) if v else 0. for v in value]


def _digest(value):
    try:
        encoded = json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=False,
                             allow_nan=False).encode('utf-8')
    except (TypeError, ValueError) as error:
        raise ValueError('Scene must contain finite JSON data') from error
    return hashlib.sha256(encoded).hexdigest()


def materialize_scene(scene):
    """Return detached environment/model binding; reject every unapplied edit.

    ``props.objects`` upserts complete environment objects by id. Optional
    ``layout.instances`` entries {id, role:'prop', position, rotation} override
    object world poses. A principal entry uses the principal device id and
    role:'principal'; only a zero offset is supported. Other devices fail.
    An unchanged preset returns exactly its original document/contract. Custom
    environments get a distinct content-addressed id and the SceneVersion's
    version, so they can never masquerade as an old qualified environment.
    """
    if not isinstance(scene, dict):
        raise ValueError('SceneDefinition must be an object')
    metadata = scene.get('meta')
    if not isinstance(metadata, dict):
        raise ValueError('Scene requires versioned metadata')
    source = _reference(metadata.get('reference'), 'scene reference')
    principal = _reference(scene.get('principal_device'), 'principal device')
    contract = scene.get('contract')
    if not isinstance(contract, dict):
        raise ValueError('Scene requires a robot contract')
    mode, profile = contract.get('base_mode'), contract.get('robot_profile')
    if mode not in ('fixed', 'floating') or not isinstance(profile, str) or profile not in (_FIXED if mode == 'fixed' else _FLOATING):
        raise ValueError('Unsupported or incompatible principal robot profile/base_mode')
    layout = scene.get('layout')
    if layout is None:
        layout = {}
    _keys(layout, set(), {'id', 'environment_id', 'observation_profile_id', 'instances'}, 'layout')
    if 'id' in layout and 'environment_id' in layout and layout['id'] != layout['environment_id']:
        raise ValueError('Conflicting environment references')
    identifier = layout.get('environment_id', layout.get('id', 'flat' if mode == 'floating' else 'g1-nearbench-blocks'))
    base = load_environment(identifier)
    sensor = layout.get('observation_profile_id', 'zealot.head-rgb.v1' if mode == 'floating' else 'nexus-balanced-rgbd-v3')
    if not isinstance(sensor, str) or sensor not in ({'zealot.head-rgb.v1'} if mode == 'floating' else _SENSORS):
        raise ValueError('Unsupported observation profile for the principal robot')
    if contract.get('sensor_profile', sensor) != sensor:
        raise ValueError('Scene observation profile disagrees with its robot contract')

    props = scene.get('props')
    if props is None or props == []:
        props = {}
    _keys(props, set(), {'source', 'objects'}, 'props')
    if props.get('source', 'environment_catalog') != 'environment_catalog':
        raise ValueError('Unsupported prop source; asset paths and downloads are not supported')
    additions = props.get('objects', [])
    if not isinstance(additions, list):
        raise ValueError('props.objects must be a list')
    document = deepcopy(base)
    indices = {item['id']: index for index, item in enumerate(document['objects'])}
    added = set()
    for item in additions:
        if not isinstance(item, dict) or not isinstance(item.get('id'), str) or not _ID.fullmatch(item['id']):
            raise ValueError('Prop id must be a lower-case hyphenated identifier')
        key = item['id']
        if key in added:
            raise ValueError('Duplicate prop id: ' + key)
        if key == principal['id']:
            raise ValueError('Prop id conflicts with principal device')
        added.add(key)
        if key in indices:
            document['objects'][indices[key]] = deepcopy(item)
        else:
            indices[key] = len(document['objects'])
            document['objects'].append(deepcopy(item))

    instances = layout.get('instances', [])
    if not isinstance(instances, list):
        raise ValueError('layout.instances must be a list')
    seen = set()
    placement = dict(device=principal, position=[0., 0., 0.], rotation=[0., 0., 0.],
                     frame='pinned-assembly-offset', supported='identity-only')
    for instance in instances:
        _keys(instance, {'id', 'role', 'position', 'rotation'}, set(), 'layout instance')
        key = instance['id']
        if not isinstance(key, str) or not key or key in seen:
            raise ValueError('Layout instance ids must be nonempty and unique')
        seen.add(key)
        position = _vector(instance['position'], 'instance.position')
        rotation = _vector(instance['rotation'], 'instance.rotation')
        if instance['role'] == 'principal':
            if key != principal['id']:
                raise ValueError('Principal instance must reference the selected principal device')
            if any(position + rotation):
                raise ValueError('Native principal robot world placement supports only the pinned assembly identity offset')
        elif instance['role'] == 'prop':
            if key not in indices:
                raise ValueError('Unknown prop instance reference: ' + key)
            document['objects'][indices[key]].update(position=position, rpy=rotation)
        else:
            raise ValueError('Unsupported device/instance role; only one principal robot and props are supported')

    document = validate_environment_document(document)
    custom = document != base
    if custom:
        fingerprint = _digest(dict(source_ref=source, environment=document))
        document.update(id='studio-scene-' + fingerprint[:32], version=source['version'])
        document = validate_environment_document(document)
    environment_identity = environment_contract(document)
    canonical = dict(schema=SCHEMA, source_ref=source, principal_device=principal,
                     robot_contract=deepcopy(contract), principal_placement=placement,
                     observation_profile_id=sensor, environment_contract=environment_identity)
    return dict(environment=document, environment_contract=environment_identity,
                custom_environment=custom, robot_profile_id=profile, observation_profile_id=sensor,
                source_ref=source, principal_placement=placement,
                canonical_scene=canonical, scene_contract=dict(schema=SCHEMA, sha256=_digest(canonical)))

"""Validated, renderer-neutral indoor environment documents.

Positions/sizes are metres, RPY/yaw are radians. Cylinders point along local Z.
The SHA256 covers canonical UTF-8 JSON, including task capability limitations;
it is not a claim that an unintegrated cloth/screw/powder solver is available.
"""
from copy import deepcopy
from functools import lru_cache
import hashlib
import json
import math
from pathlib import Path
import re

SCHEMA = 'dorobot.environment.v1'
SCENE_DIRECTORY = Path(__file__).resolve().parents[2] / 'data' / 'g1_workbench' / 'scenes'
LEGACY_WORKCELLS = ('workcell-garment', 'workcell-screw', 'workcell-weighing')
SAFE_WORKCELLS = tuple(identifier+'-safe-v2' for identifier in LEGACY_WORKCELLS)
UR3_HAND_E_BLOCKS='dual-ur3-hande-fixed-bench-25mm-v1'
CATALOG_IDS = ('workshop-four-stations-realistic','workshop-four-stations','g1-nearbench-blocks',UR3_HAND_E_BLOCKS,*SAFE_WORKCELLS,*LEGACY_WORKCELLS,'flat')


def require_capture_layout(contract):
    """Historical overlap scenes remain readable but cannot produce new data."""
    identifier=(contract or {}).get('id')
    if identifier in LEGACY_WORKCELLS:
        raise ValueError(f'Known initial robot/table overlap in historical layout {identifier}; '
                         f'load {identifier}-safe-v2 before creating a task or capturing new data')
_ID = re.compile(r'[a-z][a-z0-9]*(?:-[a-z0-9]+)*\Z')
_HASH = re.compile(r'[0-9a-f]{64}\Z')
_COLOR = re.compile(r'#[0-9a-fA-F]{6}\Z')
_FLAT = {
    'schema': SCHEMA, 'id': 'flat', 'version': 1,
    'title': {'zh-CN': '平地', 'en': 'Flat ground'},
    'bounds': {'min': [-100., -100., -.2], 'max': [100., 100., 100.]},
    'overview': {'lookat': [0., 0., .85], 'distance': 2.6, 'azimuth': 135., 'elevation': -16.},
    'stations': [], 'objects': [],
}


def _number(value, label, *, positive=False):
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
        raise ValueError(f'{label} must be finite numeric data')
    if positive and value <= 0:
        raise ValueError(f'{label} must be positive')
    return float(value) if value else 0.


def _vector(value, label, *, positive=False):
    if not isinstance(value, list) or len(value) != 3:
        raise ValueError(f'{label} must contain three numbers')
    return [_number(component, label, positive=positive) for component in value]


def _identifier(value, label):
    if not isinstance(value, str) or not _ID.fullmatch(value):
        raise ValueError(f'{label} must be a lower-case hyphenated identifier')
    return value


def _title(value, label):
    if not isinstance(value, dict) or set(value) != {'zh-CN', 'en'}:
        raise ValueError(f'{label} needs zh-CN and en text')
    if any(not isinstance(text, str) or not text.strip() for text in value.values()):
        raise ValueError(f'{label} must contain nonempty text')
    return dict(value)


def _keys(value, required, optional, label):
    if not isinstance(value, dict) or not required <= set(value) or set(value) - required - optional:
        raise ValueError(f'{label} has missing or unsupported fields')


def _shape(value, label, *, visual, moving):
    common = {'kind', 'position', 'rpy'}
    optional = {'color'} if visual else {'friction', 'restitution'}
    if not isinstance(value, dict):
        raise ValueError(f'{label} must be an object')
    kind = value.get('kind')
    fields = {'box': {'size'}, 'sphere': {'radius'}, 'cylinder': {'radius', 'length'},
              'mesh': {'vertices', 'triangles'}}.get(kind)
    if fields is None:
        raise ValueError(f'{label} has an unsupported shape')
    _keys(value, common | fields | ({'color'} if visual else set()), optional, label)
    result = deepcopy(value)
    result['position'] = _vector(value['position'], label + '.position')
    result['rpy'] = _vector(value['rpy'], label + '.rpy')
    if visual and (not isinstance(value['color'], str) or not _COLOR.fullmatch(value['color'])):
        raise ValueError(f'{label}.color must be #rrggbb')
    if visual:
        result['color'] = value['color'].lower()
    if kind == 'box':
        result['size'] = _vector(value['size'], label + '.size', positive=True)
    elif kind in ('sphere', 'cylinder'):
        result['radius'] = _number(value['radius'], label + '.radius', positive=True)
        if kind == 'cylinder':
            result['length'] = _number(value['length'], label + '.length', positive=True)
    else:
        if moving:
            raise ValueError('Dynamic environment meshes are not supported; use primitive compounds')
        vertices, triangles = value['vertices'], value['triangles']
        if not isinstance(vertices, list) or len(vertices) < 3 or not isinstance(triangles, list) or not triangles:
            raise ValueError(f'{label} needs a nonempty triangle mesh')
        result['vertices'] = [_vector(vertex, label + '.vertices') for vertex in vertices]
        for triangle in triangles:
            if (not isinstance(triangle, list) or len(triangle) != 3 or
                    any(type(index) is not int or not 0 <= index < len(vertices) for index in triangle) or
                    len(set(triangle)) != 3):
                raise ValueError(f'{label} has invalid triangle indices')
            a, b, c = [result['vertices'][index] for index in triangle]
            u, v = [[p-q for p, q in zip(point, a)] for point in (b, c)]
            cross = [u[1]*v[2]-u[2]*v[1], u[2]*v[0]-u[0]*v[2], u[0]*v[1]-u[1]*v[0]]
            if sum(component*component for component in cross) <= 1e-20:
                raise ValueError(f'{label} has a degenerate triangle')
    for field in ('friction', 'restitution'):
        if field in value:
            result[field] = _number(value[field], label + '.' + field)
            if result[field] < 0 or (field == 'restitution' and result[field] > 1):
                raise ValueError(f'{label}.{field} is outside its supported range')
    return result


def normalize_solver_params(value):
    """Init-only Nexus fields, shared by scene contracts and native construction."""
    ranges=dict(contact_natural_frequency=(.1,10000.),contact_damping_ratio=(0.,1000.),
        static_contact_natural_frequency=(.1,10000.),static_contact_damping_ratio=(0.,1000.),
        allowed_linear_error=(0.,.1),max_corrective_velocity=(.001,100.),prediction_distance=(0.,1.),contact_recycle_distance=(0.,1.))
    _keys(value,set(),set(ranges)|{'internal_pgs_iterations','friction_in_bias_pass'},'physics.solver_params')
    result={}
    for name,raw in value.items():
        if name=='friction_in_bias_pass':
            if type(raw) is not bool:raise ValueError('friction_in_bias_pass must be boolean')
            result[name]=raw
        elif name=='internal_pgs_iterations':
            if type(raw) is not int or not 1<=raw<=64:raise ValueError('internal_pgs_iterations must be within 1..64')
            result[name]=raw
        else:
            number=_number(raw,'solver_params.'+name);low,high=ranges[name]
            if not low<=number<=high:raise ValueError('solver_params.'+name+' is outside its supported range')
            result[name]=number
    return result


def validate_environment_document(document):
    """Return a detached normalized document or raise ValueError before engine use."""
    _keys(document, {'schema', 'id', 'version', 'title', 'bounds', 'overview', 'stations', 'objects'}, {'physics'}, 'environment')
    result = deepcopy(document)
    if document['schema'] != SCHEMA:
        raise ValueError('Unsupported environment schema')
    result['id'] = _identifier(document['id'], 'environment.id')
    if type(document['version']) is not int or document['version'] < 1:
        raise ValueError('environment.version must be a positive integer')
    result['title'] = _title(document['title'], 'environment.title')
    if 'physics' in document:
        _keys(document['physics'],{'solver_params'},set(),'physics')
        result['physics']=dict(solver_params=normalize_solver_params(document['physics']['solver_params']))
    _keys(document['bounds'], {'min', 'max'}, set(), 'bounds')
    result['bounds'] = {key: _vector(document['bounds'][key], 'bounds.' + key) for key in ('min', 'max')}
    if any(low >= high for low, high in zip(result['bounds']['min'], result['bounds']['max'])):
        raise ValueError('Environment bounds must have positive extent')
    _keys(document['overview'], {'lookat', 'distance', 'azimuth', 'elevation'}, set(), 'overview')
    result['overview'] = {key: (_vector(value, 'overview.lookat') if key == 'lookat' else
        _number(value, 'overview.' + key, positive=(key == 'distance')))
        for key, value in document['overview'].items()}
    if not isinstance(document['objects'], list) or not isinstance(document['stations'], list):
        raise ValueError('objects and stations must be lists')
    object_ids = set()
    for index, item in enumerate(result['objects']):
        label = f'objects[{index}]'
        _keys(item, {'id', 'motion', 'position', 'rpy', 'visuals', 'colliders', 'semantic'}, {'mass_kg'}, label)
        identifier = _identifier(item['id'], label + '.id')
        if identifier in object_ids:
            raise ValueError('Duplicate environment object id')
        object_ids.add(identifier)
        if item['motion'] not in ('fixed', 'dynamic'):
            raise ValueError('Environment motion must be fixed or dynamic')
        moving = item['motion'] == 'dynamic'
        item['position'] = _vector(item['position'], label + '.position')
        item['rpy'] = _vector(item['rpy'], label + '.rpy')
        if not isinstance(item['semantic'], str) or not item['semantic']:
            raise ValueError('Environment object semantic must be nonempty text')
        if moving or 'mass_kg' in item:
            item['mass_kg'] = _number(item.get('mass_kg'), label + '.mass_kg', positive=True)
        for field in ('visuals', 'colliders'):
            if not isinstance(item[field], list) or (field == 'visuals' and not item[field]):
                raise ValueError(f'{label}.{field} must be a list (visuals cannot be empty)')
            item[field] = [_shape(shape, label + '.' + field, visual=(field == 'visuals'), moving=moving)
                           for shape in item[field]]
        if moving and not item['colliders']:
            raise ValueError('Dynamic objects require collision shapes')
    station_ids = set()
    for station in result['stations']:
        _keys(station, {'id', 'title', 'kind', 'table_id', 'navigation_goal', 'capabilities'}, set(), 'station')
        identifier = _identifier(station['id'], 'station.id')
        if identifier in station_ids or station['table_id'] not in object_ids:
            raise ValueError('Station ids must be unique and reference an existing table')
        station_ids.add(identifier)
        station['title'] = _title(station['title'], 'station.title')
        _identifier(station['kind'], 'station.kind')
        _keys(station['navigation_goal'], {'position', 'yaw'}, set(), 'navigation_goal')
        goal = station['navigation_goal']
        goal['position'] = _vector(goal['position'], 'navigation_goal.position')
        goal['yaw'] = _number(goal['yaw'], 'navigation_goal.yaw')
        if abs(goal['position'][2]) > 1e-9 or any(not low <= point <= high for point, low, high in
                zip(goal['position'], result['bounds']['min'], result['bounds']['max'])):
            raise ValueError('Navigation goals must lie on the ground within the environment bounds')
        if not isinstance(station['capabilities'], dict) or not station['capabilities']:
            raise ValueError('Station capability declarations cannot be empty')
        for key, capability in station['capabilities'].items():
            _identifier(key, 'capability name')
            _keys(capability, {'status', 'reason'}, set(), 'capability')
            if capability['status'] not in ('available', 'not_integrated'):
                raise ValueError('Unsupported capability status')
            capability['reason'] = _title(capability['reason'], 'capability.reason')
    return result


def load_environment(id='workshop-four-stations'):
    """Load one shipped scene. IDs are catalog keys, never filesystem paths."""
    _identifier(id, 'environment id')
    if id == 'flat':
        return validate_environment_document(_FLAT)
    if id not in CATALOG_IDS:
        raise ValueError(f'Unknown environment id: {id}')
    with (SCENE_DIRECTORY / f'{id}.json').open(encoding='utf-8') as stream:
        document = validate_environment_document(json.load(stream))
    if document['id'] != id:
        raise ValueError('Catalog document id differs from its catalog key')
    return document


def environment_contract(document):
    document = validate_environment_document(document)
    payload = json.dumps(document, sort_keys=True, separators=(',', ':'), ensure_ascii=False, allow_nan=False).encode('utf-8')
    return {'id': document['id'], 'version': document['version'], 'sha256': hashlib.sha256(payload).hexdigest()}


@lru_cache(maxsize=64)
def _catalog_contract(identifier,source,stamp,size):
    # A normalized immutable identity is sufficient for hot-path comparisons;
    # never cache caller-owned documents or return a mutable shared dictionary.
    value=environment_contract(load_environment(identifier))
    return value['version'],value['sha256']


def catalog_contract(identifier):
    if identifier=='flat':source,stamp,size='builtin',0,0
    else:
        path=SCENE_DIRECTORY/f'{identifier}.json';stat=path.stat()
        source,stamp,size=str(path.resolve()),stat.st_mtime_ns,stat.st_size
    version,digest=_catalog_contract(identifier,source,stamp,size)
    return dict(id=identifier,version=version,sha256=digest)


def normalize_environment_contract(value, *, document=None):
    """Check identity. Unknown imported IDs need ``document`` to verify content.

    Without a definition, an unknown ID is only syntactically validated; consumers
    that need object lists must reject it or supply its validated frozen definition.
    """
    return _normalize_environment_contract(value,document=document)


def _normalize_environment_contract(value, *, document=None, recorded=False):
    if value is None:
        value = catalog_contract('flat')
    _keys(value, {'id', 'version', 'sha256'}, set(), 'environment contract')
    _identifier(value['id'], 'environment contract.id')
    if type(value['version']) is not int or value['version'] < 1 or not isinstance(value['sha256'], str) or not _HASH.fullmatch(value['sha256']):
        raise ValueError('Invalid environment version or SHA256')
    if not recorded and value['id'] in CATALOG_IDS:
        if value != catalog_contract(value['id']):
            raise ValueError('Environment contract does not match its catalog definition')
    if document is not None and value != environment_contract(document):
        raise ValueError('Environment contract does not match its supplied definition')
    return deepcopy(value)


def retain_environment_definition(document,data_root):
    """Retain a hash-addressed data asset, never overwrite scene history."""
    document=validate_environment_document(document);contract=environment_contract(document)
    destination=Path(data_root)/'environment-definitions'/(contract['sha256']+'.json')
    destination.parent.mkdir(parents=True,exist_ok=True)
    if destination.exists():
        saved=json.loads(destination.read_text(encoding='utf-8'))
        if environment_contract(saved)!=contract:raise ValueError('Retained environment definition was changed')
    else:
        from dataset import atomic_json
        atomic_json(destination,document)
    return contract


def load_retained_environment_definition(contract,data_root):
    if not isinstance(contract,dict) or not _HASH.fullmatch(str(contract.get('sha256',''))):
        raise ValueError('Invalid retained environment identity')
    path=Path(data_root)/'environment-definitions'/(contract['sha256']+'.json')
    if path.is_symlink() or not path.is_file() or path.stat().st_size>8*1024*1024:
        raise ValueError('The recorded environment definition is unavailable')
    document=validate_environment_document(json.loads(path.read_text(encoding='utf-8')))
    _normalize_environment_contract(contract,document=document,recorded=True)
    return document


def normalize_recorded_environment_contract(value,data_root):
    """Listing history may use its verified definition; live use stays strict."""
    try:return normalize_environment_contract(value)
    except ValueError:
        document=load_retained_environment_definition(value,data_root)
        return _normalize_environment_contract(value,document=document,recorded=True)


def list_environments(allowed=None):
    result=[]
    for identifier in CATALOG_IDS:
        if allowed is not None and identifier not in allowed:continue
        try:doc=load_environment(identifier)
        except (OSError,ValueError) as error:
            if allowed is None:raise
            result.append(dict(id=identifier,title={'en':identifier,'zh-CN':identifier},available=False,reason=str(error),reason_en=str(error)))
            continue
        item=dict(environment_contract(doc), title=deepcopy(doc['title']), station_count=len(doc['stations']))
        if identifier in LEGACY_WORKCELLS:
            # Catalog annotations are not part of the frozen scene definition.
            item['title']={key:title+suffix for key,title,suffix in
                [('zh-CN',item['title']['zh-CN'],' · 旧布局·已知穿模·历史用途'),
                 ('en',item['title']['en'],' · Legacy layout · Known overlap · History only')]}
            item.update(known_initial_overlap=True,new_capture_allowed=False,
                        replacement_environment_id=identifier+'-safe-v2')
        elif identifier in SAFE_WORKCELLS:
            item.update(known_initial_overlap=False,new_capture_allowed=True,
                        geometry_validation='CPU supported mesh/box Home only; no complete robot or motion qualification')
        result.append(item)
    return result

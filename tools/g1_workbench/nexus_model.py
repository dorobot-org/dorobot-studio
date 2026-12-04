"""Nexus scene composition from the pinned, assembled G1 URDF.

The robot asset stays unchanged. A fixed simulation-world joint expresses the
base mounting pose independently of the physics library's reset implementation.
Visuals are read independently of colliders, including decorative fixed links.
"""
import hashlib
import json
import os
from pathlib import Path
import struct
import tempfile
import time
import xml.etree.ElementTree as ET

import numpy as np
from assets import ASSETS
from spatial import axis_rotation, rotation_from_rpy, transform

BASE_HEIGHT = .79


def xyz(text, default=(0., 0., 0.)):
    values = np.asarray(default if text is None else [float(x) for x in text.split()], dtype=float)
    if values.shape != (3,) or not np.isfinite(values).all():
        raise ValueError('Expected three finite URDF coordinates')
    return values


def origin(element):
    return np.eye(4) if element is None else transform(
        xyz(element.get('xyz')), rotation_from_rpy(xyz(element.get('rpy'))))


def scene_document(base_mode='fixed', *, urdf_path=None):
    if base_mode not in ('fixed', 'floating'):
        raise ValueError('Unsupported Nexus base mode')
    root = ET.parse(ASSETS/'g1_workbench.urdf' if urdf_path is None else urdf_path).getroot()
    extension = root.find('mujoco')
    if extension is not None:
        root.remove(extension)
    if base_mode == 'fixed':
        ET.SubElement(root, 'link', name='simulation_world')
        joint = ET.SubElement(root, 'joint', name='world_to_pelvis', type='fixed')
        ET.SubElement(joint, 'parent', link='simulation_world')
        ET.SubElement(joint, 'child', link='pelvis')
        ET.SubElement(joint, 'origin', xyz=f'0 0 {BASE_HEIGHT}', rpy='0 0 0')
    return root


def mesh_path(filename, asset_root=ASSETS):
    asset_root = Path(asset_root).resolve()
    path = (asset_root/filename).resolve()
    if not path.is_relative_to(asset_root) or not path.is_file():
        raise ValueError(f'Missing or nonlocal robot mesh: {filename}')
    return path


def optional_visual_meshes(asset_root=ASSETS):
    """Visual-only meshes whose external license is unconfirmed; pinned by SHA."""
    source = Path(asset_root)/'sources/bracket.json'
    if not source.is_file():
        return {}
    record = json.loads(source.read_text(encoding='utf-8'))
    return {'meshes/'+item['file']: item['sha256'] for item in record.get('meshes', ())}


def resolve_mesh_path(filename, asset_root=ASSETS, *, optional=False):
    pinned = optional_visual_meshes(asset_root).get(filename) if optional else None
    try:
        path = mesh_path(filename, asset_root)
    except ValueError:
        if pinned is None:
            raise
        return None
    if pinned is not None and hashlib.sha256(path.read_bytes()).hexdigest() != pinned:
        raise ValueError(f'Optional visual mesh differs from its pinned bytes: {filename}')
    return path


def optional_visual_mesh_status(asset_root=ASSETS):
    optional = optional_visual_meshes(asset_root)
    if not optional:
        return {}
    present = [resolve_mesh_path(name, asset_root, optional=True) is not None for name in optional]
    status = 'verified' if all(present) else 'absent' if not any(present) else 'partial'
    return {'dex1_d405_mount': status}


def asset_digest(filename, asset_root=ASSETS):
    optional = optional_visual_meshes(asset_root)
    pinned = optional.get(filename)
    path = resolve_mesh_path(filename, asset_root, optional=pinned is not None)
    if path is None:
        return pinned
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write_scene(directory, base_mode='fixed', *, urdf_path=None, asset_root=ASSETS):
    directory = Path(directory)
    directory.mkdir(parents=True, exist_ok=True)
    root = scene_document(base_mode, urdf_path=urdf_path)
    optional = optional_visual_meshes(asset_root)
    resolved = set()
    # Optional visual meshes must never appear in collision geometry.
    for collision in root.iter('collision'):
        for mesh in collision.iter('mesh'):
            name = mesh.attrib['filename']
            if name in optional:
                raise ValueError(f'Optional visual mesh cannot be used as a collider: {name}')
            mesh.set('filename', str(mesh_path(name, asset_root)))
            resolved.add(mesh)
    # Resolve only in the generated loader input; source URDF remains portable.
    for link in root.findall('link'):
        for visual in list(link.findall('visual')):
            meshes = list(visual.iter('mesh'))
            removed = False
            for mesh in meshes:
                path = resolve_mesh_path(mesh.attrib['filename'], asset_root, optional=True)
                if path is None:
                    link.remove(visual)
                    removed = True
                    break
                mesh.set('filename', str(path))
                resolved.add(mesh)
            if removed:
                continue
    for mesh in root.iter('mesh'):
        if mesh not in resolved:
            mesh.set('filename', str(mesh_path(mesh.attrib['filename'], asset_root)))
    path = directory/f'nexus_{base_mode}.urdf'
    # Parallel worker startup must not observe a half-written shared loader file.
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(dir=directory, prefix=path.stem+'-', suffix='.tmp', delete=False) as stream:
            temporary = Path(stream.name)
            ET.ElementTree(root).write(stream, encoding='utf-8', xml_declaration=True)
        payload = temporary.read_bytes()
        for attempt in range(20):
            try:
                if path.is_file() and path.read_bytes()==payload:break
                if os.name=='nt':
                    # Windows rename refuses an existing destination. This
                    # prevents concurrent first publishers of identical XML
                    # from replacing a file another loader has begun reading.
                    try:os.rename(temporary,path)
                    except FileExistsError:
                        if path.read_bytes()!=payload:os.replace(temporary,path)
                else:os.replace(temporary, path)
                break
            except PermissionError:
                # On Windows both reading and replacing may be denied while
                # another worker publishes/opens the same complete loader file.
                # Retry the whole check, never expose partially written XML.
                if attempt==19:raise
                time.sleep(min(.005*(attempt+1),.1))
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)
    return path


def controller_recipe(name):
    """Explicit position-servo recipe, retained from the existing G1 workbench."""
    finger = 'finger' in name
    arm = any(part in name for part in ('shoulder', 'elbow'))
    wrist = 'wrist' in name
    return dict(kp=200. if finger else 80. if arm else 25. if wrist else 250.,
                kd=4., effort=20. if finger else 25. if arm or wrist else 100.,
                damping=1. if finger else .5, armature=.005,
                speed=.04 if finger else 1.)


def home_position(name):
    for fragment, value in (('hip_pitch', -.1), ('knee', .3), ('ankle_pitch', -.2),
                            ('shoulder_pitch', .2), ('elbow', .8), ('finger', .015)):
        if fragment in name:
            return value
    if 'shoulder_roll' in name:
        return .25 if name.startswith('left') else -.25
    return 0.


def joint_limits():
    result = {}
    for joint in scene_document().findall('joint'):
        if joint.attrib['type'] == 'fixed':
            continue
        limit = joint.find('limit')
        if limit is None or 'lower' not in limit.attrib or 'upper' not in limit.attrib:
            raise ValueError(f'Missing canonical joint limits: {joint.attrib["name"]}')
        result[joint.attrib['name']] = [float(limit.attrib['lower']),float(limit.attrib['upper'])]
    return result


def model_contract(base_mode='fixed', *, asset_root=ASSETS):
    asset_root = Path(asset_root)
    urdf_file = asset_root/'g1_workbench.urdf'
    root = scene_document(base_mode, urdf_path=urdf_file)
    joints = {j.attrib['name']: j for j in root.findall('joint') if j.attrib['type'] != 'fixed'}
    recipe = {name: controller_recipe(name) for name in sorted(joints)}
    if base_mode == 'fixed':
        for name, settings in recipe.items():
            if 'finger' in name:
                settings['gravity_compensation'] = 'urdf-static-gravity-feedforward.v1'
    # Git may check text assets out with CRLF on Windows and LF on macOS.
    # Only line endings are normalized; geometry and binary meshes are not.
    urdf_bytes = urdf_file.read_bytes().replace(b'\r\n', b'\n')
    assets = {'urdf': hashlib.sha256(urdf_bytes).hexdigest()}
    for mesh in root.iter('mesh'):
        name = mesh.attrib['filename']
        assets[name] = asset_digest(name, asset_root)
    contract = dict(schema='dorobot.nexus-g1-model.v1', base_mode=base_mode,
                    urdf_hash_encoding='source-bytes-crlf-to-lf.v1',
                    base_height=BASE_HEIGHT, assets=assets, controller=recipe,
                    source='pinned assembled Unitree G1 URDF; Nexus scene composition',
                    self_contacts='disabled by current Nexus Python URDF loader')
    encoded = json.dumps(contract, sort_keys=True, separators=(',', ':')).encode()
    return contract, hashlib.sha256(encoded).hexdigest()


def visual_descriptions(urdf_path=None):
    root = scene_document(urdf_path=urdf_path)
    palette = {m.attrib['name']: [float(x) for x in m.find('color').attrib['rgba'].split()]
               for m in root.findall('material') if m.find('color') is not None}
    result = []
    for link in root.findall('link'):
        for index, visual in enumerate(link.findall('visual')):
            geometry = visual.find('geometry')
            if geometry is None or len(geometry) != 1:
                raise ValueError(f'Unsupported visual geometry on {link.attrib["name"]}')
            material = visual.find('material')
            rgba = [.62, .65, .69, 1.]
            if material is not None:
                color = material.find('color')
                rgba = ([float(x) for x in color.attrib['rgba'].split()] if color is not None
                        else palette.get(material.get('name'), rgba))
            shape = geometry[0]
            result.append(dict(link=link.attrib['name'], index=index, kind=shape.tag,
                               parameters=dict(shape.attrib), pose=origin(visual.find('origin')),
                               rgba=rgba))
    return result


def stl_mesh(path, scale=(1., 1., 1.)):
    """Read the pinned binary STL assets, retaining all visual triangles."""
    data = Path(path).read_bytes()
    if len(data) < 84:
        raise ValueError('Truncated binary STL')
    count = struct.unpack_from('<I', data, 80)[0]
    if len(data) != 84+50*count or count == 0:
        raise ValueError('Expected a complete binary STL mesh')
    triangles = np.frombuffer(data, dtype=np.dtype([('normal','<f4',(3,)),
        ('vertices','<f4',(3,3)),('attribute','<u2')]), count=count, offset=84)['vertices']
    vertices = triangles.reshape(-1, 3)*xyz(None, scale)
    if not np.isfinite(vertices).all():
        raise ValueError('Nonfinite mesh vertices')
    return vertices.astype(np.float32), np.arange(count*3, dtype=np.uint32).reshape(-1, 3)


def forward_kinematics(joint_positions, base_mode='fixed', base_pose=None, *, urdf_path=None):
    """Independent URDF reference for checking imported link and mount poses."""
    root = scene_document(base_mode, urdf_path=urdf_path)
    children = {j.find('child').attrib['link'] for j in root.findall('joint')}
    roots = [link.attrib['name'] for link in root.findall('link') if link.attrib['name'] not in children]
    if len(roots) != 1:
        raise ValueError('Expected one connected robot root')
    poses = {roots[0]: np.eye(4) if base_pose is None else np.asarray(base_pose, dtype=float)}
    pending = list(root.findall('joint'))
    while pending:
        advanced = False
        for joint in pending[:]:
            parent, child = joint.find('parent').attrib['link'], joint.find('child').attrib['link']
            if parent not in poses:
                continue
            local = origin(joint.find('origin'))
            kind = joint.attrib['type']
            if kind in ('revolute', 'continuous', 'prismatic'):
                axis = xyz(joint.find('axis').get('xyz') if joint.find('axis') is not None else None, (1.,0.,0.))
                value = float(joint_positions.get(joint.attrib['name'], 0.))
                motion = (transform(axis*value, np.eye(3)) if kind == 'prismatic'
                          else transform(np.zeros(3), axis_rotation(axis, value)))
                local = local @ motion
            elif kind != 'fixed':
                raise ValueError(f'Unsupported reference joint type: {kind}')
            poses[child] = poses[parent] @ local
            pending.remove(joint)
            advanced = True
        if not advanced:
            raise ValueError('Disconnected or cyclic URDF')
    return poses

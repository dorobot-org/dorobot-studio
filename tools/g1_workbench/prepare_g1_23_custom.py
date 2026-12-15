"""Build the fixed 23-axis custom Dex1 assembly, offline after source preparation."""
from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import tempfile
from artifact_staging import publish_staging_directory
import urllib.request
import xml.etree.ElementTree as ET

import numpy as np

from assembly import camera_calibration, rpy
from g1_23_geometry import (combine, drilled_plate, finger_collision_parts, homogeneous_solid, inertial_xml,
                            mass_properties, retained_wrist, section_x, stl_bytes, triangles)
from prepare_g1_23_assets import DECLARATION as BODY_DECLARATION, OUTPUT as BODY_CACHE, ROOT
from spatial import rotation_from_rpy

DESIGN = BODY_DECLARATION.with_name('custom-dex1.json')
OUTPUT = ROOT / '.cache/robot-profiles/g1-23dof-custom'
PORTABLE = 'g1_23_custom.urdf'


def digest(data):
    return hashlib.sha256(data).hexdigest()


def publish(path, payload):
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.is_file() and path.read_bytes() == payload:
        return
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as handle:
        temp = Path(handle.name)
        handle.write(payload)
    try:
        os.replace(temp, path)
    finally:
        temp.unlink(missing_ok=True)


def sources(design):
    files = {}
    for source in design['sources']:
        revision = source['revision']
        repository = source['repository']
        directory = ROOT / '.cache/robot-sources' / (repository.split('/')[-1] + '-' + revision)
        for name, expected in source['files'].items():
            path = (directory / name).resolve()
            if not path.is_relative_to(directory.resolve()):
                raise ValueError('Source would escape custom asset cache')
            if not path.is_file():
                url = f'https://raw.githubusercontent.com/{repository}/{revision}/{name}'
                with urllib.request.urlopen(url, timeout=45) as response:
                    payload = response.read()
                if digest(payload) != expected:
                    raise ValueError(f'Changed upstream simulation source: {name}')
                publish(path, payload)
            if digest(path.read_bytes()) != expected:
                raise ValueError(f'Changed cached simulation source: {path}')
            files[(repository, name)] = path
    return files


def vector(values):
    return ' '.join(f'{v:.12g}' for v in values)


def fixed(root, name, parent, child, position=(0, 0, 0), angles=(0, 0, 0)):
    joint = ET.SubElement(root, 'joint', name=name, type='fixed')
    ET.SubElement(joint, 'parent', link=parent)
    ET.SubElement(joint, 'child', link=child)
    ET.SubElement(joint, 'origin', xyz=vector(position), rpy=vector(angles))


def surface(link, filename, color, *, collision=True):
    for tag in (('visual', 'collision') if collision else ('visual',)):
        shape = ET.SubElement(link, tag)
        ET.SubElement(ET.SubElement(shape, 'geometry'), 'mesh', filename=filename)
        if tag == 'visual':
            ET.SubElement(ET.SubElement(shape, 'material', name='machined_aluminum'), 'color', rgba=color)


def optical(root, cameras, name, parent, translation, rotation, *, wrist=False):
    child = name + '_camera_optical'
    ET.SubElement(root, 'link', name=child)
    fixed(root, child + '_mount', parent, child, translation, rpy(rotation))
    cameras[name] = dict(parent=parent, position=list(translation), rotation=rotation.tolist(),
        width=640, height=480, hfov=87., vfov=58., near=.07 if wrist else .1, far=.5 if wrist else 10.,
        source=('Ideal simulated RGB-D pinhole at standalone Camera link origin; +X housing boresight'
                if wrist else 'Mode-4 d435_link with ideal simulated RGB-D pinhole'))


def attach(root, hand, side, design, mount_inertia, aperture):
    wrist = f'{side}_wrist_roll_rubber_hand'
    mount = f'{side}_custom_dex1_adapter'
    adapter = ET.SubElement(root, 'link', name=mount)
    fixed(root, mount + '_joint', wrist, mount, (design['wrist_seam_x_m'], 0, 0))
    surface(adapter, 'meshes/custom-adapter.stl', '.45 .5 .55 1')
    inertial_xml(adapter, mount_inertia)
    names = {j.get('name'): side + '_' + j.get('name').lower() for j in hand if j.get('name')}
    for source in hand:
        part = deepcopy(source)
        part.set('name', names[source.get('name')])
        if part.tag == 'joint':
            for role in ('parent', 'child'):
                item = part.find(role)
                item.set('link', names[item.get('link')])
            if part.get('type') == 'fixed' and part.find('axis') is not None:
                # The source writes a zero axis on its fixed camera joint.
                # Fixed joints have no motion axis to normalize.
                part.remove(part.find('axis'))
            if part.get('type') == 'prismatic':
                limit = part.find('limit')
                if (limit.get('effort'), limit.get('velocity')) != ('0', '0'):
                    raise ValueError('Standalone Dex1 joint metadata changed')
                # Keep the published 0..0.041 m physical travel in the URDF;
                # the action adapter uses the narrower nonpenetrating opening.
                limit.set('effort', str(design['finger_servo_effort_n']))
                limit.set('velocity', str(design['finger_servo_velocity_m_s']))
        root.append(part)
    base = names['Dex1_base_link']
    offset = design['plate_thickness_m'] - design['dex1_rear_land_x_m']
    fixed(root, base + '_mount', mount, base, (offset, 0, 0))
    tcp = f'{side}_grasp_tcp'
    ET.SubElement(root, 'link', name=tcp)
    fixed(root, tcp + '_mount', base, tcp, (design['tcp_x_m'], aperture['tcp_y_m'], 0))


def build(directory, design, body, files):
    ros = 'unitreerobotics/unitree_ros'
    dexdir = 'robots/dexterous_hand_description/dex1_1/'
    hand = ET.parse(files[(ros, dexdir + 'dex1_1.urdf')]).getroot()
    template = ET.parse(files[(ros, 'robots/g1_description/g1_29dof_rev_1_0.urdf')]).getroot()
    root = ET.parse(BODY_CACHE / body['body_file']).getroot()
    root.set('name', design['identity'])
    meshes = directory / 'meshes'
    meshes.mkdir(parents=True)
    for mesh in set(m.get('filename') for m in root.iter('mesh')):
        if not mesh.endswith('wrist_roll_rubber_hand.STL'):
            (directory / mesh).write_bytes((BODY_CACHE / mesh).read_bytes())
    dex_meshes = {}
    for mesh in sorted({m.get('filename') for m in hand.iter('mesh')}):
        data = files[(ros, dexdir + mesh)].read_bytes()
        (directory / mesh).write_bytes(data)
        dex_meshes[Path(mesh).stem] = triangles(data)
    for key, path in files.items():
        if key[1] == 'LICENSE':
            (directory / (key[0].split('/')[-1] + '-LICENSE')).write_bytes(path.read_bytes())
    plug_file = files[('Uoghluvm/unitree-g1-hand-connector', 'G1_Connector_Custom.stl')]
    plug = triangles(plug_file.read_bytes()) / 1000
    # STEP/STL axes are mm, with plug longitudinal +Z and flats normal to Y.
    # In the design the insertion axis is +wrist X and flats remain normal to Y.
    plug = plug @ rotation_from_rpy((0, np.pi / 2, 0)).T
    plug[:, :, 0] -= design['plug_length_m']
    plate_path = directory / 'plate-mm.stl'
    plate = drilled_plate(design, plate_path)
    plate_path.unlink()
    adapter = np.concatenate([plug, plate])
    (meshes / 'custom-adapter.stl').write_bytes(stl_bytes(adapter))
    density = design['adapter_density_kg_m3']
    mount_inertia = combine([homogeneous_solid(part, density) for part in (plug, plate)])
    # At increasing q, finger 1 moves toward -Y and finger 2 toward +Y.
    inner = []
    for idx in (1, 2):
        j = hand.find(f"joint[@name='Dex1_finger_joint_{idx}']")
        offset = np.fromstring(j.find('origin').get('xyz'), sep=' ')
        finger_name = 'Dex1_finger_link_' + str(idx)
        faces = dex_meshes[finger_name]
        section = section_x(faces + offset, design['tcp_x_m'])
        inner.append(float(section[:, 1].max() if idx == 1 else section[:, 1].min()))
        link = hand.find(f"link[@name='{finger_name}']")
        link.remove(link.find('collision'))
        cuts = [x - offset[0] for x in design['finger_collision_cut_x_m']]
        for part, geometry in zip(('rack', 'shank', 'jaw'), finger_collision_parts(faces, cuts), strict=True):
            name = f'meshes/{finger_name}-{part}.stl'
            (directory / name).write_bytes(stl_bytes(geometry))
            shape = ET.SubElement(link, 'collision', name=part)
            ET.SubElement(ET.SubElement(shape, 'geometry'), 'mesh', filename=name)
    zero_gap = inner[1] - inner[0]
    aperture = dict(reference_x_m=design['tcp_x_m'], tcp_y_m=sum(inner) / 2,
        zero_slide_gap_m=zero_gap, slide_bounds_m=[0., .041],
        width_bounds_m=[0., .082 + zero_gap], width_semantics='signed pad-plane gap at the specified transverse section')
    if not -.003 < zero_gap < -.001:
        raise ValueError('Unexpected standalone Dex1 fingertip registration')
    cameras, wrists = {}, {}
    # ROS optical +Z forward, +X right and +Y down in an X-forward housing.
    housing_from_optical = np.array([[0., 0., 1.], [-1., 0., 0.], [0., -1., 0.]])
    optical(root, cameras, 'head', 'd435_link', (0, 0, 0), housing_from_optical)
    for side in ('left', 'right'):
        name = f'{side}_wrist_roll_rubber_hand'
        link = root.find(f"link[@name='{name}']")
        mesh = f'meshes/{name}.STL'
        retained = retained_wrist(triangles((BODY_CACHE / mesh).read_bytes()), design['wrist_seam_x_m'])
        replacement = f'meshes/{side}_retained_wrist.stl'
        (directory / replacement).write_bytes(stl_bytes(retained))
        original = mass_properties(link.find('inertial'))
        palm = mass_properties(template.find(f"link[@name='{side}_rubber_hand']/inertial"))
        palm_center = palm[1] + design['palm_template_origin_in_wrist_m'][side]
        retained_properties = combine([original, (-palm[0], palm_center, -palm[2])])
        inertial_xml(link, retained_properties)
        for vertex_mesh in link.iter('mesh'):
            vertex_mesh.set('filename', replacement)
        wrists[side] = dict(retained_mass_kg=retained_properties[0], com_m=retained_properties[1].tolist(),
            inertia_at_com_kg_m2=retained_properties[2].tolist(), assumed_removed_mass_kg=palm[0])
        attach(root, hand, side, design, mount_inertia, aperture)
        optical(root, cameras, side + '_wrist', side + '_camera', (0, 0, 0), housing_from_optical, wrist=True)
    ET.indent(root)
    (directory / PORTABLE).write_bytes(ET.tostring(root, encoding='utf-8', xml_declaration=True))
    expected = set(body['body_joint_names']) | {f'{s}_dex1_finger_joint_{i}' for s in ('left','right') for i in (1,2)}
    actual = [j.get('name') for j in root.findall('joint') if j.get('type') != 'fixed']
    if len(actual) != 27 or set(actual) != expected:
        raise ValueError('Custom simulation assembly must retain 23 body and four gripper scalar joints')
    record = dict(schema='dorobot.g1-23-custom-assembly.v1', identity=design['identity'],
        body_sha256=body['body_sha256'], design_sha256=digest(DESIGN.read_bytes().replace(b'\r\n', b'\n')),
        urdf=PORTABLE, wrists=wrists, adapter_mass_kg=mount_inertia[0], aperture=aperture,
        cameras=camera_calibration(cameras), qualifications=design['qualifications'],
        files={p.relative_to(directory).as_posix(): digest(p.read_bytes()) for p in sorted(directory.rglob('*')) if p.is_file()})
    (directory / 'assembly.json').write_text(json.dumps(record, indent=2) + '\n', encoding='utf-8', newline='\n')
    return record


def prepare():
    from manage import lock
    from prepare_g1_23_assets import geometry_ready, prepare as prepare_body
    with lock('custom-g1-23-assembly-preparation'):
        if not geometry_ready():
            prepare_body()
        body = json.loads(BODY_DECLARATION.read_text(encoding='utf-8'))
        design = json.loads(DESIGN.read_text(encoding='utf-8'))
        files = sources(design)
        OUTPUT.mkdir(parents=True, exist_ok=True)
        # Construct in an incomplete directory, then publish an immutable directory
        # followed by the manifest pointer. Readers can keep using prior assets.
        with publish_staging_directory(OUTPUT,prefix='.assembly-incomplete-') as stage:
            directory = Path(stage) / 'assembly'
            record = build(directory, design, body, files)
            identifier = digest((directory / 'assembly.json').read_bytes())
            target = OUTPUT / identifier
            if target.exists():
                for relative in [*record['files'], 'assembly.json']:
                    if (target / relative).read_bytes() != (directory / relative).read_bytes():
                        raise ValueError(f'Changed previously prepared custom assembly: {relative}')
            else:
                directory.rename(target)
            publish(OUTPUT / 'current.json', json.dumps({'assembly_sha256': identifier}).encode())
        return record


if __name__ == '__main__':
    print(json.dumps(prepare(), indent=2))

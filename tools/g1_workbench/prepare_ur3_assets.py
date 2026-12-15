"""Prepare pinned official UR3 geometry without ROS or another physics engine.

Use a mise-managed Python and project-local asset-tools virtual environment with
requirements-robot-assets.txt. Outputs stay under .cache/robot-profiles/dual-ur3;
runtime code never downloads or imports these build-only packages. This expands
the manufacturer's Xacro, not an independently recreated kinematic chain.
"""
from concurrent.futures import ThreadPoolExecutor
import copy
import hashlib
import json
from pathlib import Path
import urllib.request
import xml.etree.ElementTree as ET

ROOT=Path(__file__).resolve().parents[2]
DECLARATION=ROOT/'data/robot_profiles/dual-ur3/sources.json'
GRIPPER_DECLARATION=DECLARATION.with_name('gripper-sources.json')
OUTPUT=ROOT/'.cache/robot-profiles/dual-ur3'


def digest(data):return hashlib.sha256(data).hexdigest()


def checked_file(path,expected):
    if not path.is_file():raise ValueError(f'Missing robot asset: {path}')
    data=path.read_bytes()
    if digest(data)!=expected:raise ValueError(f'Robot asset checksum differs: {path}')
    return data


def sources(declaration_path=DECLARATION,cache_prefix='ur3'):
    declaration=json.loads(declaration_path.read_text(encoding='utf-8'))
    source=ROOT/'.cache/robot-sources'/(cache_prefix+'-'+declaration['revision'])
    def fetch(item):
        relative=Path(item['path'])
        target=(source/relative).resolve()
        if not target.is_relative_to(source.resolve()):raise ValueError('Source path escapes cache')
        expected=f"https://raw.githubusercontent.com/{declaration['repository']}/{declaration['revision']}/{relative.as_posix()}"
        if item['url']!=expected:raise ValueError('Source URL differs from the pinned repository')
        if not target.is_file():
            request=urllib.request.Request(expected,headers={'User-Agent':'dorobot-asset-preparation'})
            with urllib.request.urlopen(request,timeout=90) as response:data=response.read()
            if digest(data)!=item['sha256']:raise ValueError(f'Download checksum differs: {relative}')
            target.parent.mkdir(parents=True,exist_ok=True)
            temporary=target.with_suffix(target.suffix+'.pending');temporary.write_bytes(data);temporary.replace(target)
        checked_file(target,item['sha256'])
    with ThreadPoolExecutor(max_workers=4) as pool:list(pool.map(fetch,declaration['files']))
    return declaration,source


def expanded_arms(source,output,gripper_source=None):
    import xacro
    # Only this include uses ROS package resolution in the selected UR3 path.
    # Rewrite it in an isolated generated copy, retaining the original untouched.
    macro=(source/'urdf/ur_macro.xacro').read_text(encoding='utf-8')
    old='$(find ur_description)/urdf/inc/ur_common.xacro'
    if macro.count(old)!=1:raise ValueError('Pinned UR macro include changed')
    macro=macro.replace(old,(source/'urdf/inc/ur_common.xacro').as_posix())
    prepared=output/'ur_macro.local.xacro';prepared.write_text(macro,encoding='utf-8')
    root=ET.Element('robot',{'name':'dual_ur3_manufacturer_arms','xmlns:xacro':'http://wiki.ros.org/xacro'})
    ET.SubElement(root,'xacro:include',filename=prepared.as_posix())
    if gripper_source:
        directory=gripper_source/'grippers/robotiq_description/urdf'
        macro=(directory/'robotiq_2f_85_macro.urdf.xacro').read_text(encoding='utf-8')
        old='$(find robotiq_description)/urdf/2f_85.ros2_control.xacro'
        if macro.count(old)!=1:raise ValueError('Pinned Robotiq include changed')
        # This wrapper always sets include_ros2_control=false. Xacro eagerly
        # evaluates includes even for unused macros; omit that unused control
        # include in the generated copy so asset preparation needs no ROS.
        include=f'<xacro:include filename="{old}" />'
        if macro.count(include)!=1:raise ValueError('Pinned Robotiq control include shape changed')
        macro=macro.replace(include,'<!-- ROS2 control omitted: geometry-only include_ros2_control=false -->')
        local=output/'robotiq_2f_85_macro.local.xacro';local.write_text(macro,encoding='utf-8')
        ET.SubElement(root,'xacro:include',filename=local.as_posix())
    ET.SubElement(root,'link',name='simulation_world')
    for side,y,yaw in [('left',.30,-1.5707963267948966),('right',-.30,1.5707963267948966)]:
        arm=ET.SubElement(root,'xacro:ur_robot',name=f'{side}_ur3',tf_prefix=f'{side}_',parent='simulation_world',
            joint_limits_parameters_file=(source/'config/ur3/joint_limits.yaml').as_posix(),
            kinematics_parameters_file=(source/'config/ur3/default_kinematics.yaml').as_posix(),
            physical_parameters_file=(source/'config/ur3/physical_parameters.yaml').as_posix(),
            visual_parameters_file=(source/'config/ur3/visual_parameters.yaml').as_posix(),
            force_abs_paths='false',smart_panel='false')
        ET.SubElement(arm,'origin',xyz=f'0 {y} .78',rpy=f'0 0 {yaw}')
        if gripper_source:
            # Tool-frame attachment for geometry/FK inspection only. Hardware
            # flange adapter and camera brackets must be qualified separately.
            grip=ET.SubElement(root,'xacro:robotiq_gripper',name=f'{side}_2f85',prefix=f'{side}_',
                parent=f'{side}_tool0',include_ros2_control='false')
            ET.SubElement(grip,'origin',xyz='0 0 0',rpy='0 0 0')
    wrapper=output/'dual_ur3.xacro';ET.ElementTree(root).write(wrapper,encoding='utf-8',xml_declaration=True)
    return ET.fromstring(xacro.process_file(str(wrapper)).toxml())


def convert_visual(path,output,prefix=''):
    """Keep COLLADA transforms and each material; export runtime-readable STL."""
    import numpy as np
    import trimesh
    scene=trimesh.load_scene(path,process=False)
    records=[]
    for index,node in enumerate(sorted(scene.graph.nodes_geometry)):
        matrix,name=scene.graph[node]
        mesh=scene.geometry[name].copy();mesh.apply_transform(matrix)
        if not len(mesh.faces) or not np.isfinite(mesh.vertices).all():raise ValueError('Invalid manufacturer visual geometry')
        material=getattr(mesh.visual,'material',None)
        color=getattr(material,'baseColorFactor',None)
        if color is None:color=getattr(material,'diffuse',None)
        rgba=(np.asarray(color,dtype=float)/255).tolist() if color is not None else [.62,.65,.69,1.]
        filename=f'{prefix}{path.stem}-{index}.stl';target=output/filename
        target.write_bytes(trimesh.exchange.stl.export_stl(mesh))
        records.append(dict(filename=filename,rgba=rgba,triangles=len(mesh.faces),sha256=digest(target.read_bytes())))
    if not records:raise ValueError('No manufacturer visual meshes converted')
    return records


def portable_geometry(root,source,gripper_source=None):
    meshes=OUTPUT/'meshes';meshes.mkdir(exist_ok=True)
    converted={}
    def resolve(uri):
        if uri.startswith('package://ur_description/meshes/ur3/'):
            return source/uri.removeprefix('package://ur_description/'),'ur3-'
        if gripper_source and uri.startswith('package://robotiq_description/meshes/') and '/2f_85/' in uri:
            return gripper_source/'grippers/robotiq_description'/uri.removeprefix('package://robotiq_description/'),'robotiq-'
        raise ValueError('Unexpected manufacturer mesh URI')
    for link in root.findall('link'):
        for visual in list(link.findall('visual')):
            geometry=visual.find('geometry');shape=geometry.find('mesh')
            if shape is None:continue
            uri=shape.get('filename');original,prefix=resolve(uri)
            if '/visual/' not in uri:raise ValueError('Unexpected manufacturer visual source')
            if uri not in converted:converted[uri]=convert_visual(original,meshes,prefix)
            link.remove(visual)
            for item in converted[uri]:
                replacement=copy.deepcopy(visual)
                replacement.find('geometry/mesh').set('filename','meshes/'+item['filename'])
                existing=replacement.find('material')
                if existing is not None:replacement.remove(existing)
                material=ET.SubElement(replacement,'material',name='ur3-'+item['filename'])
                ET.SubElement(material,'color',rgba=' '.join(f'{v:.8g}' for v in item['rgba']))
                link.append(replacement)
        for mesh in link.findall('collision/geometry/mesh'):
            uri=mesh.get('filename');original,prefix=resolve(uri)
            if '/collision/' not in uri:raise ValueError('Unexpected manufacturer collider source')
            name=prefix+'collision-'+original.name
            (meshes/name).write_bytes(original.read_bytes())
            mesh.set('filename','meshes/'+name)
    return converted


def prepare():
    declaration,source=sources();OUTPUT.mkdir(parents=True,exist_ok=True)
    root=expanded_arms(source,OUTPUT)
    converted=portable_geometry(root,source)
    movable=[j for j in root.findall('joint') if j.get('type')!='fixed']
    if len(movable)!=12:raise ValueError('Expected two manufacturer six-axis chains')
    path=OUTPUT/'dual_ur3_arms.urdf';ET.indent(root);ET.ElementTree(root).write(path,encoding='utf-8',xml_declaration=True)
    (OUTPUT/'UR-DESCRIPTION-LICENSE').write_bytes((source/'LICENSE').read_bytes())
    result=dict(schema='dorobot.robot-asset-preparation.v1',robot_profile='dual-ur3-2f85-3cam',
        source_revision=declaration['revision'],urdf_sha256=digest(path.read_bytes()),
        movable_joints=[j.get('name') for j in movable],converted=converted,
        scope='Official dual UR3 arms only; grippers, camera mounts and physics/capture qualification pending',
        complete_assembly=False,runnable=False)
    (OUTPUT/'prepared.json').write_text(json.dumps(result,indent=2)+'\n',encoding='utf-8')
    gripper_declaration,gripper_source=sources(GRIPPER_DECLARATION,'robotiq')
    preview=expanded_arms(source,OUTPUT,gripper_source)
    preview_converted=portable_geometry(preview,source,gripper_source)
    movable=[j for j in preview.findall('joint') if j.get('type')!='fixed']
    independent=[j for j in movable if j.find('mimic') is None]
    if len(movable)!=24 or len(independent)!=14:raise ValueError('Expected 12 arm joints and two six-joint/one-actuator grippers')
    preview_path=OUTPUT/'dual_ur3_grippers_preview.urdf';ET.indent(preview);ET.ElementTree(preview).write(preview_path,encoding='utf-8',xml_declaration=True)
    for relative,name in [('LICENSE','ROBOTIQ-LICENSE'),('grippers/LICENSE','ROBOTIQ-GRIPPERS-LICENSE')]:
        (OUTPUT/name).write_bytes((gripper_source/relative).read_bytes())
    preview_record=dict(schema='dorobot.robot-asset-preparation.v1',robot_profile='dual-ur3-2f85-3cam',
        source_revision=declaration['revision'],gripper_revision=gripper_declaration['revision'],
        urdf_sha256=digest(preview_path.read_bytes()),movable_joints=[j.get('name') for j in movable],
        independent_joints=[j.get('name') for j in independent],converted=preview_converted,
        scope='Official arm and gripper geometry/FK preview; flange adapter, cameras and contact dynamics pending',
        complete_assembly=False,runnable=False)
    (OUTPUT/'gripper-preview.json').write_text(json.dumps(preview_record,indent=2)+'\n',encoding='utf-8')
    print(json.dumps(dict(output=str(path),arm_joints=12,gripper_preview=str(preview_path),
        preview_movable_joints=len(movable),independent_actuators=len(independent),
        visual_parts=sum(map(len,preview_converted.values())),runnable=False)))
    return result


if __name__=='__main__':prepare()

"""Rebuild the unqualified Hand-E candidate from pinned BSD ROS descriptions.

Offline asset tools only. No STEP, CAD tool, native device, service or runtime
factory is used. Outputs are immutable, independently identified candidates.
"""
import argparse
import copy
from importlib.metadata import version,PackageNotFoundError
import json
import math
from pathlib import Path
import uuid
import xml.etree.ElementTree as ET

from artifact_staging import publish_staging_directory
from prepare_ur3_assets import sources,expanded_arms,convert_visual,checked_file
from ur3_hand_e_model import (ROOT,CACHE,PROFILE_ID,ACTION_NAMES,PHYSICAL_NAMES,CAMERAS,
                             canonical,sha,validate_prepared)

DECLARATION=ROOT/'data/robot_profiles/dual-ur3-hand-e/sources.json'
DESIGN=DECLARATION.with_name('assembly.json')
REQUIREMENTS=Path(__file__).with_name('requirements-robot-assets.txt')


def asset_versions():
    result={}
    for line in REQUIREMENTS.read_text(encoding='utf-8').splitlines():
        if not line.strip() or line.startswith('#'):continue
        name,expected=line.split('==')
        try:actual=version(name)
        except PackageNotFoundError:raise ValueError('Install project requirements-robot-assets.txt in an isolated asset environment') from None
        if actual!=expected:raise ValueError(f'Asset dependency version differs: {name} requires {expected}, found {actual}')
        result[name]=actual
    return result


def fmt(values):return ' '.join(f'{value:.13g}' for value in values)
def write_json(path,value):path.write_bytes(json.dumps(value,indent=2,allow_nan=False).encode()+b'\n')
def source_sha(path):return sha(Path(path).read_bytes().replace(b'\r\n',b'\n'))


def dae_parts(path,*,raw_hand_e_frame=False):
    """Keep material groups and pinned Hand-E link coordinates, not STEP data."""
    import numpy as np
    ns={'c':'http://www.collada.org/2005/11/COLLADASchema'}
    doc=ET.parse(path);axis=doc.find('.//c:up_axis',ns)
    if axis is None or axis.text!=('Y_UP' if raw_hand_e_frame else 'Z_UP'):
        raise ValueError('Pinned Hand-E DAE coordinate declaration changed')
    unit=doc.find('.//c:unit',ns)
    if raw_hand_e_frame:
        if unit is not None:raise ValueError('Pinned Hand-E body unit changed')
    elif unit is None or unit.get('meter')!='1':raise ValueError('Expected metre-scale Hand-E fingers')
    nodes=doc.findall('.//c:visual_scene//c:node',ns)
    if any(c.tag.rsplit('}',1)[-1] in ('rotate','translate','scale','matrix') for node in nodes for c in node):
        raise ValueError('Pinned Hand-E DAE node transforms changed')
    colors={e.get('id'):e.find('.//c:diffuse/c:color',ns).text for e in doc.findall('.//c:effect',ns)}
    materials={e.get('id'):colors[e.find('c:instance_effect',ns).get('url')[1:]] for e in doc.findall('.//c:library_materials/c:material',ns)}
    bindings={e.get('symbol'):materials[e.get('target')[1:]] for e in doc.findall('.//c:instance_material',ns)}
    for mesh in doc.findall('.//c:geometry/c:mesh',ns):
        position=mesh.find('c:vertices/c:input[@semantic="POSITION"]',ns).get('source')[1:]
        vertices=np.fromstring(mesh.find(f'c:source[@id="{position}"]/c:float_array',ns).text,sep=' ').reshape(-1,3)
        for group in mesh.findall('c:triangles',ns):
            inputs=group.findall('c:input',ns);stride=max(int(v.get('offset',0)) for v in inputs)+1
            offset=next(int(v.get('offset',0)) for v in inputs if v.get('semantic')=='VERTEX')
            indices=np.fromstring(group.find('c:p',ns).text,sep=' ',dtype=int).reshape(-1,stride)[:,offset]
            faces=vertices[indices.reshape(-1,3)]
            if not len(faces) or not np.isfinite(faces).all():raise ValueError('Invalid Hand-E visual mesh')
            yield bindings.get(group.get('material'),'0.1 0.1 0.1 1'),faces


def collision_slices(faces,cuts):
    """Use the existing SciPy hull implementation for BSD mesh slab pieces."""
    import numpy as np
    from scipy.spatial import ConvexHull
    for lower,upper in zip(cuts,cuts[1:]):
        points=[faces[(faces[:,:,2]>=lower)&(faces[:,:,2]<=upper)]]
        for plane in (lower,upper):
            for index in range(3):
                a,b=faces[:,index],faces[:,(index+1)%3];select=(a[:,2]<plane)!=(b[:,2]<plane)
                a,b=a[select],b[select]
                if len(a):points.append(a+(b-a)*((plane-a[:,2])/(b[:,2]-a[:,2]))[:,None])
        cloud=np.unique(np.round(np.concatenate(points),10),axis=0)
        if len(cloud)<4:raise ValueError('Empty Hand-E collision slice')
        hull=ConvexHull(cloud);tri=cloud[hull.simplices].copy()
        reverse=(np.cross(tri[:,1]-tri[:,0],tri[:,2]-tri[:,0])*hull.equations[:,:3]).sum(1)<0
        tri[reverse]=tri[reverse][:,[0,2,1]]
        yield tri


def joint(root,name,kind,parent,child,xyz=(0,0,0),rpy=(0,0,0)):
    node=ET.SubElement(root,'joint',name=name,type=kind)
    ET.SubElement(node,'parent',link=parent);ET.SubElement(node,'child',link=child)
    ET.SubElement(node,'origin',xyz=fmt(xyz),rpy=fmt(rpy));return node


def geometry(link,kind,name,shape,attributes,xyz=(0,0,0),rgba='.35 .35 .35 1'):
    node=ET.SubElement(link,kind,name=name);ET.SubElement(node,'origin',xyz=fmt(xyz),rpy='0 0 0')
    ET.SubElement(ET.SubElement(node,'geometry'),shape,**attributes)
    if kind=='visual':ET.SubElement(ET.SubElement(node,'material',name=name+'-color'),'color',rgba=rgba)


def box(root,name,parent,xyz,size,density,*,rpy=(0,0,0),rgba='.18 .20 .22 1'):
    import numpy as np
    from g1_23_geometry import inertial_xml
    link=ET.SubElement(root,'link',name=name);joint(root,name+'_mount','fixed',parent,name,xyz,rpy)
    size=np.asarray(size);mass=density*float(np.prod(size))
    inertial_xml(link,(mass,np.zeros(3),np.diag(mass*(sum(size**2)-size**2)/12)))
    for kind in ('visual','collision'):geometry(link,kind,name,'box',{'size':fmt(size)},rgba=rgba)


def cameras(root,design):
    import numpy as np
    from scipy.spatial.transform import Rotation
    camera=design['camera'];pitch=math.atan2(*camera['wrist_aim_offset_m'])
    axis=np.array([0.,-math.sin(pitch),math.cos(pitch)]);optical=np.asarray(camera['wrist_optical_position_m'])
    for side in ('left','right'):
        box(root,side+'_camera_bracket',side+'_hand_e_base',(0,.049,.028),(.018,.028,.005),2699.)
        box(root,side+'_camera_standoff',side+'_camera_bracket',(0,.017,.011),(.018,.006,.027),2699.)
        box(root,side+'_camera_body',side+'_hand_e_base',optical-axis*.009,(.031,.026,.018),1450.,rpy=(pitch,0,0),rgba='.08 .09 .10 1')
        name=side+'_wrist_optical';ET.SubElement(root,'link',name=name)
        joint(root,name+'_fixed','fixed',side+'_camera_body',name,(0,0,.00901))
    head=np.asarray(camera['external_position_m']);direction=np.asarray(camera['external_lookat_m'])-head;direction/=np.linalg.norm(direction)
    right=np.array([0.,1.,0.]);down=np.cross(direction,right);rotation=np.stack((right,down,direction),axis=1)
    box(root,'external_camera_body','simulation_world',head-direction*.012,(.05,.04,.024),1450.,rpy=Rotation.from_matrix(rotation).as_euler('xyz'))
    ET.SubElement(root,'link',name='external_optical');joint(root,'external_optical_fixed','fixed','external_camera_body','external_optical',(0,0,.01201))


def build(stage,arm_source,hande_source,design):
    """All source transforms are rebuilt inside this new publication stage."""
    import numpy as np
    from g1_23_geometry import stl_bytes,inertial_xml,homogeneous_solid
    root=expanded_arms(arm_source,stage);root.set('name','dual_ur3_hand_e_simulation_candidate_v1')
    for base in design['arm_bases']:
        mount=next((j for j in root.findall('joint') if j.find('parent').get('link')=='simulation_world'
                    and j.find('child').get('link')==base['side']+'_base_link'),None)
        if mount is None:raise ValueError('Pinned UR base mount changed')
        mount.find('origin').set('xyz',fmt(base['xyz_m']));mount.find('origin').set('rpy',fmt(base['rpy_rad']))
    mesh_dir=stage/'meshes';mesh_dir.mkdir()
    converted={}
    for link in root.findall('link'):
        for visual in list(link.findall('visual')):
            mesh=visual.find('geometry/mesh')
            if mesh is None:continue
            uri=mesh.get('filename');prefix='package://ur_description/'
            if not uri.startswith(prefix+'meshes/ur3/visual/'):raise ValueError('Unexpected UR visual URI')
            if uri not in converted:converted[uri]=convert_visual(arm_source/uri.removeprefix(prefix),mesh_dir,'ur3-')
            link.remove(visual)
            for item in converted[uri]:
                value=copy.deepcopy(visual);value.find('geometry/mesh').set('filename','meshes/'+item['filename'])
                material=value.find('material')
                if material is not None:value.remove(material)
                ET.SubElement(ET.SubElement(value,'material',name=item['filename']+'-color'),'color',rgba=fmt(item['rgba']));link.append(value)
        for mesh in link.findall('collision/geometry/mesh'):
            uri=mesh.get('filename');prefix='package://ur_description/'
            if not uri.startswith(prefix+'meshes/ur3/collision/'):raise ValueError('Unexpected UR collision URI')
            original=arm_source/uri.removeprefix(prefix);name='ur3-collision-'+original.name
            (mesh_dir/name).write_bytes(original.read_bytes());mesh.set('filename','meshes/'+name)
    # Wrapper expansion scratch contains stage paths; never publish those files.
    for name in ('ur_macro.local.xacro','dual_ur3.xacro'):(stage/name).unlink()
    hand=hande_source/'grippers/robotiq_description';visuals={};colliders={};mass_records={}
    for part in ('hand-e','left_finger','right_finger'):
        groups=list(dae_parts(hand/f'meshes/visual/hand_e/{part}.dae',raw_hand_e_frame=part=='hand-e'))
        visuals[part]=[]
        for index,(color,faces) in enumerate(groups):
            name=f'hande-{part}-visual-{index}.stl';(mesh_dir/name).write_bytes(stl_bytes(faces));visuals[part].append((name,color))
        if part=='hand-e':
            name='hande-body-collision.stl';(mesh_dir/name).write_bytes((hand/'meshes/collision/hand_e/hand-e.stl').read_bytes());colliders[part]=[name]
            continue
        faces=np.concatenate([faces for _,faces in groups]);properties=homogeneous_solid(faces,design['gripper']['moving_density_kg_m3'])
        mass_records[part]=dict(mass_kg=float(properties[0]),center_m=properties[1].tolist(),inertia_kg_m2=properties[2].tolist(),basis=design['gripper']['inertia_basis'])
        # Pinned material boundaries separate internal rack and exposed upright.
        sections={'rack':[f for _,f in groups if f[:,:,2].max()<=.04],
                  'upright':[f for _,f in groups if f[:,:,2].max()>.04]}
        if len(sections['upright'])!=1 or not sections['rack']:raise ValueError('Pinned Hand-E material partition changed')
        colliders[part]=[]
        for role,group in sections.items():
            for index,tri in enumerate(collision_slices(np.concatenate(group),design['gripper']['collision_slices_m'][role])):
                name=f'hande-{part}-{role}-{index}.stl';(mesh_dir/name).write_bytes(stl_bytes(tri));colliders[part].append(name)
    macro=ET.parse(hand/'urdf/robotiq_hand_e_macro.urdf.xacro')
    inertia=next(node for node in macro.iter('inertial') if abs(float(node.find('mass').get('value'))-.86387)<1e-9)
    for side in ('left','right'):
        design_plate=design['coupler'];radius=design_plate['radius_m'];length=design_plate['length_m'];mass=math.pi*radius**2*length*design_plate['density_kg_m3']
        link=ET.SubElement(root,'link',name=side+'_coupler');joint(root,side+'_coupler_flange','fixed',side+'_tool0',side+'_coupler')
        inertial_xml(link,(mass,np.array([0.,0.,length/2]),np.diag([mass*(3*radius**2+length**2)/12]*2+[mass*radius**2/2])))
        for kind in ('visual','collision'):geometry(link,kind,side+'-authored-coupler-envelope','cylinder',dict(radius=str(radius),length=str(length)),(0,0,length/2))
        for part in visuals:
            name=side+('_hand_e_base' if part=='hand-e' else '_'+part);link=ET.SubElement(root,'link',name=name)
            if part=='hand-e':
                joint(root,name+'_mount','fixed',side+'_coupler',name,(0,0,design['gripper']['body_mount_z_m']));link.append(copy.deepcopy(inertia))
            else:
                left=part.startswith('left');j=joint(root,name+'_joint','prismatic',side+'_hand_e_base',name,design['gripper']['slide_origins_m'][0 if left else 1])
                ET.SubElement(j,'axis',xyz='1 0 0' if left else '-1 0 0')
                ET.SubElement(j,'limit',lower='0',upper='.025',effort=str(design['controller']['finger']['effort']),velocity=str(design['controller']['finger']['velocity']))
                props=mass_records[part];inertial_xml(link,(props['mass_kg'],np.array(props['center_m']),np.array(props['inertia_kg_m2'])))
            for filename,color in visuals[part]:geometry(link,'visual',filename,'mesh',{'filename':'meshes/'+filename},rgba=color)
            for filename in colliders[part]:geometry(link,'collision',filename,'mesh',{'filename':'meshes/'+filename})
        for suffix,z in (('device_tcp',design['gripper']['device_tcp_base_z_m']),('task_contact',design['gripper']['task_contact_base_z_m'])):
            name=side+'_'+suffix;ET.SubElement(root,'link',name=name);joint(root,name+'_fixed','fixed',side+'_hand_e_base',name,(0,0,z),(0,0,-math.pi/2))
    cameras(root,design)
    movable=[node.get('name') for node in root.findall('joint') if node.get('type')!='fixed']
    if tuple(movable)!=PHYSICAL_NAMES:raise ValueError('Unexpected Hand-E physical coordinate order')
    ET.indent(root);(stage/'dual_ur3_hand_e.urdf').write_bytes(ET.tostring(root,encoding='utf-8',xml_declaration=True))
    for source,target in ((arm_source/'LICENSE','UR-LICENSE'),(hande_source/'LICENSE','ROBOTIQ-LICENSE'),(hande_source/'grippers/LICENSE','ROBOTIQ-GRIPPERS-LICENSE')):(stage/target).write_bytes(source.read_bytes())
    return root,mass_records


def sampling(design):
    # This candidate deliberately uses only the centred, square-pixel identity
    # case of the existing pinhole contract. Do not import rendering/device code
    # into the offline asset environment or invent a second general remapper.
    camera=design['camera'];width=camera['width'];height=camera['height'];matrix=camera['K'];focal=matrix[0][0]
    if (type(width) is not int or type(height) is not int or width%2 or height%2
            or not 1<=width<=4096 or not 1<=height<=4096 or isinstance(focal,bool)
            or not math.isfinite(focal) or focal<=0
            or matrix!=[[focal,0,width/2],[0,focal,height/2],[0,0,1]]):
        raise ValueError('Hand-E candidate requires its centred square-pixel identity calibration')
    projection=dict(intrinsics=matrix,width=width,height=height,native_width=width,native_height=height,
        native_intrinsics=matrix,mapping='pinhole-ray-remap; RGB bilinear, depth/segmentation nearest',
        depth_units='meters',depth_axis='optical +Z',image_origin='top-left')
    return {name:dict(link=link,width=camera['width'],height=camera['height'],intrinsics=camera['K'],near=camera['clip_m'][name][0],far=camera['clip_m'][name][1],projection=projection,calibration=camera['calibration']) for name,link in CAMERAS.items()}


def prepare(output=CACHE,*,arm_source=None,hande_source=None):
    versions=asset_versions()
    design=json.loads(DESIGN.read_text(encoding='utf-8'));declaration=json.loads(DECLARATION.read_text(encoding='utf-8'))
    arm_decl=ROOT/declaration['arm_declaration'];arm=json.loads(arm_decl.read_text(encoding='utf-8'))
    if arm_source is None:_,arm_source=sources(arm_decl,'ur3')
    if hande_source is None:_,hande_source=sources(DECLARATION,'robotiq-hande')
    for record,directory in ((arm,arm_source),(declaration,hande_source)):
        for item in record['files']:checked_file(Path(directory)/item['path'],item['sha256'])
    output=Path(output).absolute()
    if not output.resolve().is_relative_to(ROOT.resolve()):raise ValueError('Candidate output must stay in the project workspace')
    if any(p.is_symlink() or p.is_junction() for p in (output,*output.parents)):
        raise ValueError('Candidate output cannot use linked paths')
    output.mkdir(parents=True,exist_ok=True);output=output.resolve(strict=True)
    with publish_staging_directory(output,prefix='.hande-stage-') as stage:
        root,moving=build(stage,Path(arm_source),Path(hande_source),design)
        sensor=sampling(design)
        urdf_sha=sha((stage/'dual_ur3_hand_e.urdf').read_bytes())
        files={path.relative_to(stage).as_posix():sha(path.read_bytes()) for path in sorted(stage.rglob('*')) if path.is_file()}
        # Source/design identity is path-independent and includes authored code.
        helper_names=('prepare_ur3_hand_e.py','prepare_ur3_assets.py','ur3_hand_e_model.py','g1_23_geometry.py','requirements-robot-assets.txt')
        generator={name:source_sha(Path(__file__).with_name(name)) for name in helper_names}
        identity=dict(arm_revision=arm['revision'],arm_declaration_sha256=source_sha(arm_decl),hande_revision=declaration['revision'],hande_declaration_sha256=source_sha(DECLARATION),design_sha256=source_sha(DESIGN),generator_sources=generator,asset_libraries=versions)
        kin=sha(canonical(dict(urdf=urdf_sha,arm_revision=arm['revision'])))
        collision=sha(canonical(dict(urdf=urdf_sha,meshes={k:v for k,v in files.items() if k.startswith('meshes/') and ('collision' in k or '-rack-' in k or '-upright-' in k)},coupler=design['coupler'],physics_requirements=design['physics'])))
        controls=[]
        for node in root.findall('joint'):
            name=node.get('name')
            if name not in PHYSICAL_NAMES:continue
            finger=name.endswith('_finger_joint');parameters=design['controller']['finger' if finger else 'arm']
            limit=node.find('limit');bounds=design['coordinates']['wrist3_command_envelope_rad'] if node.get('type')=='continuous' else [float(limit.get('lower')),float(limit.get('upper'))]
            controls.append(dict(name=name,parameters=parameters,effort=float(limit.get('effort')),bounds=bounds,home=None))
        controller=dict(id=design['controller']['id'],mechanism=design['controller']['mechanism'],coordinates=controls,qualified=False)
        camera_sha=sha(canonical(sensor));controller_sha=sha(canonical(controller))
        contract=dict(schema='dorobot.dual-ur3-hand-e-candidate.v1',profile_id=PROFILE_ID,source_identity=identity,urdf_sha256=urdf_sha,
            kinematic_asset_sha256=kin,collision_asset_sha256=collision,camera_calibration_sha256=camera_sha,controller_sha256=controller_sha,
            action_names=list(ACTION_NAMES),action_units=['rad']*12+['m']*2,state_dimension=14,physical_state_dimension=16,physical_state_names=list(PHYSICAL_NAMES),physical_state_units=['rad']*12+['m']*4,
            measured_opening_law='0.050-qLeft-qRight',midpoint_offset_law='(qLeft-qRight)/2 along hand_e_base +X',target_law='qLeft=qRight=(0.050-opening)/2',
            mechanism=design['controller']['mechanism'],controller=controller,coordinates=design['coordinates'],sensor_sampling=sensor,physics_identity=design['physics'],readiness=design['readiness'],qualified=False)
        contract['temporal_contract']='Proposed: measured state and three RGB-D views share native tick t; requested absolute targets apply to the next control interval. Capture chronology is unqualified.'
        record=dict(schema='dorobot.dual-ur3-hand-e-assets.v1',profile_id=PROFILE_ID,qualified=False,readiness=design['readiness'],urdf_sha256=urdf_sha,source_identity=identity,contract=contract,sensor_sampling=sensor,moving_inertial_approximation=moving,files=files)
        write_json(stage/'assembly.json',record);validate_prepared(stage)
        assembly_sha=sha((stage/'assembly.json').read_bytes());destination=output/assembly_sha
        if destination.exists():
            existing,_=validate_prepared(destination)
            if existing!=record:raise ValueError('Existing immutable Hand-E candidate differs')
        else:stage.rename(destination)
        # One pointer switches only after the entire immutable candidate validates.
        pending=output/('.current-'+uuid.uuid4().hex+'.pending')
        try:
            write_json(pending,dict(assembly_sha256=assembly_sha,profile_id=PROFILE_ID,qualified=False));pending.replace(output/'current.json')
        finally:
            if pending.exists():pending.unlink()
    return dict(directory=str(destination),assembly_sha256=assembly_sha,model_sha256=sha(canonical(contract)),qualified=False,readiness=design['readiness'])


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--output',type=Path,default=CACHE)
    args=parser.parse_args();print(json.dumps(prepare(args.output),indent=2))

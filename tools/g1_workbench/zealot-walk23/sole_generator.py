"""Extract all eight Unitree sphere colliders into Zealot's normalized joint frames."""
from pathlib import Path
from xml.etree import ElementTree as ET
import json,hashlib
import mujoco
import numpy as np
def kinematic_model(urdf):
    robot=ET.parse(urdf).getroot()
    for link in robot.findall('link'):
        for g in link.findall('visual')+link.findall('collision'):
            if g.find('geometry/sphere') is None:link.remove(g)
    robot.find('mujoco/compiler').set('fusestatic','true')
    ET.SubElement(robot,'link',name='world')
    j=ET.SubElement(robot,'joint',name='root_floating',type='floating')
    ET.SubElement(j,'parent',link='world');ET.SubElement(j,'child',link='pelvis')
    return urdf,mujoco.MjModel.from_xml_string(ET.tostring(robot,encoding='unicode'))
def verified(urdf,directory):
    urdf,m=kinematic_model(urdf);a=mujoco.MjData(m)
    dst=mujoco.MjModel.from_xml_path(str(directory/'g1-23-zealot.xml'));b=mujoco.MjData(dst)
    mujoco.mj_kinematics(m,a);mujoco.mj_kinematics(dst,b)
    items={}
    for i in range(m.ngeom):
        name=m.body(m.geom_bodyid[i]).name;bid=dst.body(name).id
        assert m.geom_type[i]==mujoco.mjtGeom.mjGEOM_SPHERE
        local=b.xmat[bid].reshape(3,3).T@(a.geom_xpos[i]-b.xpos[bid])
        items.setdefault(name,[]).append([*local.tolist(),float(m.geom_size[i,0])])
    assert list(map(len,items.values()))==[4,4]
    r=np.load(directory/'walk23-reference.npz')
    maxerr=0;positions=[]
    for q,root in zip(r['q'],r['base']):
        for model,data in [(m,a),(dst,b)]:
            data.qpos[:3]=root;data.qpos[7:]=q;mujoco.mj_kinematics(model,data)
        index=0;frame=[]
        for name,rows in items.items():
            bid=dst.body(name).id;foot=[]
            for x,y,z,radius in rows:
                measured=b.xpos[bid]+b.xmat[bid].reshape(3,3)@np.array([x,y,z])
                maxerr=max(maxerr,float(np.linalg.norm(measured-a.geom_xpos[index])))
                foot.append(measured);index+=1
            frame.append(foot)
        positions.append(frame)
    assert maxerr<1e-12
    result={'source_sha256':hashlib.sha256(urdf.read_bytes()).hexdigest(),'profile':'unitree-g1-23-official-sole-spheres.v1',
            'definition':'[link-local x,y,z,radius] in normalized Zealot body frames, m',
            'sphere_transforms':items,'verified_reference_poses':len(positions),'max_world_center_error_m':maxerr}
    return result,np.asarray(positions)

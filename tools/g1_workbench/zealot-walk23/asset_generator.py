"""Compile the actual Unitree 23-hinge URDF to pinned Zealot's local-Z XML dialect.

MuJoCo is used only as the existing upstream asset converter's kinematics and
inertial oracle. It does not simulate any of the recorded dynamics.
"""
import hashlib, importlib.util, json
from pathlib import Path
from xml.etree import ElementTree as ET
import mujoco
import numpy as np



def convert(root, urdf, output):
    upstream=root/".cache/zealot-stack/zealot/scripts/convert_unitree_biped.py"
    spec=importlib.util.spec_from_file_location("zealot_converter",upstream)
    conv=importlib.util.module_from_spec(spec)
    spec.loader.exec_module(conv)
    # Preserve f64 precision through the converter's own FK/inertial checks.
    conv.fmt=lambda value:format(float(value),".17g")
    sha=lambda p:hashlib.sha256(p.read_bytes()).hexdigest()
    robot=ET.parse(urdf).getroot()
    source_joints={j.get("name"):j for j in robot.findall("joint[@type='revolute']")}
    assert len(source_joints)==23
    source_mass=sum(float(m.get("value")) for m in robot.findall("link/inertial/mass"))
    fixed=[j.get("name") for j in robot.findall("joint[@type='fixed']")]
    for link in robot.findall("link"):
        for visual in link.findall("visual"):link.remove(visual)
        for geom in link.findall("collision"):
            if geom.find("geometry/sphere") is None:link.remove(geom)
    assert len(robot.findall(".//collision/geometry/sphere"))==8
    compiler=robot.find("mujoco/compiler")
    compiler.set("fusestatic","true")
    # A floating root lets the compiler merge only URDF fixed children into dynamic
    # parents. Preserve the measured mass and inertia of every welded component.
    ET.SubElement(robot,"link",name="world")
    free=ET.SubElement(robot,"joint",name="root_floating",type="floating")
    ET.SubElement(free,"parent",link="world")
    ET.SubElement(free,"child",link="pelvis")
    model=mujoco.MjModel.from_xml_string(ET.tostring(robot,encoding="unicode"))
    assert (model.nbody,model.njnt,model.nv)==(25,24,29)
    asset=output/"g1-23-zealot.xml"
    class PortableXML(type(asset)):
        def write_text(self, text, *args, **kwargs):
            # The upstream emitter has a stale "legs-only" banner and relies on the
            # platform locale. Serialize the actual 23-joint XML in UTF-8.
            return super().write_text(text[text.index("<mujoco "):],encoding="utf8")
    default={f"{side}_{name}_joint":val for side in ("left","right")
        for name,val in [("hip_pitch",-.1),("knee",.3),("ankle_pitch",-.2)]}
    spawn=conv.convert(model,conv.g1_sole_capsules,PortableXML(asset),"unitree_g1_23dof_bare","ankle_roll_link",default)
    doc=ET.parse(asset)
    for capsule in doc.findall(".//body/geom"):capsule.set("type","capsule")
    doc.write(asset,encoding="utf-8",xml_declaration=True)
    emitted=doc.getroot()
    ordered=[j.get("name") for j in emitted.findall(".//body/joint")]
    assert ordered==list(source_joints)
    mass=sum(float(i.get("mass")) for i in emitted.findall(".//body/inertial"))
    assert abs(mass-source_mass)<1e-6
    for j in emitted.findall(".//body/joint"):
        limit=source_joints[j.get("name")].find("limit")
        assert np.max(abs(np.fromstring(j.get("range"),sep=" ")-[float(limit.get(k)) for k in ("lower","upper")]))<1e-7
        assert j.get("axis")=="0 0 1"
    # Moving-pose verification checks normalization away from the zero configuration.
    converted=mujoco.MjModel.from_xml_path(str(asset))
    src_state=mujoco.MjData(model); dst_state=mujoco.MjData(converted)
    max_origin=max_axis=max_com=0.
    rng=np.random.default_rng(20261129)
    for _ in range(12):
        for name in ordered:
            i=model.joint(name).id;j=converted.joint(name).id
            val=np.clip(rng.normal(0,.24),*model.jnt_range[i])
            src_state.qpos[model.jnt_qposadr[i]]=val;dst_state.qpos[converted.jnt_qposadr[j]]=val
        mujoco.mj_kinematics(model,src_state);mujoco.mj_kinematics(converted,dst_state)
        for name in ordered:
            j1=model.joint(name).id;j2=converted.joint(name).id
            b1=model.jnt_bodyid[j1];b2=converted.jnt_bodyid[j2]
            max_origin=max(max_origin,np.linalg.norm(src_state.xpos[b1]-dst_state.xpos[b2]))
            max_axis=max(max_axis,np.linalg.norm(src_state.xaxis[j1]-dst_state.xaxis[j2]))
            max_com=max(max_com,np.linalg.norm(src_state.xipos[b1]-dst_state.xipos[b2]))
    assert max(max_origin,max_axis,max_com)<2e-6
    
    return dict(joint_order=ordered,source_mass_kg=mass,spawn_z=float(spawn),
                max_origin_m=float(max_origin),max_axis=float(max_axis),max_com_m=float(max_com))

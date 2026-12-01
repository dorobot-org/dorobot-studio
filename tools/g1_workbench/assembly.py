"""Reproducible G1 + official Dex1 + three-camera model, without changing the bare G1."""
from pathlib import Path
import argparse
import copy
import hashlib
import io
import json
import math
import xml.etree.ElementTree as ET

import numpy as np

from assets import ROOT, ASSETS
from robot_identity import verify_assembly_sources
from spatial import rotation_from_wxyz, wxyz_from_rotation


def numbers(values):
    return " ".join(f"{float(x):.10g}" for x in values)


def quat_matrix(xyzw):
    q = np.array([xyzw[3], *xyzw[:3]], dtype=float)
    q /= np.linalg.norm(q)
    return rotation_from_wxyz(q)


def matrix_quat(matrix):
    return wxyz_from_rotation(matrix)


def camera_calibration(cameras):
    """Pinhole intrinsics belong to the sensor contract, not an engine exporter."""
    result=copy.deepcopy(cameras)
    for spec in result.values():
        for key in ('width','height'):
            if type(spec[key])!=int or spec[key]<=0:raise ValueError('Camera resolution must be positive integers')
        if not all(math.isfinite(spec[key]) and 0<spec[key]<180 for key in ('hfov','vfov')):
            raise ValueError('Camera field of view must be within (0, 180) degrees')
        fx=spec['width']/(2*math.tan(math.radians(spec['hfov']/2)))
        fy=spec['height']/(2*math.tan(math.radians(spec['vfov']/2)))
        spec['intrinsics']=[[fx,0,spec['width']/2],[0,fy,spec['height']/2],[0,0,1]]
    return result


def rpy(matrix):
    return [math.atan2(matrix[2, 1], matrix[2, 2]),
            math.atan2(-matrix[2, 0], math.hypot(matrix[0, 0], matrix[1, 0])),
            math.atan2(matrix[1, 0], matrix[0, 0])]


def cameras_from_official_frames(frames):
    """USD row-vector matrices -> URDF parent transforms; Isaac Lab 3.0 uses xyzw."""
    result = {}
    for side, x in [("left", .02541028), ("right", -.02541028)]:
        wrist = np.array(frames[f"{side}_wrist_yaw_link"]["matrix"]).T
        hand = np.array(frames[f"{side}_hand_base_link"]["matrix"]).T
        relative = np.linalg.inv(wrist) @ hand
        optical = np.eye(4)
        optical[:3, 3] = [x, .045, .135]
        optical[:3, :3] = quat_matrix([.93969, 0, 0, -.34202])
        transform = relative @ optical
        result[f"{side}_wrist"] = dict(parent=f"{side}_wrist_yaw_link",
            position=transform[:3, 3].tolist(), rotation=transform[:3, :3].tolist(),
            width=640, height=480, hfov=87., vfov=58., near=.07, far=.5,
            source="Unitree IsaacLab Dex1 asset mount; transformed from official USD hand frame; D405 pinhole approximation")
    result["head"] = dict(parent="d435_link", position=[0, 0, 0],
        rotation=quat_matrix([-.5, .5, -.5, .5]).tolist(), width=640, height=480,
        hfov=87., vfov=58., near=.1, far=10.,
        source="Existing G1 d435_link and Unitree head optical-frame convention; pinhole approximation")
    return result


def cameras_from_d405_bracket(frames):
    """Mount at Dex1 flange seam. CAD's ring Z -> wrist X, CAD Y -> wrist Z.

    The STEP seating plane is tilted 30 degrees. Its center and normal determine
    the housing rear face; optical origin is 23 mm in front. This is a mechanical
    approximation, deliberately distinct from the Isaac Lab 50-degree view.
    """
    cameras=cameras_from_official_frames(frames)
    bracket_rotation=np.array([[0,0,1],[1,0,0],[0,1,0]],dtype=float)
    bracket_position=np.array([.0415,0,0])
    normal=np.array([0,-.5,math.sqrt(3)/2])
    optical_x=np.array([-1.,0,0]); optical_y=np.cross(normal,optical_x)
    optical_rotation=bracket_rotation@np.column_stack([optical_x,optical_y,normal])
    seat=np.array([0,.069478,.009710])
    for name in ('left_wrist','right_wrist'):
        cameras[name].update(position=(bracket_position+bracket_rotation@(seat+.023*normal)).tolist(),
            rotation=optical_rotation.tolist(),bracket_position=bracket_position.tolist(),bracket_rotation=bracket_rotation.tolist(),
            source='Unitree Dex1 D405 STEP seating plane, 30-degree mount; ring centered on URDF Dex1 flange seam, optical origin approximated at front housing center')
    return cameras


def add_sensor_link(robot, name, spec):
    joint = ET.SubElement(robot, "joint", name=f"{name}_camera_mount", type="fixed")
    ET.SubElement(joint, "parent", link=spec["parent"])
    ET.SubElement(joint, "child", link=f"{name}_camera_optical")
    ET.SubElement(joint, "origin", xyz=numbers(spec["position"]), rpy=numbers(rpy(np.array(spec["rotation"]))))
    link = ET.SubElement(robot, "link", name=f"{name}_camera_optical")
    # Head sensor is already inside the supplied body mesh. Wrist housings are explicit proxies.
    if name != "head":
        inertial = ET.SubElement(link, "inertial")
        ET.SubElement(inertial, "origin", xyz="0 0 -0.0115")
        ET.SubElement(inertial, "mass", value="0.06")
        ET.SubElement(inertial, "inertia", ixx="0.000011465", iyy="0.000011465", izz="0.00001764", ixy="0", ixz="0", iyz="0")
        for kind in ["visual", "collision"]:
            geom = ET.SubElement(link, kind)
            ET.SubElement(geom, "origin", xyz="0 0 -0.0115")
            ET.SubElement(ET.SubElement(geom, "geometry"), "box", size="0.042 0.042 0.023")
            if kind == "visual":
                ET.SubElement(ET.SubElement(geom, "material", name="camera_housing"), "color", rgba="0.12 0.14 0.18 1")
        # A separate fixed bracket spans the flange to the documented mount, not a floating camera.
        bracket = ET.SubElement(robot, "link", name=f"{name}_camera_bracket")
        joint = ET.SubElement(robot, "joint", name=f"{name}_bracket_mount", type="fixed")
        ET.SubElement(joint, "parent", link=spec["parent"])
        ET.SubElement(joint, "child", link=bracket.get("name"))
        ET.SubElement(joint, "origin", xyz=numbers(spec['bracket_position']), rpy=numbers(rpy(np.array(spec['bracket_rotation']))))
        inertial = ET.SubElement(bracket, "inertial")
        ET.SubElement(inertial, "mass", value="0.02")
        ET.SubElement(inertial, "inertia", ixx="0.00003", iyy="0.00003", izz="0.000002", ixy="0", ixz="0", iyz="0")
        for index in range(2):
            visual = ET.SubElement(bracket, "visual")
            ET.SubElement(ET.SubElement(visual, "geometry"), "mesh", filename=f'meshes/dex1_d405_mount_{index}.stl',scale='.001 .001 .001')
            ET.SubElement(ET.SubElement(visual, "material", name="bracket"), "color", rgba="0.22 0.25 0.3 1")


def build_urdf(cameras, output=None):
    verify_assembly_sources(ROOT)
    robot = ET.parse(ROOT / "data/g1/g1.urdf").getroot()
    robot.set("name", "g1_workbench_dex1_rgbd")
    for child in list(robot):
        name = child.get("name", "")
        if "rubber_hand" in name or (child.tag == "joint" and child.find("child").get("link", "").endswith("rubber_hand")):
            robot.remove(child)
    source = ET.parse(ASSETS / "sources/g1-dex1.urdf").getroot()
    for child in source:
        if "dex1" in child.get("name", "") or child.get("name") in ["left_base_joint", "right_base_joint"]:
            robot.append(copy.deepcopy(child))
    for mesh in robot.iter("mesh"):
        mesh.set("filename", "meshes/" + Path(mesh.get("filename")).name)
    for name, spec in cameras.items():
        add_sensor_link(robot, name, spec)
    extension = robot.find("mujoco")
    if extension is None: extension = ET.SubElement(robot, "mujoco")
    compiler = extension.find("compiler")
    if compiler is None: compiler = ET.SubElement(extension, "compiler")
    compiler.attrib.update(discardvisual="false", fusestatic="false", balanceinertia="true")
    tree = ET.ElementTree(robot); ET.indent(tree)
    path = Path(output) if output is not None else ASSETS / "g1_workbench.urdf"
    stream=io.BytesIO();tree.write(stream,encoding='utf-8',xml_declaration=True);encoded=stream.getvalue()
    if path.exists():
        # Git may check text assets out as CRLF on Windows. Compare only that
        # transport distinction; retain the exact existing bytes and mtime.
        if path.read_bytes().replace(b'\r\n',b'\n')!=encoded.replace(b'\r\n',b'\n'):
            raise ValueError(f'Canonical URDF differs from the assembly recipe; original preserved: {path}. Existing SHA256={hashlib.sha256(path.read_bytes()).hexdigest()}, generated SHA256={hashlib.sha256(encoded).hexdigest()}')
    else:
        path.parent.mkdir(parents=True,exist_ok=True);path.write_bytes(encoded)
    return path


def build_mjcf(urdf, cameras, floating, *, output_directory):
    """Explicit legacy-only export; never called by canonical asset preparation."""
    output_directory=Path(output_directory).resolve()
    if output_directory==ASSETS.resolve():raise ValueError('Legacy export cannot overwrite canonical assets')
    output_directory.mkdir(parents=True,exist_ok=True)
    path=output_directory/('flat_floating.xml' if floating else 'flat_fixed.xml')
    if path.exists():raise ValueError('Legacy MJCF export already exists; choose a new output directory')
    import mujoco
    model = mujoco.MjModel.from_xml_path(str(urdf))
    intermediate = output_directory / 'imported.xml'
    intermediate.parent.mkdir(parents=True, exist_ok=True)
    mujoco.mj_saveLastXML(str(intermediate), model)
    tree = ET.parse(intermediate); root = tree.getroot()
    root.set("model", "G1 workbench flat")
    compiler = root.find("compiler"); compiler.set("meshdir", str((ASSETS/'meshes').resolve()))
    compiler.set("fusestatic", "false")
    for mesh in root.findall("./asset/mesh"):
        mesh.set("file", Path(mesh.get("file")).name)
    option = root.find("option")
    if option is None: option = ET.SubElement(root, "option")
    option.attrib.update(timestep="0.0025", integrator="implicitfast", iterations="80", cone="elliptic")
    visual = ET.SubElement(root, "visual")
    ET.SubElement(visual, "global", offwidth="1280", offheight="960")
    ET.SubElement(visual, "map", znear="0.005", zfar="50")
    world = root.find("worldbody")
    pelvis = world.find("body[@name='pelvis']")
    if pelvis is None:
        raise ValueError("URDF importer did not preserve pelvis; refuse a model with lost base dynamics")
    pelvis.set("pos", "0 0 0.79")
    if floating: ET.SubElement(pelvis, "freejoint", name="floating_base")
    ET.SubElement(world, "geom", name="ground", type="plane", size="5 5 .1", rgba=".83 .85 .87 1", friction=".9 .005 .001")
    ET.SubElement(world, "light", name="key", pos="1 -2 3", dir="-0.3 0.4 -1", diffuse=".8 .8 .8")
    ET.SubElement(world, "light", name="fill", pos="-1 2 2", dir=".3 -.4 -1", diffuse=".45 .45 .45", castshadow="false")
    bodies = {b.get("name"): b for b in root.iter("body")}
    for name, spec in camera_calibration(cameras).items():
        fx,fy=spec['intrinsics'][0][0],spec['intrinsics'][1][1]
        # MuJoCo cameras look down -Z with +Y up; optical body is ROS +Z/-Y.
        ET.SubElement(bodies[f"{name}_camera_optical"], "camera", name=name,
            quat="0 1 0 0", resolution=f"{spec['width']} {spec['height']}",
            focalpixel=numbers([fx, fy]), sensorsize="0.004 0.003")
    for side in ["left", "right"]:
        ET.SubElement(bodies[f"{side}_dex1_base_link"], "site", name=f"{side}_tcp",
                      pos="0.12 0 0", size="0.006", rgba="0 0.6 0.8 1")
    for geom in root.iter("geom"):
        if geom.get("contype", "1") != "0":
            geom.set("friction", "1 .005 .001")
    actuator = ET.SubElement(root, "actuator")
    for joint in root.iter("joint"):
        name = joint.get("name")
        if not name: continue
        finger = "finger" in name
        kp = 200 if finger else 80 if any(s in name for s in ["shoulder", "elbow"]) else 25 if "wrist" in name else 250
        effort = 20 if finger else 25 if any(s in name for s in ["wrist", "shoulder", "elbow"]) else 100
        joint.set("damping", "1" if finger else "0.5")
        joint.set("armature", "0.005")
        ET.SubElement(actuator, "position", name=name, joint=name, kp=str(kp), kv="4",
            ctrlrange=joint.get("range", "-3.14 3.14"), forcerange=f"{-effort} {effort}")
    equality = ET.SubElement(root, "equality")
    for side in ["left", "right"]:
        ET.SubElement(equality, "joint", joint1=f"{side}_dex1_finger_joint_1", joint2=f"{side}_dex1_finger_joint_2", polycoef="0 1 0 0 0")
    ET.indent(tree); tree.write(path, encoding="utf-8", xml_declaration=True)
    model = mujoco.MjModel.from_xml_path(str(path))
    return {"file": str(path), "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "joints": model.njnt, "actuators": model.nu, "cameras": model.ncam, "geoms": model.ngeom}


def main(argv=None):
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--legacy-mjcf-output',type=Path,help='Optional historical MuJoCo export to a new directory; never part of Nexus preparation')
    args=parser.parse_args(argv)
    frames_path = ASSETS / "sources/official-frames.json"
    cameras = camera_calibration(cameras_from_d405_bracket(json.loads(frames_path.read_text(encoding='utf-8'))))
    urdf = build_urdf(cameras)
    if args.legacy_mjcf_output is not None:
        args.legacy_mjcf_output.mkdir(parents=True,exist_ok=False)
        print(json.dumps([build_mjcf(urdf,cameras,floating,output_directory=args.legacy_mjcf_output) for floating in (False,True)],indent=2))
        return
    from nexus_model import model_contract
    from physics_contract import physics_contract
    models=[]
    for mode in ('fixed','floating'):
        contract,digest=model_contract(mode)
        models.append(dict(base_mode=mode,file=urdf.relative_to(ROOT).as_posix(),sha256=digest,
                           urdf_sha256=contract['assets']['urdf'],physics_contract=physics_contract(mode),
                           actuators=len(contract['controller']),cameras=len(cameras),self_contacts=contract['self_contacts']))
    manifest_path=ASSETS/'assembly.json'
    previous=json.loads(manifest_path.read_text(encoding='utf-8')) if manifest_path.exists() else {}
    legacy_models=previous.get('legacy_models',[m for m in previous.get('models',[]) if m.get('file','').endswith('.xml')])
    manifest = {"schema": "dorobot.g1-assembly.v1", "body_sha256": hashlib.sha256((ROOT/'data/g1/g1.urdf').read_bytes()).hexdigest(),
                "cameras": cameras, "models": models, "legacy_models":legacy_models,
                "assumptions": ["D405 housing is a 42x42x23 mm proxy with assumed 60 g mass. Bracket geometry comes from the official STEP; its 20 g mass/inertia remains an estimate.",
                                "Official URDF gripper inertias retained; its modeled mass differs from current 550 g product specification.",
                                "Camera mounts use the official physical STEP seating plane and URDF flange seam. Optical center and ring registration are mechanical approximations, not measured hand-eye calibration. Isaac Lab mount differs and is not mixed in.",
                                "RGB-D is simulated pinhole geometry, not a measured hardware distortion/noise calibration."]}
    encoded=(json.dumps(manifest,indent=2)+'\n').encode('utf-8')
    if not manifest_path.exists() or manifest_path.read_bytes()!=encoded:manifest_path.write_bytes(encoded)
    print(json.dumps(models, indent=2))


if __name__ == "__main__":
    main()

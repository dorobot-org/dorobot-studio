#!/usr/bin/env python3
"""Split the SO-101 jaw collision meshes so that their convex hulls keep the grasp gap.

Run with: uv run --no-project --with numpy --with scipy tools/split_so101_jaw_colliders.py

The Nexus SO-101 session loads every URDF collision mesh as one convex hull. The fixed jaw
is part of the wrist_roll_follower mesh, whose hull spans from the jaw to the wrist body
and fills the space between the jaws in a wedge: the inner face slopes about 0.4 m/m from
the fingertip instead of the real flat face at the gripper frame's x = 0, and a closing
gripper squeezes a cube out past the fingertips. This writes, under data/so101/collision/,
the fixed jaw and the wrist body as two meshes and the moving jaw as three slabs along its
length, each the convex hull of the original vertices in it, and points the two links'
collision elements at them. Visual meshes are unchanged. Running it again rewrites the
same files.
"""

import re
import struct
import xml.etree.ElementTree as ET
from pathlib import Path

import numpy as np
from scipy.spatial import ConvexHull

FOLDER = Path(__file__).resolve().parents[1] / "data/so101"
URDF = FOLDER / "so101_new_calib.urdf"
FOLLOWER = "assets/wrist_roll_follower_so101_v1.stl"
MOVING = "assets/moving_jaw_so101_v1.stl"
# In the gripper frame (gripper_frame_link): the fixed jaw lies at x >= 0, the wrist body
# below z = -0.0605.
FINGER_X_MIN = -0.0005
FINGER_Z_MIN = -0.0605
MOVING_SLABS = 3
SLAB_OVERLAP_M = 0.001  # slabs overlap so no seam opens between them
FIXED = ["collision/fixed_jaw.stl", "collision/wrist_body.stl"]
SLABS = [f"collision/moving_jaw_{i}.stl" for i in range(MOVING_SLABS)]


def read_stl(path):
    raw = path.read_bytes()
    count = struct.unpack_from("<I", raw, 80)[0]
    assert len(raw) == 84 + count * 50, path
    record = np.dtype([("normal", "<3f4"), ("vertices", "<9f4"), ("attribute", "<u2")])
    return np.frombuffer(raw, dtype=record, offset=84, count=count)["vertices"].reshape(-1, 3)


def write_hull(points, path):
    hull = ConvexHull(points)
    centre = points[hull.vertices].mean(axis=0)
    out = bytearray(80) + struct.pack("<I", len(hull.simplices))
    for simplex in hull.simplices:
        v = points[simplex]
        normal = np.cross(v[1] - v[0], v[2] - v[0])
        if np.dot(normal, v[0] - centre) < 0:  # wind outward
            v, normal = v[[0, 2, 1]], -normal
        normal = normal / (np.linalg.norm(normal) or 1.0)
        out += struct.pack("<12fH", *normal, *v.ravel(), 0)
    path.write_bytes(bytes(out))


def pose(origin):
    """4x4 transform of a URDF <origin> (xyz, then roll-pitch-yaw)."""
    xyz = [float(v) for v in origin.get("xyz", "0 0 0").split()]
    r, p, y = (float(v) for v in origin.get("rpy", "0 0 0").split())
    cr, sr, cp, sp, cy, sy = np.cos(r), np.sin(r), np.cos(p), np.sin(p), np.cos(y), np.sin(y)
    m = np.eye(4)
    m[:3, :3] = [
        [cy * cp, cy * sp * sr - sy * cr, cy * sp * cr + sy * sr],
        [sy * cp, sy * sp * sr + cy * cr, sy * sp * cr - cy * sr],
        [-sp, cp * sr, cp * cr],
    ]
    m[:3, 3] = xyz
    return m


def apply(m, points):
    return points @ m[:3, :3].T + m[:3, 3]


def mesh_origin(robot, mesh):
    """The <origin> of the visual using ``mesh``; the source URDF gives each collision the
    same origin as its visual, and the visuals stay as they are."""
    for visual in robot.iter("visual"):
        geometry = visual.find("geometry/mesh")
        if geometry is not None and geometry.get("filename") == mesh:
            return pose(visual.find("origin"))
    raise SystemExit(f"{URDF.name}: no visual uses {mesh}")


def collision_xml(files, indent):
    return "".join(
        f'\n{indent}<collision>\n{indent}  <origin xyz="0 0 0" rpy="0 0 0"/>\n{indent}  <geometry>'
        f'\n{indent}    <mesh filename="{name}"/>\n{indent}  </geometry>\n{indent}</collision>'
        for name in files
    )


def replace_collisions(text, old, new):
    """Replace the collision element(s) using ``old`` meshes by one per mesh in ``new``."""
    meshes = "|".join(re.escape(name) for name in old)
    pattern = re.compile(
        rf"\n( *)<collision>\s*<origin[^>]*/>\s*<geometry>\s*"
        rf'<mesh filename="(?:{meshes})"/>\s*</geometry>\s*</collision>'
    )
    found = list(pattern.finditer(text))
    if len(found) != len(old):
        raise SystemExit(f"{URDF.name}: expected {len(old)} collision(s) using {old}")
    indent = found[0].group(1)
    start, end = found[0].start(), found[-1].end()
    if text[start:end].count("<collision>") != len(old):
        raise SystemExit(f"{URDF.name}: the collisions using {old} are not together")
    return text[:start] + collision_xml(new, indent) + text[end:]


def main():
    text = URDF.read_text()
    split = all(name in text for name in FIXED + SLABS)
    robot = ET.fromstring(text)
    origins = {mesh: mesh_origin(robot, mesh) for mesh in (FOLLOWER, MOVING)}
    joints = {joint.get("name"): joint for joint in robot.iter("joint")}
    gripper_frame = pose(joints["gripper_frame_joint"].find("origin"))
    (FOLDER / "collision").mkdir(exist_ok=True)

    # The fixed jaw and the wrist body, in the gripper_link frame.
    points = apply(origins[FOLLOWER], read_stl(FOLDER / FOLLOWER).astype(float))
    in_tcp = apply(np.linalg.inv(gripper_frame), points)
    finger = (in_tcp[:, 0] >= FINGER_X_MIN) & (in_tcp[:, 2] >= FINGER_Z_MIN)
    write_hull(points[finger], FOLDER / FIXED[0])
    write_hull(points[~finger], FOLDER / FIXED[1])

    # The moving jaw, in its link frame, cut across its longest axis.
    points = apply(origins[MOVING], read_stl(FOLDER / MOVING).astype(float))
    centred = points - points.mean(axis=0)
    along = centred @ np.linalg.svd(centred, full_matrices=False)[2][0]
    edges = np.linspace(along.min(), along.max(), MOVING_SLABS + 1)
    for name, low, high in zip(SLABS, edges[:-1], edges[1:]):
        inside = (along >= low - SLAB_OVERLAP_M) & (along <= high + SLAB_OVERLAP_M)
        write_hull(points[inside], FOLDER / name)

    if not split:
        text = replace_collisions(text, [FOLLOWER], FIXED)
        text = replace_collisions(text, [MOVING], SLABS)
        URDF.write_text(text)
    print(f"wrote {len(FIXED + SLABS)} collision meshes under {FOLDER / 'collision'}")


if __name__ == "__main__":
    main()

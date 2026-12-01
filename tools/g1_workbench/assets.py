"""Fetch only pinned Unitree assets required by the independent G1 assembly.

Run via the project's mise Python. Runtime operation never downloads assets.
"""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import hashlib
import json
import urllib.request
import xml.etree.ElementTree as ET
from robot_identity import PIN, DEX1_SHA256, checked_source

ROOT = Path(__file__).resolve().parents[2]
ASSETS = ROOT / "data/g1_workbench"
BASE = f"https://raw.githubusercontent.com/unitreerobotics/unitree_ros/{PIN}/"


def fetch(relative, target, expected_sha256=None):
    target.parent.mkdir(parents=True, exist_ok=True)
    url = BASE + relative
    if not target.is_file():
        with urllib.request.urlopen(url, timeout=90) as response:
            data = response.read()
        if expected_sha256 is not None:
            checked_source(data, expected_sha256, relative)
        pending = target.with_suffix(target.suffix + ".pending")
        pending.write_bytes(data)
        pending.replace(target)
    data = target.read_bytes()
    if expected_sha256 is not None:
        checked_source(data, expected_sha256, relative)
    if not data:
        raise ValueError(f"Empty asset: {target}")
    return {"file": target.relative_to(ROOT).as_posix(), "url": url,
            "sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data)}


def prepare():
    manifest = [fetch("robots/g1_description/g1_29dof_mode_15_with_dex1_1.urdf",
                      ASSETS / "sources/g1-dex1.urdf", DEX1_SHA256)]
    # Original body remains unchanged. Merge only the official gripper attachments later.
    meshes = set()
    for path in (ROOT / "data/g1/g1.urdf", ASSETS / "sources/g1-dex1.urdf"):
        for mesh in ET.parse(path).iter("mesh"):
            meshes.add(Path(mesh.get("filename")).name)
    def one(name):
        return fetch("robots/g1_description/meshes/" + name, ASSETS / "meshes" / name)
    with ThreadPoolExecutor(max_workers=6) as pool:
        manifest.extend(pool.map(one, sorted(meshes)))
    manifest.append(fetch("LICENSE", ASSETS / "sources/UNITREE-LICENSE"))
    (ASSETS / "assets.json").write_text(json.dumps({"revision": PIN, "files": manifest}, indent=2) + "\n")
    print(f"Verified {len(manifest)} local assets; manifest: {ASSETS / 'assets.json'}")


if __name__ == "__main__":
    prepare()

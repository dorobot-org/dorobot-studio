"""Tessellate the Unitree Dex1/D405 STEP; optional CAD dependency, never a runtime import."""
from pathlib import Path
import hashlib
import json
import urllib.request
from assets import ASSETS

URL='https://drive.google.com/uc?export=download&id=1YmQHXSf-elHDRNwJMGQlAI7aqd9TGmN5'


def main():
    from OCP.STEPControl import STEPControl_Reader
    from OCP.IFSelect import IFSelect_RetDone
    from OCP.StlAPI import StlAPI_Writer
    from OCP.BRepMesh import BRepMesh_IncrementalMesh
    from OCP.TopExp import TopExp_Explorer
    from OCP.TopAbs import TopAbs_SOLID
    source=ASSETS/'sources/dex1_d405_mount.step'
    if not source.exists(): source.write_bytes(urllib.request.urlopen(URL,timeout=60).read())
    reader=STEPControl_Reader()
    if reader.ReadFile(str(source))!=IFSelect_RetDone: raise ValueError('Invalid official STEP')
    reader.TransferRoots(); it=TopExp_Explorer(reader.OneShape(),TopAbs_SOLID); files=[]
    while it.More():
        shape=it.Current(); BRepMesh_IncrementalMesh(shape,.1)
        path=ASSETS/f'meshes/dex1_d405_mount_{len(files)}.stl'
        writer=StlAPI_Writer(); writer.ASCIIMode=False; writer.Write(shape,str(path))
        files.append(dict(file=path.name,sha256=hashlib.sha256(path.read_bytes()).hexdigest()))
        it.Next()
    if len(files)!=2: raise ValueError('Expected the bracket and retaining ring')
    (ASSETS/'sources/bracket.json').write_text(json.dumps(dict(source=URL,sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        units='mm',tessellation_deflection_mm=.1,ocp='7.8.1.1.post1',meshes=files),indent=2))
    print(files)


if __name__=='__main__':main()

"""Pinned presentation-only material library; no network or image work per frame."""
from functools import lru_cache
import hashlib
import json
from pathlib import Path
from presentation_geometry import VisualMesh,beveled_box,planar_mesh

DIRECTORY=Path(__file__).resolve().parents[2]/'data/g1_workbench/materials'
PROFILE='nexus-workshop-pbr-v4'


def visible(item):
    """Open inspection view with uninterrupted flooring and no overhead fixtures."""
    return item['semantic'] not in ('roof','ceiling','light-fixture','navigation-marking')


@lru_cache(maxsize=1)
def library():
    document=json.loads((DIRECTORY/'materials.json').read_text(encoding='utf-8'))
    if document['schema']!='dorobot.material-library.v1':raise ValueError('Unsupported presentation material library')
    result={}
    for key,item in document['materials'].items():
        path=(DIRECTORY/item['base_color']).resolve()
        if not path.is_relative_to(DIRECTORY.resolve()):raise ValueError('Material asset path escapes its library')
        data=path.read_bytes()
        if hashlib.sha256(data).hexdigest()!=item['sha256']:raise ValueError(f'Material asset checksum mismatch: {key}')
        result[key]=dict(item,data=data,cache_key='nexus-material-'+item['sha256'])
        for field in ('normal','roughness'):
            if field not in item:continue
            asset=(DIRECTORY/item[field]).resolve()
            if not asset.is_relative_to(DIRECTORY.resolve()):raise ValueError('Material map escapes its library')
            if hashlib.sha256(asset.read_bytes()).hexdigest()!=item['map_metadata'][field]['sha256']:
                raise ValueError(f'Material map checksum mismatch: {key}/{field}')
    return result


def environment_light():
    value=json.loads((DIRECTORY/'materials.json').read_text(encoding='utf-8'))['environment']
    path=(DIRECTORY/value['file']).resolve()
    if not path.is_relative_to(DIRECTORY.resolve()) or hashlib.sha256(path.read_bytes()).hexdigest()!=value['sha256']:
        raise ValueError('Presentation environment checksum mismatch')
    return path


def surface_parameters(key):
    result=dict(zip(('metallic','roughness','reflectance'),{
        'wood':(0.,.72,.35),'metal':(.92,.38,.5),
        'concrete':(0.,.6,.35),'fabric':(0.,.9,.25),'wall':(0.,.88,.3),
        None:(0.,.6,.35)}[key]))
    result['normal_strength']={'wall':.05,'concrete':.06,'wood':.45,'metal':.4,'fabric':.7,None:1.}[key]
    result['roughness_scale']=1.
    return result


def material_channels(key):
    # Fresh paint and epoxy coats do not inherit the scan's substrate stains.
    # Original images remain unchanged; only gentle normal detail is applied.
    return ('normal',) if key in ('wall','concrete') else ('base_color','normal','roughness')


def material_for(item,index):
    semantic=item['semantic']
    if semantic=='floor':return 'concrete'
    if semantic=='wall':return 'wall'
    if semantic in ('worktable','support-bench'):return 'wood' if index==0 else None
    if semantic in ('static-cloth-reference','partition'):return 'fabric'
    if semantic=='scale-reference':return 'metal' if index==1 else None
    if semantic=='screwdriver':return 'metal' if index in (1,2) else None
    if semantic in ('thread-reference','screw-fixture','weighing-container'):return 'metal'
    return None


def mesh_for(spec,material=None,*,semantic=''):
    repeat=material['repeat_m'] if material else (1.,1.)
    if spec['kind']=='box':
        # Micro-bevels catch light; no increased collision/contact silhouette.
        bevel=0 if semantic in ('floor','wall','navigation-marking','target-marking') else .004
        return beveled_box(spec['size'],bevel,repeat)
    if spec['kind']=='mesh' and material:
        return planar_mesh(spec['vertices'],spec['triangles'],repeat)
    if spec['kind']=='mesh':
        return VisualMesh(spec['vertices'],spec['triangles'],[])
    return None


def profile_info():
    assets=library()
    identity={key:value['sha256'] for key,value in assets.items()}
    maps={key:{kind:value['map_metadata'][kind]['sha256'] for kind in ('normal','roughness') if kind in value} for key,value in assets.items()}
    environment=json.loads((DIRECTORY/'materials.json').read_text(encoding='utf-8'))['environment']
    return dict(id=PROFILE,material_sha256=hashlib.sha256(json.dumps([identity,maps],sort_keys=True).encode()).hexdigest(),
        assets=identity,maps=maps,surfaces={key:dict(surface_parameters(key),channels=material_channels(key)) for key in assets},
        shading='kiss3d 0.47 GGX PBR raster shading',pbr_material_controls=True,
        environment=dict(sha256=environment['sha256'],render_up='Y',world_up='Z',world_to_render='Rx(-pi/2)'),
        hidden_semantics=['roof','ceiling','light-fixture','navigation-marking'],
        surface_parameters={key:surface_parameters(key) for key in assets},
        sensor_appearance='unchanged: nexus-balanced-v1',geometry='metric UVs and inward micro-bevels')

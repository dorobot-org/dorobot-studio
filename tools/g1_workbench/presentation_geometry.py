"""Small, renderer-neutral visual meshes. Collision geometry is never modified."""
from dataclasses import dataclass
import itertools
import math
import numpy as np


@dataclass(frozen=True)
class VisualMesh:
    vertices:list
    triangles:list
    uvs:list


def _clip(points,axis,boundary,keep_above):
    result=[]
    for first,second in zip(points,points[1:]+points[:1]):
        a=(first[axis]>=boundary-1e-10) if keep_above else (first[axis]<=boundary+1e-10)
        c=(second[axis]>=boundary-1e-10) if keep_above else (second[axis]<=boundary+1e-10)
        if a:result.append(first)
        if a!=c:result.append(first+(second-first)*(boundary-first[axis])/(second[axis]-first[axis]))
    return result


def beveled_box(size,bevel=.003,repeat_m=(1.,1.)):
    """Chamfered solid with separate face UVs and outward-wound triangles.

    The 26 planar faces stay inside the original bounds. Surface detail therefore
    does not change the measured state, mass, collision/contact or grasp target.
    """
    half=np.asarray(size,dtype=float)/2
    if half.shape!=(3,) or not np.isfinite(half).all() or (half<=0).any():raise ValueError('Invalid visual box dimensions')
    if not math.isfinite(bevel) or bevel<0:raise ValueError('Invalid visual bevel')
    tile=np.asarray(repeat_m,dtype=float)
    if tile.shape!=(2,) or not np.isfinite(tile).all() or (tile<=0).any():raise ValueError('Invalid material repeat size')
    b=min(bevel,float(half.min())*.35);inner=half-b
    vertices=[];triangles=[];uvs=[]
    def face(points,normal):
        points=np.asarray(points,dtype=float)
        if np.dot(np.cross(points[1]-points[0],points[2]-points[0]),normal)<0:points=points[::-1]
        axes=[axis for axis in range(3) if axis!=int(np.argmax(np.abs(normal)))]
        uv=(points[:,axes]+half[axes])/tile
        # Nexus's exposed texture path uses a clamp sampler. Split at metric
        # tile boundaries instead of stretching/clamping UVs beyond [0,1].
        low=np.floor(uv.min(axis=0)+1e-9).astype(int)
        high=np.ceil(uv.max(axis=0)-1e-9).astype(int)
        for first in range(low[0],max(low[0]+1,high[0])):
            for second in range(low[1],max(low[1]+1,high[1])):
                polygon=list(points);tile_index=np.array([first,second])
                for i,axis in enumerate(axes):
                    polygon=_clip(polygon,axis,tile_index[i]*tile[i]-half[axis],True)
                    polygon=_clip(polygon,axis,(tile_index[i]+1)*tile[i]-half[axis],False)
                    if len(polygon)<3:break
                if len(polygon)<3:continue
                polygon=np.asarray(polygon);start=len(vertices);vertices.extend(polygon.tolist())
                uvs.extend(np.clip((polygon[:,axes]+half[axes])/tile-tile_index,0,1).tolist())
                for i in range(1,len(polygon)-1):
                    if np.linalg.norm(np.cross(polygon[i]-polygon[0],polygon[i+1]-polygon[0]))>1e-12:
                        triangles.append([start,start+i,start+i+1])
    # Main planes; the top/floor is XY and vertical faces have metric UVs.
    for axis in range(3):
        others=[i for i in range(3) if i!=axis]
        for sign in [-1,1]:
            points=[]
            for a,c in [(-1,-1),(1,-1),(1,1),(-1,1)]:
                p=np.zeros(3);p[axis]=sign*half[axis];p[others]=[a*inner[others[0]],c*inner[others[1]]];points.append(p)
            normal=np.zeros(3);normal[axis]=sign;face(points,normal)
    if b:
        for a,c in itertools.combinations(range(3),2):
            other=3-a-c
            for sa,sc in itertools.product([-1,1],repeat=2):
                points=[]
                for t,outer in [(-1,a),(1,a),(1,c),(-1,c)]:
                    p=np.zeros(3);p[other]=t*inner[other];p[a]=sa*inner[a];p[c]=sc*inner[c];p[outer]+=(sa if outer==a else sc)*b;points.append(p)
                normal=np.zeros(3);normal[a]=sa;normal[c]=sc;face(points,normal)
        for signs in itertools.product([-1,1],repeat=3):
            points=[]
            for axis in range(3):
                p=inner*np.asarray(signs);p[axis]+=signs[axis]*b;points.append(p)
            face(points,np.asarray(signs))
    return VisualMesh(vertices,triangles,uvs)


def planar_mesh(vertices,triangles,repeat_m):
    points=np.asarray(vertices,dtype=float)
    axes=np.argsort(np.ptp(points,axis=0))[-2:]
    uv=(points[:,axes]-points[:,axes].min(axis=0))/np.asarray(repeat_m)
    combined=np.concatenate((points,uv),axis=1);out=[];indices=[];coordinates=[]
    for triangle in triangles:
        face=combined[triangle];low=np.floor(face[:,3:].min(axis=0)+1e-9).astype(int)
        high=np.ceil(face[:,3:].max(axis=0)-1e-9).astype(int)
        for a in range(low[0],max(low[0]+1,high[0])):
            for b in range(low[1],max(low[1]+1,high[1])):
                polygon=list(face)
                for axis,tile in [(3,a),(4,b)]:
                    polygon=_clip(polygon,axis,tile,True);polygon=_clip(polygon,axis,tile+1,False)
                if len(polygon)<3:continue
                polygon=np.asarray(polygon);start=len(out);out.extend(polygon[:,:3].tolist())
                coordinates.extend(np.clip(polygon[:,3:]-[a,b],0,1).tolist())
                for i in range(1,len(polygon)-1):
                    if np.linalg.norm(np.cross(polygon[i,:3]-polygon[0,:3],polygon[i+1,:3]-polygon[0,:3]))>1e-12:
                        indices.append([start,start+i,start+i+1])
    return VisualMesh(out,indices,coordinates)

"""CPU triangle/box inspection at supplied poses; no renderer or physics startup.

This checks mesh surfaces against a box's open interior, not convex-hull MTD.
It deliberately reports unsupported curved collision shapes separately. A clear
Home pose says nothing about later motion, reachability, or solver behaviour.
"""
import numpy as np


def mesh_box_intersections(vertices, triangles, world_from_mesh, size, world_from_box, tolerance=1e-7):
    """Count triangles intersecting a box interior using all 13 SAT axes.

    Coplanar design contact is excluded by shrinking the box by tolerance.
    AABB rejection is only a broad phase; intersecting AABBs never prove a hit.
    Mesh containment in a box also counts; box containment inside a closed mesh
    with no intersecting surface requires a separate solid-containment query.
    """
    points=np.asarray(vertices,dtype=float)
    matrix=np.linalg.inv(np.asarray(world_from_box))@np.asarray(world_from_mesh)
    points=points@matrix[:3,:3].T+matrix[:3,3]
    half=np.asarray(size,dtype=float)/2-tolerance
    if np.any(half<=0):raise ValueError('Box tolerance exceeds its half extent')
    ts=points[np.asarray(triangles,dtype=int)]
    mask=np.all(ts.max(axis=1)>=-half,axis=1)&np.all(ts.min(axis=1)<=half,axis=1)
    ts=ts[mask]
    if not len(ts):return 0
    edges=np.roll(ts,-1,axis=1)-ts
    normals=np.cross(edges[:,0],edges[:,1])
    axes=np.concatenate((np.broadcast_to(np.eye(3),(len(ts),3,3)),normals[:,None,:],
                         np.cross(edges[:,:,None,:],np.eye(3)[None,None,:,:]).reshape(len(ts),9,3)),axis=1)
    projection=np.einsum('nvi,nai->nav',ts,axes)
    radius=np.abs(axes)@half
    separated=(projection.min(axis=2)>radius)|(projection.max(axis=2)<-radius)
    return int((~separated.any(axis=1)).sum())


def inspect_robot_boxes(document, transforms, mesh_loader, environment):
    """Inspect URDF collision mesh/box surfaces; list every unsupported shape.

    ``mesh_loader(mesh_xml)`` returns vertices/triangles in metres. Passing
    explicit document/transforms keeps the check independent of robot identity.
    """
    from nexus_model import origin
    from environment_runtime import object_matrix
    hits=[];unsupported=[]
    cube=np.array([[x,y,z] for x in (-.5,.5) for y in (-.5,.5) for z in (-.5,.5)])
    faces=np.array([[0,1,3],[0,3,2],[4,6,7],[4,7,5],[0,4,5],[0,5,1],
                    [2,3,7],[2,7,6],[0,2,6],[0,6,4],[1,5,7],[1,7,3]])
    for link in document.findall('link'):
        name=link.get('name')
        for ci,collision in enumerate(link.findall('collision')):
            shape=collision.find('geometry')[0]
            if shape.tag=='mesh':vertices,triangles=mesh_loader(shape)
            elif shape.tag=='box':vertices,triangles=cube*np.array(list(map(float,shape.get('size').split()))),faces
            else:
                unsupported.append(dict(link=name,index=ci,kind=shape.tag));continue
            pose=np.asarray(transforms[name])@origin(collision.find('origin'))
            for item in environment['objects']:
                for bi,box in enumerate(item['colliders']):
                    if box['kind']!='box':continue
                    box_pose=object_matrix(item)@object_matrix(box)
                    count=mesh_box_intersections(vertices,triangles,pose,box['size'],box_pose)
                    if count:hits.append(dict(link=name,collision_index=ci,object_id=item['id'],box_index=bi,intersecting_triangles=count))
    return dict(source='cpu-urdf-collision-triangle-vs-box-open-interior-sat-v1',
                hits=hits,unsupported_robot_shapes=unsupported,
                unsupported_environment_shapes=[dict(object_id=o['id'],index=i,kind=s['kind'])
                    for o in environment['objects'] for i,s in enumerate(o['colliders']) if s['kind']!='box'])

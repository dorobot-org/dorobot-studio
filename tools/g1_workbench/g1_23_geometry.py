"""Offline geometry operations for the custom 23-axis simulation assembly."""
import struct
import xml.etree.ElementTree as ET

import numpy as np


def triangles(data):
    layout = np.dtype([('normal', '<f4', 3), ('vertex', '<f4', (3, 3)), ('attribute', '<u2')])
    if len(data) < 84:
        raise ValueError('Truncated STL')
    count, = struct.unpack_from('<I', data, 80)
    if not count or len(data) != 84 + count * layout.itemsize:
        raise ValueError('Invalid binary STL')
    result = np.frombuffer(data, layout, count=count, offset=84)['vertex'].astype(float)
    if not np.isfinite(result).all():
        raise ValueError('Nonfinite STL coordinates')
    return result


def stl_bytes(faces):
    layout = np.dtype([('normal', '<f4', 3), ('vertex', '<f4', (3, 3)), ('attribute', '<u2')])
    data = np.zeros(len(faces), dtype=layout)
    normals = np.cross(faces[:, 1] - faces[:, 0], faces[:, 2] - faces[:, 0])
    data['normal'] = normals / np.maximum(np.linalg.norm(normals, axis=1)[:, None], 1e-30)
    data['vertex'] = faces
    return b'Nexus custom 23-axis simulation geometry'.ljust(80, b' ') + struct.pack('<I', len(data)) + data.tobytes()


def section_x(faces, x):
    edges = np.roll(faces, -1, axis=1)
    crossing = (faces[:, :, 0] < x) & (edges[:, :, 0] >= x)
    a, b = faces[crossing], edges[crossing]
    if not len(a):
        raise ValueError('Section misses mesh')
    return a + ((x - a[:, 0]) / (b[:, 0] - a[:, 0]))[:, None] * (b - a)


def finger_collision_parts(faces, cuts):
    """Clip the original finger at 2 transverse planes and cap the cuts.

    Each output becomes one convex hull on native import. A single hull over
    the rack and the pad fills the working jaw opening despite the visual mesh.
    VTK is bundled with the existing offline CAD environment.
    """
    from vtkmodules.util.numpy_support import numpy_to_vtk, numpy_to_vtkIdTypeArray, vtk_to_numpy
    from vtkmodules.vtkCommonCore import vtkPoints
    from vtkmodules.vtkCommonDataModel import vtkCellArray, vtkPlane, vtkPlaneCollection, vtkPolyData
    from vtkmodules.vtkFiltersGeneral import vtkClipClosedSurface
    vertices, indices = np.unique(faces.reshape(-1, 3), axis=0, return_inverse=True)
    points = vtkPoints()
    points.SetData(numpy_to_vtk(vertices, deep=True))
    cells = vtkCellArray()
    cells.SetData(numpy_to_vtkIdTypeArray(np.arange(0, indices.size + 1, 3, dtype=np.int64), deep=True),
                  numpy_to_vtkIdTypeArray(indices.astype(np.int64), deep=True))
    mesh = vtkPolyData()
    mesh.SetPoints(points)
    mesh.SetPolys(cells)
    if len(cuts) != 2 or not vertices[:, 0].min() < cuts[0] < cuts[1] < vertices[:, 0].max():
        raise ValueError('Invalid Dex1 rack, shank and jaw intervals')
    for lower, upper in zip([None, *cuts], [*cuts, None]):
        planes = vtkPlaneCollection()
        for x, sign in [(lower, 1), (upper, -1)]:
            if x is not None:
                plane = vtkPlane()
                plane.SetOrigin(x, 0, 0)
                plane.SetNormal(sign, 0, 0)
                planes.AddItem(plane)
        clip = vtkClipClosedSurface()
        clip.SetInputData(mesh)
        clip.SetClippingPlanes(planes)
        clip.SetTolerance(1e-10)
        clip.SetGenerateFaces(True)
        clip.Update()
        result = clip.GetOutput()
        if not result.GetNumberOfPolys():
            raise ValueError('Empty custom Dex1 collision section')
        polygons = result.GetPolys()
        offsets = vtk_to_numpy(polygons.GetOffsetsArray())
        if not np.all(np.diff(offsets) == 3):
            raise ValueError('Dex1 collision partition is not triangulated')
        vertices_part = vtk_to_numpy(result.GetPoints().GetData())
        faces_part = vtk_to_numpy(polygons.GetConnectivityArray()).reshape(-1, 3)
        yield vertices_part[faces_part]


def retained_wrist(faces, seam):
    """Cut only across the narrow circular band visible on both source wrists."""
    high, low = faces[:, :, 0].max(1), faces[:, :, 0].min(1)
    output = [faces[high <= seam]]
    clipped, boundary = [], []
    for triangle in faces[(low < seam) & (high > seam)]:
        polygon = []
        for a, b in zip(triangle, np.roll(triangle, -1, axis=0)):
            if a[0] <= seam:
                polygon.append(a)
            if (a[0] < seam) != (b[0] < seam):
                p = a + (seam - a[0]) / (b[0] - a[0]) * (b - a)
                polygon.append(p)
                boundary.append(p)
        for k in range(1, len(polygon) - 1):
            clipped.append([polygon[0], polygon[k], polygon[k + 1]])
    # Both pinned meshes have one star-shaped section. Reject a change of
    # source or cutting plane instead of capping unrelated loops together.
    ring, counts = np.unique(np.round(boundary, 10), axis=0, return_counts=True)
    radius = np.linalg.norm(ring[:, 1:], axis=1)
    if (len(ring) != 76 or not np.all(counts == 2) or
            radius.min() < .01570 or radius.max() > .01579):
        raise ValueError('Expected the single pinned wrist-neck contour')
    ring = ring[np.argsort(np.arctan2(ring[:, 2], ring[:, 1]))]
    center = np.array([seam, 0., 0.])
    cap = [[center, a, b] for a, b in zip(ring, np.roll(ring, -1, axis=0))]
    return np.concatenate([*output, np.asarray(clipped), np.asarray(cap)])


def mass_properties(inertial):
    m = float(inertial.find('mass').get('value'))
    center = np.fromstring(inertial.find('origin').get('xyz'), sep=' ')
    if np.any(np.fromstring(inertial.find('origin').get('rpy', '0 0 0'), sep=' ')):
        raise ValueError('Inertial tensor must be expressed in the link axes')
    values = inertial.find('inertia')
    tensor = np.array([[float(values.get('i' + ''.join(sorted((i, j)))))
                        for j in 'xyz'] for i in 'xyz'])
    return m, center, tensor


def offset_tensor(c):
    return np.dot(c, c) * np.eye(3) - np.outer(c, c)


def combine(parts):
    """Signed mass parts all expressed in the same axes, with central tensors."""
    mass = sum(m for m, _, _ in parts)
    center = sum(m * c for m, c, _ in parts) / mass
    tensor = sum(i + m * offset_tensor(c - center) for m, c, i in parts)
    eigen = np.linalg.eigvalsh(tensor)
    if mass <= 0 or eigen[0] <= 0 or eigen[0] + eigen[1] < eigen[2] - 1e-12:
        raise ValueError('The derived inertia is physically inconsistent')
    return mass, center, tensor


def homogeneous_solid(faces, density):
    """Integrate the signed tetrahedra of an outward-oriented closed mesh."""
    a, b, c = faces.transpose(1, 0, 2)
    volumes = np.einsum('ij,ij->i', a, np.cross(b, c)) / 6
    volume = volumes.sum()
    if volume <= 0:
        raise ValueError('A positive oriented solid volume is required')
    sums = a + b + c
    center = (volumes @ sums) / (4 * volume)
    second = (sums.T @ (volumes[:, None] * sums) +
              sum(v.T @ (volumes[:, None] * v) for v in (a, b, c))) / 20
    mass = density * volume
    tensor = density * (np.eye(3) * np.trace(second) - second) - mass * offset_tensor(center)
    return mass, center, tensor


def inertial_xml(link, properties):
    old = link.find('inertial')
    if old is not None:
        link.remove(old)
    mass, center, tensor = properties
    value = ET.SubElement(link, 'inertial')
    ET.SubElement(value, 'origin', xyz=' '.join(f'{x:.12g}' for x in center), rpy='0 0 0')
    ET.SubElement(value, 'mass', value=f'{mass:.12g}')
    ET.SubElement(value, 'inertia', **{'i' + i + j: f'{tensor[a, b]:.12g}' for a, i in enumerate('xyz')
        for b, j in enumerate('xyz') if a <= b})


def drilled_plate(design, path):
    """Millimetre-space machining using the existing offline Open Cascade tool."""
    from OCP.BRepAlgoAPI import BRepAlgoAPI_Cut
    from OCP.BRepMesh import BRepMesh_IncrementalMesh
    from OCP.BRepPrimAPI import BRepPrimAPI_MakeCylinder
    from OCP.StlAPI import StlAPI_Writer
    from OCP.gp import gp_Ax2, gp_Dir, gp_Pnt
    length = 1000 * design['plate_thickness_m']
    def cylinder(x, y, z, radius, extent):
        axis = gp_Ax2(gp_Pnt(x, y, z), gp_Dir(1, 0, 0))
        return BRepPrimAPI_MakeCylinder(axis, radius, extent).Shape()
    plate = cylinder(0, 0, 0, 1000 * design['plate_radius_m'], length)
    for y, z in design['plate_hole_centers_yz_m']:
        hole = cylinder(-1, 1000 * y, 1000 * z, 500 * design['plate_hole_diameter_m'], length + 2)
        plate = BRepAlgoAPI_Cut(plate, hole).Shape()
    BRepMesh_IncrementalMesh(plate, .025, False, .10, False)
    writer = StlAPI_Writer()
    writer.ASCIIMode = False
    if not writer.Write(plate, str(path)):
        raise ValueError('Could not tessellate custom transition plate')
    return triangles(path.read_bytes()) / 1000

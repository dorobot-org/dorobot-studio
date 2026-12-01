"""SI rigid transforms shared by physics, rendering and task controllers.

Matrices map local coordinates into their parent frame; quaternions are WXYZ.
No simulation or graphics library is imported here.
"""
import math
import numpy as np


def rotation_from_wxyz(value):
    q = np.asarray(value, dtype=float)
    if q.shape != (4,) or not np.isfinite(q).all() or abs(np.linalg.norm(q) - 1) > 1e-4:
        raise ValueError('Expected a finite unit WXYZ quaternion')
    w, x, y, z = q / np.linalg.norm(q)
    return np.array([[1-2*(y*y+z*z), 2*(x*y-z*w), 2*(x*z+y*w)],
                     [2*(x*y+z*w), 1-2*(x*x+z*z), 2*(y*z-x*w)],
                     [2*(x*z-y*w), 2*(y*z+x*w), 1-2*(x*x+y*y)]])


def wxyz_from_rotation(value):
    m = np.asarray(value, dtype=float)
    if (m.shape != (3, 3) or not np.isfinite(m).all()
            or not np.allclose(m.T @ m, np.eye(3), atol=1e-5)
            or abs(np.linalg.det(m) - 1) > 1e-5):
        raise ValueError('Expected a finite proper rotation matrix')
    x, y, z = m[0], m[1], m[2]
    k = np.array([[x[0]-y[1]-z[2], y[0]+x[1], z[0]+x[2], z[1]-y[2]],
                  [y[0]+x[1], y[1]-x[0]-z[2], z[1]+y[2], x[2]-z[0]],
                  [z[0]+x[2], z[1]+y[2], z[2]-x[0]-y[1], y[0]-x[1]],
                  [z[1]-y[2], x[2]-z[0], y[0]-x[1], x[0]+y[1]+z[2]]]) / 3
    _, vectors = np.linalg.eigh(k)
    q = vectors[:, -1][[3, 0, 1, 2]]
    return q if q[0] >= 0 else -q


def rotation_from_rpy(value):
    roll, pitch, yaw = np.asarray(value, dtype=float)
    if not np.isfinite([roll, pitch, yaw]).all():
        raise ValueError('Expected finite roll, pitch and yaw')
    cr, sr, cp, sp, cy, sy = (math.cos(roll), math.sin(roll), math.cos(pitch),
                             math.sin(pitch), math.cos(yaw), math.sin(yaw))
    return np.array([[cy*cp, cy*sp*sr-sy*cr, cy*sp*cr+sy*sr],
                     [sy*cp, sy*sp*sr+cy*cr, sy*sp*cr-cy*sr],
                     [-sp, cp*sr, cp*cr]])


def transform(position, rotation):
    p = np.asarray(position, dtype=float)
    r = np.asarray(rotation, dtype=float)
    if p.shape != (3,) or r.shape != (3, 3) or not np.isfinite(p).all():
        raise ValueError('Expected a rigid pose')
    wxyz_from_rotation(r)
    result = np.eye(4)
    result[:3, :3], result[:3, 3] = r, p
    return result


def rotation_vector(value):
    q = wxyz_from_rotation(value)
    norm = np.linalg.norm(q[1:])
    return 2*q[1:] if norm < 1e-10 else q[1:]*(2*math.atan2(norm, q[0])/norm)


def axis_rotation(axis, angle):
    axis = np.asarray(axis, dtype=float)
    if axis.shape != (3,) or not np.isfinite(axis).all() or np.linalg.norm(axis) < 1e-9:
        raise ValueError('Expected a nonzero finite rotation axis')
    axis /= np.linalg.norm(axis)
    return rotation_from_wxyz(np.r_[math.cos(angle/2), axis*math.sin(angle/2)])

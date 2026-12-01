"""Engine-independent rendering boundary. No physics/GPU-library objects cross it.

World: metres, +Z up. Poses: row-major world-from-link 4x4 matrices.
Images: top-left origin RGB uint8 HxWx3; depth: float32 metres along optical +Z.
Each frame must identify the exact simulation snapshot it represents.
"""
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable, Protocol
import numpy as np

CONTRACT = 'dorobot.scene-render.v1'


def normalize_viewport_size(value):
    """Bound presentation GPU allocations while preserving the canvas aspect."""
    if (not isinstance(value,(list,tuple)) or len(value)!=2
            or any(type(v) is not int or not 128<=v<=4096 for v in value)):
        raise ValueError('Overview viewport_size must contain two integers within 128..4096')
    width,height=value
    scale=min(1.,1920/max(width,height),(1920*1080/(width*height))**.5)
    # Floor both axes so rounding never exceeds either allocation bound.
    return max(1,int(width*scale)),max(1,int(height*scale))


def overview_frame_size(scene,view=None):
    size=getattr(view,'viewport_size',None)
    if size is None:return scene.frame_size('overview')
    if (not isinstance(size,(tuple,list)) or len(size)!=2
            or any(type(v) is not int or not 1<=v<=1920 for v in size)
            or size[0]*size[1]>1920*1080):
        raise ValueError('Invalid normalized overview viewport size')
    return tuple(size)


@dataclass(frozen=True)
class SceneDescription:
    model_sha256: str
    assets: dict[str, Path]
    cameras: dict
    width: int = 640
    height: int = 480
    base_mode: str = 'fixed'
    overview_profile: str = 'auto'
    observation_profile: str = 'nexus-balanced-v1'
    overview_width: int = 1280
    overview_height: int = 960
    environment: dict | None = None

    def robot_assets(self):
        from assets import ASSETS, ROOT
        from local_paths import confined_path
        keys=('robot_urdf','robot_mesh_root')
        if not any(key in self.assets for key in keys):
            return {}, ASSETS
        try:
            urdf, meshes=(confined_path(self.assets[key],ROOT) for key in keys)
        except ValueError as error:
            raise ValueError('Robot visual assets must belong to the project') from error
        if not urdf.is_file() or not meshes.is_dir():
            raise ValueError('Robot visual assets must belong to the project')
        return dict(urdf_path=urdf), meshes

    def frame_size(self, camera):
        if camera == 'overview' and self.overview_profile != 'legacy-v1':
            return self.overview_width, self.overview_height
        return self.width, self.height


@dataclass(frozen=True)
class SceneSnapshot:
    model_sha256: str
    sequence: int
    sim_time: float
    joint_positions: dict[str, float]
    world_from_links: dict[str, list]
    world_from_optical: dict[str, list]
    marker: dict | None
    environment: dict | None = None


@dataclass
class OrbitView:
    lookat: np.ndarray = field(default_factory=lambda: np.array([0., 0., .85]))
    distance: float = 2.1
    azimuth: float = 135.
    elevation: float = -12.
    appearance: str = 'day'
    viewport_size: tuple[int,int] | None = None
    show_grid: bool = False


@dataclass(frozen=True)
class RenderedFrame:
    model_sha256: str
    sequence: int
    sim_time: float
    camera: str
    rgb: np.ndarray
    depth: np.ndarray | None = None

    def validate(self, scene: SceneDescription, snapshot: SceneSnapshot, camera: str, depth: bool, view=None):
        if (self.model_sha256, self.sequence, self.sim_time, self.camera) != (
                snapshot.model_sha256, snapshot.sequence, snapshot.sim_time, camera):
            raise ValueError('Renderer returned a frame for a different scene/time/camera')
        width, height = overview_frame_size(scene,view) if camera=='overview' else scene.frame_size(camera)
        if self.rgb.shape != (height, width, 3) or self.rgb.dtype != np.uint8:
            raise ValueError('Renderer RGB must be top-left-origin uint8 HxWx3')
        if depth and (self.depth is None or self.depth.shape != (height, width)
                      or self.depth.dtype != np.float32 or not np.isfinite(self.depth).all()
                      or (self.depth < 0).any()):
            raise ValueError('Renderer depth must be finite nonnegative float32 optical-Z metres')


class SceneRenderer(Protocol):
    def info(self) -> dict: ...
    def render(self, snapshot: SceneSnapshot, camera: str, view: OrbitView, *, depth: bool) -> RenderedFrame: ...
    def close(self) -> None: ...


RendererFactory = Callable[[SceneDescription], SceneRenderer]


def create_renderer(scene: SceneDescription, backend: str = 'nexus') -> SceneRenderer:
    if backend == 'nexus':
        from render_nexus import NexusRenderer
        return NexusRenderer(scene)
    raise ValueError(f'Unknown renderer {backend!r}; supported adapter: nexus')


def renderer_provenance(info):
    """Versioned, stable recording contract; diagnostic fields are not data provenance."""
    import copy
    if info is None:return None
    fields=('contract','backend','version','compute_backend','scene','channels',
            'observation_profile','camera_projection','depth_axis','depth_units',
            'depth_background','image_origin','color','segmentation_ids','visual_shapes',
            'sensor_resolution','environment_contract','sensor_projection','sensor_channel_visibility')
    return copy.deepcopy({key:info[key] for key in fields if key in info})

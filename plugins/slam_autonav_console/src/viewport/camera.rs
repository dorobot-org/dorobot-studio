use dorobot_studio_plugin::{vec3, Mat4f, Vec3f};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CameraMode {
    #[default]
    Orbit,
    Follow,
    Top,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Bounds {
    pub min: Vec3f,
    pub max: Vec3f,
}

impl Bounds {
    pub fn at(point: Vec3f) -> Self {
        Self {
            min: point,
            max: point,
        }
    }

    pub fn include(&mut self, point: Vec3f) {
        self.min = vec3(
            self.min.x.min(point.x),
            self.min.y.min(point.y),
            self.min.z.min(point.z),
        );
        self.max = vec3(
            self.max.x.max(point.x),
            self.max.y.max(point.y),
            self.max.z.max(point.z),
        );
    }

    pub fn center(self) -> Vec3f {
        (self.min + self.max) * 0.5
    }

    pub fn radius(self) -> f32 {
        ((self.max - self.min).length() * 0.5).max(0.5)
    }
}

const FOV_Y: f32 = 44.0;
const FIT_MARGIN: f32 = 1.15;
const NAV_INITIAL_ORBIT_ZOOM: f32 = 0.73;

pub(super) struct Camera {
    pub mode: CameraMode,
    target: Vec3f,
    follow_offset: Vec3f,
    radius: f32,
    yaw: f32,
    pitch: f32,
    zoom: f32,
    reference_style: bool,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            mode: CameraMode::Orbit,
            target: vec3(0.0, 0.0, 0.0),
            follow_offset: vec3(0.0, 0.0, 0.0),
            radius: 6.0,
            yaw: -1.0,
            pitch: 0.65,
            zoom: 1.0,
            reference_style: false,
        }
    }
}

impl Camera {
    pub fn set_reference_style(&mut self, enabled: bool) {
        if self.reference_style != enabled {
            self.reference_style = enabled;
            if enabled {
                self.yaw = (-0.75_f32).atan2(-0.45);
                self.pitch = 0.7_f32.atan2(0.75_f32.hypot(0.45));
            } else {
                self.yaw = -1.0;
                self.pitch = 0.65;
            }
        }
    }

    pub fn fit(&mut self, bounds: Bounds) {
        self.target = bounds.center();
        self.follow_offset = vec3(0.0, 0.0, 0.0);
        self.radius = bounds.radius();
        self.zoom = 1.0;
    }

    pub fn frame_scene(&mut self, bounds: Bounds) {
        self.fit(bounds);
        if self.reference_style && self.mode == CameraMode::Orbit {
            self.zoom = NAV_INITIAL_ORBIT_ZOOM;
        }
    }

    pub fn set_mode(&mut self, mode: CameraMode) {
        if self.mode != mode {
            self.mode = mode;
            self.follow_offset = vec3(0.0, 0.0, 0.0);
        }
    }

    pub fn rotate(&mut self, dx: f32, dy: f32) {
        self.yaw = (self.yaw - dx * 0.008).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + dy * 0.008).clamp(0.02, 1.53);
    }

    pub fn zoom(&mut self, factor: f32) {
        self.zoom = (self.zoom * factor).clamp(0.025, 40.0);
    }

    pub fn pan(&mut self, dx: f32, dy: f32, height: f32, aspect: f32) {
        let (right, up, half_height) = if self.mode == CameraMode::Top {
            (
                vec3(1.0, 0.0, 0.0),
                vec3(0.0, 1.0, 0.0),
                self.top_half_height(aspect),
            )
        } else {
            let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
            (
                vec3(-sin_yaw, cos_yaw, 0.0),
                vec3(-cos_yaw, -sin_yaw, 0.0),
                self.distance(aspect) * half_fov().tan(),
            )
        };
        let delta = (up * dy - right * dx) * (2.0 * half_height / height);
        if self.mode == CameraMode::Follow {
            self.follow_offset += delta;
        } else {
            self.target += delta;
        }
    }

    fn distance(&self, aspect: f32) -> f32 {
        let half = half_fov();
        let limit = half.min((half.tan() * aspect).atan());
        self.radius * FIT_MARGIN * self.zoom / limit.sin()
    }

    fn top_half_height(&self, aspect: f32) -> f32 {
        self.radius * FIT_MARGIN * self.zoom / aspect.min(1.0)
    }

    pub fn matrices(
        &self,
        aspect: f32,
        bounds: Option<Bounds>,
        pose: Option<Vec3f>,
    ) -> (Mat4f, Mat4f) {
        let target = if self.mode == CameraMode::Follow {
            pose.unwrap_or(self.target) + self.follow_offset
        } else {
            self.target
        };
        let around_target = bounds
            .map(|bounds| (bounds.center() - target).length() + bounds.radius())
            .unwrap_or(self.radius)
            .max(1.0);

        if self.mode == CameraMode::Top {
            let distance = around_target + 1.0;
            let view = Mat4f::look_at(
                target + vec3(0.0, 0.0, distance),
                target,
                vec3(0.0, 1.0, 0.0),
            );
            let half_height = self.top_half_height(aspect);
            let half_width = half_height * aspect;
            let far = distance + around_target + 1.0;
            let projection = Mat4f {
                v: [
                    1.0 / half_width,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    1.0 / half_height,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    -1.0 / far,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    1.0,
                ],
            };
            return (view, projection);
        }

        let distance = self.distance(aspect);
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        let (sin_pitch, cos_pitch) = self.pitch.sin_cos();
        let direction = vec3(cos_yaw * cos_pitch, sin_yaw * cos_pitch, sin_pitch);
        let view = Mat4f::look_at(target + direction * distance, target, vec3(0.0, 0.0, 1.0));
        let near = (distance * 0.004).max(0.001);
        let far = distance + around_target * 3.0 + 32.0;
        let mut projection = Mat4f::perspective(FOV_Y, aspect, near, far);
        // The Makepad shader backend expects clip depth in 0..w.
        for index in [2, 6, 10, 14] {
            projection.v[index] = (projection.v[index] + projection.v[index + 1]) * 0.5;
        }
        (view, projection)
    }
}

fn half_fov() -> f32 {
    FOV_Y.to_radians() * 0.5
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_plugin::vec4;

    fn project(
        camera: &Camera,
        point: Vec3f,
        aspect: f32,
        bounds: Bounds,
        pose: Option<Vec3f>,
    ) -> Vec3f {
        let (view, projection) = camera.matrices(aspect, Some(bounds), pose);
        let clip =
            projection.transform_vec4(view.transform_vec4(vec4(point.x, point.y, point.z, 1.0)));
        assert!(clip.w > 0.0);
        vec3(clip.x / clip.w, clip.y / clip.w, clip.z / clip.w)
    }

    #[test]
    fn fitted_view_keeps_two_heights_in_frame() {
        let low = vec3(20.0, -30.0, -1.0);
        let high = vec3(20.0, -30.0, 3.0);
        let mut bounds = Bounds::at(low);
        bounds.include(high);
        assert_eq!(bounds.center(), vec3(20.0, -30.0, 1.0));

        let mut camera = Camera::default();
        camera.fit(bounds);
        for aspect in [0.35, 2.0] {
            let a = project(&camera, low, aspect, bounds, None);
            let b = project(&camera, high, aspect, bounds, None);
            for p in [a, b] {
                assert!(p.x.abs() < 1.0 && p.y.abs() < 1.0 && (0.0..=1.0).contains(&p.z));
            }
            assert!(a.y < b.y && b.z < a.z);
        }
    }

    #[test]
    fn navigation_fit_restores_the_full_scene_after_the_close_initial_view() {
        let min = vec3(-10.0, -10.0, 0.0);
        let max = vec3(10.0, 10.0, 3.0);
        let bounds = Bounds { min, max };
        let mut camera = Camera::default();
        camera.set_reference_style(true);
        camera.frame_scene(bounds);
        assert!(camera.zoom < 1.0);
        camera.fit(bounds);
        for aspect in [0.5, 1.0, 1.8] {
            for x in [min.x, max.x] {
                for y in [min.y, max.y] {
                    for z in [min.z, max.z] {
                        let p = project(&camera, vec3(x, y, z), aspect, bounds, None);
                        assert!(p.x.abs() < 1.0 && p.y.abs() < 1.0);
                    }
                }
            }
        }
    }

    #[test]
    fn top_view_keeps_height_in_depth_and_y_positive_up() {
        let mut camera = Camera {
            mode: CameraMode::Top,
            ..Camera::default()
        };
        let low = vec3(1.0, 2.0, 0.0);
        let high = vec3(1.0, 2.0, 5.0);
        let north = vec3(1.0, 4.0, 0.0);
        let mut bounds = Bounds::at(low);
        bounds.include(high);
        bounds.include(north);
        camera.fit(bounds);
        let a = project(&camera, low, 1.0, bounds, None);
        let b = project(&camera, high, 1.0, bounds, None);
        let c = project(&camera, north, 1.0, bounds, None);
        assert!((a.x - b.x).abs() < 0.0001 && (a.y - b.y).abs() < 0.0001);
        assert!(b.z < a.z && c.y > a.y);
    }

    #[test]
    fn follow_recenters_on_the_current_robot_pose() {
        let mut camera = Camera {
            mode: CameraMode::Follow,
            ..Camera::default()
        };
        let start = vec3(-10.0, 2.0, 0.0);
        let end = vec3(12.0, 3.0, 0.5);
        let mut bounds = Bounds::at(start);
        bounds.include(end);
        camera.fit(bounds);
        for pose in [start, end] {
            let p = project(&camera, pose, 1.0, bounds, Some(pose));
            assert!(p.x.abs() < 0.0001 && p.y.abs() < 0.0001);
        }
    }
}

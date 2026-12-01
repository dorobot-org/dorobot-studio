#[derive(Clone, Copy, Default)]
pub struct PathOrigin {
    xy: [f32; 2],
    yaw: f32,
}

pub fn pelvis_yaw(q: [f32; 4]) -> f32 {
    let [x, y, z, w] = q;
    (2.0 * (w*z + x*y)).atan2(1.0 - 2.0 * (y*y + z*z))
}

impl PathOrigin {
    pub fn new(position: [f32; 3], rotation: [f32; 4]) -> Self {
        Self { xy: [position[0], position[1]], yaw: pelvis_yaw(rotation) }
    }

    pub fn errors(self, position: [f32; 3], rotation: [f32; 4]) -> [f32; 2] {
        let difference = pelvis_yaw(rotation) - self.yaw;
        let heading = difference.sin().atan2(difference.cos());
        let (sin, cos) = self.yaw.sin_cos();
        let lateral = -sin*(position[0]-self.xy[0]) + cos*(position[1]-self.xy[1]);
        assert!(heading.is_finite() && lateral.is_finite(), "nonfinite path feedback");
        [heading, lateral]
    }
}

pub fn straight_terms([heading, lateral]: [f32; 2]) -> [f32; 2] {
    [0.04/(1.0+(heading/0.12).powi(2)), 0.04/(1.0+(lateral/0.15).powi(2))]
}

pub fn append_path(actor: &mut Vec<f32>, critic: &mut Vec<f32>, path: [f32; 2]) {
    assert_eq!((actor.len(), critic.len()), (79, 90));
    actor.extend_from_slice(&path);
    critic.extend_from_slice(&path);
}


use super::{include, publication, usable, Bounds};
use dorobot_plugin_dviz::GridLayer;
use dorobot_studio_plugin::{
    makepad_platform::retained_instances::RetainedInstances, vec2, vec3, Cx, Texture,
    TextureFormat, TextureUpdated, Vec2f,
};
use dviz_protocol::{parse_grid2d, Grid2DHeader};
use std::sync::Arc;

// The occupancy grid is at map z=0. The offset keeps the plane clear of ground points.
pub(super) const FLOOR_Z: f32 = -0.02;

#[derive(Clone, Copy)]
pub(super) struct FloorTransform {
    origin: Vec2f,
    x_axis: Vec2f,
    y_axis: Vec2f,
}

impl FloorTransform {
    pub fn new(header: &Grid2DHeader) -> Option<Self> {
        let [x, y, yaw] = header.origin;
        let (sin, cos) = yaw.sin_cos();
        let transform = Self {
            origin: vec2(x, y),
            x_axis: vec2(cos, sin) * (header.width as f32 * header.resolution),
            y_axis: vec2(-sin, cos) * (header.height as f32 * header.resolution),
        };
        transform
            .corners()
            .iter()
            .all(|corner| usable([corner.x, corner.y, FLOOR_Z]))
            .then_some(transform)
    }

    fn corners(self) -> [Vec2f; 4] {
        [
            self.origin,
            self.origin + self.x_axis,
            self.origin + self.y_axis,
            self.origin + self.x_axis + self.y_axis,
        ]
    }

    pub fn include_in(self, bounds: &mut Option<Bounds>) {
        for corner in self.corners() {
            include(bounds, vec3(corner.x, corner.y, FLOOR_Z));
        }
    }

    fn instances(self) -> RetainedInstances {
        publication(
            6,
            vec![
                self.origin.x,
                self.origin.y,
                self.x_axis.x,
                self.x_axis.y,
                self.y_axis.x,
                self.y_axis.y,
            ],
        )
    }
}

pub(super) struct FloorPicture {
    source: GridLayer,
    pub texture: Texture,
    pub instances: RetainedInstances,
}

impl FloorPicture {
    pub fn sync(
        cx: &mut Cx,
        picture: &mut Option<Self>,
        layer: Option<&GridLayer>,
        transform: Option<FloorTransform>,
    ) {
        let (Some(layer), Some(transform)) = (layer, transform) else {
            *picture = None;
            return;
        };
        if let Some(previous) = picture {
            // The bridge can resend the same grid with a new generation and allocation.
            if previous.source.header == layer.header
                && (Arc::ptr_eq(&previous.source.cells, &layer.cells)
                    || previous.source.cells == layer.cells)
            {
                previous.source = layer.clone();
                return;
            }
        }
        let Some(cells) = parse_grid2d(&layer.header, &layer.cells) else {
            *picture = None;
            return;
        };
        let size = [layer.header.width as usize, layer.header.height as usize];
        let limit = cx.gpu_info().max_texture_size.max(1);
        let [width, height] = size.map(|value| value.min(limit));
        let data = texture_cells(cells, size, [width, height]);
        let texture = Texture::new_with_format(
            cx,
            TextureFormat::VecRu8 {
                width,
                height,
                data: Some(data),
                unpack_row_length: None,
                updated: TextureUpdated::Full,
            },
        );
        *picture = Some(Self {
            source: layer.clone(),
            texture,
            instances: transform.instances(),
        });
    }
}

fn texture_cells(cells: &[u8], [cols, rows]: [usize; 2], [width, height]: [usize; 2]) -> Vec<u8> {
    // Row zero is at v=0, which the plane places along the map's lower edge.
    if [cols, rows] == [width, height] {
        return cells.to_vec();
    }
    // Sample texel centers if the map exceeds the device's maximum texture size.
    let cell_at = |index: usize, size: usize, source: usize| {
        (((index as u64 * 2 + 1) * source as u64) / (size as u64 * 2)) as usize
    };
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        let row = cell_at(y, height, rows) * cols;
        for x in 0..width {
            pixels.push(cells[row + cell_at(x, width, cols)]);
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;
    use dviz_protocol::GridKind;

    #[test]
    fn rotated_grid_floor_anchors_texture_row_zero_at_the_map_origin() {
        let header = Grid2DHeader {
            width: 6,
            height: 4,
            resolution: 0.5,
            origin: [4.0, -2.0, std::f32::consts::FRAC_PI_2],
            kind: GridKind::Occupancy,
        };
        let floor = FloorTransform::new(&header).unwrap();
        for (corner, expected) in floor.corners().into_iter().zip([
            vec2(4.0, -2.0),
            vec2(4.0, 1.0),
            vec2(2.0, -2.0),
            vec2(2.0, 1.0),
        ]) {
            assert!((corner - expected).length() < 1e-6);
        }
        assert_eq!(
            texture_cells(&[0, 100, 255, 0], [2, 2], [2, 2]),
            [0, 100, 255, 0]
        );
    }
}

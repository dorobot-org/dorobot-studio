#[cfg(test)]
mod tests {
    use super::*;

    // The console serves map PNGs in image row order, top (largest y) first.
    const GRID_PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2, 8, 0,
        0, 0, 0, 87, 221, 82, 248, 0, 0, 0, 14, 73, 68, 65, 84, 120, 156, 99, 96, 56, 203, 240,
        239, 63, 0, 6, 53, 2, 203, 80, 131, 149, 204, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    const COST_PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2, 8, 6,
        0, 0, 0, 114, 182, 13, 36, 0, 0, 0, 26, 73, 68, 65, 84, 120, 156, 99, 96, 96, 96, 96, 232,
        16, 54, 191, 195, 240, 80, 214, 99, 139, 197, 222, 31, 26, 0, 37, 9, 5, 190, 50, 116, 110,
        84, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    #[test]
    fn png_grid_preserves_ros_origin_and_flips_image_rows() {
        let grid = SavedGrid {
            width: 2,
            height: 2,
            resolution: 0.15,
            origin: [8.0, -4.0, std::f32::consts::FRAC_PI_2],
        };
        let layer = decode_grid(GRID_PNG, &grid, GridKind::Occupancy, 0).unwrap();
        assert_eq!(&*layer.cells, &[0, 0, 100, 255]);
        assert_eq!(layer.header.origin, grid.origin);
        assert!(grid.contains(7.9, -3.9));
        assert!(!grid.contains(8.1, -3.9));
        let short = SavedGrid { height: 1, ..grid };
        assert!(decode_grid(GRID_PNG, &short, GridKind::Occupancy, 0).is_err());
    }

    #[test]
    fn cost_png_retains_placement_version_and_lethal_cells() {
        let headers = ["8,-4,0.5", "0.15", "2,2", "7"].map(|value| Some(value.to_string()));
        let layer = decode_costmap(&headers, COST_PNG).unwrap();
        assert_eq!(&*layer.cells, &[253, 1, 0, 254]);
        assert_eq!(layer.header.origin, [8.0, -4.0, 0.5]);
        assert_eq!(layer.generation, 7);
        assert!(decode_costmap(&headers[..3], COST_PNG).is_err());
    }

    #[test]
    fn invalid_cloud_tail_is_rejected_and_nonfinite_points_are_removed() {
        let mut bytes = Vec::new();
        for component in [1.25_f32, -2.0, 3.0, 4.0, f32::NAN, 6.0] {
            bytes.extend_from_slice(&component.to_le_bytes());
        }
        assert_eq!(&*decode_cloud(&bytes).unwrap(), &[[1.25, -2.0, 3.0]]);
        bytes.push(0);
        assert!(decode_cloud(&bytes).is_err());
    }
}
use std::sync::Arc;

use dorobot_plugin_dviz::GridLayer;
use dorobot_studio_plugin::ImageBuffer;
use dviz_protocol::{parse_points_xyz_f32, Grid2DHeader, GridKind, GRID_MAX_CELLS};
use serde::Deserialize;

use crate::nav_service::Api;

const PNG_MAX_BYTES: usize = 32 * 1024 * 1024;
const CLOUD_MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct SavedGrid {
    pub width: u32,
    pub height: u32,
    pub resolution: f32,
    pub origin: [f32; 3],
}

impl SavedGrid {
    pub(super) fn contains(&self, x: f64, y: f64) -> bool {
        let [origin_x, origin_y, yaw] = self.origin.map(f64::from);
        let (sin, cos) = yaw.sin_cos();
        let (x, y) = (x - origin_x, y - origin_y);
        let (u, v) = (x * cos + y * sin, -x * sin + y * cos);
        let resolution = f64::from(self.resolution);
        (0.0..=f64::from(self.width) * resolution).contains(&u)
            && (0.0..=f64::from(self.height) * resolution).contains(&v)
    }
}

pub(crate) fn load_grid_at(api: &Api, path: &str, grid: &SavedGrid) -> Result<GridLayer, String> {
    decode_grid(
        &api.bytes(path, PNG_MAX_BYTES)?,
        grid,
        GridKind::Occupancy,
        0,
    )
}

pub(crate) fn load_cloud_at(api: &Api, path: &str) -> Result<Arc<[[f32; 3]]>, String> {
    decode_cloud(&api.bytes(path, CLOUD_MAX_BYTES)?)
}

pub(super) fn load_costmap(api: &Api, key: &str) -> Result<GridLayer, String> {
    let (png, headers) = api.bytes_with_headers(
        &format!("/api/navigation/costmap/{key}.png"),
        PNG_MAX_BYTES,
        &["X-Origin", "X-Resolution", "X-Size", "X-Version"],
    )?;
    decode_costmap(&headers, &png)
}

fn decode_cloud(bytes: &[u8]) -> Result<Arc<[[f32; 3]]>, String> {
    let count = u32::try_from(bytes.len() / 12).map_err(|_| "Invalid point cloud size")?;
    if bytes.len() % 12 != 0 {
        return Err("Truncated XYZ point cloud".to_owned());
    }
    let mut points = parse_points_xyz_f32(bytes, count).ok_or("Invalid XYZ point cloud")?;
    points.retain(|point| point.iter().all(|component| component.is_finite()));
    Ok(points.into())
}

fn decode_costmap(headers: &[Option<String>], png: &[u8]) -> Result<GridLayer, String> {
    let invalid = "Invalid costmap metadata";
    let text = |index: usize| headers.get(index).and_then(Option::as_deref).ok_or(invalid);
    let origin = parse_array(text(0)?).ok_or(invalid)?;
    let resolution = text(1)?.parse().map_err(|_| invalid)?;
    let [width, height] = parse_array(text(2)?).ok_or(invalid)?;
    let generation = text(3)?.parse().map_err(|_| invalid)?;
    decode_grid(
        png,
        &SavedGrid {
            width,
            height,
            resolution,
            origin,
        },
        GridKind::Costmap,
        generation,
    )
}

fn parse_array<T: std::str::FromStr, const N: usize>(text: &str) -> Option<[T; N]> {
    text.split(',')
        .map(|value| value.trim().parse::<T>())
        .collect::<Result<Vec<_>, _>>()
        .ok()?
        .try_into()
        .ok()
}

fn decode_grid(
    png: &[u8],
    grid: &SavedGrid,
    kind: GridKind,
    generation: u64,
) -> Result<GridLayer, String> {
    let (width, height) = (grid.width as usize, grid.height as usize);
    let max_cells = width
        .checked_mul(height)
        .is_some_and(|cells| (1..=GRID_MAX_CELLS).contains(&cells));
    if !max_cells
        || !grid.resolution.is_finite()
        || grid.resolution <= 0.0
        || !grid.origin.iter().all(|value| value.is_finite())
    {
        return Err("Invalid map grid metadata".to_owned());
    }
    // Bound the decoded allocation before handing the PNG to Makepad.
    if !png.starts_with(b"\x89PNG\r\n\x1a\n")
        || png.get(12..16) != Some(b"IHDR")
        || png.get(16..20) != Some(&grid.width.to_be_bytes())
        || png.get(20..24) != Some(&grid.height.to_be_bytes())
    {
        return Err("Map image dimensions differ from the grid metadata".to_owned());
    }
    let image = ImageBuffer::from_png(png).map_err(|error| format!("Decode map PNG: {error}"))?;
    if image.width != width || image.height != height || image.animation.is_some() {
        return Err("Invalid map PNG dimensions or frame count".to_owned());
    }
    let cell = match kind {
        GridKind::Occupancy => occupancy_cell,
        GridKind::Costmap => cost_cell,
    };
    let cells = image
        .data
        .chunks_exact(width)
        .rev()
        .flat_map(|row| row.iter().copied().map(cell))
        .collect();
    Ok(GridLayer {
        header: Grid2DHeader {
            width: grid.width,
            height: grid.height,
            resolution: grid.resolution,
            origin: grid.origin,
            kind,
        },
        cells: Arc::new(cells),
        generation,
    })
}

fn occupancy_cell(pixel: u32) -> u8 {
    let grey = (pixel & 255) as u16;
    if grey == 205 || pixel >> 24 == 0 {
        255
    } else {
        ((255 - grey) * 100 + 127).div_euclid(255) as u8
    }
}

// The service encodes OccupancyGrid values as a transparent background,
// a 40..160 alpha inflation gradient, and distinct inscribed/lethal colors.
fn cost_cell(pixel: u32) -> u8 {
    match pixel >> 24 {
        0 => 0,
        180 => 253,
        220 => 254,
        alpha => (1 + (alpha.saturating_sub(40).min(120) * 251 + 60) / 120) as u8,
    }
}

use std::{path::PathBuf, sync::Arc, time::Instant};

use dorobot_plugin_dviz::GridLayer;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    nav_service::{segment, Api, Task},
    service_navigation::assets::{load_cloud_at, load_grid_at, SavedGrid},
};

#[derive(Deserialize)]
pub(super) struct MapEntry {
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub created: String,
    pub source: Option<String>,
    pub algorithm: Option<String>,
    pub bag: Option<String>,
    pub preset: Option<String>,
    pub points: Option<u64>,
    #[serde(default)]
    pub has_cloud: bool,
    #[serde(default)]
    pub navigable: bool,
    pub grid: Option<SavedGrid>,
}

#[derive(Deserialize)]
pub(super) struct MapDetail {
    #[serde(flatten)]
    pub entry: MapEntry,
    pub location: Option<String>,
    pub total_size: Option<u64>,
    pub frame: Option<String>,
    #[serde(default)]
    pub files: Vec<MapFile>,
    #[serde(default)]
    pub issues: Vec<MapIssue>,
}

impl MapDetail {
    pub fn can_regrid(&self) -> bool {
        self.entry.kind == "folder"
            && self
                .files
                .iter()
                .any(|file| file.name == "map.pcd" && !file.dir)
    }
}

#[derive(Deserialize)]
pub(super) struct MapIssue {
    pub code: String,
    #[serde(default)]
    pub params: Value,
}

impl MapIssue {
    pub fn label(&self) -> String {
        let label = match self.code.as_str() {
            "grid_invalid" => "Invalid 2D occupancy grid",
            "no_grid" => "No 2D occupancy grid",
            "only_2d" | "no_cloud" => "No 3D point cloud",
            "no_scene" => "No simulation scene assigned",
            "legacy_flat" => "Legacy flat map",
            "meta_invalid" => "Invalid map metadata",
            "no_meta" => "No map metadata",
            "project_error" => "Projection failed",
            "figures_error" => "Figure generation failed",
            _ => return self.code.replace('_', " "),
        };
        match self.params["reason"]
            .as_str()
            .filter(|reason| !reason.is_empty())
        {
            Some(reason) => format!("{label} · {reason}"),
            None => label.into(),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct MapFile {
    pub name: String,
    pub dir: bool,
}

#[derive(Deserialize)]
pub(super) struct TrashedMap {
    pub id: String,
    pub name: String,
    pub deleted: String,
}

pub(super) struct ImportMap {
    name: String,
    yaml: Option<PathBuf>,
    image: Option<PathBuf>,
    cloud: Option<PathBuf>,
    auto_grid: bool,
}

impl ImportMap {
    pub fn new(
        name: &str,
        yaml: &str,
        image: &str,
        cloud: &str,
        auto_grid: bool,
    ) -> Result<Self, String> {
        let name = name.trim();
        if !valid_name(name, 48) {
            return Err(
                "Enter 1–48 letters, digits, underscores or hyphens for the map name.".into(),
            );
        }
        let yaml = import_file(yaml, &["yaml", "yml"], "Choose a YAML map file.")?;
        let image = import_file(image, &["pgm", "png"], "Choose a PGM or PNG map image.")?;
        let cloud = import_file(cloud, &["pcd"], "Choose a PCD point cloud.")?;
        if yaml.is_some() != image.is_some() {
            return Err("Enter both the map YAML and its referenced image.".into());
        }
        if yaml.is_none() && cloud.is_none() {
            return Err("Enter a YAML and image pair or a PCD point cloud.".into());
        }
        Ok(Self {
            name: name.to_owned(),
            yaml,
            image,
            cloud,
            auto_grid,
        })
    }

    pub fn publish(self, api: &Api) -> Result<Reply, String> {
        let files = [
            ("yaml_file", self.yaml.as_deref()),
            ("image_file", self.image.as_deref()),
            ("cloud_file", self.cloud.as_deref()),
        ];
        let files: Vec<_> = files
            .into_iter()
            .filter_map(|(field, file)| file.map(|file| (field, file)))
            .collect();
        let flag = if self.auto_grid { "1" } else { "0" };
        let result = api.post_files(
            "/api/navigation/import",
            &[("name", &self.name), ("auto_grid", flag)],
            &files,
        )?;
        let name = result["name"]
            .as_str()
            .ok_or("Import did not report the saved map name.")?;
        Ok(Reply::Changed {
            selected: Some(name.to_owned()),
            message: format!("Imported {name}"),
        })
    }
}

pub(super) fn valid_name(name: &str, max: usize) -> bool {
    (1..=max).contains(&name.len())
        && name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-'))
}

fn import_file(value: &str, extensions: &[&str], message: &str) -> Result<Option<PathBuf>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(value);
    if path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extensions
                .iter()
                .any(|valid| extension.eq_ignore_ascii_case(valid))
        })
    {
        Ok(Some(path))
    } else {
        Err(message.to_owned())
    }
}

pub(super) struct SavedPreview {
    pub detail: MapDetail,
    pub grid: Option<GridLayer>,
    pub cloud: Arc<[[f32; 3]]>,
    pub asset_error: String,
}

pub(super) fn load_preview(api: &Api, name: &str) -> Result<SavedPreview, String> {
    let name = segment(name);
    let detail: MapDetail = api.get(&format!("/api/maps/{name}"))?;
    let mut errors = Vec::new();
    let grid = detail.entry.grid.as_ref().and_then(|header| {
        load_grid_at(
            api,
            &format!("/api/navigation/maps/{name}/grid.png"),
            header,
        )
        .map_err(|error| errors.push(format!("2D grid · {error}")))
        .ok()
    });
    let cloud = if detail.entry.has_cloud {
        load_cloud_at(api, &format!("/api/maps/{name}/cloud"))
            .map_err(|error| errors.push(format!("Point cloud · {error}")))
            .unwrap_or_default()
    } else {
        Arc::default()
    };
    Ok(SavedPreview {
        detail,
        grid,
        cloud,
        asset_error: errors.join(" · "),
    })
}

#[derive(Deserialize)]
pub(super) struct ProjectionInfo {
    pub token: String,
    pub grid: SavedGrid,
    #[serde(default)]
    pub warnings: Vec<String>,
}

pub(super) struct Projection {
    pub info: ProjectionInfo,
    pub grid: Result<GridLayer, String>,
}

#[derive(Deserialize)]
pub(super) struct ProjectionJob {
    pub id: String,
    pub state: String,
    pub phase: String,
    pub error: Option<Value>,
    pub result: Option<ProjectionInfo>,
}

pub(super) enum Reply {
    Catalogue(Vec<MapEntry>),
    Map(Box<SavedPreview>),
    Trash(Vec<TrashedMap>),
    Changed {
        selected: Option<String>,
        message: String,
    },
    ProjectionJob(ProjectionJob),
    Projected(Projection),
    Editing(Box<super::editor::EditDraft>),
    Discarded,
}

#[derive(Default)]
pub(super) struct Service {
    pub attachment_id: Option<u64>,
    pub maps: Vec<MapEntry>,
    pub selected: Option<String>,
    pub preview: Option<Box<SavedPreview>>,
    pub trash: Vec<TrashedMap>,
    pub show_trash: bool,
    pub show_import: bool,
    pub refresh_on_resume: bool,
    pub message: String,
    pub task: Task<Reply>,
    pub projection_job: Option<String>,
    pub projection: Option<Projection>,
    pub editor: Option<Box<super::editor::EditDraft>>,
    pub next_poll: Option<Instant>,
}

pub(super) fn catalogue(api: &Api) -> Result<Reply, String> {
    api.get("/api/maps").map(Reply::Catalogue)
}

pub(super) fn trash(api: &Api) -> Result<Reply, String> {
    api.get("/api/map-trash").map(Reply::Trash)
}

pub(super) fn move_to_trash(api: &Api, name: &str) -> Result<Reply, String> {
    api.delete::<Value>(&format!("/api/maps/{}", segment(name)), &[])?;
    Ok(Reply::Changed {
        selected: None,
        message: format!("Moved {name} to the recycle bin"),
    })
}

pub(super) fn restore(api: &Api, id: &str, name: String) -> Result<Reply, String> {
    api.post::<Value>(
        &format!("/api/map-trash/{}/restore", segment(id)),
        &[],
        None,
    )?;
    Ok(Reply::Changed {
        message: format!("Restored {name}"),
        selected: Some(name),
    })
}

pub(super) fn start_projection(api: &Api, name: &str) -> Result<Reply, String> {
    api.post(
        &format!("/api/maps/{}/regrid", segment(name)),
        &[("background", "true")],
        Some(&json!({"method": "cloud"})),
    )
    .map(Reply::ProjectionJob)
}

pub(super) fn poll_projection(api: &Api, id: &str) -> Result<Reply, String> {
    let job: ProjectionJob = api.get(&format!("/api/tasks/{}", segment(id)))?;
    match job.result {
        Some(info) => {
            let grid = load_grid_at(
                api,
                &format!("/api/maps/regrid/{}/grid.png", segment(&info.token)),
                &info.grid,
            );
            Ok(Reply::Projected(Projection { info, grid }))
        }
        None => Ok(Reply::ProjectionJob(job)),
    }
}

pub(super) fn finish_projection(
    api: &Api,
    token: &str,
    name: Option<String>,
) -> Result<Reply, String> {
    let path = format!("/api/maps/regrid/{}", segment(token));
    if let Some(name) = name {
        let saved: MapDetail =
            api.post(&format!("{path}/save"), &[], Some(&json!({"name": name})))?;
        Ok(Reply::Changed {
            message: format!("Saved {}", saved.entry.name),
            selected: Some(saved.entry.name),
        })
    } else {
        api.delete::<Value>(&path, &[])?;
        Ok(Reply::Discarded)
    }
}

pub(super) fn task_error(error: Option<&Value>, state: &str) -> String {
    if let Some(reason) = error.and_then(|error| error["params"]["reason"].as_str()) {
        return reason.to_owned();
    }
    error
        .and_then(|error| error["code"].as_str())
        .unwrap_or(state)
        .replace('_', " ")
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_import_accepts_a_grid_pair_or_cloud_and_rejects_incomplete_assets() {
        let grid = ImportMap::new("floor-1", "map.yml", "floor.PNG", "", true).unwrap();
        assert!(grid.yaml.is_some());
        assert!(grid.image.is_some());
        assert!(grid.cloud.is_none());
        let cloud = ImportMap::new("scan-1", "", "", "floor.pcd", false).unwrap();
        assert!(cloud.cloud.is_some());
        assert!(!cloud.auto_grid);
        assert!(ImportMap::new("floor", "map.yaml", "", "floor.pcd", false).is_err());
        assert!(ImportMap::new("floor", "", "", "floor.ply", false).is_err());
        assert!(ImportMap::new("floor", "", "", "", true).is_err());
        assert!(ImportMap::new("another floor", "", "", "floor.pcd", true).is_err());
    }

    #[test]
    fn map_detail_distinguishes_preview_cloud_from_a_regrid_source() {
        let detail: MapDetail = serde_json::from_value(serde_json::json!({
            "name": "test-floor",
            "kind": "folder",
            "has_cloud": true,
            "has_grid": false,
            "navigable": false,
            "files": [{"name": "map_voxel.pcd", "dir": false}],
            "issues": [{"code": "no_grid", "level": "error", "params": {}}]
        }))
        .unwrap();
        assert!(detail.entry.has_cloud);
        assert!(!detail.entry.navigable);
        assert!(!detail.can_regrid());

        let mut detail = detail;
        detail.files.push(MapFile {
            name: "map.pcd".into(),
            dir: false,
        });
        assert!(detail.can_regrid());
    }
}

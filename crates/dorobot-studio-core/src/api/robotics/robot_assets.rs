//! Local URDF/SRDF assets. The small Studio manifest is not an industry standard.
//! Import and preview never qualify a physics, hardware or training adapter.
use super::*;
pub use makepad_urdf_player::{robot, robot_view};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path},
};

const MAX_FILES: usize = 4096;
const MAX_FILE: u64 = 64 * 1024 * 1024;
const MAX_TOTAL: u64 = 512 * 1024 * 1024;
const MAX_XML: usize = 4 * 1024 * 1024;
pub const CATEGORIES: &[&str] = &[
    "humanoid",
    "quadruped",
    "wheeled",
    "fixed_arm",
    "dual_arm",
    "mobile_manipulator",
    "gripper",
    "other",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RobotImportRequest {
    pub meta: ResourceMeta,
    pub package_root: PathBuf,
    pub urdf: PathBuf,
    pub srdf: Option<PathBuf>,
    pub category: String,
    pub source: String,
    pub license: String,
}
#[derive(Clone, Debug)]
pub struct RobotConfigurationRequest {
    pub meta: ResourceMeta,
    pub asset: ResourceRef,
    pub base_mode: BaseMode,
    /// Optional atomic single-robot scene, usable by either lab's task editor.
    pub scene: Option<ResourceMeta>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssetFile {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Compatibility {
    pub available: bool,
    pub missing: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RobotAsset {
    pub schema: String,
    pub meta: ResourceMeta,
    pub content_sha256: String,
    pub archive: PathBuf,
    pub urdf: String,
    pub srdf: Option<String>,
    pub category: String,
    pub source: String,
    pub license: String,
    pub files: Vec<AssetFile>,
    pub robot_name: String,
    pub root_link: String,
    pub links: Vec<String>,
    pub joints: Vec<Value>,
    pub sensors: Vec<Value>,
    pub control_interfaces: Vec<Value>,
    pub semantic_groups: Vec<Value>,
    pub import: Compatibility,
    pub preview: Compatibility,
    pub simulation: Compatibility,
    pub training: Compatibility,
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn linked(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}
/// Reject links in every ancestor before canonicalization, including Windows junctions.
fn real_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("Choose an absolute local path / 请选择绝对本地路径".into());
    }
    for ancestor in path.ancestors() {
        if linked(&fs::symlink_metadata(ancestor).map_err(err)?) {
            return Err(format!(
                "Linked path is not allowed / 不允许链接路径: {}",
                ancestor.display()
            ));
        }
    }
    path.canonicalize().map_err(err)
}
fn relative(root: &Path, path: &Path) -> Result<String, String> {
    let path = real_path(path)?;
    let rel = path
        .strip_prefix(root)
        .map_err(|_| "File escapes package root / 文件超出资产包根目录")?;
    if rel.as_os_str().is_empty() {
        return Err("Expected a file / 需要文件".into());
    }
    Ok(rel.to_string_lossy().replace('\\', "/"))
}
fn walk(
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<AssetFile>,
    total: &mut u64,
    count: &mut usize,
) -> Result<(), String> {
    if depth > 32 {
        return Err("Package nesting exceeds 32 / 目录层数超过32".into());
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(err)? {
        *count += 1;
        if *count > 8192 {
            return Err(
                "Package directory entry limit exceeds8192 / 资产包目录条目超过8192".into(),
            );
        }
        entries.push(entry.map_err(err)?.path());
    }
    entries.sort();
    for path in entries {
        let meta = fs::symlink_metadata(&path).map_err(err)?;
        if linked(&meta) {
            return Err(format!(
                "Package contains link / 资产包包含链接: {}",
                path.display()
            ));
        }
        if meta.is_dir() {
            walk(root, &path, depth + 1, out, total, count)?;
            continue;
        }
        if !meta.is_file() || meta.len() > MAX_FILE || out.len() >= MAX_FILES {
            return Err("Package limit: 4096 regular files, 64 MiB/file / 资产包仅限4096个普通文件、每个64MiB".into());
        }
        *total += meta.len();
        if *total > MAX_TOTAL {
            return Err("Package exceeds 512 MiB / 资产包超过512MiB".into());
        }
        let bytes = bounded_read(&path, MAX_FILE)?;
        out.push(AssetFile {
            path: relative(root, &path)?,
            sha256: hash(&bytes),
            bytes: bytes.len() as u64,
        });
    }
    Ok(())
}
fn bounded_read(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(err)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    if bytes.len() as u64 > limit {
        return Err(format!("File exceeds limit: {}", path.display()));
    }
    Ok(bytes)
}
fn xml(path: &Path) -> Result<String, String> {
    let text = String::from_utf8(bounded_read(path, MAX_XML as u64)?).map_err(err)?;
    if text.contains("<!DOCTYPE")
        || text.contains("<!ENTITY")
        || text.contains("${")
        || text.contains("$(")
        || text.contains("xacro:")
    {
        return Err(
            "DTD/entities/xacro execution are unsupported / 不支持DTD、实体和xacro；请先导出URDF"
                .into(),
        );
    }
    let doc = roxmltree::Document::parse(&text).map_err(err)?;
    if doc.descendants().count() > 50_000 {
        return Err("XML node limit exceeded".into());
    }
    for node in doc.descendants().filter(|n| n.is_element()) {
        if node.ancestors().count() > 64 {
            return Err("XML nesting exceeds64".into());
        }
        for attr in node.attributes().filter(|a| {
            [
                "xyz", "rpy", "size", "scale", "radius", "length", "lower", "upper", "effort",
                "velocity",
            ]
            .contains(&a.name())
        }) {
            for token in attr.value().split_whitespace() {
                if !token.parse::<f64>().is_ok_and(f64::is_finite) {
                    return Err(format!(
                        "Non-finite geometry/limit: {}={}",
                        attr.name(),
                        attr.value()
                    ));
                }
            }
        }
    }
    Ok(text)
}
fn xml_value(node: roxmltree::Node<'_, '_>) -> Value {
    let attrs: BTreeMap<_, _> = node.attributes().map(|a| (a.name(), a.value())).collect();
    serde_json::json!({"tag":node.tag_name().name(),"attributes":attrs,"text":node.text().unwrap_or("").trim(),
        "children":node.children().filter(|n|n.is_element()).map(xml_value).collect::<Vec<_>>()})
}
/// Normalize local and package:// references without network lookup or basename fallbacks.
fn package_index(root: &Path, files: &[AssetFile]) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut packages = BTreeMap::new();
    for file in files
        .iter()
        .filter(|f| f.path == "package.xml" || f.path.ends_with("/package.xml"))
    {
        let path = root.join(&file.path);
        let text = xml(&path)?;
        let doc = roxmltree::Document::parse(&text).map_err(err)?;
        let name = doc
            .root_element()
            .children()
            .find(|n| n.has_tag_name("name"))
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or("package.xml missing package name")?;
        if name.contains(['/', '\\', ':']) || name == "." || name == ".." {
            return Err("Invalid package.xml name".into());
        }
        if packages
            .insert(name.into(), path.parent().unwrap().to_path_buf())
            .is_some()
        {
            return Err(format!("Duplicate package.xml name / 包名重复: {name}"));
        }
    }
    Ok(packages)
}
fn resource_path(
    root: &Path,
    urdf: &Path,
    uri: &str,
    packages: &BTreeMap<String, PathBuf>,
) -> Result<PathBuf, String> {
    let uri = uri.replace('\\', "/");
    let candidates = if let Some(rest) = uri.strip_prefix("package://") {
        let (package, tail) = rest.split_once('/').ok_or("Malformed package:// URI")?;
        if package.is_empty() || package == "." || package == ".." || package.contains(':') {
            return Err("Invalid package name".into());
        }
        if let Some(directory) = packages.get(package) {
            return resource_path(
                root,
                &directory.join("__package_root.urdf"),
                tail,
                &BTreeMap::new(),
            );
        }
        let mut choices = vec![root.join(package).join(tail)];
        if root.file_name().and_then(|s| s.to_str()) == Some(package) {
            choices.push(root.join(tail));
        }
        choices
    } else {
        if uri.contains(':') || uri.starts_with('/') || uri.starts_with('\\') {
            return Err(format!(
                "Only confined relative/package resources supported: {uri}"
            ));
        }
        vec![urdf.parent().ok_or("Missing URDF directory")?.join(&uri)]
    };
    let mut existing = Vec::new();
    for candidate in candidates {
        // Parent traversal is permitted only when the normalized result stays inside root.
        let mut clean = PathBuf::new();
        for part in candidate.components() {
            match part {
                Component::ParentDir => {
                    clean.pop();
                }
                Component::CurDir => {}
                p => clean.push(p.as_os_str()),
            }
        }
        if !clean.starts_with(root) {
            return Err(format!("Resource escapes package / 资源超出资产包: {uri}"));
        }
        if clean.exists() {
            let resolved = real_path(&clean)?;
            if !resolved.starts_with(root) || !resolved.is_file() {
                return Err(format!("Invalid resource: {uri}"));
            }
            existing.push(resolved);
        }
    }
    existing.sort();
    existing.dedup();
    if existing.len() != 1 {
        return Err(format!(
            "Missing or ambiguous local resource / 本地资源缺失或不唯一: {uri}"
        ));
    }
    Ok(existing.remove(0))
}
fn validate_tree(robot: &urdf_rs::Robot) -> Result<String, String> {
    if robot.links.is_empty() || robot.links.len() > 2048 || robot.joints.len() > 2048 {
        return Err("Robot requires 1..2048 links and at most2048 joints".into());
    }
    let links: BTreeSet<_> = robot.links.iter().map(|l| l.name.as_str()).collect();
    if links.len() != robot.links.len() {
        return Err("Duplicate link name".into());
    }
    let mut children = BTreeMap::new();
    let mut names = BTreeSet::new();
    for j in &robot.joints {
        if !names.insert(&j.name)
            || !links.contains(j.parent.link.as_str())
            || !links.contains(j.child.link.as_str())
            || children
                .insert(j.child.link.as_str(), j.parent.link.as_str())
                .is_some()
        {
            return Err(format!(
                "Invalid/duplicate joint or link reference: {}",
                j.name
            ));
        }
        if j.limit.lower > j.limit.upper {
            return Err(format!("Reversed joint limits: {}", j.name));
        }
    }
    let roots: Vec<_> = links
        .iter()
        .filter(|l| !children.contains_key(**l))
        .copied()
        .collect();
    if roots.len() != 1 {
        return Err(
            "URDF must contain exactly one connected robot root / URDF只能有一个连通本体根节点"
                .into(),
        );
    }
    for link in &links {
        let mut current = *link;
        let mut visited = BTreeSet::new();
        while let Some(parent) = children.get(current) {
            if !visited.insert(current) {
                return Err("Joint cycle".into());
            }
            current = parent;
        }
        if current != roots[0] {
            return Err("Disconnected robot tree".into());
        }
    }
    for j in &robot.joints {
        if let Some(mimic) = &j.mimic {
            if !names.contains(&mimic.joint) || mimic.joint == j.name {
                return Err(format!("Invalid mimic reference: {}", j.name));
            }
        }
    }
    Ok(roots[0].to_string())
}

pub fn import(data_root: &Path, request: RobotImportRequest) -> Result<RobotAsset, String> {
    super::service::validate_meta(&request.meta)?;
    let id = request.meta.reference.id.to_ascii_lowercase();
    let stem = id.split('.').next().unwrap_or("");
    if id == "."
        || id == ".."
        || id.ends_with('.')
        || [
            "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
            "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
        ]
        .contains(&stem)
        || id.len() > 128
        || request.meta.name.len() > 1024
        || request.category.len() > 128
        || request.source.len() > 4096
        || request.license.len() > 4096
    {
        return Err("Robot metadata or ID exceeds portable path limits / 机器人元数据或标识不符合可移植路径限制".into());
    }
    if request.source.trim().is_empty()
        || request.license.trim().is_empty()
        || request.category.trim().is_empty()
    {
        return Err("Specify source, license (or unknown), and category / 请填写来源、许可证（或unknown）和类型".into());
    }
    let root = real_path(&request.package_root)?;
    if !root.is_dir() {
        return Err("Asset package must be a directory / 资产包必须是目录".into());
    }
    let urdf = relative(&root, &request.urdf)?;
    if !urdf.to_ascii_lowercase().ends_with(".urdf") {
        return Err("Choose an exported .urdf file / 请选择已导出的URDF文件".into());
    }
    let srdf = request
        .srdf
        .as_ref()
        .map(|p| relative(&root, p))
        .transpose()?;
    let output = data_root.join("imports/robots");
    fs::create_dir_all(&output).map_err(err)?;
    let output = real_path(&output)?;
    if output.starts_with(&root) || root.starts_with(&output) {
        return Err("Source and archive must not overlap / 来源与归档目录不能重叠".into());
    }
    let mut files = Vec::new();
    walk(&root, &root, 0, &mut files, &mut 0, &mut 0)?;
    let content_sha256=hash(&serde_json::to_vec(&serde_json::json!({"files":files,"urdf":urdf,"srdf":srdf,"category":request.category,"source":request.source,"license":request.license})).map_err(err)?);
    let staging = tempfile::Builder::new()
        .prefix(".robot-import-")
        .tempdir_in(&output)
        .map_err(err)?;
    for file in &files {
        let source = root.join(&file.path);
        if relative(&root, &source)? != file.path {
            return Err("Source changed during import".into());
        }
        let bytes = bounded_read(&source, MAX_FILE)?;
        if hash(&bytes) != file.sha256 {
            return Err("Source changed during import / 导入时来源文件发生变化".into());
        }
        let target = staging.path().join(&file.path);
        fs::create_dir_all(target.parent().unwrap()).map_err(err)?;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .map_err(err)?
            .write_all(&bytes)
            .map_err(err)?;
    }
    let text = xml(&staging.path().join(&urdf))?;
    let robot = urdf_rs::read_from_string(&text).map_err(|e| format!("URDF: {e}"))?;
    let root_link = validate_tree(&robot)?;
    package_index(staging.path(), &files)?;
    let doc = roxmltree::Document::parse(&text).map_err(err)?;
    let joints = doc
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("joint"))
        .map(xml_value)
        .collect();
    let sensors = doc
        .descendants()
        .filter(|n| n.has_tag_name("sensor"))
        .map(xml_value)
        .collect();
    let control_interfaces = doc
        .descendants()
        .filter(|n| n.has_tag_name("ros2_control") || n.has_tag_name("transmission"))
        .map(xml_value)
        .collect();
    let semantic_groups = if let Some(path) = &srdf {
        let semantics = xml(&staging.path().join(path))?;
        let parsed = roxmltree::Document::parse(&semantics).map_err(err)?;
        if parsed.root_element().tag_name().name() != "robot"
            || parsed.root_element().attribute("name") != Some(robot.name.as_str())
        {
            return Err("SRDF robot name must match URDF".into());
        }
        for node in parsed.descendants() {
            if node.has_tag_name("joint") || node.has_tag_name("passive_joint") {
                if let Some(name) = node.attribute("name") {
                    if !robot.joints.iter().any(|j| j.name == name) {
                        return Err(format!("SRDF references missing joint: {name}"));
                    }
                }
            }
        }
        parsed
            .root_element()
            .children()
            .filter(|n| n.is_element())
            .map(xml_value)
            .collect()
    } else {
        vec![]
    };
    let mut asset=RobotAsset {schema:"dorobot.robot-asset.v1".into(),meta:request.meta,content_sha256:content_sha256.clone(),archive:staging.path().to_path_buf(),urdf,srdf,
        category:request.category,source:request.source,license:request.license,files,robot_name:robot.name,root_link,links:robot.links.iter().map(|l|l.name.clone()).collect(),joints,sensors,control_interfaces,semantic_groups,
        import:Compatibility{available:true,missing:vec![]},preview:Compatibility::default(),
        simulation:Compatibility{available:false,missing:vec!["Physics/controller/action/observation/sensor adapter not qualified / 尚无经验证的物理、控制、动作、观测和传感器适配".into()]},
        training:Compatibility{available:false,missing:vec!["Capture dataset/action schema/training adapter not qualified / 尚无经验证的数据、动作契约和训练适配".into()]}};
    match load_preview(data_root, &asset) {
        Ok(_) => asset.preview.available = true,
        Err(e) => asset.preview.missing.push(e),
    }
    let destination = output.join(&content_sha256);
    if destination.exists() {
        asset.archive = destination.clone();
        verify_files(data_root, &asset)?;
    } else {
        fs::rename(staging.path(), &destination).map_err(err)?;
        asset.archive = destination;
    }
    // Original XML/extensions remain byte-identical. Manifest is separate from the source package.
    asset.archive = PathBuf::from(format!("imports/robots/{content_sha256}"));
    let content = serde_json::json!({"schema":"dorobot.robot-package.v1","content_sha256":content_sha256,
        "files":asset.files,"urdf":asset.urdf,"srdf":asset.srdf,"category":asset.category,"source":asset.source,"license":asset.license});
    atomic_manifest(&output.join(format!("{content_sha256}.json")), &content)?;
    let records = data_root
        .join("imports/robot-records")
        .join(&asset.meta.reference.id);
    fs::create_dir_all(&records).map_err(err)?;
    real_path(&records)?;
    atomic_manifest(
        &records.join(format!("{}.json", asset.meta.reference.version)),
        &serde_json::to_value(&asset).map_err(err)?,
    )?;
    Ok(asset)
}
fn atomic_manifest(path: &Path, value: &Value) -> Result<(), String> {
    if path.exists() {
        real_path(path)?;
        let previous: Value = serde_json::from_slice(&bounded_read(path, MAX_FILE)?)
            .map_err(|e| format!("Existing robot manifest is incomplete or invalid: {e}"))?;
        return if &previous == value {
            Ok(())
        } else {
            Err("Immutable robot manifest identity differs / 不可变机器人清单身份不一致".into())
        };
    }
    let mut temp =
        tempfile::NamedTempFile::new_in(path.parent().ok_or("Manifest directory missing")?)
            .map_err(err)?;
    temp.write_all(&serde_json::to_vec_pretty(value).map_err(err)?)
        .map_err(err)?;
    temp.as_file().sync_all().map_err(err)?;
    temp.persist_noclobber(path).map_err(err)?;
    Ok(())
}

fn asset_root(data_root: &Path, asset: &RobotAsset) -> Result<PathBuf, String> {
    let base = real_path(data_root)?;
    let root = real_path(&base.join(&asset.archive))?;
    if !root.starts_with(&base) {
        return Err("Archived robot escapes project data root".into());
    }
    Ok(root)
}
pub fn verify_files(data_root: &Path, asset: &RobotAsset) -> Result<(), String> {
    let root = asset_root(data_root, asset)?;
    for file in &asset.files {
        let path = root.join(&file.path);
        if relative(&root, &path)? != file.path
            || hash(&bounded_read(&path, MAX_FILE)?) != file.sha256
        {
            return Err(format!("Archived asset integrity mismatch: {}", file.path));
        }
    }
    Ok(())
}
/// Caller runs this CPU parser/mesh loader in the background, never on the UI thread.
pub fn load_preview(
    data_root: &Path,
    asset: &RobotAsset,
) -> Result<makepad_urdf_player::robot::Robot, String> {
    verify_files(data_root, asset)?;
    let root = asset_root(data_root, asset)?;
    let urdf = root.join(&asset.urdf);
    let packages = package_index(&root, &asset.files)?;
    let mut robot = urdf_rs::read_from_string(&xml(&urdf)?).map_err(err)?;
    validate_tree(&robot)?;
    let mut visuals = 0;
    for link in &mut robot.links {
        for visual in &mut link.visual {
            visuals += 1;
            if let urdf_rs::Geometry::Mesh { filename, .. } = &mut visual.geometry {
                let path = resource_path(&root, &urdf, filename, &packages)?;
                // Validate meshes explicitly: the existing viewer otherwise substitutes a red cube.
                if path
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("dae"))
                {
                    xml(&path)?;
                }
                makepad_urdf_player::robot::load_mesh_as_robot(&path).map_err(err)?;
                *filename = relative(&root, &path)?;
            }
        }
    }
    if visuals == 0 {
        return Err("No visual geometry / 没有可预览的visual几何".into());
    }
    if robot.joints.iter().any(|j| {
        matches!(
            j.joint_type,
            urdf_rs::JointType::Floating | urdf_rs::JointType::Planar
        )
    }) {
        return Err(
            "Viewer does not implement floating/planar joints / 预览器尚不支持floating/planar关节"
                .into(),
        );
    }
    let normalized = urdf_rs::write_to_string(&robot).map_err(err)?;
    // Strip only our canonical extended-length prefix before the library's slash join.
    let base = root.to_string_lossy();
    let base = base
        .strip_prefix(r"\\?\")
        .unwrap_or(&base)
        .replace('\\', "/");
    makepad_urdf_player::robot::load_robot_from_string(&normalized, &base).map_err(err)
}

pub fn configure(
    store: &ResourceStore,
    request: RobotConfigurationRequest,
) -> Result<(DeviceDefinition, Option<SceneDefinition>), String> {
    if store.archived_robot_assets.contains(&request.asset.key()) {
        return Err("Restore the archived robot version before creating a configuration / 请先恢复已归档版本再创建配置".into());
    }
    let asset = store
        .robot_assets
        .get(&request.asset.key())
        .ok_or("Choose an imported robot version / 请选择已导入机器人版本")?;
    let contract = RobotContract {
        robot_profile: format!("imported:{}", asset.content_sha256),
        base_mode: request.base_mode,
        action_schema: "unadapted".into(),
        observation_schema: "unadapted".into(),
        physics_profile: "unadapted".into(),
        sensor_profile: "unadapted".into(),
    };
    let device = DeviceDefinition {
        meta: request.meta,
        contract: contract.clone(),
        readiness: "imported_unadapted".into(),
        configuration: serde_json::json!({"schema":"dorobot.robot-configuration.v1","robot_asset":request.asset,"asset_sha256":asset.content_sha256}),
    };
    let scene = request.scene.map(|meta| SceneDefinition {
        meta,
        principal_device: device.meta.reference.clone(),
        contract,
        layout: serde_json::json!({"objects":[]}),
        props: serde_json::json!({}),
    });
    Ok((device, scene))
}

/// Called from save and runtime preflight, never trusts UI-supplied qualification flags.
pub fn validate_device(store: &ResourceStore, device: &DeviceDefinition) -> Result<(), String> {
    if let Some(value) = device.configuration.get("robot_asset") {
        let reference: ResourceRef = serde_json::from_value(value.clone()).map_err(err)?;
        let asset = store
            .robot_assets
            .get(&reference.key())
            .ok_or("Unknown imported robot asset")?;
        if device.contract.robot_profile != format!("imported:{}", asset.content_sha256)
            || [
                &device.contract.action_schema,
                &device.contract.observation_schema,
                &device.contract.physics_profile,
                &device.contract.sensor_profile,
            ]
            .iter()
            .any(|s| s.as_str() != "unadapted")
        {
            return Err("Imported robot cannot claim a qualified/G1 adapter / 导入本体不能自报已适配或使用G1契约".into());
        }
    } else if device.contract.robot_profile.starts_with("imported:") {
        return Err("Imported contract needs an immutable asset reference".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;

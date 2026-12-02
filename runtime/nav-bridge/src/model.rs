//! The robot body model Studio draws. The bridge reads the file named by
//! `robot_model_file` once at start and answers every query on `dviz/<robot_id>/model`
//! with the same prebuilt reply (see `run.rs`, which owns the Zenoh side). The sha256 comes
//! from the config: the bridge never hashes. No Zenoh here.

use crate::config::{BridgeConfig, Lenient, PoseCfg};
use dviz_protocol::{serialize_message, ModelPose, MvizMessage, RobotModelData, MODEL_MSG_TYPE};
use std::io::{Read, Write};
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

/// Largest model file served, in bytes (4 MiB).
pub const MODEL_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Model queries waiting for the reply thread (one more may be in progress).
pub const MODEL_QUEUE: usize = 4;

/// Longest `robot_model_sha256` value shown in an error, in characters.
const SHOWN_MAX: usize = 72;

/// A model file loaded at start, with what the reply says about it.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelAsset {
    pub bytes: Vec<u8>,
    /// `model/stl`, `model/obj` or `model/gltf-binary`
    pub media_type: &'static str,
    /// From the config (`robot_model_sha256`)
    pub sha256: String,
    pub color: [u8; 4],
    pub pose: PoseCfg,
}

/// The media type for the file's extension (any case): `.stl`, `.obj`, `.glb`.
pub fn media_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "stl" => Some("model/stl"),
        "obj" => Some("model/obj"),
        "glb" => Some("model/gltf-binary"),
        _ => None,
    }
}

/// A config value for an error message: quoted, control characters escaped, cut short.
fn shown_cut(s: &str) -> String {
    let cut: String = s.chars().take(SHOWN_MAX).collect();
    if cut.len() < s.len() {
        format!("{cut:?}...")
    } else {
        format!("{cut:?}")
    }
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A model field's value, or its type error as `<field>: <error>`.
fn field<'a, T>(name: &str, value: &'a Lenient<T>) -> Result<&'a T, String> {
    value.0.as_ref().map_err(|e| format!("{name}: {e}"))
}

/// The model named in `cfg`: `Ok(None)` when `robot_model_file` is not set. An `Err`
/// (one line, naming the field or the file) when one of the four model fields has the
/// wrong JSON type (whether or not a file is set), the file's extension is not `.stl`,
/// `.obj` or `.glb`, `robot_model_sha256` is missing or not 64 lowercase hex digits (the
/// bridge does not hash, so without it Studio could not cache the model), or the file is
/// missing, not a regular file, unreadable, empty or over [`MODEL_MAX_BYTES`]. A relative
/// path is relative to the working directory (Dora's: the dataflow's directory).
pub fn load_model(cfg: &BridgeConfig) -> Result<Option<ModelAsset>, String> {
    let file = field("robot_model_file", &cfg.robot_model_file)?;
    let sha = field("robot_model_sha256", &cfg.robot_model_sha256)?;
    let color = *field("robot_model_color", &cfg.robot_model_color)?;
    let pose = *field("robot_model_pose", &cfg.robot_model_pose)?;
    let Some(file) = file else { return Ok(None) };
    let path = Path::new(file);
    let bad = |why: &str| format!("robot_model_file {file:?}: {why}");
    let media_type = media_type(path).ok_or_else(|| bad("not a .stl, .obj or .glb file"))?;
    let sha256 = match sha {
        None => return Err(format!("robot_model_sha256 is missing (robot_model_file {file:?} is set)")),
        Some(sha) if !is_sha256_hex(sha) => {
            return Err(format!("robot_model_sha256 {}: not 64 lowercase hex digits", shown_cut(sha)))
        }
        Some(sha) => sha.clone(),
    };
    let meta = std::fs::metadata(path).map_err(|e| bad(&e.to_string()))?;
    if !meta.is_file() {
        return Err(bad("not a regular file"));
    }
    let too_big = |len: u64| bad(&format!("{len} bytes, over the 4 MiB limit ({MODEL_MAX_BYTES} bytes)"));
    if meta.len() > MODEL_MAX_BYTES {
        return Err(too_big(meta.len()));
    }
    // Read at most one byte more than allowed: the file may have grown since `metadata`.
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)
        .and_then(|f| f.take(MODEL_MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| bad(&e.to_string()))?;
    if bytes.len() as u64 > MODEL_MAX_BYTES {
        return Err(too_big(bytes.len() as u64));
    }
    if bytes.is_empty() {
        return Err(bad("empty"));
    }
    Ok(Some(ModelAsset { bytes, media_type, sha256, color, pose }))
}

/// The model to serve, from [`load_model`]. An error is one
/// `nav-bridge: ERROR: <cause>; ...` line on `err` and no model: the bridge goes on
/// without it (no model query, no sha in `nav/status`).
pub fn model_or_none(cfg: &BridgeConfig, err: &mut dyn Write) -> Option<ModelAsset> {
    load_model(cfg).unwrap_or_else(|cause| {
        let _ = writeln!(
            err,
            "nav-bridge: ERROR: {cause}; no robot model served (no dviz/{}/model, no robot_model_sha256 in \
             nav/status), data is still published",
            cfg.robot_id
        );
        None
    })
}

impl ModelAsset {
    /// The reply to a model query: a `model` message whose `data` is a
    /// [`RobotModelData`], then the file as its binary payload.
    pub fn reply(&self) -> Vec<u8> {
        let data = RobotModelData {
            sha256: self.sha256.clone(),
            media_type: self.media_type.to_owned(),
            color: self.color,
            pose: ModelPose { xyz: self.pose.xyz, rpy: self.pose.rpy },
        };
        let header = MvizMessage {
            msg_type: MODEL_MSG_TYPE.to_owned(),
            timestamp: None,
            data: serde_json::to_value(&data).unwrap_or_default(),
            format: None,
            count: None,
        };
        serialize_message(&header, Some(&self.bytes))
    }
}

/// Hands items (model queries) from the Zenoh callback to one reply thread. The
/// callback only [`offer`](ReplyQueue::offer)s, which never waits: a reply can block on a
/// slow or stalled reader (it takes the query's congestion control), and that must hold
/// up neither Zenoh nor the command channel.
pub struct ReplyQueue<T> {
    /// `None` once closed.
    slot: Mutex<Option<SyncSender<T>>>,
}

impl<T: Send + 'static> ReplyQueue<T> {
    /// The queue (at most `capacity` items waiting) and its thread, which calls `answer`
    /// on each item in turn; a panic in `answer` loses that item only. The thread ends
    /// once the queue is closed (or dropped) and the items already queued are answered.
    /// `Err` when the thread cannot be started.
    pub fn spawn(
        capacity: usize,
        mut answer: impl FnMut(T) + Send + 'static,
    ) -> std::io::Result<(Arc<ReplyQueue<T>>, JoinHandle<()>)> {
        let (tx, rx) = sync_channel::<T>(capacity);
        let thread = std::thread::Builder::new().name("nav-bridge-model".into()).spawn(move || {
            for item in rx {
                let _ = std::panic::catch_unwind(AssertUnwindSafe(|| answer(item)));
            }
        })?;
        Ok((Arc::new(ReplyQueue { slot: Mutex::new(Some(tx)) }), thread))
    }

    /// Queues `item` and returns true; never blocks. False when the queue is full or
    /// closed: `item` is dropped here (a dropped query ends without a reply).
    pub fn offer(&self, item: T) -> bool {
        let refused = {
            let slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
            match slot.as_ref() {
                Some(tx) => match tx.try_send(item) {
                    Ok(()) => return true,
                    Err(TrySendError::Full(item) | TrySendError::Disconnected(item)) => item,
                },
                None => item,
            }
        };
        drop(refused); // outside the lock
        false
    }

    /// No more items; the thread ends after answering the queued ones.
    pub fn close(&self) {
        let tx = self.slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        drop(tx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dviz_protocol::{parse_message, ModelPose, RobotModelData};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const SHA: &str = "f13235431306a6b36264f9a3a56f24191c177c85bec0a1403a64e5c6ab8e065c";

    /// A fresh temp dir for one test.
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("navbridge-model-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cfg_for(path: &Path, sha: Option<&str>) -> BridgeConfig {
        BridgeConfig {
            robot_model_file: Some(path.display().to_string()).into(),
            robot_model_sha256: sha.map(str::to_owned).into(),
            ..BridgeConfig::default()
        }
    }

    #[test]
    fn media_type_from_extension() {
        for (name, want) in [
            ("a.stl", Some("model/stl")),
            ("/x/tracer_mini.STL", Some("model/stl")),
            ("b.obj", Some("model/obj")),
            ("c.Obj", Some("model/obj")),
            ("d.glb", Some("model/gltf-binary")),
            ("e.GLB", Some("model/gltf-binary")),
            ("f.gltf", None),
            ("g.dae", None),
            ("h.ply", None),
            ("stl", None),
            ("i.stl.bak", None),
            ("", None),
        ] {
            assert_eq!(media_type(Path::new(name)), want, "{name:?}");
        }
        // A file of another type is refused before it is read.
        let dir = temp_dir("ext");
        let ply = dir.join("m.ply");
        std::fs::write(&ply, b"ply\n").unwrap();
        let err = load_model(&cfg_for(&ply, Some(SHA))).unwrap_err();
        assert!(err.contains("m.ply") && err.contains(".stl, .obj or .glb"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn oversized_model_is_refused() {
        let dir = temp_dir("size");
        let big = dir.join("big.stl");
        std::fs::write(&big, vec![7u8; MODEL_MAX_BYTES as usize + 1]).unwrap();
        let err = load_model(&cfg_for(&big, Some(SHA))).unwrap_err();
        assert!(err.contains("big.stl") && err.contains("4194305 bytes") && err.contains("4 MiB"), "{err}");
        let mut out = Vec::new();
        assert_eq!(model_or_none(&cfg_for(&big, Some(SHA)), &mut out), None);
        assert_eq!(String::from_utf8(out).unwrap().matches("nav-bridge: ERROR: ").count(), 1);
        // Exactly 4 MiB is served.
        let max = dir.join("max.glb");
        std::fs::write(&max, vec![7u8; MODEL_MAX_BYTES as usize]).unwrap();
        let asset = load_model(&cfg_for(&max, Some(SHA))).unwrap().expect("a model");
        assert_eq!(asset.bytes.len() as u64, MODEL_MAX_BYTES);
        assert_eq!(asset.media_type, "model/gltf-binary");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn model_loads_with_config_values() {
        let dir = temp_dir("load");
        let stl = dir.join("tracer_mini.stl");
        let bytes: Vec<u8> = (0..1024u32).map(|i| (i * 7 % 256) as u8).collect();
        std::fs::write(&stl, &bytes).unwrap();
        let mut cfg = cfg_for(&stl, Some(SHA));
        cfg.robot_model_color = [10, 20, 30, 200].into();
        cfg.robot_model_pose = PoseCfg { xyz: [0.1, -0.2, 0.3], rpy: [0.0, 0.05, 1.5] }.into();
        let asset = load_model(&cfg).unwrap().expect("a model");
        let want = ModelAsset {
            bytes,
            media_type: "model/stl",
            sha256: SHA.into(),
            color: [10, 20, 30, 200],
            pose: PoseCfg { xyz: [0.1, -0.2, 0.3], rpy: [0.0, 0.05, 1.5] },
        };
        assert_eq!(asset, want);
        let mut out = Vec::new();
        assert_eq!(model_or_none(&cfg, &mut out), Some(want));
        assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
        // No file configured: nothing to serve, nothing said.
        assert_eq!(load_model(&BridgeConfig::default()), Ok(None));
        let mut out = Vec::new();
        assert_eq!(model_or_none(&BridgeConfig::default(), &mut out), None);
        assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The bridge does not hash: a file without a usable sha in the config is not served.
    #[test]
    fn model_without_a_valid_sha_is_refused() {
        let dir = temp_dir("sha");
        let stl = dir.join("m.stl");
        std::fs::write(&stl, b"solid m\nendsolid m\n").unwrap();
        let err = load_model(&cfg_for(&stl, None)).unwrap_err();
        assert!(err.contains("robot_model_sha256") && err.contains("missing"), "{err}");
        let upper = SHA.to_uppercase();
        let short = &SHA[..63];
        let long = format!("{SHA}0");
        let not_hex = format!("{}g", &SHA[..63]);
        for bad in [upper.as_str(), short, long.as_str(), not_hex.as_str(), "", " "] {
            let err = load_model(&cfg_for(&stl, Some(bad))).unwrap_err();
            assert!(err.contains("robot_model_sha256") && err.contains("64 lowercase hex digits"), "{bad:?}: {err}");
        }
        // A junk value is shown cut short, on one line.
        let junk = format!("{}\n{}", "x".repeat(500), "y");
        let err = load_model(&cfg_for(&stl, Some(&junk))).unwrap_err();
        assert!(err.len() < 300 && !err.contains('\n'), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Ruling R10: a model field of the wrong type is an error naming the field, checked
    /// before anything else and also without a file (a typo is reported, not ignored).
    #[test]
    fn wrong_typed_model_field_is_an_error_naming_it() {
        let dir = temp_dir("typed");
        let stl = dir.join("m.stl");
        std::fs::write(&stl, b"solid m\n").unwrap();
        let typed = |json: &str| serde_json::from_str::<BridgeConfig>(json).unwrap();
        let file = stl.display().to_string();
        // A usable file and sha, then `extra`.
        let with_file =
            |extra: &str| format!(r#"{{"robot_model_file": "{file}", "robot_model_sha256": "{SHA}"{extra}}}"#);
        for (json, want) in [
            (
                with_file(r#", "robot_model_color": [1, 2, 3, 256]"#),
                "robot_model_color: invalid value: integer `256`, expected u8",
            ),
            (with_file(r#", "robot_model_pose": "x""#), "robot_model_pose: invalid type: string \"x\""),
            (
                format!(r#"{{"robot_model_file": "{file}", "robot_model_sha256": 5}}"#),
                "robot_model_sha256: invalid type: integer `5`, expected a string",
            ),
            (r#"{"robot_model_file": 5}"#.to_owned(), "robot_model_file: invalid type: integer `5`, expected a string"),
            (r#"{"robot_model_color": "grey"}"#.to_owned(), "robot_model_color: invalid type: string \"grey\""),
        ] {
            let err = load_model(&typed(&json)).unwrap_err();
            assert!(err.starts_with(want), "{json}: {err}");
            let mut out = Vec::new();
            assert_eq!(model_or_none(&typed(&json), &mut out), None);
            assert_eq!(String::from_utf8(out).unwrap().matches("nav-bridge: ERROR: ").count(), 1, "{json}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Missing, a directory, empty or unreadable: an error naming the file.
    #[test]
    fn unusable_model_file_is_an_error() {
        let dir = temp_dir("bad");
        let missing = dir.join("nope.stl");
        let err = load_model(&cfg_for(&missing, Some(SHA))).unwrap_err();
        assert!(err.contains("nope.stl"), "{err}");
        let sub = dir.join("sub.stl");
        std::fs::create_dir_all(&sub).unwrap();
        let err = load_model(&cfg_for(&sub, Some(SHA))).unwrap_err();
        assert!(err.contains("sub.stl") && err.contains("not a regular file"), "{err}");
        let empty = dir.join("empty.obj");
        std::fs::write(&empty, b"").unwrap();
        let err = load_model(&cfg_for(&empty, Some(SHA))).unwrap_err();
        assert!(err.contains("empty.obj") && err.contains("empty"), "{err}");
        let locked = dir.join("locked.stl");
        std::fs::write(&locked, b"solid\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&locked).is_err() {
            // (as root the file is readable anyway)
            let err = load_model(&cfg_for(&locked, Some(SHA))).unwrap_err();
            assert!(err.contains("locked.stl"), "{err}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The reply: one `model` message (the header the protocol describes), then the file.
    #[test]
    fn model_reply_layout() {
        let bytes: Vec<u8> = b"solid x\n\0\xff\n".iter().copied().cycle().take(1024).collect();
        let asset = ModelAsset {
            bytes: bytes.clone(),
            media_type: "model/obj",
            sha256: SHA.into(),
            color: [64, 64, 64, 255],
            pose: PoseCfg { xyz: [0.0, 0.0, 0.1], rpy: [0.0, 0.0, 3.0] },
        };
        let reply = asset.reply();
        let (m, bin) = parse_message(&reply).expect("a dviz message");
        assert_eq!(m.msg_type, "model");
        assert_eq!((m.timestamp, m.format.as_deref(), m.count), (None, None, None));
        assert_eq!(bin, Some(&bytes[..]));
        let data: RobotModelData = serde_json::from_value(m.data).unwrap();
        let pose = ModelPose { xyz: [0.0, 0.0, 0.1], rpy: [0.0, 0.0, 3.0] };
        assert_eq!(
            data,
            RobotModelData { sha256: SHA.into(), media_type: "model/obj".into(), color: [64, 64, 64, 255], pose }
        );
    }

    /// The Zenoh callback side never waits: with the reply thread stuck on one item and
    /// the queue full, `offer` refuses at once; the queued items are answered in order
    /// when the thread frees up, and `close` ends the thread after them.
    #[test]
    fn reply_queue_never_blocks() {
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<u32>();
        let (queue, thread) = ReplyQueue::spawn(2, move |n: u32| {
            if n == 0 {
                let _ = started_tx.send(());
                let _ = release_rx.recv(); // stuck, like a reply to a stalled reader
            }
            let _ = done_tx.send(n);
        })
        .unwrap();
        assert!(queue.offer(0));
        started_rx.recv_timeout(Duration::from_secs(2)).expect("the thread took item 0");
        assert!(queue.offer(1) && queue.offer(2), "2 wait besides the one in progress");
        for n in 3..20 {
            let t = Instant::now();
            assert!(!queue.offer(n), "item {n} does not fit");
            assert!(t.elapsed() < Duration::from_millis(50), "offer waited {:?}", t.elapsed());
        }
        release_tx.send(()).unwrap();
        queue.close();
        assert!(!queue.offer(99), "closed");
        let got: Vec<u32> = done_rx.iter().take(3).collect();
        assert_eq!(got, [0, 1, 2]);
        let t = Instant::now();
        while !thread.is_finished() && t.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(thread.is_finished(), "the thread ends after close");
        thread.join().unwrap();
    }

    /// A panicking answer does not end the thread.
    #[test]
    fn reply_queue_survives_a_panicking_answer() {
        let (done_tx, done_rx) = mpsc::channel::<u32>();
        let (queue, thread) = ReplyQueue::spawn(4, move |n: u32| {
            if n == 1 {
                panic!("test: reply failed");
            }
            let _ = done_tx.send(n);
        })
        .unwrap();
        assert!(queue.offer(1) && queue.offer(2));
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(2)), Ok(2));
        queue.close();
        thread.join().unwrap();
    }
}

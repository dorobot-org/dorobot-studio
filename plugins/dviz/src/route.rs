//! Routing of one dviz payload into the session state and the visual sink.

use crate::nav_scene::{nav_layer, nav_layer_source, NavLayer, NavScene};
use dviz_protocol::{
    nav_entities, parse_message, GraphEdge, GraphNode, GraphUpdate, LogData, LogEntry, LogLevel,
    ModelPose, MvizMessage, NodeDefinition,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt, mem,
    sync::Arc,
    time::{Duration, Instant},
};

/// Most robot ids kept per connection; later ones are ignored. A bound on
/// what a peer can make Studio remember, and on the queries one E-STOP
/// starts (one per robot).
pub const ROBOTS_MAX: usize = 64;
/// Longest robot id taken from a status topic.
pub const ROBOT_ID_MAX: usize = 64;

/// Most log entries kept; older ones are pushed out.
pub const LOG_CAP: usize = 500;
/// Longest log text kept, in bytes; longer text is cut when it is stored.
pub const LOG_TEXT_CAP: usize = 2048;

/// Where visual messages (everything except logs and graph updates) go.
pub trait Sink: Send {
    fn log(&mut self, entity: &str, msg: &MvizMessage, binary: Option<&[u8]>)
        -> Result<(), String>;

    /// Removes what is shown for `entity` and everything below it. Called
    /// when the entity is switched off, on the session's worker thread like
    /// `log` (never on the UI thread).
    fn clear(&mut self, _entity: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Studio's own message type, never taken from the wire: the robot body
/// model `data.name` (`NavStatus::robot_model`), drawn at its entity, which
/// is below the robot pose.
pub(crate) const MODEL_REF: &str = "model_ref";

/// Studio's own message type, never taken from the wire: a body model
/// fetched from the robot's bridge (`SinkAction::ModelData`), drawn at its
/// entity below the robot pose. `data` holds `media_type`, `color` (RGBA)
/// and `pose` (a `ModelPose`: the model in `base_footprint`); the binary
/// payload is the model file.
pub(crate) const MODEL_DATA: &str = "model_data";

/// After a model query fails or times out, no new query for that sha for
/// this long.
pub(crate) const MODEL_RETRY: Duration = Duration::from_secs(30);
/// Most fetched models kept (each at most 4 MiB); the oldest goes first.
pub(crate) const MODEL_CACHE_MAX: usize = 8;

/// Sink work that does not come with a received payload. `SessionState`
/// queues it; the session's worker hands it to the sink before the next
/// message, so the UI thread never calls the sink.
#[derive(Clone, PartialEq)]
pub(crate) enum SinkAction {
    /// `Sink::clear` of this entity.
    Clear(String),
    /// `Sink::log` of a `MODEL_REF` message for the body model `name` at
    /// `entity` (`<pose>/model`).
    Model { entity: String, name: String },
    /// `Sink::log` of a `MODEL_DATA` message: the body model fetched from
    /// the robot's bridge, at `entity` (`<pose>/model`), placed at `pose`
    /// (xyz in metres, roll-pitch-yaw in radians) below the robot pose.
    ModelData {
        entity: String,
        bytes: Arc<Vec<u8>>,
        media_type: String,
        color: [u8; 4],
        pose: ([f64; 3], [f64; 3]),
    },
}

impl SinkAction {
    pub(crate) fn apply(&self, sink: &mut dyn Sink) -> Result<(), String> {
        match self {
            SinkAction::Clear(entity) => sink.clear(entity),
            SinkAction::Model { entity, name } => {
                let model_ref = MvizMessage {
                    msg_type: MODEL_REF.to_string(),
                    timestamp: None,
                    data: serde_json::json!({ "name": name }),
                    format: None,
                    count: None,
                };
                sink.log(entity, &model_ref, None)
            }
            SinkAction::ModelData {
                entity,
                bytes,
                media_type,
                color,
                pose: (xyz, rpy),
            } => {
                let pose = ModelPose {
                    xyz: *xyz,
                    rpy: *rpy,
                };
                let model_data = MvizMessage {
                    msg_type: MODEL_DATA.to_string(),
                    timestamp: None,
                    data: serde_json::json!({
                        "media_type": media_type,
                        "color": color,
                        "pose": pose,
                    }),
                    format: None,
                    count: None,
                };
                sink.log(entity, &model_data, Some(bytes))
            }
        }
    }

    /// A body model, embedded or fetched.
    fn is_model(&self) -> bool {
        matches!(
            self,
            SinkAction::Model { .. } | SinkAction::ModelData { .. }
        )
    }
}

/// Shows the length of the model file, not its bytes.
impl fmt::Debug for SinkAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SinkAction::Clear(entity) => f.debug_tuple("Clear").field(entity).finish(),
            SinkAction::Model { entity, name } => f
                .debug_struct("Model")
                .field("entity", entity)
                .field("name", name)
                .finish(),
            SinkAction::ModelData {
                entity,
                bytes,
                media_type,
                color,
                pose,
            } => f
                .debug_struct("ModelData")
                .field("entity", entity)
                .field("bytes", &format_args!("{} bytes", bytes.len()))
                .field("media_type", media_type)
                .field("color", color)
                .field("pose", pose)
                .finish(),
        }
    }
}

/// A body model fetched from a robot's bridge: what the reply's
/// `RobotModelData` and file say, without the sha it is cached under.
#[derive(Clone, PartialEq)]
pub(crate) struct FetchedModel {
    pub bytes: Arc<Vec<u8>>,
    /// `model/stl`, `model/obj` or `model/gltf-binary`.
    pub media_type: String,
    pub color: [u8; 4],
    /// xyz in metres, roll-pitch-yaw in radians, in `base_footprint`.
    pub pose: ([f64; 3], [f64; 3]),
}

/// Shows the length of the model file, not its bytes.
impl fmt::Debug for FetchedModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchedModel")
            .field("bytes", &format_args!("{} bytes", self.bytes.len()))
            .field("media_type", &self.media_type)
            .field("color", &self.color)
            .field("pose", &self.pose)
            .finish()
    }
}

/// A model query for the session to send: `<prefix>/<robot>/model`, whose
/// reply must carry `sha`. `epoch` is the cache's connection count when it
/// was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelQuery {
    pub robot: String,
    pub sha: String,
    pub epoch: u64,
}

/// How a model query ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueryEnd {
    /// With the model, now cached.
    Fetched,
    /// Without it (no valid reply in time, or the query could not go out):
    /// no query for that sha for `MODEL_RETRY`.
    Failed,
    /// Cut off by a reconnect or Disconnect (its session closed): not a
    /// failure, the next connection may ask again at once.
    Cancelled,
}

/// Why `ModelCache::start` made no query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoQuery {
    /// The model is cached.
    Cached,
    /// A query for it runs.
    Running,
    /// The latest query for it failed less than `MODEL_RETRY` ago.
    BackingOff,
}

/// The body models fetched from bridges, by sha256, and which queries run
/// or failed lately. Kept across connections (`DvizSession::connect` carries
/// it into a cleared state), so a robot seen before needs no query.
#[derive(Debug, Default)]
pub(crate) struct ModelCache {
    /// At most `MODEL_CACHE_MAX`, oldest first.
    models: VecDeque<(String, FetchedModel)>,
    /// The shas a query runs for: at most one each, also across
    /// connections, until it ends (a closed session ends it too).
    in_flight: BTreeSet<String>,
    /// When the latest query for each sha failed or timed out; none again
    /// before `MODEL_RETRY` has passed.
    failed: BTreeMap<String, Instant>,
    /// Counts connections started and receiver sessions closed. A query
    /// made before the latest of those that ends without a model was cut off
    /// by the reconnect or Disconnect, not refused.
    epoch: u64,
}

impl ModelCache {
    fn get(&self, sha: &str) -> Option<&FetchedModel> {
        self.models
            .iter()
            .find(|(cached, _)| cached == sha)
            .map(|(_, model)| model)
    }

    /// Whether the model with `sha` is cached.
    pub(crate) fn contains(&self, sha: &str) -> bool {
        self.get(sha).is_some()
    }

    /// A query for `sha` at `robot`, unless the model is cached, a query
    /// for it runs, or the latest one failed less than `MODEL_RETRY` before
    /// `now`. The query counts as running from here on.
    fn start(&mut self, robot: &str, sha: &str, now: Instant) -> Result<ModelQuery, NoQuery> {
        if self.contains(sha) {
            return Err(NoQuery::Cached);
        }
        if self.in_flight.contains(sha) {
            return Err(NoQuery::Running);
        }
        let failed_lately = self
            .failed
            .get(sha)
            .is_some_and(|failed| now.saturating_duration_since(*failed) < MODEL_RETRY);
        if failed_lately {
            return Err(NoQuery::BackingOff);
        }
        self.failed.remove(sha);
        self.in_flight.insert(sha.to_string());
        Ok(ModelQuery {
            robot: robot.to_string(),
            sha: sha.to_string(),
            epoch: self.epoch,
        })
    }

    /// `query` has ended at `now`, with `model` or without one.
    fn finish(
        &mut self,
        query: &ModelQuery,
        model: Option<FetchedModel>,
        now: Instant,
    ) -> QueryEnd {
        self.in_flight.remove(&query.sha);
        let Some(model) = model else {
            if query.epoch != self.epoch {
                return QueryEnd::Cancelled;
            }
            self.failed
                .retain(|_, failed| now.saturating_duration_since(*failed) < MODEL_RETRY);
            self.failed.insert(query.sha.clone(), now);
            return QueryEnd::Failed;
        };
        self.models.retain(|(cached, _)| *cached != query.sha);
        self.models.push_back((query.sha.clone(), model));
        while self.models.len() > MODEL_CACHE_MAX {
            self.models.pop_front();
        }
        QueryEnd::Fetched
    }

    /// A query that was queued but never sent.
    fn cancel(&mut self, query: &ModelQuery) {
        self.in_flight.remove(&query.sha);
    }
}

/// What is drawn of the current connection's body model.
#[derive(Debug, Clone, PartialEq)]
enum Drawn {
    /// The embedded model the status names.
    Embedded(String),
    /// The model fetched from the bridge.
    Fetched(FetchedModel),
}

/// The robot body model of the current connection, from the first status
/// that named one or gave its sha.
#[derive(Debug, Clone, PartialEq)]
struct RobotModel {
    /// The robot pose entity the model is drawn below.
    pose: String,
    /// `NavStatus::robot_model`: the embedded model, drawn for an old
    /// bridge (no sha) and during the back-off after a failed query.
    name: Option<String>,
    /// The robot id and the sha (`NavStatus::robot_model_sha256`) of the
    /// model its bridge serves on `<prefix>/<robot>/model`.
    fetch: Option<(String, String)>,
    /// `None` until something can be drawn.
    drawn: Option<Drawn>,
}

impl RobotModel {
    /// The embedded model stands in, if the status named one and nothing is
    /// drawn yet. True if it does now.
    fn fall_back(&mut self) -> bool {
        if self.drawn.is_some() {
            return false;
        }
        self.drawn = self.name.clone().map(Drawn::Embedded);
        self.drawn.is_some()
    }
}

/// Whether `sha` is a sha256 as the status gives it: 64 lowercase hex digits.
fn is_sha256(sha: &str) -> bool {
    sha.len() == 64 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Records `(entity, msg_type)` for every `log` and the entity of every
/// `clear`; for tests. It keeps every call, so the session's default sink
/// is a discarding one instead.
#[derive(Debug, Default)]
pub struct CountingSink {
    pub calls: Vec<(String, String)>,
    pub clears: Vec<String>,
}

impl Sink for CountingSink {
    fn log(&mut self, entity: &str, msg: &MvizMessage, _: Option<&[u8]>) -> Result<(), String> {
        self.calls.push((entity.to_string(), msg.msg_type.clone()));
        Ok(())
    }

    fn clear(&mut self, entity: &str) -> Result<(), String> {
        self.clears.push(entity.to_string());
        Ok(())
    }
}

/// One visual entity (topic without the prefix) seen on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityInfo {
    pub enabled: bool,
    pub count: u64,
    pub msg_type: String,
}

impl EntityInfo {
    /// A newly seen entity: on, except the PCD map (`map/cloud`), which is
    /// large and only sent once someone switches it on.
    fn new(entity: &str) -> Self {
        Self {
            enabled: nav_layer(entity) != Some(NavLayer::MapCloud),
            count: 0,
            msg_type: String::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct SessionState {
    /// The newest `LOG_CAP` log entries, oldest first.
    pub logs: VecDeque<LogEntry>,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub entities: BTreeMap<String, EntityInfo>,
    /// Payloads evicted, oldest first, from the full receive queue.
    pub dropped: u64,
    /// Payloads that could not be parsed, or were refused as too large.
    pub malformed: u64,
    /// Visual messages and clears the sink rejected or panicked on.
    pub sink_errors: u64,
    /// Payloads routed.
    pub received: u64,
    /// The latest navigation layers.
    pub nav: NavScene,
    /// Validated navigation layers by robot, separate from the legacy aggregate.
    pub(crate) robot_nav: BTreeMap<String, Arc<NavScene>>,
    /// Navigation entities published without a robot segment.
    pub(crate) unscoped_nav: Option<Arc<NavScene>>,
    /// Sink work waiting for the next routing, oldest first; at most one
    /// clear per entity and one body model.
    pub(crate) sink_actions: VecDeque<SinkAction>,
    /// The body model this connection's status named, if any yet.
    robot_model: Option<RobotModel>,
    /// The robot ids seen on `<prefix>/<id>/nav/status` since the
    /// connection started (at most `ROBOTS_MAX`): where E-STOP and Disarm
    /// go, and the one robot goal and pose commands need.
    pub robots: BTreeSet<String>,
    /// Named status topics heard in the active transport generation.
    pub(crate) current_robots: BTreeSet<String>,
    /// Fetched body models; outlives the connection.
    pub(crate) models: ModelCache,
    /// Model queries for the session to send, oldest first.
    model_queries: Vec<ModelQuery>,
    /// The time the model back-off reads instead of `Instant::now`.
    #[cfg(test)]
    pub(crate) fake_now: Option<Instant>,
}

impl SessionState {
    /// Turns sink delivery for `entity` on or off; counting goes on either
    /// way. Switching it off also queues a clear of what the sink shows for
    /// it, which the next routing (the session's worker) carries out. That
    /// clear takes the body model below the robot pose too, so switching the
    /// pose back on queues the model again.
    pub fn set_entity_enabled(&mut self, entity: &str, enabled: bool) {
        let info = self
            .entities
            .entry(entity.to_string())
            .or_insert_with(|| EntityInfo::new(entity));
        let was_enabled = mem::replace(&mut info.enabled, enabled);
        let model_pose = self.robot_model.as_ref().is_some_and(|m| m.pose == entity);
        if !was_enabled && enabled && model_pose {
            self.queue_model();
        } else if was_enabled && !enabled {
            if model_pose {
                // Still queued, it would show up again after the clear.
                self.sink_actions.retain(|action| !action.is_model());
            }
            self.queue_clear(entity);
        }
    }

    /// Queues a clear of `entity` and everything below it, once.
    pub(crate) fn queue_clear(&mut self, entity: &str) {
        let clear = SinkAction::Clear(entity.to_string());
        if !self.sink_actions.contains(&clear) {
            self.sink_actions.push_back(clear);
        }
    }

    /// The first path segment of every entity seen, plus the robots: the
    /// roots under which the sink may show something of this state.
    pub(crate) fn roots(&self) -> BTreeSet<String> {
        self.entities
            .keys()
            .filter_map(|entity| entity.split('/').next())
            .chain(self.robots.iter().map(String::as_str))
            .filter(|root| !root.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Starts a new connection: the next status that names a body model
    /// sends it again, and robots are known again only once they send their
    /// status. Fetched models stay cached; a model query that was queued but
    /// not sent is dropped.
    pub(crate) fn start_connection(&mut self) {
        self.robot_model = None;
        self.robots.clear();
        self.clear_native_navigation();
        self.sink_actions.retain(|action| !action.is_model());
        for query in mem::take(&mut self.model_queries) {
            self.models.cancel(&query);
        }
        self.models.epoch += 1;
    }

    pub(crate) fn clear_native_navigation(&mut self) {
        self.current_robots.clear();
        self.robot_nav.clear();
        self.unscoped_nav = None;
        self.nav.map_cloud = Arc::default();
        self.nav.cloud = Arc::default();
        self.nav.scan_xyz = Arc::default();
    }

    fn retain_navigation_layer(
        &mut self,
        source: Option<&str>,
        layer: NavLayer,
        msg: &MvizMessage,
        received_at: Instant,
    ) {
        let scene = match source {
            None => self.unscoped_nav.get_or_insert_with(Arc::default),
            Some(robot) if valid_robot_id(robot) => {
                if self.robot_nav.len() >= ROBOTS_MAX && !self.robot_nav.contains_key(robot) {
                    return;
                }
                self.robot_nav.entry(robot.to_string()).or_default()
            }
            Some(_) => return,
        };
        let scene = Arc::make_mut(scene);
        scene.copy_layer_from(layer, &self.nav);
        scene.copy_layer_color(layer, msg);
        if layer == NavLayer::Status {
            scene.status_at = Some(received_at);
        }
    }

    /// Queues the body model for the sink, if there is one to draw (see
    /// `note_robot_model`) and its pose entity is on (a pose not seen yet
    /// counts as on). Also for a sink that has not drawn it yet, such as a
    /// viewer opened since.
    pub(crate) fn queue_model(&mut self) {
        let Some(model) = &self.robot_model else {
            return;
        };
        let entity = format!("{}/model", model.pose);
        let action = match &model.drawn {
            None => return,
            Some(Drawn::Embedded(name)) => SinkAction::Model {
                entity,
                name: name.clone(),
            },
            Some(Drawn::Fetched(fetched)) => SinkAction::ModelData {
                entity,
                bytes: fetched.bytes.clone(),
                media_type: fetched.media_type.clone(),
                color: fetched.color,
                pose: fetched.pose,
            },
        };
        let pose_on = self
            .entities
            .get(&model.pose)
            .map_or_else(|| EntityInfo::new(&model.pose).enabled, |info| info.enabled);
        if pose_on && !self.sink_actions.contains(&action) {
            self.sink_actions.push_back(action);
        }
    }

    /// Notes the body model the status just received on `status_entity`
    /// names, once per connection, and queues it below that robot's pose:
    ///
    /// - with a sha and a `robot` id: the model fetched from that robot's
    ///   bridge, from the cache, or else once a model query (queued here for
    ///   the session) has brought it; the embedded model only while that has
    ///   failed;
    /// - with a name only (an older bridge): the embedded model.
    ///
    /// Every status after that, while the fetched model is still missing,
    /// queues a query again if the cache allows one (none runs, the last
    /// failure is `MODEL_RETRY` old); during the back-off, also one that
    /// began before this connection, the embedded model stands in.
    fn note_robot_model(&mut self, status_entity: &str, robot: Option<&str>) {
        if self.robot_model.is_none() {
            let Some(status) = self.nav.status.as_ref() else {
                return;
            };
            let name = status.robot_model.clone();
            let fetch = status
                .robot_model_sha256
                .as_deref()
                .filter(|sha| is_sha256(sha))
                .zip(robot)
                .map(|(sha, robot)| (robot.to_string(), sha.to_string()));
            if name.is_none() && fetch.is_none() {
                return;
            }
            let pose_robot = status_entity
                .strip_suffix(nav_entities::NAV_STATUS)
                .unwrap_or_default();
            let mut model = RobotModel {
                pose: format!("{pose_robot}{}", nav_entities::ROBOT_POSE),
                name,
                fetch,
                drawn: None,
            };
            if model.fetch.is_none() {
                model.fall_back();
            }
            self.robot_model = Some(model);
            self.queue_model();
        }
        self.fetch_model();
    }

    /// Draws the fetched model once it is cached, or queues a query for it.
    fn fetch_model(&mut self) {
        let now = self.now();
        let Some(model) = &mut self.robot_model else {
            return;
        };
        let Some((robot, sha)) = &model.fetch else {
            return;
        };
        if matches!(model.drawn, Some(Drawn::Fetched(_))) {
            return;
        }
        if let Some(fetched) = self.models.get(sha) {
            model.drawn = Some(Drawn::Fetched(fetched.clone()));
            self.queue_model();
            return;
        }
        match self.models.start(robot, sha, now) {
            Ok(query) => self.model_queries.push(query),
            Err(NoQuery::BackingOff) => {
                if model.fall_back() {
                    self.queue_model();
                }
            }
            Err(NoQuery::Cached | NoQuery::Running) => {}
        }
    }

    /// The model queries to send, oldest first, leaving none queued.
    pub(crate) fn take_model_queries(&mut self) -> Vec<ModelQuery> {
        mem::take(&mut self.model_queries)
    }

    /// `query` has ended: with the `model` its reply carried (cached, and
    /// queued if it is this connection's model), or without one (a failure:
    /// no query for that sha for `MODEL_RETRY`, and the embedded model
    /// stands in; or cut off by a reconnect or Disconnect: nothing changes,
    /// the next status may ask again). Says which.
    pub(crate) fn model_fetched(
        &mut self,
        query: &ModelQuery,
        model: Option<FetchedModel>,
    ) -> QueryEnd {
        let now = self.now();
        let end = self.models.finish(query, model, now);
        let Some(robot_model) = &mut self.robot_model else {
            return end;
        };
        if robot_model.fetch.as_ref().map(|(_, sha)| sha) != Some(&query.sha) {
            return end;
        }
        match end {
            QueryEnd::Fetched => self.fetch_model(),
            QueryEnd::Failed => {
                if robot_model.fall_back() {
                    self.queue_model();
                }
            }
            QueryEnd::Cancelled => {}
        }
        end
    }

    /// The receiver's session is about to close: its model queries that end
    /// from now on were cut off, not refused (see `QueryEnd::Cancelled`).
    pub(crate) fn cut_off_model_queries(&mut self) {
        self.models.epoch += 1;
    }

    /// The time the model back-off counts from.
    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.fake_now {
            return now;
        }
        Instant::now()
    }

    /// The queued sink work, oldest first, leaving none queued.
    pub(crate) fn take_sink_actions(&mut self) -> VecDeque<SinkAction> {
        mem::take(&mut self.sink_actions)
    }

    /// Notes `robot`, the robot whose status topic a payload came on.
    fn note_robot(&mut self, robot: Option<&str>, current: bool) {
        let Some(robot) = robot else {
            return;
        };
        if self.robots.len() < ROBOTS_MAX && !self.robots.contains(robot) {
            self.robots.insert(robot.to_string());
        }
        if current && self.current_robots.len() < ROBOTS_MAX && !self.current_robots.contains(robot)
        {
            self.current_robots.insert(robot.to_string());
        }
    }
}

/// The robot id in `topic` if it is exactly `<prefix>/<id>/nav/status` and
/// `<id>` is one segment of 1 to `ROBOT_ID_MAX` characters from
/// `[A-Za-z0-9_-]`, so it is also a valid key segment of `<prefix>/<id>/cmd`.
fn status_robot<'a>(prefix: &str, topic: &'a str) -> Option<&'a str> {
    let robot = topic
        .strip_prefix(prefix)?
        .strip_prefix('/')?
        .strip_suffix(nav_entities::NAV_STATUS)?
        .strip_suffix('/')?;
    valid_robot_id(robot).then_some(robot)
}

fn valid_robot_id(robot: &str) -> bool {
    !robot.is_empty()
        && robot.len() <= ROBOT_ID_MAX
        && robot
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Routes one payload received on `topic`: logs and graph messages update
/// `state`; any other type registers its entity and, if that entity is
/// enabled, goes to `sink`, after the queued sink work (such as clears of
/// entities switched off, or the body model a status named).
pub fn route(
    state: &mut SessionState,
    sink: &mut dyn Sink,
    prefix: &str,
    topic: &str,
    payload: &[u8],
) {
    let visual = accept(state, prefix, topic, payload, Some(Instant::now()));
    for action in state.take_sink_actions() {
        if action.apply(sink).is_err() {
            state.sink_errors += 1;
        }
    }
    if let Some(visual) = visual {
        if sink
            .log(&visual.entity, &visual.msg, visual.binary)
            .is_err()
        {
            state.sink_errors += 1;
        }
    }
}

/// A visual message `accept` hands on to the sink.
pub(crate) struct Visual<'a> {
    pub entity: String,
    pub msg: MvizMessage,
    pub binary: Option<&'a [u8]>,
}

/// The part of `route` that touches only `state`, so the session can drop the
/// state lock before the sink call. A sink error must then be counted in
/// `sink_errors` by the caller.
pub(crate) fn accept<'a>(
    state: &mut SessionState,
    prefix: &str,
    topic: &str,
    payload: &'a [u8],
    native_received_at: Option<Instant>,
) -> Option<Visual<'a>> {
    state.received += 1;
    // Before parsing: any payload on a status topic names its robot, so an
    // E-STOP also reaches a robot whose status this Studio cannot read.
    let robot = status_robot(prefix, topic);
    state.note_robot(robot, native_received_at.is_some());
    let Some((msg, binary)) = parse_message(payload) else {
        state.malformed += 1;
        return None;
    };
    let understood = match msg.msg_type.as_str() {
        "log" => serde_json::from_value(msg.data)
            .map(|data| push_log(state, data, msg.timestamp))
            .is_ok(),
        "node_definition" => serde_json::from_value(msg.data)
            .map(|definition| add_node_definition(state, definition, msg.timestamp))
            .is_ok(),
        "graph_update" => serde_json::from_value::<GraphUpdate>(msg.data)
            .map(|update| {
                state.nodes = update.nodes;
                state.edges = update.edges;
            })
            .is_ok(),
        _ => {
            let relative = topic
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_prefix('/'));
            let entity = relative.unwrap_or(topic);
            let info = state
                .entities
                .entry(entity.to_string())
                .or_insert_with(|| EntityInfo::new(entity));
            info.count += 1;
            if info.msg_type != msg.msg_type {
                info.msg_type.clone_from(&msg.msg_type);
            }
            let enabled = info.enabled;
            if let Some((source, layer)) = nav_layer_source(entity) {
                match state.nav.try_apply(layer, &msg, binary) {
                    Ok(draw) => {
                        if let (Some(received_at), Some(_)) = (native_received_at, relative) {
                            state.retain_navigation_layer(source, layer, &msg, received_at);
                        }
                        // A status: not drawn, but it may name the body model.
                        if !draw {
                            state.note_robot_model(entity, robot);
                            return None;
                        }
                    }
                    Err(()) => {
                        state.malformed += 1;
                        return None;
                    }
                }
            }
            // Only the session makes a `MODEL_REF` or `MODEL_DATA`; one from
            // the wire is counted, not drawn.
            let studio_own = msg.msg_type == MODEL_REF || msg.msg_type == MODEL_DATA;
            return (enabled && !studio_own).then(|| Visual {
                entity: entity.to_string(),
                msg,
                binary,
            });
        }
    };
    if !understood {
        state.malformed += 1;
    }
    None
}

fn push_log(state: &mut SessionState, data: LogData, timestamp: Option<f64>) {
    let mut metadata = data.metadata.unwrap_or_default();
    if let Some(port) = data.port {
        metadata.insert("port".to_string(), port);
    }
    if let Some(port_type) = data.port_type {
        metadata.insert("port_type".to_string(), port_type);
    }
    state.logs.push_back(LogEntry {
        level: LogLevel::from_str(&data.level),
        message: truncate(data.message, LOG_TEXT_CAP),
        node_id: data.node_id,
        timestamp: timestamp.unwrap_or(0.0),
        metadata,
    });
    while state.logs.len() > LOG_CAP {
        state.logs.pop_front();
    }
}

/// `text` cut to at most `max` bytes, on a character boundary, keeping no
/// more memory than it needs.
fn truncate(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.shrink_to_fit();
    }
    text
}

/// Adds the node if it is new and replaces its incoming edges with the ones
/// its inputs name (`source` = `node/output`).
fn add_node_definition(state: &mut SessionState, definition: NodeDefinition, at: Option<f64>) {
    if !state.nodes.iter().any(|node| node.id == definition.id) {
        state.nodes.push(GraphNode {
            id: definition.id.clone(),
            status: Default::default(),
            last_seen: at.unwrap_or(0.0),
        });
    }
    state.edges.retain(|edge| edge.to_node != definition.id);
    for input in definition.inputs {
        if let Some((from_node, from_port)) = input.source.split_once('/') {
            state.edges.push(GraphEdge {
                from_node: from_node.to_string(),
                from_port: from_port.to_string(),
                to_node: definition.id.clone(),
                to_port: input.name,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dviz_protocol::{binary_formats, serialize_message};
    use serde_json::{json, Value};

    fn message(msg_type: &str, data: Value, binary: Option<&[u8]>) -> Vec<u8> {
        let header = MvizMessage {
            msg_type: msg_type.to_string(),
            timestamp: Some(1.5),
            data,
            format: binary.map(|_| binary_formats::POINTS_XYZ_F32.to_string()),
            count: binary.map(|b| (b.len() / 12) as u32),
        };
        serialize_message(&header, binary)
    }

    fn log_line(n: usize) -> Vec<u8> {
        let data = json!({"level": "WARN", "message": format!("line {n}"), "node_id": "planner"});
        message("log", data, None)
    }

    fn points() -> Vec<u8> {
        let xyz: Vec<u8> = [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        message("points3d", Value::Null, Some(&xyz))
    }

    fn graph(nodes: &[&str], edges: &[(&str, &str, &str, &str)]) -> Vec<u8> {
        let nodes: Vec<Value> = nodes
            .iter()
            .map(|id| json!({"id": id, "status": "active", "last_seen": 2.0}))
            .collect();
        let edges: Vec<Value> = edges
            .iter()
            .map(|(from_node, from_port, to_node, to_port)| {
                json!({"from_node": from_node, "from_port": from_port,
                       "to_node": to_node, "to_port": to_port})
            })
            .collect();
        message(
            "graph_update",
            json!({"nodes": nodes, "edges": edges, "timestamp": 2.0}),
            None,
        )
    }

    fn calls(entries: &[(&str, &str)]) -> Vec<(String, String)> {
        entries
            .iter()
            .map(|(entity, kind)| (entity.to_string(), kind.to_string()))
            .collect()
    }

    struct FailingSink;

    impl Sink for FailingSink {
        fn log(&mut self, _: &str, _: &MvizMessage, _: Option<&[u8]>) -> Result<(), String> {
            Err("bad points".into())
        }

        fn clear(&mut self, _: &str) -> Result<(), String> {
            Err("cannot clear".into())
        }
    }

    #[test]
    fn log_goes_to_ring_and_is_capped() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        for n in 0..=LOG_CAP {
            route(&mut state, &mut sink, "dviz", "dviz/logs", &log_line(n));
        }
        assert_eq!(state.logs.len(), LOG_CAP);
        let oldest = state.logs.front().unwrap();
        assert_eq!(oldest.message, "line 1", "line 0 must have been pushed out");
        assert_eq!(oldest.level, LogLevel::Warn);
        assert_eq!(oldest.node_id, "planner");
        assert_eq!(oldest.timestamp, 1.5);
        assert_eq!(
            state.logs.back().unwrap().message,
            format!("line {LOG_CAP}")
        );
        assert!(sink.calls.is_empty());
        assert!(state.entities.is_empty());
        assert_eq!(state.received, LOG_CAP as u64 + 1);
        assert_eq!(state.malformed, 0);
    }

    #[test]
    fn points_reach_sink_and_register_entity() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        route(&mut state, &mut sink, "dviz", "dviz/world/lidar", &points());
        assert_eq!(sink.calls, calls(&[("world/lidar", "points3d")]));
        let lidar = &state.entities["world/lidar"];
        assert!(lidar.enabled);
        assert_eq!(lidar.count, 1);
        assert_eq!(lidar.msg_type, "points3d");
        assert_eq!(state.received, 1);
    }

    #[test]
    fn disabled_entity_skips_sink() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        route(&mut state, &mut sink, "dviz", "dviz/world/lidar", &points());
        state.set_entity_enabled("world/lidar", false);
        route(&mut state, &mut sink, "dviz", "dviz/world/lidar", &points());
        assert_eq!(sink.calls, calls(&[("world/lidar", "points3d")]));
        assert!(!state.entities["world/lidar"].enabled);
        assert_eq!(state.entities["world/lidar"].count, 2);
        state.set_entity_enabled("world/lidar", true);
        route(&mut state, &mut sink, "dviz", "dviz/world/lidar", &points());
        assert_eq!(sink.calls.len(), 2);
    }

    #[test]
    fn map_cloud_disabled_by_default() {
        for (topic, entity) in [
            ("dviz/tracer/map/cloud", "tracer/map/cloud"),
            ("dviz/map/cloud", "map/cloud"),
        ] {
            let mut state = SessionState::default();
            let mut sink = CountingSink::default();
            route(&mut state, &mut sink, "dviz", topic, &points());
            let info = &state.entities[entity];
            assert!(!info.enabled, "{entity} is on by default");
            assert_eq!(info.count, 1);
            assert!(sink.calls.is_empty(), "{entity} reached the sink");

            // Switched on, it is sent like any other entity.
            state.set_entity_enabled(entity, true);
            route(&mut state, &mut sink, "dviz", topic, &points());
            assert_eq!(sink.calls, calls(&[(entity, "points3d")]));
        }
        // The live cloud stays on.
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        route(
            &mut state,
            &mut sink,
            "dviz",
            "dviz/tracer/sensors/cloud",
            &points(),
        );
        assert!(state.entities["tracer/sensors/cloud"].enabled);
    }

    #[test]
    fn switching_off_clears_once_before_the_next_message() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        route(&mut state, &mut sink, "dviz", "dviz/world/lidar", &points());
        // Twice off is one switch-off; on and off again is another.
        state.set_entity_enabled("world/lidar", false);
        state.set_entity_enabled("world/lidar", false);
        assert!(sink.clears.is_empty(), "cleared before the next routing");
        route(&mut state, &mut sink, "dviz", "dviz/logs", &log_line(0));
        assert_eq!(sink.clears, ["world/lidar"]);
        route(&mut state, &mut sink, "dviz", "dviz/logs", &log_line(1));
        assert_eq!(sink.clears, ["world/lidar"], "cleared again");

        // Switching on clears nothing; the next message is sent again.
        state.set_entity_enabled("world/lidar", true);
        route(&mut state, &mut sink, "dviz", "dviz/world/lidar", &points());
        assert_eq!(sink.clears.len(), 1);
        assert_eq!(sink.calls.len(), 2);

        // A sink that fails to clear is counted like any other sink error.
        state.set_entity_enabled("world/lidar", false);
        route(
            &mut state,
            &mut FailingSink,
            "dviz",
            "dviz/logs",
            &log_line(2),
        );
        assert_eq!(state.sink_errors, 1);
    }

    const POSE: &str = "tracer/robot/pose";
    const MODEL: &str = "tracer/robot/pose/model";

    fn status(robot_model: Option<&str>) -> Vec<u8> {
        let data = json!({"loc_ok": true, "loc_reason": "", "armed": false, "estop": false,
                          "gate_reason": "", "robot_model": robot_model});
        message("status", data, None)
    }

    fn pose() -> Vec<u8> {
        message("transform3d", json!({"translation": [1.0, 2.0, 0.0]}), None)
    }

    /// How often the sink was given the body model at `entity`.
    fn models(sink: &CountingSink, entity: &str) -> usize {
        sink.calls
            .iter()
            .filter(|(e, kind)| e == entity && kind == "model_ref")
            .count()
    }

    #[test]
    fn model_relogged_after_pose_reenable() {
        fn send(state: &mut SessionState, sink: &mut CountingSink, topic: &str) {
            let payload = if topic.ends_with("status") {
                status(Some("tracer_mini"))
            } else {
                pose()
            };
            route(state, sink, "dviz", topic, &payload);
        }
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        let (status_topic, pose_topic) = ("dviz/tracer/nav/status", "dviz/tracer/robot/pose");
        send(&mut state, &mut sink, pose_topic);
        route(&mut state, &mut sink, "dviz", status_topic, &status(None));
        assert_eq!(models(&sink, MODEL), 0, "sent before a status named it");

        // With the first status that names it, below the pose, once.
        for _ in 0..3 {
            send(&mut state, &mut sink, status_topic);
        }
        assert_eq!(models(&sink, MODEL), 1);

        // Off: the pose is cleared (and the model with it), nothing is sent.
        state.set_entity_enabled(POSE, false);
        send(&mut state, &mut sink, status_topic);
        send(&mut state, &mut sink, pose_topic);
        assert_eq!(sink.clears, [POSE]);
        assert_eq!(models(&sink, MODEL), 1);

        // On again: sent again with the next routing, once.
        state.set_entity_enabled(POSE, true);
        send(&mut state, &mut sink, status_topic);
        send(&mut state, &mut sink, pose_topic);
        assert_eq!(models(&sink, MODEL), 2);

        // Off, on and off before the next routing: cleared, not sent.
        state.set_entity_enabled(POSE, false);
        state.set_entity_enabled(POSE, true);
        state.set_entity_enabled(POSE, false);
        send(&mut state, &mut sink, status_topic);
        assert_eq!(sink.clears, [POSE, POSE]);
        assert_eq!(models(&sink, MODEL), 2);

        // On twice: sent once.
        state.set_entity_enabled(POSE, true);
        state.set_entity_enabled(POSE, true);
        send(&mut state, &mut sink, pose_topic);
        send(&mut state, &mut sink, pose_topic);
        assert_eq!(models(&sink, MODEL), 3);

        // Another entity switched off and on does not send it.
        state.set_entity_enabled("tracer/nav/plan", false);
        state.set_entity_enabled("tracer/nav/plan", true);
        send(&mut state, &mut sink, pose_topic);
        assert_eq!(models(&sink, MODEL), 3);

        // `model_ref` is Studio's own message: one from the wire is not sent.
        let wire = message("model_ref", json!({"name": "tracer_mini"}), None);
        route(
            &mut state,
            &mut sink,
            "dviz",
            "dviz/tracer/robot/pose/model",
            &wire,
        );
        assert_eq!(models(&sink, MODEL), 3);
        assert_eq!(state.sink_errors, 0);
    }

    #[test]
    fn model_waits_until_the_pose_is_on() {
        // A robot without an id prefix: `nav/status` and `robot/pose`.
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        state.set_entity_enabled("robot/pose", false);
        let named = status(Some("tracer_mini"));
        route(&mut state, &mut sink, "dviz", "dviz/nav/status", &named);
        assert_eq!(models(&sink, "robot/pose/model"), 0, "sent while off");

        state.set_entity_enabled("robot/pose", true);
        route(&mut state, &mut sink, "dviz", "dviz/logs", &log_line(0));
        assert_eq!(models(&sink, "robot/pose/model"), 1);
        route(&mut state, &mut sink, "dviz", "dviz/nav/status", &named);
        assert_eq!(models(&sink, "robot/pose/model"), 1);

        // A new connection sends it again with the next status naming it.
        state.start_connection();
        route(&mut state, &mut sink, "dviz", "dviz/logs", &log_line(1));
        assert_eq!(models(&sink, "robot/pose/model"), 1);
        route(&mut state, &mut sink, "dviz", "dviz/nav/status", &named);
        assert_eq!(models(&sink, "robot/pose/model"), 2);
    }

    // ---- body models fetched from the bridge ------------------------------

    const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const STATUS_TOPIC: &str = "dviz/tracer/nav/status";

    /// A status that names the model `name` and gives its sha.
    fn status_sha(name: Option<&str>, sha: Option<&str>) -> Vec<u8> {
        let data = json!({"loc_ok": true, "loc_reason": "", "armed": false, "estop": false,
                          "gate_reason": "", "robot_model": name, "robot_model_sha256": sha});
        message("status", data, None)
    }

    fn fetched() -> FetchedModel {
        FetchedModel {
            bytes: Arc::new(vec![1, 2, 3, 4]),
            media_type: "model/stl".into(),
            color: [10, 20, 30, 255],
            pose: ([0.1, -0.2, 0.3], [0.0, 0.0, 1.5]),
        }
    }

    /// How often the sink was given the fetched body model at `entity`.
    fn fetched_models(sink: &CountingSink, entity: &str) -> usize {
        sink.calls
            .iter()
            .filter(|(e, kind)| e == entity && kind == MODEL_DATA)
            .count()
    }

    fn send_status(state: &mut SessionState, sink: &mut CountingSink, times: usize) {
        for _ in 0..times {
            route(
                state,
                sink,
                "dviz",
                STATUS_TOPIC,
                &status_sha(Some("tracer_mini"), Some(SHA)),
            );
        }
    }

    #[test]
    fn status_with_new_sha_fetches_once() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        send_status(&mut state, &mut sink, 5);
        let queries = state.take_model_queries();
        assert_eq!(queries.len(), 1, "{queries:?}");
        assert_eq!(queries[0].robot, "tracer");
        assert_eq!(queries[0].sha, SHA);
        // Nothing is drawn while the query runs, not even the embedded model.
        assert_eq!(models(&sink, MODEL) + fetched_models(&sink, MODEL), 0);

        // More statuses while it runs: no second query.
        send_status(&mut state, &mut sink, 5);
        assert!(state.take_model_queries().is_empty());

        // The reply: the model goes to the sink with the next routing, once.
        state.model_fetched(&queries[0], Some(fetched()));
        send_status(&mut state, &mut sink, 5);
        assert_eq!(fetched_models(&sink, MODEL), 1);
        assert_eq!(models(&sink, MODEL), 0, "the embedded model was drawn too");
        assert!(state.take_model_queries().is_empty());
        assert_eq!(state.sink_errors, 0);
    }

    #[test]
    fn model_data_carries_the_fetched_model() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        send_status(&mut state, &mut sink, 1);
        let query = state.take_model_queries().pop().expect("a query");
        state.model_fetched(&query, Some(fetched()));
        let model = fetched();
        assert_eq!(
            Vec::from(state.take_sink_actions()),
            [SinkAction::ModelData {
                entity: MODEL.into(),
                bytes: model.bytes,
                media_type: model.media_type,
                color: model.color,
                pose: model.pose,
            }]
        );
        // `model_data` is Studio's own message: one from the wire is not sent.
        let wire = message(
            "model_data",
            json!({"media_type": "model/stl"}),
            Some(&[0; 12]),
        );
        route(
            &mut state,
            &mut sink,
            "dviz",
            "dviz/tracer/robot/pose/model",
            &wire,
        );
        assert_eq!(fetched_models(&sink, MODEL), 0);
    }

    #[test]
    fn cached_sha_queues_model_without_query() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        send_status(&mut state, &mut sink, 1);
        let query = state.take_model_queries().pop().expect("a query");
        state.model_fetched(&query, Some(fetched()));
        send_status(&mut state, &mut sink, 1);
        assert_eq!(fetched_models(&sink, MODEL), 1);

        // A new connection: the cached model is drawn again, with no query.
        state.start_connection();
        send_status(&mut state, &mut sink, 3);
        assert!(state.take_model_queries().is_empty());
        assert_eq!(fetched_models(&sink, MODEL), 2);

        // A new viewer, or the pose switched off and on: the cached model again.
        state.queue_model();
        state.set_entity_enabled(POSE, false);
        state.set_entity_enabled(POSE, true);
        send_status(&mut state, &mut sink, 1);
        assert_eq!(fetched_models(&sink, MODEL), 3);
        assert_eq!(sink.clears, [POSE]);
        assert!(state.take_model_queries().is_empty());
    }

    #[test]
    fn old_bridge_uses_embedded_model() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        for _ in 0..3 {
            let old = status_sha(Some("tracer_mini"), None);
            route(&mut state, &mut sink, "dviz", STATUS_TOPIC, &old);
        }
        assert!(state.take_model_queries().is_empty());
        assert_eq!(models(&sink, MODEL), 1);
        assert_eq!(fetched_models(&sink, MODEL), 0);

        // A sha that is not 64 lowercase hex digits counts as none.
        for bad in ["abc", &SHA.to_uppercase(), &format!("{SHA}0"), "../x"] {
            let mut state = SessionState::default();
            let mut sink = CountingSink::default();
            let status = status_sha(Some("tracer_mini"), Some(bad));
            route(&mut state, &mut sink, "dviz", STATUS_TOPIC, &status);
            assert!(state.take_model_queries().is_empty(), "{bad} was fetched");
            assert_eq!(models(&sink, MODEL), 1, "{bad}");
        }

        // A robot without an id prefix has no model key: embedded model only.
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        let status = status_sha(Some("tracer_mini"), Some(SHA));
        route(&mut state, &mut sink, "dviz", "dviz/nav/status", &status);
        assert!(state.take_model_queries().is_empty());
        assert_eq!(models(&sink, "robot/pose/model"), 1);
    }

    #[test]
    fn model_query_timeout_retries_after_30s_once() {
        let start = Instant::now();
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        state.fake_now = Some(start);
        send_status(&mut state, &mut sink, 1);
        let query = state.take_model_queries().pop().expect("a query");

        // It times out 10 s later: the embedded model stands in, once.
        let failed = start + Duration::from_secs(10);
        state.fake_now = Some(failed);
        state.model_fetched(&query, None);
        send_status(&mut state, &mut sink, 3);
        assert_eq!(models(&sink, MODEL), 1);
        assert_eq!(fetched_models(&sink, MODEL), 0);

        // No query for 30 s after the failure, however many statuses come.
        for after in [0, 1_000, 15_000, 29_000, 29_999] {
            state.fake_now = Some(failed + Duration::from_millis(after));
            send_status(&mut state, &mut sink, 5);
            assert!(
                state.take_model_queries().is_empty(),
                "queried {after} ms after"
            );
        }

        // At 30 s: one query, also with many statuses; none more while it runs.
        state.fake_now = Some(failed + MODEL_RETRY);
        send_status(&mut state, &mut sink, 5);
        let retries = state.take_model_queries();
        assert_eq!(retries.len(), 1, "{retries:?}");
        state.fake_now = Some(failed + MODEL_RETRY + Duration::from_secs(5));
        send_status(&mut state, &mut sink, 5);
        assert!(state.take_model_queries().is_empty());

        // Its reply replaces the embedded model.
        state.model_fetched(&retries[0], Some(fetched()));
        send_status(&mut state, &mut sink, 1);
        assert_eq!(fetched_models(&sink, MODEL), 1);
        assert_eq!(models(&sink, MODEL), 1);

        // Without a name nothing stands in for a failed query.
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        let nameless = status_sha(None, Some(SHA));
        route(&mut state, &mut sink, "dviz", STATUS_TOPIC, &nameless);
        let query = state.take_model_queries().pop().expect("a query");
        state.model_fetched(&query, None);
        route(&mut state, &mut sink, "dviz", STATUS_TOPIC, &nameless);
        assert!(sink.calls.is_empty(), "{:?}", sink.calls);
    }

    /// A new connection during the back-off draws the embedded model at once
    /// and asks again only once the 30 s are over.
    #[test]
    fn reconnect_during_back_off_draws_the_embedded_model() {
        let start = Instant::now();
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        state.fake_now = Some(start);
        send_status(&mut state, &mut sink, 1);
        let query = state.take_model_queries().pop().expect("a query");
        assert_eq!(state.model_fetched(&query, None), QueryEnd::Failed);
        send_status(&mut state, &mut sink, 1);
        assert_eq!(models(&sink, MODEL), 1);

        state.start_connection();
        state.fake_now = Some(start + Duration::from_secs(5));
        send_status(&mut state, &mut sink, 3);
        assert_eq!(models(&sink, MODEL), 2, "nothing drawn during the back-off");
        assert!(state.take_model_queries().is_empty());
        state.fake_now = Some(start + MODEL_RETRY - Duration::from_millis(1));
        send_status(&mut state, &mut sink, 3);
        assert!(state.take_model_queries().is_empty());
        assert_eq!(models(&sink, MODEL), 2, "the embedded model sent again");

        state.fake_now = Some(start + MODEL_RETRY);
        send_status(&mut state, &mut sink, 3);
        let retry = state.take_model_queries();
        assert_eq!(retry.len(), 1, "{retry:?}");
        assert_eq!(
            state.model_fetched(&retry[0], Some(fetched())),
            QueryEnd::Fetched
        );
        send_status(&mut state, &mut sink, 1);
        assert_eq!(fetched_models(&sink, MODEL), 1);

        // Without a name nothing stands in, after a reconnect either.
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        state.fake_now = Some(start);
        let nameless = status_sha(None, Some(SHA));
        route(&mut state, &mut sink, "dviz", STATUS_TOPIC, &nameless);
        let query = state.take_model_queries().pop().expect("a query");
        state.model_fetched(&query, None);
        state.start_connection();
        state.fake_now = Some(start + Duration::from_secs(5));
        route(&mut state, &mut sink, "dviz", STATUS_TOPIC, &nameless);
        assert!(sink.calls.is_empty(), "{:?}", sink.calls);
        assert!(state.take_model_queries().is_empty());
    }

    /// A query cut off by a reconnect has not failed: the new connection
    /// asks again at once. Only one query per sha runs at a time.
    #[test]
    fn reconnect_during_a_query_asks_again_once_it_ends() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        send_status(&mut state, &mut sink, 1);
        let first = state.take_model_queries().pop().expect("a query");

        state.start_connection();
        send_status(&mut state, &mut sink, 3);
        assert!(
            state.take_model_queries().is_empty(),
            "a second query while the first runs"
        );
        // The old session closed under the first query.
        assert_eq!(state.model_fetched(&first, None), QueryEnd::Cancelled);
        assert_eq!(models(&sink, MODEL), 0, "fell back for a cut-off query");
        send_status(&mut state, &mut sink, 3);
        assert_eq!(state.take_model_queries().len(), 1);

        // A query queued but never issued (the receiver stopped first) is
        // released by the next connection.
        state.start_connection();
        send_status(&mut state, &mut sink, 1);
        assert_eq!(state.take_model_queries().len(), 0, "the second still runs");
        let mut state = SessionState::default();
        send_status(&mut state, &mut sink, 1);
        state.start_connection();
        send_status(&mut state, &mut sink, 1);
        assert_eq!(state.take_model_queries().len(), 1);
    }

    #[test]
    fn model_cache_is_bounded() {
        let mut state = SessionState::default();
        let sha = |n: usize| format!("{n:064x}");
        for n in 0..MODEL_CACHE_MAX + 2 {
            let query = ModelQuery {
                robot: "tracer".into(),
                sha: sha(n),
                epoch: 0,
            };
            state.model_fetched(&query, Some(fetched()));
        }
        assert!(!state.models.contains(&sha(0)));
        assert!(!state.models.contains(&sha(1)));
        assert!((2..MODEL_CACHE_MAX + 2).all(|n| state.models.contains(&sha(n))));
    }

    fn robots(state: &SessionState) -> Vec<&str> {
        state.robots.iter().map(String::as_str).collect()
    }

    #[test]
    fn robots_from_status_topics() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        let mut send = |state: &mut SessionState, topic: &str, payload: &[u8]| {
            route(state, &mut sink, "dviz", topic, payload);
        };
        send(&mut state, "dviz/tracer/nav/status", &status(None));
        assert_eq!(robots(&state), ["tracer"]);

        // Only `<prefix>/<one id segment>/nav/status` names a robot.
        let id64 = "r".repeat(64);
        let id65 = "r".repeat(65);
        for topic in [
            "dviz/tracer_sim/robot/pose".to_string(),
            "dviz/a/b/nav/status".into(),
            "dviz/nav/status".into(),
            "dviz//nav/status".into(),
            "dviz/tr.acer/nav/status".into(),
            "dviz/tr acer/nav/status".into(),
            format!("dviz/{id65}/nav/status"),
            "other/tracer2/nav/status".into(),
            "dvizz/tracer2/nav/status".into(),
            "dviz/tracer2/nav/status/x".into(),
        ] {
            send(&mut state, &topic, &status(None));
            assert_eq!(robots(&state), ["tracer"], "{topic} named a robot");
        }

        // Any payload on the topic counts, so an E-STOP also reaches a robot
        // whose status cannot be read here; ids are kept once, sorted.
        send(&mut state, "dviz/tracer_sim/nav/status", b"{not json");
        send(&mut state, "dviz/A-1/nav/status", &status(None));
        send(
            &mut state,
            &format!("dviz/{id64}/nav/status"),
            &status(None),
        );
        send(&mut state, "dviz/tracer/nav/status", &status(None));
        assert_eq!(robots(&state), ["A-1", &id64, "tracer", "tracer_sim"]);
    }

    #[test]
    fn robots_are_capped() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        for n in 0..ROBOTS_MAX + 5 {
            let topic = format!("dviz/robot{n:03}/nav/status");
            route(&mut state, &mut sink, "dviz", &topic, &status(None));
        }
        assert_eq!(state.robots.len(), ROBOTS_MAX);
        assert!(state.robots.contains("robot000"));
        assert!(!state.robots.contains(&format!("robot{ROBOTS_MAX:03}")));
    }

    #[test]
    fn robots_cleared_on_reconnect() {
        let mut state = SessionState::default();
        assert!(state.robots.is_empty());
        let mut sink = CountingSink::default();
        route(
            &mut state,
            &mut sink,
            "dviz",
            "dviz/tracer/nav/status",
            &status(None),
        );
        assert_eq!(robots(&state), ["tracer"]);
        state.start_connection();
        assert!(state.robots.is_empty(), "{:?}", state.robots);
    }

    /// The roots a switch to other options clears: each entity's first
    /// segment, and robots known only from a status this Studio could not
    /// read; queued once each.
    #[test]
    fn roots_of_entities_and_robots() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        let mut send = |state: &mut SessionState, topic: &str, payload: &[u8]| {
            route(state, &mut sink, "dviz", topic, payload);
        };
        send(&mut state, "dviz/tracer/nav/status", &status(None));
        send(&mut state, "dviz/world/lidar", &points());
        send(&mut state, "dviz/ghost/nav/status", b"{not json");
        send(&mut state, "dviz/logs", &log_line(1));
        assert_eq!(robots(&state), ["ghost", "tracer"]);
        assert!(!state.entities.keys().any(|e| e.starts_with("ghost")));
        let roots: Vec<String> = state.roots().into_iter().collect();
        assert_eq!(roots, ["ghost", "tracer", "world"]);
        for root in roots.iter().chain(&roots) {
            state.queue_clear(root);
        }
        let queued: Vec<SinkAction> = state.take_sink_actions().into();
        assert_eq!(
            queued,
            roots
                .iter()
                .map(|root| SinkAction::Clear(root.clone()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn malformed_and_unknown_messages_are_counted_not_fatal() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        route(
            &mut state,
            &mut sink,
            "dviz",
            "dviz/world/lidar",
            b"{not json",
        );
        assert_eq!(state.malformed, 1);
        assert!(state.entities.is_empty());
        assert!(sink.calls.is_empty());

        let unknown = message("foo", json!({"anything": 1}), None);
        route(&mut state, &mut sink, "dviz", "dviz/world/thing", &unknown);
        assert_eq!(state.malformed, 1);
        assert_eq!(state.entities["world/thing"].msg_type, "foo");
        assert_eq!(state.entities["world/thing"].count, 1);
        assert_eq!(sink.calls, calls(&[("world/thing", "foo")]));

        let log_without_fields = message("log", json!({"level": "INFO"}), None);
        route(
            &mut state,
            &mut sink,
            "dviz",
            "dviz/logs",
            &log_without_fields,
        );
        assert_eq!(state.malformed, 2);
        assert!(state.logs.is_empty());
        assert_eq!(state.received, 3);
    }

    #[test]
    fn sink_error_counts_separately() {
        let mut state = SessionState::default();
        route(
            &mut state,
            &mut FailingSink,
            "dviz",
            "dviz/world/lidar",
            &points(),
        );
        assert_eq!(state.sink_errors, 1);
        assert_eq!(state.malformed, 0, "the payload itself was fine");
        assert_eq!(state.entities["world/lidar"].count, 1);
    }

    #[test]
    fn long_log_text_is_truncated() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        let mut store = |text: &str| {
            let data = json!({"level": "INFO", "message": text, "node_id": "planner"});
            route(
                &mut state,
                &mut sink,
                "dviz",
                "dviz/logs",
                &message("log", data, None),
            );
            state.logs.back().unwrap().message.clone()
        };

        let long = "x".repeat(5000);
        let kept = store(&long);
        assert!(kept.len() <= LOG_TEXT_CAP, "{} bytes kept", kept.len());
        assert_eq!(kept, long[..LOG_TEXT_CAP]);

        // Cut on a character boundary: multi-byte text does not panic.
        let wide = "点".repeat(5000);
        let kept = store(&wide);
        assert!(kept.len() <= LOG_TEXT_CAP, "{} bytes kept", kept.len());
        assert!(kept.len() > LOG_TEXT_CAP - '点'.len_utf8());
        assert!(wide.starts_with(&kept));

        assert_eq!(store("short"), "short");
    }

    #[test]
    fn graph_update_replaces_nodes_and_edges() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        let first = graph(
            &["camera", "planner"],
            &[("camera", "image", "planner", "frame")],
        );
        route(&mut state, &mut sink, "dviz", "dviz/graph", &first);
        let ids: Vec<&str> = state.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["camera", "planner"]);
        assert_eq!(state.edges.len(), 1);
        assert_eq!(state.edges[0].from_node, "camera");
        assert_eq!(state.edges[0].to_port, "frame");

        route(
            &mut state,
            &mut sink,
            "dviz",
            "dviz/graph",
            &graph(&["lidar"], &[]),
        );
        let ids: Vec<&str> = state.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["lidar"]);
        assert!(state.edges.is_empty());
        assert!(sink.calls.is_empty());
        assert!(state.entities.is_empty());
    }

    #[test]
    fn node_definition_adds_node_and_its_input_edges() {
        let mut state = SessionState::default();
        let mut sink = CountingSink::default();
        let definition = |inputs: Value| {
            message(
                "node_definition",
                json!({"id": "planner", "inputs": inputs, "outputs": []}),
                None,
            )
        };
        let first = definition(json!([
            {"name": "frame", "source": "camera/image"},
            {"name": "tick", "source": "timer"}
        ]));
        route(&mut state, &mut sink, "dviz", "dviz/nodes/planner", &first);
        assert_eq!(state.nodes.len(), 1);
        assert_eq!(state.nodes[0].id, "planner");
        assert_eq!(
            state.edges.len(),
            1,
            "a source without an output port has no edge"
        );
        let edge = &state.edges[0];
        assert_eq!(
            (
                &*edge.from_node,
                &*edge.from_port,
                &*edge.to_node,
                &*edge.to_port
            ),
            ("camera", "image", "planner", "frame")
        );

        let second = definition(json!([{"name": "scan", "source": "lidar/points"}]));
        route(&mut state, &mut sink, "dviz", "dviz/nodes/planner", &second);
        assert_eq!(state.nodes.len(), 1, "the node is not added twice");
        assert_eq!(
            state.edges.len(),
            1,
            "the node's old input edges are replaced"
        );
        assert_eq!(state.edges[0].from_node, "lidar");
        assert!(sink.calls.is_empty());
    }
}

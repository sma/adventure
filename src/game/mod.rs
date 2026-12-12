//! The running game: definitions + state + runtime (non-saved) data, simulation per tick.
//! Long-running actions (walk, say, wait, play) return an [`OpId`] that completes later;
//! the script layer turns these into promises.

mod interact;
mod render;

pub use interact::{Click, PendingAction, Sentence};
pub use render::{ActorLook, StageView};

use crate::app::{SCREEN_H, SCREEN_W, STAGE_H};
use crate::assets::Assets;
use crate::costume::FrameEvent;
use crate::log::Msg;
use crate::path::WalkMesh;
use crate::room::RoomData;
use crate::world::{Defs, Dir, World, object_key};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub type OpId = u64;

pub const DT: f32 = 1.0 / 60.0;

/// Something the player (or a script) can point at.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// Object in the current room (room-local id).
    Object(String),
    Actor(String),
    Item(String),
}

impl Target {
    pub fn id(&self) -> &str {
        match self {
            Target::Object(s) | Target::Actor(s) | Target::Item(s) => s,
        }
    }
    pub fn kind(&self) -> &'static str {
        match self {
            Target::Object(_) => "object",
            Target::Actor(_) => "actor",
            Target::Item(_) => "item",
        }
    }
}

/// Things the scripts (or, without scripts, the engine defaults) react to, in order.
#[derive(Clone, Debug)]
pub enum GameEvent {
    /// The actor arrived at the target: run the verb's handler.
    Action {
        actor: String,
        verb: String,
        target: Target,
        item: Option<Target>,
    },
    RoomEntered {
        room: String,
        from: Option<String>,
    },
}

/// Sounds for the audio system, placed by stage position.
#[derive(Clone, Debug)]
pub enum SoundEvent {
    Play {
        id: String,
        pos: Option<(f32, f32)>,
        volume: f32,
        /// What `stopSound` stops it by: the op `sound()` returned.
        handle: Option<OpId>,
        /// The handle op completes when the sound has finished (`sound(id, { wait: true })`).
        wait: bool,
    },
    Stop(OpId),
    Footstep {
        actor: String,
        pos: (f32, f32),
        volume: f32,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Talk {
    pub lines: Vec<String>,
    pub index: usize,
    pub remaining: f32,
    pub op: Option<OpId>,
    /// Syllable timer for babble sounds.
    pub babble: f32,
}

#[derive(Clone, Debug)]
pub struct PlayAnim {
    pub name: String,
    pub t: f32,
    pub op: Option<OpId>,
    /// Keep the last frame when done (instead of returning to standing).
    pub hold: bool,
    pub done: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ActorRt {
    pub path: Vec<(f32, f32)>,
    pub walk_op: Option<OpId>,
    /// Facing to apply when the walk ends.
    pub face_after: Option<Dir>,
    pub moving: bool,
    pub anim: Option<PlayAnim>,
    /// Clock for walk/stand/talk animations (s).
    pub t: f32,
    pub last_frame: Option<(String, usize)>,
    pub bob_step: f32,
    pub talk: Option<Talk>,
    pub follow_timer: f32,
    /// Seconds until a follower appears after a room change.
    pub appear_delay: f32,
}

impl ActorRt {
    /// The animation shown now and its clock: a played one, else walking, talking or standing
    /// (`idle` replaces the standing animation).
    pub fn current_anim(&self, idle: Option<&str>) -> (String, f32) {
        match &self.anim {
            Some(a) if !a.done || a.hold => (a.name.clone(), a.t),
            _ if self.moving => ("walk".into(), self.t),
            _ if self.talk.is_some() => ("talk".into(), self.t),
            _ => (idle.unwrap_or("stand").into(), self.t),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Camera {
    pub x: f32,
    pub y: f32,
    /// Actor to follow (None = free).
    pub follow: Option<String>,
    pub pan: Option<(f32, OpId)>,
    /// Scrolls smoothly to the followed actor instead of jumping (after a switch of heroes).
    pub glide: bool,
    /// Size of the stage the camera shows.
    pub view: (f32, f32),
}

impl Default for Camera {
    fn default() -> Self {
        Camera {
            x: 0.0,
            y: 0.0,
            follow: None,
            pan: None,
            glide: false,
            view: (SCREEN_W as f32, STAGE_H as f32),
        }
    }
}

#[derive(Default)]
pub struct Runtime {
    pub actors: HashMap<String, ActorRt>,
    pub camera: Camera,
    /// Object animation clocks keyed "room.object" (reset on state change).
    pub obj_anim: HashMap<String, f32>,
    /// Centered message without speaker.
    pub message: Option<Talk>,
    pub waits: Vec<(f32, OpId)>,
    pub sentence: Sentence,
    pub pending: Option<PendingAction>,
    /// Actors whose verb handler is running (input locked for them).
    pub busy: HashSet<String>,
    /// Cutscene nesting depth; > 0 locks input.
    pub cutscene: u32,
    /// Cutscene being skipped: everything completes immediately.
    pub skipping: bool,
    pub paused: bool,
    /// Scripts waiting for animation events (`untilEvent`).
    pub event_waits: Vec<EventWait>,
    /// Choice list shown instead of verbs and inventory (`choose()` / dialogs).
    pub choice: Option<Choice>,
    /// Dialog nesting depth (`dialog.run`); > 0 keeps the dialog panel in place of verbs and inventory
    /// between two choices, while the conversation plays.
    pub dialog: u32,
    /// Text window (`showText`).
    pub text_window: Option<TextWindow>,
    /// Headless: speech lines end after one tick.
    pub fast_talk: bool,
    /// Draw a translucent dark backdrop behind spoken lines for contrast.
    pub speech_bg: bool,
    /// Scrolling end credits (`credits()`).
    pub credits: Option<Credits>,
    /// Crossfade time (s) for the next change of music or ambience (`music(id, { fade })`).
    pub music_fade: Option<f32>,
    pub ambience_fade: Option<f32>,
}

impl Runtime {
    /// Forgets what the scripts were in the middle of (after their tasks were cancelled): input locks,
    /// cutscenes, dialogs, choices, text windows, the pending action and waits for animation events.
    /// Walks, speech and animations go on.
    pub fn cancel_script_state(&mut self) {
        self.busy.clear();
        self.cutscene = 0;
        self.dialog = 0;
        self.skipping = false;
        self.choice = None;
        self.text_window = None;
        self.pending = None;
        self.event_waits.clear();
    }

    /// Everything back to the start (a new world was loaded); only the pause, fast talk and speech
    /// backdrop settings stay. The camera follows nobody until it is told to.
    pub fn reset(&mut self) {
        *self = Runtime {
            paused: self.paused,
            fast_talk: self.fast_talk,
            speech_bg: self.speech_bg,
            ..Default::default()
        };
    }
}

/// An op that completes when an actor's animation reaches a frame with the named event.
#[derive(Clone, Debug)]
pub struct EventWait {
    pub actor: String,
    pub name: String,
    pub op: OpId,
}

/// A window with a text over the stage (`showText`); the op completes when it is closed.
#[derive(Clone, Debug)]
pub struct TextWindow {
    pub title: String,
    pub text: String,
    pub op: OpId,
}

/// End credits scrolling up over a black screen.
#[derive(Clone, Debug)]
pub struct Credits {
    pub lines: Vec<String>,
    /// Scrolled distance in px.
    pub y: f32,
    pub op: OpId,
}

/// Credit line spacing and scroll speed.
pub const CREDITS_LINE_H: f32 = 12.0;
pub const CREDITS_SPEED: f32 = 20.0;

#[derive(Clone, Debug)]
pub struct Choice {
    pub options: Vec<String>,
    /// Indices already chosen once (drawn dimmed).
    pub used: Vec<usize>,
    pub op: OpId,
}

pub struct Game {
    pub defs: Defs,
    pub world: World,
    pub rooms: HashMap<String, RoomData>,
    meshes: HashMap<String, WalkMesh>,
    pub rt: Runtime,
    pub events: Vec<GameEvent>,
    pub sounds: Vec<SoundEvent>,
    pub completed: Vec<(OpId, Value)>,
    next_op: OpId,
    pub game_dir: PathBuf,
    /// Lines for the console.
    pub messages: Vec<Msg>,
    /// Sound ids played since the last `t.sounds()` (tests).
    pub sound_log: Vec<String>,
    /// Screenshots requested by tests.
    pub shots: Vec<String>,
    /// Result of a running headless test.
    pub test_result: Option<(bool, String)>,
    pub test_failures: Vec<String>,
    /// Test steps to play through the UI (`t.do`), done by the engine with access to the assets.
    pub player_steps: Vec<PlayerStep>,
    /// Outcome of the last step: `Ok` or why a player could not do it.
    pub player_result: Option<Result<(), String>>,
}

/// `t.do(verb, target, item)` as the active hero.
#[derive(Clone, Debug)]
pub struct PlayerStep {
    pub actor: String,
    pub verb: String,
    pub target: Target,
    pub item: Option<Target>,
}

impl Game {
    pub fn new(defs: Defs, world: World, game_dir: &Path) -> Game {
        let mut g = Game {
            defs,
            world,
            rooms: HashMap::new(),
            meshes: HashMap::new(),
            rt: Runtime::default(),
            events: Vec::new(),
            sounds: Vec::new(),
            completed: Vec::new(),
            next_op: 1,
            game_dir: game_dir.to_path_buf(),
            messages: Vec::new(),
            sound_log: Vec::new(),
            shots: Vec::new(),
            test_result: None,
            test_failures: Vec::new(),
            player_steps: Vec::new(),
            player_result: None,
        };
        g.rt.camera.follow = Some(g.world.active_actor.clone());
        g
    }

    /// Replaces definitions after a script reload; state stays.
    pub fn set_defs(&mut self, defs: Defs) {
        self.defs = defs;
        for a in self.defs.actors.iter().map(|a| a.id.clone()).collect::<Vec<_>>() {
            if !self.world.actors.contains_key(&a) {
                self.world.ensure_actor(&self.defs, &a);
            }
        }
    }

    // ----- ops ---------------------------------------------------------------

    pub fn new_op(&mut self) -> OpId {
        self.next_op += 1;
        self.next_op
    }

    /// Resolves an op with `v` (`None`: nobody waits, nothing to do).
    pub fn complete(&mut self, op: impl Into<Option<OpId>>, v: Value) {
        if let Some(op) = op.into() {
            self.completed.push((op, v));
        }
    }

    /// Resolves an op with `null`.
    pub fn done(&mut self, op: impl Into<Option<OpId>>) {
        self.complete(op, Value::Null);
    }

    /// A new op that is finished already (skipped cutscenes, actions that take no time).
    pub fn done_op(&mut self) -> OpId {
        let op = self.new_op();
        self.done(op);
        op
    }

    pub fn take_completed(&mut self) -> Vec<(OpId, Value)> {
        std::mem::take(&mut self.completed)
    }

    /// A plain console line.
    pub fn log(&mut self, s: impl Into<String>) {
        self.messages.push(Msg::info(s));
    }

    pub fn warn(&mut self, s: impl Into<String>) {
        self.messages.push(Msg::warning(s));
    }

    pub fn error(&mut self, s: impl Into<String>) {
        self.messages.push(Msg::error(s));
    }

    // ----- rooms -------------------------------------------------------------

    pub fn room_data(&mut self, room: &str) -> &RoomData {
        if !self.rooms.contains_key(room) {
            let path = self.room_path(room);
            let data = if crate::vfs::exists(&path) {
                match RoomData::load(&path) {
                    Ok(d) => d,
                    Err(e) => {
                        self.error(format!("{e:#}"));
                        RoomData::default()
                    }
                }
            } else {
                RoomData::default()
            };
            self.rooms.insert(room.to_string(), data);
        }
        &self.rooms[room]
    }

    pub fn room_path(&self, room: &str) -> PathBuf {
        self.game_dir.join("rooms").join(format!("{room}.room.json"))
    }

    /// Reloads geometry from disk (hot reload) and fixes actors standing outside.
    pub fn reload_room(&mut self, room: &str) {
        self.rooms.remove(room);
        self.meshes.remove(room);
        self.room_data(room);
        self.snap_actors_into_mesh(room);
    }

    pub fn set_room_data(&mut self, room: &str, data: RoomData) {
        self.rooms.insert(room.to_string(), data);
        self.meshes.remove(room);
    }

    pub fn mesh(&mut self, room: &str) -> &WalkMesh {
        if !self.meshes.contains_key(room) {
            let enabled = self.world.rooms.get(room).map(|r| r.walk_areas.clone()).unwrap_or_default();
            let mut areas = self.room_data(room).walk_areas.clone();
            for a in &mut areas {
                if let Some(e) = enabled.get(&a.id) {
                    a.enabled = *e;
                }
            }
            self.meshes.insert(room.to_string(), WalkMesh::new(&areas));
        }
        &self.meshes[room]
    }

    pub fn set_walk_area_enabled(&mut self, room: &str, area: &str, on: bool) {
        self.world.rooms.entry(room.to_string()).or_default().walk_areas.insert(area.to_string(), on);
        self.meshes.remove(room);
    }

    fn snap_actors_into_mesh(&mut self, room: &str) {
        let ids: Vec<String> = self
            .world
            .actors
            .iter()
            .filter(|(_, a)| a.room.as_deref() == Some(room))
            .map(|(k, _)| k.clone())
            .collect();
        for id in ids {
            let pos = self.world.actors[&id].pos;
            let mesh = self.mesh(room);
            if mesh.is_empty() || mesh.contains(pos.0, pos.1) {
                continue;
            }
            let p = mesh.nearest(pos.0, pos.1);
            self.world.actor_mut(&id).pos = p;
            if let Some(rt) = self.rt.actors.get_mut(&id) {
                rt.path.clear();
            }
        }
    }

    /// Spawn point position/facing in a room.
    pub fn spawn(&mut self, room: &str, spawn: &str) -> Option<((f32, f32), Dir)> {
        self.room_data(room).spawns.get(spawn).map(|s| ((s.pos.0 as f32, s.pos.1 as f32), s.face))
    }

    /// Changes the shown room, moving the active actor (and followers) to `spawn`.
    pub fn enter_room(&mut self, room: &str, spawn: Option<&str>) {
        let from = self.world.room.clone();
        self.world.room = room.to_string();
        self.room_data(room);
        let active = self.world.active_actor.clone();
        let mut at = None;
        if let Some(s) = spawn {
            at = self.spawn(room, s);
            if at.is_none() {
                self.warn(format!("room {room} has no spawn point '{s}'"));
            }
        }
        if !active.is_empty() {
            let cur_room = self.world.actor(&active).and_then(|a| a.room.clone());
            if let Some((p, face)) = at {
                self.place_actor(&active, room, p, Some(face));
            } else if cur_room.as_deref() != Some(room) {
                let p = self.default_entry(room);
                self.place_actor(&active, room, p, None);
            }
            // followers
            let leader_pos = self.world.actors[&active].pos;
            let face = self.world.actors[&active].facing;
            let followers: Vec<String> = self
                .world
                .party
                .iter()
                .filter(|p| **p != active && self.world.actor(p).is_some_and(|a| a.follows))
                .cloned()
                .collect();
            for (i, f) in followers.iter().enumerate() {
                let was_here = self.world.actor(f).and_then(|a| a.room.clone()).as_deref() == Some(room);
                if was_here && from == room {
                    continue;
                }
                let off = if face == Dir::Left { 14.0 } else { -14.0 } * (i as f32 + 1.0);
                let target = {
                    let mesh = self.mesh(room);
                    mesh.nearest(leader_pos.0 + off, leader_pos.1 + 2.0 * i as f32)
                };
                self.place_actor(f, room, leader_pos, Some(face));
                let rt = self.rt.actors.entry(f.clone()).or_default();
                rt.appear_delay = 0.35 + 0.35 * i as f32;
                self.walk(f, target, None, None);
            }
        }
        self.world.rooms.entry(room.to_string()).or_default().visited = true;
        if let Some(r) = self.defs.room(room) {
            if r.music.is_some() {
                self.world.audio.music = r.music.clone();
            }
            // ambience belongs to the room; music keeps playing unless the room names a track
            self.world.audio.ambience = r.ambience.clone();
        }
        self.rt.camera.follow = Some(active);
        self.snap_camera();
        self.rt.sentence = Sentence::default();
        self.rt.pending = None;
        self.events.push(GameEvent::RoomEntered {
            room: room.to_string(),
            from: if from.is_empty() || from == room { None } else { Some(from) },
        });
    }

    fn default_entry(&mut self, room: &str) -> (f32, f32) {
        if let Some((p, _)) = self.spawn(room, "start") {
            return p;
        }
        let (w, h) = self.room_data(room).size;
        let mesh = self.mesh(room);
        mesh.nearest(w as f32 / 2.0, h as f32 - 8.0)
    }

    pub fn place_actor(&mut self, id: &str, room: &str, pos: (f32, f32), face: Option<Dir>) {
        self.world.ensure_actor(&self.defs, id);
        let a = self.world.actor_mut(id);
        a.room = Some(room.to_string());
        a.pos = pos;
        if let Some(f) = face {
            a.facing = f;
        }
        self.stop_actor(id);
    }

    pub fn remove_actor(&mut self, id: &str) {
        if let Some(a) = self.world.actors.get_mut(id) {
            a.room = None;
        }
        self.stop_actor(id);
        let talk = self.rt.actors.get_mut(id).and_then(|rt| rt.talk.take());
        self.done(talk.and_then(|t| t.op));
    }

    // ----- actors: walking, talking, animations ----------------------------

    /// Walks an actor to a room point. Returns the op (completes with true when arrived).
    pub fn walk_actor(&mut self, id: &str, to: (f32, f32), face: Option<Dir>) -> OpId {
        let op = self.new_op();
        self.walk(id, to, face, Some(op));
        op
    }

    /// Starts a walk; `op` (if any) completes with true when arrived, false when cancelled.
    fn walk(&mut self, id: &str, to: (f32, f32), face: Option<Dir>, op: Option<OpId>) {
        let Some(room) = self.world.actor(id).and_then(|a| a.room.clone()) else {
            self.complete(op, Value::Bool(false));
            return;
        };
        let from = self.world.actors[id].pos;
        let path = {
            let mesh = self.mesh(&room);
            if mesh.is_empty() { vec![to] } else { mesh.find_path(from, to) }
        };
        let old = self.rt.actors.get_mut(id).and_then(|rt| rt.walk_op.take());
        self.complete(old, Value::Bool(false));
        let skipping = self.rt.skipping;
        let rt = self.rt.actors.entry(id.to_string()).or_default();
        rt.face_after = face;
        if path.is_empty() || skipping {
            rt.path.clear();
            rt.moving = false;
            let a = self.world.actor_mut(id);
            if let Some(&end) = path.last() {
                a.pos = end;
            }
            if let Some(f) = face {
                a.facing = f;
            }
            self.complete(op, Value::Bool(true));
        } else {
            rt.path = path;
            rt.walk_op = op;
            if !rt.moving {
                rt.t = 0.0;
            }
            rt.moving = true;
        }
    }

    /// Stops a walk; whoever waits for it gets false.
    pub fn stop_actor(&mut self, id: &str) {
        let Some(rt) = self.rt.actors.get_mut(id) else { return };
        rt.path.clear();
        rt.moving = false;
        let op = rt.walk_op.take();
        self.complete(op, Value::Bool(false));
    }

    /// Starts speech. Returns an op that completes when all lines are done.
    pub fn say(&mut self, id: Option<&str>, lines: Vec<String>) -> OpId {
        let op = self.new_op();
        self.talk(id, lines, Some(op));
        op
    }

    /// Starts speech of an actor (or a message without speaker); `op` (if any) completes at the end.
    fn talk(&mut self, id: Option<&str>, lines: Vec<String>, op: Option<OpId>) {
        let lines: Vec<String> = lines.into_iter().filter(|l| !l.trim().is_empty()).collect();
        if lines.is_empty() || self.rt.skipping {
            self.done(op);
            return;
        }
        let first = line_time(self.talk_speed(), &lines[0]);
        let talk = Talk { lines, index: 0, remaining: first, op, babble: 0.0 };
        let old = match id {
            Some(id) => self.rt.actors.entry(id.to_string()).or_default().talk.replace(talk),
            None => self.rt.message.replace(talk),
        };
        self.done(old.and_then(|t| t.op));
    }

    /// Seconds per character of speech; `None` in headless tests, where every line takes a tick.
    fn talk_speed(&self) -> Option<f32> {
        (!self.rt.fast_talk).then_some(self.defs.game.talk_speed)
    }

    /// Ends the current line of every speaker (left click / '.').
    pub fn skip_line(&mut self) {
        for rt in self.rt.actors.values_mut() {
            if let Some(t) = rt.talk.as_mut() {
                t.remaining = 0.0;
            }
        }
        if let Some(t) = self.rt.message.as_mut() {
            t.remaining = 0.0;
        }
    }

    pub fn anyone_talking(&self) -> bool {
        self.rt.message.is_some() || self.rt.actors.values().any(|a| a.talk.is_some())
    }

    /// Plays an animation once; the op completes after one pass. With `hold` it stays afterwards: on its
    /// last frame, or looping if the costume loops it, until `stop_anim`.
    pub fn play(&mut self, id: &str, anim: &str, hold: bool) -> OpId {
        if self.rt.skipping {
            let rt = self.rt.actors.entry(id.to_string()).or_default();
            rt.anim = if hold {
                Some(PlayAnim { name: anim.to_string(), t: 1e6, op: None, hold, done: true })
            } else {
                None
            };
            return self.done_op();
        }
        self.stop_anim(id);
        let op = self.new_op();
        let rt = self.rt.actors.entry(id.to_string()).or_default();
        rt.anim = Some(PlayAnim { name: anim.to_string(), t: 0.0, op: Some(op), hold, done: false });
        op
    }

    pub fn stop_anim(&mut self, id: &str) {
        let anim = self.rt.actors.get_mut(id).and_then(|rt| rt.anim.take());
        self.done(anim.and_then(|a| a.op));
    }

    pub fn wait(&mut self, ms: f32) -> OpId {
        let op = self.new_op();
        if self.rt.skipping || ms <= 0.0 {
            self.done(op);
        } else {
            self.rt.waits.push((ms / 1000.0, op));
        }
        op
    }

    pub fn set_object_state(&mut self, room: &str, obj: &str, state: &str) {
        let key = object_key(room, obj);
        self.world.object_mut(room, obj).state = Some(state.to_string());
        self.rt.obj_anim.insert(key, if self.rt.skipping { 1e6 } else { 0.0 });
        self.world.prune();
    }

    /// Resolved current state id of an object.
    pub fn object_state(&self, room: &str, obj: &str) -> Option<String> {
        self.world
            .object(room, obj)
            .and_then(|o| o.state.clone())
            .or_else(|| self.defs.object(room, obj).and_then(|d| d.state.clone()))
    }

    pub fn object_visible(&self, room: &str, obj: &str) -> bool {
        self.world
            .object(room, obj)
            .and_then(|o| o.visible)
            .unwrap_or_else(|| self.defs.object(room, obj).is_some_and(|d| d.visible))
    }

    pub fn object_touchable(&self, room: &str, obj: &str) -> bool {
        self.object_visible(room, obj)
            && self
                .world
                .object(room, obj)
                .and_then(|o| o.touchable)
                .unwrap_or_else(|| self.defs.object(room, obj).is_some_and(|d| d.touchable))
    }

    /// The shown name of a target (objects in the current room).
    pub fn target_name(&self, t: &Target) -> String {
        match t {
            Target::Object(o) => self.object_name(&self.world.room, o),
            Target::Actor(a) => self
                .defs
                .actor(a)
                .map(|d| d.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| a.clone()),
            Target::Item(i) => self.item_name(i),
        }
    }

    pub fn object_name(&self, room: &str, obj: &str) -> String {
        self.world
            .object(room, obj)
            .and_then(|s| s.name.clone())
            .or_else(|| self.defs.object(room, obj).map(|d| d.name.clone()))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| obj.to_string())
    }

    /// The room an actor is in (None: in no room, or unknown).
    pub fn actor_room(&self, id: &str) -> Option<String> {
        self.world.actor(id)?.room.clone()
    }

    /// The costume an actor wears: set by a script, else from its definition.
    pub fn actor_costume(&self, id: &str) -> Option<String> {
        self.world.actor(id)?.costume.clone().or_else(|| self.defs.actor(id)?.costume.clone())
    }

    /// Current state id of an item: set by a script, else its initial state.
    pub fn item_state(&self, id: &str) -> Option<String> {
        self.world.items.get(id).and_then(|s| s.state.clone()).or_else(|| self.defs.item(id)?.state.clone())
    }

    /// The definition of an item's current state.
    fn item_state_def(&self, id: &str) -> Option<&crate::world::ItemStateDef> {
        let state = self.item_state(id)?;
        self.defs.item(id)?.states.iter().find(|x| x.id == state)
    }

    /// Shown name: set by a script, else the current state's, else the item's.
    pub fn item_name(&self, id: &str) -> String {
        self.world
            .items
            .get(id)
            .and_then(|s| s.name.clone())
            .or_else(|| self.item_state_def(id)?.name.clone())
            .or_else(|| self.defs.item(id).map(|d| d.name.clone()))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| id.to_string())
    }

    /// Inventory icon: the current state's, else the item's.
    pub fn item_icon(&self, id: &str) -> Option<String> {
        self.item_state_def(id).and_then(|s| s.icon.clone()).or_else(|| self.defs.item(id)?.icon.clone())
    }

    pub fn actor_scale(&mut self, id: &str) -> f32 {
        let Some(a) = self.world.actor(id) else { return 1.0 };
        let (room, y) = (a.room.clone(), a.pos.1);
        match room {
            Some(r) => self.room_data(&r).scale_at(y),
            None => 1.0,
        }
    }

    // ----- simulation --------------------------------------------------------

    /// Advances one tick.
    pub fn update(&mut self, assets: &mut Assets) {
        if self.rt.paused {
            return;
        }
        self.world.time += (DT * 1000.0) as u64;
        // waits
        for (t, _) in &mut self.rt.waits {
            *t -= DT;
        }
        let over: Vec<_> = self.rt.waits.extract_if(.., |(t, _)| *t <= 0.0).collect();
        for (_, op) in over {
            self.done(op);
        }
        // object animation clocks
        for t in self.rt.obj_anim.values_mut() {
            *t += DT;
        }
        // actors
        let ids: Vec<String> = self.world.actors.keys().cloned().collect();
        for id in &ids {
            self.update_actor(id, assets);
        }
        self.update_followers();
        // message
        let speed = self.talk_speed();
        if self.rt.message.as_mut().is_some_and(|t| advance_talk(t, speed)) {
            let message = self.rt.message.take();
            self.done(message.and_then(|t| t.op));
        }
        self.update_pending();
        self.update_camera();
        if let Some(c) = &mut self.rt.credits {
            c.y += CREDITS_SPEED * DT;
            if c.y > c.lines.len() as f32 * CREDITS_LINE_H + SCREEN_H as f32 {
                self.end_credits();
            }
        }
    }

    fn update_actor(&mut self, id: &str, assets: &mut Assets) {
        let Some(st) = self.world.actors.get(id) else { return };
        let Some(room) = st.room.clone() else { return };
        let (mut pos, mut facing, idle) = (st.pos, st.facing, st.idle.clone());
        let costume = self.actor_costume(id).and_then(|c| assets.costume(&c));
        let speed = self.defs.actor(id).map_or(60.0, |d| d.walk_speed);
        let scale = self.room_data(&room).scale_at(pos.1).max(0.3);
        let talk_speed = self.talk_speed();
        let in_view = room == self.world.room;
        let rt = self.rt.actors.entry(id.to_string()).or_default();
        if rt.appear_delay > 0.0 {
            rt.appear_delay -= DT;
            return;
        }
        rt.t += DT;
        // walking
        let mut walk_done = None;
        if rt.moving {
            let mut budget = speed * scale * DT;
            while budget > 0.0 {
                let Some(&next) = rt.path.first() else { break };
                let (dx, dy) = (next.0 - pos.0, next.1 - pos.1);
                let d = (dx * dx + dy * dy).sqrt();
                if d > 0.01 {
                    facing = Dir::from_vec(dx, dy);
                }
                if d <= budget {
                    pos = next;
                    budget -= d;
                    rt.path.remove(0);
                } else {
                    pos.0 += dx / d * budget;
                    pos.1 += dy / d * budget;
                    budget = 0.0;
                }
            }
            if rt.path.is_empty() {
                rt.moving = false;
                if let Some(f) = rt.face_after.take() {
                    facing = f;
                }
                walk_done = rt.walk_op.take();
            }
        }
        // speech
        let mut talk_done = None;
        if rt.talk.as_mut().is_some_and(|t| advance_talk(t, talk_speed)) {
            talk_done = rt.talk.take().and_then(|t| t.op);
        }
        // animation and the events of its frames
        if let Some(a) = rt.anim.as_mut() {
            a.t += DT;
        }
        let (kind, t) = rt.current_anim(idle.as_deref());
        let choice = costume.as_deref().and_then(|c| c.choose(&kind, facing));
        let mut events = Vec::new();
        if let Some(ch) = &choice {
            let f = ch.anim.frame_at(t);
            let key = (ch.name.clone(), f);
            if rt.last_frame.as_ref() != Some(&key) {
                events.extend(ch.anim.events.get(&f).cloned());
                rt.last_frame = Some(key);
            }
        }
        // footsteps without walk frames of their own (bobbing, placeholder figures)
        if rt.moving && choice.as_ref().is_none_or(|ch| ch.bob) {
            rt.bob_step += DT;
            if rt.bob_step >= 0.28 {
                rt.bob_step = 0.0;
                events.push(FrameEvent::Step);
            }
        }
        // a played animation is over after one pass (held, a looped one goes on); one the costume
        // lacks after half a second
        let mut anim_done = None;
        if let Some(a) = rt.anim.as_mut().filter(|a| !a.done) {
            let over = match &choice {
                Some(ch) if !ch.fallback => a.t >= ch.anim.duration(),
                _ => a.t > 0.5,
            };
            if over {
                a.done = true;
                anim_done = a.op.take();
            }
        }
        if rt.anim.as_ref().is_some_and(|a| a.done && !a.hold) {
            rt.anim = None;
        }
        let st = self.world.actor_mut(id);
        st.pos = pos;
        st.facing = facing;
        for e in events.into_iter().filter(|_| in_view) {
            match e {
                FrameEvent::Step => {
                    let volume = scale.min(1.0);
                    self.sounds.push(SoundEvent::Footstep { actor: id.to_string(), pos, volume });
                }
                FrameEvent::Sfx(s) => {
                    let (handle, wait) = (None, false);
                    self.sounds.push(SoundEvent::Play { id: s, pos: Some(pos), volume: 1.0, handle, wait });
                }
                FrameEvent::Custom(name) => {
                    let woken: Vec<_> =
                        self.rt.event_waits.extract_if(.., |w| w.actor == id && w.name == name).collect();
                    for w in woken {
                        self.done(w.op);
                    }
                }
            }
        }
        self.complete(walk_done, Value::Bool(true));
        self.done(talk_done);
        self.done(anim_done);
    }

    fn update_followers(&mut self) {
        let leader = self.world.active_actor.clone();
        let Some(l) = self.world.actor(&leader).cloned() else { return };
        let Some(room) = l.room.clone() else { return };
        let leader_moving = self.rt.actors.get(&leader).is_some_and(|r| r.moving);
        let followers: Vec<String> = self
            .world
            .party
            .iter()
            .filter(|p| **p != leader)
            .filter(|p| {
                self.world.actor(p).is_some_and(|a| a.follows && a.room.as_deref() == Some(room.as_str()))
            })
            .cloned()
            .collect();
        for (i, f) in followers.iter().enumerate() {
            if self.rt.busy.contains(f) {
                continue;
            }
            let rt = self.rt.actors.entry(f.clone()).or_default();
            if rt.appear_delay > 0.0 || rt.anim.as_ref().is_some_and(|a| !a.done) {
                continue;
            }
            rt.follow_timer -= DT;
            if rt.follow_timer > 0.0 {
                continue;
            }
            rt.follow_timer = 0.4;
            let fpos = self.world.actors[f].pos;
            let dx = l.pos.0 - fpos.0;
            let dy = l.pos.1 - fpos.1;
            let dist = (dx * dx + dy * dy).sqrt();
            let near = 22.0 + 16.0 * i as f32;
            if dist > near + 8.0 || (leader_moving && dist > near) {
                // a spot behind the leader
                let side = if dx > 0.0 { -1.0 } else { 1.0 };
                let target = (l.pos.0 + side * near, l.pos.1 + (i as f32 * 4.0 - 2.0));
                let target = self.mesh(&room).nearest(target.0, target.1);
                let moving = self.rt.actors.get(f).is_some_and(|r| r.moving);
                let cur_target = self.rt.actors.get(f).and_then(|r| r.path.last().copied());
                let changed =
                    cur_target.is_none_or(|t| (t.0 - target.0).abs() + (t.1 - target.1).abs() > 6.0);
                if !moving || changed {
                    // nobody awaits follower walks
                    self.walk(f, target, None, None);
                }
            } else if !leader_moving && !self.rt.actors.get(f).is_some_and(|r| r.moving) {
                // face the leader when idle
                let face = if dx < 0.0 { Dir::Left } else { Dir::Right };
                self.world.actor_mut(f).facing = face;
            }
        }
    }

    fn update_camera(&mut self) {
        let room = self.world.room.clone();
        let (rw, rh) = self.room_data(&room).size;
        let cam = &mut self.rt.camera;
        let (vw, vh) = cam.view;
        let mut pan_done = None;
        if let Some((x, op)) = cam.pan {
            let dx = x - cam.x;
            let step = 120.0 * DT;
            if dx.abs() <= step || self.rt.skipping {
                cam.x = x;
                cam.pan = None;
                pan_done = Some(op);
            } else {
                cam.x += step * dx.signum();
            }
        } else if let Some(f) = cam.follow.clone()
            && let Some(a) = self.world.actors.get(&f)
            && a.room.as_deref() == Some(room.as_str())
        {
            let cx = a.pos.0 - vw / 2.0;
            let dead = 40.0;
            let max = ((rw as f32 - vw).max(0.0), (rh as f32 - vh).max(0.0));
            let tx = cam.x.clamp(cx - dead, cx + dead).clamp(0.0, max.0);
            let ty = (a.pos.1 - vh * 0.6).clamp(0.0, max.1);
            if cam.glide && !self.rt.skipping {
                // ease out: fast at first, slowing down near the target, but never slower than MIN
                const RATE: f32 = 6.0;
                const MIN: f32 = 40.0;
                let ease = |from: f32, to: f32| {
                    let d = to - from;
                    let step = (d.abs() * RATE).max(MIN) * DT;
                    if d.abs() <= step { to } else { from + step * d.signum() }
                };
                cam.x = ease(cam.x, tx);
                cam.y = ease(cam.y, ty);
                cam.glide = cam.x != tx || cam.y != ty;
            } else {
                cam.x = tx;
                cam.y = ty;
                cam.glide = false;
            }
        }
        cam.x = cam.x.clamp(0.0, (rw as f32 - vw).max(0.0));
        cam.y = cam.y.clamp(0.0, (rh as f32 - vh).max(0.0));
        self.done(pan_done);
    }

    pub fn snap_camera(&mut self) {
        let f = self.rt.camera.follow.clone();
        self.rt.camera.glide = false;
        if let Some(a) = f.and_then(|f| self.world.actors.get(&f)) {
            let (vw, vh) = self.rt.camera.view;
            self.rt.camera.x = a.pos.0 - vw / 2.0;
            self.rt.camera.y = a.pos.1 - vh * 0.6;
        }
        self.update_camera();
    }

    pub fn camera_pan(&mut self, x: f32) -> OpId {
        let op = self.new_op();
        self.rt.camera.follow = None;
        self.rt.camera.pan = Some((x - self.rt.camera.view.0 / 2.0, op));
        op
    }

    /// Center of an object (hotspot or image), in room coordinates.
    pub fn object_center(&mut self, room: &str, obj: &str) -> Option<(f32, f32)> {
        let g = self.room_data(room).geom(obj)?.clone();
        if let Some(h) = g.hotspot.filter(|h| !h.is_empty()) {
            let n = h.len() as f32;
            let (sx, sy) = h.iter().fold((0.0, 0.0), |(x, y), p| (x + p.0 as f32, y + p.1 as f32));
            return Some((sx / n, sy / n));
        }
        g.pos.map(|p| (p.0 as f32 + 8.0, p.1 as f32 + 8.0))
    }

    /// Footstep sound id for an actor at a position: actor setting ("none" = silent), else the walk
    /// area's surface, else the room's (`sfx/steps/<surface>`).
    pub fn footstep_sound(&mut self, actor: &str, pos: (f32, f32)) -> Option<String> {
        if let Some(f) = self.defs.actor(actor).and_then(|d| d.footsteps.clone()) {
            return if f == "none" { None } else { Some(f) };
        }
        let room = self.world.actor(actor)?.room.clone()?;
        let data = self.room_data(&room);
        let area = data
            .walk_areas
            .iter()
            .filter(|a| a.enabled && a.footsteps.is_some())
            .find(|a| crate::gfx::point_in_polygon(&a.outer, pos.0, pos.1))
            .and_then(|a| a.footsteps.clone());
        let surface = area.or_else(|| data.sounds.footsteps.clone())?;
        if surface == "none" { None } else { Some(format!("steps/{surface}")) }
    }

    pub fn camera_x(&self) -> f32 {
        self.rt.camera.x
    }

    pub fn input_locked(&self) -> bool {
        self.rt.cutscene > 0 || self.rt.credits.is_some()
    }

    /// Starts the end credits; the op completes when the last line has left the screen.
    pub fn credits(&mut self, lines: Vec<String>) -> OpId {
        let op = self.new_op();
        if self.rt.skipping || self.rt.fast_talk {
            self.done(op);
        } else {
            self.rt.credits = Some(Credits { lines, y: 0.0, op });
        }
        op
    }

    /// Ends the credits (Esc or click).
    pub fn end_credits(&mut self) {
        let credits = self.rt.credits.take();
        self.done(credits.map(|c| c.op));
    }

    /// Makes another party member the active actor (camera follows; room changes if needed).
    pub fn switch_actor(&mut self, id: &str) {
        if !self.world.party.iter().any(|p| p == id) || self.world.active_actor == id {
            return;
        }
        self.rt.pending = None;
        self.reset_sentence();
        self.world.active_actor = id.to_string();
        let room = self.world.actor(id).and_then(|a| a.room.clone());
        self.rt.camera.follow = Some(id.to_string());
        self.rt.camera.pan = None;
        if let Some(room) = room
            && room != self.world.room
        {
            let from = std::mem::replace(&mut self.world.room, room.clone());
            self.events.push(GameEvent::RoomEntered { room, from: Some(from) });
            self.snap_camera();
        } else {
            // same room: scroll over to the new hero instead of jumping
            self.rt.camera.glide = true;
        }
    }

    /// Waits for a named animation event of an actor.
    pub fn until_event(&mut self, actor: &str, name: &str) -> OpId {
        let op = self.new_op();
        if self.rt.skipping {
            self.done(op);
        } else {
            self.rt.event_waits.push(EventWait { actor: actor.to_string(), name: name.to_string(), op });
        }
        op
    }

    /// Shows a choice list; the op completes with the chosen index.
    pub fn choose(&mut self, options: Vec<String>, used: Vec<usize>) -> OpId {
        let op = self.new_op();
        let old = self.rt.choice.take();
        self.complete(old.map(|c| c.op), Value::from(-1));
        self.rt.choice = Some(Choice { options, used, op });
        op
    }

    pub fn answer_choice(&mut self, index: usize) {
        let choice = self.rt.choice.take();
        self.complete(choice.map(|c| c.op), Value::from(index));
    }

    pub fn show_text(&mut self, title: String, text: String) -> OpId {
        let op = self.new_op();
        if self.rt.fast_talk {
            // headless tests: the window closes at once
            self.log(format!("showText: {title}"));
            self.done(op);
        } else if self.rt.skipping {
            self.done(op);
        } else {
            self.rt.text_window = Some(TextWindow { title, text, op });
        }
        op
    }

    pub fn close_text(&mut self) {
        let window = self.rt.text_window.take();
        self.done(window.map(|w| w.op));
    }

    pub fn cutscene_begin(&mut self) {
        self.rt.cutscene += 1;
        self.rt.pending = None;
        self.reset_sentence();
    }

    /// Returns whether the cutscene was skipped.
    pub fn cutscene_end(&mut self) -> bool {
        self.rt.cutscene = self.rt.cutscene.saturating_sub(1);
        let skipped = self.rt.skipping;
        if self.rt.cutscene == 0 {
            self.rt.skipping = false;
        }
        skipped
    }

    /// Esc during a cutscene: run it to its end in fast mode (same final state as watching).
    pub fn skip_cutscene(&mut self) {
        if self.rt.cutscene == 0 || self.rt.skipping {
            return;
        }
        self.rt.skipping = true;
        self.finish_running();
    }

    /// Completes everything that takes time right now (waits, speech, walks, animations).
    pub fn finish_running(&mut self) {
        self.end_credits();
        for (_, op) in std::mem::take(&mut self.rt.waits) {
            self.done(op);
        }
        for w in std::mem::take(&mut self.rt.event_waits) {
            self.done(w.op);
        }
        let message = self.rt.message.take();
        self.done(message.and_then(|t| t.op));
        let ids: Vec<String> = self.rt.actors.keys().cloned().collect();
        for id in ids {
            let rt = self.rt.actors.get_mut(&id).unwrap();
            let talk = rt.talk.take().and_then(|t| t.op);
            let end = rt.path.last().copied();
            let face = rt.face_after.take();
            rt.path.clear();
            rt.moving = false;
            let walk = rt.walk_op.take();
            let mut anim = None;
            if let Some(a) = rt.anim.as_mut() {
                anim = a.op.take();
                a.done = true;
                a.t = 1e6;
                if !a.hold {
                    rt.anim = None;
                }
            }
            let st = self.world.actor_mut(&id);
            if let Some(e) = end {
                st.pos = e;
            }
            if let Some(f) = face {
                st.facing = f;
            }
            self.done(talk);
            self.complete(walk, Value::Bool(true));
            self.done(anim);
        }
        if let Some((x, op)) = self.rt.camera.pan.take() {
            self.rt.camera.x = x;
            self.done(op);
        }
        if let Some(p) = self.rt.pending.take() {
            self.events.push(GameEvent::Action {
                actor: p.actor,
                verb: p.verb,
                target: p.target,
                item: p.item,
            });
        }
    }

    /// Nothing the player started is still going on (tests wait for this).
    pub fn idle(&self) -> bool {
        if self.rt.choice.is_some() {
            return true;
        }
        let a = &self.world.active_actor;
        let rt = self.rt.actors.get(a);
        self.rt.pending.is_none()
            && self.rt.busy.is_empty()
            && self.rt.cutscene == 0
            && self.rt.message.is_none()
            && self.rt.text_window.is_none()
            && !rt.is_some_and(|r| r.moving || r.talk.is_some())
    }
}

/// How long a line of speech stays (at least 1.5 s); `speed` as in [`Game::talk_speed`].
fn line_time(speed: Option<f32>, line: &str) -> f32 {
    match speed {
        Some(s) => (s * line.chars().count() as f32).max(1.5),
        None => DT * 0.5,
    }
}

/// Advances speech by a tick; true when its last line is over.
fn advance_talk(t: &mut Talk, speed: Option<f32>) -> bool {
    t.remaining -= DT;
    t.babble += DT;
    if t.remaining > 0.0 {
        return false;
    }
    t.index += 1;
    match t.lines.get(t.index) {
        Some(line) => {
            t.remaining = line_time(speed, line);
            false
        }
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox() -> (Game, Assets) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("games/sandbox");
        let defs = Defs::from_json(&std::fs::read_to_string(dir.join("test-defs.json")).unwrap()).unwrap();
        let mut world = World::new_game(&defs);
        world.room.clear();
        let mut g = Game::new(defs, world, &dir);
        g.enter_room("street", Some("start"));
        (g, Assets::new(&dir))
    }

    fn run_until(
        g: &mut Game,
        a: &mut Assets,
        max: usize,
        mut f: impl FnMut(&GameEvent) -> bool,
    ) -> Option<GameEvent> {
        for _ in 0..max {
            g.update(a);
            for e in std::mem::take(&mut g.events) {
                if f(&e) {
                    return Some(e);
                }
            }
        }
        None
    }

    #[test]
    fn walk_to_exit_and_change_room() {
        let (mut g, mut a) = sandbox();
        assert_eq!(g.world.actor("elowen").unwrap().pos, (150.0, 140.0));
        g.events.clear();
        g.rt.sentence.hover = Some(Target::Object("shopDoor".into()));
        assert_eq!(g.sentence_text(), "Walk to shop door");
        g.click(Some(Target::Object("shopDoor".into())), Some((75.0, 90.0)), Click::Left);
        let ev = run_until(&mut g, &mut a, 600, |e| matches!(e, GameEvent::Action { .. })).expect("arrives");
        let GameEvent::Action { actor, verb, target, item } = ev else { unreachable!() };
        assert_eq!((actor.as_str(), verb.as_str()), ("elowen", "walkTo"));
        let p = g.world.actor("elowen").unwrap().pos;
        assert!((p.0 - 75.0).abs() < 1.0 && (p.1 - 116.0).abs() < 1.0, "{p:?}");
        assert_eq!(g.world.actor("elowen").unwrap().facing, Dir::Back);
        g.fallback_action(&actor, &verb, &target, item.as_ref());
        assert_eq!(g.world.room, "shop");
        assert_eq!(g.world.actor("elowen").unwrap().pos, (45.0, 112.0));
        // followers come along
        run_until(&mut g, &mut a, 120, |_| false);
        for f in ["florian", "bruni"] {
            assert_eq!(g.world.actor(f).unwrap().room.as_deref(), Some("shop"));
        }
    }

    #[test]
    fn use_item_with_object_builds_sentence() {
        let (mut g, mut a) = sandbox();
        g.select_verb(Some("use"));
        g.click(Some(Target::Item("gulden".into())), None, Click::Left);
        assert_eq!(g.rt.sentence.first, Some(Target::Item("gulden".into())));
        g.rt.sentence.hover = Some(Target::Object("barrel".into()));
        assert_eq!(g.sentence_text(), "Use gulden with barrel");
        g.click(Some(Target::Object("barrel".into())), None, Click::Left);
        let ev = run_until(&mut g, &mut a, 600, |e| matches!(e, GameEvent::Action { .. })).expect("arrives");
        let GameEvent::Action { verb, target, item, .. } = ev else { unreachable!() };
        assert_eq!(verb, "use");
        assert_eq!(target, Target::Object("barrel".into()));
        assert_eq!(item, Some(Target::Item("gulden".into())));
        // items in the inventory need no walking
        g.click(Some(Target::Item("spellbook".into())), None, Click::Right);
        assert!(matches!(g.events.last(), Some(GameEvent::Action { verb, .. }) if verb == "lookAt"));
    }

    #[test]
    fn use_runs_at_once_for_items_used_alone() {
        let (mut g, mut a) = sandbox();
        let i = g.defs.items.iter().position(|d| d.id == "gulden").unwrap();
        g.defs.items[i].use_alone = true;
        g.select_verb(Some("use"));
        g.rt.sentence.hover = Some(Target::Item("gulden".into()));
        assert_eq!(g.sentence_text(), "Use gulden");
        g.click(Some(Target::Item("gulden".into())), None, Click::Left);
        assert_eq!(g.rt.sentence.first, None);
        assert_eq!(g.rt.sentence.verb, None);
        let ev = run_until(&mut g, &mut a, 10, |e| matches!(e, GameEvent::Action { .. })).expect("runs");
        let GameEvent::Action { verb, target, item, .. } = ev else { unreachable!() };
        assert_eq!((verb.as_str(), target, item), ("use", Target::Item("gulden".into()), None));
        // "Give" always needs a receiver
        g.select_verb(Some("give"));
        g.click(Some(Target::Item("gulden".into())), None, Click::Left);
        assert_eq!(g.rt.sentence.first, Some(Target::Item("gulden".into())));
    }

    #[test]
    fn player_do_clicks_like_a_player() {
        let (mut g, mut a) = sandbox();
        let hero = g.world.active_actor.clone();
        g.world.actor_mut(&hero).inventory.push("gulden".into());
        // a two-target sentence: the item first, then the object where the hit test finds it
        g.player_do(
            &mut a,
            &hero,
            "use",
            &Target::Object("barrel".into()),
            Some(&Target::Item("gulden".into())),
        )
        .unwrap();
        let ev = run_until(&mut g, &mut a, 600, |e| matches!(e, GameEvent::Action { .. })).expect("arrives");
        let GameEvent::Action { verb, target, item, .. } = ev else { unreachable!() };
        assert_eq!((verb.as_str(), target), ("use", Target::Object("barrel".into())));
        assert_eq!(item, Some(Target::Item("gulden".into())));
        // what a player can't do
        let err = g.player_do(&mut a, &hero, "use", &Target::Item("gulden".into()), None).unwrap_err();
        assert!(err.contains("waits for a second target"), "{err}");
        let err = g.player_do(&mut a, &hero, "walkTo", &Target::Object("sign".into()), None).unwrap_err();
        assert!(err.contains("has no button"), "{err}");
        let err = g.player_do(&mut a, "nobody", "lookAt", &Target::Object("sign".into()), None).unwrap_err();
        assert!(err.contains("not the active hero"), "{err}");
    }

    #[test]
    fn played_animations_end_after_one_pass() {
        let (mut g, mut a) = sandbox();
        let ticks_until_done = |g: &mut Game, a: &mut Assets, op: OpId| {
            (1..600).find(|_| {
                g.update(a);
                g.take_completed().iter().any(|(o, _)| *o == op)
            })
        };
        // "talk" loops in the costume; played, it still ends after its frames
        let talk = a.costume("elowen").unwrap().anims["talk_right"].duration();
        let op = g.play("elowen", "talk", false);
        let n = ticks_until_done(&mut g, &mut a, op).expect("ends") as f32;
        assert!((n * DT - talk).abs() <= DT * 1.5, "{n} ticks for {talk} s");
        assert!(g.rt.actors["elowen"].anim.is_none(), "back to standing");
        // held, it stays; an animation the costume lacks ends after half a second
        let op = g.play("elowen", "talk", true);
        ticks_until_done(&mut g, &mut a, op).expect("ends");
        assert_eq!(g.rt.actors["elowen"].current_anim(None).0, "talk");
        let op = g.play("elowen", "cast", false);
        let n = ticks_until_done(&mut g, &mut a, op).expect("ends") as f32;
        assert!((n * DT - 0.5).abs() <= DT * 1.5, "{n}");
    }

    #[test]
    fn party_follows_and_gives() {
        let (mut g, mut a) = sandbox();
        run_until(&mut g, &mut a, 120, |_| false);
        g.click(None, Some((440.0, 150.0)), Click::Left);
        let mut steps = 0;
        for _ in 0..900 {
            g.update(&mut a);
            for e in std::mem::take(&mut g.sounds) {
                if matches!(e, SoundEvent::Footstep { ref actor, .. } if actor == "elowen") {
                    steps += 1;
                }
            }
        }
        assert!(steps > 5, "costume step events: {steps}");
        let lead = g.world.actor("elowen").unwrap().pos;
        assert!((lead.0 - 440.0).abs() < 0.5);
        let mut spots = vec![lead];
        for f in ["florian", "bruni"] {
            let p = g.world.actor(f).unwrap().pos;
            let d = ((p.0 - lead.0).powi(2) + (p.1 - lead.1).powi(2)).sqrt();
            assert!(d < 70.0, "{f} at {p:?} too far from {lead:?}");
            for s in &spots {
                assert!((p.0 - s.0).abs() + (p.1 - s.1).abs() > 6.0, "{f} on top of someone at {p:?}");
            }
            spots.push(p);
            assert!(g.mesh("street").contains(p.0, p.1));
        }
        assert!(g.camera_x() > 100.0, "camera scrolled");
        // give to another hero
        g.fallback_action(
            "elowen",
            "give",
            &Target::Actor("bruni".into()),
            Some(&Target::Item("gulden".into())),
        );
        assert_eq!(g.world.owner_of("gulden"), Some("bruni"));
        // switching heroes
        g.switch_actor("bruni");
        assert_eq!(g.world.active_actor, "bruni");
    }

    #[test]
    fn switching_heroes_in_one_room_scrolls_the_camera() {
        let (mut g, mut a) = sandbox();
        run_until(&mut g, &mut a, 60, |_| false);
        g.world.actor_mut("bruni").pos = (40.0, 150.0);
        g.world.actor_mut("elowen").pos = (440.0, 150.0);
        g.switch_actor("elowen");
        run_until(&mut g, &mut a, 60, |_| false);
        let right = g.camera_x();
        assert!(right > 100.0, "camera at the right: {right}");
        for (id, x) in [("bruni", 40.0), ("elowen", 440.0), ("florian", 420.0)] {
            g.stop_actor(id);
            g.world.actor_mut(id).pos = (x, 150.0);
        }
        g.switch_actor("bruni");
        let mut last = g.camera_x();
        let mut steps = Vec::new();
        for _ in 0..120 {
            g.update(&mut a);
            steps.push(last - g.camera_x());
            last = g.camera_x();
        }
        assert!(steps[0] > 0.0 && steps[0] < 20.0, "no jump, first step {}", steps[0]);
        assert!(steps.iter().all(|s| *s >= 0.0), "moves one way only");
        assert!(last < 1.0, "arrived at the left edge: {last}");
        assert!(!g.rt.camera.glide);
    }

    #[test]
    fn hit_test_and_walk_around_hole() {
        let (mut g, mut a) = sandbox();
        assert_eq!(g.hit_test(&mut a, 140, 60), Some(Target::Object("sign".into())));
        assert_eq!(g.hit_test(&mut a, 305, 100), Some(Target::Object("barrel".into())));
        assert_eq!(g.hit_test(&mut a, 20, 20), None);
        // the active actor is hit only with a verb selected ("Look at" yourself); a plain click walks
        let p = g.world.actor("elowen").unwrap().pos;
        let (x, y) = (p.0 as i32, p.1 as i32 - 10);
        assert_ne!(g.hit_test(&mut a, x, y), Some(Target::Actor("elowen".into())));
        g.rt.sentence.verb = Some("lookAt".into());
        assert_eq!(g.hit_test(&mut a, x, y), Some(Target::Actor("elowen".into())));
        g.reset_sentence();
        // acting on yourself: no walking, turned to the player
        g.perform("elowen", "lookAt", Target::Actor("elowen".into()), None, None, false);
        assert!(g.rt.pending.is_none());
        assert_eq!(g.world.actor("elowen").unwrap().facing, Dir::Front);
        g.events.clear();
        // walking right through the hole goes around it
        g.place_actor("elowen", "street", (190.0, 135.0), None);
        g.walk_actor("elowen", (250.0, 135.0), None);
        let mut max_dev: f32 = 0.0;
        for _ in 0..400 {
            g.update(&mut a);
            let p = g.world.actor("elowen").unwrap().pos;
            assert!(!(p.0 > 201.0 && p.0 < 235.0 && p.1 > 129.0 && p.1 < 141.0), "inside hole at {p:?}");
            max_dev = max_dev.max((p.1 - 135.0).abs());
        }
        assert!(max_dev > 5.0);
        let p = g.world.actor("elowen").unwrap().pos;
        assert!((p.0 - 250.0).abs() < 0.5 && (p.1 - 135.0).abs() < 0.5);
    }
}

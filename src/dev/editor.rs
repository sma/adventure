//! Room editor (F3): the stage is the canvas, the panel below it shows tools, the object list and
//! properties. Game time stands still while it is open.

use super::BUTTON_H;
use super::overlay;
use crate::app::Engine;
use crate::gfx::{Bitmap, Point, Rect, point_in_polygon};
use crate::log::Msg;
use crate::path::WalkArea;
use crate::platform::{Input, Key, LEFT, RIGHT};
use crate::room::{ObjGeom, RoomData, ScaleDef, ScalePoint, Spawn};
use crate::text::Align;
use crate::ui::{ButtonOpts, ListItem, Scroll, TextInput, Ui, cursor};
use crate::world::Dir;
use web_time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Tool {
    #[default]
    Select,
    Hotspot,
    RectHotspot,
    WalkArea,
    Hole,
    WalkTo,
    Baseline,
    ImagePos,
    Spawn,
    Scale,
}

pub const TOOLS: [(Tool, &str); 10] = [
    (Tool::Select, "Select"),
    (Tool::Hotspot, "Hotspot"),
    (Tool::RectHotspot, "Rect"),
    (Tool::WalkArea, "Area"),
    (Tool::Hole, "Hole"),
    (Tool::WalkTo, "Walk-to"),
    (Tool::Baseline, "Baseline"),
    (Tool::ImagePos, "Image"),
    (Tool::Spawn, "Spawn"),
    (Tool::Scale, "Scale"),
];

impl Tool {
    pub fn hint(self) -> &'static str {
        match self {
            Tool::Select => "drag points; right click deletes a point",
            Tool::Hotspot => "click adds/inserts points, drag moves, right click deletes",
            Tool::RectHotspot => "drag a rectangle",
            Tool::WalkArea => "outline: click adds points (new area if none chosen)",
            Tool::Hole => "click adds points to the chosen hole",
            Tool::WalkTo => "click sets the point, drag sets the facing",
            Tool::Baseline => "click sets the baseline",
            Tool::ImagePos => "drag the state image",
            Tool::Spawn => "click adds a spawn, drag moves, right click deletes",
            Tool::Scale => "drag the far/near lines; wheel changes the factor",
        }
    }
}

/// Something that can be dragged.
#[derive(Clone, Debug, PartialEq)]
pub enum Handle {
    HotspotPt(String, usize),
    /// Area index, hole index (None = outline), point index.
    AreaPt(usize, Option<usize>, usize),
    WalkTo(String),
    ImagePos(String),
    Spawn(String),
    ScaleFar,
    ScaleNear,
}

#[derive(Default)]
pub struct Editor {
    pub active: bool,
    pub tool: Tool,
    pub room: String,
    pub data: RoomData,
    undo: Vec<RoomData>,
    redo: Vec<RoomData>,
    dirty_at: Option<Instant>,
    pub cur_obj: Option<String>,
    pub cur_area: Option<usize>,
    pub cur_hole: Option<usize>,
    pub cur_spawn: Option<String>,
    pub sel: Option<Handle>,
    /// Active drag: handle, mouse start (room), data before the drag.
    drag: Option<(Handle, (i32, i32), RoomData)>,
    rect_start: Option<(i32, i32)>,
    pub magnifier: bool,
    pub obj_scroll: Scroll,
    pub list_scroll: Scroll,
    pub id_input: TextInput,
    pub surface_input: TextInput,
    camera_follow: Option<String>,
}

fn near(a: (i32, i32), b: (i32, i32), d: i32) -> bool {
    (a.0 - b.0).abs() <= d && (a.1 - b.1).abs() <= d
}

/// Distance of p to segment a-b and the projection parameter.
fn seg_dist(p: (i32, i32), a: Point, b: Point) -> f32 {
    let (px, py) = (p.0 as f32, p.1 as f32);
    let (ax, ay, bx, by) = (a.0 as f32, a.1 as f32, b.0 as f32, b.1 as f32);
    let (dx, dy) = (bx - ax, by - ay);
    let l2 = dx * dx + dy * dy;
    let t = if l2 < 1e-6 { 0.0 } else { (((px - ax) * dx + (py - ay) * dy) / l2).clamp(0.0, 1.0) };
    let (qx, qy) = (ax + t * dx, ay + t * dy);
    ((px - qx).powi(2) + (py - qy).powi(2)).sqrt()
}

/// Index after which to insert p if it lies near an edge of the closed polygon.
fn edge_at(poly: &[Point], p: (i32, i32)) -> Option<usize> {
    if poly.len() < 2 {
        return None;
    }
    (0..poly.len()).find(|&i| seg_dist(p, poly[i], poly[(i + 1) % poly.len()]) <= 2.5)
}

impl Editor {
    fn checkpoint(&mut self) {
        self.undo.push(self.data.clone());
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn dirty(&self) -> bool {
        self.dirty_at.is_some()
    }

    /// The polygon the current tool edits.
    fn poly_mut(&mut self) -> Option<&mut Vec<Point>> {
        match self.tool {
            Tool::Hotspot | Tool::RectHotspot => {
                let id = self.cur_obj.clone()?;
                Some(self.data.objects.entry(id).or_default().hotspot.get_or_insert_with(Vec::new))
            }
            Tool::WalkArea => {
                let a = self.data.walk_areas.get_mut(self.cur_area?)?;
                Some(&mut a.outer)
            }
            Tool::Hole => {
                let a = self.data.walk_areas.get_mut(self.cur_area?)?;
                a.holes.get_mut(self.cur_hole?)
            }
            _ => None,
        }
    }

    fn handle_pos(&self, h: &Handle) -> Option<(i32, i32)> {
        let d = &self.data;
        Some(match h {
            Handle::HotspotPt(o, i) => {
                let p = d.objects.get(o)?.hotspot.as_ref()?.get(*i)?;
                (p.0, p.1)
            }
            Handle::AreaPt(a, hole, i) => {
                let a = d.walk_areas.get(*a)?;
                let poly = match hole {
                    None => &a.outer,
                    Some(h) => a.holes.get(*h)?,
                };
                let p = poly.get(*i)?;
                (p.0, p.1)
            }
            Handle::WalkTo(o) => {
                let p = d.objects.get(o)?.walk_to?;
                (p.0, p.1)
            }
            Handle::ImagePos(o) => {
                let p = d.objects.get(o)?.pos?;
                (p.0, p.1)
            }
            Handle::Spawn(s) => {
                let p = d.spawns.get(s)?.pos;
                (p.0, p.1)
            }
            Handle::ScaleFar => (0, d.scale?.far.y),
            Handle::ScaleNear => (0, d.scale?.near.y),
        })
    }

    /// Point handles under the mouse for the select tool (current object first).
    fn find_handle(&self, p: (i32, i32)) -> Option<Handle> {
        let d = &self.data;
        let mut order: Vec<&String> = d.objects.keys().collect();
        if let Some(c) = &self.cur_obj {
            order.sort_by_key(|k| *k != c);
        }
        for o in &order {
            let g = &d.objects[*o];
            if let Some(h) = &g.hotspot
                && let Some(i) = h.iter().position(|q| near((q.0, q.1), p, 3))
            {
                return Some(Handle::HotspotPt(o.to_string(), i));
            }
            if let Some(w) = g.walk_to
                && near((w.0, w.1), p, 3)
            {
                return Some(Handle::WalkTo(o.to_string()));
            }
        }
        for (s, sp) in &d.spawns {
            if near((sp.pos.0, sp.pos.1), p, 3) {
                return Some(Handle::Spawn(s.clone()));
            }
        }
        for (ai, a) in d.walk_areas.iter().enumerate() {
            if let Some(i) = a.outer.iter().position(|q| near((q.0, q.1), p, 3)) {
                return Some(Handle::AreaPt(ai, None, i));
            }
            for (hi, h) in a.holes.iter().enumerate() {
                if let Some(i) = h.iter().position(|q| near((q.0, q.1), p, 3)) {
                    return Some(Handle::AreaPt(ai, Some(hi), i));
                }
            }
        }
        None
    }

    fn move_handle(&mut self, h: &Handle, to: (i32, i32)) {
        let d = &mut self.data;
        let pt = Point(to.0, to.1);
        match h {
            Handle::HotspotPt(o, i) => {
                if let Some(p) =
                    d.objects.get_mut(o).and_then(|g| g.hotspot.as_mut()).and_then(|h| h.get_mut(*i))
                {
                    *p = pt;
                }
            }
            Handle::AreaPt(a, hole, i) => {
                if let Some(a) = d.walk_areas.get_mut(*a) {
                    let poly = match hole {
                        None => Some(&mut a.outer),
                        Some(h) => a.holes.get_mut(*h),
                    };
                    if let Some(p) = poly.and_then(|p| p.get_mut(*i)) {
                        *p = pt;
                    }
                }
            }
            Handle::WalkTo(o) => {
                if let Some(g) = d.objects.get_mut(o) {
                    g.walk_to = Some(pt);
                }
            }
            Handle::ImagePos(o) => {
                if let Some(g) = d.objects.get_mut(o) {
                    g.pos = Some(pt);
                }
            }
            Handle::Spawn(s) => {
                if let Some(sp) = d.spawns.get_mut(s) {
                    sp.pos = pt;
                }
            }
            Handle::ScaleFar => {
                if let Some(s) = &mut d.scale {
                    s.far.y = to.1;
                }
            }
            Handle::ScaleNear => {
                if let Some(s) = &mut d.scale {
                    s.near.y = to.1;
                }
            }
        }
    }

    /// Deletes a polygon point or spawn. Polygons keep at least 3 points.
    fn delete_handle(&mut self, h: &Handle) -> bool {
        let d = &mut self.data;
        match h {
            Handle::HotspotPt(o, i) => {
                if let Some(poly) = d.objects.get_mut(o).and_then(|g| g.hotspot.as_mut())
                    && *i < poly.len()
                {
                    poly.remove(*i);
                    if poly.is_empty() {
                        d.objects.get_mut(o).unwrap().hotspot = None;
                    }
                    return true;
                }
            }
            Handle::AreaPt(a, hole, i) => {
                if let Some(area) = d.walk_areas.get_mut(*a) {
                    let poly = match hole {
                        None => Some(&mut area.outer),
                        Some(h) => area.holes.get_mut(*h),
                    };
                    if let Some(p) = poly
                        && *i < p.len()
                    {
                        p.remove(*i);
                        return true;
                    }
                }
            }
            Handle::Spawn(s) => return d.spawns.remove(s).is_some(),
            Handle::WalkTo(o) => {
                if let Some(g) = d.objects.get_mut(o) {
                    g.walk_to = None;
                    g.face = None;
                    return true;
                }
            }
            _ => {}
        }
        false
    }
}

/// Status marker of an object in the list: (marker, problem).
fn obj_status(defined: bool, g: Option<&ObjGeom>) -> (&'static str, u8) {
    match (defined, g) {
        (false, Some(_)) => ("✗", 2),
        (true, Some(g))
            if (g.hotspot.as_ref().is_some_and(|h| h.len() >= 3) || g.pos.is_some())
                && g.walk_to.is_some() =>
        {
            ("✓", 0)
        }
        _ => ("⚠", 1),
    }
}

impl Engine {
    pub fn editor_open(&mut self) {
        let room = self.game.world.room.clone();
        let data = self.game.room_data(&room).clone();
        let e = &mut self.dev.editor;
        e.active = true;
        if e.room != room {
            // undo history belongs to one room
            e.undo.clear();
            e.redo.clear();
            e.cur_obj = None;
            e.cur_area = None;
            e.cur_hole = None;
            e.cur_spawn = None;
        }
        e.room = room;
        e.data = data;
        e.sel = None;
        e.drag = None;
        e.camera_follow = self.game.rt.camera.follow.take();
        self.dev.open = true;
        self.game.rt.sentence.hover = None;
    }

    /// "Play": closes the editor (saving pending changes); the game continues in the same state.
    pub fn editor_close(&mut self) {
        if self.dev.editor.dirty() {
            self.editor_save();
        }
        self.dev.editor.active = false;
        self.dev.editor.drag = None;
        self.game.rt.camera.follow =
            self.dev.editor.camera_follow.take().or(Some(self.game.world.active_actor.clone()));
    }

    fn editor_changed(&mut self) {
        let e = &mut self.dev.editor;
        self.game.set_room_data(&e.room, e.data.clone());
        e.dirty_at = Some(Instant::now());
    }

    pub fn editor_save(&mut self) {
        let e = &mut self.dev.editor;
        if e.room.is_empty() {
            return;
        }
        let path = self.game.room_path(&e.room);
        let json = e.data.to_json();
        if let Some(w) = &mut self.watcher {
            w.note_own_write(&path, json.as_bytes());
        }
        let res =
            path.parent().map(std::fs::create_dir_all).transpose().and_then(|_| std::fs::write(&path, json));
        match res {
            Ok(()) => {
                e.dirty_at = None;
                let msg = format!("saved {}", path.file_name().unwrap_or_default().to_string_lossy());
                self.notify(msg);
            }
            Err(err) => self.log(Msg::error(format!("saving {}: {err}", path.display()))),
        }
    }

    pub fn editor_undo(&mut self, redo: bool) {
        let e = &mut self.dev.editor;
        let (from, to) = if redo { (&mut e.redo, &mut e.undo) } else { (&mut e.undo, &mut e.redo) };
        if let Some(d) = from.pop() {
            to.push(std::mem::replace(&mut e.data, d));
            e.sel = None;
            self.editor_changed();
        }
    }

    /// Called every frame: autosave 1 s after the last change.
    pub(crate) fn editor_autosave(&mut self) {
        if let Some(t) = self.dev.editor.dirty_at
            && t.elapsed() >= Duration::from_secs(1)
            && self.dev.editor.drag.is_none()
        {
            self.editor_save();
        }
    }

    /// Editor shortcuts (both windows).
    pub(crate) fn editor_keys(&mut self, input: &Input) {
        if !self.dev.editor.active {
            return;
        }
        if input.ctrl && input.key(Key::Z) {
            self.editor_undo(input.shift);
        }
        if input.ctrl && input.key(Key::Y) {
            self.editor_undo(true);
        }
        if input.ctrl && input.key(Key::S) {
            self.editor_save();
        }
        let focus = self.dev.editor.id_input.focused || self.dev.editor.surface_input.focused;
        if focus {
            return;
        }
        let mut d = (0, 0);
        for (k, v) in [(Key::Left, (-1, 0)), (Key::Right, (1, 0)), (Key::Up, (0, -1)), (Key::Down, (0, 1))] {
            if input.key(k) {
                d = (d.0 + v.0, d.1 + v.1);
            }
        }
        if d != (0, 0)
            && let Some(h) = self.dev.editor.sel.clone()
            && let Some(p) = self.dev.editor.handle_pos(&h)
        {
            self.dev.editor.checkpoint();
            self.dev.editor.move_handle(&h, (p.0 + d.0, p.1 + d.1));
            self.editor_changed();
        }
        if (input.key(Key::Delete) || input.key(Key::Backspace))
            && let Some(h) = self.dev.editor.sel.clone()
        {
            let before = self.dev.editor.data.clone();
            if self.dev.editor.delete_handle(&h) {
                self.dev.editor.undo.push(before);
                self.dev.editor.redo.clear();
                self.dev.editor.sel = None;
                self.editor_changed();
            }
        }
    }

    /// The game window while the editor is open: stage with overlays as canvas.
    pub(crate) fn editor_frame(&mut self, input: &Input, c: &mut Bitmap) {
        let l = self.layout.clone();
        let (mx, my) = self.mouse;
        // camera scrolls with the wheel (rooms wider than the stage)
        if input.wheel != 0.0 && self.dev.editor.tool != Tool::Scale {
            let room = self.game.world.room.clone();
            let w = self.game.room_data(&room).size.0;
            let cam = &mut self.game.rt.camera;
            cam.x = (cam.x - input.wheel * 16.0).clamp(0.0, (w - l.stage.w).max(0) as f32);
        }
        self.view = self.game.draw_stage(&mut self.assets, &self.font, c, l.stage);
        let data = self.dev.editor.data.clone();
        let hl = self.dev.editor.cur_obj.clone();
        let top = self.dev_bar_h();
        overlay::draw(
            &mut self.game,
            &mut self.assets,
            &data,
            &self.dev_font,
            c,
            self.view,
            hl.as_deref(),
            true,
            top,
        );
        if let Some(h) = self.dev.editor.sel.clone()
            && let Some(p) = self.dev.editor.handle_pos(&h)
            && !matches!(h, Handle::ScaleFar | Handle::ScaleNear)
        {
            let (sx, sy) = self.view.to_screen(p.0, p.1);
            c.stroke_rect(Rect::new(sx - 3, sy - 3, 7, 7), 0xffffffff);
        }
        let on_stage = l.stage.contains(mx, my);
        let (rx, ry) = self.view.to_room(mx, my);
        if on_stage {
            self.editor_mouse(input, (rx, ry));
        } else if input.released[LEFT] {
            self.editor_release();
        }
        // rectangle being dragged
        if let Some((x0, y0)) = self.dev.editor.rect_start {
            let (a, b) = self.view.to_screen(x0.min(rx), y0.min(ry));
            c.stroke_rect(Rect::new(a, b, (rx - x0).abs() + 1, (ry - y0).abs() + 1), overlay::HOTSPOT_SEL);
        }
        // scale preview figure at the mouse
        if on_stage && (self.dev.editor.tool == Tool::Scale || input.shift) {
            let s = data.scale_at(ry as f32);
            let (w, h) = ((20.0 * s) as i32, (52.0 * s) as i32);
            let (sx, sy) = self.view.to_screen(rx, ry);
            c.stroke_rect(Rect::new(sx - w / 2, sy - h, w.max(1), h.max(1)), overlay::SCALE);
            c.stroke_rect(
                Rect::new(sx - w / 4, sy - h - w / 2, (w / 2).max(1), (w / 2).max(1)),
                overlay::SCALE,
            );
            self.dev_font.draw(c, sx + w / 2 + 2, sy - h, &format!("{s:.2}"), overlay::SCALE);
        }
        if self.dev.editor.magnifier && on_stage {
            magnify(c, l.stage, mx, my);
        }
        cursor::draw_crosshair(c, mx, my, false);
    }

    /// The object chosen in the list, for tools that work on one (else a hint in the console).
    fn editor_object(&mut self) -> Option<String> {
        let o = self.dev.editor.cur_obj.clone();
        if o.is_none() {
            self.notify("choose an object in the list first");
        }
        o
    }

    fn editor_release(&mut self) {
        if let Some((h, _, before)) = self.dev.editor.drag.take() {
            let e = &mut self.dev.editor;
            if before != e.data {
                e.undo.push(before);
                e.redo.clear();
            }
            e.sel = Some(h);
            self.editor_changed();
        }
        self.dev.editor.rect_start = None;
    }

    fn editor_mouse(&mut self, input: &Input, p: (i32, i32)) {
        let tool = self.dev.editor.tool;
        // dragging
        if let Some((h, start, _)) = self.dev.editor.drag.clone() {
            if input.down[LEFT] {
                match &h {
                    Handle::ImagePos(o) => {
                        // relative move
                        let orig =
                            self.dev.editor.drag.as_ref().unwrap().2.objects.get(o).and_then(|g| g.pos);
                        if let Some(op) = orig {
                            self.dev.editor.move_handle(&h, (op.0 + p.0 - start.0, op.1 + p.1 - start.1));
                        }
                    }
                    Handle::WalkTo(o) if tool == Tool::WalkTo => {
                        let (dx, dy) = (p.0 - start.0, p.1 - start.1);
                        if dx.abs().max(dy.abs()) > 4
                            && let Some(g) = self.dev.editor.data.objects.get_mut(o)
                        {
                            g.face = Some(Dir::from_vec(dx as f32, dy as f32 * 1.6));
                        }
                    }
                    _ => self.dev.editor.move_handle(&h, p),
                }
                let e = &self.dev.editor;
                self.game.set_room_data(&e.room, e.data.clone());
            }
            if input.released[LEFT] || !input.down[LEFT] {
                self.editor_release();
            }
            return;
        }
        if tool == Tool::RectHotspot {
            if input.pressed[LEFT] {
                if self.dev.editor.cur_obj.is_none() {
                    self.log("room editor: choose an object in the list first");
                } else {
                    self.dev.editor.rect_start = Some(p);
                }
            }
            if input.released[LEFT]
                && let Some((x0, y0)) = self.dev.editor.rect_start.take()
                && (p.0 - x0).abs() >= 2
                && (p.1 - y0).abs() >= 2
            {
                let (a, b) = ((x0.min(p.0), y0.min(p.1)), (x0.max(p.0), y0.max(p.1)));
                self.dev.editor.checkpoint();
                if let Some(poly) = self.dev.editor.poly_mut() {
                    *poly = vec![Point(a.0, a.1), Point(b.0, a.1), Point(b.0, b.1), Point(a.0, b.1)];
                }
                self.editor_changed();
            }
            return;
        }
        if input.wheel != 0.0 && tool == Tool::Scale {
            let e = &mut self.dev.editor;
            if let Some(s) = &mut e.data.scale {
                let pt =
                    if (p.1 - s.far.y).abs() < (p.1 - s.near.y).abs() { &mut s.far } else { &mut s.near };
                pt.scale =
                    ((pt.scale + input.wheel.signum() * 0.05) * 100.0).round().clamp(5.0, 400.0) / 100.0;
                self.editor_changed();
            }
            return;
        }
        let right = input.pressed[RIGHT];
        if !input.pressed[LEFT] && !right {
            return;
        }
        let before = self.dev.editor.data.clone();
        let start_drag = |e: &mut super::editor::Editor, h: Handle| {
            e.sel = Some(h.clone());
            e.drag = Some((h, p, before.clone()));
        };
        match tool {
            Tool::Select => {
                let h = self.dev.editor.find_handle(p);
                if right {
                    if let Some(h) = h
                        && self.dev.editor.delete_handle(&h)
                    {
                        self.dev.editor.undo.push(before.clone());
                        self.dev.editor.redo.clear();
                        self.dev.editor.sel = None;
                        self.editor_changed();
                    }
                } else if let Some(h) = h {
                    match &h {
                        Handle::HotspotPt(o, _) | Handle::WalkTo(o) => {
                            self.dev.editor.cur_obj = Some(o.clone())
                        }
                        Handle::AreaPt(a, hole, _) => {
                            self.dev.editor.cur_area = Some(*a);
                            self.dev.editor.cur_hole = *hole;
                        }
                        Handle::Spawn(s) => self.dev.editor.cur_spawn = Some(s.clone()),
                        _ => {}
                    }
                    start_drag(&mut self.dev.editor, h);
                } else {
                    // choose what is under the mouse
                    let d = &self.dev.editor.data;
                    let hit = d
                        .objects
                        .iter()
                        .rev()
                        .find(|(_, g)| {
                            g.hotspot.as_ref().is_some_and(|h| point_in_polygon(h, p.0 as f32, p.1 as f32))
                        })
                        .map(|(k, _)| k.clone());
                    let area =
                        d.walk_areas.iter().position(|a| point_in_polygon(&a.outer, p.0 as f32, p.1 as f32));
                    if hit.is_some() {
                        self.dev.editor.cur_obj = hit;
                    } else if area.is_some() {
                        self.dev.editor.cur_area = area;
                        self.dev.editor.cur_hole = None;
                    }
                    self.dev.editor.sel = None;
                }
            }
            Tool::Hotspot | Tool::WalkArea | Tool::Hole => {
                let e = &mut self.dev.editor;
                if tool == Tool::Hotspot && e.cur_obj.is_none() {
                    self.log("room editor: choose an object in the list first");
                    return;
                }
                if tool == Tool::WalkArea && e.cur_area.is_none() && !right {
                    let n = e.data.walk_areas.len();
                    let mut id = format!("area{}", n + 1);
                    while e.data.walk_areas.iter().any(|a| a.id == id) {
                        id.push('_');
                    }
                    e.data.walk_areas.push(WalkArea {
                        id,
                        outer: Vec::new(),
                        holes: Vec::new(),
                        enabled: true,
                        footsteps: None,
                    });
                    e.cur_area = Some(n);
                }
                if tool == Tool::Hole && !right {
                    let Some(a) = e.cur_area.and_then(|a| e.data.walk_areas.get_mut(a)) else {
                        self.log("room editor: choose a walk area first");
                        return;
                    };
                    if e.cur_hole.is_none_or(|h| h >= a.holes.len()) {
                        a.holes.push(Vec::new());
                        e.cur_hole = Some(a.holes.len() - 1);
                    }
                }
                let (obj, area, hole) = (e.cur_obj.clone(), e.cur_area, e.cur_hole);
                let mk = |i: usize| match tool {
                    Tool::Hotspot => Handle::HotspotPt(obj.clone().unwrap_or_default(), i),
                    Tool::WalkArea => Handle::AreaPt(area.unwrap_or(0), None, i),
                    _ => Handle::AreaPt(area.unwrap_or(0), hole, i),
                };
                let Some(poly) = e.poly_mut() else { return };
                let hit = poly.iter().position(|q| near((q.0, q.1), p, 3));
                if right {
                    if let Some(i) = hit {
                        poly.remove(i);
                        e.undo.push(before.clone());
                        e.redo.clear();
                        e.sel = None;
                        self.editor_changed();
                    }
                    return;
                }
                let i = match hit {
                    Some(i) => i,
                    None => {
                        let at = if poly.len() >= 3 { edge_at(poly, p).map(|i| i + 1) } else { None };
                        let i = at.unwrap_or(poly.len());
                        poly.insert(i, Point(p.0, p.1));
                        i
                    }
                };
                start_drag(e, mk(i));
                self.editor_changed();
            }
            Tool::WalkTo => {
                let Some(o) = self.editor_object() else { return };
                if right {
                    return;
                }
                let e = &mut self.dev.editor;
                e.data.objects.entry(o.clone()).or_default().walk_to = Some(Point(p.0, p.1));
                start_drag(e, Handle::WalkTo(o));
                self.editor_changed();
            }
            Tool::Baseline => {
                let Some(o) = self.editor_object() else { return };
                let e = &mut self.dev.editor;
                e.checkpoint();
                e.data.objects.entry(o).or_default().baseline = if right { None } else { Some(p.1) };
                self.editor_changed();
            }
            Tool::ImagePos => {
                let Some(o) = self.editor_object() else { return };
                if right {
                    return;
                }
                let e = &mut self.dev.editor;
                let g = e.data.objects.entry(o.clone()).or_default();
                if g.pos.is_none() {
                    g.pos = Some(Point(p.0, p.1));
                }
                start_drag(e, Handle::ImagePos(o));
                self.editor_changed();
            }
            Tool::Spawn => {
                let e = &mut self.dev.editor;
                let hit = e
                    .data
                    .spawns
                    .iter()
                    .find(|(_, s)| near((s.pos.0, s.pos.1), p, 3))
                    .map(|(k, _)| k.clone());
                if right {
                    if let Some(s) = hit {
                        e.checkpoint();
                        e.data.spawns.remove(&s);
                        e.cur_spawn = None;
                        self.editor_changed();
                    }
                    return;
                }
                let id = match hit {
                    Some(s) => s,
                    None => {
                        let typed = e.id_input.text.trim().to_string();
                        let mut id = if typed.is_empty() {
                            format!("spawn{}", e.data.spawns.len() + 1)
                        } else {
                            typed
                        };
                        while e.data.spawns.contains_key(&id) {
                            id.push('_');
                        }
                        e.data.spawns.insert(id.clone(), Spawn { pos: Point(p.0, p.1), face: Dir::Front });
                        e.id_input.set("");
                        id
                    }
                };
                e.cur_spawn = Some(id.clone());
                start_drag(e, Handle::Spawn(id));
                self.editor_changed();
            }
            Tool::Scale => {
                if right {
                    return;
                }
                let e = &mut self.dev.editor;
                if e.data.scale.is_none() {
                    e.data.scale = Some(ScaleDef {
                        far: ScalePoint { y: (p.1 - 40).max(0), scale: 0.6 },
                        near: ScalePoint { y: p.1, scale: 1.0 },
                    });
                    self.editor_changed();
                    return;
                }
                let s = e.data.scale.unwrap();
                let h = if (p.1 - s.far.y).abs() <= (p.1 - s.near.y).abs() {
                    Handle::ScaleFar
                } else {
                    Handle::ScaleNear
                };
                start_drag(e, h.clone());
                e.move_handle(&h, p);
                self.editor_changed();
            }
            Tool::RectHotspot => {}
        }
    }

    /// The room editor's panel below the stage: a status line, tools, the list of objects (walk
    /// areas, spawns), the chosen one's properties and a hint for the tool.
    pub(crate) fn editor_panel(&mut self, input: &Input, c: &mut Bitmap) {
        let theme = self.dev_theme.clone();
        let room = self.dev.editor.room.clone();
        let defined: Vec<String> = self
            .game
            .defs
            .room(&room)
            .map(|r| r.objects.iter().map(|o| o.id.clone()).collect())
            .unwrap_or_default();
        let mut ids: Vec<String> = defined.clone();
        for k in self.dev.editor.data.objects.keys() {
            if !ids.contains(k) {
                ids.push(k.clone());
            }
        }
        let (mx, my) = self.mouse;
        let at = self.layout.stage.contains(mx, my).then(|| self.view.to_room(mx, my));
        enum A {
            Tool(Tool),
            Save,
            Undo,
            Redo,
            Play,
            Magnifier,
            Obj(String),
            NewObj(String),
            Area(usize),
            NewArea,
            DelArea,
            AreaEnabled,
            Surface(String),
            Spawn(String),
            SpawnFace,
            Face,
            ClearGeom,
            ClearBaseline,
        }
        let mut acts = Vec::new();
        let e = &mut self.dev.editor;
        let data = e.data.clone();
        {
            let mut ui = Ui::new(c, &self.dev_font, input, &theme);
            let lh = ui.font.line_h;
            let r = self.layout.panel;
            ui.panel(r, theme.background, None);
            ui.c.hline(r.x, r.right() - 1, r.y, theme.border);
            let inner = Rect::new(r.x + 2, r.y + 2, r.w - 4, r.h - 3);
            let (status, body) = inner.split_top(lh, 1);
            let (hint, main) = body.split_bottom(lh, 1);
            let fb = ButtonOpts { framed: true, ..Default::default() };

            // status line: room, tool, mouse; buttons on the right
            let mut x = status.right();
            for (name, act, on) in [
                ("Play", 3, false),
                ("Lens", 4, e.magnifier),
                ("Save", 0, e.dirty()),
                ("Redo", 2, false),
                ("Undo", 1, false),
            ] {
                let w = ui.font.width(name) + 4;
                x -= w;
                let o = ButtonOpts { highlight: on, align: Align::Center, ..Default::default() };
                if ui.button(Rect::new(x, status.y, w, lh), name, o) {
                    acts.push(
                        [A::Save, A::Undo, A::Redo, A::Play, A::Magnifier].into_iter().nth(act).unwrap(),
                    );
                }
                x -= 3;
            }
            let tool = TOOLS.iter().find(|t| t.0 == e.tool).map(|t| t.1).unwrap_or("");
            let pos = at.map(|(x, y)| format!("{x},{y}")).unwrap_or_default();
            let left = Rect::new(status.x, status.y, x - status.x, lh);
            let title = format!("{room}{} {tool} {pos}", if e.dirty() { "*" } else { "" });
            ui.label(left, &title, theme.accent, Align::Left);
            ui.label(hint, e.tool.hint(), theme.text_dim, Align::Left);

            // tools: two columns
            let (tools, rest) = main.split_left(2 * 46 + 1, 3);
            for (i, (t, name)) in TOOLS.iter().enumerate() {
                let b = Rect::new(
                    tools.x + (i as i32 % 2) * 47,
                    tools.y + (i as i32 / 2) * (BUTTON_H + 1),
                    46,
                    BUTTON_H,
                );
                if ui.button(b, name, ButtonOpts { highlight: e.tool == *t, ..fb }) {
                    acts.push(A::Tool(*t));
                }
            }

            // the list: walk areas, spawns or objects, by tool; a new id below it
            let (mid, props) = rest.split_left(100, 3);
            let (id_r, list_r) = mid.split_bottom(BUTTON_H, 1);
            let pick = |cur: bool, level: usize| {
                Some(if cur { theme.highlight } else { [theme.text, theme.warning, theme.error][level] })
            };
            let (items, scroll): (Vec<ListItem>, &mut Scroll) = match e.tool {
                Tool::WalkArea | Tool::Hole => (
                    data.walk_areas
                        .iter()
                        .enumerate()
                        .map(|(i, a)| ListItem {
                            text: format!("{}{}", a.id, if a.enabled { "" } else { " (off)" }),
                            color: pick(e.cur_area == Some(i), 0),
                            ..Default::default()
                        })
                        .collect(),
                    &mut e.list_scroll,
                ),
                Tool::Spawn => (
                    data.spawns
                        .keys()
                        .map(|id| ListItem {
                            text: id.clone(),
                            color: pick(e.cur_spawn.as_deref() == Some(id), 0),
                            ..Default::default()
                        })
                        .collect(),
                    &mut e.list_scroll,
                ),
                _ => (
                    ids.iter()
                        .map(|id| {
                            let (mark, level) = obj_status(defined.contains(id), data.objects.get(id));
                            ListItem {
                                text: id.clone(),
                                bullet: Some(mark.into()),
                                color: pick(e.cur_obj.as_deref() == Some(id), level as usize),
                                ..Default::default()
                            }
                        })
                        .collect(),
                    &mut e.obj_scroll,
                ),
            };
            ui.panel(list_r, theme.input_bg, Some(theme.border));
            let resp =
                ui.list(list_r.inset(1), &items, scroll, (theme.text, theme.text_hover, theme.text_dim));
            if let Some(i) = resp.clicked {
                acts.push(match e.tool {
                    Tool::WalkArea | Tool::Hole => A::Area(i),
                    Tool::Spawn => A::Spawn(data.spawns.keys().nth(i).cloned().unwrap_or_default()),
                    _ => A::Obj(ids[i].clone()),
                });
            }
            if let Some(id) = ui.text_input(id_r, &mut e.id_input, "new id:") {
                acts.push(A::NewObj(id));
            }

            // properties of the chosen object, walk area or spawn
            let mut y = props.y;
            let mut line = |ui: &mut Ui, s: &str, col: u32| {
                ui.label(Rect::new(props.x, y, props.w, lh), s, col, Align::Left);
                y += lh;
            };
            let buttons = |n: i32| {
                let w = (props.w - (n - 1) * 2) / n;
                (0..n).map(move |i| Rect::new(props.x + i * (w + 2), props.bottom() - BUTTON_H, w, BUTTON_H))
            };
            let pt = |p: Option<Point>| p.map(|p| format!("{},{}", p.0, p.1)).unwrap_or("-".into());
            match e.tool {
                Tool::WalkArea | Tool::Hole => {
                    let mut b = buttons(3);
                    if ui.button(b.next().unwrap(), "+ area", fb) {
                        acts.push(A::NewArea);
                    }
                    match e.cur_area.and_then(|i| data.walk_areas.get(i)) {
                        Some(a) => {
                            let holes = e.cur_hole.map(|h| format!(", hole {h}")).unwrap_or_default();
                            line(&mut ui, &format!("{}{holes}", a.id), theme.accent);
                            line(
                                &mut ui,
                                &format!("{} points, {} holes", a.outer.len(), a.holes.len()),
                                theme.text,
                            );
                            let surface = a.footsteps.clone().unwrap_or("(room default)".into());
                            line(&mut ui, &format!("surface: {surface}"), theme.text_dim);
                            let sr = Rect::new(props.x, y + 1, props.w, BUTTON_H);
                            if let Some(s) = ui.text_input(sr, &mut e.surface_input, "steps:") {
                                acts.push(A::Surface(s));
                            }
                            if ui.button(b.next().unwrap(), "delete", fb) {
                                acts.push(A::DelArea);
                            }
                            if ui.button(b.next().unwrap(), "on/off", fb) {
                                acts.push(A::AreaEnabled);
                            }
                        }
                        None => line(&mut ui, "new area: click the stage", theme.text_dim),
                    }
                }
                Tool::Spawn => match e.cur_spawn.as_ref().and_then(|s| Some((s, data.spawns.get(s)?))) {
                    Some((id, s)) => {
                        line(&mut ui, id, theme.accent);
                        line(
                            &mut ui,
                            &format!("at {},{} facing {}", s.pos.0, s.pos.1, s.face.name()),
                            theme.text,
                        );
                        if ui.button(buttons(3).next().unwrap(), "turn", fb) {
                            acts.push(A::SpawnFace);
                        }
                    }
                    None => line(&mut ui, "new spawns take the id", theme.text_dim),
                },
                Tool::Scale => match &data.scale {
                    Some(s) => {
                        line(&mut ui, "scale lines", theme.accent);
                        line(&mut ui, &format!("far  y {}  x{:.2}", s.far.y, s.far.scale), theme.text);
                        line(&mut ui, &format!("near y {}  x{:.2}", s.near.y, s.near.scale), theme.text);
                    }
                    None => line(&mut ui, "click the stage to add them", theme.text_dim),
                },
                _ => match &e.cur_obj {
                    None => line(&mut ui, "choose an object", theme.text_dim),
                    Some(o) => {
                        line(&mut ui, o, if defined.contains(o) { theme.accent } else { theme.error });
                        let g = data.objects.get(o).cloned().unwrap_or_default();
                        let pts = g.hotspot.as_ref().map_or(0, |h| h.len());
                        line(&mut ui, &format!("hotspot {pts} points"), theme.text);
                        line(&mut ui, &format!("image {}", pt(g.pos)), theme.text);
                        let face = g.face.map(|f| f.name()).unwrap_or("");
                        line(&mut ui, &format!("walk to {} {face}", pt(g.walk_to)), theme.text);
                        let base = g.baseline.map(|b| b.to_string()).unwrap_or("-".into());
                        line(&mut ui, &format!("baseline {base}"), theme.text);
                        let mut b = buttons(3);
                        for (name, act) in
                            [("turn", A::Face), ("no base", A::ClearBaseline), ("delete", A::ClearGeom)]
                        {
                            if ui.button(b.next().unwrap(), name, fb) {
                                acts.push(act);
                            }
                        }
                    }
                },
            }
        }
        for a in acts {
            let e = &mut self.dev.editor;
            match a {
                A::Tool(t) => {
                    e.tool = t;
                    if t != Tool::Hole {
                        e.cur_hole = None;
                    }
                }
                A::Save => self.editor_save(),
                A::Undo => self.editor_undo(false),
                A::Redo => self.editor_undo(true),
                A::Play => self.editor_close(),
                A::Magnifier => e.magnifier = !e.magnifier,
                A::Obj(o) => {
                    let no_hotspot =
                        e.data.objects.get(&o).and_then(|g| g.hotspot.as_ref()).is_none_or(|h| h.is_empty());
                    e.cur_obj = Some(o);
                    if no_hotspot && e.tool == Tool::Select {
                        e.tool = Tool::Hotspot;
                    }
                }
                A::NewObj(id) => {
                    let id = id.trim().to_string();
                    if id.is_empty() {
                        continue;
                    }
                    e.checkpoint();
                    e.data.objects.entry(id.clone()).or_default();
                    e.cur_obj = Some(id.clone());
                    e.tool = Tool::Hotspot;
                    self.editor_changed();
                    if !defined.contains(&id) {
                        let stub =
                            format!("{id}: {{\n  name: \"{}\",\n  lookAt: \"It's a {}.\",\n}},", id, id);
                        self.log(format!(
                            "room editor: new object '{id}' – add it to the room's objects in JS:"
                        ));
                        for l in stub.lines() {
                            self.log(format!("  {l}"));
                        }
                    }
                }
                A::Area(i) => {
                    e.cur_area = Some(i);
                    e.cur_hole = None;
                    let s = e.data.walk_areas.get(i).and_then(|a| a.footsteps.clone()).unwrap_or_default();
                    e.surface_input.set(&s);
                }
                A::NewArea => {
                    e.cur_area = None;
                    e.tool = Tool::WalkArea;
                }
                A::DelArea => {
                    if let Some(i) = e.cur_area.take()
                        && i < e.data.walk_areas.len()
                    {
                        e.checkpoint();
                        e.data.walk_areas.remove(i);
                        e.cur_hole = None;
                        self.editor_changed();
                    }
                }
                A::AreaEnabled => {
                    if let Some(a) = e.cur_area.and_then(|i| e.data.walk_areas.get(i)).map(|a| a.enabled) {
                        e.checkpoint();
                        let i = e.cur_area.unwrap();
                        e.data.walk_areas[i].enabled = !a;
                        self.editor_changed();
                    }
                }
                A::Surface(s) => {
                    if let Some(i) = e.cur_area
                        && i < e.data.walk_areas.len()
                    {
                        e.checkpoint();
                        let s = s.trim();
                        e.data.walk_areas[i].footsteps = (!s.is_empty()).then(|| s.to_string());
                        e.surface_input.set(s);
                        self.editor_changed();
                    }
                }
                A::Spawn(s) => {
                    e.cur_spawn = Some(s.clone());
                    e.sel = Some(Handle::Spawn(s));
                }
                A::SpawnFace => {
                    if let Some(s) = e.cur_spawn.clone() {
                        e.checkpoint();
                        if let Some(sp) = e.data.spawns.get_mut(&s) {
                            sp.face = next_dir(sp.face);
                        }
                        self.editor_changed();
                    }
                }
                A::Face => {
                    if let Some(o) = e.cur_obj.clone() {
                        e.checkpoint();
                        let g = e.data.objects.entry(o).or_default();
                        g.face = Some(next_dir(g.face.unwrap_or(Dir::Front)));
                        self.editor_changed();
                    }
                }
                A::ClearBaseline => {
                    if let Some(o) = e.cur_obj.clone() {
                        e.checkpoint();
                        e.data.objects.entry(o).or_default().baseline = None;
                        self.editor_changed();
                    }
                }
                A::ClearGeom => {
                    if let Some(o) = e.cur_obj.clone() {
                        e.checkpoint();
                        e.data.objects.remove(&o);
                        e.sel = None;
                        self.editor_changed();
                    }
                }
            }
        }
    }
}

fn next_dir(d: Dir) -> Dir {
    match d {
        Dir::Front => Dir::Left,
        Dir::Left => Dir::Back,
        Dir::Back => Dir::Right,
        Dir::Right => Dir::Front,
    }
}

/// ×2 lens around the cursor, drawn in the corner away from it.
fn magnify(c: &mut Bitmap, stage: Rect, mx: i32, my: i32) {
    let (w, h) = (40, 30);
    let src = c.crop(Rect::new(mx - w / 2, my - h / 2, w, h));
    let x0 = if mx < stage.x + stage.w / 2 { stage.right() - w * 2 - 2 } else { stage.x + 2 };
    let y0 = stage.y + 2;
    for y in 0..h * 2 {
        for x in 0..w * 2 {
            c.set(x0 + x, y0 + y, src.get(x / 2, y / 2) | 0xff000000);
        }
    }
    c.stroke_rect(Rect::new(x0 - 1, y0 - 1, w * 2 + 2, h * 2 + 2), 0xffffffff);
    c.plot(x0 + w, y0 + h, 0xffff0000);
}

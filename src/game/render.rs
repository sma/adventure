//! Drawing the stage: background, layers, objects and actors sorted by baseline, speech,
//! placeholders for missing assets; and hit testing in the same order.

use super::{Game, Target};
use crate::assets::Assets;
use crate::gfx::{
    Bitmap, BlitOpts, Rect, bounds, color_for_name, parse_color, point_in_polygon, polygon_area, rgb, shade,
};
use crate::text::{Align, Font, Style};
use crate::world::Dir;
use std::rc::Rc;

/// Where the stage is on screen and what part of the room it shows.
#[derive(Clone, Copy, Debug, Default)]
pub struct StageView {
    pub rect: Rect,
    pub cam: (i32, i32),
}

impl StageView {
    pub fn to_room(&self, sx: i32, sy: i32) -> (i32, i32) {
        (sx - self.rect.x + self.cam.0, sy - self.rect.y + self.cam.1)
    }
    pub fn to_screen(&self, rx: i32, ry: i32) -> (i32, i32) {
        (rx - self.cam.0 + self.rect.x, ry - self.cam.1 + self.rect.y)
    }
}

/// One thing on the stage, in draw order.
enum Item {
    Object { id: String, img: ObjImage, rect: Option<Rect>, hotspot: bool },
    Actor { id: String },
    Layer { img: Rc<Bitmap>, x: i32, y: i32 },
}

/// How an actor looks right now.
pub struct ActorLook {
    pub img: Option<Rc<Bitmap>>,
    pub flip: bool,
    /// Room rectangle covered by the actor.
    pub rect: Rect,
}

const PLACEHOLDER: u32 = 0xffff00ff;
/// Distance of speech lines from the stage edges.
const SPEECH_MARGIN: i32 = 4;
/// Distance of speech lines above the speaker's head.
const SPEECH_GAP: i32 = 12;
/// Space between speech lines and the edges of their backdrop.
const SPEECH_PAD: i32 = 2;
/// The backdrop behind speech lines (black, 45% opaque).
const SPEECH_BG: u32 = 0x7300_0000;

/// An object's image with the source rectangle of the current animation frame.
pub type ObjImage = Option<(Rc<Bitmap>, Option<Rect>)>;

impl Game {
    /// Current image (and source rect of an animation frame) of an object.
    pub fn object_image(&self, assets: &mut Assets, room: &str, obj: &str) -> (ObjImage, Option<(i32, i32)>) {
        let Some(def) = self.defs.object(room, obj) else { return (None, None) };
        let state = self.object_state(room, obj);
        let Some(sd) = def.state_def(state.as_deref()) else { return (None, None) };
        let Some(path) = &sd.image else { return (None, None) };
        let Some(img) = assets.image(path) else { return (None, Some(sd.size.unwrap_or((24, 24)))) };
        match sd.frame_size {
            None => (Some((img.clone(), None)), Some((img.w, img.h))),
            Some((fw, fh)) => {
                let cols = (img.w / fw.max(1)).max(1);
                let count = (cols * (img.h / fh.max(1)).max(1)) as usize;
                let frames: Vec<usize> = sd.frames.clone().unwrap_or_else(|| (0..count).collect());
                let key = crate::world::object_key(room, obj);
                let t = self.rt.obj_anim.get(&key).copied().unwrap_or(self.world.time as f32 / 1000.0);
                let n = frames.len().max(1);
                let f = (t * sd.fps) as usize;
                let i = frames.get(if sd.looped { f % n } else { f.min(n - 1) }).copied().unwrap_or(0);
                let r = Rect::new((i as i32 % cols) * fw, (i as i32 / cols) * fh, fw, fh);
                (Some((img, Some(r))), Some((fw, fh)))
            }
        }
    }

    /// Looks up the costume frame for an actor (or a placeholder rectangle).
    pub fn actor_look(&mut self, assets: &mut Assets, id: &str) -> Option<ActorLook> {
        let st = self.world.actor(id)?.clone();
        let size = self.defs.actor(id).map_or((20, 44), |d| d.size);
        let scale = self.actor_scale(id);
        let rt = self.rt.actors.get(id).cloned().unwrap_or_default();
        let (moving, t) = (rt.moving, rt.t);
        if let Some(c) = self.actor_costume(id).and_then(|c| assets.costume(&c)) {
            let (kind, at) = rt.current_anim(st.idle.as_deref());
            if let Some(ch) = c.choose(&kind, st.facing) {
                let frame = ch.anim.frames[ch.anim.frame_at(at)].clone();
                let (ax, ay) = ch.anim.anchor;
                let ax = if ch.flip { frame.w - 1 - ax } else { ax };
                let w = ((frame.w as f32 * scale).round() as i32).max(1);
                let h = ((frame.h as f32 * scale).round() as i32).max(1);
                let bob = if ch.bob && moving && ((t * 7.0) as i32) % 2 == 1 { 1 } else { 0 };
                let x = (st.pos.0 - ax as f32 * scale).round() as i32;
                let y = (st.pos.1 - ay as f32 * scale).round() as i32 - bob;
                return Some(ActorLook { img: Some(frame), flip: ch.flip, rect: Rect::new(x, y, w, h) });
            }
        }
        let (w, h) = size;
        let w = ((w as f32 * scale).round() as i32).max(2);
        let h = ((h as f32 * scale).round() as i32).max(4);
        let bob = if moving && ((t * 7.0) as i32) % 2 == 1 { 1 } else { 0 };
        let x = st.pos.0.round() as i32 - w / 2;
        let y = st.pos.1.round() as i32 - h + 1 - bob;
        Some(ActorLook { img: None, flip: st.facing == Dir::Left, rect: Rect::new(x, y, w, h) })
    }

    /// Builds the draw list of the current room (back to front).
    fn stage_items(&mut self, assets: &mut Assets) -> Vec<Item> {
        let room = self.world.room.clone();
        let data = self.room_data(&room).clone();
        let mut back: Vec<Item> = Vec::new();
        // hotspots that draw nothing and have no baseline: part of the background picture
        let mut spots: Vec<(i64, Item)> = Vec::new();
        let mut sorted: Vec<(i32, usize, Item)> = Vec::new();
        for layer in &data.layers {
            let Some(img) = assets.image(&layer.image) else { continue };
            let it = Item::Layer { img, x: layer.pos.0, y: layer.pos.1 };
            match layer.baseline {
                Some(b) => sorted.push((b, sorted.len(), it)),
                None => back.push(it),
            }
        }
        let objects: Vec<_> = self
            .defs
            .room(&room)
            .map(|r| r.objects.iter().map(|o| (o.id.clone(), o.z)).collect())
            .unwrap_or_default();
        for (id, z) in objects {
            if !self.object_visible(&room, &id) {
                continue;
            }
            let geom = data.geom(&id).cloned().unwrap_or_default();
            let (img, size) = self.object_image(assets, &room, &id);
            let rect = match (geom.pos, size) {
                (Some(p), Some((w, h))) => Some(Rect::new(p.0, p.1, w, h)),
                _ => None,
            };
            let hotspot = geom.hotspot.as_ref().is_some_and(|h| h.len() >= 3);
            if rect.is_none() && !hotspot {
                continue;
            }
            let area = match (&geom.hotspot, rect) {
                (Some(h), None) if hotspot => Some(polygon_area(h)),
                _ => None,
            };
            let it = Item::Object { id, img, rect, hotspot };
            match (geom.baseline.or(z), area) {
                (Some(b), _) => sorted.push((b, sorted.len(), it)),
                (None, Some(a)) => spots.push((a, it)),
                (None, None) => back.push(it),
            }
        }
        let actors: Vec<(String, f32)> = self
            .world
            .actors
            .iter()
            .filter(|(_, a)| a.room.as_deref() == Some(room.as_str()) && a.visible)
            .map(|(k, a)| (k.clone(), a.pos.1))
            .collect();
        for (id, y) in actors {
            if self.rt.actors.get(&id).is_some_and(|r| r.appear_delay > 0.0) {
                continue;
            }
            sorted.push((y.round() as i32, sorted.len(), Item::Actor { id }));
        }
        sorted.sort_by_key(|(k, i, _)| (*k, *i));
        // behind everything that is drawn, the larger in the back: the hit test (front to back)
        // then finds a hotspot within another one (a window in a house) before the outer one
        spots.sort_by_key(|(a, _)| std::cmp::Reverse(*a));
        let mut items: Vec<Item> = spots.into_iter().map(|(_, it)| it).collect();
        items.append(&mut back);
        items.extend(sorted.into_iter().map(|(_, _, it)| it));
        items
    }

    /// Room size, corrected from the background image if needed.
    fn sync_room_size(&mut self, assets: &mut Assets) -> Option<Rc<Bitmap>> {
        let room = self.world.room.clone();
        let bg = self.defs.room(&room).and_then(|r| r.background.clone()).and_then(|b| assets.image(&b));
        if let Some(b) = &bg {
            let size = (b.w, b.h);
            if self.room_data(&room).size != size
                && let Some(d) = self.rooms.get_mut(&room)
            {
                d.size = size;
            }
        }
        bg
    }

    pub fn stage_view(&self, rect: Rect) -> StageView {
        StageView { rect, cam: (self.rt.camera.x.round() as i32, self.rt.camera.y.round() as i32) }
    }

    /// Draws the stage into `rect` of `c`.
    pub fn draw_stage(&mut self, assets: &mut Assets, font: &Font, c: &mut Bitmap, rect: Rect) -> StageView {
        let bg = self.sync_room_size(assets);
        let view = self.stage_view(rect);
        let old = c.set_clip(rect.intersect(&c.clip()));
        let (ox, oy) = (rect.x - view.cam.0, rect.y - view.cam.1);
        match &bg {
            Some(b) => c.blit(b, ox, oy),
            None => self.draw_placeholder_bg(font, c, rect, view),
        }
        let items = self.stage_items(assets);
        for it in &items {
            match it {
                Item::Layer { img, x, y } => c.blit(img, ox + x, oy + y),
                Item::Object { id, img, rect: r, .. } => match (img, r) {
                    (Some((img, src)), Some(r)) => {
                        c.draw(img, ox + r.x, oy + r.y, BlitOpts { src: *src, ..Default::default() })
                    }
                    (None, Some(r)) => {
                        let sr = Rect::new(ox + r.x, oy + r.y, r.w, r.h);
                        c.fill_rect(sr, crate::gfx::rgba(255, 0, 255, 70));
                        c.stroke_rect(sr, PLACEHOLDER);
                        let name = self.target_name(&Target::Object(id.clone()));
                        font.draw_in(
                            c,
                            sr.inset(1),
                            &name,
                            0xffffffff,
                            Align::Center,
                            Style::Outline(0xff000000),
                        );
                    }
                    _ => {}
                },
                Item::Actor { id } => self.draw_actor(assets, font, c, id, (ox, oy)),
            }
        }
        self.draw_speech(font, c, rect, (ox, oy));
        c.set_clip(old);
        view
    }

    fn draw_placeholder_bg(&mut self, font: &Font, c: &mut Bitmap, rect: Rect, view: StageView) {
        let room = self.world.room.clone();
        let (w, h) = self.room_data(&room).size;
        let base = shade(color_for_name(&room), 60);
        let horizon = h * 45 / 100;
        for y in 0..h {
            let col = if y < horizon {
                shade(base, 70 + (y * 60 / horizon.max(1)) as u32)
            } else {
                shade(base, 150)
            };
            c.hline(rect.x - view.cam.0, rect.x - view.cam.0 + w - 1, rect.y - view.cam.1 + y, col);
        }
        // grid every 32 px for orientation while scrolling
        for x in (0..w).step_by(32) {
            let sx = rect.x - view.cam.0 + x;
            c.vline(sx, rect.y - view.cam.1 + horizon, rect.y - view.cam.1 + h - 1, shade(base, 120));
        }
        // walk areas, faintly
        let data = self.room_data(&room).clone();
        for a in data.walk_areas.iter().filter(|a| a.enabled) {
            let pts: Vec<(i32, i32)> =
                a.outer.iter().map(|p| (p.0 + rect.x - view.cam.0, p.1 + rect.y - view.cam.1)).collect();
            c.fill_polygon(&pts, crate::gfx::rgba(255, 255, 255, 28));
            for hole in &a.holes {
                let pts: Vec<(i32, i32)> =
                    hole.iter().map(|p| (p.0 + rect.x - view.cam.0, p.1 + rect.y - view.cam.1)).collect();
                c.fill_polygon(&pts, shade(base, 110));
            }
        }
        // hotspots without a picture, so the room can be played without art
        for (id, g) in &data.objects {
            let Some(h) = &g.hotspot else { continue };
            if self.defs.object(&room, id).is_none() || !self.object_visible(&room, id) {
                continue;
            }
            let pts: Vec<(i32, i32)> =
                h.iter().map(|p| (p.0 + rect.x - view.cam.0, p.1 + rect.y - view.cam.1)).collect();
            c.fill_polygon(&pts, crate::gfx::rgba(255, 230, 160, 22));
            c.stroke_polygon(&pts, crate::gfx::rgba(255, 230, 160, 60), true);
        }
        let name = self.defs.room(&room).map(|r| r.name.clone()).filter(|n| !n.is_empty()).unwrap_or(room);
        let label = format!("{name} (no background)");
        let tw = font.width(&label);
        font.draw_styled(
            c,
            rect.x + (rect.w - tw) / 2,
            rect.y + 6,
            &label,
            rgb(230, 230, 230),
            Style::Shadow(0xff000000),
        );
    }

    fn draw_actor(
        &mut self,
        assets: &mut Assets,
        font: &Font,
        c: &mut Bitmap,
        id: &str,
        (ox, oy): (i32, i32),
    ) {
        let Some(look) = self.actor_look(assets, id) else { return };
        let r = Rect::new(look.rect.x + ox, look.rect.y + oy, look.rect.w, look.rect.h);
        let opacity = self.defs.actor(id).map_or(1.0, |d| d.opacity);
        let opacity = (opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
        match &look.img {
            Some(img) => c.draw(
                img,
                r.x,
                r.y,
                BlitOpts { size: Some((r.w, r.h)), flip_x: look.flip, opacity, ..Default::default() },
            ),
            None => {
                let col = self
                    .defs
                    .actor(id)
                    .and_then(|d| d.talk_color.as_deref())
                    .and_then(parse_color)
                    .unwrap_or_else(|| color_for_name(id));
                let head = (r.w * 2 / 3).max(2);
                let hr = Rect::new(r.x + (r.w - head) / 2, r.y, head, head);
                let body = Rect::new(r.x, r.y + head, r.w, r.h - head);
                c.fill_rect(body, shade(col, 170));
                c.stroke_rect(body, shade(col, 90));
                c.fill_rect(hr, rgb(236, 196, 160));
                c.stroke_rect(hr, shade(col, 90));
                let facing = self.world.actor(id).map(|a| a.facing).unwrap_or_default();
                let ey = hr.y + head / 3;
                match facing {
                    Dir::Left => c.set(hr.x + 1, ey, 0xff000000),
                    Dir::Right => c.set(hr.right() - 2, ey, 0xff000000),
                    Dir::Front => {
                        c.set(hr.x + head / 3, ey, 0xff000000);
                        c.set(hr.right() - 1 - head / 3, ey, 0xff000000);
                    }
                    Dir::Back => {}
                }
                if r.h > 24 {
                    let initial: String = id.chars().take(1).collect::<String>().to_uppercase();
                    let tw = font.width(&initial);
                    font.draw(c, body.x + (body.w - tw) / 2 + 1, body.y + 3, &initial, shade(col, 60));
                }
            }
        }
    }

    fn draw_speech(&mut self, font: &Font, c: &mut Bitmap, stage: Rect, (ox, oy): (i32, i32)) {
        let room = self.world.room.clone();
        let mut talks: Vec<(String, String)> = Vec::new();
        for (id, rt) in &self.rt.actors {
            if let Some(t) = &rt.talk
                && self.world.actor(id).is_some_and(|a| a.room.as_deref() == Some(room.as_str()))
                && let Some(line) = t.lines.get(t.index)
            {
                talks.push((id.clone(), line.clone()));
            }
        }
        talks.sort();
        let max_w = 220.min(stage.w - 8);
        for (id, line) in talks {
            let Some(a) = self.world.actor(&id).cloned() else { continue };
            let def = self.defs.actor(&id).cloned();
            let scale = self.actor_scale(&id);
            let h = def.as_ref().map(|d| d.size.1).unwrap_or(44) as f32 * scale;
            let off = def.as_ref().and_then(|d| d.talk_offset).unwrap_or(0);
            let color = def
                .as_ref()
                .and_then(|d| d.talk_color.as_deref())
                .and_then(parse_color)
                .unwrap_or(0xffffffff);
            let lines = font.wrap_balanced(&line, max_w);
            let tw = lines.iter().map(|l| font.width(l)).max().unwrap_or(0);
            let th = lines.len() as i32 * font.line_h;
            let head_x = a.pos.0.round() as i32 + ox;
            let head_y = (a.pos.1 - h).round() as i32 + oy - SPEECH_GAP - off;
            // a margin to the stage edges, so that lines never touch them (min/max, not clamp: a
            // long speech may be higher than the stage)
            let x = (head_x - tw / 2).min(stage.right() - tw - SPEECH_MARGIN).max(stage.x + SPEECH_MARGIN);
            let y = (head_y - th).min(stage.bottom() - th - SPEECH_MARGIN).max(stage.y + SPEECH_MARGIN);
            draw_speech_lines(font, c, (x, y), &lines, color);
        }
        if let Some(t) = &self.rt.message
            && let Some(line) = t.lines.get(t.index)
        {
            let r = Rect::new(stage.x + 20, stage.y + 20, stage.w - 40, stage.h - 40);
            let lines = font.wrap_balanced(line, r.w);
            let tw = lines.iter().map(|l| font.width(l)).max().unwrap_or(0);
            draw_speech_lines(font, c, (r.x + (r.w - tw) / 2, r.y), &lines, 0xffffffff);
        }
    }

    /// A room point where a click hits `t` (tests that play like a player): within its picture or
    /// hotspot, as close to the middle as the hit test allows. `None` if no point hits it.
    pub fn click_point(&mut self, assets: &mut Assets, t: &Target) -> Option<(i32, i32)> {
        let area = match t {
            Target::Item(_) => return None,
            Target::Actor(id) => self.actor_look(assets, id)?.rect,
            Target::Object(id) => {
                let mut r = self.stage_items(assets).into_iter().find_map(|it| match it {
                    Item::Object { id: o, rect: Some(r), .. } if o == *id => Some(r),
                    _ => None,
                });
                let room = self.world.room.clone();
                let hotspot = self.rooms.get(&room).and_then(|d| d.geom(id)).and_then(|g| g.hotspot.as_ref());
                if let Some(b) = hotspot.filter(|h| h.len() >= 3).and_then(|h| bounds(h)) {
                    r = Some(r.map_or(b, |a| a.union(&b)));
                }
                r?
            }
        };
        let (cx, cy) = (area.x + area.w / 2, area.y + area.h / 2);
        let mut best: Option<((i32, i32), i32)> = None;
        for y in (area.y..area.y + area.h).step_by(2) {
            for x in (area.x..area.x + area.w).step_by(2) {
                let d = (x - cx).pow(2) + (y - cy).pow(2);
                if best.is_some_and(|(_, bd)| bd <= d) {
                    continue;
                }
                if self.hit_test(assets, x, y).as_ref() == Some(t) {
                    best = Some(((x, y), d));
                }
            }
        }
        best.map(|(p, _)| p)
    }

    /// What is under a room position (front to back). The active actor is hit only when a verb is
    /// selected ("Look at" yourself); a plain click walks through it to the floor.
    pub fn hit_test(&mut self, assets: &mut Assets, rx: i32, ry: i32) -> Option<Target> {
        let room = self.world.room.clone();
        let self_too = self.rt.sentence.verb.as_deref().is_some_and(|v| v != "walkTo");
        let pixel = self.defs.game.hit_test == "pixel";
        let items = self.stage_items(assets);
        for it in items.iter().rev() {
            match it {
                Item::Actor { id } => {
                    if (*id == self.world.active_actor && !self_too)
                        || self.defs.actor(id).is_some_and(|d| !d.touchable)
                    {
                        continue;
                    }
                    if let Some(look) = self.actor_look(assets, id)
                        && look.rect.contains(rx, ry)
                    {
                        if let Some(img) = &look.img
                            && pixel
                        {
                            let s = img.w as f32 / look.rect.w.max(1) as f32;
                            let mut lx = ((rx - look.rect.x) as f32 * s) as i32;
                            if look.flip {
                                lx = img.w - 1 - lx;
                            }
                            let ly = ((ry - look.rect.y) as f32 * s) as i32;
                            if crate::gfx::alpha(img.get(lx, ly)) < 128 {
                                continue;
                            }
                        }
                        return Some(Target::Actor(id.clone()));
                    }
                }
                Item::Object { id, img, rect, hotspot } => {
                    if !self.object_touchable(&room, id) {
                        continue;
                    }
                    let hit = if *hotspot {
                        let poly =
                            self.rooms[&room].geom(id).and_then(|g| g.hotspot.clone()).unwrap_or_default();
                        point_in_polygon(&poly, rx as f32, ry as f32)
                    } else if let Some(r) = rect {
                        r.contains(rx, ry)
                            && match img {
                                Some((img, src)) if pixel => {
                                    let (sx, sy) = src.map(|s| (s.x, s.y)).unwrap_or((0, 0));
                                    crate::gfx::alpha(img.get(sx + rx - r.x, sy + ry - r.y)) >= 128
                                }
                                _ => true,
                            }
                    } else {
                        false
                    };
                    if hit {
                        return Some(Target::Object(id.clone()));
                    }
                }
                Item::Layer { .. } => {}
            }
        }
        None
    }
}

/// Draws speech lines centered under each other, their block's top-left at `(x, y)`, on a backdrop.
fn draw_speech_lines(font: &Font, c: &mut Bitmap, (x, y): (i32, i32), lines: &[String], color: u32) {
    let tw = lines.iter().map(|l| font.width(l)).max().unwrap_or(0);
    let th = lines.len() as i32 * font.line_h;
    c.fill_rect(
        Rect::new(x - SPEECH_PAD, y - SPEECH_PAD, tw + 2 * SPEECH_PAD, th + 2 * SPEECH_PAD),
        SPEECH_BG,
    );
    font.draw_lines(c, x, y, tw, lines, color, Align::Center, Style::Outline(0xff000000));
}

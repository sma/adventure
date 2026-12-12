//! Debug overlays on the game window (F4, always on in the room editor): hotspots, walk areas,
//! baselines, walk-to points, spawns, scale lines, actor paths.

use crate::assets::Assets;
use crate::game::{Game, StageView};
use crate::gfx::{Bitmap, Rect, rgb};
use crate::room::RoomData;
use crate::text::Font;

pub const HOTSPOT: u32 = 0xffffe040;
pub const HOTSPOT_SEL: u32 = 0xffffffff;
pub const WALK: u32 = 0xff40e060;
pub const HOLE: u32 = 0xffff5050;
pub const DISABLED: u32 = 0xff707070;
pub const BASELINE: u32 = 0xff50a0ff;
pub const WALKTO: u32 = 0xff40ffff;
pub const SPAWN: u32 = 0xffff60ff;
pub const SCALE: u32 = 0xffffa040;

pub fn cross(c: &mut Bitmap, x: i32, y: i32, col: u32) {
    c.hline(x - 2, x + 2, y, col);
    c.vline(x, y - 2, y + 2, col);
}

pub fn handle(c: &mut Bitmap, x: i32, y: i32, col: u32, selected: bool) {
    let r = Rect::new(x - 1, y - 1, 3, 3);
    if selected {
        c.stroke_rect(Rect::new(x - 2, y - 2, 5, 5), 0xffffffff);
    }
    c.fill_rect(r, col);
}

/// Draws all overlays for `data` (the current room) into the stage area. Labels stay below `top`
/// (the menu bar covers the stage above it).
pub fn draw(
    game: &mut Game,
    assets: &mut Assets,
    data: &RoomData,
    font: &Font,
    c: &mut Bitmap,
    view: StageView,
    highlight: Option<&str>,
    handles: bool,
    top: i32,
) {
    let old = c.set_clip(view.rect.intersect(&c.clip()));
    let tx = |x: i32, y: i32| view.to_screen(x, y);
    let room = game.world.room.clone();
    // walk areas
    for a in &data.walk_areas {
        let enabled =
            game.world.rooms.get(&room).and_then(|r| r.walk_areas.get(&a.id)).copied().unwrap_or(a.enabled);
        let col = if enabled { WALK } else { DISABLED };
        let pts: Vec<(i32, i32)> = a.outer.iter().map(|p| tx(p.0, p.1)).collect();
        c.stroke_polygon(&pts, col, true);
        for h in &a.holes {
            let pts: Vec<(i32, i32)> = h.iter().map(|p| tx(p.0, p.1)).collect();
            c.stroke_polygon(&pts, HOLE, true);
            if handles {
                for p in &pts {
                    handle(c, p.0, p.1, HOLE, false);
                }
            }
        }
        if handles {
            for p in &pts {
                handle(c, p.0, p.1, col, false);
            }
        }
        if let Some(p) = pts.first() {
            let label = match &a.footsteps {
                Some(f) => format!("{} ({f})", a.id),
                None => a.id.clone(),
            };
            font.draw(c, p.0 + 2, p.1 + 1, &label, col);
        }
    }
    // objects
    for (id, g) in &data.objects {
        let sel = highlight == Some(id.as_str());
        let col = if sel { HOTSPOT_SEL } else { HOTSPOT };
        let label_y = |y: i32| (y - font.line_h).max(view.rect.y + top);
        if let Some(h) = &g.hotspot {
            let pts: Vec<(i32, i32)> = h.iter().map(|p| tx(p.0, p.1)).collect();
            c.stroke_polygon(&pts, col, true);
            if handles || sel {
                for p in &pts {
                    handle(c, p.0, p.1, col, false);
                }
            }
            if let Some(p) = pts.first() {
                font.draw(c, p.0 + 1, label_y(p.1), id, col);
            }
        }
        if let Some(p) = g.pos {
            let (_, size) = game.object_image(assets, &room, id);
            let (w, h) = size.unwrap_or((16, 16));
            let (sx, sy) = tx(p.0, p.1);
            c.line_pattern(sx, sy, sx + w - 1, sy, col, 0xcccccccc);
            c.line_pattern(sx, sy + h - 1, sx + w - 1, sy + h - 1, col, 0xcccccccc);
            c.line_pattern(sx, sy, sx, sy + h - 1, col, 0xcccccccc);
            c.line_pattern(sx + w - 1, sy, sx + w - 1, sy + h - 1, col, 0xcccccccc);
            if g.hotspot.is_none() {
                font.draw(c, sx + 1, label_y(sy), id, col);
            }
        }
        if let Some(b) = g.baseline {
            let (x0, x1) = match (g.hotspot.as_deref().and_then(crate::gfx::bounds), g.pos) {
                (Some(r), _) => (r.x, r.right() - 1),
                (_, Some(p)) => (p.0, p.0 + 24),
                _ => (0, data.size.0),
            };
            let (sx0, sy) = tx(x0, b);
            let (sx1, _) = tx(x1, b);
            c.line_pattern(sx0, sy, sx1, sy, BASELINE, 0xf0f0f0f0);
        }
        if let Some(w) = g.walk_to {
            let (x, y) = tx(w.0, w.1);
            cross(c, x, y, WALKTO);
            if let Some(f) = g.face {
                let (dx, dy) = match f {
                    crate::world::Dir::Left => (-4, 0),
                    crate::world::Dir::Right => (4, 0),
                    crate::world::Dir::Front => (0, 4),
                    crate::world::Dir::Back => (0, -4),
                };
                c.line(x, y, x + dx, y + dy, WALKTO);
            }
        }
    }
    // spawns
    for (id, s) in &data.spawns {
        let (x, y) = tx(s.pos.0, s.pos.1);
        cross(c, x, y, SPAWN);
        font.draw(c, x + 3, y - 3, id, SPAWN);
    }
    // scale lines
    if let Some(s) = &data.scale {
        for (name, p) in [("far", s.far), ("near", s.near)] {
            let (_, y) = tx(0, p.y);
            c.line_pattern(view.rect.x, y, view.rect.right() - 1, y, SCALE, 0xff00ff00);
            font.draw(c, view.rect.x + 2, y - font.line_h, &format!("{name} {:.2}", p.scale), SCALE);
        }
    }
    // actor paths
    for (id, rt) in &game.rt.actors {
        let Some(a) = game.world.actor(id) else { continue };
        if a.room.as_deref() != Some(room.as_str()) || rt.path.is_empty() {
            continue;
        }
        let mut prev = tx(a.pos.0 as i32, a.pos.1 as i32);
        for p in &rt.path {
            let q = tx(p.0 as i32, p.1 as i32);
            c.line_pattern(prev.0, prev.1, q.0, q.1, rgb(255, 255, 255), 0xaaaaaaaa);
            prev = q;
        }
    }
    c.set_clip(old);
}

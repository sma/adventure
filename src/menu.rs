//! Player menu (Esc): save, load, options, key help; quick save/load (F5/F9); pause overlay.

use crate::app::{Engine, SCREEN_H, SCREEN_W};
use crate::gfx::{Bitmap, Rect, rgba};
use crate::log::Msg;
use crate::platform::{Input, Key, LEFT, RIGHT};
use crate::saves::{self, SaveMeta};
use crate::text::{Align, Style};
use crate::ui::{ButtonOpts, Ui, cursor};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Main,
    Save,
    Load,
    Options,
    Keys,
}

pub struct Menu {
    pub page: Page,
    /// The game screen when the menu opened (background, save preview).
    pub background: Bitmap,
    /// Slot metadata and previews, read when a slot page opens.
    slots: Vec<(Option<SaveMeta>, Option<Rc<Bitmap>>)>,
    /// Clicked once, waiting for a second click: what would lose the player's progress.
    armed: Option<Armed>,
}

/// Actions that need a second click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Armed {
    Quit,
    /// Saving over a used slot.
    Overwrite(usize),
}

const KEYS: &[(&str, &str)] = &[
    ("Esc", "skip cutscene / menu"),
    (".", "skip the current line"),
    ("Space", "pause"),
    ("1 - 4", "switch hero"),
    ("F5 / F9", "quick save / quick load"),
    ("M", "sound on/off"),
    ("Shift+M", "music on/off"),
    ("F1", "this help"),
    ("right click", "look at / cancel"),
    ("double click", "leave through an exit at once"),
];

impl Engine {
    /// Saving is possible while no cutscene, dialog or handler runs (their tasks are not saved).
    pub fn can_save(&self) -> bool {
        let rt = &self.game.rt;
        rt.cutscene == 0 && rt.choice.is_none() && rt.text_window.is_none() && rt.busy.is_empty()
    }

    pub fn save_game(&mut self, slot: &str, frame: Option<&Bitmap>) -> anyhow::Result<()> {
        let room = self.game.world.room.clone();
        let meta = SaveMeta {
            title: self.game.defs.game.title.clone(),
            room_name: self.game.defs.room(&room).map(|r| r.name.clone()).unwrap_or(room.clone()),
            room,
            time: self.game.world.time,
            date: saves::now_string(),
            version: self.game.world.version,
        };
        self.game.world.prune();
        let thumb = frame.map(saves::thumbnail);
        saves::write(&self.opts.game_dir, slot, meta, &self.game.world, thumb.as_ref())?;
        Ok(())
    }

    /// Loads a slot (`1`…`8`, `quick`) or a save file path.
    pub fn load_game(&mut self, slot: &str) -> anyhow::Result<()> {
        let p = std::path::Path::new(slot);
        let file = if slot.ends_with(".json") && p.exists() {
            saves::read_file(p)?
        } else {
            saves::read(&self.opts.game_dir, slot)?
        };
        self.load_world(file.world);
        Ok(())
    }

    pub fn quick_save(&mut self, frame: &Bitmap) {
        if !self.can_save() {
            self.notify_player("Can't save right now.");
            return;
        }
        match self.save_game(saves::QUICK, Some(frame)) {
            Ok(()) => self.notify_player("Game saved."),
            Err(e) => self.log(Msg::error(format!("saving: {e:#}"))),
        }
    }

    pub fn quick_load(&mut self) {
        match self.load_game(saves::QUICK) {
            Ok(()) => self.notify_player("Game loaded."),
            Err(e) => {
                self.log(Msg::warning(format!("{e:#}")));
                self.notify_player("No quick save yet.");
            }
        }
    }

    /// Short message in the stage corner (also outside dev mode).
    pub(crate) fn notify_player(&mut self, s: &str) {
        self.notice = Some((s.to_string(), self.ticks));
        self.player_notice = true;
    }

    pub fn open_menu(&mut self, page: Page, background: &Bitmap) {
        let mut m = Menu { page: Page::Main, background: background.clone(), slots: Vec::new(), armed: None };
        self.menu_page(&mut m, page);
        self.menu = Some(m);
    }

    fn menu_page(&mut self, m: &mut Menu, page: Page) {
        m.page = page;
        m.armed = None;
        if matches!(page, Page::Save | Page::Load) {
            m.slots = (0..saves::SLOTS)
                .map(|i| {
                    let slot = saves::slot_name(i);
                    let meta = saves::meta(&self.opts.game_dir, &slot);
                    let img = meta
                        .as_ref()
                        .and_then(|_| Bitmap::load_png(&saves::preview_path(&self.opts.game_dir, &slot)).ok())
                        .map(Rc::new);
                    (meta, img)
                })
                .collect();
        }
    }

    /// Draws the menu and handles its input. The game is paused while it is open.
    pub(crate) fn menu_frame(&mut self, input: &Input, c: &mut Bitmap) {
        let Some(mut m) = self.menu.take() else { return };
        let theme = self.theme.clone();
        c.reset_clip();
        c.blit(&m.background, 0, 0);
        c.fill_rect(Rect::new(0, 0, SCREEN_W, SCREEN_H), rgba(0, 0, 0, 215));
        let mut events = input.clone();
        events.mouse = Some(self.mouse);
        let (mx, my) = self.mouse;
        enum A {
            Page(Page),
            Close,
            Arm(Armed),
            Quit,
            Save(usize),
            Load(usize),
        }
        let mut act = None;
        let mut settings = self.audio.settings.clone();
        {
            let mut ui = Ui::new(c, &self.font, &events, &theme);
            let title = |ui: &mut Ui, s: &str| {
                ui.label(Rect::new(0, 8, SCREEN_W, 12), s, theme.highlight, Align::Center);
            };
            let fb = ButtonOpts { framed: true, align: Align::Center, ..Default::default() };
            let back =
                |ui: &mut Ui| ui.button(Rect::new(SCREEN_W / 2 - 40, SCREEN_H - 20, 80, 14), "Back", fb);
            match m.page {
                Page::Main => {
                    let t = &self.game.defs.game.title;
                    title(&mut ui, if t.is_empty() { "Gaukler" } else { t });
                    let items = ["Resume", "Save", "Load", "Options", "Keys", "Quit"];
                    // a web page cannot close itself: quitting would only freeze it
                    let items = if cfg!(target_arch = "wasm32") { &items[..5] } else { &items[..] };
                    for (i, label) in items.iter().enumerate() {
                        let r = Rect::new(SCREEN_W / 2 - 50, 40 + i as i32 * 22, 100, 18);
                        let disabled = *label == "Save" && !self.can_save();
                        let quit = *label == "Quit";
                        let (label, highlight) = match m.armed {
                            Some(Armed::Quit) if quit => ("Really quit?", true),
                            _ => (*label, false),
                        };
                        if ui.button(r, label, ButtonOpts { disabled, highlight, ..fb }) && !disabled {
                            act = Some(match i {
                                0 => A::Close,
                                1 => A::Page(Page::Save),
                                2 => A::Page(Page::Load),
                                3 => A::Page(Page::Options),
                                4 => A::Page(Page::Keys),
                                _ if m.armed == Some(Armed::Quit) => A::Quit,
                                _ => A::Arm(Armed::Quit),
                            });
                        } else if quit && m.armed == Some(Armed::Quit) && !ui.hover(r) {
                            m.armed = None;
                        }
                    }
                    let time = saves::play_time(self.game.world.time);
                    ui.label(
                        Rect::new(0, SCREEN_H - 14, SCREEN_W, 10),
                        &format!("play time {time}"),
                        theme.text_dim,
                        Align::Center,
                    );
                }
                Page::Save | Page::Load => {
                    let saving = m.page == Page::Save;
                    title(&mut ui, if saving { "Save game" } else { "Load game" });
                    for (i, (meta, img)) in m.slots.iter().enumerate() {
                        let (col, row) = (i as i32 % 4, i as i32 / 4);
                        let r = Rect::new(2 + col * 79, 24 + row * 94, 77, 90);
                        let enabled = saving || meta.is_some();
                        let hover = ui.hover(r) && enabled;
                        let armed = m.armed == Some(Armed::Overwrite(i));
                        if armed && !hover {
                            m.armed = None;
                        }
                        ui.panel(
                            r,
                            if hover { theme.button_bg_hover } else { theme.inventory_bg },
                            Some(if hover { theme.highlight } else { theme.border }),
                        );
                        let pr = Rect::new(r.x + 1, r.y + 1, 75, 56);
                        match img {
                            Some(img) => {
                                let old = ui.c.set_clip(pr);
                                ui.c.blit(img, pr.x - 2, pr.y - 2);
                                ui.c.set_clip(old);
                            }
                            None => {
                                ui.c.fill_rect(pr, 0xff000000);
                                ui.label(pr, "empty", theme.text_dim, Align::Center);
                            }
                        }
                        ui.label(
                            Rect::new(r.x + 3, r.y + 58, 72, 10),
                            &format!("Slot {}", i + 1),
                            theme.text,
                            Align::Left,
                        );
                        if armed {
                            let r = Rect::new(r.x + 3, r.y + 68, 72, 20);
                            ui.text(
                                r,
                                "Click again to overwrite",
                                theme.highlight,
                                Align::Left,
                                Style::Plain,
                            );
                        } else if let Some(meta) = meta {
                            ui.label(
                                Rect::new(r.x + 3, r.y + 68, 72, 10),
                                &meta.room_name,
                                theme.text_dim,
                                Align::Left,
                            );
                            ui.label(
                                Rect::new(r.x + 3, r.y + 78, 72, 10),
                                &saves::play_time(meta.time),
                                theme.text_dim,
                                Align::Left,
                            );
                        }
                        if hover && input.pressed[LEFT] {
                            act = Some(match (saving, meta.is_some()) {
                                (true, true) if !armed => A::Arm(Armed::Overwrite(i)),
                                (true, _) => A::Save(i),
                                (false, _) => A::Load(i),
                            });
                        }
                    }
                    if back(&mut ui) {
                        act = Some(A::Page(Page::Main));
                    }
                }
                Page::Options => {
                    title(&mut ui, "Options");
                    for (i, (name, v)) in [
                        ("Music", &mut settings.music),
                        ("Ambience", &mut settings.ambience),
                        ("Effects", &mut settings.sfx),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let y = 50 + i as i32 * 20;
                        ui.label(Rect::new(60, y, 70, 10), name, theme.text, Align::Left);
                        ui.slider(Rect::new(130, y, 120, 9), v);
                    }
                    let music = if settings.music_off { "Music: off" } else { "Music: on" };
                    if ui.button(Rect::new(SCREEN_W / 2 - 94, 120, 90, 16), music, fb) {
                        settings.music_off = !settings.music_off;
                    }
                    let mute = if settings.muted { "Sound: off" } else { "Sound: on" };
                    if ui.button(Rect::new(SCREEN_W / 2 + 4, 120, 90, 16), mute, fb) {
                        settings.muted = !settings.muted;
                    }
                    let speech_bg =
                        if settings.speech_bg { "Speech backdrop: on" } else { "Speech backdrop: off" };
                    if ui.button(Rect::new(SCREEN_W / 2 - 94, 144, 188, 16), speech_bg, fb) {
                        settings.speech_bg = !settings.speech_bg;
                    }
                    if back(&mut ui) {
                        act = Some(A::Page(Page::Main));
                    }
                }
                Page::Keys => {
                    title(&mut ui, "Keys");
                    for (i, (k, what)) in KEYS.iter().enumerate() {
                        let y = 30 + i as i32 * 12;
                        ui.label(Rect::new(30, y, 90, 10), k, theme.highlight, Align::Left);
                        ui.label(Rect::new(120, y, 190, 10), what, theme.text, Align::Left);
                    }
                    if back(&mut ui) {
                        act = Some(A::Page(Page::Main));
                    }
                }
            }
        }
        if settings != self.audio.settings {
            self.game.rt.speech_bg = settings.speech_bg;
            self.audio.set_settings(settings);
        }
        cursor::draw_crosshair(c, mx, my, false);
        if input.key(Key::Escape) || (input.pressed[RIGHT] && m.page != Page::Main) {
            act = Some(if m.page == Page::Main { A::Close } else { A::Page(Page::Main) });
        }
        match act {
            None => self.menu = Some(m),
            Some(A::Close) => {}
            Some(A::Arm(a)) => {
                m.armed = Some(a);
                self.menu = Some(m);
            }
            Some(A::Quit) => self.quit = true,
            Some(A::Page(p)) => {
                self.menu_page(&mut m, p);
                self.menu = Some(m);
            }
            Some(A::Save(i)) => {
                let bg = m.background.clone();
                match self.save_game(&saves::slot_name(i), Some(&bg)) {
                    Ok(()) => self.notify_player("Game saved."),
                    Err(e) => self.log(Msg::error(format!("saving: {e:#}"))),
                }
            }
            Some(A::Load(i)) => match self.load_game(&saves::slot_name(i)) {
                Ok(()) => self.notify_player("Game loaded."),
                Err(e) => {
                    self.log(Msg::error(format!("loading: {e:#}")));
                    self.menu = Some(m);
                }
            },
        }
    }

    /// Darkened stage with "Paused" while Space pause is on.
    pub(crate) fn draw_pause(&mut self, c: &mut Bitmap) {
        if !self.game.rt.paused {
            return;
        }
        let stage = self.layout.stage;
        c.fill_rect(stage, rgba(0, 0, 0, 110));
        let text = "Paused - press Space";
        let w = self.font.width(text) + 12;
        let r = Rect::new(stage.x + (stage.w - w) / 2, stage.y + stage.h / 2 - 8, w, self.font.line_h + 6);
        c.fill_rect(r, self.theme.panel);
        c.stroke_rect(r, self.theme.border);
        self.font.draw(c, r.x + 6, r.y + 3, text, self.theme.highlight);
    }
}

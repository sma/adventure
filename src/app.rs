//! The engine: owns game, assets and UI, and turns input into frames.

use crate::assets::Assets;
use crate::audio::{Audio, Kind, Placement};
use crate::cli::Options;
use crate::game::{Click, Game, GameEvent, SoundEvent, StageView, Target, TextWindow};
use crate::gfx::{Bitmap, Rect};
use crate::log::Msg;
use crate::platform::{Input, Key, LEFT, RIGHT};
use crate::script::{EMBEDDED_PRELUDE, Script, event_json};
use crate::text::{Align, Font};
use crate::ui::{ButtonOpts, GameLayout, ListItem, Scroll, TextInput, Theme, Ui, cursor};
use crate::watch::Watcher;
use crate::world::{Defs, World};
use anyhow::{Context, Result};
use serde_json::json;

pub const SCREEN_W: i32 = 320;
pub const SCREEN_H: i32 = 240;
/// Height of the stage (the room view) at the top of the screen; the UI panel is below it.
pub const STAGE_H: i32 = 160;
/// Logic ticks per second.
pub const TICK_HZ: u32 = 60;
pub const TICK_MS: f64 = 1000.0 / TICK_HZ as f64;

pub struct Engine {
    pub opts: Options,
    pub assets: Assets,
    pub font: Font,
    /// Bold font for spoken lines over the stage (falls back to the game's custom font if set).
    pub speech_font: Font,
    /// The dev tools' 4×6 font.
    pub dev_font: Font,
    pub theme: Theme,
    pub dev_theme: Theme,
    pub layout: GameLayout,
    pub ticks: u64,
    pub game: Game,
    pub(crate) mouse: (i32, i32),
    pub quit: bool,
    pub(crate) inv_first: usize,
    pub(crate) view: StageView,
    pub console: Vec<Msg>,
    pub(crate) console_scroll: Scroll,
    pub(crate) console_input: TextInput,
    pub script: Option<Script>,
    pub(crate) choice_scroll: Scroll,
    pub(crate) text_scroll: Scroll,
    pub audio: Audio,
    pub watcher: Option<Watcher>,
    /// Last error (first line) and the tick it happened (dev banner on the stage).
    pub(crate) last_error: Option<(String, u64)>,
    /// Short hint on the stage ("↻ x reloaded").
    pub(crate) notice: Option<(String, u64)>,
    /// Dev tools (inspector, room editor, …).
    pub dev: crate::dev::DevState,
    /// Player menu (Esc); the game is paused while it is open.
    pub menu: Option<crate::menu::Menu>,
    /// The notice is for the player (shown also outside dev mode).
    pub(crate) player_notice: bool,
}

/// The UI font: the game's (`game({ font })`, `.ttf`/`.otf` or `.font`), else the built-in font.
fn load_font(game_dir: &std::path::Path, font: Option<&str>, console: &mut Vec<Msg>) -> Font {
    if let Some(f) = font {
        let p = game_dir.join("assets").join(f);
        if crate::vfs::exists(&p) {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            let res = if ext == "ttf" || ext == "otf" {
                crate::vfs::read(&p).map_err(anyhow::Error::from).and_then(Font::from_ttf)
            } else {
                crate::vfs::read_to_string(&p).map_err(anyhow::Error::from).and_then(|s| Font::parse(&s))
            };
            match res {
                Ok(f) => return f,
                Err(e) => console.push(Msg::error(format!("{}: {e:#}", p.display()))),
            }
        }
    }
    Font::builtin()
}

/// Loads definitions from `defs.json` (games without scripts, engine tests).
pub fn load_defs(game_dir: &std::path::Path) -> Result<Defs> {
    let path = game_dir.join("defs.json");
    let s = crate::vfs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    Defs::from_json(&s).with_context(|| format!("parsing {}", path.display()))
}

/// The prelude: from `engine/prelude.js` in dev mode (live editable), else the embedded copy.
fn prelude_source(dev: bool) -> String {
    if dev && let Ok(s) = std::fs::read_to_string("engine/prelude.js") {
        return s;
    }
    EMBEDDED_PRELUDE.to_string()
}

impl Engine {
    pub fn new(opts: &Options) -> Result<Engine> {
        let mut console = Vec::new();
        let mut game = Game::new(Defs::default(), World::default(), &opts.game_dir);
        game.rt.fast_talk = opts.headless && opts.test.is_some();
        let mut script = None;
        let defs = if crate::vfs::exists(&opts.game_dir.join("game.js")) {
            Script::load(&opts.game_dir, &prelude_source(opts.dev), &mut game).map(|(sc, defs, warnings)| {
                script = Some(sc);
                console.extend(warnings.into_iter().map(Msg::warning));
                defs
            })
        } else {
            load_defs(&opts.game_dir)
        };
        let defs = defs.unwrap_or_else(|e| {
            console.push(Msg::error(format!("{e:#}")));
            Defs::default()
        });
        let mut state_path = opts.state.clone();
        if opts.resume {
            let p = opts.game_dir.join("saves/dev-autosave.json");
            if p.exists() {
                state_path = Some(p);
            } else {
                console.push(Msg::warning("--resume: no saves/dev-autosave.json yet"));
            }
        }
        let fresh = state_path.is_none();
        let world = match &state_path {
            Some(p) => {
                let s = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
                serde_json::from_str(&s).with_context(|| format!("parsing {}", p.display()))?
            }
            None => World::new_game(&defs),
        };
        let defs_font = defs.game.font.clone();
        let theme = Theme::game_with(&defs.game.theme);
        let party = world.party.len();
        game.defs = defs;
        game.world = world;
        game.rt.camera.follow = Some(game.world.active_actor.clone());
        let cols = game.defs.game.verb_grid.first().map(|r| r.len()).unwrap_or(3).max(1);
        let rows = game.defs.game.verb_grid.len().max(1);
        let font = load_font(&opts.game_dir, defs_font.as_deref(), &mut console);
        let speech_font = if defs_font.is_some() { font.clone() } else { Font::builtin_bold() };
        let audio = Audio::new(&opts.game_dir, !opts.headless && !opts.mute);
        game.rt.speech_bg = audio.settings.speech_bg;
        let mut e = Engine {
            opts: opts.clone(),
            assets: Assets::new(&opts.game_dir),
            font,
            speech_font,
            theme,
            dev_font: Font::dev(),
            dev_theme: Theme::dev(),
            layout: GameLayout::standard(cols, rows, party),
            ticks: 0,
            game,
            script,
            mouse: opts.mouse.unwrap_or((SCREEN_W / 2, SCREEN_H / 2)),
            quit: false,
            inv_first: 0,
            view: StageView::default(),
            console,
            console_scroll: Scroll::default(),
            console_input: TextInput::default(),
            choice_scroll: Scroll::default(),
            text_scroll: Scroll::default(),
            audio,
            watcher: None,
            last_error: None,
            notice: None,
            dev: Default::default(),
            menu: None,
            player_notice: false,
        };
        #[cfg(target_arch = "wasm32")]
        for m in &e.console {
            crate::script::browser_console(m);
        }
        // hot reload watches the game's files (none to watch in the browser)
        if !opts.headless && !cfg!(target_arch = "wasm32") {
            let mut dirs = vec![opts.game_dir.as_path()];
            if opts.dev {
                dirs.push(std::path::Path::new("engine"));
            }
            match Watcher::new(&dirs) {
                Ok(w) => e.watcher = Some(w),
                Err(err) => e.log(Msg::warning(format!("no file watching: {err}"))),
            }
        }
        if fresh {
            // actors placed at a spawn point of their start room
            let starts: Vec<(String, String, String)> = e
                .game
                .defs
                .actors
                .iter()
                .filter_map(|a| Some((a.id.clone(), a.start_room.clone()?, a.start_spawn.clone()?)))
                .collect();
            for (id, room, spawn) in starts {
                if let Some((pos, face)) = e.game.spawn(&room, &spawn) {
                    let st = e.game.world.actor_mut(&id);
                    st.pos = pos;
                    st.facing = face;
                }
            }
        }
        let start = opts.room.clone().unwrap_or_else(|| e.game.world.room.clone());
        if !start.is_empty() {
            if fresh {
                // new game: everyone enters the start room together, the room's enter script runs
                let spawn = if opts.room.is_none() { e.game.defs.game.start_spawn.clone() } else { None };
                e.game.world.room.clear();
                e.game.enter_room(&start, spawn.as_deref());
            } else {
                // loaded state: no enter script, but ambient tasks
                e.game.world.room = start;
                e.game.snap_camera();
                e.resume_room();
            }
        }
        e.pump();
        if let Some(slot) = opts.load.clone() {
            e.load_game(&slot).with_context(|| format!("--load {slot}"))?;
        }
        Ok(e)
    }

    pub fn title(&self) -> String {
        let t = &self.game.defs.game.title;
        if t.is_empty() { "Gaukler".to_string() } else { format!("{t} - Gaukler") }
    }

    /// Advances the simulation by one logic tick (1/60 s).
    pub fn tick(&mut self) {
        self.ticks += 1;
        if !self.dev.editor.active && self.menu.is_none() {
            self.game.update(&mut self.assets);
        }
        self.pump();
        // test steps played through the UI need the assets for the hit test
        for s in std::mem::take(&mut self.game.player_steps) {
            let r = self.game.player_do(&mut self.assets, &s.actor, &s.verb, &s.target, s.item.as_ref());
            self.game.player_result = Some(r);
        }
        self.update_audio();
    }

    /// Music/ambience follow the state; effects and footsteps are placed by stage position.
    fn update_audio(&mut self) {
        let a = self.game.world.audio.clone();
        let rt = &mut self.game.rt;
        let (music_fade, ambience_fade) = (rt.music_fade.take(), rt.ambience_fade.take());
        self.audio.sync(Kind::Music, a.music.as_deref(), music_fade.unwrap_or(1.0));
        self.audio.sync(Kind::Ambience, a.ambience.as_deref(), ambience_fade.unwrap_or(1.0));
        // left to right on the stage, never quite from one speaker only
        let cam = self.game.camera_x();
        let pan = |x: f32| ((x - cam) / SCREEN_W as f32 * 2.0 - 1.0).clamp(-1.0, 1.0) * 0.8;
        for ev in std::mem::take(&mut self.game.sounds) {
            match ev {
                SoundEvent::Play { id, pos, volume, handle, wait } => {
                    let mut p = Placement { volume, ..Default::default() };
                    if let Some((x, y)) = pos {
                        p.pan = pan(x);
                        let room = self.game.world.room.clone();
                        p.volume *= self.game.room_data(&room).scale_at(y).clamp(0.3, 1.0);
                    }
                    let len = self.audio.play(&id, p, handle);
                    if let Some(op) = handle.filter(|_| wait) {
                        self.game.rt.waits.push((len, op));
                    }
                }
                SoundEvent::Stop(handle) => self.audio.stop(handle),
                SoundEvent::Footstep { actor, pos, volume } => {
                    if let Some(id) = self.game.footstep_sound(&actor, pos) {
                        let pitch = self.audio.jitter(0.05);
                        self.audio.play(
                            &id,
                            Placement { pan: pan(pos.0), volume: volume * 0.6, pitch },
                            None,
                        );
                    }
                }
            }
        }
        for m in std::mem::take(&mut self.audio.messages) {
            self.log(m);
        }
    }

    fn dispatch(&mut self, ev: serde_json::Value) {
        if let Some(sc) = &self.script
            && let Err(e) = sc.dispatch(&mut self.game, &ev)
        {
            self.game.error(e);
        }
    }

    /// Feeds completed operations and events to the scripts until nothing new happens.
    pub fn pump(&mut self) {
        for _ in 0..500 {
            let completed = self.game.take_completed();
            let events = std::mem::take(&mut self.game.events);
            if completed.is_empty() && events.is_empty() {
                break;
            }
            for (op, v) in completed {
                if let Some(sc) = &self.script
                    && let Err(e) = sc.complete(&mut self.game, op, &v)
                {
                    self.game.error(e);
                }
            }
            for ev in events {
                match ev {
                    ev if self.script.is_some() => self.dispatch(event_json(&ev)),
                    // without scripts the engine defaults handle actions; rooms have no enter scripts
                    GameEvent::Action { actor, verb, target, item } => {
                        self.game.fallback_action(&actor, &verb, &target, item.as_ref());
                    }
                    GameEvent::RoomEntered { .. } => {}
                }
            }
        }
        for m in self.game.messages.drain(..).chain(self.assets.take_messages()).collect::<Vec<_>>() {
            self.log(m);
        }
    }

    /// Evaluates a console line in the script context: the printed result, or the error.
    pub fn eval(&mut self, src: &str) -> Result<String, String> {
        let r = match &self.script {
            Some(sc) => sc.eval(&mut self.game, src),
            None => Err("no script context".to_string()),
        };
        self.pump();
        r
    }

    /// [`Engine::eval`] as one line of text ("error: …" for errors).
    pub fn console_eval(&mut self, src: &str) -> String {
        self.eval(src).unwrap_or_else(|e| Msg::error(e).to_string())
    }

    /// A console line (a plain `String` is an info line); errors also show on the stage in dev mode.
    pub fn log(&mut self, m: impl Into<Msg>) {
        let m = m.into();
        if m.is_error() {
            let line = m.to_string().lines().next().unwrap_or("").to_string();
            self.last_error = Some((line, self.ticks));
        }
        if self.opts.headless {
            eprintln!("{m}");
        }
        #[cfg(target_arch = "wasm32")]
        crate::script::browser_console(&m);
        self.console.push(m);
        if self.console.len() > 2000 {
            self.console.drain(..500);
        }
    }

    /// Items of the active actor's inventory.
    fn inventory(&self) -> Vec<String> {
        self.game.world.actor(&self.game.world.active_actor).map(|a| a.inventory.clone()).unwrap_or_default()
    }

    /// Verb ids in layout order.
    fn verb_ids(&self) -> Vec<String> {
        let g = &self.game.defs.game;
        if !g.verb_grid.is_empty() {
            g.verb_grid.iter().flatten().cloned().collect()
        } else {
            g.verbs.iter().filter(|v| !v.hidden).map(|v| v.id.clone()).collect()
        }
    }

    /// Handles this frame's input and draws it (immediate-mode UI): the game, and over it the dev
    /// tools in dev mode, which get the input first.
    pub fn frame(&mut self, input: &Input, c: &mut Bitmap) {
        c.reset_clip();
        self.measure_fps();
        self.poll_changes();
        if input.ctrl && input.key(Key::R) {
            self.reload_all();
        }
        if !self.opts.dev {
            return self.game_frame(input, c);
        }
        let game_input = self.dev_game_input(input);
        self.game_frame(&game_input, c);
        self.dev_frame(input, c);
    }

    /// Reloads assets, rooms and scripts.
    pub fn reload_all(&mut self) {
        self.assets.clear();
        for r in self.game.rooms.keys().cloned().collect::<Vec<_>>() {
            self.game.reload_room(&r);
        }
        self.reload_scripts("everything");
    }

    fn game_frame(&mut self, input: &Input, c: &mut Bitmap) {
        if let Some(m) = input.mouse {
            self.mouse = m;
        }
        if self.dev.editor.active {
            self.editor_keys(input);
            self.editor_autosave();
            self.editor_frame(input, c);
            return;
        }
        if self.menu.is_some() {
            self.menu_frame(input, c);
            return;
        }
        if input.key(Key::Escape) {
            if self.game.rt.cutscene > 0 {
                self.game.skip_cutscene();
            } else {
                self.open_menu(crate::menu::Page::Main, c);
                return;
            }
        }
        if input.key(Key::F1) {
            self.open_menu(crate::menu::Page::Keys, c);
            return;
        }
        if input.key(Key::F5) {
            let shot = c.clone();
            self.quick_save(&shot);
        }
        if input.key(Key::F9) {
            self.quick_load();
        }
        if input.key(Key::Period) {
            self.game.skip_line();
        }
        if input.key(Key::M) && !input.ctrl && input.shift {
            self.audio.toggle_music();
        } else if input.key(Key::M) && !input.ctrl {
            self.audio.toggle_mute();
        }
        if input.key(Key::Space) && self.game.rt.choice.is_none() {
            self.game.rt.paused = !self.game.rt.paused;
        }
        if let Some(i) = input.digit()
            && self.game.accepts_input()
            && let Some(id) = self.game.world.party.get(i).cloned()
        {
            self.game.switch_actor(&id);
        }
        let mut events = input.clone();
        if events.mouse.is_none() {
            events.mouse = Some(self.mouse);
        }
        let l = self.layout.clone();
        let (mx, my) = self.mouse;
        if self.game.rt.credits.is_some() {
            self.credits_frame(input, c);
            return;
        }
        let rt = &self.game.rt;
        if rt.cutscene > 0 || rt.text_window.is_some() || rt.choice.is_some() || rt.dialog > 0 {
            self.special_frame(input, &events, c);
            self.pump();
            return;
        }
        let stage_hover = l.stage.contains(mx, my);
        // the hit test needs this frame's camera, not the one the last frame was drawn with
        self.view = self.game.stage_view(l.stage);
        let inv = self.inventory();
        self.inv_first = self.inv_first.min(inv.len().saturating_sub(1) / l.inv_cols.max(1) * l.inv_cols);

        // hover: stage or inventory
        let mut hover = None;
        let mut room_pos = None;
        if stage_hover {
            let (rx, ry) = self.view.to_room(mx, my);
            room_pos = Some((rx as f32, ry as f32));
            hover = self.game.hit_test(&mut self.assets, rx, ry);
        } else if let Some(i) = l.inv_slots.iter().position(|r| r.contains(mx, my))
            && let Some(item) = inv.get(self.inv_first + i)
        {
            hover = Some(Target::Item(item.clone()));
        }
        self.game.rt.sentence.hover = hover.clone();

        // Alt+click selects in the inspector (dev)
        if stage_hover && self.opts.dev && input.alt && input.pressed[LEFT] {
            if let Some(t) = hover.clone() {
                self.dev_select(t);
            }
        } else if stage_hover {
            let how = if input.double_click {
                Some(Click::Double)
            } else if input.pressed[LEFT] {
                Some(Click::Left)
            } else if input.pressed[RIGHT] {
                Some(Click::Right)
            } else {
                None
            };
            if let Some(how) = how {
                let pos = room_pos.map(|p| {
                    let room = self.game.world.room.clone();
                    let mesh = self.game.mesh(&room);
                    if mesh.is_empty() { p } else { mesh.nearest(p.0, p.1) }
                });
                self.game.click(hover.clone(), pos.or(room_pos), how);
            }
        }

        // draw the stage
        self.view = self.game.draw_stage(&mut self.assets, &self.speech_font, c, l.stage);
        self.draw_debug_layers(c);
        self.draw_pause(c);
        self.draw_dev_overlay(c);

        // UI panel
        let theme = self.theme.clone();
        let mut ui = Ui::new(c, &self.font, &events, &theme);
        ui.panel(l.panel, theme.panel, None);
        let sentence = self.game.sentence_text();
        ui.label(l.sentence, &sentence, theme.sentence, Align::Center);
        let accepts = self.game.accepts_input();
        let hover_default = hover.as_ref().map(|t| self.game.default_verb(t));
        for (i, v) in self.verb_ids().iter().enumerate() {
            let Some(r) = l.verbs.get(i) else { break };
            let label = self.game.verb_label(v);
            let selected = self.game.rt.sentence.verb.as_deref() == Some(v.as_str());
            let o = ButtonOpts {
                highlight: selected
                    || (self.game.rt.sentence.verb.is_none() && hover_default.as_deref() == Some(v)),
                disabled: !accepts,
                align: Align::Center,
                ..Default::default()
            };
            if ui.button(*r, &label, o) {
                self.game.select_verb(Some(v));
            }
        }
        // inventory
        let icons_img: Vec<Option<std::rc::Rc<Bitmap>>> =
            inv.iter().map(|i| self.game.item_icon(i).and_then(|p| self.assets.image(&p))).collect();
        let names: Vec<String> = inv.iter().map(|i| self.game.item_name(i)).collect();
        let icons: Vec<(Option<&Bitmap>, &str)> =
            icons_img.iter().zip(&names).map(|(i, n)| (i.as_deref(), n.as_str())).collect();
        // scrolling by rows: arrows or mouse wheel
        let cols = l.inv_cols.max(1);
        let more_below = self.inv_first / cols + l.inv_slots.len() / cols < inv.len().div_ceil(cols);
        let wheel = if l.inventory.contains(mx, my) { input.wheel } else { 0.0 };
        if ui.arrow(l.inv_up, true, self.inv_first > 0) || wheel > 0.0 {
            self.inv_first = self.inv_first.saturating_sub(cols);
        }
        if (ui.arrow(l.inv_down, false, more_below) || wheel < 0.0) && more_below {
            self.inv_first += cols;
        }
        let selected = match &self.game.rt.sentence.first {
            Some(Target::Item(i)) => inv.iter().position(|x| x == i),
            _ => None,
        };
        let resp = ui.inventory(&l.inv_slots, &icons, self.inv_first, selected);
        // portraits
        let party = self.game.world.party.clone();
        let mut switch_to = None;
        for (i, r) in l.portraits.iter().enumerate() {
            let Some(id) = party.get(i) else { break };
            let img =
                self.game.defs.actor(id).and_then(|d| d.portrait.clone()).and_then(|p| self.assets.image(&p));
            let name = self.game.target_name(&Target::Actor(id.clone()));
            if ui.image_button(*r, img.as_deref(), *id == self.game.world.active_actor, &name) && accepts {
                switch_to = Some(id.clone());
            }
        }
        let hot = hover.is_some();
        cursor::draw_crosshair(c, mx, my, hot);

        if let Some(i) = resp.clicked {
            let how = if input.double_click { Click::Double } else { Click::Left };
            self.game.click(Some(Target::Item(inv[i].clone())), None, how);
        } else if let Some(i) = resp.right_clicked {
            self.game.click(Some(Target::Item(inv[i].clone())), None, Click::Right);
        }
        if let Some(id) = switch_to {
            self.game.switch_actor(&id);
        }
        self.pump();
    }

    /// End credits: black screen, centered lines scrolling up; Esc or a click ends them.
    fn credits_frame(&mut self, input: &Input, c: &mut Bitmap) {
        let Some(cr) = self.game.rt.credits.clone() else { return };
        c.clear(0xff000000);
        let lh = crate::game::CREDITS_LINE_H as i32;
        let top = SCREEN_H - cr.y as i32;
        for (i, line) in cr.lines.iter().enumerate() {
            let y = top + i as i32 * lh;
            if y < -lh || y > SCREEN_H {
                continue;
            }
            let (text, col) = match line.strip_prefix('#') {
                Some(t) => (t.trim(), self.theme.highlight),
                None => (line.as_str(), self.theme.text),
            };
            let w = self.font.width(text);
            self.font.draw(c, (SCREEN_W - w) / 2, y, text, col);
        }
        if input.key(Key::Escape) || input.pressed[LEFT] {
            self.game.end_credits();
        }
        self.pump();
    }

    /// Cutscene (no verbs, no cursor), choice list, a dialog between two choices, or text window.
    fn special_frame(&mut self, input: &Input, events: &Input, c: &mut Bitmap) {
        let l = self.layout.clone();
        let (mx, my) = self.mouse;
        self.game.rt.sentence.hover = None;
        self.view = self.game.draw_stage(&mut self.assets, &self.speech_font, c, l.stage);
        self.draw_debug_layers(c);
        self.draw_dev_overlay(c);
        let theme = self.theme.clone();
        let mut ui = Ui::new(c, &self.font, events, &theme);
        let panel = l.panel;
        if let Some(TextWindow { title, text, .. }) = self.game.rt.text_window.clone() {
            ui.panel(panel, theme.panel, None);
            let r = Rect::new(24, 12, SCREEN_W - 48, l.stage.h - 24);
            ui.panel(r, theme.inventory_bg, Some(theme.border));
            let mut lines = Vec::new();
            if !title.is_empty() {
                lines.push((title, theme.highlight));
            }
            for para in text.split('\n') {
                lines.push((para.to_string(), theme.text));
            }
            ui.text_box(r.inset(4), &lines, &mut self.text_scroll, false);
            let over_box = r.contains(mx, my);
            if (input.pressed[LEFT] && !over_box) || input.pressed[RIGHT] || input.key(Key::Enter) {
                self.game.close_text();
                self.text_scroll = Scroll::default();
            }
            cursor::draw_crosshair(c, mx, my, false);
            return;
        }
        if let Some(choice) = self.game.rt.choice.clone() {
            ui.panel(panel, theme.panel, None);
            let items: Vec<ListItem> = choice
                .options
                .iter()
                .enumerate()
                .map(|(i, t)| ListItem {
                    text: t.clone(),
                    dim: choice.used.contains(&i),
                    ..Default::default()
                })
                .collect();
            let resp = ui.list(
                l.dialog.inset(2),
                &items,
                &mut self.choice_scroll,
                (theme.dialog, theme.dialog_hover, theme.dialog_used),
            );
            let picked = resp.clicked.or(input.digit().filter(|i| *i < choice.options.len()));
            if let Some(i) = picked {
                self.game.answer_choice(i);
                self.choice_scroll = Scroll::default();
            } else if input.pressed[LEFT] && l.stage.contains(mx, my) {
                self.game.skip_line();
            }
            cursor::draw_crosshair(c, mx, my, resp.hovered.is_some());
            return;
        }
        if self.game.rt.cutscene == 0 && self.game.rt.dialog > 0 {
            // a dialog between two choices: the (empty) dialog panel stays, clicks end the current line
            ui.panel(panel, theme.panel, None);
            if input.pressed[LEFT] && l.stage.contains(mx, my) {
                self.game.skip_line();
            }
            cursor::draw_crosshair(c, mx, my, false);
            return;
        }
        // cutscene: black panel, no cursor; clicks end the current line
        c.fill_rect(panel, 0xff000000);
        if input.pressed[LEFT] {
            self.game.skip_line();
        }
    }

    /// Dev mode: the state survives restarts of the engine (`--resume`).
    pub fn shutdown(&mut self) {
        if self.opts.dev && !self.opts.headless {
            match self.autosave() {
                Ok(p) => eprintln!("state saved to {}", p.display()),
                Err(e) => eprintln!("error: autosave failed: {e:#}"),
            }
        }
    }

    pub fn autosave(&mut self) -> Result<std::path::PathBuf> {
        let dir = self.opts.game_dir.join("saves");
        std::fs::create_dir_all(&dir)?;
        let p = dir.join("dev-autosave.json");
        let json = serde_json::to_string_pretty(&self.game.world)?;
        if let Some(w) = &mut self.watcher {
            w.note_own_write(&p, json.as_bytes());
        }
        std::fs::write(&p, json)?;
        Ok(p)
    }

    pub(crate) fn notify(&mut self, s: impl Into<String>) {
        let s = s.into();
        self.log(s.clone());
        self.notice = Some((s, self.ticks));
        self.player_notice = false;
    }

    /// Builds a new script context; on success it replaces the old one (state stays), else the old
    /// one keeps running and the error is shown.
    pub fn reload_scripts(&mut self, why: &str) -> bool {
        let prelude = prelude_source(self.opts.dev);
        match Script::load(&self.opts.game_dir, &prelude, &mut self.game) {
            Ok((sc, defs, warnings)) => {
                if let Some(old) = self.script.take() {
                    old.shutdown(&mut self.game);
                }
                self.pump();
                self.script = Some(sc);
                self.game.set_defs(defs);
                self.game.rt.cancel_script_state();
                self.theme = Theme::game_with(&self.game.defs.game.theme);
                for w in warnings {
                    self.log(Msg::warning(w));
                }
                self.resume_room();
                self.notify(format!("↻ {why} reloaded"));
                true
            }
            Err(e) => {
                self.log(Msg::error(format!("reload failed, old scripts keep running: {e:#}")));
                false
            }
        }
    }

    /// Reacts to changed files.
    pub fn handle_changes(&mut self, paths: &[std::path::PathBuf]) {
        let game_dir = std::fs::canonicalize(&self.opts.game_dir).unwrap_or(self.opts.game_dir.clone());
        let mut scripts = None;
        for p in paths {
            let p = &std::fs::canonicalize(p).unwrap_or(p.clone());
            let rel = p.strip_prefix(&game_dir).map(|r| r.to_string_lossy().to_string());
            let name = rel.clone().unwrap_or_else(|_| p.to_string_lossy().to_string());
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            match ext.as_str() {
                "js" => {
                    scripts = Some(p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or(name))
                }
                "json" if name.ends_with(".room.json") => {
                    let room =
                        p.file_name().unwrap().to_string_lossy().trim_end_matches(".room.json").to_string();
                    self.game.reload_room(&room);
                    if self.dev.editor.active && self.dev.editor.room == room {
                        self.dev.editor.data = self.game.room_data(&room).clone();
                    }
                    self.notify(format!("↻ {room} geometry reloaded"));
                }
                "png" => {
                    if self.assets.invalidate(p) {
                        self.notify(format!("↻ {name} reloaded"));
                    }
                }
                "json" if name.ends_with("costume.json") => {
                    self.assets.invalidate(p);
                    self.notify(format!("↻ {name} reloaded"));
                }
                "font" | "ttf" | "otf" => {
                    let mut console = Vec::new();
                    let defs_font = self.game.defs.game.font.as_deref();
                    self.font = load_font(&self.opts.game_dir, defs_font, &mut console);
                    self.speech_font =
                        if defs_font.is_some() { self.font.clone() } else { Font::builtin_bold() };
                    for m in console {
                        self.log(m);
                    }
                    self.notify(format!("↻ {name} reloaded"));
                }
                "sfx" | "song" | "ogg" | "wav" => {
                    let abs = self.opts.game_dir.join(rel.as_deref().unwrap_or(""));
                    if self.audio.reload(&abs) {
                        self.notify(format!("↻ {name} reloaded"));
                    }
                }
                _ => {}
            }
        }
        if let Some(why) = scripts {
            self.reload_scripts(&why);
        }
    }

    /// Polls the file watcher (called once per frame).
    pub fn poll_changes(&mut self) {
        let changes = match &mut self.watcher {
            Some(w) => w.poll(),
            None => return,
        };
        if !changes.is_empty() {
            self.handle_changes(&changes);
        }
    }

    /// F4 overlays and the Alt+click selection frame.
    fn draw_debug_layers(&mut self, c: &mut Bitmap) {
        if !self.opts.dev {
            return;
        }
        if self.dev.overlays {
            let room = self.game.world.room.clone();
            let data = self.game.room_data(&room).clone();
            let hl = match &self.dev.selected {
                Some(Target::Object(o)) => Some(o.clone()),
                _ => None,
            };
            crate::dev::overlay::draw(
                &mut self.game,
                &mut self.assets,
                &data,
                &self.dev_font,
                c,
                self.view,
                hl.as_deref(),
                false,
            );
        }
        self.draw_selection(c);
    }

    /// Replaces the whole state (snapshots, save games): tasks are cancelled, the room is shown
    /// again without its `enter` script, ambient tasks restart.
    pub fn load_world(&mut self, world: World) {
        if let Some(sc) = &self.script {
            sc.shutdown(&mut self.game);
        }
        self.pump();
        self.game.world = world;
        self.game.rt.reset();
        self.game.rt.camera.follow = Some(self.game.world.active_actor.clone());
        self.game.completed.clear();
        self.game.events.clear();
        self.game.snap_camera();
        self.dev.selected = None;
        if self.dev.editor.active {
            self.editor_close();
        }
        self.resume_room();
    }

    /// Restarts the current room's `ambient` task (after a reload, or with a loaded state).
    fn resume_room(&mut self) {
        let room = self.game.world.room.clone();
        self.dispatch(json!({"type": "resume", "room": room}));
        self.pump();
    }

    /// Dev mode: error banner and reload notice on the stage.
    fn draw_dev_overlay(&self, c: &mut Bitmap) {
        if !self.opts.dev && !self.player_notice {
            return;
        }
        let stage = self.layout.stage;
        if let Some((msg, t)) = &self.last_error
            && self.opts.dev
            && self.ticks.saturating_sub(*t) < 60 * 8
        {
            let lines = self.dev_font.wrap(msg, stage.w - 6);
            let h = lines.len().min(3) as i32 * self.dev_font.line_h + 3;
            let r = Rect::new(stage.x, stage.bottom() - h, stage.w, h);
            c.fill_rect(r, crate::gfx::rgba(120, 0, 0, 220));
            self.dev_font.draw_lines(
                c,
                r.x + 3,
                r.y + 2,
                r.w - 6,
                &lines[..lines.len().min(3)],
                0xffffffff,
                Align::Left,
                crate::text::Style::Plain,
            );
        }
        if let Some((msg, t)) = &self.notice
            && self.ticks.saturating_sub(*t) < 120
        {
            let font = if self.player_notice { &self.font } else { &self.dev_font };
            let top = if self.opts.dev && self.dev.open { crate::dev::BAR_H } else { 0 };
            let w = font.width(msg);
            let r = Rect::new(stage.right() - w - 6, stage.y + top + 2, w + 4, font.line_h + 2);
            c.fill_rect(r, crate::gfx::rgba(0, 0, 0, 170));
            font.draw(c, r.x + 2, r.y + 1, msg, 0xff90ff90);
        }
    }
}

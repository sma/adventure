//! Audio: music and ambience with crossfades, positional effects, footsteps.
//! Everything is mixed by our own rodio `Source`, so crossfades, loop points and live replacement
//! of a playing `.song` (same pattern row) are fully under our control.

pub mod synth;
#[cfg(target_arch = "wasm32")]
mod web;

use crate::log::Msg;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use synth::{Pcm, SAMPLE_RATE};

pub const MAX_SFX: usize = 16;
const MIX_FRAMES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Music,
    Ambience,
    Sfx,
}

impl Kind {
    fn dir(self) -> &'static str {
        match self {
            Kind::Music => "music",
            Kind::Ambience => "ambience",
            Kind::Sfx => "sfx",
        }
    }
    fn exts(self) -> &'static [&'static str] {
        match self {
            Kind::Music | Kind::Ambience => &["song", "ogg", "wav", "sfx"],
            Kind::Sfx => &["sfx", "wav", "ogg"],
        }
    }
    fn index(self) -> usize {
        self as usize
    }
}

/// Player preferences (volumes, mute switch, speech backdrop), stored in `saves/settings.json`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub music: f32,
    pub ambience: f32,
    pub sfx: f32,
    pub muted: bool,
    /// Music switched off (ambience and effects keep playing).
    pub music_off: bool,
    /// Subtle translucent backdrop behind spoken lines over the stage background.
    pub speech_bg: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { music: 0.7, ambience: 0.7, sfx: 0.9, muted: false, music_off: false, speech_bg: true }
    }
}

impl Settings {
    /// Volume per [`Kind`] as the mixer uses it.
    fn volumes(&self) -> [f32; 3] {
        [if self.music_off { 0.0 } else { self.music }, self.ambience, self.sfx]
    }
}

impl Settings {
    pub fn load(game_dir: &Path) -> Settings {
        crate::vfs::read_to_string(&game_dir.join("saves/settings.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, game_dir: &Path) -> Result<()> {
        let json = serde_json::to_string_pretty(self)?;
        crate::vfs::write(&game_dir.join("saves/settings.json"), json.as_bytes())?;
        Ok(())
    }
}

struct Voice {
    kind: Kind,
    id: String,
    pcm: Arc<Pcm>,
    /// Position in frames (fractional for pitch).
    pos: f64,
    pitch: f64,
    gain: f32,
    pan: f32,
    looped: bool,
    fade: f32,
    fade_target: f32,
    /// Fade change per frame.
    fade_step: f32,
    /// Remove when the fade reaches 0.
    fading_out: bool,
    done: bool,
    /// A dev audio tab preview: full volume, and everything else is faded out while it plays.
    preview: bool,
    /// Peak output level of the last mixed block (dev audio tab).
    level: f32,
    /// What scripts stop it by (`stopSound`).
    handle: Option<u64>,
}

impl Voice {
    /// Plays once from the start, at full volume, in the middle.
    fn new(kind: Kind, id: &str, pcm: Arc<Pcm>) -> Voice {
        Voice {
            kind,
            id: id.to_string(),
            pcm,
            pos: 0.0,
            pitch: 1.0,
            gain: 1.0,
            pan: 0.0,
            looped: false,
            fade: 1.0,
            fade_target: 1.0,
            fade_step: 0.0,
            fading_out: false,
            done: false,
            preview: false,
            level: 0.0,
            handle: None,
        }
    }

    /// Fades to silence within `seconds`, then ends.
    fn fade_out(&mut self, seconds: f32) {
        self.fading_out = true;
        self.fade_target = 0.0;
        self.fade_step = -1.0 / (seconds * SAMPLE_RATE as f32).max(1.0);
    }
}

#[derive(Default)]
struct MixState {
    voices: Vec<Voice>,
    volume: [f32; 3],
    muted: bool,
    /// How far the game's sounds are faded out for a preview (0 = not at all, 1 = silent).
    duck: f32,
}

/// Seconds to fade the game's sounds out and in around a preview.
const DUCK_TIME: f32 = 0.25;

impl MixState {
    fn mix(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        let frames = out.len() / 2;
        let previewing = self.voices.iter().any(|v| v.preview && !v.done);
        let duck_step = if previewing { 1.0 } else { -1.0 } / (DUCK_TIME * SAMPLE_RATE as f32);
        let duck0 = self.duck;
        let keep = |f: usize| 1.0 - (duck0 + duck_step * f as f32).clamp(0.0, 1.0);
        for v in &mut self.voices {
            let n = v.pcm.frames();
            if n == 0 {
                v.done = true;
                continue;
            }
            let vol = if v.preview { 1.0 } else { self.volume[v.kind.index()] };
            let (pl, pr) = ((1.0 - v.pan).min(1.0), (1.0 + v.pan).min(1.0));
            let s = &v.pcm.samples;
            let mut peak = 0.0f32;
            for f in 0..frames {
                if v.done {
                    break;
                }
                if v.fade != v.fade_target {
                    v.fade += v.fade_step;
                    if (v.fade_step > 0.0 && v.fade >= v.fade_target)
                        || (v.fade_step < 0.0 && v.fade <= v.fade_target)
                    {
                        v.fade = v.fade_target;
                        if v.fading_out && v.fade <= 0.0 {
                            v.done = true;
                        }
                    }
                }
                let i = v.pos as usize;
                let t = (v.pos - i as f64) as f32;
                let j = if i + 1 < n { i + 1 } else { v.pcm.loop_start.unwrap_or(0).min(n - 1) };
                let l = s[i * 2] * (1.0 - t) + s[j * 2] * t;
                let r = s[i * 2 + 1] * (1.0 - t) + s[j * 2 + 1] * t;
                let g = v.gain * v.fade * vol * if v.preview { 1.0 } else { keep(f) };
                out[f * 2] += l * g * pl;
                out[f * 2 + 1] += r * g * pr;
                peak = peak.max((l * g).abs()).max((r * g).abs());
                v.pos += v.pitch;
                if v.pos >= n as f64 {
                    if v.looped {
                        let ls = v.pcm.loop_start.unwrap_or(0) as f64;
                        v.pos = ls + (v.pos - n as f64);
                        if v.pos >= n as f64 {
                            v.pos = 0.0;
                        }
                    } else {
                        v.done = true;
                    }
                }
            }
            v.level = peak.max(v.level * 0.85);
        }
        self.voices.retain(|v| !v.done);
        self.duck = (duck0 + duck_step * frames as f32).clamp(0.0, 1.0);
        let m = if self.muted { 0.0 } else { 1.0 };
        for x in out.iter_mut() {
            *x = (*x * m).clamp(-1.0, 1.0);
        }
    }
}

/// The rodio source pulling from the shared mix state.
struct MixSource {
    state: Arc<Mutex<MixState>>,
    buf: Vec<f32>,
    idx: usize,
}

impl Iterator for MixSource {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<rodio::Sample> {
        if self.idx >= self.buf.len() {
            self.buf.resize(MIX_FRAMES * 2, 0.0);
            match self.state.lock() {
                Ok(mut st) => st.mix(&mut self.buf),
                Err(_) => self.buf.fill(0.0),
            }
            self.idx = 0;
        }
        let s = self.buf[self.idx];
        self.idx += 1;
        Some(s)
    }
}

impl rodio::Source for MixSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        NonZero::new(2).unwrap()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        NonZero::new(SAMPLE_RATE).unwrap()
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Loads an audio file into PCM (stereo, SAMPLE_RATE).
pub fn load_pcm(path: &Path) -> Result<(Pcm, Vec<String>)> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "sfx" | "song" => synth::render_file(path, SAMPLE_RATE),
        "ogg" | "wav" => {
            let bytes = crate::vfs::read(path).with_context(|| format!("opening {}", path.display()))?;
            let dec = rodio::Decoder::new(std::io::Cursor::new(bytes))
                .with_context(|| format!("decoding {}", path.display()))?;
            let uni = rodio::source::UniformSourceIterator::new(
                dec,
                NonZero::new(2).unwrap(),
                NonZero::new(SAMPLE_RATE).unwrap(),
            );
            let samples: Vec<f32> = uni.collect();
            Ok((Pcm { rate: SAMPLE_RATE, samples, loop_start: None, row_starts: Vec::new() }, Vec::new()))
        }
        _ => bail!("{}: unsupported audio format", path.display()),
    }
}

/// What a played sound is relative to the listener.
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    /// -1 (left) .. 1 (right)
    pub pan: f32,
    pub volume: f32,
    pub pitch: f32,
}

impl Default for Placement {
    fn default() -> Self {
        Placement { pan: 0.0, volume: 1.0, pitch: 1.0 }
    }
}

pub struct Audio {
    #[cfg(not(target_arch = "wasm32"))]
    sink: Option<rodio::MixerDeviceSink>,
    #[cfg(target_arch = "wasm32")]
    sink: Option<web::Output>,
    state: Arc<Mutex<MixState>>,
    cache: HashMap<(Kind, String), Option<Arc<Pcm>>>,
    game_dir: PathBuf,
    music: Option<String>,
    ambience: Option<String>,
    /// Dev audio tab "Stop": everything is silent; music and ambience stay off (their ids are still
    /// tracked) until the next preview starts them again.
    stopped: bool,
    pub settings: Settings,
    pub messages: Vec<Msg>,
    /// Every started sound id (dev audio tab, tests).
    pub played: Vec<String>,
    rng: u64,
}

impl Audio {
    /// `device == false` (headless, --mute): everything is tracked but nothing is played.
    pub fn new(game_dir: &Path, device: bool) -> Audio {
        let settings = Settings::load(game_dir);
        let mut messages = Vec::new();
        let state = Arc::new(Mutex::new(MixState {
            voices: Vec::new(),
            volume: settings.volumes(),
            muted: settings.muted,
            duck: 0.0,
        }));
        #[cfg(target_arch = "wasm32")]
        let sink = if device {
            web::Output::open(state.clone())
                .map_err(|e| messages.push(Msg::warning(format!("no audio: {e}"))))
                .ok()
        } else {
            None
        };
        #[cfg(not(target_arch = "wasm32"))]
        let sink = if device {
            match rodio::DeviceSinkBuilder::open_default_sink() {
                Ok(mut s) => {
                    s.log_on_drop(false);
                    s.mixer().add(MixSource { state: state.clone(), buf: Vec::new(), idx: 0 });
                    Some(s)
                }
                Err(e) => {
                    messages.push(Msg::warning(format!("no audio device: {e}")));
                    None
                }
            }
        } else {
            None
        };
        #[allow(unused_mut)]
        let mut audio = Audio {
            sink,
            state,
            cache: HashMap::new(),
            game_dir: game_dir.to_path_buf(),
            music: None,
            ambience: None,
            stopped: false,
            settings,
            messages,
            played: Vec::new(),
            rng: 0x9E37_79B9_7F4A_7C15,
        };
        // In the browser the mixer runs on the page's only thread: rendering a song when a room
        // first needs it (100+ ms) would cut a hole into the sound. So render the long ones now.
        #[cfg(target_arch = "wasm32")]
        if audio.sink.is_some() {
            for kind in [Kind::Music, Kind::Ambience] {
                for id in audio.list(kind) {
                    audio.pcm(kind, &id);
                }
            }
        }
        audio
    }

    fn find(&self, kind: Kind, id: &str) -> Option<PathBuf> {
        let base = self.game_dir.join("assets").join(kind.dir());
        kind.exts().iter().map(|e| base.join(format!("{id}.{e}"))).find(|p| crate::vfs::exists(p))
    }

    /// Cached PCM of a sound (rendered/decoded on first use).
    pub fn pcm(&mut self, kind: Kind, id: &str) -> Option<Arc<Pcm>> {
        let key = (kind, id.to_string());
        if let Some(p) = self.cache.get(&key) {
            return p.clone();
        }
        let pcm = match self.find(kind, id) {
            None => {
                let dir = kind.dir();
                self.messages.push(Msg::warning(format!("missing {dir} '{id}' (assets/{dir}/{id}.*)")));
                None
            }
            Some(path) => match load_pcm(&path) {
                Ok((p, warnings)) => {
                    let path = path.display();
                    self.messages.extend(warnings.into_iter().map(|w| Msg::warning(format!("{path}: {w}"))));
                    Some(Arc::new(p))
                }
                Err(e) => {
                    self.messages.push(Msg::error(format!("{e:#}")));
                    None
                }
            },
        };
        self.cache.insert(key, pcm.clone());
        pcm
    }

    /// Length of a sound effect in seconds (0 if missing).
    pub fn duration(&mut self, id: &str) -> f32 {
        self.pcm(Kind::Sfx, id).map(|p| p.duration()).unwrap_or(0.0)
    }

    fn apply_settings(&mut self) {
        if let Ok(mut st) = self.state.lock() {
            st.volume = self.settings.volumes();
            st.muted = self.settings.muted;
        }
    }

    pub fn set_settings(&mut self, s: Settings) {
        self.settings = s;
        self.apply_settings();
        let _ = self.settings.save(&self.game_dir);
    }

    pub fn toggle_mute(&mut self) {
        let mut s = self.settings.clone();
        s.muted = !s.muted;
        self.set_settings(s);
    }

    pub fn toggle_music(&mut self) {
        let mut s = self.settings.clone();
        s.music_off = !s.music_off;
        self.set_settings(s);
    }

    pub fn current(&self, kind: Kind) -> Option<&str> {
        match kind {
            Kind::Music => self.music.as_deref(),
            Kind::Ambience => self.ambience.as_deref(),
            Kind::Sfx => None,
        }
    }

    /// Makes the music or the ambience follow the desired id, crossfading in `fade` seconds when it
    /// changes.
    pub fn sync(&mut self, kind: Kind, id: Option<&str>, fade: f32) {
        let current = if kind == Kind::Music { &mut self.music } else { &mut self.ambience };
        if current.as_deref() != id {
            *current = id.map(str::to_string);
            if !self.stopped {
                self.switch(kind, id, fade);
            }
        }
    }

    /// True after `stop_all` until the next preview.
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    fn switch(&mut self, kind: Kind, id: Option<&str>, fade: f32) {
        let pcm = id.and_then(|i| self.pcm(kind, i));
        if let Some(i) = id {
            self.played.push(format!("{}:{i}", kind.dir()));
        }
        let Ok(mut st) = self.state.lock() else { return };
        for v in st.voices.iter_mut().filter(|v| v.kind == kind && !v.fading_out) {
            v.fade_out(fade);
        }
        if let (Some(pcm), Some(id)) = (pcm, id) {
            let fade_step = 1.0 / (fade * SAMPLE_RATE as f32).max(1.0);
            st.voices.push(Voice { looped: true, fade: 0.0, fade_step, ..Voice::new(kind, id, pcm) });
        }
    }

    /// Plays an effect (`handle` to stop it by); returns its length in seconds.
    pub fn play(&mut self, id: &str, p: Placement, handle: Option<u64>) -> f32 {
        self.played.push(id.to_string());
        if self.played.len() > 500 {
            self.played.drain(..250);
        }
        let Some(pcm) = self.pcm(Kind::Sfx, id) else { return 0.0 };
        let len = pcm.duration() / p.pitch.max(0.1);
        if self.sink.is_none() {
            return len;
        }
        let Ok(mut st) = self.state.lock() else { return len };
        let n_sfx = st.voices.iter().filter(|v| v.kind == Kind::Sfx).count();
        if n_sfx >= MAX_SFX
            && let Some(i) = st.voices.iter().position(|v| v.kind == Kind::Sfx)
        {
            st.voices.remove(i);
        }
        st.voices.push(Voice {
            pitch: p.pitch as f64,
            gain: p.volume,
            pan: p.pan.clamp(-1.0, 1.0),
            handle,
            ..Voice::new(Kind::Sfx, id, pcm)
        });
        len
    }

    /// Ends an effect started with this handle (a short fade against clicks).
    pub fn stop(&mut self, handle: u64) {
        let Ok(mut st) = self.state.lock() else { return };
        for v in st.voices.iter_mut().filter(|v| v.handle == Some(handle)) {
            v.fade_out(0.05);
        }
    }

    /// Random pitch factor around 1 (footsteps); independent from the game's RNG.
    pub fn jitter(&mut self, amount: f32) -> f32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        let r = (x >> 11) as f32 / (1u64 << 53) as f32;
        1.0 + (r * 2.0 - 1.0) * amount
    }

    /// Dev audio tab: plays any sound once (music and ambience too) at full volume, replacing the
    /// previous preview. The game's own sounds fade out meanwhile (and come back afterwards, also
    /// after `stop_all`).
    pub fn preview(&mut self, kind: Kind, id: &str) {
        let Some(pcm) = self.pcm(kind, id) else { return };
        if std::mem::take(&mut self.stopped) {
            let (music, ambience) = (self.music.clone(), self.ambience.clone());
            self.switch(Kind::Music, music.as_deref(), 1.0);
            self.switch(Kind::Ambience, ambience.as_deref(), 1.0);
        }
        let Ok(mut st) = self.state.lock() else { return };
        st.voices.retain(|v| !v.preview);
        st.voices.push(Voice { preview: true, ..Voice::new(Kind::Sfx, &format!("preview:{id}"), pcm) });
    }

    /// Dev audio tab: silences everything, music and ambience included, until the next preview.
    pub fn stop_all(&mut self) {
        self.stopped = true;
        if let Ok(mut st) = self.state.lock() {
            st.voices.clear();
        }
    }

    /// A changed audio file: drop it from the cache; a playing song/ambience continues with the new
    /// version at the same position (same pattern row for `.song`). Returns true if it was ours.
    pub fn reload(&mut self, path: &Path) -> bool {
        let Ok(rel) = path.strip_prefix(self.game_dir.join("assets")) else { return false };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let Some((dir, file)) = rel.split_once('/') else { return false };
        let kind = match dir {
            "music" => Kind::Music,
            "ambience" => Kind::Ambience,
            "sfx" => Kind::Sfx,
            _ => return false,
        };
        let id = match file.rsplit_once('.') {
            Some((stem, _)) => stem.to_string(),
            None => return false,
        };
        self.cache.remove(&(kind, id.clone()));
        if kind == Kind::Sfx {
            return true;
        }
        let Some(new) = self.pcm(kind, &id) else { return true };
        if let Ok(mut st) = self.state.lock() {
            for v in st.voices.iter_mut().filter(|v| v.kind == kind && v.id == id && !v.fading_out) {
                v.pos = map_position(&v.pcm, &new, v.pos);
                v.pcm = new.clone();
            }
        }
        true
    }

    /// Ids of sounds currently playing (dev audio tab).
    /// Playing voices: kind, id, position (s), peak level (0..1).
    pub fn playing(&self) -> Vec<(Kind, String, f32, f32)> {
        let Ok(st) = self.state.lock() else { return Vec::new() };
        st.voices.iter().map(|v| (v.kind, v.id.clone(), v.pos as f32 / SAMPLE_RATE as f32, v.level)).collect()
    }

    /// Available sound ids per kind (dev audio tab).
    pub fn list(&self, kind: Kind) -> Vec<String> {
        let mut out = Vec::new();
        let base = self.game_dir.join("assets").join(kind.dir());
        collect_ids(&base, &base, kind.exts(), &mut out);
        // files packed into the browser build
        for f in crate::vfs::packed_below(&base) {
            if let Some((id, ext)) = f.rsplit_once('.')
                && kind.exts().contains(&ext)
            {
                out.push(id.to_string());
            }
        }
        out.sort();
        out.dedup();
        out
    }
}

fn collect_ids(dir: &Path, base: &Path, exts: &[&str], out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_ids(&p, base, exts, out);
        } else if let Some(ext) = p.extension().and_then(|e| e.to_str())
            && exts.contains(&ext)
            && let Ok(rel) = p.with_extension("").strip_prefix(base)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Maps a play position from an old to a new version of a song: same row, same offset in the row.
pub fn map_position(old: &Pcm, new: &Pcm, pos: f64) -> f64 {
    let frames = new.frames().max(1) as f64;
    if old.row_starts.is_empty() || new.row_starts.is_empty() {
        return pos.min(frames - 1.0);
    }
    let p = pos as usize;
    let row = old.row_starts.partition_point(|&s| s <= p).saturating_sub(1);
    let offset = (p - old.row_starts[row]) as f64 + (pos - p as f64);
    let row = row.min(new.row_starts.len() - 1);
    (new.row_starts[row] as f64 + offset).min(frames - 1.0)
}

/// Plays a PCM buffer on the default device and blocks until it ends (assettool).
pub fn play_blocking(pcm: Pcm, seconds: Option<f32>) -> Result<()> {
    let mut sink = rodio::DeviceSinkBuilder::open_default_sink().context("opening the audio device")?;
    sink.log_on_drop(false);
    let len = seconds.unwrap_or(pcm.duration());
    let state =
        Arc::new(Mutex::new(MixState { voices: Vec::new(), volume: [1.0; 3], muted: false, duck: 0.0 }));
    let voice = Voice { looped: seconds.is_some(), ..Voice::new(Kind::Sfx, "", Arc::new(pcm)) };
    state.lock().unwrap().voices.push(voice);
    sink.mixer().add(MixSource { state, buf: Vec::new(), idx: 0 });
    std::thread::sleep(Duration::from_secs_f32(len + 0.2));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize, v: f32) -> Arc<Pcm> {
        Arc::new(Pcm {
            rate: SAMPLE_RATE,
            samples: vec![v; frames * 2],
            loop_start: None,
            row_starts: vec![],
        })
    }

    #[test]
    fn crossfade_and_loop() {
        let mut st = MixState { voices: Vec::new(), volume: [1.0; 3], muted: false, duck: 0.0 };
        let mut a = Voice { looped: true, ..Voice::new(Kind::Music, "a", tone(50, 0.5)) };
        a.fade_out(100.0 / SAMPLE_RATE as f32);
        st.voices.push(a);
        let mut out = vec![0.0; 400];
        st.mix(&mut out);
        // fades out over 100 frames, then the voice is gone
        assert!(out[0] > 0.45 && out[2 * 150] == 0.0);
        assert!(st.voices.is_empty());
    }

    #[test]
    fn preview_fades_out_the_game() {
        let mut st = MixState { voices: Vec::new(), volume: [0.5; 3], muted: false, duck: 0.0 };
        let voice =
            |kind, preview| Voice { looped: true, preview, ..Voice::new(kind, "x", tone(100_000, 0.25)) };
        st.voices.push(voice(Kind::Music, false));
        let mut out = vec![0.0; 2 * 64];
        st.mix(&mut out);
        assert!((out[0] - 0.125).abs() < 1e-6, "music at its volume");
        // a preview plays at full volume, the music fades out within DUCK_TIME
        st.voices.push(voice(Kind::Sfx, true));
        let mut out = vec![0.0; 2 * (DUCK_TIME * SAMPLE_RATE as f32) as usize + 2 * 64];
        st.mix(&mut out);
        assert!((out[0] - 0.375).abs() < 1e-3);
        assert!((out[out.len() - 2] - 0.25).abs() < 1e-6, "only the preview is left");
        // when it ends, the music fades back in
        st.voices.retain(|v| !v.preview);
        st.mix(&mut out);
        assert!((out[out.len() - 2] - 0.125).abs() < 1e-6);
    }

    #[test]
    fn music_off_silences_only_music() {
        let s = Settings { music_off: true, ..Default::default() };
        assert_eq!(s.volumes(), [0.0, 0.7, 0.9]);
    }

    #[test]
    fn song_position_maps_by_row() {
        let old = Pcm { rate: 1, samples: vec![0.0; 200], loop_start: None, row_starts: vec![0, 10, 20, 30] };
        let new = Pcm { rate: 1, samples: vec![0.0; 400], loop_start: None, row_starts: vec![0, 20, 40, 60] };
        assert_eq!(map_position(&old, &new, 23.5), 43.5);
        assert_eq!(map_position(&old, &new, 5.0), 5.0);
    }

    #[test]
    fn headless_audio_tracks_without_device() {
        let dir = std::env::temp_dir().join("gaukler_audio_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets/sfx")).unwrap();
        std::fs::write(dir.join("assets/sfx/blip.sfx"), "layer: wave=square freq=440 decay=0.2\n").unwrap();
        let mut a = Audio::new(&dir, false);
        let len = a.play("blip", Placement::default(), None);
        assert!(len > 0.1 && len < 0.5, "{len}");
        assert_eq!(a.play("missing", Placement::default(), None), 0.0);
        assert!(a.messages.iter().any(|m| m.text.contains("missing")));
        a.sync(Kind::Music, Some("x"), 1.0);
        assert_eq!(a.current(Kind::Music), Some("x"));
    }

    #[test]
    fn fades_and_stops() {
        let dir = std::env::temp_dir().join("gaukler_audio_fade_test");
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["music", "sfx"] {
            std::fs::create_dir_all(dir.join("assets").join(d)).unwrap();
        }
        let tune = "layer: wave=square freq=440 decay=2\n";
        std::fs::write(dir.join("assets/music/theme.sfx"), tune).unwrap();
        std::fs::write(dir.join("assets/sfx/blip.sfx"), tune).unwrap();
        let mut a = Audio::new(&dir, false);
        // music fades in over the time asked for
        a.sync(Kind::Music, Some("theme"), 2.0);
        let step = a.state.lock().unwrap().voices[0].fade_step;
        assert!((step * 2.0 * SAMPLE_RATE as f32 - 1.0).abs() < 1e-3, "{step}");
        // an effect stops by its handle, after a short fade
        let pcm = a.pcm(Kind::Sfx, "blip").unwrap();
        let blip = Voice { handle: Some(7), ..Voice::new(Kind::Sfx, "blip", pcm) };
        a.state.lock().unwrap().voices.push(blip);
        a.stop(8);
        a.stop(7);
        let mut st = a.state.lock().unwrap();
        assert!(st.voices[1].fading_out && !st.voices[0].fading_out);
        let mut buf = vec![0.0; SAMPLE_RATE as usize / 10 * 2];
        st.mix(&mut buf);
        assert_eq!(st.voices.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["theme"]);
    }

    #[test]
    fn stop_all_silences_music_until_the_next_preview() {
        let dir = std::env::temp_dir().join("gaukler_audio_stop_test");
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["music", "sfx"] {
            std::fs::create_dir_all(dir.join("assets").join(d)).unwrap();
        }
        let tune = "layer: wave=square freq=440 decay=0.2\n";
        std::fs::write(dir.join("assets/music/theme.sfx"), tune).unwrap();
        std::fs::write(dir.join("assets/music/other.sfx"), tune).unwrap();
        std::fs::write(dir.join("assets/sfx/blip.sfx"), tune).unwrap();
        let mut a = Audio::new(&dir, false);
        let ids = |a: &Audio| a.playing().into_iter().map(|p| p.1).collect::<Vec<_>>();
        a.sync(Kind::Music, Some("theme"), 1.0);
        assert_eq!(ids(&a), ["theme"]);
        a.stop_all();
        assert!(ids(&a).is_empty());
        // the game changing its music does not start it again
        a.sync(Kind::Music, Some("other"), 1.0);
        assert!(ids(&a).is_empty());
        assert_eq!(a.current(Kind::Music), Some("other"));
        // a click on a song in the list plays it, and the game's music is back behind it
        a.preview(Kind::Music, "theme");
        assert_eq!(ids(&a), ["other", "preview:theme"]);
        assert!(!a.is_stopped());
    }
}

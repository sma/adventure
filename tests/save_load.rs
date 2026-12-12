//! Save/load and the player menu.

use gaukler::app::{Engine, SCREEN_H, SCREEN_W};
use gaukler::audio::Kind;
use gaukler::cli::Options;
use gaukler::gfx::Bitmap;
use gaukler::platform::{Input, Key, LEFT};
use std::path::{Path, PathBuf};

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        let name = e.file_name();
        if name == "saves" {
            continue;
        }
        if p.is_dir() {
            copy_dir(&p, &to.join(&name));
        } else {
            std::fs::copy(&p, to.join(&name)).unwrap();
        }
    }
}

fn sandbox_copy(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gaukler_save_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("games/sandbox"), &dir);
    dir
}

fn engine(dir: &Path) -> Engine {
    let opts = Options { game_dir: dir.to_path_buf(), headless: true, ..Default::default() };
    Engine::new(&opts).unwrap()
}

fn key(k: Key) -> Input {
    Input { mouse: Some((160, 100)), keys: vec![k], ..Default::default() }
}

fn click(x: i32, y: i32) -> Input {
    let mut i = Input { mouse: Some((x, y)), ..Default::default() };
    i.pressed[LEFT] = true;
    i.down[LEFT] = true;
    i
}

fn idle() -> Input {
    Input { mouse: Some((160, 100)), ..Default::default() }
}

#[test]
fn menu_save_and_load_slots() {
    let dir = sandbox_copy("menu");
    let mut e = engine(&dir);
    let mut c = Bitmap::new(SCREEN_W, SCREEN_H);
    for _ in 0..60 {
        e.tick();
        e.frame(&idle(), &mut c);
    }
    e.console_eval(
        "vars.answer = 42; rooms.street.objects.barrel.state = 'empty'; actors.elowen.give('key')",
    );
    // Esc opens the menu, the game stands still
    e.frame(&key(Key::Escape), &mut c);
    assert!(e.menu.is_some());
    let t = e.game.world.time;
    for _ in 0..30 {
        e.tick();
    }
    assert_eq!(e.game.world.time, t, "paused in the menu");
    // Save → slot 1 (first cell)
    e.frame(&click(160, 40 + 22 + 9), &mut c);
    e.frame(&idle(), &mut c);
    e.frame(&click(30, 50), &mut c);
    assert!(e.menu.is_none(), "saving closes the menu");
    assert!(dir.join("saves/slot-1.json").exists());
    let thumb = Bitmap::load_png(&dir.join("saves/slot-1.png")).unwrap();
    assert_eq!((thumb.w, thumb.h), (80, 60));

    // change the state, enter another room
    e.console_eval("vars.answer = 1; rooms.street.objects.barrel.state = 'full'");
    e.game.enter_room("shop", Some("door"));
    for _ in 0..30 {
        e.tick();
    }
    assert_eq!(e.audio.current(Kind::Music), Some("shop"));

    // Esc → Load → slot 1
    e.frame(&key(Key::Escape), &mut c);
    e.frame(&click(160, 40 + 2 * 22 + 9), &mut c);
    e.frame(&idle(), &mut c);
    e.frame(&click(30, 50), &mut c);
    assert!(e.menu.is_none());
    for _ in 0..5 {
        e.tick();
    }
    assert_eq!(e.console_eval("vars.answer"), "42");
    assert_eq!(e.game.world.room, "street");
    assert_eq!(e.game.object_state("street", "barrel").as_deref(), Some("empty"));
    assert!(e.game.world.actor("elowen").unwrap().inventory.contains(&"key".to_string()));
    assert_eq!(e.audio.current(Kind::Music), Some("street"), "music restored");
    // loading in the shop restarts the room's ambient task (no enter script)
    e.game.enter_room("shop", Some("door"));
    for _ in 0..10 {
        e.tick();
    }
    e.frame(&key(Key::F5), &mut c);
    e.frame(&key(Key::F9), &mut c);
    let tasks = e.script.as_ref().unwrap().tasks(&mut e.game);
    assert!(tasks.contains("ambient:shop"), "{tasks}");
}

#[test]
fn quick_save_and_load() {
    let dir = sandbox_copy("quick");
    let mut e = engine(&dir);
    let mut c = Bitmap::new(SCREEN_W, SCREEN_H);
    for _ in 0..30 {
        e.tick();
        e.frame(&idle(), &mut c);
    }
    // F9 without a save: nothing happens
    e.frame(&key(Key::F9), &mut c);
    e.console_eval("vars.q = 'saved'");
    e.frame(&key(Key::F5), &mut c);
    assert!(dir.join("saves/slot-quick.json").exists());
    e.console_eval("vars.q = 'changed'");
    e.frame(&key(Key::F9), &mut c);
    assert_eq!(e.console_eval("vars.q"), "\"saved\"");
    // no saving during a cutscene
    e.game.cutscene_begin();
    assert!(!e.can_save());
    e.game.cutscene_end();
    // --load at startup
    let opts =
        Options { game_dir: dir.clone(), headless: true, load: Some("quick".into()), ..Default::default() };
    let mut e2 = Engine::new(&opts).unwrap();
    assert_eq!(e2.console_eval("vars.q"), "\"saved\"");
}

#[test]
fn overwriting_a_slot_and_quitting_need_a_second_click() {
    let dir = sandbox_copy("confirm");
    let mut e = engine(&dir);
    let mut c = Bitmap::new(SCREEN_W, SCREEN_H);
    e.frame(&idle(), &mut c);
    let save_in_slot_1 = |e: &mut Engine, c: &mut Bitmap| {
        e.frame(&key(Key::Escape), c);
        e.frame(&click(160, 40 + 22 + 9), c);
        e.frame(&idle(), c);
        e.frame(&click(30, 50), c);
    };
    save_in_slot_1(&mut e, &mut c);
    assert!(e.menu.is_none(), "an empty slot is saved at once");
    let saved = std::fs::read_to_string(dir.join("saves/slot-1.json")).unwrap();
    e.console_eval("vars.answer = 7");
    save_in_slot_1(&mut e, &mut c);
    assert!(e.menu.is_some(), "the first click on a used slot only asks");
    assert_eq!(std::fs::read_to_string(dir.join("saves/slot-1.json")).unwrap(), saved);
    e.frame(&click(30, 50), &mut c);
    assert!(e.menu.is_none(), "the second click saves");
    assert!(std::fs::read_to_string(dir.join("saves/slot-1.json")).unwrap().contains("\"answer\": 7"));

    // Quit: once asks, moving away forgets it, twice quits
    let quit = (160, 40 + 5 * 22 + 9);
    e.frame(&key(Key::Escape), &mut c);
    e.frame(&click(quit.0, quit.1), &mut c);
    assert!(!e.quit);
    e.frame(&idle(), &mut c);
    e.frame(&click(quit.0, quit.1), &mut c);
    assert!(!e.quit, "asks again after the mouse left the button");
    e.frame(&click(quit.0, quit.1), &mut c);
    assert!(e.quit);
}

#[test]
fn options_speech_backdrop_toggle_persists() {
    let dir = sandbox_copy("options_speech_bg");
    let mut e = engine(&dir);
    let mut c = Bitmap::new(SCREEN_W, SCREEN_H);
    assert!(e.game.rt.speech_bg);
    // Esc → Options (index 3) → Speech backdrop button at y=144..160
    e.frame(&key(Key::Escape), &mut c);
    e.frame(&click(160, 40 + 3 * 22 + 9), &mut c);
    e.frame(&idle(), &mut c);
    e.frame(&click(160, 152), &mut c);
    assert!(!e.game.rt.speech_bg);
    assert!(!e.audio.settings.speech_bg);
    // Persisted to saves/settings.json across restart
    let e2 = engine(&dir);
    assert!(!e2.game.rt.speech_bg);
    assert!(!e2.audio.settings.speech_bg);
}

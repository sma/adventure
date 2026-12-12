//! Running without windows: screenshots and automated tests.

use crate::app::{Engine, SCREEN_H, SCREEN_W};
use crate::cli::Options;
use crate::gfx::Bitmap;
use crate::platform::Input;
use anyhow::{Result, bail};

pub fn run(opts: &Options) -> Result<i32> {
    let mut engine = Engine::new(opts)?;
    if let Some(out) = &opts.export_defs {
        if engine.script.is_none() {
            bail!("no definitions: {:?}", engine.console);
        }
        std::fs::write(out, serde_json::to_string_pretty(&engine.game.defs)? + "\n")?;
        println!("wrote {}", out.display());
        return Ok(0);
    }
    if let Some(shot) = &opts.shot {
        let mut scratch = Bitmap::new(SCREEN_W, SCREEN_H);
        for &(x, y) in &opts.clicks {
            let mut input = Input { mouse: Some((x, y)), ..Default::default() };
            input.pressed[crate::platform::LEFT] = true;
            input.down[crate::platform::LEFT] = true;
            engine.frame(&input, &mut scratch);
            engine.tick();
        }
        for _ in 0..opts.ticks.max(1) {
            engine.tick();
        }
        if let Some(tool) = &opts.dev_tab {
            engine.dev_show(tool);
        }
        let mut frame = Bitmap::new_scaled(SCREEN_W, SCREEN_H, opts.scale.max(1) as i32);
        let input = Input { mouse: opts.mouse, ..Default::default() };
        engine.frame(&input, &mut frame);
        frame.opaque().save_png(shot)?;
        for m in engine.assets.take_messages() {
            eprintln!("{m}");
        }
        println!("wrote {}", shot.display());
        return Ok(0);
    }
    if let Some(name) = &opts.test {
        return run_test(&mut engine, name);
    }
    bail!("--headless needs --shot, --test or --export-defs")
}

/// Max. simulated game time for one test (ticks).
const TEST_TICKS: u64 = 60 * 60 * 30;

/// Runs a JS test (`test("name", async t => …)`) and returns the exit code (0 = passed).
pub fn run_test(engine: &mut Engine, name: &str) -> Result<i32> {
    if engine.script.is_none() {
        eprintln!("FAILED: scripts did not load");
        return Ok(1);
    }
    println!("test {name}");
    engine.game.test_result = None;
    engine.game.test_failures.clear();
    engine.game.log(format!("starting test {name}"));
    let ev = serde_json::json!({"type": "test", "name": name});
    if let Some(sc) = &engine.script
        && let Err(e) = sc.dispatch(&mut engine.game, &ev)
    {
        eprintln!("FAILED: {e}");
        return Ok(1);
    }
    engine.pump();
    let shots_dir = engine.game.game_dir.join("saves/shots");
    let mut frame = Bitmap::new(SCREEN_W, SCREEN_H);
    let mut ticks = 0;
    while engine.game.test_result.is_none() && ticks < TEST_TICKS {
        engine.tick();
        ticks += 1;
        for shot in std::mem::take(&mut engine.game.shots) {
            engine.frame(&Input { mouse: Some((-10, -10)), ..Default::default() }, &mut frame);
            std::fs::create_dir_all(&shots_dir)?;
            let path = shots_dir.join(format!("test-{shot}.png"));
            frame.clone().opaque().save_png(&path)?;
            println!("shot {}", path.display());
        }
    }
    let secs = ticks as f64 / 60.0;
    match engine.game.test_result.clone() {
        Some((true, _)) => {
            println!("PASSED {name} ({secs:.1} s game time)");
            Ok(0)
        }
        Some((false, msg)) => {
            println!("FAILED {name}: {msg} ({secs:.1} s game time)");
            Ok(1)
        }
        None => {
            println!("FAILED {name}: timeout after {secs:.0} s game time");
            Ok(1)
        }
    }
}

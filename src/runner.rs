//! The windowed main loop: the game window and the fixed-timestep loop. Natively it owns the thread (`run`); in the browser it is spawned (`spawn`).

use crate::app::{Engine, SCREEN_H, SCREEN_W, TICK_MS};
use crate::cli::Options;
use crate::gfx::Bitmap;
use crate::platform::PixelWindow;
use anyhow::Result;
use web_time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::WindowId;

/// Frames per second of the game window.
const FPS: u32 = 60;

/// The game window until the game quits.
#[cfg(not(target_arch = "wasm32"))]
pub fn run(opts: Options) -> Result<()> {
    let event_loop = EventLoop::new()?;
    let mut app = App::new(opts)?;
    event_loop.run_app(&mut app)?;
    // close the window before the engine shuts down (saves, audio)
    app.game = None;
    app.engine.shutdown();
    app.error.map_or(Ok(()), Err)
}

/// In the browser: the game in a canvas appended to the page. Returns at once; the browser drives
/// the event loop.
#[cfg(target_arch = "wasm32")]
pub fn spawn(opts: Options) -> Result<()> {
    use winit::platform::web::EventLoopExtWebSys;
    let event_loop = EventLoop::new()?;
    event_loop.spawn_app(App::new(opts)?);
    Ok(())
}

impl App {
    fn new(opts: Options) -> Result<App> {
        let scale = opts.scale.max(1) as i32;
        Ok(App {
            engine: Engine::new(&opts)?,
            opts,
            game: None,
            frame: Bitmap::new_scaled(SCREEN_W, SCREEN_H, scale),
            last: Instant::now(),
            next: Instant::now(),
            acc: 0.0,
            frames: 0,
            error: None,
        })
    }
}

/// The game window and the fixed-timestep main loop.
struct App {
    opts: Options,
    engine: Engine,
    game: Option<PixelWindow>,
    frame: Bitmap,
    last: Instant,
    /// When the next frame is due.
    next: Instant,
    /// Milliseconds of game time not yet simulated.
    acc: f64,
    frames: u32,
    error: Option<anyhow::Error>,
}

impl App {
    /// One frame: input, fixed logic ticks, drawing. Returns false to quit.
    fn step(&mut self) -> Result<bool> {
        let Some(game) = self.game.as_mut() else { return Ok(true) };
        self.frames += 1;
        if !game.is_open() || self.engine.quit || self.opts.quit_after.is_some_and(|n| self.frames > n) {
            return Ok(false);
        }
        let now = Instant::now();
        self.acc = (self.acc + now.duration_since(self.last).as_secs_f64() * 1000.0).min(TICK_MS * 6.0);
        self.last = now;

        let input = game.poll();
        let ticks = ((self.acc / TICK_MS) as u32).max(1);
        self.acc = (self.acc - ticks as f64 * TICK_MS).max(0.0);
        for _ in 0..ticks.min(5) {
            self.engine.tick();
        }

        let scale = game.pixel_scale();
        if self.frame.scale != scale {
            self.frame = Bitmap::new_scaled(SCREEN_W, SCREEN_H, scale);
        }
        self.engine.frame(&input, &mut self.frame);
        game.present(&self.frame)?;
        Ok(true)
    }

    fn fail(&mut self, el: &ActiveEventLoop, e: anyhow::Error) {
        self.error = Some(e);
        el.exit();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.game.is_some() {
            return;
        }
        let title = self.engine.title();
        match PixelWindow::new(el, &title, SCREEN_W, SCREEN_H, self.opts.scale) {
            Ok(w) => self.game = Some(w),
            Err(e) => self.fail(el, e),
        }
    }

    fn window_event(&mut self, _el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if let Some(w) = self.game.as_mut().filter(|w| w.id() == id) {
            w.handle(&event);
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let now = Instant::now();
        if now >= self.next {
            match self.step() {
                Ok(true) => {}
                Ok(false) => return el.exit(),
                Err(e) => return self.fail(el, e),
            }
            let period = Duration::from_secs(1) / FPS;
            self.next = (self.next + period).max(now);
        }
        el.set_control_flow(ControlFlow::WaitUntil(self.next));
    }
}

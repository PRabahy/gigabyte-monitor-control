//! The panel's window and the main loop. The window starts hidden and is drawn on the CPU (see
//! [`crate::raster`]); while it is hidden, only [`App::logic`] runs, and only when woken.

use std::error::Error;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui_winit::accesskit_winit;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowAttributes, WindowId, WindowLevel};

use crate::App;
use crate::raster::{Canvas, Raster};

/// Shortest time between two frames.
const FRAME: Duration = Duration::from_millis(16);
/// The same for animations (the busy spinner), which don't need to be that smooth.
const ANIMATION_FRAME: Duration = Duration::from_millis(33);

pub enum Wake {
    Logic,
    AccessKit(accesskit_winit::Event),
}

impl From<accesskit_winit::Event> for Wake {
    fn from(e: accesskit_winit::Event) -> Self {
        Self::AccessKit(e)
    }
}

/// Makes the main loop call [`App::logic`] soon. For other threads.
#[derive(Clone)]
pub struct Waker(EventLoopProxy<Wake>);

impl Waker {
    pub fn wake(&self) {
        let _ = self.0.send_event(Wake::Logic);
    }
}

type Surface = softbuffer::Surface<Arc<Window>, Arc<Window>>;

struct Running {
    window: Arc<Window>,
    surface: Surface,
    ctx: egui::Context,
    input: egui_winit::State,
    raster: Raster,
    app: App,
    /// When to call `logic`, and when to draw, next.
    logic_at: Option<Instant>,
    draw_at: Option<Instant>,
    drawn: Instant,
}

struct Shell {
    title: String,
    size: [f32; 2],
    background: bool,
    proxy: EventLoopProxy<Wake>,
    running: Option<Running>,
    error: Option<Box<dyn Error>>,
}

/// Run the app until it exits. `background`: don't open the panel at the start.
pub fn run(title: &str, size: [f32; 2], background: bool) -> Result<(), Box<dyn Error>> {
    let event_loop = EventLoop::<Wake>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();
    let mut shell = Shell { title: title.into(), size, background, proxy, running: None, error: None };
    event_loop.run_app(&mut shell)?;
    shell.error.map_or(Ok(()), Err)
}

impl Running {
    fn new(event_loop: &ActiveEventLoop, shell: &Shell) -> Result<Self, Box<dyn Error>> {
        let proxy = &shell.proxy;
        let attributes = WindowAttributes::default()
            .with_title(&shell.title)
            .with_inner_size(LogicalSize::new(shell.size[0], shell.size[1]))
            .with_resizable(false)
            .with_decorations(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_visible(!cfg!(windows)); // elsewhere `win` can't show it later
        #[cfg(windows)]
        let attributes = {
            use winit::platform::windows::WindowAttributesExtWindows;
            // The shadow also brings the thin border and allows rounded corners.
            attributes.with_skip_taskbar(true).with_undecorated_shadow(true)
        };
        let window = Arc::new(event_loop.create_window(attributes)?);
        let ctx = egui::Context::default();
        let mut input = egui_winit::State::new(
            ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(1024), // keeps the font texture small
        );
        input.init_accesskit(event_loop, &window, proxy.clone());
        let surface = Surface::new(&softbuffer::Context::new(window.clone())?, window.clone())?;
        let mut app = App::new(&window, Waker(proxy.clone())).map_err(|e| e as Box<dyn Error>)?;
        if !shell.background {
            app.show();
        }
        let now = Instant::now();
        Ok(Self {
            window,
            surface,
            ctx,
            input,
            raster: Raster::default(),
            app,
            logic_at: Some(now),
            draw_at: Some(now),
            drawn: now,
        })
    }

    /// Do what is due and say when to come back.
    fn turn(&mut self) -> ControlFlow {
        let now = Instant::now();
        let due = |t: Option<Instant>| t.is_some_and(|t| t <= now);
        if due(self.logic_at) {
            let was_visible = self.app.visible();
            self.app.logic();
            self.logic_at = self.app.next_logic();
            // Whatever that changed may show; and a panel just opened must not appear empty.
            self.draw_at = Some(if was_visible { self.drawn + FRAME } else { now });
        }
        if !self.app.visible() {
            self.draw_at = None;
            self.free_picture();
        } else if due(self.draw_at) {
            self.draw();
        }
        match self.logic_at.into_iter().chain(self.draw_at).min() {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        }
    }

    fn draw_soon(&mut self) {
        self.draw_at = Some(self.drawn + FRAME);
    }

    fn draw(&mut self) {
        self.drawn = Instant::now();
        self.draw_at = None;
        let raw = self.input.take_egui_input(&self.window);
        let app = &mut self.app;
        let mut out = self.ctx.run_ui(raw, |ui| app.ui(ui));
        self.input.handle_platform_output(&self.window, out.platform_output);
        for (id, deltas) in out.textures_delta.set.drain() {
            deltas.iter().for_each(|d| self.raster.set_texture(id, d));
        }
        let scale = out.pixels_per_point;
        let primitives = self.ctx.tessellate(out.shapes, scale);
        if let Err(e) = self.present(scale, &primitives) {
            eprintln!("could not draw the panel: {e}");
        }
        for id in out.textures_delta.free.drain() {
            self.raster.free_texture(id);
        }
        // egui's own timing: animations, tooltips, ...
        let delay = out.viewport_output.get(&egui::ViewportId::ROOT).map_or(Duration::MAX, |v| v.repaint_delay);
        self.draw_at = self.drawn.checked_add(delay.max(ANIMATION_FRAME));
        // A click may have given `logic` something to do. Keep a wake-up that came in meanwhile.
        self.logic_at = self.logic_at.into_iter().chain(self.app.next_logic()).min();
    }

    /// Give back the picture's memory while nobody can see it. `present` makes a new one.
    fn free_picture(&mut self) {
        let _ = self.surface.resize(NonZeroU32::MIN, NonZeroU32::MIN);
    }

    fn present(&mut self, scale: f32, primitives: &[egui::ClippedPrimitive]) -> Result<(), softbuffer::SoftBufferError> {
        let size = self.window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return Ok(()) };
        self.surface.resize(w, h)?;
        let mut buffer = self.surface.buffer_mut()?;
        let mut canvas = Canvas { pixels: &mut buffer, width: size.width as usize, height: size.height as usize };
        self.raster.paint(&mut canvas, scale, primitives);
        buffer.present()
    }
}

impl ApplicationHandler<Wake> for Shell {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.running.is_none() {
            match Running::new(event_loop, self) {
                Ok(r) => self.running = Some(r),
                Err(e) => {
                    self.error = Some(e);
                    event_loop.exit();
                }
            }
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, event: Wake) {
        let Some(r) = &mut self.running else { return };
        match event {
            Wake::Logic => r.logic_at = Some(Instant::now()),
            // Screen readers.
            Wake::AccessKit(e) => {
                match e.window_event {
                    accesskit_winit::WindowEvent::InitialTreeRequested => r.ctx.enable_accesskit(),
                    accesskit_winit::WindowEvent::ActionRequested(a) => r.input.on_accesskit_action_request(a),
                    accesskit_winit::WindowEvent::AccessibilityDeactivated => r.ctx.disable_accesskit(),
                }
                r.draw_soon();
            }
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(r) = &mut self.running else { return };
        if r.input.on_window_event(&r.window, &event).repaint {
            r.draw_soon();
        }
        match event {
            WindowEvent::CloseRequested => r.app.hide(),
            WindowEvent::RedrawRequested if r.app.visible() => r.draw(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(r) = &mut self.running {
            event_loop.set_control_flow(r.turn());
        }
    }
}

//! A known backdrop for the window blur tests: a borderless maximised window of vertical bands
//! [`BAND`] px wide, alternating a 2 px black and white checker and solid black. Behind a translucent window
//! the checker shows sharp without blur, as even grey with it; an opaque window shows no bands at all.
//!
//!   pattern     until the window is closed or the process killed

use std::num::NonZeroU32;
use std::sync::Arc;

use softbuffer::{Context, Surface};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::{Window, WindowId};

/// Band width in device px: wide enough that the strongest blur (KWin's default) leaves the bands showing.
const BAND: u32 = 512;

/// The pattern's 0xRRGGBB at device px (x, y).
fn pixel(x: u32, y: u32) -> u32 {
    let checker = (x / BAND).is_multiple_of(2);
    if checker && (x / 2 + y / 2).is_multiple_of(2) {
        0xffffff
    } else {
        0
    }
}

#[derive(Default)]
struct App {
    window: Option<Arc<Window>>,
    surface: Option<Surface<Arc<Window>, Arc<Window>>>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("loadout pattern")
            .with_decorations(false)
            // not fullscreen: macOS would give it a Space of its own, away from the window under test
            .with_maximized(true);
        let window = Arc::new(event_loop.create_window(attrs).expect("a window"));
        let context = Context::new(window.clone()).expect("a softbuffer context");
        self.surface = Some(Surface::new(&context, window.clone()).expect("a softbuffer surface"));
        window.request_redraw();
        self.window = Some(window);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => {
                let (Some(window), Some(surface)) = (&self.window, &mut self.surface) else {
                    return;
                };
                let size = window.inner_size();
                let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
                    return;
                };
                surface.resize(w, h).expect("a surface size");
                let mut buf = surface.buffer_mut().expect("a buffer");
                for (i, p) in buf.iter_mut().enumerate() {
                    let i = i as u32;
                    *p = pixel(i % size.width, i / size.width);
                }
                buf.present().expect("a present");
            }
            _ => {}
        }
    }
}

fn main() {
    let event_loop = EventLoop::new().expect("an event loop");
    event_loop.run_app(&mut App::default()).expect("the event loop");
}

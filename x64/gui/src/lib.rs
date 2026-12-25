pub mod locale;
pub mod window;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::rc::Rc;

#[allow(clippy::all, clippy::todo)]
mod ui {
    slint::include_modules!();
}

pub use slint;
pub use ui::*;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

pub struct Offscreen {
    surface: Rc<MinimalSoftwareWindow>,
    width: u32,
    height: u32,
}

impl Offscreen {
    pub fn new(width: u32, height: u32) -> Result<Self, slint::PlatformError> {
        let surface = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(surface.clone())))
            .map_err(|error| slint::PlatformError::Other(error.to_string()))?;
        surface.set_size(slint::PhysicalSize::new(width, height));
        Ok(Self { surface, width, height })
    }

    pub fn frame(&self) -> Vec<u8> {
        slint::platform::update_timers_and_animations();
        let mut pixels = vec![slint::Rgb8Pixel::default(); (self.width * self.height) as usize];
        self.surface.request_redraw();
        self.surface.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, self.width as usize);
        });
        pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect()
    }
}

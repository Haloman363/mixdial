//! The on-screen popup: a window over everything else, shown while the dial turns.
//!
//! It uses X11 (XWayland on Wayland), because plain Wayland windows cannot place themselves over a game.
use std::error::Error;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::paint::{self, Canvas, Mix, POPUP_SIZE};

const SHOWN_FOR: Duration = Duration::from_millis(1800);

#[derive(Default)]
pub struct Popup {
    window: Option<Window>,
    hide_at: Option<Instant>,
    /// The id of the notification shown where there is no X display.
    notification: String,
}

impl Popup {
    pub fn show(&mut self, mix: &Mix) {
        self.hide_at = Some(Instant::now() + SHOWN_FOR);
        // the second try is for an X server that went away
        for _ in 0..2 {
            if self.window.is_none() {
                self.window = Window::open().ok();
            }
            match &self.window {
                Some(window) if window.draw(mix).is_ok() => return,
                Some(_) => self.window = None,
                None => break,
            }
        }
        self.notify(mix);
    }

    /// Hide when it is time. Says how long until then.
    pub fn tick(&mut self) -> Option<Duration> {
        let left = self.hide_at?.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            return Some(left);
        }
        self.hide_at = None;
        self.window = None; // opening it again takes a millisecond, so nothing is kept
        None
    }

    fn notify(&mut self, mix: &Mix) {
        let id = if self.notification.is_empty() { "0" } else { &self.notification };
        let body = format!("Game {}%\nChat {}%", mix.values[0], mix.values[1]);
        let output = Command::new("notify-send")
            .args(["--print-id", "--replace-id", id, "--expire-time", "1800", "--urgency", "critical"])
            .args(["--app-name", "Mixdial", "--icon", "audio-headphones", &mix.label(), &body])
            .stderr(Stdio::null())
            .output();
        if let Ok(output) = output {
            self.notification = String::from_utf8_lossy(&output.stdout).trim().into();
        }
    }
}

struct Window {
    connection: RustConnection,
    id: u32,
    gc: u32,
    /// The empty card.
    card: Canvas,
}

impl Window {
    fn open() -> Result<Self, Box<dyn Error>> {
        let (c, screen) = x11rb::connect(None)?;
        let screen = &c.setup().roots[screen];
        let root = screen.root;
        let visual = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| &d.visuals)
            .find(|v| v.class == VisualClass::TRUE_COLOR && v.red_mask == 0xff0000)
            .ok_or("no transparency")?
            .visual_id;
        let dpi = x11rb::resource_manager::new_from_default(&c)?.get_value("Xft.dpi", "")?.unwrap_or(96.0f32);
        let scale = (dpi / 96.0).clamp(1.0, 4.0);
        let (width, height) = ((POPUP_SIZE.0 * scale).round() as u16, (POPUP_SIZE.1 * scale).round() as u16);

        // the primary monitor, else the first, else the whole screen
        let monitors = c.randr_get_monitors(root, true)?.reply().map(|r| r.monitors).unwrap_or_default();
        let (x, y, w, h) = match monitors.iter().find(|m| m.primary).or(monitors.first()) {
            Some(m) => (m.x as i32, m.y as i32, m.width as i32, m.height as i32),
            None => (0, 0, screen.width_in_pixels as i32, screen.height_in_pixels as i32),
        };
        let (x, y) = (x + (w - width as i32) / 2, y + h - height as i32 - h / 10);

        let (id, gc, colormap) = (c.generate_id()?, c.generate_id()?, c.generate_id()?);
        c.create_colormap(ColormapAlloc::NONE, colormap, root, visual)?;
        let options =
            CreateWindowAux::new().colormap(colormap).border_pixel(0).background_pixel(0).override_redirect(1);
        c.create_window(
            32,
            id,
            root,
            x as i16,
            y as i16,
            width,
            height,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &options,
        )?
        .check()?;
        c.create_gc(gc, id, &CreateGCAux::new().graphics_exposures(0))?;
        c.change_property8(PropMode::REPLACE, id, AtomEnum::WM_NAME, AtomEnum::STRING, b"Mixdial")?;
        c.change_property8(PropMode::REPLACE, id, AtomEnum::WM_CLASS, AtomEnum::STRING, b"mixdial\0Mixdial\0")?;
        // clicks go to whatever is underneath
        c.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, id, 0, 0, &[])?;
        Ok(Window { id, gc, card: paint::card(scale), connection: c })
    }

    fn draw(&self, mix: &Mix) -> Result<(), Box<dyn Error>> {
        let c = &self.connection;
        let mut canvas = paint::popup(&self.card, mix);
        canvas.pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2)); // X wants BGRA
        let (w, h) = (canvas.width as u16, canvas.height as u16);
        // as the background the server paints it by itself, so we never wait for its events
        let pixmap = c.generate_id()?;
        c.create_pixmap(32, pixmap, self.id, w, h)?;
        c.put_image(ImageFormat::Z_PIXMAP, pixmap, self.gc, w, h, 0, 0, 0, 32, &canvas.pixels)?;
        c.change_window_attributes(self.id, &ChangeWindowAttributesAux::new().background_pixmap(pixmap))?;
        c.free_pixmap(pixmap)?;
        c.clear_area(false, self.id, 0, 0, 0, 0)?;
        c.configure_window(self.id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))?;
        c.map_window(self.id)?.check()?;
        Ok(())
    }
}

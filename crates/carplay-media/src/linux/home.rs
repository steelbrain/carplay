//! The home screen ([`carplay_ui::HomeUi`]) inside the SDL window: SDL input becomes egui
//! input, and egui's meshes are drawn with the window's own SDL renderer
//! (`SDL_RenderGeometry`), so no OpenGL context or other renderer is needed.
//!
//! egui hands out premultiplied colours; SDL's standard blending expects straight alpha (and
//! the software renderer supports no custom blend modes), so texture pixels and vertex
//! colours are converted back to straight alpha on the way in.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use carplay_ui::egui::{
    self, ClippedPrimitive, Event as EguiEvent, ImageData, Key as EguiKey, Modifiers, Pos2,
    RawInput, TextureId, TouchPhase, ViewportId, epaint::Primitive, vec2,
};
use carplay_ui::{HomeAction, HomeModel, HomeUi, SystemFonts};
use sdl2::event::{Event, WindowEvent};
use sdl2::keyboard::{Keycode, Mod};
use sdl2::mouse::{MouseButton, MouseWheelDirection};
use sdl2::pixels::{Color, PixelFormatEnum};
use sdl2::rect::{FPoint, Rect};
use sdl2::render::{BlendMode, Canvas, RenderTarget, ScaleMode, Texture, TextureCreator, Vertex};

use crate::MediaError;

/// Mouse events SDL synthesizes from touches carry this mouse id.
const SDL_TOUCH_MOUSEID: u32 = u32::MAX;
/// Repaint delays egui asks for beyond this mean "no repaint needed".
const NEVER: Duration = Duration::from_secs(3600);

/// Window size in SDL window units and the renderer's output size in pixels.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Geometry {
    pub window: (u32, u32),
    pub output: (u32, u32),
}

impl Geometry {
    fn pixels_per_point(self) -> f32 {
        carplay_ui::pixels_per_point(self.output.0, self.output.1)
    }

    /// Output pixels per window unit (above 1 on high-DPI screens).
    #[allow(clippy::cast_precision_loss)] // Window sizes are far below 2^24.
    fn density(self) -> (f32, f32) {
        let (ww, wh) = (self.window.0.max(1) as f32, self.window.1.max(1) as f32);
        (self.output.0 as f32 / ww, self.output.1 as f32 / wh)
    }

    /// A position in window units as egui points.
    #[allow(clippy::cast_precision_loss)]
    fn window_to_points(self, x: i32, y: i32) -> Pos2 {
        let (dx, dy) = self.density();
        let ppp = self.pixels_per_point();
        Pos2::new(x as f32 * dx / ppp, y as f32 * dy / ppp)
    }

    /// A finger position (0..1 across the window) as egui points.
    #[allow(clippy::cast_precision_loss)]
    fn normalized_to_points(self, x: f32, y: f32) -> Pos2 {
        let ppp = self.pixels_per_point();
        Pos2::new(
            x * self.output.0 as f32 / ppp,
            y * self.output.1 as f32 / ppp,
        )
    }
}

/// The home screen's egui state and its textures.
pub(crate) struct Home<'a, T> {
    ctx: egui::Context,
    ui: HomeUi,
    model: HomeModel,
    creator: &'a TextureCreator<T>,
    textures: HashMap<TextureId, Texture<'a>>,
    /// Input gathered since the last frame.
    events: Vec<EguiEvent>,
    modifiers: Modifiers,
    /// The touch (device, finger) acting as the pointer.
    finger: Option<(i64, i64)>,
    start: Instant,
    /// When egui wants to draw again by itself.
    repaint_at: Option<Instant>,
    /// Largest texture side the renderer takes (0: unknown).
    max_texture_side: usize,
    /// Reused vertex buffer.
    vertices: Vec<Vertex>,
}

impl<'a, T> Home<'a, T> {
    pub fn new(creator: &'a TextureCreator<T>, max_texture_side: u32) -> Self {
        let mut ui = HomeUi::new();
        // Names in scripts IBM Plex Sans lacks, in the installed fonts.
        ui.set_system_fonts(SystemFonts::linux());
        Self {
            ctx: egui::Context::default(),
            ui,
            model: HomeModel::default(),
            creator,
            textures: HashMap::new(),
            events: Vec::new(),
            modifiers: Modifiers::NONE,
            finger: None,
            start: Instant::now(),
            repaint_at: None,
            max_texture_side: usize::try_from(max_texture_side).unwrap_or(0),
            vertices: Vec::new(),
        }
    }

    pub fn ui_mut(&mut self) -> &mut HomeUi {
        &mut self.ui
    }

    /// Replaces the model; returns whether it changed.
    pub fn set_model(&mut self, model: HomeModel) -> bool {
        if model == self.model {
            return false;
        }
        self.model = model;
        true
    }

    /// When egui asked to be drawn again without new input.
    pub fn repaint_at(&self) -> Option<Instant> {
        self.repaint_at
    }

    /// The window now shows CarPlay: forget the pointer and go back to the main page.
    pub fn hidden(&mut self) {
        self.ui.reset();
        self.finger = None;
        // Input not drawn yet was meant for the page just left, not for the home screen
        // when it comes back; key releases still count, so no key stays held.
        self.events
            .retain(|event| matches!(event, EguiEvent::Key { pressed: false, .. }));
        self.events.push(EguiEvent::PointerGone);
    }

    /// A key let go while CarPlay has the window. It may have been pressed here before
    /// CarPlay took the window: egui hears of the release, or it would still hold the key
    /// and take its next press here for a repeat, and repeats of Enter and Space press
    /// nothing. At most one release per key waits for the next frame; egui ignores the
    /// release of a key it does not hold.
    pub fn key_up_hidden(&mut self, keycode: Keycode) {
        let Some(key) = egui_key(keycode) else {
            return;
        };
        let waiting = self.events.iter().any(
            |event| matches!(event, EguiEvent::Key { key: k, pressed: false, .. } if *k == key),
        );
        if !waiting {
            self.events.push(EguiEvent::Key {
                key,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: self.modifiers,
            });
        }
    }

    /// Takes an SDL event meant for the home screen. Returns whether it needs a redraw.
    pub fn handle_event(&mut self, event: &Event, geometry: Geometry) -> bool {
        let before = self.events.len();
        match event {
            Event::MouseMotion { which, x, y, .. } if *which != SDL_TOUCH_MOUSEID => {
                self.events
                    .push(EguiEvent::PointerMoved(geometry.window_to_points(*x, *y)));
            }
            Event::MouseButtonDown {
                which,
                mouse_btn,
                x,
                y,
                ..
            }
            | Event::MouseButtonUp {
                which,
                mouse_btn,
                x,
                y,
                ..
            } if *which != SDL_TOUCH_MOUSEID => {
                let Some(button) = pointer_button(*mouse_btn) else {
                    return false;
                };
                let pos = geometry.window_to_points(*x, *y);
                self.events.push(EguiEvent::PointerMoved(pos));
                self.events.push(EguiEvent::PointerButton {
                    pos,
                    button,
                    pressed: matches!(event, Event::MouseButtonDown { .. }),
                    modifiers: self.modifiers,
                });
            }
            Event::MouseWheel {
                which,
                precise_x,
                precise_y,
                direction,
                ..
            } if *which != SDL_TOUCH_MOUSEID => {
                let flip = if *direction == MouseWheelDirection::Flipped {
                    -1.0
                } else {
                    1.0
                };
                self.events.push(EguiEvent::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: vec2(*precise_x, *precise_y) * flip,
                    phase: TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: self.modifiers,
                });
            }
            Event::FingerDown {
                touch_id,
                finger_id,
                x,
                y,
                ..
            } => {
                if self.finger.is_none() {
                    self.finger = Some((*touch_id, *finger_id));
                    let pos = geometry.normalized_to_points(*x, *y);
                    self.events.push(EguiEvent::PointerMoved(pos));
                    self.events.push(EguiEvent::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: self.modifiers,
                    });
                }
            }
            Event::FingerMotion {
                touch_id,
                finger_id,
                x,
                y,
                ..
            } => {
                if self.finger == Some((*touch_id, *finger_id)) {
                    self.events.push(EguiEvent::PointerMoved(
                        geometry.normalized_to_points(*x, *y),
                    ));
                }
            }
            Event::FingerUp {
                touch_id,
                finger_id,
                x,
                y,
                ..
            } => {
                if self.finger == Some((*touch_id, *finger_id)) {
                    self.finger = None;
                    let pos = geometry.normalized_to_points(*x, *y);
                    self.events.push(EguiEvent::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: self.modifiers,
                    });
                    // A finger leaves no hover behind.
                    self.events.push(EguiEvent::PointerGone);
                }
            }
            Event::KeyDown {
                keycode: Some(keycode),
                keymod,
                repeat,
                ..
            }
            | Event::KeyUp {
                keycode: Some(keycode),
                keymod,
                repeat,
                ..
            } => {
                self.modifiers = modifiers(*keymod);
                if let Some(key) = egui_key(*keycode) {
                    self.events.push(EguiEvent::Key {
                        key,
                        physical_key: None,
                        pressed: matches!(event, Event::KeyDown { .. }),
                        repeat: *repeat,
                        modifiers: self.modifiers,
                    });
                }
            }
            Event::TextInput { text, .. } => {
                let text: String = text.chars().filter(|c| !c.is_control()).collect();
                if !text.is_empty() {
                    self.events.push(EguiEvent::Text(text));
                }
            }
            Event::Window { win_event, .. } => match win_event {
                WindowEvent::FocusLost => {
                    self.finger = None;
                    self.events.push(EguiEvent::WindowFocused(false));
                    self.events.push(EguiEvent::PointerGone);
                }
                WindowEvent::FocusGained => self.events.push(EguiEvent::WindowFocused(true)),
                WindowEvent::Leave => self.events.push(EguiEvent::PointerGone),
                _ => {}
            },
            _ => {}
        }
        self.events.len() > before
    }

    /// Runs one egui frame for the current model and draws it over all of `canvas` (cleared
    /// first; not presented). Returns what the user asked for.
    pub fn draw<R: RenderTarget>(
        &mut self,
        canvas: &mut Canvas<R>,
    ) -> Result<Vec<HomeAction>, MediaError> {
        let output_size = canvas.output_size().map_err(MediaError::Sdl)?;
        let ppp = carplay_ui::pixels_per_point(output_size.0, output_size.1);
        #[allow(clippy::cast_precision_loss)]
        let screen = egui::Rect::from_min_size(
            Pos2::ZERO,
            vec2(output_size.0 as f32 / ppp, output_size.1 as f32 / ppp),
        );
        let mut raw = RawInput {
            screen_rect: Some(screen),
            time: Some(self.start.elapsed().as_secs_f64()),
            events: std::mem::take(&mut self.events),
            max_texture_side: (self.max_texture_side > 0).then_some(self.max_texture_side),
            ..RawInput::default()
        };
        raw.viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        let (ui, model) = (&mut self.ui, &self.model);
        let mut actions = Vec::new();
        let mut output = self.ctx.run_pass(raw, |ctx| actions = ui.show(ctx, model));
        self.repaint_at = output
            .viewport_output
            .get(&ViewportId::ROOT)
            .map(|v| v.repaint_delay)
            .filter(|delay| *delay < NEVER)
            .map(|delay| Instant::now() + delay);

        let mut delta = std::mem::take(&mut output.textures_delta);
        for (id, images) in &delta.set {
            for image in images {
                if let Err(err) = self.set_texture(*id, image) {
                    tracing::warn!("home screen texture: {err}");
                }
            }
        }
        let primitives = self
            .ctx
            .tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point);
        // The background's anti-aliased edge fades out over the last pixel row and column;
        // clearing to the same colour keeps that edge from showing whatever was there before.
        let [r, g, b, _] = self.ctx.global_style().visuals.panel_fill.to_array();
        canvas.set_draw_color(Color::RGB(r, g, b));
        canvas.clear();
        let painted = self.paint(canvas, &primitives, output.pixels_per_point, output_size);
        for id in &delta.free {
            self.textures.remove(id);
        }
        delta.clear();
        output.drop_without_applying_deltas();
        painted.map(|()| actions)
    }

    fn set_texture(
        &mut self,
        id: TextureId,
        delta: &egui::epaint::ImageDelta,
    ) -> Result<(), MediaError> {
        let ImageData::Color(image) = &delta.image;
        let [w, h] = image.size;
        let (Ok(width), Ok(height)) = (u32::try_from(w), u32::try_from(h)) else {
            return Err(MediaError::Sdl(format!("texture {w}x{h} too large")));
        };
        if width == 0 || height == 0 {
            return Ok(());
        }
        // Straight alpha. Fully transparent texels become transparent white rather than
        // transparent black, so linear filtering at glyph edges (the font atlas is white)
        // does not darken them.
        let pixels: Vec<u8> = image
            .pixels
            .iter()
            .flat_map(|c| match c.to_srgba_unmultiplied() {
                [_, _, _, 0] => [255, 255, 255, 0],
                rgba => rgba,
            })
            .collect();
        let pitch = w * 4;
        match delta.pos {
            None => {
                let mut texture = self
                    .creator
                    .create_texture_static(PixelFormatEnum::RGBA32, width, height)
                    .map_err(|e| MediaError::Sdl(format!("create home texture: {e}")))?;
                texture.set_blend_mode(BlendMode::BLEND);
                texture.set_scale_mode(match delta.options.magnification {
                    egui::TextureFilter::Nearest => ScaleMode::Nearest,
                    egui::TextureFilter::Linear => ScaleMode::Linear,
                });
                texture
                    .update(None, &pixels, pitch)
                    .map_err(|e| MediaError::Sdl(format!("fill home texture: {e}")))?;
                self.textures.insert(id, texture);
            }
            Some([x, y]) => {
                let Some(texture) = self.textures.get_mut(&id) else {
                    return Err(MediaError::Sdl(format!("update of unknown texture {id:?}")));
                };
                let (Ok(x), Ok(y)) = (i32::try_from(x), i32::try_from(y)) else {
                    return Err(MediaError::Sdl("texture update out of range".to_owned()));
                };
                texture
                    .update(Rect::new(x, y, width, height), &pixels, pitch)
                    .map_err(|e| MediaError::Sdl(format!("update home texture: {e}")))?;
            }
        }
        Ok(())
    }

    fn paint<R: RenderTarget>(
        &mut self,
        canvas: &mut Canvas<R>,
        primitives: &[ClippedPrimitive],
        ppp: f32,
        (out_w, out_h): (u32, u32),
    ) -> Result<(), MediaError> {
        for ClippedPrimitive {
            clip_rect,
            primitive,
        } in primitives
        {
            let Primitive::Mesh(mesh) = primitive else {
                continue;
            };
            let Some(clip) = clip_pixels(*clip_rect, ppp, out_w, out_h) else {
                continue;
            };
            let Some(texture) = self.textures.get(&mesh.texture_id) else {
                continue;
            };
            self.vertices.clear();
            self.vertices.extend(mesh.vertices.iter().map(|v| {
                let [r, g, b, a] = v.color.to_srgba_unmultiplied();
                Vertex {
                    position: FPoint::new(v.pos.x * ppp, v.pos.y * ppp),
                    color: Color::RGBA(r, g, b, a),
                    tex_coord: FPoint::new(v.uv.x, v.uv.y),
                }
            }));
            borrow_edge_colors(&mut self.vertices, &mesh.indices);
            canvas.set_clip_rect(clip);
            let drawn =
                canvas.render_geometry(&self.vertices, Some(texture), mesh.indices.as_slice());
            if let Err(err) = drawn {
                canvas.set_clip_rect(None);
                return Err(MediaError::Sdl(format!("draw home screen: {err}")));
            }
        }
        canvas.set_clip_rect(None);
        Ok(())
    }
}

/// egui's anti-aliasing fades shape edges to fully transparent vertices whose premultiplied
/// colour is black. Interpolated as straight alpha, that would fade the colour towards black
/// too (a dark fringe, visible on light backgrounds), so each such vertex takes the colour of
/// a visible vertex of one of its triangles, keeping alpha 0.
fn borrow_edge_colors(vertices: &mut [Vertex], indices: &[u32]) {
    for triangle in indices.as_chunks::<3>().0 {
        let corners = triangle.map(|i| i as usize);
        if corners.iter().any(|&i| i >= vertices.len()) {
            continue;
        }
        let Some(&source) = corners.iter().find(|&&i| vertices[i].color.a > 0) else {
            continue;
        };
        let Color { r, g, b, .. } = vertices[source].color;
        for &i in &corners {
            if vertices[i].color.a == 0 {
                vertices[i].color = Color::RGBA(r, g, b, 0);
            }
        }
    }
}

/// An egui clip rectangle (points) in output pixels, or `None` if nothing is visible.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn clip_pixels(clip: egui::Rect, ppp: f32, out_w: u32, out_h: u32) -> Option<Rect> {
    let x0 = (clip.min.x * ppp).round().clamp(0.0, out_w as f32) as i32;
    let y0 = (clip.min.y * ppp).round().clamp(0.0, out_h as f32) as i32;
    let x1 = (clip.max.x * ppp).round().clamp(0.0, out_w as f32) as i32;
    let y1 = (clip.max.y * ppp).round().clamp(0.0, out_h as f32) as i32;
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
}

fn pointer_button(button: MouseButton) -> Option<egui::PointerButton> {
    Some(match button {
        MouseButton::Left => egui::PointerButton::Primary,
        MouseButton::Right => egui::PointerButton::Secondary,
        MouseButton::Middle => egui::PointerButton::Middle,
        _ => return None,
    })
}

fn modifiers(keymod: Mod) -> Modifiers {
    let ctrl = keymod.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD);
    Modifiers {
        alt: keymod.intersects(Mod::LALTMOD | Mod::RALTMOD),
        ctrl,
        shift: keymod.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD),
        mac_cmd: false,
        command: ctrl,
    }
}

/// The egui key for an SDL key: navigation, editing, letters and digits. Remote controls
/// and car knobs usually send arrows plus Return/Select and Back.
fn egui_key(keycode: Keycode) -> Option<EguiKey> {
    let key = match keycode {
        Keycode::UP => EguiKey::ArrowUp,
        Keycode::DOWN => EguiKey::ArrowDown,
        Keycode::LEFT => EguiKey::ArrowLeft,
        Keycode::RIGHT => EguiKey::ArrowRight,
        Keycode::RETURN | Keycode::RETURN2 | Keycode::KP_ENTER | Keycode::SELECT => EguiKey::Enter,
        Keycode::ESCAPE | Keycode::AC_BACK => EguiKey::Escape,
        Keycode::TAB => EguiKey::Tab,
        Keycode::BACKSPACE => EguiKey::Backspace,
        Keycode::DELETE => EguiKey::Delete,
        Keycode::HOME => EguiKey::Home,
        Keycode::END => EguiKey::End,
        Keycode::PAGEUP => EguiKey::PageUp,
        Keycode::PAGEDOWN => EguiKey::PageDown,
        Keycode::SPACE => EguiKey::Space,
        Keycode::INSERT => EguiKey::Insert,
        Keycode::MINUS => EguiKey::Minus,
        Keycode::PERIOD => EguiKey::Period,
        Keycode::COMMA => EguiKey::Comma,
        other => {
            // Letters and digits: SDL key names are the characters ("A", "7").
            let name = other.name();
            let mut chars = name.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                return None;
            };
            return EguiKey::from_name(&c.to_ascii_uppercase().to_string())
                .filter(|_| c.is_ascii_alphanumeric());
        }
    };
    Some(key)
}

/// Renders the home screen for `model` into an RGBA image `width` x `height` pixels, on a
/// hidden window with SDL's software renderer. For screenshots and tests; set
/// `SDL_VIDEODRIVER=dummy` (or `offscreen`) to run without a display.
///
/// `setup` can open a page first. A few frames run before the capture, as on screen.
/// Call it on the main thread, with no [`run_ui`](crate::run_ui) running.
pub fn render_home(
    width: u32,
    height: u32,
    model: &HomeModel,
    setup: impl FnOnce(&mut HomeUi),
) -> Result<Vec<u8>, MediaError> {
    let sdl = super::ffi::sdl::exclusive(sdl2::init).map_err(MediaError::Sdl)?;
    // Everything that touches SDL subsystems runs under the gate; no audio runs meanwhile.
    let result = super::ffi::sdl::exclusive(|| {
        let video = sdl.video().map_err(MediaError::Sdl)?;
        let window = video
            .window("carplay home", width, height)
            .hidden()
            .build()
            .map_err(|e| MediaError::Sdl(format!("create window: {e}")))?;
        let mut canvas = window
            .into_canvas()
            .software()
            .build()
            .map_err(|e| MediaError::Sdl(format!("create renderer: {e}")))?;
        let creator = canvas.texture_creator();
        let mut home = Home::new(&creator, canvas.info().max_texture_width);
        home.set_model(model.clone());
        setup(home.ui_mut());
        // The first frame installs the fonts; later ones lay out with them.
        for _ in 0..4 {
            home.draw(&mut canvas)?;
        }
        canvas
            .read_pixels(None, PixelFormatEnum::RGBA32)
            .map_err(MediaError::Sdl)
    });
    super::ffi::sdl::shutdown(move || drop(sdl));
    result
}

#[cfg(test)]
mod tests {
    use carplay_ui::Connection;
    use sdl2::keyboard::Scancode;
    use sdl2::render::WindowCanvas;
    use sdl2::video::WindowContext;

    use super::*;
    use crate::linux::ffi;

    /// Runs `test` with a home screen on a hidden offscreen window (software renderer).
    fn with_home(test: impl FnOnce(&mut Home<'_, WindowContext>, &mut WindowCanvas)) {
        sdl2::hint::set("SDL_VIDEODRIVER", "offscreen");
        let sdl = ffi::sdl::exclusive(sdl2::init).unwrap();
        ffi::sdl::exclusive(|| {
            let video = sdl.video().unwrap();
            let window = video.window("home test", 800, 480).hidden().build();
            let mut canvas = window.unwrap().into_canvas().software().build().unwrap();
            let creator = canvas.texture_creator();
            let mut home = Home::new(&creator, canvas.info().max_texture_width);
            test(&mut home, &mut canvas);
        });
        ffi::sdl::shutdown(move || drop(sdl));
    }

    fn key(down: bool, keycode: Keycode) -> Event {
        let (timestamp, window_id, keymod, repeat) = (0, 0, Mod::NOMOD, false);
        let (keycode, scancode) = (Some(keycode), Scancode::from_keycode(keycode));
        if down {
            Event::KeyDown {
                timestamp,
                window_id,
                keycode,
                scancode,
                keymod,
                repeat,
            }
        } else {
            Event::KeyUp {
                timestamp,
                window_id,
                keycode,
                scancode,
                keymod,
                repeat,
            }
        }
    }

    /// A press that reaches the home screen just as CarPlay takes the window, before the
    /// home screen has drawn it, is not acted on when the home screen comes back.
    #[test]
    fn a_press_not_drawn_before_carplay_takes_the_window_is_dropped() {
        with_home(|home, canvas| {
            home.set_model(HomeModel {
                connection: Connection::Idle,
                ..HomeModel::default()
            });
            let geometry = Geometry {
                window: (800, 480),
                output: (800, 480),
            };
            // The first frame installs the fonts.
            for _ in 0..2 {
                home.draw(canvas).unwrap();
            }
            // Down focuses "Pair a new iPhone".
            home.handle_event(&key(true, Keycode::DOWN), geometry);
            home.handle_event(&key(false, Keycode::DOWN), geometry);
            assert_eq!(home.draw(canvas).unwrap(), []);
            home.handle_event(&key(true, Keycode::RETURN), geometry);
            home.hidden();
            home.key_up_hidden(Keycode::RETURN);
            assert_eq!(home.draw(canvas).unwrap(), []);
            // A press made now is acted on.
            home.handle_event(&key(true, Keycode::RETURN), geometry);
            home.handle_event(&key(false, Keycode::RETURN), geometry);
            assert_eq!(home.draw(canvas).unwrap(), [HomeAction::OpenPairing]);
        });
    }
}

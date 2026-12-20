//! An STL model, interactive: drag to orbit, right- or shift-drag to pan, wheel to zoom. It draws
//! only when the view changed, since a still model on a still terminal is already on the glass.

use std::path::Path;

use super::math3d::{Camera, Orbit, Projected};
use super::raster::{Shade, Target};
use super::stl::{self, Mesh, StlError};
use crate::term::canvas::{Canvas, clip};
use crate::term::event::{Event, KeyCode, KeyEvent, MouseButton, MouseEvent, MouseKind};

const BACKGROUND: [u8; 3] = [14, 16, 22];
/// Radians per cell dragged: most of the way across a wide terminal turns the model half round.
const DRAG_SENSITIVITY: f32 = 0.012;
const KEY_TURN: f32 = 0.1;
const WHEEL_ZOOM: f32 = 1.12;
const MIN_DISTANCE: f32 = 1.35;
const MAX_DISTANCE: f32 = 12.0;
/// Radians a second.
const SPIN_RATE: f32 = 0.35;
const FOV: f32 = 0.9;

/// What the host does after an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Not this viewer's, or it changed nothing.
    Ignored,
    /// The view changed: render and present.
    Redraw,
    /// Consumed, nothing to draw (a press that starts a drag).
    Handled,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragMode {
    Orbit,
    Pan,
}

#[derive(Debug, Clone)]
pub struct StlViewer {
    mesh: Mesh,
    name: String,
    orbit: Orbit,
    distance: f32,
    /// In model radii, after rotation.
    pan: (f32, f32),
    spinning: bool,
    cull: bool,
    dirty: bool,
    drag: Option<(DragMode, u16, u16)>,
    target: Target,
    /// Pixels a cell measures and the camera's focal length at the last render: what a pan in
    /// cells is converted through, so the model follows the pointer.
    last_view: ((u32, u32), f32),
}

impl StlViewer {
    /// Rows under the picture the host draws [`StlViewer::status`] in.
    pub const STATUS_ROWS: u32 = 2;

    pub fn open(path: &Path) -> Result<StlViewer, StlError> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        StlViewer::new(name, stl::load(path)?)
    }

    pub fn from_bytes(name: impl Into<String>, bytes: &[u8]) -> Result<StlViewer, StlError> {
        StlViewer::new(name, stl::parse(bytes)?)
    }

    pub fn new(name: impl Into<String>, mesh: Mesh) -> Result<StlViewer, StlError> {
        if mesh.triangles.is_empty() {
            return Err(StlError::NotAnStl);
        }
        Ok(StlViewer {
            mesh,
            name: name.into(),
            orbit: Orbit::default(),
            distance: Camera::DEFAULT_DISTANCE,
            pan: (0.0, 0.0),
            spinning: false,
            cull: false,
            dirty: true,
            drag: None,
            target: Target::default(),
            last_view: ((10, 20), 1.0),
        })
    }

    pub fn mesh(&self) -> &Mesh {
        &self.mesh
    }

    pub fn orbit(&self) -> Orbit {
        self.orbit
    }

    pub fn set_orbit(&mut self, orbit: Orbit) {
        self.orbit = orbit;
        self.dirty = true;
    }

    pub fn distance(&self) -> f32 {
        self.distance
    }

    pub fn pan(&self) -> (f32, f32) {
        self.pan
    }

    pub fn spinning(&self) -> bool {
        self.spinning
    }

    pub fn set_spinning(&mut self, on: bool) {
        self.spinning = on;
        self.dirty = true;
    }

    /// Whether the next [`StlViewer::render`] draws anything.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The canvas was resized or re-laid out: the picture is stale.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// How long the host may sleep before [`StlViewer::step`] has work: a frame time while
    /// spinning, forever otherwise.
    pub fn wake_in(&self) -> Option<std::time::Duration> {
        self.spinning
            .then_some(std::time::Duration::from_millis(16))
    }

    /// Advance the spin by `dt` seconds.
    pub fn step(&mut self, dt: f32) {
        if self.spinning {
            self.orbit.yaw += SPIN_RATE * dt.min(0.1);
            self.dirty = true;
        }
    }

    pub fn handle(&mut self, ev: &Event) -> Action {
        match ev {
            Event::Key(k) => self.key(*k),
            Event::Mouse(m) => self.mouse(*m),
            _ => Action::Ignored,
        }
    }

    fn key(&mut self, k: KeyEvent) -> Action {
        let pan_step = 0.05 * self.distance;
        match k.code {
            KeyCode::Esc => return Action::Close,
            KeyCode::Char('q' | 'Q') => return Action::Close,
            KeyCode::Char('c') if k.mods.ctrl() => return Action::Close,
            KeyCode::Char(' ') => self.spinning = !self.spinning,
            KeyCode::Home | KeyCode::Char('r' | 'R') => self.reset(),
            KeyCode::Char('c' | 'C') => self.cull = !self.cull,
            KeyCode::Char('+' | '=') => return self.zoom(-1),
            KeyCode::Char('-' | '_') => return self.zoom(1),
            KeyCode::Left if k.mods.shift() => self.pan.0 -= pan_step,
            KeyCode::Right if k.mods.shift() => self.pan.0 += pan_step,
            KeyCode::Up if k.mods.shift() => self.pan.1 += pan_step,
            KeyCode::Down if k.mods.shift() => self.pan.1 -= pan_step,
            KeyCode::Left => self.orbit.yaw -= KEY_TURN,
            KeyCode::Right => self.orbit.yaw += KEY_TURN,
            KeyCode::Up => self.orbit.pitch = Orbit::clamp_pitch(self.orbit.pitch + KEY_TURN),
            KeyCode::Down => self.orbit.pitch = Orbit::clamp_pitch(self.orbit.pitch - KEY_TURN),
            _ => return Action::Ignored,
        }
        self.dirty = true;
        Action::Redraw
    }

    /// `x` and `y` are cells, in any origin: only differences are used.
    fn mouse(&mut self, m: MouseEvent) -> Action {
        match m.kind {
            MouseKind::WheelUp if m.mods.shift() => self.turn(-KEY_TURN),
            MouseKind::WheelDown if m.mods.shift() => self.turn(KEY_TURN),
            MouseKind::WheelUp => self.zoom(-1),
            MouseKind::WheelDown => self.zoom(1),
            // A trackpad's sideways swipe.
            MouseKind::WheelLeft => self.turn(-KEY_TURN),
            MouseKind::WheelRight => self.turn(KEY_TURN),
            MouseKind::Press(b) => {
                let mode = match b {
                    MouseButton::Left if m.mods.shift() => DragMode::Pan,
                    MouseButton::Left => DragMode::Orbit,
                    MouseButton::Middle | MouseButton::Right => DragMode::Pan,
                };
                self.drag = Some((mode, m.x, m.y));
                if mode == DragMode::Orbit && self.spinning {
                    self.spinning = false;
                    self.dirty = true;
                    return Action::Redraw;
                }
                Action::Handled
            }
            MouseKind::Release(_) => {
                if self.drag.take().is_some() {
                    Action::Handled
                } else {
                    Action::Ignored
                }
            }
            MouseKind::Drag(_) => {
                let Some((mode, lx, ly)) = self.drag else {
                    return Action::Ignored;
                };
                let dx = m.x as f32 - lx as f32;
                let dy = m.y as f32 - ly as f32;
                self.drag = Some((mode, m.x, m.y));
                if dx == 0.0 && dy == 0.0 {
                    return Action::Handled;
                }
                match mode {
                    DragMode::Orbit => {
                        self.orbit.yaw += dx * DRAG_SENSITIVITY;
                        // Dragging down tips the model's top toward the viewer.
                        self.orbit.pitch =
                            Orbit::clamp_pitch(self.orbit.pitch - dy * DRAG_SENSITIVITY);
                    }
                    DragMode::Pan => {
                        let ((cw, ch), focal) = self.last_view;
                        let per_px = self.distance / focal.max(1e-3);
                        self.pan.0 += dx * cw as f32 * per_px;
                        self.pan.1 -= dy * ch as f32 * per_px;
                    }
                }
                self.dirty = true;
                Action::Redraw
            }
            MouseKind::Move => Action::Ignored,
        }
    }

    fn turn(&mut self, by: f32) -> Action {
        self.orbit.yaw += by;
        self.dirty = true;
        Action::Redraw
    }

    fn zoom(&mut self, direction: i32) -> Action {
        let factor = if direction < 0 {
            1.0 / WHEEL_ZOOM
        } else {
            WHEEL_ZOOM
        };
        let next = (self.distance * factor).clamp(MIN_DISTANCE, MAX_DISTANCE);
        if next == self.distance {
            return Action::Handled;
        }
        self.distance = next;
        self.dirty = true;
        Action::Redraw
    }

    /// The fitted view: centred, unrotated, the whole model in frame.
    pub fn reset(&mut self) {
        self.orbit = Orbit::default();
        self.distance = Camera::DEFAULT_DISTANCE;
        self.pan = (0.0, 0.0);
        self.spinning = false;
        self.dirty = true;
    }

    /// Draw into `canvas` if the view changed; returns whether it drew, the cue to present.
    pub fn render(&mut self, canvas: &mut Canvas) -> bool {
        if !self.dirty {
            return false;
        }
        self.dirty = false;
        let (w, h) = (canvas.width(), canvas.height());
        self.target.aim(w, h);
        let mut cam = Camera::for_viewport(w, h, FOV);
        cam.distance = self.distance;
        cam.pan = self.pan;
        self.last_view = (canvas.cell(), cam.focal);
        let pixels = canvas.pixels_mut();
        self.target.clear(pixels, BACKGROUND);
        let rotation = self.orbit.matrix();
        // Centred and scaled to unit radius, so any file frames the same way.
        let centre = self.mesh.centre();
        let scale = 1.0 / self.mesh.radius();
        let shade = Shade::default();
        for tri in &self.mesh.triangles {
            let p: [Projected; 3] = tri.v.map(|v| cam.project(&rotation, (v - centre) * scale));
            // The camera looks down +z, so a facet facing the viewer has a normal toward -z.
            let mut normal = rotation.mul_vec(tri.normal);
            if normal.z > 0.0 {
                // Facing away: culled, or flipped so the far side is shaded too. Culling is only
                // right when the winding is consistent, which is why it is off by default.
                if self.cull {
                    continue;
                }
                normal = -normal;
            }
            self.target.triangle(pixels, p, &shade, normal);
        }
        true
    }

    /// The two lines under the picture, cut to `cols`: what it is and how big, then the keys.
    pub fn status(&self, cols: usize) -> [String; 2] {
        let s = self.mesh.size();
        let head = format!(
            " {}   {} facets   {:.1} x {:.1} x {:.1} mm",
            self.name,
            self.mesh.triangles.len(),
            s.x,
            s.y,
            s.z
        );
        let on = |b: bool| if b { "on" } else { "off" };
        let keys = format!(
            " drag rotate   right/shift-drag pan   wheel zoom   [space] spin({})   [r] reset   [c] cull({})   [q] close",
            on(self.spinning),
            on(self.cull)
        );
        [clip(&head, cols), clip(&keys, cols)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::math3d::Vec3;
    use crate::media::stl::Triangle;
    use crate::term::canvas::{Anchor, Options};
    use crate::term::event::Mods;

    /// A unit cube centred on the origin, 12 facets, outward winding.
    fn cube() -> Mesh {
        let v = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);
        let quads = [
            [
                v(-1., -1., 1.),
                v(1., -1., 1.),
                v(1., 1., 1.),
                v(-1., 1., 1.),
            ],
            [
                v(1., -1., -1.),
                v(-1., -1., -1.),
                v(-1., 1., -1.),
                v(1., 1., -1.),
            ],
            [
                v(1., -1., 1.),
                v(1., -1., -1.),
                v(1., 1., -1.),
                v(1., 1., 1.),
            ],
            [
                v(-1., -1., -1.),
                v(-1., -1., 1.),
                v(-1., 1., 1.),
                v(-1., 1., -1.),
            ],
            [
                v(-1., 1., 1.),
                v(1., 1., 1.),
                v(1., 1., -1.),
                v(-1., 1., -1.),
            ],
            [
                v(-1., -1., -1.),
                v(1., -1., -1.),
                v(1., -1., 1.),
                v(-1., -1., 1.),
            ],
        ];
        let tris: Vec<Triangle> = quads
            .iter()
            .flat_map(|q| {
                [[q[0], q[1], q[2]], [q[0], q[2], q[3]]].map(|t| Triangle {
                    normal: Vec3::default(),
                    v: t,
                })
            })
            .collect();
        stl::parse(&stl::to_binary(&tris)).unwrap()
    }

    fn canvas() -> Canvas {
        let mut c = Canvas::new(Options {
            anchor: Anchor::AtCursor,
            ..Options::default()
        });
        // 16 x 8 cells of 8 x 16 px: a 128 x 128 picture.
        c.layout(16, 8, Some((8, 16)));
        c
    }

    fn px(c: &Canvas, x: u32, y: u32) -> [u8; 3] {
        let o = ((y * c.width() + x) * 3) as usize;
        [c.pixels()[o], c.pixels()[o + 1], c.pixels()[o + 2]]
    }

    fn mouse(kind: MouseKind, x: u16, y: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            x,
            y,
            mods: Mods::NONE,
        })
    }

    #[test]
    fn the_cube_lands_where_its_vertices_project() {
        let mut v = StlViewer::new("cube.stl", cube()).unwrap();
        let mut c = canvas();
        assert_eq!((c.width(), c.height()), (128, 128));
        assert!(v.render(&mut c));
        // Face-on, the front face spans x,y in [-1,1] at z=-1 scaled by 1/sqrt(3): its corners
        // project to the centre +- focal * s / (distance - s).
        let cam = Camera::for_viewport(128, 128, FOV);
        let s = 1.0 / 3f32.sqrt();
        let half = cam.focal * s / (Camera::DEFAULT_DISTANCE - s);
        let (lo, hi) = ((64.0 - half).ceil() as u32, (64.0 + half).floor() as u32);
        assert_eq!(
            px(&c, 64, 64),
            Shade::default().colour(Vec3::new(0., 0., -1.))
        );
        assert_ne!(px(&c, lo + 1, lo + 1), BACKGROUND, "inside the front face");
        assert_ne!(px(&c, hi - 1, hi - 1), BACKGROUND);
        assert_eq!(px(&c, lo - 2, 64), BACKGROUND, "left of it");
        assert_eq!(px(&c, hi + 2, 64), BACKGROUND, "right of it");
        assert_eq!(px(&c, 0, 0), BACKGROUND);
        // Every lit pixel is the front face: the square's area, give or take its rim. A count
        // rather than a hash, so a libm a ULP apart on another OS does not fail it.
        let lit = c
            .pixels()
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|p| **p != BACKGROUND)
            .count() as f32;
        let side = 2.0 * half;
        assert!(
            (lit - side * side).abs() <= 4.0 * side,
            "{lit} vs {}",
            side * side
        );
        assert!(
            c.pixels()
                .as_chunks::<3>()
                .0
                .iter()
                .all(|p| *p == BACKGROUND || *p == Shade::default().colour(Vec3::new(0., 0., -1.)))
        );
    }

    #[test]
    fn it_redraws_only_when_something_changed() {
        let mut v = StlViewer::new("cube.stl", cube()).unwrap();
        let mut c = canvas();
        assert!(v.render(&mut c), "the first frame");
        assert!(!v.render(&mut c), "nothing moved");
        assert_eq!(v.handle(&Event::FocusGained), Action::Ignored);
        assert!(!v.render(&mut c));
        assert_eq!(v.wake_in(), None, "an idle viewer needs no ticks");
        let before = c.pixels().to_vec();
        assert_eq!(
            v.handle(&Event::Key(KeyEvent::plain(KeyCode::Right))),
            Action::Redraw
        );
        assert!(v.render(&mut c));
        assert_ne!(c.pixels(), &before[..], "turned");
        v.mark_dirty();
        assert!(v.render(&mut c), "a resize redraws");
        v.handle(&Event::Key(KeyEvent::char(' ')));
        assert!(v.spinning() && v.wake_in().is_some());
        v.render(&mut c);
        v.step(0.016);
        assert!(v.is_dirty(), "a spin is a change");
    }

    #[test]
    fn drag_orbits_right_drag_pans_and_the_wheel_zooms() {
        let mut v = StlViewer::new("cube.stl", cube()).unwrap();
        let mut c = canvas();
        v.render(&mut c);
        assert_eq!(
            v.handle(&mouse(MouseKind::Press(MouseButton::Left), 5, 5)),
            Action::Handled
        );
        assert_eq!(
            v.handle(&mouse(MouseKind::Drag(MouseButton::Left), 15, 3)),
            Action::Redraw
        );
        assert!((v.orbit().yaw - 10.0 * DRAG_SENSITIVITY).abs() < 1e-6);
        assert!((v.orbit().pitch - 2.0 * DRAG_SENSITIVITY).abs() < 1e-6);
        v.handle(&mouse(MouseKind::Release(MouseButton::Left), 15, 3));
        assert_eq!(
            v.handle(&mouse(MouseKind::Drag(MouseButton::Left), 20, 3)),
            Action::Ignored,
            "no drag after the release"
        );
        v.handle(&mouse(MouseKind::Press(MouseButton::Right), 5, 5));
        v.handle(&mouse(MouseKind::Drag(MouseButton::Right), 6, 4));
        let (px_, py_) = v.pan();
        assert!(px_ > 0.0 && py_ > 0.0, "right and up: {:?}", v.pan());
        // A pan of one cell moves the centre by about one cell's pixels.
        v.handle(&mouse(MouseKind::Release(MouseButton::Right), 6, 4));
        v.reset();
        v.handle(&mouse(MouseKind::Press(MouseButton::Middle), 0, 0));
        v.handle(&mouse(MouseKind::Drag(MouseButton::Middle), 1, 0));
        v.render(&mut c);
        let cam = Camera {
            distance: v.distance(),
            pan: v.pan(),
            ..Camera::for_viewport(128, 128, FOV)
        };
        let centre = cam.project(&v.orbit().matrix(), Vec3::default());
        assert!((centre.x - 64.0 - 8.0).abs() < 0.5, "{centre:?}");
        let d = v.distance();
        assert_eq!(v.handle(&mouse(MouseKind::WheelUp, 0, 0)), Action::Redraw);
        assert!(v.distance() < d);
        for _ in 0..100 {
            v.handle(&mouse(MouseKind::WheelUp, 0, 0));
        }
        assert_eq!(v.distance(), MIN_DISTANCE, "clamped");
        assert_eq!(v.handle(&mouse(MouseKind::WheelUp, 0, 0)), Action::Handled);
        let yaw = v.orbit().yaw;
        v.handle(&mouse(MouseKind::WheelRight, 0, 0));
        assert!(v.orbit().yaw > yaw, "a sideways swipe turns");
        assert_eq!(v.handle(&Event::Key(KeyEvent::char('q'))), Action::Close);
    }

    #[test]
    fn culling_drops_the_far_side_and_the_status_names_the_box() {
        let mut v = StlViewer::new("cube.stl", cube()).unwrap();
        let mut c = canvas();
        v.render(&mut c);
        let shown = c.pixels().to_vec();
        v.handle(&Event::Key(KeyEvent::char('c')));
        v.render(&mut c);
        // Face-on, a closed cube's back faces are hidden either way: the picture is the same.
        assert_eq!(c.pixels(), &shown[..]);
        let [head, keys] = v.status(200);
        assert!(
            head.contains("12 facets") && head.contains("2.0 x 2.0 x 2.0 mm"),
            "{head}"
        );
        assert!(keys.contains("cull(on)"), "{keys}");
        assert!(v.status(10)[0].chars().count() <= 10);
        assert!(StlViewer::from_bytes("x", b"nope").is_err());
    }
}

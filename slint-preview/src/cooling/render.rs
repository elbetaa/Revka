//! Draws the case on the CPU (tiny-skia): a see-through 3D view, turned by dragging.
//!
//! The scene is drawn once whenever something changes (turning, choosing, a fan starting or
//! stopping). Fan blades are the only moving part: each frame copies that picture and draws just
//! the blades on top, each in its own small square and masked by whatever stands in front of it,
//! so spinning costs very little.

use super::model::{Axis, CaseModel, CoolerKind, CoolingSetup, FanStyle, Form, Radiator, Slot, PUMP};
use tiny_skia::{FillRule, LineCap, Mask, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Stroke, StrokeDash, Transform};

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub accent: [u8; 3],
}

/// What each slot looks like right now.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum FanLook {
    Empty,
    /// Placed, but not linked to a header yet (shown turning slowly).
    Unlinked,
    /// Turning at this speed (RPM).
    Spinning(f32),
    Stopped,
}

impl FanLook {
    /// Turns per second on screen: faster fans turn faster, kept slow enough to read.
    fn turns(self) -> f32 {
        match self {
            FanLook::Spinning(rpm) => (rpm / 1100.0).clamp(0.3, 1.4),
            FanLook::Unlinked => 0.25,
            _ => 0.0,
        }
    }
}

/// Where the temperature balloons point, in pixels.
#[derive(Clone, Copy, Default, Debug)]
pub struct Anchors {
    pub cpu: Option<[f32; 2]>,
    pub gpu: Option<[f32; 2]>,
    pub board: Option<[f32; 2]>,
    pub ram: Option<[f32; 2]>,
}

#[derive(Clone, Copy)]
enum SpinKind {
    Blades,
    Blower,
    Ring,
}

/// A part that turns: drawn every frame into its own small square.
pub struct Spinner {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    /// From the fan's own flat circle (radius 1) to the small square's pixels.
    to_px: Transform,
    mask: Option<Mask>,
    kind: SpinKind,
    color: [u8; 4],
    hub: [u8; 4],
    turns: f32,
    angle: f32,
}

pub struct Drawn {
    pub pixmap: Pixmap,
    /// Clickable outlines in pixels, nearest first: (slot id, outline).
    pub hits: Vec<(String, Vec<[f32; 2]>)>,
    pub spinners: Vec<Spinner>,
    pub anchors: Anchors,
}

impl Drawn {
    /// Whether anything turns (so frames are worth drawing).
    pub fn moving(&self) -> bool {
        self.spinners.iter().any(|s| s.turns > 0.0)
    }

    /// Moves the blades on by `dt` seconds and draws a frame into `out`, which holds the scene
    /// (or an earlier frame of it): only the fans' squares are put back and drawn again.
    pub fn frame(&mut self, dt: f32, out: &mut Pixmap) {
        let stride = self.pixmap.width() as usize * 4;
        for s in &self.spinners {
            for row in s.y as usize..(s.y as usize + s.h as usize).min(self.pixmap.height() as usize) {
                let a = row * stride + s.x as usize * 4;
                let b = (a + s.w as usize * 4).min((row + 1) * stride);
                out.data_mut()[a..b].copy_from_slice(&self.pixmap.data()[a..b]);
            }
        }
        let (blades, blower, ring) = (blade_path(), blower_path(), ring_path());
        for s in &mut self.spinners {
            s.angle = (s.angle + dt * s.turns * 360.0) % 360.0;
            let Some(mut tmp) = Pixmap::new(s.w, s.h) else { continue };
            let spin = Transform::from_rotate(s.angle).post_concat(s.to_px);
            match s.kind {
                SpinKind::Blades | SpinKind::Blower => {
                    let path = if matches!(s.kind, SpinKind::Blades) { &blades } else { &blower };
                    if let Some(p) = path {
                        tmp.fill_path(p, &paint(s.color), FillRule::Winding, spin, s.mask.as_ref());
                    }
                    let r = if matches!(s.kind, SpinKind::Blades) { 0.25 } else { 0.42 };
                    if let Some(hub) = circle(0.0, 0.0, r) {
                        tmp.fill_path(&hub, &paint(s.hub), FillRule::Winding, s.to_px, s.mask.as_ref());
                    }
                }
                SpinKind::Ring => {
                    if let Some(p) = &ring {
                        let st = Stroke { width: 0.09, line_cap: LineCap::Round, ..Default::default() };
                        tmp.stroke_path(p, &paint(s.color), &st, spin, s.mask.as_ref());
                    }
                }
            }
            out.draw_pixmap(s.x, s.y, tmp.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        }
    }
}

// ---------------------------------------------------------------- Camera

struct Camera {
    yaw: (f32, f32),
    pitch: (f32, f32),
    center: [f32; 3],
    distance: f32,
    scale: f32,
    origin: [f32; 2],
}

impl Camera {
    fn rotate(&self, v: [f32; 3]) -> [f32; 3] {
        let (sy, cy) = self.yaw;
        let (sp, cp) = self.pitch;
        let x1 = v[0] * cy - v[2] * sy;
        let z1 = v[0] * sy + v[2] * cy;
        [x1, v[1] * cp + z1 * sp, -v[1] * sp + z1 * cp]
    }
    fn cam(&self, p: [f32; 3]) -> [f32; 3] {
        self.rotate([p[0] - self.center[0], p[1] - self.center[1], p[2] - self.center[2]])
    }
    /// Screen position and depth (bigger is further away).
    fn project(&self, p: [f32; 3]) -> ([f32; 2], f32) {
        let c = self.cam(p);
        let f = self.distance / (self.distance + c[2]);
        ([self.origin[0] + c[0] * f * self.scale, self.origin[1] - c[1] * f * self.scale], c[2])
    }
    fn px(&self, p: [f32; 3]) -> [f32; 2] {
        self.project(p).0
    }
    /// Whether a face with this outward normal, through this point, faces the camera.
    fn facing(&self, p: [f32; 3], n: [f32; 3]) -> bool {
        let c = self.cam(p);
        let n = self.rotate(n);
        n[0] * c[0] + n[1] * c[1] + n[2] * (c[2] + self.distance) < 0.0
    }
    /// Light on a face (0.45 dark side … 1.0 facing the light), from above, left and in front.
    fn light(&self, n: [f32; 3]) -> f32 {
        let n = self.rotate(n);
        let l = [-0.35, 0.78, -0.52];
        let d = (n[0] * l[0] + n[1] * l[1] + n[2] * l[2]) / (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-6);
        0.58 + 0.42 * d.max(0.0)
    }
}

// ---------------------------------------------------------------- Scene

#[derive(Clone)]
struct Face {
    pts: Vec<[f32; 3]>,
    color: [u8; 4],
    /// Outward normal: hidden when facing away (closed shapes). None: always drawn (flat parts).
    normal: Option<[f32; 3]>,
    /// Lines drawn on the face (fins), each from a to b.
    lines: Vec<([f32; 3], [f32; 3])>,
    line_color: [u8; 4],
}

struct Fan {
    slot: Slot,
    look: FanLook,
    selected: bool,
    /// Only seen from this side (fans under a graphics card).
    normal: Option<[f32; 3]>,
    /// A pump's cap: drawn as a turning ring.
    pump: bool,
}

struct Tube {
    pts: Vec<[f32; 3]>,
    width: f32,
    color: [u8; 3],
}

#[derive(Default)]
struct Obj {
    layer: u8,
    depth: f32,
    faces: Vec<Face>,
    fan: Option<Fan>,
    tube: Option<Tube>,
    /// Hidden behind it: anything drawn later counts as in front for the blades.
    opaque: bool,
    hit: Option<String>,
}

fn rgb(c: u32) -> [u8; 3] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

fn rgba3(c: [u8; 3], a: u8) -> [u8; 4] {
    [c[0], c[1], c[2], a]
}

fn shade(c: [u8; 4], k: f32) -> [u8; 4] {
    [(c[0] as f32 * k).min(255.0) as u8, (c[1] as f32 * k).min(255.0) as u8, (c[2] as f32 * k).min(255.0) as u8, c[3]]
}

fn mix(a: [u8; 4], b: [u8; 3], t: f32) -> [u8; 4] {
    let m = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t) as u8;
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2]), a[3]]
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn mul(a: [f32; 3], k: f32) -> [f32; 3] {
    [a[0] * k, a[1] * k, a[2] * k]
}

/// A box's six faces, each with its outward normal.
fn cuboid(min: [f32; 3], max: [f32; 3], color: [u8; 3]) -> Vec<Face> {
    let [x0, y0, z0] = min;
    let [x1, y1, z1] = max;
    let f = |pts: [[f32; 3]; 4], n: [f32; 3]| Face { pts: pts.to_vec(), color: rgba3(color, 255), normal: Some(n), lines: Vec::new(), line_color: [0; 4] };
    vec![
        f([[x0, y0, z0], [x1, y0, z0], [x1, y1, z0], [x0, y1, z0]], [0.0, 0.0, -1.0]),
        f([[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]], [0.0, 0.0, 1.0]),
        f([[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]], [-1.0, 0.0, 0.0]),
        f([[x1, y0, z0], [x1, y0, z1], [x1, y1, z1], [x1, y1, z0]], [1.0, 0.0, 0.0]),
        f([[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]], [0.0, -1.0, 0.0]),
        f([[x0, y1, z0], [x1, y1, z0], [x1, y1, z1], [x0, y1, z1]], [0.0, 1.0, 0.0]),
    ]
}

/// A cylinder along x (a pump), from x0 to x1 (the cap).
fn cylinder_x(x0: f32, x1: f32, c: [f32; 2], r: f32, side: [u8; 3], cap: [u8; 3]) -> Vec<Face> {
    let n = 20;
    let at = |i: usize| {
        let a = i as f32 * std::f32::consts::TAU / n as f32;
        (c[0] + r * a.cos(), c[1] + r * a.sin(), a)
    };
    let mut faces = Vec::new();
    for i in 0..n {
        let (y0, z0, a0) = at(i);
        let (y1, z1, a1) = at(i + 1);
        let a = (a0 + a1) / 2.0;
        faces.push(Face { pts: vec![[x0, y0, z0], [x0, y1, z1], [x1, y1, z1], [x1, y0, z0]], color: rgba3(side, 255), normal: Some([0.0, a.cos(), a.sin()]), lines: Vec::new(), line_color: [0; 4] });
    }
    let ring = |x: f32| (0..n).map(|i| at(i)).map(|(y, z, _)| [x, y, z]).collect::<Vec<_>>();
    let dir = if x1 < x0 { -1.0 } else { 1.0 };
    faces.push(Face { pts: ring(x1), color: rgba3(cap, 255), normal: Some([dir, 0.0, 0.0]), lines: Vec::new(), line_color: [0; 4] });
    faces
}

/// Fin lines across a face, every `step` mm along `along`.
fn fins(face: &mut Face, from: [f32; 3], to: [f32; 3], along: [f32; 3], length: f32, step: f32, color: [u8; 4]) {
    let n = (length / step) as i32;
    for i in 1..n {
        let o = mul(along, i as f32 * step);
        face.lines.push((add(from, o), add(to, o)));
    }
    face.line_color = color;
}

fn obj(layer: u8, faces: Vec<Face>) -> Obj {
    Obj { layer, faces, opaque: true, ..Default::default() }
}

/// Everything in the case, as objects to draw.
struct Build<'a> {
    case: &'a CaseModel,
    setup: &'a CoolingSetup,
    objs: Vec<Obj>,
    anchors3: [Option<[f32; 3]>; 4],
    pal: Palette,
}

const BOARD: u32 = 0x15171A;
const HEATSINK: u32 = 0x2A2D32;
const CASE: u32 = 0x24272B;
const ALUMINIUM: u32 = 0x8C929A;
const COPPER: u32 = 0xB0703A;

impl Build<'_> {
    fn part(&mut self, min: [f32; 3], max: [f32; 3], color: u32) {
        self.objs.push(obj(2, cuboid(min, max, rgb(color))));
    }

    fn tower(&mut self, b: super::model::TowerBoard, shroud: Option<f32>) {
        let s = self.case.socket();
        let wall = b.wall_x;
        let (bb, bf) = (b.bottom, b.front);
        let top = bb + b.height;
        let back = bf + b.depth;
        // The board: black, with its heatsinks and covers.
        self.objs.push(obj(1, cuboid([wall - 2.0, bb, bf], [wall, top, back], rgb(BOARD))));
        self.part([wall - 3.0, s[1] - 28.0, s[2] - 28.0], [wall - 2.0, s[1] + 28.0, s[2] + 28.0], 0x3A3E44);
        self.part([wall - 30.0, s[1] + 48.0, s[2] - 45.0], [wall - 2.0, s[1] + 70.0, s[2] + 62.0], HEATSINK);
        self.part([wall - 30.0, s[1] - 45.0, s[2] + 52.0], [wall - 2.0, s[1] + 70.0, s[2] + 72.0], HEATSINK);
        self.part([wall - 36.0, top - 165.0, back - 28.0], [wall - 2.0, top - 6.0, back - 2.0], 0x202327);
        self.part([wall - 12.0, bb + 25.0, bf + 25.0], [wall - 2.0, bb + 72.0, bf + 95.0], HEATSINK);
        self.anchors3[2] = Some([wall - 12.0, bb + 72.0, bf + 60.0]);
        let m2 = bb + b.height * 0.42;
        self.part([wall - 8.0, m2, bf + 40.0], [wall - 2.0, m2 + 24.0, bf + 150.0], 0x2E3237);
        // Memory: up to four sticks in front of the CPU.
        let sticks = if b.depth < 200.0 { 2 } else { 4 };
        for i in 0..sticks {
            let z = s[2] - 62.0 - i as f32 * 9.5;
            let mut faces = cuboid([wall - 34.0, s[1] - 66.0, z - 3.0], [wall - 2.0, s[1] + 67.0, z + 3.0], rgb(0x1C1E22));
            // A light bar along the top edge.
            faces[2].lines.push(([wall - 31.0, s[1] - 60.0, z - 3.0], [wall - 31.0, s[1] + 61.0, z - 3.0]));
            faces[2].line_color = [120, 126, 134, 255];
            self.objs.push(obj(2, faces));
        }
        self.anchors3[3] = Some([wall - 34.0, s[1] + 67.0, s[2] - 62.0 - (sticks - 1) as f32 * 4.75]);
        // The graphics card under the CPU, reaching towards the front.
        let gy = s[1] - 132.0;
        let gz0 = (back - 300.0).max(45.0);
        let (gx0, gx1) = (wall - 140.0, wall - 6.0);
        let mut faces = cuboid([gx0, gy, gz0], [gx1, gy + 55.0, back - 6.0], rgb(0x2B2E33));
        faces[5].color = rgba3(rgb(0x3A3E44), 255); // backplate
        faces[2].color = rgba3(rgb(0x31353A), 255); // shroud, towards the glass
        faces[2].lines.push(([gx0, gy + 44.0, gz0 + 12.0], [gx0, gy + 44.0, gz0 + 120.0]));
        faces[2].lines.push(([gx0, gy + 18.0, back - 140.0], [gx0, gy + 40.0, back - 110.0]));
        faces[2].line_color = rgba3(self.pal.accent, 230);
        self.objs.push(obj(2, faces));
        self.part([gx0 + 10.0, gy - 6.0, self.case.size[2] - 16.0], [gx1, gy + 62.0, self.case.size[2] - 13.0], 0x9AA0A7);
        self.anchors3[1] = Some([gx0, gy + 55.0, (gz0 + back) / 2.0]);
        // Its fans face down: seen only from below.
        let len = back - 6.0 - gz0;
        for i in 0..3 {
            let z = gz0 + len * (i as f32 + 0.5) / 3.0;
            let slot = Slot { id: String::new(), name: String::new(), center: [(gx0 + gx1) / 2.0, gy - 0.5, z], axis: Axis::Y, size: (len / 3.0 - 6.0).min(gx1 - gx0 - 10.0), style: FanStyle::Axial };
            self.objs.push(Obj { layer: 2, fan: Some(Fan { slot, look: FanLook::Spinning(500.0), selected: false, normal: Some([0.0, -1.0, 0.0]), pump: false }), ..Default::default() });
        }
        // The power supply's cover along the floor.
        if let Some(h) = shroud {
            let [w, _, d] = self.case.size;
            let mut faces = cuboid([2.0, 0.0, 2.0], [w - 2.0, h, d - 2.0], rgb(0x1E2023));
            faces[5].color = rgba3(rgb(0x26292D), 255);
            faces[2].lines = (0..6).map(|i| ([2.0, 14.0 + i as f32 * 9.0, d - 120.0], [2.0, 14.0 + i as f32 * 9.0, d - 30.0])).collect();
            faces[2].line_color = [22, 24, 27, 255];
            self.objs.push(obj(2, faces));
        }
        // The CPU cooler.
        match self.setup.cooler.unwrap_or_default() {
            CoolerKind::Air => {
                let (x0, x1) = (s[0] - 158.0, s[0] - 40.0);
                let (y0, y1) = (s[1] - 62.0, s[1] + 62.0);
                let (z0, z1) = (s[2] - 27.0, s[2] + 27.0);
                let mut faces = cuboid([x0, y0, z0], [x1, y1, z1], rgb(ALUMINIUM));
                let line = [70, 75, 82, 255];
                for f in [0usize, 1, 2] {
                    let (a, b) = match f {
                        0 => ([x0, y0, z0], [x1, y0, z0]),
                        1 => ([x0, y0, z1], [x1, y0, z1]),
                        _ => ([x0, y0, z0], [x0, y0, z1]),
                    };
                    fins(&mut faces[f], a, b, [0.0, 1.0, 0.0], y1 - y0, 3.2, line);
                }
                faces[5].color = rgba3(rgb(0x202225), 255);
                self.objs.push(obj(2, faces));
                for i in 0..4 {
                    let z = s[2] - 18.0 + i as f32 * 12.0;
                    self.part([x0 + 8.0 + (i % 2) as f32 * 8.0, y1, z - 3.0], [x1 - 8.0, y1 + 5.0, z + 3.0], COPPER);
                    self.part([x1, s[1] - 20.0 + i as f32 * 12.0, z - 3.0], [s[0], s[1] - 14.0 + i as f32 * 12.0, z + 3.0], COPPER);
                }
                self.anchors3[0] = Some([(x0 + x1) / 2.0, y1 + 5.0, s[2]]);
            }
            CoolerKind::Aio => {
                let cap = s[0] - 48.0;
                self.objs.push(obj(2, cylinder_x(s[0], cap, [s[1], s[2]], 33.0, rgb(0x2B2E33), rgb(0x34383E))));
                let slot = Slot { id: PUMP.into(), name: String::new(), center: [cap - 0.6, s[1], s[2]], axis: Axis::X, size: 58.0, style: FanStyle::Axial };
                self.objs.push(Obj { layer: 2, fan: Some(Fan { slot, look: FanLook::Empty, selected: false, normal: Some([-1.0, 0.0, 0.0]), pump: true }), hit: Some(PUMP.into()), ..Default::default() });
                self.anchors3[0] = Some([cap, s[1] + 33.0, s[2]]);
            }
        }
    }

    fn radiator(&mut self, r: &Radiator) {
        let mut faces = cuboid(r.min, r.max, rgb(0x34383E));
        let size = [r.max[0] - r.min[0], r.max[1] - r.min[1], r.max[2] - r.min[2]];
        // The long side: fins across it.
        let long = if size[2] >= size[1] { 2 } else { 1 };
        let line = [26, 28, 31, 255];
        for f in 0..6 {
            let n = faces[f].normal.unwrap();
            if n[long] != 0.0 {
                continue; // the end tanks
            }
            let (from, to) = if long == 2 {
                let x = if n[0] > 0.0 { r.max[0] } else { r.min[0] };
                let y = if n[1] > 0.0 { r.max[1] } else { r.min[1] };
                if n[0] != 0.0 { ([x, r.min[1], r.min[2]], [x, r.max[1], r.min[2]]) } else { ([r.min[0], y, r.min[2]], [r.max[0], y, r.min[2]]) }
            } else {
                let x = if n[0] > 0.0 { r.max[0] } else { r.min[0] };
                let z = if n[2] > 0.0 { r.max[2] } else { r.min[2] };
                if n[0] != 0.0 { ([x, r.min[1], r.min[2]], [x, r.min[1], r.max[2]]) } else { ([r.min[0], r.min[1], z], [r.max[0], r.min[1], z]) }
            };
            let mut along = [0.0; 3];
            along[long] = 1.0;
            fins(&mut faces[f], add(from, mul(along, 12.0)), add(to, mul(along, 12.0)), along, size[long] - 24.0, 3.0, line);
        }
        self.objs.push(obj(2, faces));
        // Two tubes from the pump's side to the radiator's end.
        let s = self.case.socket();
        let cap = s[0] - 30.0;
        for k in [-1.0f32, 1.0] {
            let start = [cap, s[1] + 22.0, s[2] + k * 12.0];
            let end = add(r.inlet, mul(r.across, k * 18.0));
            let c1 = add(start, [-55.0, 30.0, 0.0]);
            let c2 = [end[0] - 50.0, (end[1] + start[1]) / 2.0, end[2]];
            let pts = (0..=18)
                .map(|i| {
                    let t = i as f32 / 18.0;
                    let u = 1.0 - t;
                    let b = |a: f32, b: f32, c: f32, d: f32| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
                    [b(start[0], c1[0], c2[0], end[0]), b(start[1], c1[1], c2[1], end[1]), b(start[2], c1[2], c2[2], end[2])]
                })
                .collect();
            self.objs.push(Obj { layer: 2, tube: Some(Tube { pts, width: 10.0, color: rgb(0x34383E) }), opaque: true, ..Default::default() });
        }
    }

    fn laptop(&mut self) {
        let [w, h, d] = self.case.size;
        // Battery in front, the board behind it.
        self.part([28.0, 1.5, 12.0], [w - 28.0, 9.0, 92.0], 0x222428);
        self.objs.push(obj(1, cuboid([16.0, 1.5, 96.0], [w - 16.0, 3.0, d - 10.0], rgb(BOARD))));
        let cpu = self.case.socket();
        let gpu = [w * 0.62, 3.0, d * 0.6];
        // Heat pipes from both chips to the two blowers' fin stacks.
        for (from, to, dz) in [(cpu, [62.0, 5.0, d - 30.0], -6.0), (cpu, [w - 62.0, 5.0, d - 30.0], 6.0), (gpu, [w - 62.0, 5.0, d - 30.0], -6.0), (gpu, [62.0, 5.0, d - 30.0], 6.0)] {
            let a = [from[0], 5.5, from[2] + dz];
            let b = [to[0], 5.5, to[2] + dz * 0.5];
            let mid = [(a[0] + b[0]) / 2.0, 5.5, a[2].max(b[2]) - 8.0];
            self.objs.push(Obj { layer: 2, tube: Some(Tube { pts: vec![a, mid, b], width: 7.0, color: rgb(COPPER) }), opaque: true, ..Default::default() });
        }
        self.part([cpu[0] - 9.0, 3.0, cpu[2] - 9.0], [cpu[0] + 9.0, 5.0, cpu[2] + 9.0], 0x6B7078);
        self.part([gpu[0] - 12.0, 3.0, gpu[2] - 12.0], [gpu[0] + 12.0, 5.0, gpu[2] + 12.0], 0x6B7078);
        self.part([cpu[0] - 16.0, 5.0, cpu[2] - 16.0], [gpu[0] + 18.0, 6.5, gpu[2] + 16.0], COPPER);
        self.anchors3[0] = Some([cpu[0], 6.5, cpu[2]]);
        self.anchors3[1] = Some([gpu[0], 6.5, gpu[2]]);
        for x in [22.0, w - 102.0] {
            let mut faces = cuboid([x, 3.0, d - 18.0], [x + 80.0, 18.0, d - 5.0], rgb(ALUMINIUM));
            fins(&mut faces[0], [x, 3.0, d - 18.0], [x, 18.0, d - 18.0], [1.0, 0.0, 0.0], 80.0, 2.2, [70, 75, 82, 255]);
            fins(&mut faces[5], [x, 18.0, d - 18.0], [x, 18.0, d - 5.0], [1.0, 0.0, 0.0], 80.0, 2.2, [70, 75, 82, 255]);
            self.objs.push(obj(2, faces));
        }
        // Two memory sticks and the SSD.
        for i in 0..2 {
            let z = 112.0 + i as f32 * 34.0;
            self.part([w * 0.44, 3.0 + i as f32 * 4.0, z], [w * 0.44 + 70.0, 6.0 + i as f32 * 4.0, z + 30.0], 0x1D2024);
        }
        self.anchors3[3] = Some([w * 0.44 + 35.0, 10.0, 146.0]);
        self.part([w * 0.68, 3.0, 104.0], [w * 0.68 + 80.0, 5.5, 126.0], 0x2A2D32);
        self.anchors3[2] = Some([w * 0.3, 3.0, 120.0]);
        // The lid, open behind.
        let t = 0.2f32;
        let (l, th) = (232.0, 6.0);
        let up = [0.0, t.cos(), t.sin()];
        let back = [0.0, -t.sin(), t.cos()];
        let p = |x: f32, a: f32, b: f32| add(add([x, h, d], mul(up, a)), mul(back, b));
        let lid = vec![
            Face { pts: vec![p(0.0, 0.0, 0.0), p(w, 0.0, 0.0), p(w, l, 0.0), p(0.0, l, 0.0)], color: rgba3(rgb(0x0F1114), 255), normal: Some(mul(back, -1.0)), lines: Vec::new(), line_color: [0; 4] },
            Face { pts: vec![p(0.0, 0.0, th), p(w, 0.0, th), p(w, l, th), p(0.0, l, th)], color: rgba3(rgb(CASE), 255), normal: Some(back), lines: Vec::new(), line_color: [0; 4] },
            Face { pts: vec![p(0.0, l, 0.0), p(w, l, 0.0), p(w, l, th), p(0.0, l, th)], color: rgba3(rgb(CASE), 255), normal: Some(up), lines: Vec::new(), line_color: [0; 4] },
            Face { pts: vec![p(0.0, 0.0, 0.0), p(0.0, l, 0.0), p(0.0, l, th), p(0.0, 0.0, th)], color: rgba3(rgb(CASE), 255), normal: Some([-1.0, 0.0, 0.0]), lines: Vec::new(), line_color: [0; 4] },
            Face { pts: vec![p(w, 0.0, 0.0), p(w, l, 0.0), p(w, l, th), p(w, 0.0, th)], color: rgba3(rgb(CASE), 255), normal: Some([1.0, 0.0, 0.0]), lines: Vec::new(), line_color: [0; 4] },
        ];
        // The screen inside its bezel.
        let mut screen = Face { pts: vec![p(10.0, 14.0, -0.3), p(w - 10.0, 14.0, -0.3), p(w - 10.0, l - 10.0, -0.3), p(10.0, l - 10.0, -0.3)], color: rgba3(rgb(0x161B22), 255), normal: Some(mul(back, -1.0)), lines: Vec::new(), line_color: [0; 4] };
        screen.lines.push((p(10.0, l - 10.0, -0.4), p(w * 0.5, 14.0, -0.4)));
        screen.line_color = [255, 255, 255, 6];
        let mut faces = lid;
        faces.push(screen);
        self.objs.push(obj(2, faces));
    }

    fn mini(&mut self) {
        let [w, _, d] = self.case.size;
        self.objs.push(obj(1, cuboid([5.0, 3.0, 5.0], [w - 5.0, 5.0, d - 5.0], rgb(BOARD))));
        let s = self.case.socket();
        // The CPU under a copper block, its fin stack at the back, the blower on top.
        self.part([s[0] - 18.0, 5.0, s[2] - 18.0], [s[0] + 18.0, 15.0, s[2] + 18.0], COPPER);
        let mut faces = cuboid([s[0] - 32.0, 6.0, d - 30.0], [s[0] + 32.0, 36.0, d - 8.0], rgb(ALUMINIUM));
        fins(&mut faces[0], [s[0] - 32.0, 6.0, d - 30.0], [s[0] - 32.0, 36.0, d - 30.0], [1.0, 0.0, 0.0], 64.0, 2.0, [70, 75, 82, 255]);
        fins(&mut faces[5], [s[0] - 32.0, 36.0, d - 30.0], [s[0] - 32.0, 36.0, d - 8.0], [1.0, 0.0, 0.0], 64.0, 2.0, [70, 75, 82, 255]);
        self.objs.push(obj(2, faces));
        for k in [-8.0, 8.0] {
            self.objs.push(Obj { layer: 2, tube: Some(Tube { pts: vec![[s[0] + k, 15.5, s[2]], [s[0] + k, 15.5, d - 30.0]], width: 6.0, color: rgb(COPPER) }), opaque: true, ..Default::default() });
        }
        self.part([s[0] - 36.0, 22.0, s[2] - 36.0], [s[0] + 36.0, 24.0, s[2] + 36.0], 0x1B1D20);
        self.anchors3[0] = Some([s[0] + 20.0, 15.0, s[2] - 18.0]);
        self.anchors3[1] = None;
        // Two memory sticks on one side, the SSD on the other.
        for i in 0..2 {
            self.part([8.0, 5.0 + i as f32 * 5.0, 14.0], [38.0, 8.0 + i as f32 * 5.0, 84.0], 0x1D2024);
        }
        self.anchors3[3] = Some([23.0, 13.0, 50.0]);
        self.part([w - 34.0, 5.0, 16.0], [w - 12.0, 7.5, 96.0], 0x2A2D32);
        self.anchors3[2] = Some([w - 23.0, 5.0, 104.0]);
    }

    /// The case's walls: the far ones solid (the inside), the near ones see-through.
    fn walls(&mut self, cam: &Camera) {
        let [w, h, d] = self.case.size;
        let boxes = cuboid([0.0, 0.0, 0.0], [w, h, d], rgb(CASE));
        for (i, mut f) in boxes.into_iter().enumerate() {
            let n = f.normal.unwrap();
            // Which sides are glass (or mesh): towers' left side and front; laptops' and mini
            // PCs' tops.
            let glass = match self.case.form {
                Form::Tower { .. } => i == 2,
                _ => i == 5,
            };
            let mesh = matches!(self.case.form, Form::Tower { .. }) && (i == 0 || i == 5);
            let centre = f.pts.iter().fold([0.0; 3], |a, p| add(a, mul(*p, 0.25)));
            let near = cam.facing(centre, n);
            if near {
                f.color = if glass {
                    [150, 185, 225, 16]
                } else if mesh {
                    [30, 32, 36, 120]
                } else {
                    [36, 39, 43, 175]
                };
                f.normal = None;
                if glass {
                    // A soft reflection across the glass.
                    let (a, b) = (f.pts[0], f.pts[2]);
                    f.lines.push((add(a, mul([b[0] - a[0], b[1] - a[1], b[2] - a[2]], 0.12)), add(a, mul([b[0] - a[0], b[1] - a[1], b[2] - a[2]], 0.42))));
                    f.line_color = [255, 255, 255, 7];
                }
                self.objs.push(Obj { layer: 3, faces: vec![f], ..Default::default() });
            } else {
                f.color = if glass { [26, 28, 32, 110] } else { rgba3(rgb(0x2A2D32), 255) };
                f.normal = Some(mul(n, -1.0));
                self.objs.push(Obj { layer: 0, faces: vec![f], ..Default::default() });
            }
        }
    }
}

// ---------------------------------------------------------------- Drawing

fn paint(c: [u8; 4]) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c[0], c[1], c[2], c[3]);
    p.anti_alias = true;
    p
}

fn polygon(points: &[[f32; 2]]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let (first, rest) = points.split_first()?;
    pb.move_to(first[0], first[1]);
    for p in rest {
        pb.line_to(p[0], p[1]);
    }
    pb.close();
    pb.finish()
}

fn circle(x: f32, y: f32, r: f32) -> Option<Path> {
    PathBuilder::from_circle(x, y, r)
}

fn rounded_square(r: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let (a, k) = (1.0, r);
    pb.move_to(-a + k, -a);
    pb.line_to(a - k, -a);
    pb.quad_to(a, -a, a, -a + k);
    pb.line_to(a, a - k);
    pb.quad_to(a, a, a - k, a);
    pb.line_to(-a + k, a);
    pb.quad_to(-a, a, -a, a - k);
    pb.line_to(-a, -a + k);
    pb.quad_to(-a, -a, -a + k, -a);
    pb.close();
    pb.finish()
}

/// Nine curved blades, radius 1.
fn blade_path() -> Option<Path> {
    let mut pb = PathBuilder::new();
    for i in 0..9 {
        let t = Transform::from_rotate(i as f32 * 40.0);
        let p = |x: f32, y: f32| {
            let mut q = tiny_skia::Point::from_xy(x / 62.0, y / 62.0);
            t.map_points(std::slice::from_mut(&mut q));
            (q.x, q.y)
        };
        let m = p(-3.0, -13.0);
        pb.move_to(m.0, m.1);
        let (a, b, c) = (p(8.0, -16.0), p(28.0, -30.0), p(34.0, -49.0));
        pb.cubic_to(a.0, a.1, b.0, b.1, c.0, c.1);
        let (a, b, c) = (p(27.0, -53.0), p(12.0, -48.0), p(-6.0, -14.0));
        pb.cubic_to(a.0, a.1, b.0, b.1, c.0, c.1);
        pb.close();
    }
    pb.finish()
}

/// A blower's ring of small curved vanes.
fn blower_path() -> Option<Path> {
    let mut pb = PathBuilder::new();
    for i in 0..27 {
        let a = (i as f32 * 360.0 / 27.0).to_radians();
        let b = a + 0.16;
        let (r0, r1) = (0.48, 0.9);
        pb.move_to(r0 * a.cos(), r0 * a.sin());
        pb.quad_to(0.75 * (a + 0.05).cos(), 0.75 * (a + 0.05).sin(), r1 * b.cos(), r1 * b.sin());
        pb.line_to(r1 * (b + 0.07).cos(), r1 * (b + 0.07).sin());
        pb.quad_to(0.72 * (a + 0.13).cos(), 0.72 * (a + 0.13).sin(), r0 * (a + 0.09).cos(), r0 * (a + 0.09).sin());
        pb.close();
    }
    pb.finish()
}

/// A dashed ring for a pump's cap.
fn ring_path() -> Option<Path> {
    let mut pb = PathBuilder::new();
    for i in 0..5 {
        let a0 = (i as f32 * 72.0).to_radians();
        let steps = 8;
        for k in 0..=steps {
            let a = a0 + (k as f32 / steps as f32) * 0.9;
            let (x, y) = (0.78 * a.cos(), 0.78 * a.sin());
            if k == 0 {
                pb.move_to(x, y);
            } else {
                pb.line_to(x, y);
            }
        }
    }
    pb.finish()
}

/// The fan's flat circle mapped onto the screen (radius 1 = half the fan's size).
fn fan_transform(cam: &Camera, s: &Slot) -> Transform {
    let r = s.size / 2.0;
    let (u, v) = match s.axis {
        Axis::X => ([0.0, 0.0, r], [0.0, r, 0.0]),
        Axis::Y => ([r, 0.0, 0.0], [0.0, 0.0, r]),
        Axis::Z => ([r, 0.0, 0.0], [0.0, r, 0.0]),
    };
    let c = cam.px(s.center);
    let pu = cam.px(add(s.center, u));
    let pv = cam.px(add(s.center, v));
    Transform::from_row(pu[0] - c[0], pu[1] - c[1], pv[0] - c[0], pv[1] - c[1], c[0], c[1])
}

fn axis_normal(a: Axis) -> [f32; 3] {
    match a {
        Axis::X => [1.0, 0.0, 0.0],
        Axis::Y => [0.0, 1.0, 0.0],
        Axis::Z => [0.0, 0.0, 1.0],
    }
}

/// The screen outline of a fan's square (or circle for blowers), for clicks and masks.
fn fan_outline(t: Transform, round: bool) -> Vec<[f32; 2]> {
    let pts: Vec<(f32, f32)> = if round { (0..24).map(|i| (i as f32 * std::f32::consts::TAU / 24.0).sin_cos()).map(|(s, c)| (c, s)).collect() } else { vec![(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] };
    pts.into_iter()
        .map(|(x, y)| {
            let mut p = tiny_skia::Point::from_xy(x, y);
            t.map_points(std::slice::from_mut(&mut p));
            [p.x, p.y]
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn draw(case: &CaseModel, setup: &CoolingSetup, slots: &[Slot], radiator: Option<&Radiator>, look: &dyn Fn(&str) -> FanLook, selected: Option<&str>, width: u32, height: u32, scale: f32, pal: Palette) -> Option<Drawn> {
    let mut pixmap = Pixmap::new(width.max(1), height.max(1))?;
    let [w, h, d] = case.size;
    // Laptops: the lid makes the picture taller.
    let span = match case.form {
        Form::Laptop => [w, 240.0, d + 40.0],
        _ => [w, h, d],
    };
    let diag = (span[0] * span[0] + span[1] * span[1] + span[2] * span[2]).sqrt();
    let center = match case.form {
        Form::Laptop => [w / 2.0, 70.0, d / 2.0 + 20.0],
        _ => [w / 2.0, h / 2.0, d / 2.0],
    };
    let cam = Camera {
        yaw: setup.yaw.sin_cos(),
        pitch: setup.pitch.sin_cos(),
        center,
        distance: diag * 2.6,
        scale: (width.min(height) as f32 * 1.02) / diag,
        origin: [width as f32 / 2.0, height as f32 / 2.0],
    };

    let mut b = Build { case, setup, objs: Vec::new(), anchors3: [None; 4], pal };
    b.walls(&cam);
    match case.form {
        Form::Tower { board, shroud } => b.tower(board, shroud),
        Form::Laptop => b.laptop(),
        Form::MiniPc => b.mini(),
    }
    if let Some(r) = radiator {
        b.radiator(r);
    }
    // The pump (AIO) or the cooler's own fan (air) is a place like the others.
    for s in slots {
        let l = look(&s.id);
        b.objs.push(Obj { layer: 2, fan: Some(Fan { slot: s.clone(), look: l, selected: selected == Some(s.id.as_str()), normal: None, pump: false }), hit: Some(s.id.clone()), ..Default::default() });
    }
    for o in b.objs.iter_mut() {
        if let Some(f) = o.fan.as_mut() {
            if f.pump {
                f.look = look(PUMP);
                f.selected = selected == Some(PUMP);
            }
        }
    }
    let anchors3 = b.anchors3;
    let mut objs = b.objs;

    // Depth of each thing: far ones first.
    for o in objs.iter_mut() {
        let pts: Vec<[f32; 3]> = if let Some(f) = &o.fan {
            vec![f.slot.center]
        } else if let Some(t) = &o.tube {
            t.pts.clone()
        } else {
            o.faces.iter().flat_map(|f| f.pts.clone()).collect()
        };
        let n = pts.len().max(1) as f32;
        let c = pts.iter().fold([0.0; 3], |a, p| add(a, mul(*p, 1.0 / n)));
        o.depth = cam.cam(c)[2];
    }
    // A fan against a box (the radiator, the graphics card): ordering by their centres goes wrong
    // when the box is long (a fan at the far end of a radiator's near face would be drawn under
    // it). Decide by the box's faces instead: a fan outside a face that's turned to the camera is
    // in front of the box; outside only faces turned away, it's behind. Only boxes it overlaps on
    // screen count.
    {
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let bounds = |pts: &[[f32; 2]]| pts.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]);
        let boxes: Vec<(f32, [f32; 4], Vec<([f32; 3], [f32; 3], bool)>)> = objs
            .iter()
            .filter(|o| o.layer == 2 && o.fan.is_none() && o.tube.is_none() && o.faces.len() == 6 && o.faces.iter().all(|f| f.normal.is_some()))
            .map(|o| {
                let px: Vec<[f32; 2]> = o.faces.iter().flat_map(|f| f.pts.iter().map(|p| cam.px(*p))).collect();
                let planes = o.faces.iter().map(|f| (f.pts[0], f.normal.unwrap(), cam.facing(f.pts[0], f.normal.unwrap()))).collect();
                (o.depth, bounds(&px), planes)
            })
            .collect();
        for o in objs.iter_mut() {
            let Some(f) = &o.fan else { continue };
            let c = f.slot.center;
            let r = f.slot.size / 2.0;
            let cp = cam.px(c);
            let reach = [[r, 0.0, 0.0], [0.0, r, 0.0], [0.0, 0.0, r]].iter().map(|d| {
                let q = cam.px(add(c, *d));
                ((q[0] - cp[0]).powi(2) + (q[1] - cp[1]).powi(2)).sqrt()
            }).fold(0.0f32, f32::max);
            let fb = [cp[0] - reach, cp[1] - reach, cp[0] + reach, cp[1] + reach];
            for (depth, bb, planes) in &boxes {
                if fb[2] < bb[0] || fb[0] > bb[2] || fb[3] < bb[1] || fb[1] > bb[3] {
                    continue;
                }
                let (mut front, mut behind) = (false, false);
                for (q, n, facing) in planes {
                    // On the face itself counts as outside it (fans sit on the radiator's face).
                    if dot(*n, [c[0] - q[0], c[1] - q[1], c[2] - q[2]]) > -1.5 {
                        if *facing {
                            front = true;
                        } else {
                            behind = true;
                        }
                    }
                }
                if front {
                    o.depth = o.depth.min(depth - 0.01);
                } else if behind {
                    o.depth = o.depth.max(depth + 0.01);
                }
            }
        }
    }
    objs.sort_by(|a, b| a.layer.cmp(&b.layer).then(b.depth.partial_cmp(&a.depth).unwrap_or(std::cmp::Ordering::Equal)));

    let ink: [u8; 3] = if pal.dark { [255, 255, 255] } else { [0, 0, 0] };
    let amber = [255, 185, 0];
    let mut hits: Vec<(f32, String, Vec<[f32; 2]>)> = Vec::new();
    // Screen shapes of everything drawn so far, for masking the blades of what is behind.
    let mut solids: Vec<(usize, Path)> = Vec::new();
    let mut pending: Vec<(usize, Spinner, Vec<[f32; 2]>)> = Vec::new();

    for (index, o) in objs.iter().enumerate() {
        // Faces: hidden ones skipped, nearest last.
        let mut faces: Vec<(f32, &Face, Vec<[f32; 2]>)> = Vec::new();
        for f in &o.faces {
            if let Some(n) = f.normal {
                if !cam.facing(f.pts[0], n) {
                    continue;
                }
            }
            let proj: Vec<([f32; 2], f32)> = f.pts.iter().map(|p| cam.project(*p)).collect();
            let depth = proj.iter().map(|p| p.1).sum::<f32>() / proj.len() as f32;
            faces.push((depth, f, proj.into_iter().map(|p| p.0).collect()));
        }
        faces.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        for (_, f, pts) in &faces {
            let Some(path) = polygon(pts) else { continue };
            let k = f.normal.map_or(1.0, |n| cam.light(n));
            pixmap.fill_path(&path, &paint(shade(f.color, k)), FillRule::Winding, Transform::identity(), None);
            if f.normal.is_some() && (o.layer == 1 || o.layer == 2) {
                let edge = shade(f.color, k * 1.6 + 0.25);
                pixmap.stroke_path(&path, &paint([edge[0], edge[1], edge[2], 110]), &Stroke { width: 0.8 * scale, line_join: tiny_skia::LineJoin::Round, ..Default::default() }, Transform::identity(), None);
            }
            if !f.lines.is_empty() {
                let mut pb = PathBuilder::new();
                for (a, b) in &f.lines {
                    let (a, b) = (cam.px(*a), cam.px(*b));
                    pb.move_to(a[0], a[1]);
                    pb.line_to(b[0], b[1]);
                }
                if let Some(p) = pb.finish() {
                    let width = if f.line_color[3] < 40 { 14.0 * scale } else { 0.9 * scale };
                    pixmap.stroke_path(&p, &paint(shade(f.line_color, k.max(0.8))), &Stroke { width, ..Default::default() }, Transform::identity(), None);
                }
            }
            if o.opaque && f.color[3] == 255 {
                solids.push((index, path));
            }
        }
        if o.layer == 2 && o.opaque && !faces.is_empty() {
            if let Some(id) = &o.hit {
                let pts: Vec<[f32; 2]> = faces.iter().flat_map(|f| f.2.clone()).collect();
                hits.push((o.depth, id.clone(), hull(pts)));
            }
        }

        if let Some(t) = &o.tube {
            let pts: Vec<[f32; 2]> = t.pts.iter().map(|p| cam.px(*p)).collect();
            let mut pb = PathBuilder::new();
            pb.move_to(pts[0][0], pts[0][1]);
            for p in &pts[1..] {
                pb.line_to(p[0], p[1]);
            }
            if let Some(path) = pb.finish() {
                let mid = t.pts[t.pts.len() / 2];
                let a = cam.px(mid);
                let bpx = cam.px(add(mid, [0.0, t.width, 0.0]));
                let width = ((a[0] - bpx[0]).powi(2) + (a[1] - bpx[1]).powi(2)).sqrt().max(1.5);
                let st = |w: f32| Stroke { width: w, line_cap: LineCap::Round, line_join: tiny_skia::LineJoin::Round, ..Default::default() };
                pixmap.stroke_path(&path, &paint(rgba3(t.color, 255)), &st(width), Transform::identity(), None);
                pixmap.stroke_path(&path, &paint(shade(rgba3(t.color, 255), 1.35)), &st(width * 0.55), Transform::identity(), None);
                pixmap.stroke_path(&path, &paint(shade(rgba3(t.color, 255), 1.9)), &st(width * 0.14), Transform::from_translate(-width * 0.18, -width * 0.18), None);
                // As a solid for masking: its outline, roughly.
                if let Some(fat) = path.stroke(&st(width), 1.0) {
                    solids.push((index, fat));
                }
            }
        }

        if let Some(f) = &o.fan {
            if let Some(n) = f.normal {
                if !cam.facing(f.slot.center, n) {
                    continue;
                }
            }
            let t = fan_transform(&cam, &f.slot);
            let light = cam.light(axis_normal(f.slot.axis)).max(cam.light(mul(axis_normal(f.slot.axis), -1.0)));
            let blower = f.slot.style == FanStyle::Blower;
            let accent = rgba3(pal.accent, 255);
            if f.pump {
                // A pump's cap: dark glass with a turning ring.
                if let Some(c) = circle(0.0, 0.0, 0.92) {
                    pixmap.fill_path(&c, &paint([22, 24, 28, 255]), FillRule::Winding, t, None);
                }
                if let Some(c) = circle(0.0, 0.0, 0.12) {
                    pixmap.fill_path(&c, &paint(rgba3(pal.accent, 220)), FillRule::Winding, t, None);
                }
                if f.selected {
                    if let Some(c) = circle(0.0, 0.0, 1.0) {
                        pixmap.stroke_path(&c, &paint(accent), &Stroke { width: 2.4 * scale, ..Default::default() }, t.pre_scale(1.0, 1.0), None);
                    }
                }
                let color = match f.look {
                    FanLook::Spinning(_) => rgba3(pal.accent, 230),
                    FanLook::Stopped => rgba3(amber, 230),
                    _ => [120, 126, 134, 200],
                };
                let turns = if matches!(f.look, FanLook::Spinning(_)) { 0.18 } else { 0.0 };
                pending.push((index, spinner(t, SpinKind::Ring, color, [0; 4], turns, width, height), fan_outline(t, true)));
                continue;
            }
            if f.slot.id.is_empty() || f.look != FanLook::Empty {
                // A fan: frame, dark disc, rim and its state's ring; the blades turn on top.
                let frame = if blower { circle(0.0, 0.0, 1.0) } else { rounded_square(0.16) };
                if let Some(p) = frame {
                    let c = if f.selected { mix(shade([43, 46, 51, 255], light), pal.accent, 0.35) } else { shade([43, 46, 51, 255], light) };
                    pixmap.fill_path(&p, &paint(c), FillRule::Winding, t, None);
                }
                if let Some(c) = circle(0.0, 0.0, 0.95) {
                    pixmap.fill_path(&c, &paint([15, 17, 20, 255]), FillRule::Winding, t, None);
                    pixmap.stroke_path(&c, &paint(shade([61, 66, 74, 255], light)), &Stroke { width: 0.035, ..Default::default() }, t, None);
                }
                if !blower {
                    for (x, y) in [(-0.84, -0.84), (0.84, -0.84), (-0.84, 0.84), (0.84, 0.84)] {
                        if let Some(c) = circle(x, y, 0.055) {
                            pixmap.fill_path(&c, &paint([24, 26, 30, 255]), FillRule::Winding, t, None);
                        }
                    }
                }
                let ring = match f.look {
                    _ if f.slot.id.is_empty() => None,
                    FanLook::Spinning(_) => Some(rgba3(pal.accent, 150)),
                    FanLook::Stopped => Some(rgba3(amber, 170)),
                    _ => Some([110, 116, 124, 110]),
                };
                if let (Some(rc), Some(c)) = (ring, circle(0.0, 0.0, 0.88)) {
                    pixmap.stroke_path(&c, &paint(rc), &Stroke { width: 0.028, ..Default::default() }, t, None);
                }
                if f.selected {
                    if let Some(p) = if blower { circle(0.0, 0.0, 1.03) } else { rounded_square(0.16) } {
                        pixmap.stroke_path(&p, &paint(accent), &Stroke { width: 0.05, ..Default::default() }, t, None);
                    }
                }
                let blade = shade([139, 147, 157, 255], light * 0.95);
                let (color, hub) = match f.look {
                    FanLook::Stopped => ([88, 93, 100, 255], [52, 56, 61, 255]),
                    _ => (blade, shade([58, 63, 70, 255], light)),
                };
                let kind = if blower { SpinKind::Blower } else { SpinKind::Blades };
                pending.push((index, spinner(t, kind, color, hub, f.look.turns(), width, height), fan_outline(t, blower)));
            } else {
                // An empty place: a dashed outline.
                let dash = |_c: [u8; 4], w: f32| Stroke { width: w, dash: StrokeDash::new(vec![5.0 * scale, 4.0 * scale], 0.0), ..Default::default() };
                let (c, wdt) = if f.selected { (rgba3(pal.accent, 255), 2.0 * scale) } else { (rgba3(ink, 90), 1.1 * scale) };
                let outline = fan_outline(t, blower);
                if let Some(p) = polygon(&outline) {
                    if f.selected {
                        pixmap.fill_path(&p, &paint(rgba3(pal.accent, 40)), FillRule::Winding, Transform::identity(), None);
                    }
                    pixmap.stroke_path(&p, &paint(c), &dash(c, wdt), Transform::identity(), None);
                }
                if !blower {
                    if let Some(p) = circle(0.0, 0.0, 0.9) {
                        if let Some(p) = p.transform(t) {
                            pixmap.stroke_path(&p, &paint([c[0], c[1], c[2], c[3] / 2]), &dash(c, wdt * 0.8), Transform::identity(), None);
                        }
                    }
                }
            }
            if !f.slot.id.is_empty() {
                hits.push((o.depth - 0.5, f.slot.id.clone(), fan_outline(t, blower)));
            }
        }
    }

    // The case's edges.
    {
        let e = [[0.0, 0.0, 0.0], [w, 0.0, 0.0], [w, h, 0.0], [0.0, h, 0.0], [0.0, 0.0, d], [w, 0.0, d], [w, h, d], [0.0, h, d]];
        let pairs = [(0, 1), (1, 2), (2, 3), (3, 0), (4, 5), (5, 6), (6, 7), (7, 4), (0, 4), (1, 5), (2, 6), (3, 7)];
        let mut pb = PathBuilder::new();
        for (a, bb) in pairs {
            let (a, bb) = (cam.px(e[a]), cam.px(e[bb]));
            pb.move_to(a[0], a[1]);
            pb.line_to(bb[0], bb[1]);
        }
        if let Some(p) = pb.finish() {
            pixmap.stroke_path(&p, &paint([110, 118, 128, 200]), &Stroke { width: 1.3 * scale, ..Default::default() }, Transform::identity(), None);
        }
    }

    // Each turning part is masked by the solid things drawn after it, and dimmed by the
    // see-through walls in front of it.
    let mut spinners = Vec::new();
    let veils: Vec<(Path, [u8; 4])> = objs
        .iter()
        .filter(|o| o.layer == 3)
        .flat_map(|o| o.faces.iter())
        .filter_map(|f| polygon(&f.pts.iter().map(|p| cam.px(*p)).collect::<Vec<_>>()).map(|p| (p, f.color)))
        .collect();
    for (index, mut s, outline) in pending {
        let bounds = tiny_skia::Rect::from_ltrb(s.x as f32, s.y as f32, (s.x + s.w as i32) as f32, (s.y + s.h as i32) as f32);
        let mut mask: Option<Mask> = None;
        for (_, p) in solids.iter().filter(|(i, _)| *i > index) {
            let Some(r) = bounds else { break };
            let pb = p.bounds();
            if pb.right() < r.left() || pb.left() > r.right() || pb.bottom() < r.top() || pb.top() > r.bottom() {
                continue;
            }
            let m = mask.get_or_insert_with(|| {
                let mut m = Mask::new(s.w, s.h).unwrap();
                m.invert();
                m
            });
            // Cut the shape out: invert, add it, invert back.
            m.invert();
            m.fill_path(p, FillRule::Winding, true, Transform::from_translate(-s.x as f32, -s.y as f32));
            m.invert();
        }
        s.mask = mask;
        // Walls in front: blend their colour over the blades.
        let centre = outline.iter().fold([0.0; 2], |a, p| [a[0] + p[0] / outline.len() as f32, a[1] + p[1] / outline.len() as f32]);
        for (p, c) in &veils {
            let pts: Vec<[f32; 2]> = path_points(p);
            if inside(centre, &pts) {
                let t = c[3] as f32 / 255.0;
                s.color = mix(s.color, [c[0], c[1], c[2]], t);
                s.hub = mix(s.hub, [c[0], c[1], c[2]], t);
            }
        }
        spinners.push(s);
    }

    let to2 = |p: Option<[f32; 3]>| p.map(|p| cam.px(p));
    let anchors = Anchors { cpu: to2(anchors3[0]), gpu: to2(anchors3[1]), board: to2(anchors3[2]), ram: to2(anchors3[3]) };
    hits.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut drawn = Drawn { pixmap, hits: hits.into_iter().map(|(_, id, o)| (id, o)).collect(), spinners, anchors };
    // The blades of fans that don't turn are drawn into the picture once.
    let still: Vec<Spinner> = drawn.spinners.iter().filter(|s| s.turns == 0.0).map(|s| Spinner { mask: s.mask.clone(), ..*s }).collect();
    if !still.is_empty() {
        let mut d2 = Drawn { pixmap: drawn.pixmap.clone(), hits: Vec::new(), spinners: still, anchors: Anchors::default() };
        let mut out = drawn.pixmap.clone();
        d2.frame(0.0, &mut out);
        drawn.pixmap = out;
        drawn.spinners.retain(|s| s.turns > 0.0);
    }
    Some(drawn)
}

impl Clone for Spinner {
    fn clone(&self) -> Self {
        Spinner { mask: self.mask.clone(), ..*self }
    }
}


fn spinner(t: Transform, kind: SpinKind, color: [u8; 4], hub: [u8; 4], turns: f32, width: u32, height: u32) -> Spinner {
    let pts = fan_outline(t, true);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in &pts {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    let x = (x0.floor() as i32 - 1).clamp(0, width as i32 - 1);
    let y = (y0.floor() as i32 - 1).clamp(0, height as i32 - 1);
    let w = ((x1.ceil() as i32 + 1).min(width as i32) - x).max(1) as u32;
    let h = ((y1.ceil() as i32 + 1).min(height as i32) - y).max(1) as u32;
    Spinner { x, y, w, h, to_px: t.post_translate(-x as f32, -y as f32), mask: None, kind, color, hub, turns, angle: 0.0 }
}

fn path_points(p: &Path) -> Vec<[f32; 2]> {
    p.points().iter().map(|q| [q.x, q.y]).collect()
}

/// The outline around a set of points (Andrew's monotone chain).
fn hull(mut pts: Vec<[f32; 2]>) -> Vec<[f32; 2]> {
    pts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let cross = |o: [f32; 2], a: [f32; 2], b: [f32; 2]| (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0]);
    let mut lower: Vec<[f32; 2]> = Vec::new();
    for p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], *p) <= 0.0 {
            lower.pop();
        }
        lower.push(*p);
    }
    let mut upper: Vec<[f32; 2]> = Vec::new();
    for p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], *p) <= 0.0 {
            upper.pop();
        }
        upper.push(*p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// Whether a point is inside an outline (even-odd rule).
pub fn inside(p: [f32; 2], poly: &[[f32; 2]]) -> bool {
    let mut c = false;
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + n - 1) % n]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            c = !c;
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cooling::model::{self, CoolerKind, PlacedFan, RadPlace};

    fn save(p: &Pixmap, file: &str) {
        let mut bg = Pixmap::new(p.width(), p.height()).unwrap();
        bg.fill(tiny_skia::Color::from_rgba8(32, 32, 32, 255));
        bg.draw_pixmap(0, 0, p.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        let f = std::fs::File::create(file).unwrap();
        let mut enc = png::Encoder::new(std::io::BufWriter::new(f), p.width(), p.height());
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(bg.data()).unwrap();
    }

    /// Writes /tmp/gamekit-case-*.png to look at the drawing without Windows.
    #[test]
    fn draws_every_case() {
        let mut runs: Vec<(String, CoolingSetup)> = model::CASES.iter().map(|(id, _)| (id.to_string(), CoolingSetup { case: id.to_string(), cooler: Some(CoolerKind::Air), ..Default::default() })).collect();
        runs.push(("mid-aio-top".into(), CoolingSetup { case: "mid".into(), cooler: Some(CoolerKind::Aio), radiator: RadPlace::Top, radiator_size: 360, ..Default::default() }));
        runs.push(("mid-aio-front".into(), CoolingSetup { case: "mid".into(), cooler: Some(CoolerKind::Aio), radiator: RadPlace::Front, radiator_size: 280, ..Default::default() }));
        // Turned round: the angles where fans used to sink into the radiator and graphics card.
        for (i, yaw) in [0.4f32, 1.2, 2.4, -0.9].iter().enumerate() {
            runs.push((format!("turn{i}"), CoolingSetup { case: "mid".into(), cooler: Some(CoolerKind::Aio), radiator: RadPlace::Top, radiator_size: 360, yaw: *yaw, pitch: 0.55, ..Default::default() }));
        }
        for (name, mut setup) in runs {
            let case = model::case(&setup.case);
            if !name.starts_with("turn") {
                setup.yaw = case.view.0;
                setup.pitch = case.view.1;
            }
            let (slots, rad) = model::layout(&case, &setup);
            setup.fans = slots.iter().map(|s| PlacedFan { slot: s.id.clone(), header: Some("X".into()) }).collect();
            let look = |s: &str| match s {
                "top2" => FanLook::Stopped,
                "rear1" => FanLook::Unlinked,
                _ => FanLook::Spinning(1200.0),
            };
            let t = std::time::Instant::now();
            let mut d = draw(&case, &setup, &slots, rad.as_ref(), &look, Some("front2"), 1100, 760, 1.5, Palette { dark: true, accent: [0x4c, 0xc2, 0xff] }).unwrap();
            let scene = t.elapsed();
            assert!(!d.hits.is_empty());
            let mut out = d.pixmap.clone();
            let t = std::time::Instant::now();
            for _ in 0..30 {
                d.frame(1.0 / 30.0, &mut out);
            }
            eprintln!("{name}: scene {:?}, frame {:?}", scene, t.elapsed() / 30);
            save(&out, &format!("/tmp/gamekit-case-{name}.png"));
        }
    }
}

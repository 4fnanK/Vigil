//! Icon generator for Vigil: `cargo run --example icongen [-- <output-dir>]`.
//!
//! Renders the ORIGINAL product logo with a small built-in vector rasterizer (signed-distance
//! shapes, 8x8 supersampling per pixel, premultiplied compositing) and writes:
//!
//! * `assets/vigil.ico` — normal icon, frames 16, 20, 24, 32, 40, 48, 64, 128, 256 px
//! * `assets/vigil-off.ico` — "service stopped" variant (grey shield, closed eye), 16–48 px
//! * `assets/vigil-256.png`, `assets/vigil-off-48.png` — previews for the README and the bot
//! * `assets/preview-sizes.png` — contact sheet: the 16/24/32 px frames at 8x zoom plus every
//!   frame of both icons at 1:1, on the dark and the light Windows taskbar colour
//!
//! Artwork: a watchful eye on a heater shield. The shield is a blue diagonal gradient with a soft
//! top-left light, a thin light edge (so it stays visible on a dark taskbar) and, from 48 px, an
//! engraved inner outline. The eye is a white almond with an amber iris, a deep navy pupil and a
//! catchlight. The stopped variant is the same shield in grey with the eye closed (lid line and
//! lashes). It is drawn from code only — no external art, fonts or third-party logos. The 16–32 px
//! frames use hand-hinted geometry (shield edges on the pixel grid, a larger eye) so they stay
//! crisp in the notification area.
//!
//! Frames of 48 px and smaller are stored as uncompressed 32-bit DIBs (`BITMAPINFOHEADER`, BGRA
//! with straight alpha, plus the 1-bit AND mask); the 64, 128 and 256 px frames are 32-bit RGBA
//! PNGs. The split is about memory, not file size: user32 decodes a PNG icon frame through WIC,
//! which maps `windowscodecs.dll` and `iconcodecservice.dll` into the calling process for good.
//! The tray loads its notification-area icons (`SM_CXSMICON`: 16–48 px up to 300 % scaling) at
//! start, so PNG frames there cost it about 0.3 MB private memory and 2 MB working set for its
//! whole life; a DIB frame is decoded by user32 itself. The large frames are drawn by Explorer
//! (file icon, in its own process) and reach the tray only above 300 % scaling, so they stay PNG
//! to keep the executable small. Both encodings carry the same pixels, and the AND mask is set
//! exactly where alpha is 0, which is the mask user32 derives from a PNG frame, so the icon
//! handles are the same as with PNG frames.
//!
//! The PNG container (chunks, CRC-32, row filters) and the zlib wrapper (header + Adler-32) are
//! written here; only the DEFLATE step uses `miniz_oxide` (a dev-dependency, never linked into the
//! release binaries).
//!
//! The `.res` writer in `build.rs` is compiled into this example's test target too, so the
//! generated icons are verified against the code that embeds them (`cargo test --example icongen`).

use std::error::Error;
use std::f32::consts::PI;
use std::fs;
use std::ops::{Add, Mul, Sub};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

type AppResult<T> = Result<T, Box<dyn Error>>;

/// Frames of `vigil.ico` (Explorer, taskbar, Alt+Tab, tray at 100–250 % scaling).
const NORMAL_SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];
/// Frames of `vigil-off.ico` (tray only).
const OFF_SIZES: [u32; 6] = [16, 20, 24, 32, 40, 48];
/// Largest frame written as an uncompressed DIB; larger frames are PNG (see the module docs).
const DIB_MAX_SIZE: u32 = 48;
/// Supersampling grid per pixel axis (8x8 = 64 coverage samples per pixel).
const SUPERSAMPLE: u32 = 8;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("icongen: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> AppResult<()> {
    let out_dir = match std::env::args_os().nth(1) {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("assets"),
    };
    fs::create_dir_all(&out_dir).map_err(|e| format!("cannot create {}: {e}", out_dir.display()))?;

    let normal: Vec<Image> = NORMAL_SIZES.iter().map(|&s| render(s, &logo_layers(s, Variant::Normal))).collect();
    let off: Vec<Image> = OFF_SIZES.iter().map(|&s| render(s, &logo_layers(s, Variant::Stopped))).collect();

    write(&out_dir.join("vigil.ico"), &encode_ico(&normal)?)?;
    write(&out_dir.join("vigil-off.ico"), &encode_ico(&off)?)?;
    write(&out_dir.join("vigil-256.png"), &encode_png(find(&normal, 256)?))?;
    write(&out_dir.join("vigil-off-48.png"), &encode_png(find(&off, 48)?))?;
    write(&out_dir.join("preview-sizes.png"), &encode_png(&contact_sheet(&normal, &off)?))?;
    Ok(())
}

fn write(path: &Path, bytes: &[u8]) -> AppResult<()> {
    fs::write(path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    println!("wrote {} ({} bytes)", path.display(), bytes.len());
    Ok(())
}

fn find(images: &[Image], size: u32) -> AppResult<&Image> {
    images.iter().find(|i| i.width == size).ok_or_else(|| format!("no {size} px frame rendered").into())
}

// ---------------------------------------------------------------------------------------------
// Geometry: signed distance functions (negative inside), pixel space, y grows downwards.
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
struct P2 {
    x: f32,
    y: f32,
}

const fn p2(x: f32, y: f32) -> P2 {
    P2 { x, y }
}

impl P2 {
    fn dot(self, o: P2) -> f32 {
        self.x * o.x + self.y * o.y
    }

    fn len(self) -> f32 {
        self.dot(self).sqrt()
    }
}

impl Add for P2 {
    type Output = P2;
    fn add(self, o: P2) -> P2 {
        p2(self.x + o.x, self.y + o.y)
    }
}

impl Sub for P2 {
    type Output = P2;
    fn sub(self, o: P2) -> P2 {
        p2(self.x - o.x, self.y - o.y)
    }
}

impl Mul<f32> for P2 {
    type Output = P2;
    fn mul(self, k: f32) -> P2 {
        p2(self.x * k, self.y * k)
    }
}

#[derive(Clone, Debug)]
enum Shape {
    /// Axis-aligned rectangle with rounded corners (`r = 0` for a sharp rectangle).
    RoundRect {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
    },
    Circle {
        c: P2,
        r: f32,
    },
    /// Ring segment with round caps: centre-line radius `r`, half thickness `hw`, sweeping from
    /// angle `a0` to `a1` (radians; 0 = +x, positive = clockwise on screen because y is down).
    Arc {
        c: P2,
        r: f32,
        hw: f32,
        a0: f32,
        a1: f32,
    },
    /// Line segment from `a` to `b` with round caps and half thickness `hw`.
    Segment {
        a: P2,
        b: P2,
        hw: f32,
    },
    Union(Vec<Shape>),
    Intersect(Vec<Shape>),
    Subtract(Box<Shape>, Box<Shape>),
    /// Grows (`d > 0`) or shrinks (`d < 0`) a shape.
    Offset(Box<Shape>, f32),
}

impl Shape {
    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Shape {
        Shape::RoundRect { x0, y0, x1, y1, r: 0.0 }
    }

    fn circle(c: P2, r: f32) -> Shape {
        Shape::Circle { c, r }
    }

    fn subtract(a: Shape, b: Shape) -> Shape {
        Shape::Subtract(Box::new(a), Box::new(b))
    }

    fn offset(a: Shape, d: f32) -> Shape {
        Shape::Offset(Box::new(a), d)
    }

    /// Signed distance from `p` to the shape outline (exact for primitives, a bound for CSG).
    fn sd(&self, p: P2) -> f32 {
        match self {
            Shape::RoundRect { x0, y0, x1, y1, r } => {
                let hx = (x1 - x0) * 0.5;
                let hy = (y1 - y0) * 0.5;
                let r = r.min(hx).min(hy).max(0.0);
                let qx = (p.x - (x0 + x1) * 0.5).abs() - hx + r;
                let qy = (p.y - (y0 + y1) * 0.5).abs() - hy + r;
                p2(qx.max(0.0), qy.max(0.0)).len() + qx.max(qy).min(0.0) - r
            }
            Shape::Circle { c, r } => (p - *c).len() - r,
            Shape::Arc { c, r, hw, a0, a1 } => {
                let d = p - *c;
                let mid = (a0 + a1) * 0.5;
                let half = (a1 - a0).abs() * 0.5;
                if wrap_angle(d.y.atan2(d.x) - mid).abs() <= half {
                    (d.len() - r).abs() - hw
                } else {
                    let cap = |a: f32| (d - p2(a.cos(), a.sin()) * *r).len();
                    cap(*a0).min(cap(*a1)) - hw
                }
            }
            Shape::Segment { a, b, hw } => {
                let (pa, ba) = (p - *a, *b - *a);
                let len2 = ba.dot(ba);
                let t = if len2 > 0.0 { (pa.dot(ba) / len2).clamp(0.0, 1.0) } else { 0.0 };
                (pa - ba * t).len() - hw
            }
            Shape::Union(shapes) => shapes.iter().map(|s| s.sd(p)).fold(f32::INFINITY, f32::min),
            Shape::Intersect(shapes) => shapes.iter().map(|s| s.sd(p)).fold(f32::NEG_INFINITY, f32::max),
            Shape::Subtract(a, b) => a.sd(p).max(-b.sd(p)),
            Shape::Offset(a, d) => a.sd(p) - d,
        }
    }
}

/// Wraps an angle into (-PI, PI].
fn wrap_angle(a: f32) -> f32 {
    let mut a = a % (2.0 * PI);
    if a > PI {
        a -= 2.0 * PI;
    } else if a <= -PI {
        a += 2.0 * PI;
    }
    a
}

// ---------------------------------------------------------------------------------------------
// Paint and compositing.
// ---------------------------------------------------------------------------------------------

/// Straight-alpha sRGB colour, components in 0..=1.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rgba {
    r: f32,
    g: f32,
    b: f32,
    a: f32,
}

const fn rgba(hex: u32, a: f32) -> Rgba {
    Rgba {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a,
    }
}

const fn rgb(hex: u32) -> Rgba {
    rgba(hex, 1.0)
}

impl Rgba {
    fn lerp(self, o: Rgba, t: f32) -> Rgba {
        let m = |a: f32, b: f32| a + (b - a) * t;
        Rgba { r: m(self.r, o.r), g: m(self.g, o.g), b: m(self.b, o.b), a: m(self.a, o.a) }
    }

    fn with_alpha(self, a: f32) -> Rgba {
        Rgba { a, ..self }
    }
}

#[derive(Clone, Copy, Debug)]
enum Paint {
    Solid(Rgba),
    Linear { from: P2, to: P2, c0: Rgba, c1: Rgba },
    Radial { center: P2, radius: f32, c0: Rgba, c1: Rgba },
}

impl Paint {
    fn vertical(y0: f32, y1: f32, c0: Rgba, c1: Rgba) -> Paint {
        Paint::Linear { from: p2(0.0, y0), to: p2(0.0, y1), c0, c1 }
    }

    fn at(&self, p: P2) -> Rgba {
        match *self {
            Paint::Solid(c) => c,
            Paint::Linear { from, to, c0, c1 } => {
                let d = to - from;
                let len2 = d.dot(d);
                let t = if len2 > 0.0 { ((p - from).dot(d) / len2).clamp(0.0, 1.0) } else { 0.0 };
                c0.lerp(c1, t)
            }
            Paint::Radial { center, radius, c0, c1 } => {
                let t = if radius > 0.0 { ((p - center).len() / radius).clamp(0.0, 1.0) } else { 1.0 };
                c0.lerp(c1, t)
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Coverage {
    /// Hard-edged fill; anti-aliasing comes from supersampling.
    Fill,
    /// Soft halo around the shape that fades out over `radius` pixels.
    Glow { radius: f32 },
}

#[derive(Clone, Debug)]
struct Layer {
    shape: Shape,
    paint: Paint,
    coverage: Coverage,
    /// Optional clip region; nothing of the layer is drawn outside it.
    clip: Option<Shape>,
}

impl Layer {
    fn fill(shape: Shape, paint: Paint) -> Layer {
        Layer { shape, paint, coverage: Coverage::Fill, clip: None }
    }

    fn glow(shape: Shape, color: Rgba, radius: f32, clip: Shape) -> Layer {
        Layer { shape, paint: Paint::Solid(color), coverage: Coverage::Glow { radius }, clip: Some(clip) }
    }

    /// Restricts the layer to the inside of `clip`.
    fn clipped(self, clip: Shape) -> Layer {
        Layer { clip: Some(clip), ..self }
    }

    fn alpha_at(&self, p: P2) -> f32 {
        if self.clip.as_ref().is_some_and(|clip| clip.sd(p) >= 0.0) {
            return 0.0;
        }
        let d = self.shape.sd(p);
        match self.coverage {
            Coverage::Fill => {
                if d < 0.0 {
                    1.0
                } else {
                    0.0
                }
            }
            Coverage::Glow { radius } => {
                if d <= 0.0 {
                    1.0
                } else if d >= radius {
                    0.0
                } else {
                    let t = 1.0 - d / radius;
                    t * t
                }
            }
        }
    }
}

/// Composites all layers at one sample point; returns premultiplied RGBA.
fn composite(layers: &[Layer], p: P2) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    for layer in layers {
        let coverage = layer.alpha_at(p);
        if coverage <= 0.0 {
            continue;
        }
        let c = layer.paint.at(p);
        let a = coverage * c.a;
        let k = 1.0 - a;
        out = [c.r * a + out[0] * k, c.g * a + out[1] * k, c.b * a + out[2] * k, a + out[3] * k];
    }
    out
}

/// Straight-alpha RGBA8 image, rows top to bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Image {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Image {
    fn new(width: u32, height: u32) -> Image {
        Image { width, height, rgba: vec![0; width as usize * height as usize * 4] }
    }

    fn index(&self, x: u32, y: u32) -> usize {
        (y as usize * self.width as usize + x as usize) * 4
    }

    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = self.index(x, y);
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2], self.rgba[i + 3]]
    }

    fn set_pixel(&mut self, x: u32, y: u32, px: [u8; 4]) {
        let i = self.index(x, y);
        self.rgba[i..i + 4].copy_from_slice(&px);
    }

    fn fill(&mut self, px: [u8; 4]) {
        for (i, b) in self.rgba.iter_mut().enumerate() {
            *b = px[i % 4];
        }
    }

    /// Draws `src` scaled by an integer `zoom` (nearest neighbour) at (`x0`, `y0`), alpha-blended
    /// over the existing (opaque) pixels.
    fn blit(&mut self, src: &Image, x0: u32, y0: u32, zoom: u32) {
        for y in 0..src.height * zoom {
            for x in 0..src.width * zoom {
                let (dx, dy) = (x0 + x, y0 + y);
                if dx >= self.width || dy >= self.height {
                    continue;
                }
                let s = src.pixel(x / zoom, y / zoom);
                let d = self.pixel(dx, dy);
                let a = u32::from(s[3]);
                let mix = |s: u8, d: u8| ((u32::from(s) * a + u32::from(d) * (255 - a) + 127) / 255) as u8;
                self.set_pixel(dx, dy, [mix(s[0], d[0]), mix(s[1], d[1]), mix(s[2], d[2]), 255]);
            }
        }
    }
}

/// Converts an averaged premultiplied sample to straight RGBA8.
fn to_rgba8(premul: [f32; 4]) -> [u8; 4] {
    let a = premul[3].clamp(0.0, 1.0);
    if a < 0.5 / 255.0 {
        return [0, 0, 0, 0];
    }
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [q(premul[0] / a), q(premul[1] / a), q(premul[2] / a), q(a)]
}

/// Rasterizes `layers` into a `size` x `size` image with `SUPERSAMPLE`² samples per pixel.
fn render(size: u32, layers: &[Layer]) -> Image {
    let mut img = Image::new(size, size);
    let n = SUPERSAMPLE;
    let step = 1.0 / n as f32;
    let norm = 1.0 / (n * n) as f32;
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0.0f32; 4];
            for sy in 0..n {
                for sx in 0..n {
                    let p = p2(x as f32 + (sx as f32 + 0.5) * step, y as f32 + (sy as f32 + 0.5) * step);
                    for (a, v) in acc.iter_mut().zip(composite(layers, p)) {
                        *a += v;
                    }
                }
            }
            img.set_pixel(x, y, to_rgba8(acc.map(|v| v * norm)));
        }
    }
    img
}

// ---------------------------------------------------------------------------------------------
// The logo.
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Variant {
    /// Service running: blue shield, open eye with an amber iris.
    Normal,
    /// Service stopped: grey shield, closed eye.
    Stopped,
}

/// Logo geometry for one frame size, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Geom {
    size: f32,
    /// Shield: left and right edge, top edge, end of the straight sides and the bottom tip.
    left: f32,
    right: f32,
    top: f32,
    shoulder: f32,
    tip: f32,
    /// Radius of the two top corners of the shield.
    corner: f32,
    /// Radius that rounds off the bottom tip of the shield.
    tip_radius: f32,
    /// Centre of the eye.
    eye: P2,
    /// Width and height of the almond-shaped eye.
    eye_w: f32,
    eye_h: f32,
    /// Iris and pupil radius.
    iris_r: f32,
    pupil_r: f32,
    /// Half thickness of the closed-eye stroke (stopped variant).
    lid_hw: f32,
}

/// Master design on a 256 px grid; 40, 48 px and the large frames are scaled from it, the
/// 16–32 px frames have hand-hinted entries in [`Geom::for_size`].
const MASTER: Geom = Geom {
    size: 256.0,
    left: 26.0,
    right: 230.0,
    top: 10.0,
    shoulder: 100.0,
    tip: 250.0,
    corner: 46.0,
    tip_radius: 18.0,
    eye: p2(128.0, 112.0),
    eye_w: 160.0,
    eye_h: 94.0,
    iris_r: 41.0,
    pupil_r: 18.0,
    lid_hw: 9.0,
};

impl Geom {
    fn for_size(size: u32) -> Geom {
        let s = size as f32;
        // [left, right, top, shoulder, tip], corner, tip radius, eye centre,
        // [eye width, eye height, iris, pupil, lid half thickness].
        let hinted = |x: [f32; 5], corner, tip_radius, eye: (f32, f32), e: [f32; 5]| Geom {
            size: s,
            left: x[0],
            right: x[1],
            top: x[2],
            shoulder: x[3],
            tip: x[4],
            corner,
            tip_radius,
            eye: p2(eye.0, eye.1),
            eye_w: e[0],
            eye_h: e[1],
            iris_r: e[2],
            pupil_r: e[3],
            lid_hw: e[4],
        };
        match size {
            16 => hinted([1.0, 15.0, 0.0, 6.0, 16.0], 2.5, 1.0, (8.0, 7.0), [12.6, 7.0, 2.6, 1.15, 1.0]),
            20 => hinted([1.0, 19.0, 0.0, 8.0, 20.0], 3.5, 1.3, (10.0, 9.0), [15.6, 9.0, 3.3, 1.45, 1.0]),
            24 => hinted([2.0, 22.0, 1.0, 9.0, 24.0], 4.0, 1.6, (12.0, 10.5), [17.4, 10.0, 3.6, 1.6, 1.15]),
            32 => hinted([2.0, 30.0, 1.0, 12.0, 32.0], 5.5, 2.2, (16.0, 14.0), [23.0, 13.0, 5.0, 2.1, 1.35]),
            _ => Self::scaled(size),
        }
    }

    fn scaled(size: u32) -> Geom {
        let k = size as f32 / MASTER.size;
        // Shield edges land on whole pixels up to 48 px, so its silhouette stays crisp.
        let snap = |v: f32| if size <= 48 { (v * k).round() } else { v * k };
        Geom {
            size: size as f32,
            left: snap(MASTER.left),
            right: snap(MASTER.right),
            top: snap(MASTER.top),
            shoulder: snap(MASTER.shoulder),
            tip: snap(MASTER.tip),
            corner: MASTER.corner * k,
            tip_radius: MASTER.tip_radius * k,
            eye: MASTER.eye * k,
            eye_w: MASTER.eye_w * k,
            eye_h: MASTER.eye_h * k,
            iris_r: MASTER.iris_r * k,
            pupil_r: MASTER.pupil_r * k,
            lid_hw: (MASTER.lid_hw * k).max(1.0),
        }
    }

    /// Heater shield: straight sides up to the shoulder, then two circular arcs (centred on the
    /// shoulder line) that meet in a rounded tip.
    fn shield(&self) -> Shape {
        let (l, r) = (self.left, self.right);
        let w = r - l;
        let cx = (l + r) * 0.5;
        let depth = self.tip - self.shoulder;
        // Radius of the side arcs: each touches its side edge at the shoulder and passes through
        // the tip. `depth >= w / 2` keeps the bottom pointed.
        let rad = (depth * depth + w * w * 0.25) / w;
        let e = rad - w * 0.5;
        // Circle of radius `tip_radius` tangent to both arcs, and the height of the tangent points.
        let rt = self.tip_radius;
        let yc = self.shoulder + ((rad - rt).powi(2) - e * e).max(0.0).sqrt();
        let y_tangent = self.shoulder + (yc - self.shoulder) * rad / (rad - rt);
        let upper = Shape::RoundRect { x0: l, y0: self.top, x1: r, y1: self.shoulder + self.corner, r: self.corner };
        let lower = Shape::Intersect(vec![
            Shape::circle(p2(l + rad, self.shoulder), rad),
            Shape::circle(p2(r - rad, self.shoulder), rad),
            // Starts well above the shoulder (inside `upper`), so inward offsets of the union stay
            // smooth where the straight sides turn into the arcs.
            Shape::rect(l - 1.0, self.top + self.corner, r + 1.0, y_tangent),
        ]);
        Shape::Union(vec![upper, lower, Shape::circle(p2(cx, yc), rt)])
    }

    /// Almond-shaped eye: the lens where two equal circles overlap.
    fn almond(&self) -> Shape {
        let (w, h) = (self.eye_w, self.eye_h);
        let rho = (w * w / (2.0 * h) + h * 0.5) * 0.5;
        let k = rho - h * 0.5;
        Shape::Intersect(vec![Shape::circle(self.eye + p2(0.0, k), rho), Shape::circle(self.eye - p2(0.0, k), rho)])
    }

    /// Closed eye of the stopped variant: a lid line sagging downwards, plus lashes from 20 px up.
    fn closed_eye(&self) -> Shape {
        let half_chord = self.eye_w * 0.43;
        let sag = self.eye_h * 0.34;
        let rho = (half_chord * half_chord + sag * sag) / (2.0 * sag);
        let lowest = self.eye.y + sag * 0.5;
        let c = p2(self.eye.x, lowest - rho);
        let half = (half_chord / rho).asin();
        let down = PI * 0.5;
        let hw = self.lid_hw;
        let mut parts = vec![Shape::Arc { c, r: rho, hw, a0: down - half, a1: down + half }];
        if self.size >= 20.0 {
            let len = (self.eye_h * 0.26).max(2.0);
            for t in [-0.62f32, 0.0, 0.62] {
                let a = down + t * half;
                let dir = p2(a.cos(), a.sin());
                parts.push(Shape::Segment { a: c + dir * rho, b: c + dir * (rho + len), hw: hw * 0.85 });
            }
        }
        Shape::Union(parts)
    }

    /// Small white highlight on the iris (32 px and up).
    fn catchlight(&self) -> Option<Shape> {
        (self.size >= 32.0).then(|| {
            let off = self.iris_r * 0.38;
            Shape::circle(self.eye + p2(off, -off), (self.iris_r * 0.24).max(0.9))
        })
    }
}

struct Palette {
    shield_light: Rgba,
    shield_dark: Rgba,
    gloss: Rgba,
    edge: Rgba,
    inset_line: Rgba,
    /// Eye colour under the upper lid (large frames) and elsewhere.
    eye_shade: Rgba,
    eye: Rgba,
    eye_glow: Rgba,
}

const NORMAL_PALETTE: Palette = Palette {
    shield_light: rgb(0x4C8EFF),
    shield_dark: rgb(0x2639C7),
    gloss: rgba(0xFFFFFF, 0.20),
    edge: rgba(0xA9C8FF, 0.55),
    inset_line: rgba(0xFFFFFF, 0.22),
    eye_shade: rgb(0xC9D8F6),
    eye: rgb(0xFFFFFF),
    eye_glow: rgba(0x9EC2FF, 0.55),
};

const STOPPED_PALETTE: Palette = Palette {
    shield_light: rgb(0x9097A1),
    shield_dark: rgb(0x4F555F),
    gloss: rgba(0xFFFFFF, 0.16),
    edge: rgba(0xD5D9DF, 0.50),
    inset_line: rgba(0xFFFFFF, 0.20),
    eye_shade: rgb(0xE6E8EC),
    eye: rgb(0xFFFFFF),
    eye_glow: rgba(0x000000, 0.0),
};

const IRIS_TOP: Rgba = rgb(0xE97800);
const IRIS_BOTTOM: Rgba = rgb(0xFFCB45);
const IRIS_RING: Rgba = rgba(0xB4530A, 0.85);
const PUPIL: Rgba = rgb(0x0B1638);
const CATCHLIGHT: Rgba = rgba(0xFFFFFF, 0.95);

/// All layers of one frame, back to front.
fn logo_layers(size: u32, variant: Variant) -> Vec<Layer> {
    let g = Geom::for_size(size);
    let pal = match variant {
        Variant::Normal => &NORMAL_PALETTE,
        Variant::Stopped => &STOPPED_PALETTE,
    };
    let s = g.size;
    let shield = g.shield();
    let body =
        Paint::Linear { from: p2(g.left, g.top), to: p2(g.right, g.tip), c0: pal.shield_light, c1: pal.shield_dark };
    let mut layers = vec![Layer::fill(shield.clone(), body)];

    // Soft light from the top left, and a thin light edge that keeps the silhouette readable on a
    // dark taskbar.
    let gloss = Paint::Radial {
        center: p2(g.left + (g.right - g.left) * 0.2, g.top),
        radius: s * 0.95,
        c0: pal.gloss,
        c1: pal.gloss.with_alpha(0.0),
    };
    layers.push(Layer::fill(shield.clone(), gloss));
    let edge_w = (s / 64.0).max(1.0);
    let edge = Shape::subtract(shield.clone(), Shape::offset(shield.clone(), -edge_w));
    layers.push(Layer::fill(edge, Paint::vertical(g.top, g.tip, pal.edge, pal.edge.with_alpha(pal.edge.a * 0.25))));
    if size >= 48 {
        // Engraved inner outline, as on a badge.
        let inset = s * 0.055;
        let line = (s / 96.0).max(1.0);
        let ring = Shape::subtract(Shape::offset(shield.clone(), -inset), Shape::offset(shield.clone(), -inset - line));
        let fade = pal.inset_line.with_alpha(pal.inset_line.a * 0.3);
        layers.push(Layer::fill(ring, Paint::vertical(g.top, g.tip, pal.inset_line, fade)));
    }

    if size >= 48 {
        // Right half a shade darker: a faceted, slightly three-dimensional shield.
        let cx = (g.left + g.right) * 0.5;
        let right_half = Shape::Intersect(vec![shield.clone(), Shape::rect(cx, 0.0, s, s)]);
        layers.push(Layer::fill(right_half, Paint::Solid(rgba(0x000000, 0.07))));
    }

    let eye_paint = if size >= 48 {
        Paint::vertical(g.eye.y - g.eye_h * 0.5, g.eye.y - g.eye_h * 0.1, pal.eye_shade, pal.eye)
    } else {
        Paint::Solid(pal.eye)
    };
    match variant {
        Variant::Normal => {
            let almond = g.almond();
            if size >= 64 {
                layers.push(Layer::glow(
                    almond.clone(),
                    pal.eye_glow,
                    s * 0.07,
                    Shape::offset(shield.clone(), -s * 0.03),
                ));
            }
            layers.push(Layer::fill(almond.clone(), eye_paint));
            let iris = Shape::circle(g.eye, g.iris_r);
            let iris_paint = Paint::vertical(g.eye.y - g.iris_r, g.eye.y + g.iris_r, IRIS_TOP, IRIS_BOTTOM);
            layers.push(Layer::fill(iris.clone(), iris_paint).clipped(almond.clone()));
            if size >= 48 {
                let ring = Shape::subtract(iris, Shape::circle(g.eye, g.iris_r - s / 96.0 * 1.5));
                layers.push(Layer::fill(ring, Paint::Solid(IRIS_RING)).clipped(almond.clone()));
            }
            layers.push(Layer::fill(Shape::circle(g.eye, g.pupil_r), Paint::Solid(PUPIL)).clipped(almond));
            if let Some(light) = g.catchlight() {
                layers.push(Layer::fill(light, Paint::Solid(CATCHLIGHT)));
            }
        }
        Variant::Stopped => layers.push(Layer::fill(g.closed_eye(), eye_paint)),
    }
    layers
}

// ---------------------------------------------------------------------------------------------
// Contact sheet.
// ---------------------------------------------------------------------------------------------

const SHEET_ZOOMED: [u32; 4] = [16, 20, 24, 32];
const SHEET_ZOOM: u32 = 8;
const SHEET_PAD: u32 = 16;
/// Windows 11 dark / light taskbar colours.
const SHEET_BACKGROUNDS: [[u8; 4]; 2] = [[0x1C, 0x1C, 0x1C, 0xFF], [0xF3, 0xF3, 0xF3, 0xFF]];

/// One band per taskbar colour: the 16/20/24/32 px frames (normal, then stopped) at 8x zoom, and
/// below them every frame of both icons at 1:1.
fn contact_sheet(normal: &[Image], off: &[Image]) -> AppResult<Image> {
    let zoom_w: u32 = SHEET_ZOOMED.iter().map(|s| s * SHEET_ZOOM + SHEET_PAD).sum::<u32>() * 2;
    let strip_w: u32 = normal.iter().chain(off).map(|i| i.width + SHEET_PAD).sum();
    let width = SHEET_PAD + zoom_w.max(strip_w);
    let zoom_row = 32 * SHEET_ZOOM + 2 * SHEET_PAD;
    let strip_h = normal.iter().chain(off).map(|i| i.height).max().unwrap_or(0);
    let band_h = zoom_row + strip_h + SHEET_PAD;
    let mut sheet = Image::new(width, band_h * 2);
    for (row, bg) in SHEET_BACKGROUNDS.iter().enumerate() {
        let y0 = row as u32 * band_h;
        let mut band = Image::new(width, band_h);
        band.fill(*bg);
        sheet.blit(&band, 0, y0, 1);
        let mut x = SHEET_PAD;
        for set in [normal, off] {
            for size in SHEET_ZOOMED {
                sheet.blit(find(set, size)?, x, y0 + SHEET_PAD, SHEET_ZOOM);
                x += size * SHEET_ZOOM + SHEET_PAD;
            }
        }
        // 1:1 strip, bottom aligned.
        let mut x = SHEET_PAD;
        let base = y0 + zoom_row + strip_h;
        for img in normal.iter().chain(off) {
            sheet.blit(img, x, base - img.height, 1);
            x += img.width + SHEET_PAD;
        }
    }
    Ok(sheet)
}

// ---------------------------------------------------------------------------------------------
// PNG / zlib / DIB / ICO encoding.
// ---------------------------------------------------------------------------------------------

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
};

/// CRC-32 (ISO-HDLC) as used by PNG chunks.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for part in parts {
        for &b in *part {
            c = CRC_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
        }
    }
    c ^ 0xFFFF_FFFF
}

/// Adler-32 checksum (zlib trailer).
fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let (mut a, mut b) = (1u32, 0u32);
    // 5552 is the largest block for which `b` cannot overflow before the modulo.
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += u32::from(x);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

/// zlib stream (RFC 1950): header, raw DEFLATE from miniz_oxide, Adler-32 trailer.
fn zlib_compress(data: &[u8]) -> Vec<u8> {
    // CMF 0x78: deflate, 32 KiB window. FLG 0xDA: maximum compression, no dictionary,
    // (0x78 * 256 + 0xDA) % 31 == 0.
    let mut out = vec![0x78, 0xDA];
    out.extend_from_slice(&miniz_oxide::deflate::compress_to_vec(data, 10));
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let (pa, pb, pc) = ((p - i16::from(a)).abs(), (p - i16::from(b)).abs(), (p - i16::from(c)).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Applies PNG filter `kind` (0 None, 1 Sub, 2 Up, 3 Average, 4 Paeth) to one row.
fn filter_row(kind: u8, row: &[u8], prev: &[u8], bpp: usize, out: &mut Vec<u8>) {
    out.clear();
    for (i, (&x, &b)) in row.iter().zip(prev).enumerate() {
        let a = if i >= bpp { row[i - bpp] } else { 0 };
        let c = if i >= bpp { prev[i - bpp] } else { 0 };
        let predicted = match kind {
            0 => 0,
            1 => a,
            2 => b,
            3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
            _ => paeth(a, b, c),
        };
        out.push(x.wrapping_sub(predicted));
    }
}

/// Encodes an RGBA8 image as PNG (colour type 6, adaptive per-row filters).
fn encode_png(img: &Image) -> Vec<u8> {
    const BPP: usize = 4;
    let stride = img.width as usize * BPP;
    let mut raw = Vec::with_capacity((stride + 1) * img.height as usize);
    let mut prev = vec![0u8; stride];
    let mut candidate = Vec::with_capacity(stride);
    let mut best = Vec::with_capacity(stride);
    for row in img.rgba.chunks_exact(stride.max(1)) {
        let mut best_kind = 0;
        let mut best_score = u64::MAX;
        for kind in 0..=4u8 {
            filter_row(kind, row, &prev, BPP, &mut candidate);
            // Minimum sum of absolute differences heuristic (libpng's default).
            let score: u64 = candidate.iter().map(|&v| u64::from((v as i8).unsigned_abs())).sum();
            if score < best_score {
                best_score = score;
                best_kind = kind;
                std::mem::swap(&mut best, &mut candidate);
            }
        }
        raw.push(best_kind);
        raw.extend_from_slice(&best);
        prev.copy_from_slice(row);
    }

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&img.width.to_be_bytes());
    ihdr.extend_from_slice(&img.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8 bit, RGBA, deflate, adaptive filtering, no interlace

    let mut png = PNG_SIGNATURE.to_vec();
    write_chunk(&mut png, b"IHDR", &ihdr);
    write_chunk(&mut png, b"IDAT", &zlib_compress(&raw));
    write_chunk(&mut png, b"IEND", &[]);
    png
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    // Chunks here are far below 2 GiB; the cast cannot truncate.
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

/// `BITMAPINFOHEADER.biSize`. A DIB icon frame starts with it, which is how `res::parse_ico` in
/// `build.rs` tells it from a PNG frame.
const BITMAPINFOHEADER_LEN: u32 = 40;
/// `BITMAPINFOHEADER.biCompression` for uncompressed pixels.
const BI_RGB: u32 = 0;

/// Bytes per row of the 1-bit AND mask: one bit per pixel, rows padded to a DWORD.
fn and_mask_stride(width: u32) -> usize {
    (width as usize).div_ceil(32) * 4
}

/// Encodes an RGBA8 image as an icon DIB: a `BITMAPINFOHEADER` (32 bpp, `BI_RGB`, `biHeight`
/// twice the image height because the AND mask follows the colour rows), the colour (XOR) bitmap
/// as bottom-up BGRA rows with straight alpha, then the AND mask, also bottom-up, MSB = leftmost
/// pixel. A mask bit is set exactly where alpha is 0: user32 ignores the mask when it draws an icon
/// with an alpha channel, but it is what the icon handle carries, and this is the mask user32
/// builds itself when it loads the same pixels from a PNG frame (measured with
/// `CreateIconFromResourceEx` + `GetIconInfo`), so code that draws through the mask sees no change.
fn encode_dib(img: &Image) -> Vec<u8> {
    let stride = img.width as usize * 4;
    let mask_stride = and_mask_stride(img.width);
    let pixels_len = stride * img.height as usize + mask_stride * img.height as usize;
    let mut out = Vec::with_capacity(BITMAPINFOHEADER_LEN as usize + pixels_len);
    // Frames are at most 256 px (checked by `encode_ico`), so none of these casts can truncate.
    out.extend_from_slice(&BITMAPINFOHEADER_LEN.to_le_bytes()); // biSize
    out.extend_from_slice(&(img.width as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&(2 * img.height as i32).to_le_bytes()); // biHeight: XOR + AND bitmap
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&BI_RGB.to_le_bytes()); // biCompression
    out.extend_from_slice(&(pixels_len as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&[0; 16]); // biXPelsPerMeter, biYPelsPerMeter, biClrUsed, biClrImportant
    let rows_bottom_up = || img.rgba.chunks_exact(stride.max(1)).rev();
    for row in rows_bottom_up() {
        for &[r, g, b, a] in row.as_chunks::<4>().0 {
            out.extend_from_slice(&[b, g, r, a]);
        }
    }
    for row in rows_bottom_up() {
        let mut mask = vec![0u8; mask_stride];
        for (x, &[.., alpha]) in row.as_chunks::<4>().0.iter().enumerate() {
            if alpha == 0 {
                mask[x / 8] |= 0x80 >> (x % 8);
            }
        }
        out.extend_from_slice(&mask);
    }
    out
}

/// One frame's image data: an uncompressed DIB up to [`DIB_MAX_SIZE`], PNG above (module docs).
fn encode_frame(img: &Image) -> Vec<u8> {
    if img.width <= DIB_MAX_SIZE { encode_dib(img) } else { encode_png(img) }
}

/// Builds an `.ico` file: DIB frames up to [`DIB_MAX_SIZE`], PNG frames above it (Windows Vista
/// and later read both kinds from one file).
fn encode_ico(frames: &[Image]) -> AppResult<Vec<u8>> {
    let count = u16::try_from(frames.len()).map_err(|_| "too many icon frames")?;
    if let Some(img) = frames.iter().find(|i| i.width != i.height || i.width == 0 || i.width > 256) {
        return Err(format!("invalid icon frame {}x{}", img.width, img.height).into());
    }
    let encoded: Vec<Vec<u8>> = frames.iter().map(encode_frame).collect();
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&count.to_le_bytes());
    let mut offset = 6 + 16 * frames.len();
    for (img, data) in frames.iter().zip(&encoded) {
        let dim = if img.width == 256 { 0 } else { img.width as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0]); // width, height, palette size, reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&u32::try_from(data.len())?.to_le_bytes());
        out.extend_from_slice(&u32::try_from(offset)?.to_le_bytes());
        offset += data.len();
    }
    for data in &encoded {
        out.extend_from_slice(data);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Tests.
// ---------------------------------------------------------------------------------------------

/// The `.res` writer of `build.rs`, so the generated icons are checked against the code that embeds
/// them.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../build.rs"]
mod build_script;

#[cfg(test)]
mod tests {
    use super::*;

    /// Decodes a PNG produced by [`encode_png`] (verifies CRCs, zlib and all filter types).
    fn decode_png(png: &[u8]) -> Image {
        assert_eq!(&png[..8], &PNG_SIGNATURE);
        let mut pos = 8;
        let (mut width, mut height) = (0, 0);
        let mut idat = Vec::new();
        let mut kinds = Vec::new();
        while pos < png.len() {
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let kind = &png[pos + 4..pos + 8];
            let data = &png[pos + 8..pos + 8 + len];
            let crc = u32::from_be_bytes(png[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            assert_eq!(crc, crc32(&[kind, data]), "bad CRC");
            kinds.push(kind.to_vec());
            match kind {
                b"IHDR" => {
                    width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                    height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                    assert_eq!(&data[8..], &[8, 6, 0, 0, 0]);
                }
                b"IDAT" => idat.extend_from_slice(data),
                _ => {}
            }
            pos += 12 + len;
        }
        assert_eq!(kinds.first().map(Vec::as_slice), Some(&b"IHDR"[..]));
        assert_eq!(kinds.last().map(Vec::as_slice), Some(&b"IEND"[..]));
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&idat).unwrap();
        let stride = width as usize * 4;
        assert_eq!(raw.len(), (stride + 1) * height as usize);
        let mut img = Image::new(width, height);
        let mut prev = vec![0u8; stride];
        for (y, line) in raw.chunks_exact(stride + 1).enumerate() {
            let kind = line[0];
            let mut cur = vec![0u8; stride];
            for i in 0..stride {
                let a = if i >= 4 { cur[i - 4] } else { 0 };
                let b = prev[i];
                let c = if i >= 4 { prev[i - 4] } else { 0 };
                let predicted = match kind {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                    4 => paeth(a, b, c),
                    other => panic!("bad filter {other}"),
                };
                cur[i] = line[1 + i].wrapping_add(predicted);
            }
            img.rgba[y * stride..(y + 1) * stride].copy_from_slice(&cur);
            prev = cur;
        }
        img
    }

    /// Decodes a DIB produced by [`encode_dib`]; checks every header field, the exact length, the
    /// AND mask (set exactly where alpha is 0, padding bits clear) and returns the pixels.
    fn decode_dib(dib: &[u8]) -> Image {
        let u32_at = |at: usize| u32::from_le_bytes(dib[at..at + 4].try_into().unwrap());
        let u16_at = |at: usize| u16::from_le_bytes(dib[at..at + 2].try_into().unwrap());
        assert_eq!(u32_at(0), BITMAPINFOHEADER_LEN, "biSize");
        let (width, double_height) = (u32_at(4), u32_at(8));
        assert_eq!(double_height % 2, 0, "biHeight must cover the XOR and the AND bitmap");
        let height = double_height / 2;
        assert_eq!((u16_at(12), u16_at(14), u32_at(16)), (1, 32, BI_RGB), "planes, bpp, compression");
        let stride = width as usize * 4;
        let mask_stride = and_mask_stride(width);
        let (xor_len, and_len) = (stride * height as usize, mask_stride * height as usize);
        assert_eq!(u32_at(20) as usize, xor_len + and_len, "biSizeImage");
        assert!(dib[24..40].iter().all(|&b| b == 0), "resolution and colour table fields must be 0");
        assert_eq!(dib.len(), 40 + xor_len + and_len, "DIB length");
        let (xor, and) = dib[40..].split_at(xor_len);
        let mut img = Image::new(width, height);
        for y in 0..height {
            // Bottom-up: the first stored row is the bottom one.
            let (src, mask) = ((height - 1 - y) as usize * stride, (height - 1 - y) as usize * mask_stride);
            for x in 0..width {
                let i = src + x as usize * 4;
                let px = [xor[i + 2], xor[i + 1], xor[i], xor[i + 3]];
                let bit = and[mask + x as usize / 8] & (0x80 >> (x % 8)) != 0;
                assert_eq!(bit, px[3] == 0, "AND mask bit at ({x}, {y}) for alpha {}", px[3]);
                img.set_pixel(x, y, px);
            }
            for x in width as usize..mask_stride * 8 {
                assert_eq!(and[mask + x / 8] & (0x80 >> (x % 8)), 0, "AND mask padding bit {x} in row {y}");
            }
        }
        img
    }

    /// Decodes one icon frame, PNG or DIB; frames up to [`DIB_MAX_SIZE`] must be DIBs, larger
    /// ones PNG.
    fn decode_frame(data: &[u8], size: u32) -> Image {
        let img = if size <= DIB_MAX_SIZE {
            assert!(!data.starts_with(&PNG_SIGNATURE), "{size} px frame must be a DIB, not PNG");
            decode_dib(data)
        } else {
            assert!(data.starts_with(&PNG_SIGNATURE), "{size} px frame must be PNG");
            decode_png(data)
        };
        assert_eq!((img.width, img.height), (size, size));
        img
    }

    fn noisy_image(w: u32, h: u32) -> Image {
        let mut img = Image::new(w, h);
        let mut state = 0x1234_5678u32;
        for (i, b) in img.rgba.iter_mut().enumerate() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            // Mix smooth gradients (filters 1–4 win) with noise (filter 0 wins).
            *b = if i % 7 == 0 { (state >> 24) as u8 } else { (i / 4 % 97) as u8 };
        }
        img
    }

    #[test]
    fn checksums_match_reference_values() {
        assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
        assert_eq!(crc32(&[b"IEND"]), 0xAE42_6082);
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        assert_eq!(adler32(&[]), 1);
        let big = vec![0xFFu8; 100_000];
        let (mut a, mut b) = (1u64, 0u64);
        for &x in &big {
            a = (a + u64::from(x)) % 65_521;
            b = (b + a) % 65_521;
        }
        assert_eq!(u64::from(adler32(&big)), (b << 16) | a);
    }

    #[test]
    fn zlib_stream_round_trips() {
        let data: Vec<u8> = (0..50_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let z = zlib_compress(&data);
        assert_eq!(((u16::from(z[0]) << 8) | u16::from(z[1])) % 31, 0);
        assert_eq!(miniz_oxide::inflate::decompress_to_vec_zlib(&z).unwrap(), data);
        assert_eq!(miniz_oxide::inflate::decompress_to_vec_zlib(&zlib_compress(&[])).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn png_round_trips() {
        for (w, h) in [(1, 1), (3, 5), (16, 16), (37, 11)] {
            let img = noisy_image(w, h);
            assert_eq!(decode_png(&encode_png(&img)), img);
        }
        let logo = render(24, &logo_layers(24, Variant::Normal));
        assert_eq!(decode_png(&encode_png(&logo)), logo);
    }

    #[test]
    fn dib_round_trips() {
        // Widths below, at and above one mask DWORD (32 px), and every DIB size of the icons.
        for (w, h) in [(1, 1), (3, 5), (16, 16), (20, 20), (24, 24), (32, 32), (33, 7), (40, 40), (48, 48)] {
            let img = noisy_image(w, h);
            assert!(img.rgba.as_chunks::<4>().0.iter().any(|px| px[3] == 0), "{w}x{h}: no transparent pixel to mask");
            assert_eq!(decode_dib(&encode_dib(&img)), img, "{w}x{h}");
        }
        let logo = render(20, &logo_layers(20, Variant::Stopped));
        assert_eq!(decode_dib(&encode_dib(&logo)), logo);
    }

    #[test]
    fn dib_layout_is_bottom_up_bgra_with_alpha_mask() {
        // Top row: opaque red, fully transparent; bottom row: half-transparent blue, opaque white.
        let mut img = Image::new(2, 2);
        img.set_pixel(0, 0, [255, 0, 0, 255]);
        img.set_pixel(1, 0, [0, 0, 0, 0]);
        img.set_pixel(0, 1, [0, 0, 255, 128]);
        img.set_pixel(1, 1, [255, 255, 255, 255]);
        let dib = encode_dib(&img);
        assert_eq!(&dib[..16], &[40, 0, 0, 0, 2, 0, 0, 0, 4, 0, 0, 0, 1, 0, 32, 0]);
        assert_eq!(&dib[16..24], &[0, 0, 0, 0, 24, 0, 0, 0]); // BI_RGB, 16 colour + 8 mask bytes
        assert_eq!(&dib[40..48], &[255, 0, 0, 128, 255, 255, 255, 255], "bottom row first, as BGRA");
        assert_eq!(&dib[48..56], &[0, 0, 255, 255, 0, 0, 0, 0], "then the top row");
        assert_eq!(&dib[56..], &[0, 0, 0, 0, 0b0100_0000, 0, 0, 0], "mask: bottom row opaque, top right clear");
        // Mask rows are DWORD padded: 1 to 32 px take 4 bytes per row, 33 to 64 px take 8.
        assert_eq!((and_mask_stride(1), and_mask_stride(32), and_mask_stride(33), and_mask_stride(48)), (4, 4, 8, 8));
        assert_eq!(encode_dib(&Image::new(20, 20)).len(), 40 + 20 * 20 * 4 + 20 * 4);
    }

    #[test]
    fn paeth_matches_spec() {
        assert_eq!(paeth(10, 20, 10), 20);
        assert_eq!(paeth(20, 10, 10), 20);
        assert_eq!(paeth(10, 10, 20), 10);
        assert_eq!(paeth(0, 0, 0), 0);
    }

    #[test]
    fn signed_distances() {
        let c = Shape::circle(p2(10.0, 10.0), 5.0);
        assert!((c.sd(p2(10.0, 10.0)) + 5.0).abs() < 1e-5);
        assert!((c.sd(p2(18.0, 10.0)) - 3.0).abs() < 1e-5);
        let r = Shape::RoundRect { x0: 0.0, y0: 0.0, x1: 10.0, y1: 10.0, r: 2.0 };
        assert!(r.sd(p2(5.0, 5.0)) < 0.0);
        assert!(r.sd(p2(0.2, 0.2)) > 0.0, "rounded corner must be outside");
        assert!((r.sd(p2(5.0, 12.0)) - 2.0).abs() < 1e-5);

        let arc = Shape::Arc { c: p2(0.0, 0.0), r: 10.0, hw: 1.0, a0: -0.5, a1: 0.5 };
        assert!(arc.sd(p2(10.0, 0.0)) < 0.0);
        assert!(arc.sd(p2(-10.0, 0.0)) > 5.0, "opposite side is outside the sweep");
        assert!(arc.sd(p2(0.0, 0.0)) > 0.0);
        let ring = Shape::subtract(c.clone(), Shape::offset(c.clone(), -1.0));
        assert!(ring.sd(p2(10.0, 10.0)) > 0.0);
        assert!(ring.sd(p2(14.5, 10.0)) < 0.0);

        let seg = Shape::Segment { a: p2(0.0, 0.0), b: p2(10.0, 0.0), hw: 1.0 };
        assert!((seg.sd(p2(5.0, 3.0)) - 2.0).abs() < 1e-5);
        assert!((seg.sd(p2(13.0, 4.0)) - 4.0).abs() < 1e-5, "round cap");
        assert!(seg.sd(p2(5.0, 0.5)) < 0.0);
        let lens = Shape::Intersect(vec![c, Shape::circle(p2(16.0, 10.0), 5.0)]);
        assert!(lens.sd(p2(13.0, 10.0)) < 0.0);
        assert!(lens.sd(p2(8.0, 10.0)) > 0.0 && lens.sd(p2(19.0, 10.0)) > 0.0);
    }

    #[test]
    fn wrap_angle_range() {
        for a in [-7.0f32, -PI, -1.0, 0.0, 1.0, PI, 4.0, 9.5] {
            let w = wrap_angle(a);
            assert!(w > -PI - 1e-5 && w <= PI + 1e-5, "{a} -> {w}");
            let turns = (a - w) / (2.0 * PI);
            assert!((turns - turns.round()).abs() < 1e-4, "{a} -> {w}");
        }
    }

    #[test]
    fn rasterizer_coverage_is_exact_on_pixel_edges() {
        let layer = Layer::fill(Shape::rect(1.0, 1.0, 3.0, 2.5), Paint::Solid(rgb(0xFF0000)));
        let img = render(4, &[layer]);
        assert_eq!(img.pixel(0, 0), [0, 0, 0, 0]);
        assert_eq!(img.pixel(1, 1), [255, 0, 0, 255]);
        assert_eq!(img.pixel(2, 1), [255, 0, 0, 255]);
        assert_eq!(img.pixel(1, 2), [255, 0, 0, 128], "half-covered pixel");
        assert_eq!(img.pixel(3, 1), [0, 0, 0, 0]);
    }

    #[test]
    fn compositing_is_source_over() {
        let below = Layer::fill(Shape::rect(0.0, 0.0, 2.0, 2.0), Paint::Solid(rgb(0x0000FF)));
        let above = Layer::fill(Shape::rect(0.0, 0.0, 2.0, 2.0), Paint::Solid(rgba(0xFF0000, 0.5)));
        let img = render(2, &[below, above]);
        assert_eq!(img.pixel(0, 0), [128, 0, 128, 255]);
    }

    #[test]
    fn hinted_geometry_is_on_the_pixel_grid() {
        for size in [16, 20, 24, 32, 40, 48] {
            let g = Geom::for_size(size);
            for v in [g.left, g.right, g.top, g.shoulder, g.tip] {
                assert_eq!(v, v.round(), "{size}px: {v} is not on the pixel grid");
            }
            assert!(g.left >= 0.0 && g.top >= 0.0 && g.right <= g.size && g.tip <= g.size, "{size}px: off frame");
            // The bottom stays pointed (see `Geom::shield`).
            assert!(g.tip - g.shoulder >= (g.right - g.left) * 0.5, "{size}px: shield bottom not pointed");
        }
    }

    #[test]
    fn shield_outline_is_symmetric_and_closed() {
        for size in NORMAL_SIZES {
            let g = Geom::for_size(size);
            let shield = g.shield();
            let cx = (g.left + g.right) * 0.5;
            for (x, y) in [(0.3, 0.2), (0.1, 0.5), (0.2, 0.8), (0.45, 0.95), (0.05, 0.05)] {
                let (dx, py) = (x * g.size * 0.5, y * g.size);
                let (a, b) = (shield.sd(p2(cx - dx, py)), shield.sd(p2(cx + dx, py)));
                assert!((a - b).abs() < 1e-3, "{size}px: asymmetric at ({x}, {y}): {a} vs {b}");
            }
            // Straight sides at the shoulder, a rounded tip near the bottom, nothing below it.
            assert!(shield.sd(p2(g.left + 0.05, g.shoulder)) < 0.0 && shield.sd(p2(g.left - 0.05, g.shoulder)) > 0.0);
            assert!(shield.sd(p2(cx, g.tip - g.tip_radius)) < 0.0, "{size}px: tip missing");
            assert!(shield.sd(p2(cx, g.tip + 0.01)) > 0.0, "{size}px: tip too long");
        }
    }

    #[test]
    fn eye_fits_inside_the_shield() {
        for size in NORMAL_SIZES {
            let g = Geom::for_size(size);
            let inner = Shape::offset(g.shield(), -0.5);
            let (open, closed) = (g.almond(), g.closed_eye());
            // Every sample of the open or the closed eye keeps half a pixel of shield around it.
            let n = size * 4;
            for yi in 0..n {
                for xi in 0..n {
                    let p = p2((xi as f32 + 0.5) / 4.0, (yi as f32 + 0.5) / 4.0);
                    if open.sd(p) < 0.0 || closed.sd(p) < 0.0 {
                        assert!(inner.sd(p) < 0.0, "{size}px: eye touches the shield edge at {p:?}");
                    }
                }
            }
            assert!(g.pupil_r < g.iris_r && g.iris_r * 2.0 <= g.eye_h * 1.2, "{size}px: iris proportions");
        }
    }

    #[test]
    fn rendered_frames_look_sane() {
        for (variant, sizes) in [(Variant::Normal, &NORMAL_SIZES[..]), (Variant::Stopped, &OFF_SIZES[..])] {
            for &size in sizes {
                let img = render(size, &logo_layers(size, variant));
                assert_eq!((img.width, img.height), (size, size));
                for (x, y) in [(0, 0), (size - 1, 0), (0, size - 1), (size - 1, size - 1)] {
                    assert!(img.pixel(x, y)[3] < 128, "{size}px {variant:?}: corner ({x}, {y}) must be clear");
                }
                let g = Geom::for_size(size);
                let at = |x: f32, y: f32| img.pixel(x as u32, y as u32);
                // Shield body between the eye and the tip.
                let body = at(g.eye.x, (g.eye.y + g.eye_h * 0.5 + g.tip) * 0.5);
                assert_eq!(body[3], 255, "{size}px {variant:?}: shield body must be opaque");
                match variant {
                    Variant::Normal => {
                        assert!(body[2] > body[0] + 60, "{size}px: shield must be blue {body:?}");
                        let pupil = at(g.eye.x, g.eye.y);
                        assert!(
                            pupil.iter().take(3).map(|&v| u32::from(v)).sum::<u32>() < 250,
                            "{size}px pupil {pupil:?}"
                        );
                        let white = at(g.eye.x - g.eye_w * 0.36, g.eye.y);
                        assert!(white.iter().take(3).all(|&v| v > 200), "{size}px: eye white {white:?}");
                    }
                    Variant::Stopped => {
                        let grey = |px: &[u8; 4]| px[..3].iter().max().unwrap() - px[..3].iter().min().unwrap() <= 30;
                        assert!(img.rgba.as_chunks::<4>().0.iter().all(grey), "{size}px: stopped icon must be grey");
                        let lid = at(g.eye.x, g.eye.y + g.eye_h * 0.17);
                        assert!(lid[0] > 200 && lid[3] == 255, "{size}px: closed eye {lid:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn ico_container_is_valid_and_embeddable() {
        // Synthetic 64 and 256 px frames keep the test fast; they still exercise the DIB / PNG
        // boundary and the "0 means 256" rule.
        let mut frames: Vec<Image> = [16u32, 48].iter().map(|&s| render(s, &logo_layers(s, Variant::Normal))).collect();
        frames.push(noisy_image(64, 64));
        frames.push(noisy_image(256, 256));
        let ico = encode_ico(&frames).unwrap();
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 4, 0]);
        let parsed = build_script::res::parse_ico(&ico).unwrap();
        assert_eq!(parsed.iter().map(|i| i.width).collect::<Vec<_>>(), vec![16, 48, 64, 0]);
        for (img, frame) in parsed.iter().zip(&frames) {
            assert_eq!((img.height, img.color_count, img.planes, img.bit_count), (img.width, 0, 1, 32));
            assert_eq!(&decode_frame(&img.data, frame.width), frame);
        }
        assert!(encode_ico(&[Image::new(300, 300)]).is_err());
        assert!(encode_ico(&[Image::new(16, 8)]).is_err());
        assert!(encode_ico(&[Image::new(0, 0)]).is_err());
    }

    #[test]
    fn checked_in_assets_embed_cleanly() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        let normal = build_script::res::parse_ico(&fs::read(dir.join("vigil.ico")).unwrap()).unwrap();
        let off = build_script::res::parse_ico(&fs::read(dir.join("vigil-off.ico")).unwrap()).unwrap();
        let dims = |v: &[build_script::res::IconImage]| v.iter().map(|i| i.width).collect::<Vec<_>>();
        assert_eq!(dims(&normal), vec![16, 20, 24, 32, 40, 48, 64, 128, 0]);
        assert_eq!(dims(&off), vec![16, 20, 24, 32, 40, 48]);
        for img in normal.iter().chain(&off) {
            // Small frames must be DIBs (no WIC in the tray), large ones PNG; see the module docs.
            let size = if img.width == 0 { 256 } else { u32::from(img.width) };
            assert_eq!((img.planes, img.bit_count), (1, 32));
            decode_frame(&img.data, size);
        }
        let res = build_script::res::build_res(&[&normal, &off], b"version", b"manifest").unwrap();
        let parsed = build_script::res::parse_res(&res).unwrap();
        assert_eq!(parsed.iter().filter(|r| r.type_id == build_script::res::RT_ICON).count(), 15);
        assert_eq!(parsed.iter().filter(|r| r.type_id == build_script::res::RT_GROUP_ICON).count(), 2);
    }
}

//! Draws egui's output on the CPU.
//!
//! The panel is small and mostly hidden, and drawing it through the graphics card costs far more
//! memory than the rest of the app: the whole GPU driver gets loaded into the process.
//!
//! egui hands over triangles with a color and a texture position per corner. As in its GPU
//! backends, a pixel is `corner color × texture` with premultiplied alpha, blended in sRGB as is.

use std::collections::HashMap;

use egui::epaint::{ClippedPrimitive, ImageData, ImageDelta, Mesh, Primitive, Vertex};
use egui::{Color32, Pos2, TextureId};

struct Texture {
    size: [usize; 2],
    pixels: Vec<Color32>,
}

impl Texture {
    fn at(&self, x: isize, y: isize) -> [f32; 4] {
        let x = x.clamp(0, self.size[0] as isize - 1) as usize;
        let y = y.clamp(0, self.size[1] as isize - 1) as usize;
        self.pixels[y * self.size[0] + x].to_array().map(f32::from)
    }

    /// Bilinear sample, 0 to 255 per channel. `u` and `v` are in texels.
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let (x, y) = (u - 0.5, v - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as isize, y0 as isize);
        let near = |f: f32| !(0.01..=0.99).contains(&f);
        if near(fx) && near(fy) {
            // Glyphs sit on whole pixels: no mixing needed.
            return self.at(x0 + (fx > 0.5) as isize, y0 + (fy > 0.5) as isize);
        }
        let (a, b) = (self.at(x0, y0), self.at(x0 + 1, y0));
        let (c, d) = (self.at(x0, y0 + 1), self.at(x0 + 1, y0 + 1));
        std::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * fx;
            let bottom = c[i] + (d[i] - c[i]) * fx;
            top + (bottom - top) * fy
        })
    }
}

/// The target: rows of `0x00RRGGBB` pixels.
pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub width: usize,
    pub height: usize,
}

#[derive(Default)]
pub struct Raster {
    textures: HashMap<TextureId, Texture>,
}

/// Pixels `x0..x1`, `y0..y1`.
#[derive(Clone, Copy)]
struct Clip {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl Raster {
    pub fn set_texture(&mut self, id: TextureId, delta: &ImageDelta) {
        let ImageData::Color(image) = &delta.image;
        match delta.pos {
            None => {
                self.textures.insert(id, Texture { size: image.resolution(), pixels: image.pixels().to_vec() });
            }
            Some([x, y]) => {
                let Some(t) = self.textures.get_mut(&id) else { return };
                let [w, h] = image.resolution();
                if w == 0 || x + w > t.size[0] || y + h > t.size[1] {
                    return;
                }
                for (row, src) in image.pixels().chunks_exact(w).enumerate() {
                    let at = (y + row) * t.size[0] + x;
                    t.pixels[at..at + w].copy_from_slice(src);
                }
            }
        }
    }

    pub fn free_texture(&mut self, id: TextureId) {
        self.textures.remove(&id);
    }

    pub fn paint(&self, canvas: &mut Canvas, pixels_per_point: f32, primitives: &[ClippedPrimitive]) {
        for p in primitives {
            let Primitive::Mesh(mesh) = &p.primitive else { continue }; // no custom painting here
            let px = |v: f32, max: usize| (v * pixels_per_point).round().clamp(0.0, max as f32) as i32;
            let clip = Clip {
                x0: px(p.clip_rect.min.x, canvas.width),
                y0: px(p.clip_rect.min.y, canvas.height),
                x1: px(p.clip_rect.max.x, canvas.width),
                y1: px(p.clip_rect.max.y, canvas.height),
            };
            self.mesh(canvas, clip, pixels_per_point, mesh);
        }
    }

    fn mesh(&self, canvas: &mut Canvas, clip: Clip, scale: f32, mesh: &Mesh) {
        let Some(texture) = self.textures.get(&mesh.texture_id) else { return };
        for t in mesh.indices.as_chunks::<3>().0 {
            let corner = |i: usize| mesh.vertices.get(t[i] as usize).copied();
            if let (Some(a), Some(b), Some(c)) = (corner(0), corner(1), corner(2)) {
                triangle(canvas, clip, texture, [a, b, c].map(|v| Vertex { pos: v.pos * scale, ..v }));
            }
        }
    }
}

/// `src` (premultiplied, 0 to 255) over the pixel `dst`.
fn blend(dst: &mut u32, src: [f32; 4]) {
    let keep = 1.0 - src[3] / 255.0;
    let channel = |s: f32, shift: u32| {
        let d = (*dst >> shift & 0xFF) as f32;
        ((s + d * keep + 0.5) as u32).min(255) << shift
    };
    *dst = channel(src[0], 16) | channel(src[1], 8) | channel(src[2], 0);
}

/// Where the edge from `a` to `b` crosses the height `y`. The corners are put in a fixed order, so
/// two triangles sharing an edge agree on it exactly: no pixel is left out or drawn twice.
fn crossing(a: Pos2, b: Pos2, y: f32) -> f32 {
    let (a, b) = if (a.y, a.x) <= (b.y, b.x) { (a, b) } else { (b, a) };
    a.x + (b.x - a.x) * ((y - a.y) / (b.y - a.y))
}

fn triangle(canvas: &mut Canvas, clip: Clip, texture: &Texture, v: [Vertex; 3]) {
    let [a, b, c] = v.map(|v| v.pos);
    let (ab, ac) = (b - a, c - a);
    let area = ab.x * ac.y - ab.y * ac.x;
    if area == 0.0 || !area.is_finite() {
        return;
    }
    // A pixel belongs to the triangle if its center is inside, or on a left or top edge.
    let first = |v: f32| (v - 0.5).ceil();
    let top = first(a.y.min(b.y).min(c.y)).max(clip.y0 as f32) as i32;
    let bottom = first(a.y.max(b.y).max(c.y)).min(clip.y1 as f32) as i32;

    // Everything that varies over the triangle does so linearly: value at `a`, and change per pixel.
    let tex = [texture.size[0] as f32, texture.size[1] as f32];
    let values = v.map(|v| {
        let [r, g, b, a] = v.color.to_array().map(f32::from);
        [r, g, b, a, v.uv.x * tex[0], v.uv.y * tex[1]]
    });
    let dx: [f32; 6] = std::array::from_fn(|i| {
        ((values[1][i] - values[0][i]) * ac.y - (values[2][i] - values[0][i]) * ab.y) / area
    });
    let dy: [f32; 6] = std::array::from_fn(|i| {
        ((values[2][i] - values[0][i]) * ab.x - (values[1][i] - values[0][i]) * ac.x) / area
    });
    // One color all over? True for most of what egui draws, text aside.
    let flat = (v[0].color == v[1].color && v[1].color == v[2].color && v[0].uv == v[1].uv && v[1].uv == v[2].uv)
        .then(|| {
            let t = texture.sample(values[0][4], values[0][5]);
            let color: [f32; 4] = std::array::from_fn(|i| values[0][i] * t[i] / 255.0);
            color
        });

    for y in top..bottom {
        let center = y as f32 + 0.5;
        let (mut left, mut right) = (f32::INFINITY, f32::NEG_INFINITY);
        for (p, q) in [(a, b), (b, c), (c, a)] {
            if (p.y <= center) != (q.y <= center) {
                let x = crossing(p, q, center);
                (left, right) = (left.min(x), right.max(x));
            }
        }
        if left >= right {
            continue;
        }
        let start = first(left).max(clip.x0 as f32) as usize;
        let end = first(right).min(clip.x1 as f32).max(0.0) as usize;
        if start >= end {
            continue;
        }
        let row = y as usize * canvas.width;
        let pixels = &mut canvas.pixels[row + start..row + end];
        if let Some(color) = flat {
            if color[3] >= 254.5 {
                let [r, g, b, _] = color.map(|c| (c + 0.5) as u32);
                pixels.fill(r << 16 | g << 8 | b);
            } else if color.iter().any(|c| *c > 0.0) {
                pixels.iter_mut().for_each(|p| blend(p, color));
            }
            continue;
        }
        let (ox, oy) = (start as f32 + 0.5 - a.x, center - a.y);
        let base: [f32; 6] = std::array::from_fn(|i| values[0][i] + dx[i] * ox + dy[i] * oy);
        for (n, p) in pixels.iter_mut().enumerate() {
            let at: [f32; 6] = std::array::from_fn(|i| base[i] + dx[i] * n as f32);
            let t = texture.sample(at[4], at[5]);
            if t[3] > 0.0 || t[0] > 0.0 {
                blend(p, std::array::from_fn(|i| at[i].clamp(0.0, 255.0) * t[i] / 255.0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{ColorImage, textures::TextureOptions};
    use egui::{Rect, pos2, vec2};

    const W: usize = 40;
    const H: usize = 30;

    fn raster(size: [usize; 2], pixels: Vec<Color32>) -> Raster {
        let mut r = Raster::default();
        let image = ColorImage::new(size, pixels);
        r.set_texture(TextureId::default(), &ImageDelta::full(image, TextureOptions::LINEAR));
        r
    }

    fn draw(r: &Raster, clip: Rect, mesh: Mesh, back: u32) -> Vec<u32> {
        let mut pixels = vec![back; W * H];
        let mut canvas = Canvas { pixels: &mut pixels, width: W, height: H };
        r.paint(&mut canvas, 1.0, &[ClippedPrimitive { clip_rect: clip, primitive: Primitive::Mesh(mesh) }]);
        pixels
    }

    fn everything() -> Rect {
        Rect::from_min_size(Pos2::ZERO, vec2(W as f32, H as f32))
    }

    fn vertex(x: f32, y: f32, color: Color32) -> Vertex {
        Vertex { pos: pos2(x, y), uv: Pos2::ZERO, color }
    }

    #[test]
    fn neighbors_share_an_edge_without_gaps_or_overlap() {
        // A fan around an awkward point, half transparent: a pixel drawn twice would be darker.
        let r = raster([1, 1], vec![Color32::WHITE]);
        let gray = Color32::from_black_alpha(128);
        let mut m = Mesh::default();
        let corners = [(-1.0, -1.0), (17.3, -1.0), (41.0, -1.0), (41.0, 31.0), (11.7, 31.0), (-1.0, 31.0), (-1.0, 9.1)];
        m.vertices.push(vertex(13.37, 11.11, gray));
        m.vertices.extend(corners.map(|(x, y)| vertex(x, y, gray)));
        for i in 0..7 {
            m.indices.extend([0, 1 + i, 1 + (i + 1) % 7]);
        }
        let out = draw(&r, everything(), m, 0xFFFFFF);
        assert!(out.iter().all(|p| *p == out[0]), "uneven: {:06X?}", &out[..8]);
        assert_eq!(out[0], 0x7F7F7F);
    }

    #[test]
    fn respects_the_clip_rectangle() {
        let r = raster([1, 1], vec![Color32::WHITE]);
        let mut m = Mesh::default();
        m.add_colored_rect(Rect::from_min_max(pos2(-50.0, -50.0), pos2(500.0, 500.0)), Color32::RED);
        let out = draw(&r, Rect::from_min_max(pos2(5.0, 6.0), pos2(9.0, 8.0)), m, 0);
        for (i, p) in out.iter().enumerate() {
            let inside = (5..9).contains(&(i % W)) && (6..8).contains(&(i / W));
            assert_eq!(*p, if inside { 0xFF0000 } else { 0 }, "pixel {i}");
        }
    }

    #[test]
    fn copies_glyph_pixels_exactly() {
        let shades: Vec<Color32> = (0..12).map(|i| Color32::from_white_alpha(i * 20)).collect();
        let r = raster([4, 3], shades.clone());
        let mut m = Mesh::default();
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        m.add_rect_with_uv(Rect::from_min_size(pos2(7.0, 5.0), vec2(4.0, 3.0)), uv, Color32::WHITE);
        let out = draw(&r, everything(), m, 0);
        for (i, s) in shades.iter().enumerate() {
            let v = s.a() as u32;
            assert_eq!(out[(5 + i / 4) * W + 7 + i % 4], v << 16 | v << 8 | v, "texel {i}");
        }
    }

    #[test]
    fn mixes_colors_across_a_triangle() {
        let r = raster([1, 1], vec![Color32::WHITE]);
        let vertices = vec![
            vertex(0.0, 0.0, Color32::BLACK),
            vertex(40.0, 0.0, Color32::WHITE),
            vertex(40.0, 30.0, Color32::WHITE),
            vertex(0.0, 30.0, Color32::BLACK),
        ];
        let m = Mesh { vertices, indices: vec![0, 1, 2, 0, 2, 3], ..Default::default() };
        let out = draw(&r, everything(), m, 0x00FF00);
        for (i, p) in out.iter().enumerate() {
            let want = ((i % W) as f32 + 0.5) / 40.0 * 255.0;
            assert!(((p & 0xFF) as f32 - want).abs() <= 1.0, "pixel {i}: {p:06X}");
        }
    }

    #[test]
    fn updates_part_of_a_texture() {
        let mut r = raster([3, 2], vec![Color32::BLACK; 6]);
        let patch = ColorImage::new([2, 1], vec![Color32::RED, Color32::BLUE]);
        r.set_texture(TextureId::default(), &ImageDelta::partial([1, 1], patch, TextureOptions::LINEAR));
        let t = &r.textures[&TextureId::default()];
        assert_eq!(t.pixels[3..], [Color32::BLACK, Color32::RED, Color32::BLUE]);
    }

    /// egui's own fonts are all we ship: a character they lack would show as a box.
    #[test]
    fn fonts_have_every_character_the_panel_uses() {
        let sources = [include_str!("main.rs"), include_str!("nightpanel.rs"), include_str!("display.rs")];
        let special: std::collections::BTreeSet<char> = sources
            .iter()
            .flat_map(|s| s.lines())
            .filter(|l| !l.trim_start().starts_with("//"))
            .flat_map(str::chars)
            .filter(|c| !c.is_ascii())
            .collect();
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let font = egui::TextStyle::Body.resolve(ui.style());
            for c in &special {
                assert!(ui.fonts_mut(|f| f.has_glyph(&font, *c)), "no glyph for {c:?}");
            }
        });
        out.textures_delta.clear();
    }
}

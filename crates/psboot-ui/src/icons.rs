//! Icon files made into pictures `size` px across: PNG, SVG, and the PNGs in ICNS.
use std::io::Cursor;

/// Premultiplied 0xAARRGGBB.
pub struct Sprite {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

/// The most a picture is across.
const SIDE: u32 = 4096;

pub fn decode(b: &[u8], size: usize) -> Option<Sprite> {
    if b.starts_with(b"\x89PNG") {
        png(b, size)
    } else if b.starts_with(b"icns") {
        icns(b, size)
    } else {
        svg(b, size)
    }
}

fn png(b: &[u8], size: usize) -> Option<Sprite> {
    let mut d = png::Decoder::new(Cursor::new(b));
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = d.read_info().ok()?;
    // A header may claim any size.
    let (w, h) = r.info().size();
    if w == 0 || h == 0 || w > SIDE || h > SIDE {
        return None;
    }
    let mut buf = vec![0; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    let ch = info.color_type.samples();
    let px = buf[..info.buffer_size()]
        .chunks_exact(ch)
        .map(|p| {
            let (rgb, a) = match p {
                [g] => ([*g; 3], 255),
                [g, a] => ([*g; 3], *a),
                [r, g, b] => ([*r, *g, *b], 255),
                [r, g, b, a, ..] => ([*r, *g, *b], *a),
                _ => ([0; 3], 0),
            };
            let m = |c: u8| (c as u32 * a as u32 + 127) / 255;
            (a as u32) << 24 | m(rgb[0]) << 16 | m(rgb[1]) << 8 | m(rgb[2])
        })
        .collect();
    Some(fit(&Sprite { w: info.width as usize, h: info.height as usize, px }, size))
}

/// The largest PNG among its pictures.
fn icns(b: &[u8], size: usize) -> Option<Sprite> {
    let mut best: Option<&[u8]> = None;
    let mut i = 8;
    while i + 8 <= b.len() {
        let len = u32::from_be_bytes(b[i + 4..i + 8].try_into().ok()?) as usize;
        if len < 8 || i + len > b.len() {
            break;
        }
        let data = &b[i + 8..i + len];
        if data.starts_with(b"\x89PNG") && best.is_none_or(|x| x.len() < data.len()) {
            best = Some(data);
        }
        i += len;
    }
    png(best?, size)
}

#[cfg(feature = "svg")]
fn svg(b: &[u8], size: usize) -> Option<Sprite> {
    use resvg::{tiny_skia, usvg};
    // No files of psboot's own through an <image href>; from_str, as from_data would unpack an svgz.
    let mut opt = usvg::Options::default();
    opt.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let text = std::str::from_utf8(b).ok().filter(|_| b.len() <= 4 << 20)?;
    let tree = usvg::Tree::from_str(text, &opt).ok()?;
    let s = tree.size();
    let k = size as f32 / s.width().max(s.height());
    let (w, h) = (((s.width() * k).round() as u32).max(1), ((s.height() * k).round() as u32).max(1));
    let mut pm = tiny_skia::Pixmap::new(w, h)?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(k, k), &mut pm.as_mut());
    let px = pm.data().chunks_exact(4).map(|p| u32::from_be_bytes([p[3], p[0], p[1], p[2]])).collect();
    Some(Sprite { w: w as usize, h: h as usize, px })
}

#[cfg(not(feature = "svg"))]
fn svg(_: &[u8], _: usize) -> Option<Sprite> {
    None
}

/// A background: scaled to cover `w`×`h`, the middle of it, opaque.
pub fn cover(b: &[u8], w: usize, h: usize) -> Option<Sprite> {
    let s = decode(b, w.max(h))?;
    let k = (w as f32 / s.w as f32).max(h as f32 / s.h as f32);
    // A picture far from the screen's shape would be huge once it covers it.
    let size = (s.w.max(s.h) as f32 * k).ceil() as usize;
    if size > 4 * w.max(h) {
        return None;
    }
    let s = if k > 1.0 { fit(&s, size) } else { s };
    let (x0, y0) = (s.w.saturating_sub(w) / 2, s.h.saturating_sub(h) / 2);
    let px = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| s.px[(y0 + y).min(s.h - 1) * s.w + (x0 + x).min(s.w - 1)] | 0xff00_0000)
        .collect();
    Some(Sprite { w, h, px })
}

/// Scaled to fit a `size` square: averaged boxes down, then bilinear.
fn fit(s: &Sprite, size: usize) -> Sprite {
    let size = size.max(1);
    let k = (s.w.max(s.h) / size).max(1);
    let small = if k == 1 { None } else { Some(shrink(s, k)) };
    let s = small.as_ref().unwrap_or(s);
    let f = size as f32 / s.w.max(s.h) as f32;
    let (w, h) = (((s.w as f32 * f).round() as usize).max(1), ((s.h as f32 * f).round() as usize).max(1));
    let at = |x: usize, y: usize| s.px[y.min(s.h - 1) * s.w + x.min(s.w - 1)];
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        let sy = ((y as f32 + 0.5) / f - 0.5).max(0.0);
        let (y0, ty) = (sy as usize, sy.fract());
        for x in 0..w {
            let sx = ((x as f32 + 0.5) / f - 0.5).max(0.0);
            let (x0, tx) = (sx as usize, sx.fract());
            let ch = |sh: u32| {
                let c = |p: u32| ((p >> sh) & 0xff) as f32;
                let top = c(at(x0, y0)) * (1.0 - tx) + c(at(x0 + 1, y0)) * tx;
                let bot = c(at(x0, y0 + 1)) * (1.0 - tx) + c(at(x0 + 1, y0 + 1)) * tx;
                ((top * (1.0 - ty) + bot * ty).round() as u32).min(255) << sh
            };
            px.push(ch(24) | ch(16) | ch(8) | ch(0));
        }
    }
    Sprite { w, h, px }
}

/// Boxes of `k`×`k` averaged, or of what there is of a side shorter than `k`.
fn shrink(s: &Sprite, k: usize) -> Sprite {
    let (kx, ky) = (k.min(s.w), k.min(s.h));
    let (w, h) = ((s.w / k).max(1), (s.h / k).max(1));
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0u32; 4];
            for dy in 0..ky {
                for &p in &s.px[(y * k + dy) * s.w + x * k..][..kx] {
                    for (i, v) in sum.iter_mut().enumerate() {
                        *v += (p >> (24 - 8 * i)) & 0xff;
                    }
                }
            }
            let n = (kx * ky) as u32;
            px.push(sum.iter().enumerate().fold(0, |a, (i, v)| a | ((v + n / 2) / n) << (24 - 8 * i)));
        }
    }
    Sprite { w, h, px }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A `w`×`h` RGBA PNG: opaque `rgb`, see-through at the left.
    pub fn png_file(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        let mut out = vec![];
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgba);
        let mut wr = e.write_header().unwrap();
        let data: Vec<u8> =
            (0..w * h).flat_map(|i| if i % w < w / 4 { [0; 4] } else { [rgb[0], rgb[1], rgb[2], 255] }).collect();
        wr.write_image_data(&data).unwrap();
        drop(wr);
        out
    }

    #[test]
    fn pngs_fit() {
        let s = decode(&png_file(512, 256, [255, 0, 0]), 100).unwrap();
        assert_eq!((s.w, s.h), (100, 50));
        assert_eq!(s.px[0] >> 24, 0);
        assert_eq!(s.px[25 * 100 + 80], 0xffff0000);
        let s = decode(&png_file(16, 16, [0, 0, 255]), 64).unwrap();
        assert_eq!((s.w, s.h), (64, 64));
        assert_eq!(s.px[64 * 32 + 60], 0xff0000ff);
    }

    #[test]
    fn covers() {
        let s = cover(&png_file(400, 100, [0, 0, 255]), 200, 100).unwrap();
        assert_eq!((s.w, s.h), (200, 100));
        assert_eq!(s.px[50 * 200 + 100], 0xff0000ff);
    }

    #[test]
    fn odd_sizes() {
        let s = decode(&png_file(1, 400, [255, 0, 0]), 100).unwrap();
        assert_eq!((s.w, s.h), (1, 100));
        assert_eq!(decode(&png_file(8, 8, [0; 3]), 0).map(|s| (s.w, s.h)), Some((1, 1)));
        assert!(cover(&png_file(1, 400, [0; 3]), 200, 100).is_none());
        // A header that claims 200000×200000.
        let mut b = png_file(1, 1, [0; 3]);
        b[16..24].copy_from_slice(&[0, 3, 0x0d, 0x40, 0, 3, 0x0d, 0x40]);
        let bit = |c: u32, _| if c & 1 != 0 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 };
        let crc = !b[12..29].iter().fold(!0u32, |c, &x| (0..8).fold(c ^ x as u32, bit));
        b[29..33].copy_from_slice(&crc.to_be_bytes());
        assert!(decode(&b, 100).is_none());
    }

    #[test]
    fn icns_png() {
        let p = png_file(32, 32, [0, 255, 0]);
        let mut b = b"icns".to_vec();
        b.extend(((8 + 8 + p.len()) as u32).to_be_bytes());
        b.extend(b"ic05");
        b.extend(((8 + p.len()) as u32).to_be_bytes());
        b.extend(&p);
        let s = decode(&b, 32).unwrap();
        assert_eq!(s.px[32 * 16 + 30], 0xff00ff00);
    }

    #[test]
    #[cfg(feature = "svg")]
    fn svgs() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 20"><rect width="10" height="20" fill="#0000ff"/></svg>"##;
        let s = decode(svg, 40).unwrap();
        assert_eq!((s.w, s.h), (20, 40));
        assert_eq!(s.px[20 * 20 + 10], 0xff0000ff);
        assert!(decode(b"not an icon", 40).is_none());
        // Another file is not read: this one would be drawn.
        let f = std::env::temp_dir().join(format!("psboot-svg-{}.svg", std::process::id()));
        std::fs::write(&f, svg).unwrap();
        let href = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><image href="{}" width="10" height="10"/></svg>"#,
            f.display()
        );
        assert_eq!(decode(href.as_bytes(), 40).unwrap().px[20 * 40 + 20], 0);
        std::fs::remove_file(f).unwrap();
    }
}

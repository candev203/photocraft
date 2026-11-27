//! Generative Fill Empty Edges: the blank bands along a picture's edges (a photo placed on a
//! taller or wider white, flat or transparent canvas) found and selected, so one command fills
//! them with the Fill Empty Edges task without a selection made or a prompt typed.
//!
//! A band is the run of whole rows (top, bottom) or columns (left, right) that are all one colour,
//! or all transparent, reaching in from that edge of the visible picture. The selection covers
//! each band fully, then fades out over a short ramp into the picture, so the fill joins the photo
//! over a few pixels rather than along a hard line.

use photocraft_color::PixelFormat;
use photocraft_geom::Rect;
use photocraft_raster::Surface;

/// Largest difference (0..1, per channel) from a band's colour still counted as that colour: a
/// little more than 8-bit rounding and the noise a JPEG leaves on a flat background.
const TOLERANCE: f32 = 6.0 / 255.0;
/// Alpha under which a pixel counts as transparent.
const CLEAR: f32 = 1.0 / 255.0;
/// Thinnest band filled: a hairline left when a photo was placed is not an empty edge.
const MIN_BAND: usize = 2;

/// How many rows or columns of each side of the canvas are blank.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Bands {
    pub top: u32,
    pub bottom: u32,
    pub left: u32,
    pub right: u32,
}

impl Bands {
    fn any(&self) -> bool {
        *self != Bands::default()
    }
}

/// Does `p` count as the band colour `of`? Over a transparent band, only transparency does.
fn same(p: &[f32; 4], of: &[f32; 4]) -> bool {
    if of[3] < CLEAR {
        return p[3] < CLEAR;
    }
    (0..4).all(|c| (p[c] - of[c]).abs() <= TOLERANCE)
}

/// The blank bands of a `w`×`h` picture `px` (straight RGBA, 0..1, row by row). The top and
/// bottom bands are found first, over whole rows; the left and right ones over the rows between
/// them. Each side's colour is its outer edge's middle pixel. `None` when nothing but blank is
/// left (an empty canvas: there is no picture to extend).
pub(crate) fn find(px: &[[f32; 4]], w: usize, h: usize) -> Option<Bands> {
    if w == 0 || h == 0 || px.len() != w.checked_mul(h)? {
        return None;
    }
    let row_blank = |y: usize, of: &[f32; 4]| px[y * w..(y + 1) * w].iter().all(|p| same(p, of));
    let top_of = px[w / 2];
    let top = (0..h).take_while(|&y| row_blank(y, &top_of)).count();
    if top == h {
        return None;
    }
    let bottom_of = px[(h - 1) * w + w / 2];
    let bottom = (top..h).rev().take_while(|&y| row_blank(y, &bottom_of)).count();
    let (y0, y1) = (top, h - bottom);
    let col_blank = |x: usize, of: &[f32; 4]| (y0..y1).all(|y| same(&px[y * w + x], of));
    let mid = (y0 + y1) / 2;
    let left_of = px[mid * w];
    let mut left = (0..w).take_while(|&x| col_blank(x, &left_of)).count();
    let right_of = px[mid * w + w - 1];
    let mut right = if left == w { 0 } else { (left..w).rev().take_while(|&x| col_blank(x, &right_of)).count() };
    // Flat colours from side to side between the bands (a plain graphic): its columns are the
    // picture, not empty edges.
    if left + right >= w {
        (left, right) = (0, 0);
    }
    let keep = |n: usize| if n >= MIN_BAND { u32::try_from(n).unwrap_or(u32::MAX) } else { 0 };
    Some(Bands { top: keep(top), bottom: keep(bottom), left: keep(left), right: keep(right) })
}

/// How far a band's selection fades into the picture, in pixels: about 2% of the picture's
/// shorter side, 8 to 48, and never past a third of the picture.
fn reach(content: Rect) -> i32 {
    let short = content.width().min(content.height());
    let r = i32::try_from(short / 48).unwrap_or(i32::MAX).clamp(8, 48);
    r.min(i32::try_from(short / 3).unwrap_or(i32::MAX)).max(1)
}

/// How selected a pixel `d` pixels into the picture past a band is (negative: inside the band).
fn ramp(d: i32, reach: i32) -> f32 {
    if d < 0 {
        1.0
    } else if d >= reach {
        0.0
    } else {
        1.0 - (d as f32 + 0.5) / reach as f32
    }
}

/// The selection for `bands` on `canvas`: each band fully, fading over [`reach`] pixels into the
/// picture. `None` when there is no band, or no picture between them.
pub(crate) fn selection(bands: Bands, canvas: Rect) -> Option<Surface> {
    let side = |n: u32| i32::try_from(n).ok();
    let content = Rect::new(
        canvas.x0.checked_add(side(bands.left)?)?,
        canvas.y0.checked_add(side(bands.top)?)?,
        canvas.x1.checked_sub(side(bands.right)?)?,
        canvas.y1.checked_sub(side(bands.bottom)?)?,
    );
    if !bands.any() || content.is_empty() {
        return None;
    }
    let r = reach(content);
    let cover = |x: i32, y: i32| -> f32 {
        [
            (bands.top, y - content.y0),
            (bands.bottom, content.y1 - 1 - y),
            (bands.left, x - content.x0),
            (bands.right, content.x1 - 1 - x),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(_, d)| ramp(d, r))
        .fold(0.0, f32::max)
    };
    // Each side's band with its ramp; where two meet, both write the same coverage.
    let regions = [
        (bands.top, Rect::new(canvas.x0, canvas.y0, canvas.x1, content.y0 + r)),
        (bands.bottom, Rect::new(canvas.x0, content.y1 - r, canvas.x1, canvas.y1)),
        (bands.left, Rect::new(canvas.x0, canvas.y0, content.x0 + r, canvas.y1)),
        (bands.right, Rect::new(content.x1 - r, canvas.y0, canvas.x1, canvas.y1)),
    ];
    let mut sel = Surface::new(PixelFormat::GRAY8);
    for (_, region) in regions.into_iter().filter(|(n, _)| *n > 0) {
        let region = region.intersect(&canvas);
        if region.is_empty() {
            continue;
        }
        let data: Vec<f32> = (region.y0..region.y1).flat_map(|y| (region.x0..region.x1).map(move |x| (x, y))).map(|(x, y)| cover(x, y)).collect();
        sel.write_region(region, &data);
    }
    Some(sel)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
    const PHOTO: [f32; 4] = [0.6, 0.4, 0.2, 1.0];

    /// A `w`×`h` canvas of `blank` with a photo (noisy, so no row of it is flat) in `photo`.
    fn canvas(w: usize, h: usize, blank: [f32; 4], photo: Rect) -> Vec<[f32; 4]> {
        let mut px = vec![blank; w * h];
        for y in photo.y0..photo.y1 {
            for x in photo.x0..photo.x1 {
                let v = ((x * 7 + y * 13) % 17) as f32 / 40.0;
                px[y as usize * w + x as usize] = [PHOTO[0] + v, PHOTO[1], PHOTO[2] + v / 2.0, 1.0];
            }
        }
        px
    }

    #[test]
    fn white_bands_above_and_below_a_photo_are_found() {
        let px = canvas(90, 160, WHITE, Rect::new(0, 20, 90, 140));
        assert_eq!(find(&px, 90, 160), Some(Bands { top: 20, bottom: 20, left: 0, right: 0 }));
    }

    #[test]
    fn transparent_bands_on_every_side_are_found_and_noise_is_forgiven() {
        let clear = [0.0, 0.0, 0.0, 0.0];
        let px = canvas(100, 80, clear, Rect::new(10, 5, 70, 75));
        assert_eq!(find(&px, 100, 80), Some(Bands { top: 5, bottom: 5, left: 10, right: 30 }));
        let mut grey = canvas(60, 60, [0.5, 0.5, 0.5, 1.0], Rect::new(0, 10, 60, 60));
        grey[3] = [0.5 + 3.0 / 255.0, 0.5, 0.5, 1.0];
        assert_eq!(find(&grey, 60, 60).unwrap().top, 10, "a JPEG's faint noise is still the band");
    }

    #[test]
    fn a_photo_to_the_edges_or_a_blank_canvas_has_nothing_to_fill() {
        let full = canvas(50, 50, WHITE, Rect::new(0, 0, 50, 50));
        let b = find(&full, 50, 50).unwrap();
        assert!(!b.any() && selection(b, Rect::new(0, 0, 50, 50)).is_none());
        assert_eq!(find(&vec![WHITE; 2500], 50, 50), None);
        let mut flat = vec![WHITE; 2500];
        flat[500..2000].fill(PHOTO);
        assert_eq!(find(&flat, 50, 50), Some(Bands { top: 10, bottom: 10, left: 0, right: 0 }), "a flat middle is the picture");
        let hairline = canvas(50, 50, WHITE, Rect::new(0, 1, 50, 50));
        assert_eq!(find(&hairline, 50, 50).unwrap().top, 0, "one row is not a band");
    }

    #[test]
    fn the_selection_covers_each_band_and_fades_into_the_photo() {
        let area = Rect::new(0, 0, 900, 1600);
        let sel = selection(Bands { top: 200, bottom: 200, left: 0, right: 0 }, area).unwrap();
        let at = |x: i32, y: i32| sel.read_region(Rect::new(x, y, x + 1, y + 1))[0];
        assert_eq!(at(450, 0), 1.0);
        assert_eq!(at(0, 199), 1.0);
        assert_eq!(at(899, 1599), 1.0);
        assert_eq!(at(450, 1400), 1.0, "the bottom band's first row");
        let r = reach(Rect::new(0, 200, 900, 1400));
        assert_eq!(r, 18);
        let inside = at(450, 200 + r / 2);
        assert!(inside > 0.3 && inside < 0.7, "half way along the ramp: {inside}");
        assert_eq!(at(450, 200 + r), 0.0, "past the ramp the photo is kept");
        assert_eq!(at(450, 800), 0.0);
    }
}

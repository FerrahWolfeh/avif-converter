use imgref::Img;
use imgref::ImgRef;
use rgb::ComponentMap;
use rgb::RGB;
use rgb::RGBA;

/// A channel of 8 or 16 bits.
pub(crate) trait Component: Copy + Ord + Default + Into<u64> + Send + Sync {
    const MAX: Self;
    /// Values past `MAX` become `MAX`.
    fn saturated(v: u64) -> Self;
}

impl Component for u8 {
    const MAX: Self = Self::MAX;
    fn saturated(v: u64) -> Self {
        v.try_into().unwrap_or(Self::MAX)
    }
}

impl Component for u16 {
    const MAX: Self = Self::MAX;
    fn saturated(v: u64) -> Self {
        v.try_into().unwrap_or(Self::MAX)
    }
}

fn is_clear<T: Component>(px: &RGBA<T>) -> bool {
    px.a == T::default()
}

#[inline]
fn weighed_pixel<T: Component>(px: RGBA<T>) -> (u64, RGB<u64>) {
    if is_clear(&px) {
        return (0, RGB::new(0, 0, 0));
    }
    let weight = T::MAX.into() + 1 - px.a.into();
    (weight, px.rgb().map(|c| c.into() * weight))
}

/// Clear/change RGB components of fully-transparent RGBA pixels to make them cheaper to encode with AV1
pub(crate) fn blurred_dirty_alpha<T: Component>(img: ImgRef<RGBA<T>>) -> Option<Img<Vec<RGBA<T>>>> {
    // get dominant visible transparent color (excluding opaque pixels)
    let mut sum = RGB::new(0, 0, 0);
    let mut weights = 0;

    // Only consider colors around transparent images
    // (e.g. solid semitransparent area doesn't need to contribute)
    loop9::loop9_img(img, |_, _, top, mid, bot| {
        if mid.curr.a == T::MAX || is_clear(&mid.curr) {
            return;
        }
        if chain(&top, &mid, &bot).any(is_clear) {
            let (w, px) = weighed_pixel(mid.curr);
            weights += w;
            sum += px;
        }
    });
    if weights == 0 {
        return None; // opaque image
    }

    let neutral_alpha = sum
        .map(|c| T::saturated(c / weights))
        .with_alpha(T::default());
    let img2 = bleed_opaque_color(img, neutral_alpha);
    Some(blur_transparent_pixels(img2.as_ref()))
}

/// copy color from opaque pixels to transparent pixels
/// (so that when edges get crushed by compression, the distortion will be away from visible edge)
fn bleed_opaque_color<T: Component>(img: ImgRef<RGBA<T>>, bg: RGBA<T>) -> Img<Vec<RGBA<T>>> {
    let mut out = Vec::with_capacity(img.width() * img.height());
    loop9::loop9_img(img, |_, _, top, mid, bot| {
        out.push(if mid.curr.a == T::MAX {
            mid.curr
        } else {
            let (weights, sum) = chain(&top, &mid, &bot).map(|c| weighed_pixel(*c)).fold(
                (0u64, RGB::new(0, 0, 0)),
                |mut sum, item| {
                    sum.0 += item.0;
                    sum.1 += item.1;
                    sum
                },
            );
            if weights == 0 {
                bg
            } else {
                let mut avg = sum.map(|c| T::saturated(c / weights));
                if is_clear(&mid.curr) {
                    avg.with_alpha(T::default())
                } else {
                    // also change non-transparent colors, but only within range where
                    // rounding caused by premultiplied alpha would land on the same color
                    avg.r = clamp(avg.r, premultiplied_minmax(mid.curr.r, mid.curr.a));
                    avg.g = clamp(avg.g, premultiplied_minmax(mid.curr.g, mid.curr.a));
                    avg.b = clamp(avg.b, premultiplied_minmax(mid.curr.b, mid.curr.a));
                    avg.with_alpha(mid.curr.a)
                }
            }
        });
    });
    Img::new(out, img.width(), img.height())
}

/// ensure there are no sharp edges created by the cleared alpha
fn blur_transparent_pixels<T: Component>(img: ImgRef<RGBA<T>>) -> Img<Vec<RGBA<T>>> {
    let mut out = Vec::with_capacity(img.width() * img.height());
    loop9::loop9_img(img, |_, _, top, mid, bot| {
        out.push(if mid.curr.a == T::MAX {
            mid.curr
        } else {
            let sum: RGB<u64> = chain(&top, &mid, &bot)
                .map(|px| px.rgb().map(Into::into))
                .sum();
            let mut avg = sum.map(|c| T::saturated(c / 9));
            if is_clear(&mid.curr) {
                avg.with_alpha(T::default())
            } else {
                // also change non-transparent colors, but only within range where
                // rounding caused by premultiplied alpha would land on the same color
                avg.r = clamp(avg.r, premultiplied_minmax(mid.curr.r, mid.curr.a));
                avg.g = clamp(avg.g, premultiplied_minmax(mid.curr.g, mid.curr.a));
                avg.b = clamp(avg.b, premultiplied_minmax(mid.curr.b, mid.curr.a));
                avg.with_alpha(mid.curr.a)
            }
        });
    });
    Img::new(out, img.width(), img.height())
}

#[inline(always)]
fn chain<'a, T>(
    top: &'a loop9::Triple<T>,
    mid: &'a loop9::Triple<T>,
    bot: &'a loop9::Triple<T>,
) -> impl Iterator<Item = &'a T> + 'a {
    top.iter().chain(mid.iter()).chain(bot.iter())
}

#[inline]
fn clamp<T: Ord>(px: T, (min, max): (T, T)) -> T {
    px.max(min).min(max)
}

/// safe range to change px color given its alpha
/// (mostly-transparent colors tolerate more variation)
#[inline]
fn premultiplied_minmax<T: Component>(px: T, alpha: T) -> (T, T) {
    let (max, alpha) = (T::MAX.into(), alpha.into());
    let rounded = px.into() * alpha / max * max;

    // leave some spare room for rounding: 16 and 239 on a scale to 255
    let low = T::saturated((rounded + max / 255 * 16) / alpha);
    let hi = T::saturated((rounded + max / 255 * 239) / alpha);

    (low.min(px), hi.max(px))
}

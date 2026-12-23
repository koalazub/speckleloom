use native_preview::preview_palette_rgba;

use crate::error::{BloodError, BloodResult};

fn usize_from_u32(value: u32, context: &'static str) -> BloodResult<usize> {
    match usize::try_from(value) {
        Ok(value) => Ok(value),
        Err(source) => Err(BloodError::IntegerConversion { context, source }),
    }
}

pub(crate) fn frame_pixel_count(width: u32, height: u32) -> BloodResult<usize> {
    let width = usize_from_u32(width, "frame width")?;
    let height = usize_from_u32(height, "frame height")?;
    width
        .checked_mul(height)
        .ok_or(BloodError::ArithmeticOverflow {
            context: "frame pixel count",
        })
}

pub(crate) fn rgba_byte_len(width: u32, height: u32) -> BloodResult<usize> {
    frame_pixel_count(width, height)?
        .checked_mul(4)
        .ok_or(BloodError::ArithmeticOverflow {
            context: "frame RGBA byte length",
        })
}

pub(crate) fn cell_index(width: u32, x: u32, y: u32) -> BloodResult<usize> {
    let width = usize_from_u32(width, "cell width")?;
    let x = usize_from_u32(x, "cell x")?;
    let y = usize_from_u32(y, "cell y")?;
    let row = y.checked_mul(width).ok_or(BloodError::ArithmeticOverflow {
        context: "cell row offset",
    })?;
    row.checked_add(x).ok_or(BloodError::ArithmeticOverflow {
        context: "cell index",
    })
}

pub(crate) fn write_rgba_to_slice(pixels: &[u8], target: &mut [u8]) -> BloodResult<()> {
    let required = pixels
        .len()
        .checked_mul(4)
        .ok_or(BloodError::ArithmeticOverflow {
            context: "palette RGBA length",
        })?;
    if target.len() < required {
        return Err(BloodError::OutputBufferTooSmall {
            required,
            available: target.len(),
        });
    }
    let Some(destination) = target.get_mut(..required) else {
        return Err(BloodError::OutputBufferTooSmall {
            required,
            available: target.len(),
        });
    };
    for (pixel, chunk) in pixels
        .iter()
        .zip(destination.as_chunks_mut::<4>().0.iter_mut())
    {
        *chunk = preview_palette_rgba(*pixel);
    }
    Ok(())
}

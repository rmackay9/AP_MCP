//! Camera frames and where they come from.

use async_trait::async_trait;

use crate::CameraError;

const BYTES_PER_PIXEL: usize = 3;

/// One picture from a camera, as rows of red, green and blue bytes from the top left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    width_px: u32,
    height_px: u32,
    sequence: u64,
    rgb: Vec<u8>,
}

impl Frame {
    /// Fails when `rgb` is not three bytes for each of `width_px` by `height_px` pixels.
    pub fn new(
        width_px: u32,
        height_px: u32,
        sequence: u64,
        rgb: Vec<u8>,
    ) -> Result<Self, CameraError> {
        let wanted = (width_px as usize)
            .checked_mul(height_px as usize)
            .and_then(|pixels| pixels.checked_mul(BYTES_PER_PIXEL))
            .filter(|wanted| *wanted > 0)
            .ok_or_else(|| {
                CameraError::BadFrame(format!(
                    "a frame cannot be {width_px} by {height_px} pixels"
                ))
            })?;
        if rgb.len() != wanted {
            return Err(CameraError::BadFrame(format!(
                "{width_px} by {height_px} pixels need {wanted} bytes, got {}",
                rgb.len()
            )));
        }
        Ok(Self {
            width_px,
            height_px,
            sequence,
            rgb,
        })
    }

    /// Width in pixels.
    pub fn width_px(&self) -> u32 {
        self.width_px
    }

    /// Height in pixels.
    pub fn height_px(&self) -> u32 {
        self.height_px
    }

    /// How many frames the source had produced before this one.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// The pixels: three bytes each, row by row from the top left.
    pub fn rgb(&self) -> &[u8] {
        &self.rgb
    }

    /// The colour at `x_px` from the left and `y_px` from the top, or `None` outside the frame.
    pub fn pixel(&self, x_px: u32, y_px: u32) -> Option<[u8; 3]> {
        if x_px >= self.width_px || y_px >= self.height_px {
            return None;
        }
        let start = (y_px as usize * self.width_px as usize + x_px as usize) * BYTES_PER_PIXEL;
        self.rgb
            .get(start..start + BYTES_PER_PIXEL)?
            .try_into()
            .ok()
    }
}

/// Something that produces camera frames.
#[async_trait]
pub trait FrameSource: Send + Sync {
    /// A short name for results, such as "RTSP".
    fn name(&self) -> &str;

    /// The newest frame, or an error when the source has none recent enough to show.
    async fn latest_frame(&self) -> Result<Frame, CameraError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_needs_three_bytes_for_every_pixel() {
        let frame = Frame::new(2, 1, 7, vec![1, 2, 3, 4, 5, 6]).unwrap();
        assert_eq!((frame.width_px(), frame.height_px()), (2, 1));
        assert_eq!(frame.sequence(), 7);
        assert_eq!(frame.pixel(1, 0), Some([4, 5, 6]));
        assert_eq!(frame.pixel(2, 0), None);
        assert_eq!(frame.pixel(0, 1), None);

        let error = Frame::new(2, 2, 0, vec![0; 6]).unwrap_err();
        assert!(error.to_string().contains("12 bytes"), "{error}");
    }

    #[test]
    fn a_frame_with_no_pixels_or_too_many_to_count_is_refused() {
        for (width_px, height_px) in [(0, 0), (0, 4), (4, 0), (u32::MAX, u32::MAX)] {
            let error = Frame::new(width_px, height_px, 0, Vec::new()).unwrap_err();
            assert!(matches!(error, CameraError::BadFrame(_)), "{error:?}");
        }
    }
}

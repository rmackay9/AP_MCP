//! How a camera frame becomes a picture the model can look at.

use ap_mcp_core::{CameraError, Frame, Image};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ImageBuffer, Rgb};

/// Hosts limit what a tool may return, and models are charged by the pixel.
const MAX_PICTURE_SIDE_PX: u32 = 1024;
const JPEG_MIME_TYPE: &str = "image/jpeg";
const JPEG_QUALITY: u8 = 85;

pub(super) struct ModelPicture {
    pub(super) image: Image,
    pub(super) width_px: u32,
    pub(super) height_px: u32,
}

pub(super) fn picture_for_model(frame: &Frame) -> Result<ModelPicture, CameraError> {
    let (frame_width_px, frame_height_px) = (frame.width_px(), frame.height_px());
    let (width_px, height_px) = model_picture_size(frame_width_px, frame_height_px);
    let whole =
        ImageBuffer::<Rgb<u8>, _>::from_raw(frame_width_px, frame_height_px, frame.rgb())
            .ok_or_else(|| CameraError::BadFrame("its pixels do not match its size".to_owned()))?;
    let mut data = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut data, JPEG_QUALITY);
    let encoded = if (width_px, height_px) == (frame_width_px, frame_height_px) {
        encoder.encode_image(&whole)
    } else {
        let smaller = image::imageops::resize(&whole, width_px, height_px, FilterType::Triangle);
        encoder.encode_image(&smaller)
    };
    encoded.map_err(|error| {
        CameraError::BadFrame(format!("it could not be encoded as JPEG: {error}"))
    })?;
    Ok(ModelPicture {
        image: Image {
            mime_type: JPEG_MIME_TYPE,
            data,
        },
        width_px,
        height_px,
    })
}

fn model_picture_size(frame_width_px: u32, frame_height_px: u32) -> (u32, u32) {
    let longer_px = frame_width_px.max(frame_height_px);
    if longer_px <= MAX_PICTURE_SIDE_PX {
        return (frame_width_px, frame_height_px);
    }
    let scaled = |side_px: u32| {
        let scaled_px = u64::from(side_px) * u64::from(MAX_PICTURE_SIDE_PX) / u64::from(longer_px);
        // Never more than the limit, so it fits.
        (scaled_px as u32).max(1)
    };
    (scaled(frame_width_px), scaled(frame_height_px))
}

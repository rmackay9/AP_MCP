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

#[cfg(test)]
mod tests {
    use ap_mcp_core::{
        FAKE_CAMERA_HEIGHT_PX, FAKE_CAMERA_SHAPES, FAKE_CAMERA_WIDTH_PX, FakeCamera, FrameSource,
    };

    use super::*;

    const COLOUR_TOLERANCE: u8 = 12;
    const MAX_PICTURE_BYTES: usize = 60_000;

    fn close(a: [u8; 3], b: [u8; 3]) -> bool {
        a.iter()
            .zip(b)
            .all(|(a, b)| a.abs_diff(b) <= COLOUR_TOLERANCE)
    }

    fn shows_each_shape(picture: &ModelPicture, scale: f32) {
        let decoded = image::load_from_memory(&picture.image.data)
            .unwrap()
            .to_rgb8();
        assert_eq!(decoded.dimensions(), (picture.width_px, picture.height_px));
        for shape in FAKE_CAMERA_SHAPES {
            let x_px = ((shape.left_px + shape.right_px) as f32 / 2.0 * scale) as u32;
            let y_px = ((shape.top_px + shape.bottom_px) as f32 / 2.0 * scale) as u32;
            let seen = decoded.get_pixel(x_px, y_px).0;
            assert!(close(seen, shape.rgb), "{}: {seen:?}", shape.name);
        }
    }

    #[tokio::test]
    async fn the_model_is_given_a_jpeg_that_shows_the_frame() {
        let frame = FakeCamera::new().latest_frame().await.unwrap();
        let picture = picture_for_model(&frame).unwrap();
        assert_eq!(picture.image.mime_type, "image/jpeg");
        assert_eq!(
            (picture.width_px, picture.height_px),
            (FAKE_CAMERA_WIDTH_PX, FAKE_CAMERA_HEIGHT_PX)
        );
        let bytes = picture.image.data.len();
        assert!(bytes < MAX_PICTURE_BYTES, "{bytes}");
        shows_each_shape(&picture, 1.0);
    }

    #[tokio::test]
    async fn a_large_frame_is_made_smaller_and_still_shows_each_shape_in_its_place() {
        // The fake camera's frame with every pixel doubled each way: 1280 by 960.
        let small = FakeCamera::new().latest_frame().await.unwrap();
        let (width_px, height_px) = (2 * small.width_px(), 2 * small.height_px());
        let rgb = (0..height_px)
            .flat_map(|y_px| (0..width_px).map(move |x_px| (x_px / 2, y_px / 2)))
            .flat_map(|(x_px, y_px)| small.pixel(x_px, y_px).unwrap())
            .collect();
        let large = Frame::new(width_px, height_px, 0, rgb).unwrap();

        let picture = picture_for_model(&large).unwrap();
        assert_eq!((picture.width_px, picture.height_px), (1024, 768));
        shows_each_shape(&picture, 1024.0 / 640.0);
    }

    #[test]
    fn a_large_frame_is_made_smaller_in_proportion_and_a_small_one_is_left_alone() {
        assert_eq!(model_picture_size(640, 480), (640, 480));
        assert_eq!(model_picture_size(1024, 1024), (1024, 1024));
        assert_eq!(model_picture_size(1280, 720), (1024, 576));
        assert_eq!(model_picture_size(1920, 1080), (1024, 576));
        assert_eq!(model_picture_size(1080, 1920), (576, 1024));
        assert_eq!(model_picture_size(4000, 3000), (1024, 768));
        assert_eq!(model_picture_size(10_000, 2), (1024, 1));
    }
}

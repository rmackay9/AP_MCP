//! A camera for tests that needs no hardware and no network.

use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;

use crate::{CameraError, Frame, FrameSource};

/// A shape the fake camera draws, always in the same place so tests can check what is seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatternShape {
    /// What the shape is, as a person would call it.
    pub name: &'static str,
    /// Its colour as red, green and blue.
    pub rgb: [u8; 3],
    /// Its left edge, in pixels from the left.
    pub left_px: u32,
    /// Its top edge, in pixels from the top.
    pub top_px: u32,
    /// The first column right of it.
    pub right_px: u32,
    /// The first row below it.
    pub bottom_px: u32,
    /// Whether it is a circle filling its box, not the whole box.
    pub round: bool,
}

/// Width of the fake camera's frames.
pub const FAKE_CAMERA_WIDTH_PX: u32 = 640;
/// Height of the fake camera's frames.
pub const FAKE_CAMERA_HEIGHT_PX: u32 = 480;
const BACKGROUND_RGB: [u8; 3] = [40, 40, 40];
/// The shapes it draws.
pub const FAKE_CAMERA_SHAPES: &[PatternShape] = &[
    PatternShape {
        name: "red square",
        rgb: [220, 30, 30],
        left_px: 60,
        top_px: 60,
        right_px: 220,
        bottom_px: 220,
        round: false,
    },
    PatternShape {
        name: "green circle",
        rgb: [30, 200, 60],
        left_px: 360,
        top_px: 70,
        right_px: 520,
        bottom_px: 230,
        round: true,
    },
    PatternShape {
        name: "blue rectangle",
        rgb: [40, 80, 230],
        left_px: 100,
        top_px: 300,
        right_px: 380,
        bottom_px: 380,
        round: false,
    },
];

/// A camera that needs no hardware: three shapes on a dark background.
#[derive(Debug, Default)]
pub struct FakeCamera {
    frames: AtomicU64,
}

impl FakeCamera {
    /// A camera starting at its first frame.
    pub fn new() -> Self {
        Self::default()
    }

    fn colour(x_px: u32, y_px: u32) -> [u8; 3] {
        FAKE_CAMERA_SHAPES
            .iter()
            .find(|shape| shape.covers(x_px, y_px))
            .map_or(BACKGROUND_RGB, |shape| shape.rgb)
    }
}

impl PatternShape {
    fn covers(&self, x_px: u32, y_px: u32) -> bool {
        let in_box = (self.left_px..self.right_px).contains(&x_px)
            && (self.top_px..self.bottom_px).contains(&y_px);
        if !in_box || !self.round {
            return in_box;
        }
        // Twice the distance from the centre, so that it stays a whole number.
        let twice_dx_px = i64::from(2 * x_px + 1) - i64::from(self.left_px + self.right_px);
        let twice_dy_px = i64::from(2 * y_px + 1) - i64::from(self.top_px + self.bottom_px);
        let diameter_px = i64::from(self.right_px - self.left_px);
        twice_dx_px * twice_dx_px + twice_dy_px * twice_dy_px <= diameter_px * diameter_px
    }
}

#[async_trait]
impl FrameSource for FakeCamera {
    fn name(&self) -> &str {
        "fake"
    }

    async fn latest_frame(&self) -> Result<Frame, CameraError> {
        let sequence = self.frames.fetch_add(1, Ordering::Relaxed);
        let rgb = (0..FAKE_CAMERA_HEIGHT_PX)
            .flat_map(|y_px| (0..FAKE_CAMERA_WIDTH_PX).map(move |x_px| (x_px, y_px)))
            .flat_map(|(x_px, y_px)| Self::colour(x_px, y_px))
            .collect();
        Frame::new(FAKE_CAMERA_WIDTH_PX, FAKE_CAMERA_HEIGHT_PX, sequence, rgb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_fake_camera_draws_each_shape_where_it_says() {
        let frame = FakeCamera::new().latest_frame().await.unwrap();
        assert_eq!(frame.width_px(), FAKE_CAMERA_WIDTH_PX);
        assert_eq!(frame.height_px(), FAKE_CAMERA_HEIGHT_PX);
        for shape in FAKE_CAMERA_SHAPES {
            let centre_x_px = (shape.left_px + shape.right_px) / 2;
            let centre_y_px = (shape.top_px + shape.bottom_px) / 2;
            let centre = frame.pixel(centre_x_px, centre_y_px);
            assert_eq!(centre, Some(shape.rgb), "{}", shape.name);
            let outside = frame.pixel(shape.left_px - 1, centre_y_px);
            assert_eq!(outside, Some(BACKGROUND_RGB), "{}", shape.name);
        }
    }

    #[tokio::test]
    async fn the_circle_leaves_the_corners_of_its_box_empty() {
        let frame = FakeCamera::new().latest_frame().await.unwrap();
        let circle = FAKE_CAMERA_SHAPES[1];
        assert_eq!(circle.name, "green circle");
        let corner = frame.pixel(circle.left_px + 2, circle.top_px + 2);
        assert_eq!(corner, Some(BACKGROUND_RGB));
        let square = FAKE_CAMERA_SHAPES[0];
        let corner = frame.pixel(square.left_px, square.top_px);
        assert_eq!(corner, Some(square.rgb));
    }

    #[tokio::test]
    async fn frames_are_counted_from_zero() {
        let camera = FakeCamera::new();
        let first = camera.latest_frame().await.unwrap();
        let second = camera.latest_frame().await.unwrap();
        assert_eq!((first.sequence(), second.sequence()), (0, 1));
    }
}

//! The skill that shows the model what the camera sees.

use ap_mcp_core::{
    CameraError, Capability, SafetyClass, Skill, SkillContext, SkillError, SkillInfo, SkillOutput,
};
use async_trait::async_trait;
use serde_json::json;

use super::common::{NoArgs, refused};
use super::picture::picture_for_model;

unit_skill! {
    /// Returns the newest camera frame as a picture.
    GetCameraImage = "get_camera_image"
}

#[async_trait]
impl Skill for GetCameraImage {
    type Args = NoArgs;

    fn info(&self) -> SkillInfo {
        SkillInfo {
            name: Self::NAME,
            description: "Return the newest frame from the server's camera as a picture for \
                you to look at, with its width and height in pixels. A large frame is made \
                smaller. Use it to describe what the vehicle sees or to find something in \
                view. Give a position in the picture in pixels, x from the left edge and y \
                from the top edge. Fails when the camera has sent no picture in the last few \
                seconds.",
            class: SafetyClass::Read,
            capability: Capability::Camera,
        }
    }

    async fn run(&self, ctx: &SkillContext, _args: NoArgs) -> Result<SkillOutput, SkillError> {
        let Some(camera) = &ctx.camera else {
            return Err(refused(Self::NAME, "the server has no camera"));
        };
        let frame = camera.latest_frame().await?;
        let (sequence, frame_width_px, frame_height_px) =
            (frame.sequence(), frame.width_px(), frame.height_px());
        // Shrinking and encoding a large frame takes long enough to hold up other work.
        let picture = tokio::task::spawn_blocking(move || picture_for_model(&frame))
            .await
            .map_err(|error| CameraError::BadFrame(format!("encoding it stopped: {error}")))??;
        let (width_px, height_px) = (picture.width_px, picture.height_px);
        let source = camera.name();
        let mut summary = format!(
            "A {width_px} by {height_px} pixel picture from the {source} camera, frame {sequence}."
        );
        if (width_px, height_px) != (frame_width_px, frame_height_px) {
            summary.push_str(&format!(
                " The camera's frame is {frame_width_px} by {frame_height_px} pixels and was \
                 made smaller."
            ));
        }
        summary.push_str(" Positions in it are in pixels from its top left corner.");
        Ok(SkillOutput {
            summary,
            data: json!({
                "source": source,
                "sequence": sequence,
                "width_px": width_px,
                "height_px": height_px,
                "frame_width_px": frame_width_px,
                "frame_height_px": frame_height_px,
                "mime_type": picture.image.mime_type,
            }),
            images: vec![picture.image],
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use ap_mcp_core::{
        FAKE_CAMERA_HEIGHT_PX, FAKE_CAMERA_WIDTH_PX, FakeBackend, FakeCamera, FrameSource,
        SkillContext, SkillError, SkillOutput,
    };
    use serde_json::json;

    use crate::param_docs::{ParamDocs, tests::sample};
    use crate::skills::builtin_registry;
    use crate::skills::common::testing::readonly;

    async fn look(
        camera: Option<Arc<dyn FrameSource>>,
        args: serde_json::Value,
    ) -> Result<SkillOutput, SkillError> {
        let ctx = SkillContext {
            backend: Arc::new(FakeBackend::new()),
            safety: readonly(),
            motion_wait: Duration::ZERO,
            camera,
        };
        builtin_registry(Arc::new(ParamDocs::fixed(sample())))
            .unwrap()
            .call("get_camera_image", &ctx, args)
            .await
    }

    #[tokio::test]
    async fn the_newest_frame_is_returned_as_one_picture_with_its_size() {
        let camera: Arc<dyn FrameSource> = Arc::new(FakeCamera::new());
        let out = look(Some(Arc::clone(&camera)), json!({})).await.unwrap();

        assert_eq!(out.images.len(), 1);
        let picture = &out.images[0];
        assert_eq!(picture.mime_type, "image/jpeg");
        let decoded = image::load_from_memory(&picture.data).unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (FAKE_CAMERA_WIDTH_PX, FAKE_CAMERA_HEIGHT_PX)
        );
        assert_eq!(
            out.data,
            json!({
                "source": "fake",
                "sequence": 0,
                "width_px": 640,
                "height_px": 480,
                "frame_width_px": 640,
                "frame_height_px": 480,
                "mime_type": "image/jpeg",
            })
        );
        assert!(
            out.summary
                .starts_with("A 640 by 480 pixel picture from the fake camera, frame 0."),
            "{}",
            out.summary
        );

        let again = look(Some(camera), json!({})).await.unwrap();
        assert_eq!(again.data["sequence"], 1);
    }

    #[tokio::test]
    async fn without_a_camera_the_tool_is_refused() {
        let e = look(None, json!({})).await.unwrap_err();
        assert!(matches!(e, SkillError::Refused { .. }), "{e:?}");
        assert!(e.to_string().contains("has no camera"), "{e}");
    }

    #[tokio::test]
    async fn it_takes_no_arguments() {
        let camera: Arc<dyn FrameSource> = Arc::new(FakeCamera::new());
        let e = look(Some(camera), json!({"zoom": 2})).await.unwrap_err();
        assert!(matches!(e, SkillError::InvalidArgs { .. }), "{e:?}");
    }
}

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

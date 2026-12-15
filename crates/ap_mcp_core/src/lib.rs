//! Vehicle state, the backend trait and the skill registry shared by every part of AP_MCP.

mod backend;
mod camera;
mod error;
#[cfg(any(test, feature = "test-util"))]
mod fake;
#[cfg(any(test, feature = "test-util"))]
mod fake_camera;
mod profile;
mod registry;
mod safety;
mod skill;
mod state;

pub use backend::{Capability, VehicleBackend, VehicleSelector};
pub use camera::{Frame, FrameSource};
pub use error::{BackendError, CameraError, RegistryError, SkillError};
#[cfg(any(test, feature = "test-util"))]
pub use fake::{FAKE_SYSTEM_ID, FakeBackend};
#[cfg(any(test, feature = "test-util"))]
pub use fake_camera::{
    FAKE_CAMERA_HEIGHT_PX, FAKE_CAMERA_SHAPES, FAKE_CAMERA_WIDTH_PX, FakeCamera, PatternShape,
};
pub use profile::Profile;
pub use registry::{SYSTEM_ID_ARG, SkillRegistry, ToolDescriptor};
pub use safety::{Limits, PROTECTED_PARAMETER_PREFIXES, Safety};
pub use skill::{Image, SafetyClass, Skill, SkillContext, SkillInfo, SkillOutput};
pub use state::{
    Attitude, Battery, FirmwareVersion, GlobalPosition, Gps, Health, HomePosition, LinkInfo,
    LocalPosition, MissionItem, MoveTarget, Parameter, ReleaseType, StatusMessage, VehicleKind,
    VehicleState, VehicleSummary,
};

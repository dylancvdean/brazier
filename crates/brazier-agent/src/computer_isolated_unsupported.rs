//! The isolated desktop is only available on Linux.

use brazier_protocol::computer_types::{
    ComputerAction, ComputerActionResult, ComputerActionStatus, ComputerViewport,
};

use crate::{computer_browser::ActionCancel, computer_desktop::result};

/// [`Self::start`] always fails, so nothing ever holds one.
#[non_exhaustive]
pub struct IsolatedDesktop;

pub fn missing_requirement() -> Option<String> {
    Some("The isolated desktop is only available on Linux.".into())
}

impl IsolatedDesktop {
    pub async fn start(_: &ComputerViewport) -> Result<Self, String> {
        Err(missing_requirement().unwrap_or_default())
    }

    pub async fn is_alive(&self) -> bool {
        false
    }

    pub async fn execute(
        &self,
        _: &ComputerAction,
        _: &ComputerViewport,
        _: u64,
        _: Option<&ActionCancel>,
    ) -> ComputerActionResult {
        result(ComputerActionStatus::Refused, missing_requirement())
    }

    pub async fn stop(&self) {}
}

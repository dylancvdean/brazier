//! Wire types and pure payload transformations shared by Brazier components.

pub mod agent_types;
pub mod automations;
pub mod computer_types;
pub mod desktop;
pub mod execution_location;
pub mod knowledge_packs;
pub mod message_format;
#[cfg(feature = "pairing")]
pub mod nearby;
#[cfg(feature = "pairing")]
pub mod pairing_code;
pub mod progress;
pub mod prompts;
pub mod types;

mod serde_util;

pub mod thinking;

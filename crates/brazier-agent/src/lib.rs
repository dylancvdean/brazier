//! Agent policy, isolation, worktree, and execution components.

#[cfg(feature = "execution")]
mod agent_checks;
pub mod agent_computer;
#[cfg(feature = "execution")]
pub mod agent_exec;
pub mod agent_git_config;
#[cfg(feature = "execution")]
mod agent_git_watch;
pub mod agent_hooks;
pub mod agent_policy;
pub mod agent_rules;
pub mod agent_sandbox;
#[cfg(windows)]
mod agent_sandbox_windows;
pub mod agent_skills;
pub mod agent_tools;
pub mod agent_worktree;

pub mod computer_android;
#[cfg(unix)]
pub mod computer_browser;
#[cfg(not(unix))]
#[path = "computer_browser_unsupported.rs"]
pub mod computer_browser;
pub mod computer_desktop;
#[cfg(feature = "execution")]
pub mod computer_exec;
pub mod computer_fara;
pub mod computer_ios;
#[cfg(target_os = "linux")]
pub mod computer_isolated;
#[cfg(not(target_os = "linux"))]
#[path = "computer_isolated_unsupported.rs"]
pub mod computer_isolated;
#[cfg(target_os = "linux")]
mod computer_keys;
#[cfg(target_os = "linux")]
mod computer_outputs;
pub mod computer_policy;
#[cfg(target_os = "linux")]
pub mod computer_portal;
#[cfg(target_os = "linux")]
pub mod computer_x11;

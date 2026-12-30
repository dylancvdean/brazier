//! Agent policy, isolation, worktree, and execution components.

#[cfg(feature = "execution")]
mod agent_checks;
pub mod agent_computer;
#[cfg(feature = "execution")]
pub mod agent_exec;
pub mod agent_git_config;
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

/// Another test can fork while a fixture is being written, keeping an inherited
/// writer open until exec. Probe only the fixture, never replay a device action.
#[cfg(all(test, unix))]
fn write_test_driver(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    use std::{fs, io, os::unix::fs::PermissionsExt, process::Command, time::Duration};
    fs::write(
        path,
        format!("#!/bin/sh\n[ \"$1\" = --fixture-ready ] && exit 0\n{contents}\n"),
    )?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    for delay in [5, 10, 25, 50, 100, 200, 0] {
        match Command::new(path).arg("--fixture-ready").status() {
            Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy && delay != 0 => {
                std::thread::sleep(Duration::from_millis(delay));
            }
            result => {
                assert!(
                    result?.success(),
                    "failed to start fixture {}",
                    path.display()
                );
                return Ok(());
            }
        }
    }
    unreachable!()
}

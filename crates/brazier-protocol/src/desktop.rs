use std::path::PathBuf;

/// Launch a desktop background process without opening a Windows console.
/// Keep standard handles configurable for daemon lifetime and helper IPC.
pub fn background_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let command = std::process::Command::new(program);
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = command;
        command.creation_flags(CREATE_NO_WINDOW);
        command
    };
    command
}

/// Token store shared by the MCP client and the agent sandbox denylist.
pub const MCP_CREDENTIALS_FILE: &str = "mcp-credentials.json";

pub fn default_data_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("BRAZIER_DATA_DIR") {
        return PathBuf::from(path);
    }
    #[cfg(target_os = "windows")]
    if let Some(path) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(path).join("Brazier");
    }
    #[cfg(target_os = "macos")]
    if let Some(path) = std::env::var_os("HOME") {
        return PathBuf::from(path).join("Library/Application Support/Brazier");
    }
    if let Some(path) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(path).join("brazier");
    }
    if let Some(path) = std::env::var_os("HOME") {
        return PathBuf::from(path).join(".local/share/brazier");
    }
    PathBuf::from(".brazier")
}

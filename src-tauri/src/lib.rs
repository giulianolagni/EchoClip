//! Tauri desktop shell for EchoClip.

#[tauri::command]
fn get_version() -> String {
    echoclip_core::version().to_string()
}

/// Builds and runs the desktop application, exiting with status 1 on startup failure.
pub fn run() {
    let result = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![get_version])
        .run(tauri::generate_context!());

    if let Err(error) = result {
        eprintln!("failed to run EchoClip: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_version_returns_core_version() {
        assert_eq!(get_version(), echoclip_core::version());
    }
}

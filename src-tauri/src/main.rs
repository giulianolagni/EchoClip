#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Must be handled before any Tauri or WebView2 initialization.
    if args.iter().any(|arg| arg == "--mcp") {
        return match echoclip_core::mcp::run_stdio_cli(args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("echoclip: MCP server failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    echoclip_lib::run();
    ExitCode::SUCCESS
}

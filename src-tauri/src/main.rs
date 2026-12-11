// Prevents an extra console window on Windows in release. Harmless on macOS.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // `2DO --validate` checks the store and exits without opening a window.
    // Useful straight after a hand-edit, before relaunching properly.
    if args.iter().any(|a| a == "--validate") {
        std::process::exit(twodo_lib::validate_cli());
    }
    // `2DO --migrate` opens the store the way the app does — upgrading an
    // older layout if it finds one — and reports, again with no window.
    if args.iter().any(|a| a == "--migrate") {
        std::process::exit(twodo_lib::migrate_cli());
    }
    twodo_lib::run()
}

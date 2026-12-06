// A GUI-subsystem exe on Windows: a double-click flashes no console. `gate view` runs it with
// piped stdout/stderr for shots, info and --wait (design section 1).
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    // The exe itself double-clicked: a window that says how to open a file.
    if std::env::args_os().len() == 1 {
        std::process::exit(gate_view::window::run_without_file());
    }
    std::process::exit(gate_view::cli::run(std::env::args_os()));
}

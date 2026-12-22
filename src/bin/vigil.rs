//! Vigil.exe — the Windows service, setup / management console, command-line tool and tray icon
//! in one program file (see [`vigil::app_main`]).

fn main() {
    std::process::exit(vigil::app_main());
}

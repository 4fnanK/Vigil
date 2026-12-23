# Building Vigil

This guide covers building the program from source, running it safely while you develop, the test
and measurement scripts, and how releases are published. To simply use the program, download the
ready-made file from the
[latest release](https://github.com/4fnanK/Vigil/releases/latest) instead
(see the [README](../README.md#quick-start)).

## Requirements

- **Windows 10 or 11, x64.** The program uses the Win32 API directly and builds only for Windows.
- **Rust through [rustup](https://rustup.rs),** the stable toolchain for the MSVC host
  (`stable-x86_64-pc-windows-msvc`), version **1.88 or newer**. The crate uses edition 2024 and
  declares `rust-version = "1.88"`.
  - The components `rustfmt` and `clippy` are needed by `scripts\build.ps1`.
  - The target `x86_64-pc-windows-msvc` is the default on an MSVC host.
- **Visual Studio Build Tools** (or Visual Studio) with the **Desktop development with C++**
  workload, which provides the MSVC compiler and linker and the **Windows SDK**. The Rust MSVC
  toolchain uses this linker.
- **Git**, to clone the repository.
- **PowerShell 5.1 or newer** for the scripts in `scripts\`.

A typical setup on a fresh PC:

```powershell
winget install --id Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
winget install --id Rustlang.Rustup
rustup default stable-x86_64-pc-windows-msvc
rustup component add rustfmt clippy
```

No other tools are needed. `build.rs` writes the icons, version information and application
manifest into the executable itself, so `rc.exe` is not required. The C runtime is linked
statically through `.cargo/config.toml` (`+crt-static`), so the program does not need the
Visual C++ Redistributable.

## Get the source

```powershell
git clone https://github.com/4fnanK/Vigil.git
cd Vigil
```

## Build the release with `scripts\build.ps1`

```powershell
.\scripts\build.ps1
# or, when script execution is restricted:
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build.ps1
```

The script runs these steps in order and stops at the first failure:

| Step | Command |
|---|---|
| 1. Formatting | `cargo fmt --all -- --check` |
| 2. Type check | `cargo check --all-targets` |
| 3. Tests | `cargo test --all-targets` |
| 4. Lints | `cargo clippy --all-targets -- -D warnings` |
| 5. Release build | `cargo build --release --target x86_64-pc-windows-msvc --bin vigil` |

It then writes the release folder, `dist\` by default:

| File | Content |
|---|---|
| `Vigil_<version>.exe`, for example `Vigil_2.1.0.exe` | The whole program in one file: setup and management menu, service, command-line tool and tray icon. The version comes from `Cargo.toml`. |
| `SHA256SUMS.txt` | The SHA-256 of every file in the folder, one `<hash> *<file>` line each |
| `README.md`, `LICENSE` | Copied from the repository |

Finally it checks the result:

- `Vigil_<version>.exe version` must print the version from `Cargo.toml`;
- `help` must work.

The script installs nothing and never touches a service. The exit code is 0 on success and the
failing cargo exit code (or 1) otherwise. If an error has a likely fix, the script prints a hint,
such as `cargo fmt --all` or `rustup component add clippy`.

### Parameters

| Parameter | Meaning |
|---|---|
| `-OutDir <folder>` | Release folder instead of `<repo>\dist`. It must be a dedicated folder: not a drive root, not the repository root, not a junction or symbolic link. The default `dist\` is recreated on every run. A different folder must be empty, or contain only release files (`Vigil_*.exe`, `SHA256SUMS.txt`, `README.md`, `LICENSE`). |
| `-SkipChecks` | Only run the release build (step 5) and skip formatting, check, tests and clippy. Meant for quick local iterations. |

The script also respects `CARGO_TARGET_DIR`, and it adds `%USERPROFILE%\.cargo\bin` to `PATH` when
cargo is installed there but not on the path.

## One program file

The program is a single executable, built from `src/bin/vigil.rs` (Cargo package and binary
`vigil`). Released, it is called `Vigil_<version>.exe`; installed, it is always
`C:\Program Files\Vigil\Vigil.exe`. The arguments decide what it does (`vigil::app_main` in
`src/lib.rs`):

| Started as | Role |
|---|---|
| `Vigil.exe` by the Service Control Manager | The Windows service |
| `Vigil.exe` (double-click) or `Vigil.exe setup` | The setup, or the management menu when Vigil is installed |
| `Vigil.exe <command>` | The command-line tool (`help` lists the commands) |
| `Vigil.exe tray` | The tray icon, started by the service in the owner's session |
| `Vigil.exe --lock` | The lock helper, started by the service in a user's session |
| `Vigil.exe --screenshot` | The screen capture helper for `/screenshot`, started by the service in the console session; it writes one JPEG to its standard output and exits |

`build.rs` delay-loads 21 DLLs (`DELAY_LOAD_DLLS`), so each role maps only what it uses: the
window, graphics and COM libraries (`user32.dll`, `imm32.dll`, `gdi32.dll`, `ole32.dll` and
others) are never loaded by the service, and the network, TLS and event-log libraries
(`ws2_32.dll`, `secur32.dll`, `crypt32.dll`, `wevtapi.dll` and others) are never loaded by the tray
icon. A unit test in `build.rs` pins the list, so a change to it must be deliberate.

The screenshot helper's JPEG encoding uses the `windows` crate (features `Win32_Graphics_Imaging`,
`Win32_System_Com_StructuredStorage`, `Win32_System_Ole`, `Win32_System_Variant`) and
`windows-core` directly; the wake-up mouse move uses the `windows-sys` feature
`Win32_UI_Input_KeyboardAndMouse`. Like the Wi-Fi name lookup, this code runs only in a helper
process, never in the service.

## Building with cargo

The release build by hand, exactly as `build.ps1` does it:

```powershell
cargo build --release --target x86_64-pc-windows-msvc --bin vigil
# result: target\x86_64-pc-windows-msvc\release\vigil.exe
```

During development:

```powershell
cargo build                     # debug build, target\debug\vigil.exe
cargo check --all-targets
```

Two related notes:

- **Installing a development build.** `vigil.exe install` refuses to register the service from a
  folder that other accounts can change, such as `target\`, because a LocalSystem service must not
  run from there. Start the built exe without arguments instead: setup copies it to
  `C:\Program Files\Vigil\Vigil.exe` and protects the folder.
- **Icons.** `assets\vigil.ico` (16 to 256 px) and `assets\vigil-off.ico` (16 to 48 px, used by the
  tray while the service is stopped), and the previews `assets\vigil-256.png` and
  `assets\vigil-off-48.png`, are drawn from code by `cargo run --example icongen`: a white paper
  plane with a dashed trail on a blue shield, and a grey shield with the plane struck through for
  the stopped state. `build.rs` embeds
  both icons into the executable. Frames of 48 px and smaller are stored as uncompressed bitmaps
  (DIBs) and the larger ones as PNG: Windows decodes a PNG icon frame through its image codecs,
  which would stay loaded in the tray icon for good. Run `icongen` again after changing the
  artwork, and `cargo test --example icongen` to check the result against the resource writer in
  `build.rs`.

## Console mode

The `console` command runs the complete service in the foreground, in a terminal. Console mode
**always simulates** shutdown, restart, sleep, hibernate, lock, logout and Tailscale Up/Down; the
`--dry-run` flag is accepted only for clarity. Use a separate data folder so the installed service
and its settings are never touched:

```powershell
cargo run --bin vigil -- console --data-dir .\data
```

How it behaves:

- **Without a bot token,** Telegram is disabled: the login monitors run and alerts are queued in
  `.\data\queue.json`.
- **Reading the Windows Security log needs an elevated prompt.** Without elevation, the login
  monitor reports an access error, and everything else still works.
- **Stopping.** Ctrl+C stops the console. So does the end of the input, or a line that is just
  `quit` or `exit`.
- **The installed service.** While it is running, the console refuses to use the default data
  folder.
- **Screenshots** are real in console mode (they change nothing). The console runs as your own
  account, so `/screenshot` captures your own session and cannot show the lock screen; the
  installed service can. `cargo run --bin vigil -- screenshot --out shot.jpg` takes one without
  Telegram and prints the helper's time and memory.

To try the bot end to end, use a **separate test bot**. Two programs polling the same bot token
get `409 Conflict` from Telegram, so never reuse the token of an installed copy that is running.

```powershell
New-Item -ItemType Directory -Force .\data | Out-Null
Set-Content .\data\token.txt '123456789:AAH...'        # token of your test bot
cargo run --bin vigil -- set-owner --telegram-id 123456789 --data-dir .\data
cargo run --bin vigil -- console --data-dir .\data --token-file .\data\token.txt --stdin-commands
```

- `--token-file` reads a plain-text token. Instead, you can store an encrypted token in the folder
  with `set-token --data-dir .\data`; `console --data-dir .\data` then uses it.
- `set-owner --telegram-id` authorizes your Telegram account in `.\data\settings.json`. With
  `--data-dir`, these commands need no elevation.
- With `--stdin-commands`, each line you type goes to the bot as a message from the first paired
  account, such as `/status` or `/tailscale up`. A line starting with `cb:` is a button press, such
  as `cb:nav:feat`, which opens the features screen. The replies appear in that account's Telegram
  chat with the test bot.
- `.\data\`, `token.txt` and `settings.json` are listed in `.gitignore`, so a test token is not
  committed by accident.

## Tests

```powershell
cargo test --all-targets
```

This runs the unit and integration tests of the library, the binary and the `icongen` example.
The tests use mocks and temporary folders. They **never** shut down, restart, sleep, hibernate,
lock or log off the PC, never change Tailscale, and never touch an installed copy of the service.

Some tests are marked `#[ignore]` because they probe the real PC: event-log access, network,
battery and Tailscale status, a real screen capture (in process and through the helper, which
needs an interactive desktop and a built `target\<profile>\vigil.exe`), and HTTPS connections
to api.telegram.org, badssl.com and httpbin.org without a bot token, which needs internet
access. Run them with:

```powershell
cargo test --all-targets -- --include-ignored
```

They do not change the PC's state, but two of them write test entries:

- one writes a test event (source `VigilSpinTest`) to the Application event log;
- one makes failed SSH logins for the non-existent user `vigil-spin-test` against the local
  `sshd`. If the service is installed, it reports these as failed SSH logins.

### `scripts\test.ps1`

```powershell
.\scripts\test.ps1               # cargo test --all-targets, then the installed service's selftest
.\scripts\test.ps1 -Ignored      # also run the #[ignore] live tests (-- --include-ignored)
.\scripts\test.ps1 -NoSelftest   # skip the selftest
```

After the tests, when the Vigil service is installed, the script runs the installed
`Vigil.exe selftest`, which changes nothing. Run the script from an elevated PowerShell
so the selftest can read the protected data folder. It prints a summary table and exits with 0
when everything passed and 1 otherwise.

## Measuring the footprint

`scripts\measure.ps1` samples the **installed** service, found through the Service Control
Manager, and every running tray icon (the same `Vigil.exe`, in the user sessions). It only reads
process counters and never changes anything:

```powershell
.\scripts\measure.ps1                                    # 300 s, one sample every 5 s
.\scripts\measure.ps1 -Seconds 600 -IntervalSeconds 5 -OutFile .\measure.md
```

| Parameter | Default | Meaning |
|---|---|---|
| `-Seconds` | `300` | How long to measure (10 … 86400) |
| `-IntervalSeconds` | `5` | Sampling interval (1 … 3600) |
| `-OutFile` | — | Also write the Markdown result to this file |

The result is a Markdown table with these values for each process (`Vigil.exe (service)` and
`Vigil.exe tray (session N)`):

- the average CPU % over the run and the highest CPU % of any single interval;
- private bytes and working set (minimum, average and maximum);
- thread and handle counts.

It needs no administrator rights: when the CPU time of the LocalSystem service cannot be read
directly, it uses `Win32_Process` instead. Leave the PC idle while measuring to get the idle
footprint. The exit code is 1 if the service is not running.

## Continuous integration

`.github/workflows/ci.yml` runs `scripts\build.ps1` on `windows-latest` for every push to `main`,
for every pull request and on manual start. It uploads `Vigil_<version>.exe` and
`SHA256SUMS.txt` as a build artifact named `Vigil-<commit>`.

## Making a release

Releases are built and published by `.github/workflows/release.yml`:

1. Set the new version in `Cargo.toml` (`version = "X.Y.Z"`) and add an entry to `CHANGELOG.md`.
   Commit both.
2. Create a tag that matches the version exactly, with a leading `v`, and push it:

   ```powershell
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```

3. The workflow then runs on `windows-latest`:
   - it runs `scripts\build.ps1` (all checks, tests and the release build);
   - it checks that `Vigil_X.Y.Z.exe version` matches the tag, and fails if, for example, the tag
     is `v2.2.0` but `Cargo.toml` says `2.1.0`;
   - it publishes the GitHub Release `Vigil vX.Y.Z` with the assets `Vigil_X.Y.Z.exe` and
     `SHA256SUMS.txt`. The release text comes from `.github/RELEASE_NOTES.md`; update it for the
     new version before you tag.

To rebuild and publish an existing tag again, start the **Release** workflow by hand and enter the
tag, for example `v2.1.0`.

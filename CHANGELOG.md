# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [2.1.0] - 2026-12-23

### Added

- **`/screenshot`** (also the **Screenshot** button in the main menu): a picture of everything the
  PC's display shows, all monitors as one image. It also captures the lock screen, the sign-in
  screen and Windows security prompts (UAC), so you can see what the PC shows even when nobody is
  signed in. It works while the display is switched off and never wakes it; the picture then
  takes a few seconds longer. When the picture would be completely black (laptop lid closed,
  monitor unplugged, or protected content on the screen), Vigil sends an explanation instead,
  with a **Wake Display and Retry** button.
- **`/screenshot file`** sends the same picture as a JPEG file: full resolution, not recompressed
  by Telegram. A picture beyond Telegram's photo limits is sent as a file automatically.
- How a screenshot is handled:
  - It is taken by a short-lived helper process (`Vigil.exe --screenshot`, the same program file)
    in the session the display shows. The helper peaks at about 2.7 MB of private memory at
    1920×1080 and exits after the capture; the idle service does not grow.
  - The picture exists only in memory and is never written to disk. The photo in the chat is
    deleted by the chat auto-clean like any other reply.
  - Every request is recorded in `security.log`.
  - A `/screenshot` older than 5 minutes, or a Screenshot button press that Telegram kept while
    Vigil was offline, is not carried out.
- New feature switch **Screenshot** (`screenshot`, on by default). There are now eleven feature
  switches.
- `Vigil.exe screenshot [--wake] [--out FILE]`: takes a screenshot exactly the way `/screenshot`
  does and prints the screen size, the captured desktop, the time and the helper's peak memory.
  `--out` saves the JPEG; nothing else ever writes a screenshot to disk.

### Changed

- **Telegram screens:** a small set of emoji on titles, sections and the main menu, one each, in
  the same layout as the alerts (for example **📊 System Status**, **🧠 CPU** and **[🔌 Shutdown]**).
- **New icon:** a white paper plane with a dashed trail climbs over a sky-blue shield: Vigil
  watches the PC and reports to Telegram. While the service is not running, the tray shows a grey
  shield with the plane struck through. The 16, 20, 24 and 32 px frames are tuned by hand, so the
  plane stays sharp in the notification area.
- **Helper processes start without a console.** Vigil's own helpers (lock, Wi-Fi name,
  performance, screenshot) and the Tailscale command-line tool no longer get a hidden console
  each. That saves a `conhost.exe` process of about 1.3 MB private memory per run.
- **Tailscale status without `tailscale.exe`.** The status is read from the Tailscale service's
  own local interface (a named pipe) in a few milliseconds. `tailscale.exe`, a process of about
  50 MB peak commit plus a console, is only started for Up and Down, or once when that read fails.
  During `/tailscale up` the status is checked every half second instead of every 2 seconds.
- **Lighter tray icon.**
  - About 0.3 MB less private memory, 10 fewer DLLs and one thread fewer. The tray no longer
    loads the network, TLS and event-log libraries that only the service needs, nor the Windows
    image codecs: the icon frames up to 48 px are now stored as plain bitmaps.
  - It runs with EcoQoS, except while a menu or dialog is open, and gives freed heap memory back
    after menus and refreshes.
  - **Open Dashboard** opens the browser through a separate, short-lived `explorer.exe`. Opening
    the link inside the tray loaded about 2.5 MB and 30 DLLs into it for the rest of the session.
- **Quieter, smaller service.**
  - One permanent thread fewer: the thread that starts the service now exits once the service
    runs. Service controls (stop, sleep, resume, sign-ins) are handled on a short-lived thread.
  - The notification sender no longer wakes up every hour while the queue is empty.
  - Without OpenSSH Server, its missing event logs are looked for once an hour and when the
    settings change, instead of six times an hour.
  - During a burst of events (a password-guessing attempt, for example) the login history file
    is written at most every 30 seconds instead of every 5. A single sign-in is still written at
    once.
  - **Status → Performance → Status** within 10 seconds reuses the measurement instead of starting
    the performance helper again (about one second and 2 MB saved). **Refresh** always measures
    again.
  - Fewer libraries at start: the network, TLS, random-number and event-log libraries are
    delay-loaded, so the tray icon never loads them, and `psapi.dll` is no longer used.
    The data folder's permissions are checked without loading `ntmarta.dll`.
  - Smaller steady costs: the 10-minute audit-policy check no longer adjusts the process token
    every time, the buffers kept for reading events are half as large, and each event reads only
    the feature switches it needs instead of a copy of all settings.
- **Uploads.** Requests to Telegram can now carry files. A large body is sent straight from
  memory without a copy, with a time limit that grows with its size: 15 seconds plus one second
  per 16 KiB, at most 10 minutes. On the direct connection an upload that makes no progress for
  15 seconds is stopped.

### Fixed

- The first `/network` after a boot could lose the Wi-Fi name: loading the Wi-Fi libraries from
  disk was measured at 8 seconds, exactly the helper's time limit. The limit is now 15 seconds.

## [2.0.0] - 2026-12-22

### Added

- **Uninstall like any other program.** Vigil is listed in **Settings → Apps → Installed apps**
  (`HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Vigil`) and can be uninstalled there,
  from the tray icon menu (**Uninstall Vigil…**) or from the management menu. All three run the
  new command `Vigil.exe uninstall-app [--yes]`, which asks for administrator rights and a
  confirmation, then removes the service, the tray icons, the program folder, the Installed apps
  entry and anything an earlier version left behind, and puts back the audit policy. The data
  folder is deleted too unless you answer No (the question now defaults to Yes). When the
  uninstall runs from the program folder, the folder is deleted right after the window closes.
- **Automatic upgrade from 1.x.** Version 1 used different internal names (service
  `PredatorRemoteController`, folders `C:\Program Files\Predator` and `%ProgramData%\Predator`,
  tray startup entry `PredatorTray`). The setup finds such an installation, stops and removes its
  service and tray icons, deletes its startup entry and program folder, and moves its data folder
  to `%ProgramData%\Vigil`. The bot token (still readable), Telegram users, settings and history
  are kept, so nobody has to pair again.
- **Tailscale step in the setup.** Step 1 shows whether Tailscale is installed, its version, the
  connection state, the signed-in account and the IP. If it is missing or signed out, the setup
  can open the download page or the sign-in, check again, or continue without Tailscale.
- **Verified lock.** `/lock` and the Lock button wait up to 5 seconds until Windows reports the
  PC locked and reply **PC Locked** (*State: Locked (verified)*) or **Lock Not Confirmed**.
- **Lock state and battery.** The main menu and `/status` show whether the PC is locked
  (*Locked*, *Unlocked* or *No user signed in*); `/status` also shows the battery.
- `Vigil.exe tray` shows the tray icon.
- **New icon:** a blue shield with an amber, watchful eye. While the service is not running, the
  tray shows a grey shield with a closed eye.

### Changed

- **One program file.** The release download is `Vigil_<version>.exe` (for example
  `Vigil_2.0.0.exe`). It is installed as `C:\Program Files\Vigil\Vigil.exe`, which is the service,
  the setup and management menu, the command-line tool, the tray icon (`Vigil.exe tray`) and the
  lock helper in one.
- **New internal names.** Service `Vigil`, data folder `%ProgramData%\Vigil`, log
  `logs\vigil.log`, pipe `\\.\pipe\Vigil`, event-log source `Vigil`, environment variable
  `VIGIL_HTTP_TRANSPORT`.
- **The service starts the tray icon** in the owner's session when it starts and whenever the
  owner signs in. There is no startup entry in the registry anymore.
- **Setup.** A new console look: a framed header, numbered steps, coloured status dots and `[n]`
  choices. Five steps: Tailscale, bot token, Telegram account, install, start. The window of the
  double-clicked file is hidden while the UAC prompt is open and closes once the administrator
  window is up; it only comes back if the prompt is declined. The bot token is pasted visibly
  (also in `set-token`).
- **Management menu.** The options are numbered without gaps: 1 Status, 2 Pair a Telegram
  account, 3 Telegram users, 4 Change the bot token, 5 Open the bot, 6 Update (only when
  available), then Uninstall Vigil and 0 Exit. The status screen shows the service, version,
  running time, Telegram and bot, sign-in alerts, users, tray icon, Tailscale and the folders.
- **Telegram look.** Title Case headings, plain-text buttons and emoji only where they carry
  meaning. The command list no longer says "(immediate)" or "(asks for confirmation)". Alerts and
  notices use Title Case titles, for example **Windows Sign-in**, **Failed SSH Login**,
  **Vigil Online**, and plain `Label: value` lines.
- **`/status`** shows the computer, lock state, battery, uptime, Windows version, the Vigil version
  and running time, the sessions and then the performance block. The service memory, CPU time,
  monitor, audit policy and queue lines and the "Measured over…" footnotes are gone.
- The service also delay-loads `user32.dll` and `imm32.dll`, so it does not load the window
  libraries that only the tray icon needs.

### Fixed

- **One alert per sign-in after an automatic restart sign-on.** When Windows signs the account in
  by itself after an update or restart and locks it right away, only the unlock is reported, not
  a second sign-in. A new sign-in at the PC is held back for up to 20 seconds for this.
- The one-step hash check in the README looked for the wrong file name in `SHA256SUMS.txt`.

### Removed

- The separate tray program file and the build feature that embedded it, and the
  `extract-tray` command.
- The tray startup value in `HKLM\…\Run` (removed during the upgrade) and the matching
  "Tray autostart" check of `selftest`.

## [1.1.0] - 2026-12-13

### Added

- **`/performance`** (also `/perf`, the **📈 Performance** button and the top of `/status`):
  - A live snapshot of CPU (total, user, kernel, available) and every GPU. Each GPU shows its
    name, busiest engine, temperature and memory, numbered like Task Manager.
  - Memory, temperatures (ACPI thermal zones and GPUs, in °C and °F) and every drive: used and
    free space, model, SSD/HDD/RAID, active time and read/write speed.
  - Network upload and download rates.
  - Everything is detected live on any PC, with nothing hardcoded.
- The snapshot is measured on demand by a short-lived helper process: about 1 second and about
  2 MB, then it exits. The service never loads the graphics or counter libraries, and nothing
  runs between calls.
- New feature switch **Performance Information** (`performance_info`, on by default) and the
  command-line command `performance`.

## [1.0.2] - 2026-11-30

### Fixed

- False **FAILED WINDOWS LOGIN** alerts with the user *(unknown)*: Windows Hello logs a failed
  logon without an account name whenever it does not recognise a face or finger, for example when
  a browser shows a "Verify it's you" prompt. These are no longer reported.
- A single sign-in could be reported twice as **NEW WINDOWS LOGIN** (*Cached credentials*): the
  second one was a program verifying the user (browser password manager, passkey, Windows Hello).
  Logons made by ordinary programs, and repeated logons of an account that is signed in and not
  locked, are no longer reported as sign-ins. Locking the PC (event 4800), the screen saver (4802)
  and signing out reset this, so the next unlock is still reported.
- Failed password checks by a program are reported only as a burst (10 within 10 minutes), as a
  possible password-guessing attempt.

## [1.0.1] - 2026-11-27

### Changed

- The project is now called **Vigil** (it was released as *Predator Remote Controller*). The
  download is `Vigil.exe`, and the setup, tray icon, bot menus and alerts use the new name.
- Existing installations update in place: run the new `Vigil.exe` and choose **Update** in the
  management menu. The service, its folders, the bot token, paired accounts and settings are
  unchanged.

## [1.0.0] - 2026-11-27

First public release (as Predator Remote Controller).

### Added

- **Single-file release.** `Vigil.exe` contains the Windows service, the setup,
  the management menu, the command-line tool and the tray icon.
- **Guided setup.** It runs after a double-click and a UAC prompt:
  - the bot token is entered hidden, checked with Telegram and stored encrypted with DPAPI;
  - the first Telegram account is paired as Admin;
  - the program files are installed, SHA-256 verified;
  - the service, the logon audit policy and the tray autostart are set up;
  - Tailscale is checked.
- **Unattended installation** with `setup --token-file F --telegram-id ID --yes`.
- **Management menu** when the program is started again: status, pairing, users, change token,
  update (with automatic rollback), open the bot, uninstall.
- **Login alerts** from the Windows Security log (4624, 4625, 4634, 4647, 4778, 4779, 1102) and the
  OpenSSH logs: Windows sign-ins, unlocks, Remote Desktop connects and disconnects, sign-outs,
  failed sign-ins, SSH logins, failed SSH logins, closed SSH sessions and a cleared Security log.
  Failed-login alerts are rate-limited, with a summary of the suppressed ones.
- **Telegram control panel** with commands and inline buttons:
  - status, network, battery and login history;
  - feature switches;
  - lock and logout, which run at once;
  - shutdown, restart, sleep and hibernate behind a one-time confirmation that expires.
- **Tailscale management.** Up starts the Tailscale service and app and connects; Down
  disconnects, closes the app and stops the service. This makes Remote Desktop and SSH reachable
  over the tailnet on demand.
- **Several Telegram accounts.** Up to 20, with the roles Admin and User. Accounts are added with
  one-time 8-digit pairing codes from the tray, the menu or `pair`, by sending `/pair CODE` or
  opening a deep link. Admins can remove accounts with `/users`, and the other users are told about
  every change.
- **Offline queue.** Alerts are kept on disk and delivered late with their original time. Commands
  and button presses that arrive late are not carried out.
- **Chat auto-clean.** Menus, replies and status notices are deleted automatically, and `/clear`
  deletes them at once. Login and security alerts stay.
- **Tray icon** with status, quick feature toggles, pairing, the user list and service start and
  restart.
- **Small idle footprint.** About 2.4 MB of private memory and about 5 wake-ups per minute, through:
  event-driven threads, event-log subscriptions with bookmarks, a direct HTTPS client on Windows
  SChannel, delay-loaded DLLs, a statically linked C runtime and EcoQoS.
- **Build and release tooling.** `scripts/build.ps1`, `scripts/test.ps1` and `scripts/measure.ps1`,
  CI on GitHub Actions, and tag-triggered releases with SHA-256 checksums.

[2.1.0]: https://github.com/4fnanK/Vigil/releases/tag/v2.1.0
[2.0.0]: https://github.com/4fnanK/Vigil/releases/tag/v2.0.0
[1.1.0]: https://github.com/4fnanK/Vigil/releases/tag/v1.1.0
[1.0.2]: https://github.com/4fnanK/Vigil/releases/tag/v1.0.2
[1.0.1]: https://github.com/4fnanK/Vigil/releases/tag/v1.0.1
[1.0.0]: https://github.com/4fnanK/Vigil/releases/tag/v1.0.0

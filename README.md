# Vigil

[![CI](https://github.com/4fnanK/Vigil/actions/workflows/ci.yml/badge.svg)](https://github.com/4fnanK/Vigil/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/4fnanK/Vigil)](https://github.com/4fnanK/Vigil/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Watch and control your Windows PC from a private Telegram bot. Vigil is a small native Windows
service, written in Rust and shipped as one file of about 2.5 MB. It
sends you an instant Telegram alert when someone signs in to the PC, whether at the keyboard, over
Remote Desktop or over SSH. From your phone you can then check the PC, see its screen, lock it,
shut it down, and, most usefully, **turn Tailscale on and off**, which makes the PC reachable for
Remote Desktop and SSH from anywhere without port forwarding. At idle it uses about 2.4 MB of
private memory and practically no CPU.

Licensed under the [MIT License](LICENSE).

---

## Contents

- [Features](#features)
- [Why Tailscale?](#why-tailscale)
- [Quick start](#quick-start)
- [Management menu](#management-menu)
- [Telegram bot: commands and buttons](#telegram-bot-commands-and-buttons)
- [Alerts](#alerts)
- [Chat auto-clean](#chat-auto-clean)
- [Offline behaviour](#offline-behaviour)
- [Multiple users and pairing](#multiple-users-and-pairing)
- [Tray icon](#tray-icon)
- [Command-line reference](#command-line-reference)
- [Settings](#settings)
- [Files and locations](#files-and-locations)
- [Resource usage](#resource-usage)
- [Security](#security)
- [Building from source](#building-from-source)
- [Troubleshooting](#troubleshooting)
- [Architecture](#architecture)
- [Contributing](#contributing)
- [License](#license)

---

## Features

- **Real-time login alerts:** Windows sign-ins and unlocks, Remote Desktop connects, reconnects
  and disconnects, sign-outs, failed sign-ins, SSH logins, failed SSH logins, closed SSH
  sessions, and a clearing of the Security log. The alerts come from the Windows Security log
  (events 4624, 4625, 4634, 4647, 4778, 4779 and 1102) and the OpenSSH event logs. One sign-in
  gives one alert.
- **Live performance on demand:** `/performance` (and the end of `/status`) shows CPU, every GPU,
  memory, temperatures, every drive and the network, measured over one second like Task Manager.
  Nothing runs between calls.
- **Screenshot on demand:** `/screenshot` sends a picture of everything the display shows, all
  monitors in one image, including the lock and sign-in screen. It works while the monitor is off
  and does not wake it. `/screenshot file` sends the full-resolution JPEG as a file. The picture
  is never stored on the PC.
- **Remote control from Telegram:** system status with the lock state and battery, network,
  battery and login history. Lock and log off run at once; the lock reply says whether Windows
  really locked the PC. Shutdown, restart, sleep and hibernate wait for a one-time confirmation
  button.
- **Tailscale on demand:** **Up** starts the Tailscale service and app and connects them.
  **Down** disconnects them and closes them again.
- **Several Telegram accounts:** up to 20 accounts with the roles *Admin* or *User*. Each one is
  added with a one-time 8-digit pairing code that is created on the PC.
- **Works offline:** while the PC has no internet, alerts are kept on disk and delivered later
  with their original time. Commands and button presses that arrive late are not carried out.
- **Tidy chat:** menus and replies delete themselves. Login, logout and security alerts stay.
- **Eleven feature switches,** which you can change from Telegram, the tray icon or the command
  line.
- **Tray icon** for your Windows account, with status, feature toggles, pairing and uninstall.
  The service starts it when you sign in.
- **One file with guided setup:** double-click, confirm the UAC prompt, check Tailscale, paste the
  bot token, pair your account. Start the file again for the management menu: update, change the
  token, manage users, uninstall. Vigil is also listed in **Settings → Apps → Installed apps**
  and can be removed there.
- **Light:** no Electron, no .NET, no async runtime and no bundled TLS library. Everything is
  event-driven, with a few wake-ups per minute at idle.
- **Built with security in mind:** there is no remote shell. Telegram input never reaches a shell
  or a command line. The bot token is encrypted with DPAPI, accounts are recognised by their
  numeric Telegram ID, and the bot only works in private chats.

---

## Why Tailscale?

Telegram is good for alerts and buttons, but it cannot show you the PC's desktop or give you a
shell. [Tailscale](https://tailscale.com) can. It puts the PC on your own private, encrypted
network (your *tailnet*) under a stable address, such as `100.64.0.5` or the MagicDNS name
`desktop-01`. Your phone and laptop can reach that address from anywhere, for example over mobile
data, hotel Wi-Fi or another office's network. You do not need port forwarding on the router, and
Remote Desktop and SSH are never exposed to the internet.

Vigil turns Tailscale into a switch you can flip from your phone. Starting Tailscale from
Telegram is the main reason the bot exists:

1. When you need the PC, tap **Tailscale → Up**, or send `/tailscale up`.
2. Vigil then does the following:
   - starts the `Tailscale` Windows service;
   - starts the Tailscale app (`tailscale-ipn.exe`) in the signed-in user's session if it is not
     running;
   - waits until Tailscale is ready and runs a plain `tailscale up`, which leaves your Tailscale
     settings unchanged;
   - replies with every step and the PC's Tailscale IP.
3. Connect with **Remote Desktop** or **SSH** to that address.
4. When you are done, tap **Down**, or send `/tailscale down`. Vigil then:
   - disconnects;
   - closes the Tailscale app;
   - stops the Tailscale service and checks that `tailscaled.exe` has exited.

   The PC then leaves your tailnet, and Tailscale uses no resources until you need it again.

Up and Down run at once, without a confirmation, and only one of them runs at a time. The bot
keeps answering other commands while they run. Telegram itself does not depend on Tailscale, so
you can always bring Tailscale up again.

### Connecting over Tailscale

| | Remote Desktop (RDP) | SSH |
|---|---|---|
| On the PC | Windows **Pro, Enterprise or Education** (Windows Home cannot accept RDP connections), and **Settings → System → Remote Desktop** switched on | The optional Windows feature **OpenSSH Server**, with the `sshd` service running |
| On your phone or laptop | The Tailscale app, signed in to the same tailnet, and an RDP client (Windows App / Remote Desktop) | The Tailscale app and any SSH client |
| Connect to | `desktop-01` or `100.64.0.5` | `ssh alex@desktop-01` |

```powershell
mstsc /v:desktop-01          # Remote Desktop from another Windows PC
ssh alex@desktop-01          # SSH with the Windows account name of the PC
ssh alex@100.64.0.5          # the same, using the Tailscale IP
```

You sign in with a Windows account of the PC (its password, or an SSH key). Every connection like
this also produces a login alert (**Windows Sign-in** with *Method: Remote Desktop*, or
**SSH Login**), and so would anybody else's connection.

### Recommended: Run unattended

In the Tailscale app, turn on **Run unattended** (in its settings or preferences).

- **Without it,** Tailscale on Windows only connects while a user is signed in, because the
  Tailscale app does the connecting. With nobody signed in, Up can start the service but cannot
  connect.
- **With it,** Tailscale (and `/tailscale up` from Telegram) also works when nobody is signed in to
  Windows, for example after a reboot or a power cut.

### Before the first Up

- Install [Tailscale for Windows](https://tailscale.com/download/windows) and sign in once on the
  PC. Vigil never signs in for you.
  - If Tailscale still needs a login, the bot shows the login link. Whoever opens that link binds
    the PC to *their* tailnet, so only open it yourself.
  - If your tailnet requires device approval, approve the PC in the Tailscale admin console.
- The first step of the setup checks Tailscale, shows what is missing and can open the download
  page or the sign-in for you. The setup only reads the Tailscale status; it never runs Up or
  Down. Vigil also works without Tailscale: only the `/tailscale` commands need it.
- Down stops the Tailscale service for every user of the PC. It does not change the service's
  startup type, so Tailscale normally starts with Windows again after a reboot.
- Up and Down need the *Tailscale Management* feature, which is on by default.

---

## Quick start

### Requirements

- Windows 10 or 11, 64-bit, and an administrator account for the setup.
- A Telegram account.
- Optional:
  - [Tailscale](https://tailscale.com/download/windows), for remote access;
  - the **OpenSSH Server** feature, for SSH access and SSH alerts;
  - Windows Pro, Enterprise or Education, for incoming Remote Desktop connections.

### 1. Download and check the file

Open the [latest release](https://github.com/4fnanK/Vigil/releases/latest) and download both
files:

| File | What it is |
|---|---|
| `Vigil_<version>.exe`, for example `Vigil_2.1.0.exe` | The whole program in one file: setup, service, management menu, command-line tool and tray icon |
| `SHA256SUMS.txt` | SHA-256 checksums of the release files |

Check the download in PowerShell (use the version you downloaded):

```powershell
cd $HOME\Downloads
Get-FileHash .\Vigil_2.1.0.exe -Algorithm SHA256
Get-Content .\SHA256SUMS.txt
```

The hash must equal the one on the `Vigil_2.1.0.exe` line of `SHA256SUMS.txt` (upper or lower
case does not matter). You can also compare them in one step; `True` means the file is intact:

```powershell
$expected = ((Select-String -Path .\SHA256SUMS.txt -Pattern 'Vigil_.*\.exe').Line -split '\s+')[0]
(Get-FileHash .\Vigil_2.1.0.exe -Algorithm SHA256).Hash -eq $expected
```

> **Windows SmartScreen.** The program is not code-signed, so Windows may show *"Windows protected
> your PC"* when you start it. Once you have checked the hash, click **More info → Run anyway**.

### 2. Create your bot

1. In Telegram, open **[@BotFather](https://t.me/BotFather)**. It is the official bot and has a
   blue check mark.
2. Send `/newbot`. Choose a display name, then a username that ends in `bot`, such as
   `YourPcBot`.
3. BotFather replies with a token that looks like `123456789:AAH...`. Copy it and keep it secret.
4. Recommended: send `/setjoingroups` and choose **Disable**, so nobody can add the bot to a group.

The full guide, including how to replace a token that leaked, is in
[docs/TELEGRAM_SETUP.md](docs/TELEGRAM_SETUP.md).

### 3. Run the setup

Double-click `Vigil_2.1.0.exe`. It asks for administrator rights with the usual User Account
Control (UAC) prompt. Its own small window is hidden while the prompt is open, and the setup
continues in a new administrator window. If you decline the prompt, the window comes back, says
so, and nothing on the PC is changed.

The setup starts with a short header that shows where the program and its settings go:

```
  ┌────────────────────────────────────────────────────────────────┐
  │  VIGIL  ·  Setup                                       v2.1.0  │
  │  Sign-in alerts and remote control of this PC through Telegram │
  └────────────────────────────────────────────────────────────────┘

    Program       C:\Program Files\Vigil
    Settings      C:\ProgramData\Vigil (SYSTEM and administrators only)
```

It then runs five steps:

| Step | What happens |
|---|---|
| **STEP 1 Tailscale** | Explains why Tailscale is useful and shows its state: installed or not, version, connected or not, the signed-in account and the device name. If Tailscale is missing or signed out, you choose: **[1]** open the download page (or the Tailscale sign-in), **[2]** check again, **[3]** continue without Tailscale, **[0]** cancel the setup. Everything except the `/tailscale` commands works without Tailscale. Afterwards the setup asks `Install Vigil now? [Y/n]`; nothing on the PC is changed before you answer. |
| **STEP 2 Telegram bot** | Shows a short BotFather guide and asks for the token. Paste it; it is shown as you paste it. Vigil checks the token with Telegram and shows the bot it belongs to, for example `Connected to @YourPcBot (Your PC).` You get up to 5 attempts, and pressing Enter alone cancels. If a token is already stored on the PC, you are asked `Keep using it?`. The token is stored encrypted with Windows DPAPI in `%ProgramData%\Vigil`, a folder that only SYSTEM and Administrators can open. An existing folder that cannot be trusted is moved aside and never used. |
| **STEP 3 Your Telegram account** | Shows a one-time pairing code and a link (see below). The account that uses it becomes the first **Admin**. If pairing fails, you can try again or continue without an account and pair later from the menu. If accounts are already paired (for example from an earlier version), they are listed and you are asked whether to pair another one. |
| **STEP 4 Install** | Copies the program to `C:\Program Files\Vigil\Vigil.exe` and checks the copy with SHA-256. Only administrators can change that folder. Then registers the `Vigil` service and adds Vigil to **Settings → Apps → Installed apps**. Details are listed below this table. |
| **STEP 5 Start** | Starts the service. The service starts the tray icon in your session, without administrator rights, and the setup waits a few seconds for it to appear. |

In step 4, the setup:

- registers the service with automatic start under LocalSystem. Windows restarts it after 5, 10 or
  30 seconds if it ever crashes;
- makes your Windows account the owner of the tray icon;
- turns on the logon audit policy that login alerts need. The previous policy is saved and put back
  when you uninstall;
- adds the entry in **Installed apps**, from where Vigil can be uninstalled like any other program.

There is no startup entry in the registry: the service itself starts the tray icon whenever it
starts and whenever you sign in.

If Vigil 1.x is installed on the PC, the setup takes it over before step 2; see
[Upgrading from Vigil 1.x](#upgrading-from-vigil-1x).

The pairing step looks like this:

```
Pairing code:  1234 5678
Valid for:     10 min (until 14:35), single use
Role:          Admin

On the phone with the Telegram account to add:
  - open this link and press Start:   https://t.me/YourPcBot?start=pair-12345678
  - or send this message to @YourPcBot:   /pair 12345678
```

On your phone, either open the link and tap **Start**, or send `/pair 1234 5678` to your bot (the
space is optional). The bot answers `✅ Pairing Complete — Paired with DESKTOP-01. Send /menu
to start.` and the setup continues.

At the end, the setup prints a summary and waits for Enter:

```
  Summary
  ──────────────────────────────────────────────────────────────────
    Service       ● Running
    Bot           @YourPcBot
    Telegram users alex (123456789, Admin)
    Tray icon     running
    Tailscale     connected · alex@example.com · 100.64.0.5
    Program       C:\Program Files\Vigil

  Next: open your bot in Telegram and send /menu.
     Start Vigil.exe again at any time to pair more people, manage users, change the bot
     token, update or uninstall.
```

In a console that supports it, the state dots and marks are coloured.

If a step fails, the setup explains why and stops. Nothing is rolled back: fix the problem and
start the program again, and it continues where it stopped.

**Unattended installation.** Run this from an elevated PowerShell. You need a text file that holds
only the token, and your numeric Telegram user ID:

```powershell
.\Vigil_2.1.0.exe setup --token-file C:\path\token.txt --telegram-id 123456789 --yes
```

Delete the token file afterwards. With `--yes` the setup never asks a question; a missing
Tailscale is only noted. On a PC where Vigil 2.x is already installed, the same command updates
the program to this version and applies the given token and user. When it takes over Vigil 1.x, the
token and users of that installation are used, so `--token-file` and `--telegram-id` are not
needed.

### 4. First steps in Telegram

1. Send `/menu` to your bot. You get the control panel described in
   [Telegram bot: commands and buttons](#telegram-bot-commands-and-buttons).
2. Lock the PC and unlock it. A **Windows Sign-in** alert with *Method: Unlock* arrives.
3. Alerts for failed sign-ins are **off by default**, because they can be noisy. Turn them on under
   **Features → Failed Logins**.

---

## Management menu

Start the downloaded file again (or `C:\Program Files\Vigil\Vigil.exe`) and confirm the UAC
prompt. On a PC where Vigil is already installed, you get this menu instead of the setup:

```
  ┌────────────────────────────────────────────────────────────────┐
  │  VIGIL  ·  Manage                                      v2.1.0  │
  │  Installed in C:\Program Files\Vigil  ·  version 2.1.0         │
  └────────────────────────────────────────────────────────────────┘

    Service       ● Running
    Bot           @YourPcBot
    Telegram users 2 paired

    [1]  Status
    [2]  Pair a Telegram account
    [3]  Telegram users (list / remove)
    [4]  Change the bot token
    [5]  Open the bot in Telegram
    [6]  Uninstall Vigil
    [0]  Exit

  ► Choose an option:
```

The options are numbered without gaps. **Update** is only listed when the file you started
differs from the installed one; it is then option 6 and **Uninstall Vigil** becomes option 7.

| Option | What it does |
|---|---|
| **Status** | Shows the service (state and process ID), version and how long it has been running, the Telegram connection and bot, the state of the sign-in alerts, the number of paired Telegram users, the tray icon, a Tailscale summary, and the program and data folders. |
| **Pair a Telegram account** | Asks `Make this account an Admin (can also remove users)? [y/N]`. Then shows a one-time code and link that are valid for 10 minutes, and waits until the new account has used them. Ctrl+C cancels the code. See [Multiple users and pairing](#multiple-users-and-pairing). |
| **Telegram users (list / remove)** | Lists every paired account: ID, role, date added and name. To remove one, type its numeric ID and confirm. That account loses access at once, and the other users are told. The last admin cannot be removed. |
| **Change the bot token** | Asks for a new token, checks it with Telegram and stores it encrypted. If the service is running, offers to restart it so it uses the new token. Paired users stay paired. If the new token belongs to a **different** bot, everybody must open the new bot and tap **Start** once, or Telegram cannot deliver its messages. |
| **Open the bot in Telegram** | Opens `https://t.me/YourPcBot` in your browser. |
| **Update the installed program to x.y.z** | Only shown when the file you started differs from the installed one, for example a newer download. See [Updating](#updating). |
| **Uninstall Vigil** | Asks for confirmation, then removes Vigil. See [Uninstalling](#uninstalling). |
| **0 Exit** | Closes the menu (`q` and `exit` work too). |

### Updating

Download the new `Vigil_<version>.exe`, start it and choose
**Update the installed program to x.y.z**. The update then:

1. copies the new program next to the installed one and checks the copy;
2. stops the service and the tray icons for a few seconds;
3. swaps the file and applies the new version's service configuration, audit policy and
   Installed apps entry;
4. starts the service, which starts the tray icon again.

If the service was running before and the new version does not start, the previous version is
restored automatically. Your token, users, settings and history are kept, because the data folder
is not touched.

### Upgrading from Vigil 1.x

Vigil 1.x used different internal names: the service `PredatorRemoteController`, the folders
`C:\Program Files\Predator` and `%ProgramData%\Predator`, a separate tray program and a startup
entry `PredatorTray`. To upgrade, start `Vigil_2.1.0.exe` like a new installation. The setup
reports *An earlier version of Vigil is installed* and, after you confirm `Install Vigil now?`:

1. stops and removes the old service;
2. stops the old tray icons and removes the old startup entry;
3. moves the old data folder to `%ProgramData%\Vigil`, with the bot token, Telegram users,
   settings, history and the saved audit policy, and renames its log files. The encrypted token
   stays readable;
4. deletes the old program folder.

The setup then continues as usual: step 2 offers to keep the stored token and step 3 shows the
accounts that are already paired, so nobody has to pair again. The logon audit policy is left as
it is; the original that 1.x saved moves with the data folder and is put back when you uninstall.
If `%ProgramData%\Vigil` already exists, the old data folder is left in place and the setup says
so.

### Uninstalling

You can uninstall Vigil in three places:

- **Settings → Apps → Installed apps**: find **Vigil**, then **Uninstall** (also in Control
  Panel → Programs and Features);
- the tray icon menu: **Uninstall Vigil…**;
- the management menu: **Uninstall Vigil**.

All three ask for administrator rights and then for confirmation. The same works from a prompt
with `Vigil.exe uninstall-app`; with `--yes` it removes everything without asking, including the
data folder.

The uninstall first asks `Uninstall Vigil? [y/N]`, then
`Also delete the bot token, Telegram users, settings and logs? (No keeps them) [Y/n]`. Pressing
Enter at the second question deletes them.

It removes:

- the Windows service;
- the running tray icons;
- the program folder `C:\Program Files\Vigil`. When the uninstall runs from that folder, as it
  does from Installed apps and from the tray icon, the folder is deleted a few seconds after the
  window closes;
- the entry in Installed apps;
- anything Vigil 1.x left behind (its service, startup entry and program folder);
- the data folder `%ProgramData%\Vigil`, unless you answered No.

It also puts back the logon audit policy that was saved during the setup.

It keeps:

- the data folder, if you answered No. It holds the token, users, settings, history and logs, so
  you can reinstall later without pairing again;
- the downloaded `Vigil_<version>.exe`;
- any `%ProgramData%\Vigil.untrusted-*` folder that the setup moved aside. Delete it yourself
  when you no longer need it;
- everything else on the PC: Tailscale, OpenSSH, the Remote Desktop settings and all other
  services.

If the audit policy cannot be put back, the uninstall says so. The saved values then stay in
`%ProgramData%\Vigil\audit-backup.json` (also when you chose to delete the data folder), and you
can restore them later from an elevated prompt with the downloaded file:
`.\Vigil_2.1.0.exe audit restore`.

---

## Telegram bot: commands and buttons

The bot only works in **private chats** with paired accounts (see
[Multiple users and pairing](#multiple-users-and-pairing)). Every paired account can use every
command. Admins can also remove other accounts.

A few general rules:

- Commands also work with the bot's name attached, for example `/status@YourPcBot`. The command
  list is registered with Telegram automatically, so it appears in the `/` menu.
- Buttons update the message they belong to. Slash commands send a new message.
- An edited message is never carried out.
- Plain text gets the hint `I only understand commands. Open the control panel with /menu or see
  /help.` with a **[Main Menu]** button.
- An unknown command gets `Unknown command. Send /help for the list of commands.`
- Screens use the same layout as the alerts: one emoji in front of the bold title, then plain
  `Label: value` lines. The section headings of the status and performance screens and the
  main-menu buttons have one emoji each, too. Other buttons (Refresh, Back, Main Menu, Confirm,
  Cancel …) are plain text, and body lines only show the 🟢/🔴/🟡 and 🔒 state markers.

### Commands

| Command | What it does | Confirmation | Needs feature |
|---|---|---|---|
| `/menu`, `/start` | Opens the control panel (main menu) | No | — |
| `/status` | The system status: computer, lock state, battery, uptime, Windows version, Vigil version and running time, signed-in sessions, then the live performance block (see [Status screen](#status-screen)) | No | — (the battery line needs Battery Information, the live block Performance Information) |
| `/performance`, `/perf` | Live performance: CPU, GPUs, memory, temperatures, drives, network (see [Performance screen](#performance-screen)) | No | Performance Information |
| `/screenshot` | A picture of everything the display shows: all monitors as one image, also the lock or sign-in screen (see [Screenshot](#screenshot)) | No | Screenshot |
| `/screenshot file` | The same picture as a JPEG file: full resolution, not recompressed by Telegram | No | Screenshot |
| `/network` | Connection type, Wi-Fi name (SSID), IP address, internet state, VPN | No | Network Information |
| `/battery` | Battery level, charging state, AC power, time left, battery saver | No | Battery Information |
| `/history` | The last 10 login events (Windows and SSH) | No | — |
| `/features` | The feature switches, with toggle buttons | No | — |
| `/tailscale` or `/tailscale status` | The Tailscale screen with **Up** and **Down** buttons | No | Tailscale Management |
| `/tailscale up` | Starts the Tailscale service and app if needed and connects | No | Tailscale Management |
| `/tailscale down` | Disconnects, closes the Tailscale app and stops the Tailscale service | No | Tailscale Management |
| `/lock` | Locks every active session at once, then waits up to 5 seconds until Windows reports the PC locked (see [Lock](#lock)) | No | Power Management |
| `/logout` | Logs off the active user, at once | No | Power Management |
| `/shutdown` | Shuts the PC down 5 seconds after you confirm | **Yes** | Power Management |
| `/restart` | Restarts the PC 5 seconds after you confirm | **Yes** | Power Management |
| `/sleep` | Puts the PC to sleep after you confirm | **Yes** | Power Management |
| `/hibernate` | Hibernates the PC after you confirm | **Yes** | Power Management |
| `/cancel` | Cancels your pending power confirmation. It does not stop a shutdown that has already started. | No | — |
| `/clear` | Deletes menus, replies and your own commands from this chat at once. Login, logout and security alerts stay. | No | — |
| `/users` | Lists the paired Telegram accounts. Admins also get remove buttons. | No | — |
| `/pair CODE` | Pairs a **new** account with a code created on the PC. An account that is already paired gets `This Telegram account is already paired.` | No | — |
| `/help` | All commands, the confirmation rules and the security rules | No | — |

Only shutdown, restart, sleep and hibernate ask for a confirmation. That is deliberate: lock,
logout, screenshots, Tailscale Up/Down, feature switches and removing a user all happen at once.

If a feature is switched off, its commands and buttons reply with, for example,
**Battery Information is disabled** / `Enable it in /features.` and offer the buttons
**[Features] [Back]**.

### Main menu (`/menu`)

```
🖥️ Vigil Remote Control

Computer: DESKTOP-01
Status: 🟢 Online
State: Unlocked
Uptime: 3h 12m

[📊 Status]         [⚡ Performance]
[🌐 Network]        [🔋 Battery]
[📜 Login History]  [⚙️ Features]
[🔌 Shutdown]       [🔄 Restart]
[💤 Sleep]          [🌙 Hibernate]
[🔒 Lock]           [🚪 Log Out]
[🔗 Tailscale]      [📸 Screenshot]
[❓ Help]
```

*State* is `🔒 Locked`, `Unlocked` or `No user signed in`.

| Button | What it does | Confirmation |
|---|---|---|
| 📊 Status | Opens the status screen (same as `/status`) | No |
| ⚡ Performance | Opens the live performance screen (same as `/performance`) | No |
| 🌐 Network | Opens the network screen (same as `/network`) | No |
| 🔋 Battery | Opens the battery screen (same as `/battery`). A PC without a battery shows `No battery detected. This PC runs on AC power.` | No |
| 📜 Login History | Shows the last 10 login events, newest first | No |
| ⚙️ Features | Opens the feature switches | No |
| 🔌 Shutdown | Opens the shutdown confirmation | **Yes** |
| 🔄 Restart | Opens the restart confirmation | **Yes** |
| 💤 Sleep | Opens the sleep confirmation | **Yes** |
| 🌙 Hibernate | Opens the hibernate confirmation | **Yes** |
| 🔒 Lock | Locks every active session at once and reports whether Windows locked the PC | No |
| 🚪 Log Out | Logs off the active user at once and reports the result | No |
| 🔗 Tailscale | Opens the Tailscale screen | No |
| 📸 Screenshot | Sends a picture of the display as a new message (same as `/screenshot`) | No |
| ❓ Help | Opens the help screen | No |

The screens opened by the navigation buttons (and the screenshot caption) carry the button's emoji
on their title; the power buttons open the ⚠️ confirmation.

In dry-run mode, the header also shows
`Dry-run mode: power, lock, logout and Tailscale up/down are simulated.` (see
[Settings](#settings)).

### Status screen

```
📊 System Status

Computer: DESKTOP-01
State: Unlocked
Battery: 85% · Charging
Uptime: 3h 12m
OS: Windows 11 Pro 25H2 (build 26200.7171)
Vigil: v2.1.0 · running for 3h 11m

👤 Sessions
• alex · Console · Active · Unlocked

🧠 CPU: 16.5%
├ User: 9.6%
…

[Refresh]  [Back]
```

The *Battery* line is left out while Battery Information is off (a PC without a battery shows
`None (AC power)`). The performance block at the end is the same as on the
[Performance screen](#performance-screen), with at most 6 drives; it is left out while
Performance Information is off.

### Performance screen

`/performance`, `/perf` and **Performance** measure the PC for one second, the same way Task
Manager does, and show the result. `/status` ends with the same block.

```
⚡ Live Performance · DESKTOP-01

🧠 CPU: 16.5%
├ User: 9.6%
├ Kernel: 6.9%
└ Available: 83.5%

🎮 GPU
├ Average: 1.6%
├ Maximum: 3.2%
├ GPU 0 · Intel(R) Iris(R) Xe Graphics: 3.2% (3D)
│  └ Shared memory in use: 256.0 MB
└ GPU 1 · NVIDIA GeForce RTX 4070 Laptop GPU: 0.0% · 49 °C
   └ Dedicated memory: 512.0 MB / 8.00 GB

💾 Memory: 44%
├ Total: 15.73 GB
├ Used: 6.92 GB
└ Available: 8.81 GB

🌡️ Temperature
├ Average: 62.0 °C (143.6 °F)
├ Maximum: 75.0 °C (167.0 °F)
└ Sensors: Thermal zone 75 °C · GPU 1 49 °C

💽 Storage
├ C: System · 61.4%
│  ├ Used: 291.20 GB
│  ├ Available: 183.06 GB
│  ├ SSD (NVMe) · Example SSD 1TB
│  └ Disk 1 · Active 2% · Read 742 KB/s · Write 447 KB/s
└ D: Data · 38.0%
   ├ Used: 353.81 GB
   ├ Available: 577.69 GB
   ├ HDD · Example HDD 1TB
   └ Disk 0 · Active 0% · Read 0 B/s · Write 0 B/s

🌐 Network · Wi-Fi
├ Sent: 12.3 KB/s
└ Received: 48.6 KB/s

[Refresh]  [Back]
```

Everything is detected on the PC at the moment you ask, so the screen fits any computer: any
number of GPUs from any vendor, every fixed or removable drive, the network adapters that are
connected. A section that a PC cannot report is left out or says so.

| Section | What it shows | Where it comes from |
|---|---|---|
| CPU | Total, user and kernel time, and what is left | Windows' CPU time counters, sampled twice, one second apart |
| GPU | Average and maximum over all GPUs, then each GPU with Windows' name for it, its busiest engine (3D, Copy, Video Decode …), its temperature when the driver reports one, and its memory | The same graphics-kernel statistics Task Manager uses. GPU numbers match Task Manager. |
| Memory | Total, used and available physical memory | Windows' memory status |
| Temperature | Average and maximum over all sensors, then each sensor | The PC's ACPI thermal zones (Windows' *Thermal Zone Information* counters) and the GPU temperatures |
| Storage | Each drive: used and free space, the disk model and SSD or HDD (with RAID/NVMe/USB); for each physical disk (shown once, under its first drive) the active time and read and write speed | Volume information and the disk performance counters behind Task Manager's disk graphs |
| Network | Upload and download rate of each connected network adapter, and the total | The adapters' byte counters, sampled twice |

**How light it is.** Nothing runs between calls, and nothing is kept. Each call starts a small
helper process (the same program, with a fixed internal argument) that measures for one second,
sends one line back and exits. The service itself only reads that line and never loads the
graphics or performance-counter libraries. A call costs about 2 MB in the helper, for about one
second.

**What it deliberately does not read.** It does not read the CPU package temperature, which
needs a kernel driver. It does not read disk SMART or temperature data either: that is a
pass-through command to the drive, and some RAID drivers can hang on it.

### Network, Battery and Login History screens

Their titles are **🌐 Network Status**, **🔋 Battery Status** and **📜 Login History**. These
screens, like the status screen, have two buttons:

| Button | What it does |
|---|---|
| Refresh | Reads the information again and updates the message |
| Back | Returns to the main menu |

Network example:

```
🌐 Network Status

Connection: Wi-Fi
SSID: HomeNetwork
IP Address: 192.168.1.20
Internet: 🟢 Connected
```

The Wi-Fi name is looked up only when you ask for it, in a short-lived helper process. It works
without the Windows location permission. Wi-Fi BSSIDs and scan results are never collected.

### Lock

`/lock` and **Lock** lock every active session, then read the lock state back from Windows for up
to 5 seconds:

```
🔒 PC Locked

State: Locked (verified)
Locked 1 session: alex (Console)
```

If Windows does not report the PC as locked within 5 seconds, the reply is **Lock Not Confirmed**
with the state that was read, for example `State: Unlocked`.

### Screenshot

`/screenshot` and **Screenshot** send a picture of what the PC's display shows at that moment. The
picture always arrives as a new message, with a caption:

```
📸 Screenshot · DESKTOP-01

Screen: 3840 × 1080 · 2 monitors
Showing: Lock or sign-in screen
State: 🔒 Locked
Taken: 14:30:25 · 23 Dec 2026

[New Screenshot] [Main Menu]
```

*Showing* appears only when the picture is not the normal desktop (the lock or sign-in screen, or
the screen saver); the monitor count only with more than one monitor. A button press first shows
*Taking a screenshot…*. One screenshot is taken at a time: a second request while one is still
being taken or sent gets `A screenshot is already being taken.` When the capture fails, the reply
is **❌ Screenshot Failed** with the reason and **[Try Again] [Main Menu]**.

- **What is captured.** The whole physical display: every monitor, joined into one image at its
  real resolution (gaps between monitors of different sizes come out black). The picture shows
  exactly what the monitor shows, including the lock screen, the sign-in screen when nobody is
  signed in, and Windows security prompts (UAC). A Remote Desktop session is not on the monitor,
  so it is not captured.
- **Monitor off.** A screenshot also works while the display is switched off, for example by the
  power plan after a few idle minutes, and it does not turn the display on. It only takes longer
  then: Windows redraws the screen much less often while the display is off, so the picture takes
  a few seconds instead of a fraction of a second.
- **Black picture.** A completely black picture is not sent. It means that the laptop lid is
  closed, the monitor is unplugged, or protected content (a DRM video, some full-screen games)
  covers the screen. The reply is **Screen Is Black** with the explanation and the button
  **Wake Display and Retry**, which turns the display on, as a small mouse movement would, and
  takes the picture again. Anyone at the PC sees the screen come on. This button is the only thing
  that ever wakes the display.
- **Photo or file.** `/screenshot` sends a photo that Telegram shows right in the chat. Telegram
  recompresses photos and may scale large ones down, so small text can become hard to read.
  `/screenshot file` sends the same picture as a JPEG file (`screenshot-20261223-143025.jpg`), at
  full resolution and unchanged. A picture beyond Telegram's photo limits (more than 10 MB, width
  plus height above 10,000 pixels, or one side more than 20 times the other) is sent as a file
  automatically.
- **Cleaned up like every reply.** The [chat auto-clean](#chat-auto-clean) deletes the photo with
  your next command, after 10 minutes without use, or with `/clear`.
- **Never stored.** The picture exists only in memory: in the capture helper, and in the service
  while it is uploaded. Vigil never writes it to disk or into a log.
- **Logged.** Every request is recorded in `security.log`.
- **Can be switched off.** The feature **Screenshot** (`screenshot`, on by default) turns it off:
  `/screenshot` and its buttons are then refused. A `/screenshot` older than 5 minutes, and a
  Screenshot button press that Telegram kept while Vigil was offline, are not carried out (see
  [Late commands and button presses](#late-commands-and-button-presses)).

**How light it is.** Nothing runs between requests. Each request starts a small helper process
(the same program file, with a fixed internal argument) in the session the display shows. It reads
the screen in strips, compresses them into a JPEG on the fly, hands the JPEG to the service and
exits. At 1920×1080 the helper peaks at about 2.7 MB of private memory. The service never loads
the graphics or image libraries; it only holds the finished JPEG (about 0.3 MB at 1920×1080) while
it uploads it.

### Features screen

The screen, titled **⚙️ Features**, lists all eleven features with 🟢 (on) or 🔴 (off), followed
by one toggle button per feature (for example **🟢 Login Monitor**), two per row, and **[Back]**.
A tap switches the feature at once and shows a short notice such as *SSH Monitoring disabled*. No
confirmation is needed.

| Button | Feature (`settings.json` key) | Default | When it is off |
|---|---|---|---|
| Login Monitor | Windows Login Monitoring (`login_monitoring`) | On | Windows logon events are ignored completely: no history, no alerts |
| SSH Monitor | SSH Monitoring (`ssh_monitoring`) | On | OpenSSH events are ignored completely |
| Login Alerts | Login Notifications (`login_notifications`) | On | Successful Windows and SSH logins are recorded in the history but not sent |
| Failed Logins | Failed Login Notifications (`failed_login_notifications`) | **Off** | Failed Windows and SSH logins are recorded but not sent |
| Logout Alerts | Logout Notifications (`logout_notifications`) | On | Sign-outs, disconnects and closed SSH sessions are recorded but not sent |
| Power | Power Management (`power_management`) | On | Shutdown, restart, sleep, hibernate, lock and logout are refused |
| Network | Network Information (`network_info`) | On | `/network` is refused |
| Battery | Battery Information (`battery_info`) | On | `/battery` is refused and `/status` has no battery line |
| Tailscale | Tailscale Management (`tailscale_management`) | On | `/tailscale` and its buttons are refused |
| Performance | Performance Information (`performance_info`) | On | `/performance` is refused and `/status` has no live block |
| Screenshot | Screenshot (`screenshot`) | On | `/screenshot` and its buttons are refused |

`/features` keeps working even when every other feature is off.

### Tailscale screen

```
🔗 Tailscale

Installed: Yes (v1.90.4)
Service: Running
App: 🟢 Running
Connection: 🟢 Connected
Tailscale IP: 100.64.0.5
Hostname: desktop-01
Tailnet: example.ts.net

[Up]       [Down]
[Refresh]  [Back]
```

| Button | What it does | Confirmation |
|---|---|---|
| Up | Same as `/tailscale up`: starts the service and the app, connects, then reports each step and the new status | No |
| Down | Same as `/tailscale down`: disconnects, closes the app, stops the service, then reports each step | No |
| Refresh | Reads the Tailscale status again | No |
| Back | Returns to the main menu | No |

- **Up** and **Down** are only shown when Tailscale is installed.
- While Up or Down runs, the message shows `Bringing Tailscale up…` or `Bringing Tailscale down…`.
  It then changes to **✅ Tailscale Up Completed** or **❌ Tailscale Up Failed** (Down likewise),
  with the steps and the current status.
- A second request while one is running gets `A Tailscale operation is already running.`
- When Tailscale needs a login, the screen shows the login link, with the warning that whoever
  opens it binds this PC to their tailnet.

### Power confirmation

```
⚠️ Confirm Shutdown

Computer: DESKTOP-01
Open apps will be closed. Unsaved work may be lost.
Expires in 1 minute.

[Confirm Shutdown]  [Cancel]
```

| Button | What it does |
|---|---|
| Confirm *Action* | Carries out the action. For shutdown or restart, the message changes to **Shutting Down** / `DESKTOP-01 will power off in 5 seconds.` (or **Restarting** / `DESKTOP-01 will restart in 5 seconds.`). For sleep or hibernate, it changes to `DESKTOP-01 is going to sleep now.` or `DESKTOP-01 is hibernating now.` |
| Cancel | Discards the request: `Shutdown cancelled.` |

How confirmations behave:

- A confirmation expires after 60 seconds (`confirm_timeout_secs`). After that, pressing Confirm
  shows `Confirmation expired. Send /shutdown again.`
- A confirmation works once. Only the account that asked for it can confirm or cancel it. A used,
  replaced or unknown confirmation is answered with *"This confirmation is no longer valid."*
- Each account has at most one pending confirmation. A new power request replaces the old one,
  and the old message changes to *"Superseded: this shutdown request was replaced by a newer
  one."*
- `/cancel`, `/clear` and removing that account all discard a pending confirmation.
- An action is refused when Power Management is off, or when Windows reports it as unavailable.
  For example, if hibernation is disabled you get **Hibernate Unavailable** with the reason.

### Users screen (`/users`)

```
👥 Telegram Users (2 of 20)

• alex · 123456789 · Admin · added 27 Nov 2026 (you)
• sam · 987654321 · User · added 27 Nov 2026

Every user can use every command; admins can also remove users. Removing takes effect at once. The last admin cannot be removed.
To add a Telegram account, start pairing on the PC (tray menu Pair Telegram User… or the setup menu), then send /pair CODE from the new account — or open the link shown on the PC.

[Remove sam]
[Refresh]  [Back]
```

| Button | Who sees it | What it does | Confirmation |
|---|---|---|---|
| Remove *name* | Admins only, one button for every **other** account | Removes that account at once. Everyone else gets a **Telegram User Removed** notice. | No |
| Refresh | Everyone | Reloads the list | No |
| Back | Everyone | Returns to the main menu | No |

An admin cannot remove their own account here, and the last admin can never be removed.

### Help screen

`/help` and the **❓ Help** button open the screen titled **❓ Help**. It lists every command and
explains the confirmation and security rules, in plain sections (Information, Screenshot, Power,
Session, Tailscale, Users, Chat, Confirmation Policy, Security). It has one button, **[Back]**.

### Late commands and button presses

- **Late commands.** A command that changes something or takes a screenshot (`/shutdown`,
  `/restart`, `/sleep`, `/hibernate`, `/lock`, `/logout`, `/tailscale up`, `/tailscale down`,
  `/screenshot`, `/screenshot file`) is ignored when it is older than 5 minutes
  (`stale_command_secs`), because it was probably sent while the PC was offline. The bot replies,
  for example,
  `Ignored /lock sent at 14:02:11 — older than 5 minutes (sent while the PC was offline?)`.
- **Late button presses.** A button press carries no time stamp. Telegram may deliver presses it
  kept while Vigil was not listening, that is, in the first batch after a start or after more
  than 90 seconds without contact. Such presses are not carried out if they would change
  something or take a screenshot: power, Confirm, lock, logout, Tailscale Up/Down, Screenshot and
  Wake Display and Retry, feature switches or removing a user.
  The message changes to `Ignored a button press that was queued while Vigil was offline. Press it
  again if you still want this.` and offers the button again. Navigation buttons and Cancel keep
  working as usual.

---

## Alerts

Every paired account receives every alert. All alerts use the same layout: a title with one
marker, then plain `Label: value` lines. Here is an example of a Remote Desktop sign-in made over
Tailscale:

```
🔒 Windows Sign-in

Computer: DESKTOP-01
User: alex
Method: Remote Desktop
Source IP: 100.64.0.7
Client: LAPTOP-02
Time: 14:30:25 · 27 Nov 2026
```

An alert that was delivered more than a minute after its event gets a note such as
`Delivered late (queued while offline, sent 15:02:11)`.

**Login alerts.** These are always kept in the chat.

| Alert | When |
|---|---|
| 🔒 Windows Sign-in | Sign-in at the PC, unlock, Remote Desktop connect or reconnect, sign-in with cached credentials. *Method* says which. |
| ⚠️ Failed Windows Sign-in | A failed Windows sign-in, with the reason. Off by default; turn on *Failed Logins*. |
| 🚪 Windows Sign-out | Sign-out, or Remote Desktop disconnect |
| 🔒 SSH Login | Successful SSH login, with the source IP, authentication method and key fingerprint |
| ⚠️ Failed SSH Login | Failed SSH login, or too many authentication attempts. Off by default, like failed Windows sign-ins. |
| 🚪 SSH Session Closed | End of an SSH session |
| ⚠️ Failed Login Alerts Suppressed | Sent when more than 10 failed-login alerts (Windows and SSH together) would be sent within 10 minutes. It replaces the extra alerts with one count. |

**One alert per sign-in.** Windows also logs a logon whenever something only *verifies* who you
are, and sometimes signs you in on its own. Vigil filters these out so that one sign-in gives one
alert:

- **Identity checks by programs.** For example, a browser's password manager, a passkey or a
  "Verify it's you" prompt checking your Windows password, PIN or Windows Hello. A logon made by
  an ordinary program instead of Windows' own sign-in processes is ignored. Ten or more failed
  checks by one program within 10 minutes are still reported, as a possible password-guessing
  attempt.
- **Windows Hello misses.** Windows logs a failed logon *without an account name* whenever the
  camera or fingerprint reader does not recognise someone.
- **Re-verification while you are signed in.** A second logon of an account that is already
  signed in and has not been locked since is ignored. Locking the PC, the screen saver and
  signing out end this, so the next unlock is reported again.
- **Automatic sign-in after a restart.** With the Windows option *Use my sign-in info to
  automatically finish setting up after an update or restart*, Windows signs you in at boot and
  locks the PC a few seconds later. Only your unlock is reported, not the automatic sign-in. For
  this, an alert for a new sign-in at the PC is held back for up to 20 seconds; unlocks and
  Remote Desktop connections are reported at once.

**Security alerts.** These are always kept in the chat.

| Alert | When |
|---|---|
| 🚨 Unauthorized Access Attempt | An unpaired Telegram account wrote to the bot. The alert shows its ID, username, name and the start of the message, at most once per hour per account. |
| 🚨 Security Log Cleared | Somebody erased the Windows Security log (event 1102) |
| New Telegram User Paired | A new account was paired. Sent to everyone except the new account. |
| Telegram User Removed | An account was removed. Sent to everyone who is left. |

**Status notices.** These are deleted automatically, see [Chat auto-clean](#chat-auto-clean).

| Notice | When |
|---|---|
| 🟢 Vigil Online | The service started, with its version and the boot time |
| 🔴 Vigil Going Offline | The service is stopping, with the reason (*System shutdown* or *Service stopped*) and its uptime |
| 🟢 Vigil Resumed | The PC woke up from sleep or hibernation |
| Feature Changed | A feature was switched from the tray icon or the command line |
| ⚠️ Audit Policy Insufficient | The Windows logon audit policy no longer records what login alerts need. The notice tells you how to fix it. |
| ⚠️ Login Monitor Gap | An event log was cleared or rolled over while it was not being read, so some events may be missing |

The online, offline and resumed notices can be turned off with `lifecycle_notifications` (see
[Settings](#settings)). For example:

```
🟢 Vigil Online

Computer: DESKTOP-01
Event: Service started
Version: 2.1.0
Boot time: 27 Nov 2026, 08:00:12
Time: 08:00:41 · 27 Nov 2026
```

---

## Chat auto-clean

The chat keeps only the messages worth looking back at.

| Kept | Deleted automatically |
|---|---|
| Windows and SSH logins, logouts, closed sessions and failed logins, and the *suppressed* summary | Menus, status screens and all other bot replies |
| Security alerts: unauthorized access attempt, Security log cleared, user paired, user removed | Results of commands such as lock, Tailscale Up/Down or feature switches, and screenshots |
| | Power confirmations, once they can no longer be confirmed |
| | Status notices (online, going offline, resumed, feature changed, audit policy, monitor gap) |
| | Your own commands and texts in the bot chat |

Messages are deleted:

- **when you send something new.** The earlier messages go once the reply to the new message has
  been sent. A power confirmation that can still be confirmed is the only exception;
- **after a time without use,** 10 minutes by default (`chat_clean_after_secs`). Pressing a button
  on a menu restarts its timer;
- **when you send `/clear`.** Everything that would be cleaned goes at once, including the `/clear`
  message itself and a pending power confirmation. `/clear` sends no reply.

Each account has its own chat with the bot, and cleaning one chat never touches another.

Telegram does not let bots delete messages older than 48 hours, so older ones stay. Messages from
before Vigil was installed are not known to it; clear them once with Telegram's
**Clear history**. To turn the feature off, set `auto_clean_chat` to `false`.

---

## Offline behaviour

- Every alert is written to `queue.json` on disk before anything else happens, so a crash or a
  power cut does not lose it. While the PC has no internet, alerts wait in the queue and are
  delivered in order when the connection returns. Each one keeps its original time and gets a
  *delivered late* note.
- At worst an alert can arrive twice after a crash. It is never lost.
- The queue holds at most 1000 alerts; beyond that, the oldest are dropped.
- A network change or a wake-up from sleep makes Vigil reconnect at once.
- Commands and button presses that Telegram kept while the PC was offline are handled as described
  in [Late commands and button presses](#late-commands-and-button-presses). Read-only commands
  are still answered.
- Alerts that happen before any account is paired wait in the queue until one is.

---

## Multiple users and pairing

Up to **20** Telegram accounts can use the bot. Access is decided by the numeric Telegram user ID
only; names are only for display. Every paired account receives every alert and can use every
command.

| Role | Can do |
|---|---|
| **Admin** | Everything, and remove other accounts with `/users` |
| **User** | Every command and button |

The first account that is paired is always an Admin.

### Adding another Telegram account

New accounts are added **only** with a one-time pairing code created on the PC. You can create
one in three places:

| Where | How | Role of the new account |
|---|---|---|
| Tray icon | **Pair Telegram User…**. A window shows the code and a link, and a notification appears when the account has paired. | User. The first account of an empty list becomes Admin. |
| Management menu | **Pair a Telegram account**. You are asked whether the account should be an Admin. | Admin or User |
| Command line (elevated) | `Vigil.exe pair [--admin] [--ttl SECS]` | Admin with `--admin`, otherwise User |

On their own phone, the new person then does one of two things:

- opens the link `https://t.me/YourPcBot?start=pair-12345678` and taps **Start**; or
- sends `/pair 1234 5678` to the bot in a private chat.

The bot answers **✅ Pairing Complete** / `Paired with DESKTOP-01. Send /menu to start.` Everyone
else gets a **New Telegram User Paired** notice.

### Removing an account

| Where | How |
|---|---|
| Telegram | An Admin sends `/users` and taps **Remove *name***. This takes effect at once, without a confirmation. |
| Management menu | **Telegram users (list / remove)**, then type the ID |
| Command line (elevated) | `Vigil.exe users remove 123456789` |

The removed account loses access with its next message, and any pending confirmation it had is
discarded. Everyone who is left gets a **Telegram User Removed** notice.

In an emergency, `Vigil.exe set-owner --telegram-id 123456789` removes **every** account and
keeps only that one, as Admin.

### Limits and protections

- **The code.** A code has 8 random digits and works once. It is valid for 10 minutes by default;
  the command line accepts 60 to 3600 seconds with `--ttl`. Only one code is active at a time, and
  a new code replaces the previous one.
- **Guessing.** A code becomes invalid after 5 wrong attempts in total. On top of that, each
  Telegram account gets at most 5 wrong attempts per hour, across all codes. Codes are compared
  in constant time.
- **No hints.** A failed attempt gets the same reply as any other stranger's message
  (`Access denied. This bot is private.`, at most once per hour). An outsider cannot even tell
  whether a code is active.
- **No traces.** Codes exist only in memory and are never sent to Telegram by the PC or written to
  a log. Restarting the service cancels an open pairing.
- **Elevation.** Creating an *Admin* code and removing accounts from the PC need an elevated
  administrator. The tray icon creates *User* codes only.
- **Admins.** The last admin can never be removed, and an admin cannot remove their own account
  from Telegram.
- **Private chats only.** The bot accepts only private chats in which the chat ID equals the
  sender's ID. If it is added to a group or channel, it leaves at once.

---

## Tray icon

The tray icon is the same program file, started as `Vigil.exe tray`. The service starts it, as
the signed-in user and without administrator rights, in the session of the configured **owner**
Windows account: when the service starts and whenever the owner signs in. There is no startup
entry in the registry, and there is at most one icon per session. The owner is the account that
ran the setup, or another account set with `set-owner-sid`. If any other account starts the tray
icon, it quietly exits.

The icon is a white paper plane with a dashed trail, climbing over a blue shield. While the
service is not running, it turns into a grey shield with the plane struck through. The tooltip shows the service state, the Telegram connection and a
Tailscale line, such as `Tailscale: service running · Connected · 100.64.0.5`.

| Menu item | What it does |
|---|---|
| **Open Dashboard** | Opens your bot (`https://t.me/YourPcBot`) in the browser. Greyed out until the bot name is known. |
| **Service Status** | A window with the service state, version, uptime, Telegram connection, monitors, memory and a live Tailscale status |
| **Pair Telegram User…** | Creates a 10-minute pairing code for a *User* account and shows the code and link. A notification appears when the account has paired, or when the code expired or was invalidated. |
| **Telegram Users…** | Lists the paired accounts. To remove one, use `/users` in Telegram or the management menu. |
| **Disable/Enable Login Monitoring, SSH Monitoring, Notifications, Power Management, Tailscale** | Quick switches, each labelled with what a click does. A check mark shows that the feature is on. *Notifications* is the *Login Notifications* feature. |
| **Feature Settings ▸** | All eleven features, with check marks |
| **Start Service (admin)…** | Only shown while the service is not running. Starts it after a UAC prompt. |
| **Restart Service** | Restarts the service. Greyed out unless it is running. |
| **Uninstall Vigil…** | Removes Vigil after a UAC prompt, in a window that asks for confirmation first. See [Uninstalling](#uninstalling). |
| **Exit Tray Application** | Closes the tray icon only. The service keeps running and starts the icon again at your next sign-in; to get it back sooner, run `"C:\Program Files\Vigil\Vigil.exe" tray`. |

Pairing, the user list and the feature switches need a running service that answers. While the
service is stopped, those items are greyed out.

---

## Command-line reference

The downloaded `Vigil_<version>.exe` and the installed `C:\Program Files\Vigil\Vigil.exe` are the
same program; this section calls it `Vigil.exe`. Started without arguments, it opens the setup or
the management menu. Started with a command, it works as a management tool, for example
`& 'C:\Program Files\Vigil\Vigil.exe' status` in PowerShell. The commands marked *Administrator*
need an elevated PowerShell and say so when they do not have it. Run `help` for the full usage
text.

| Command | What it does |
|---|---|
| `setup [--token-file F] [--telegram-id ID] [--yes]` | The setup wizard or management menu, started from a prompt. `--yes` never asks a question: a new installation then needs `--token-file` and `--telegram-id` (unless Vigil 1.x is taken over), and an existing one is updated to this version and gets the given token and user. |
| `pair [--admin] [--ttl SECS]` | *Administrator.* Creates a one-time 8-digit pairing code (valid 60 to 3600 seconds, 600 by default) and waits until it is used. `--admin` makes the new account an Admin. |
| `users [list \| remove ID]` | Lists the paired Telegram accounts, or removes one at once (*Administrator*) |
| `set-owner --telegram-id ID` | *Administrator.* Replaces **all** paired accounts with this one, as Admin |
| `install [--start]` | *Administrator.* Registers or updates the service from the folder of this file. It also protects the data folder, turns on logon auditing and adds Vigil to Installed apps. The folder must be one that only administrators can change. |
| `uninstall [--keep-audit-policy] [--purge-data]` | *Administrator.* Stops and removes the service and the Installed apps entry, and puts back the original audit policy unless you add `--keep-audit-policy`. `--purge-data` also deletes the data folder. This command leaves the program files in place. |
| `uninstall-app [--yes]` | Removes Vigil completely, like **Uninstall** in Installed apps: service, tray icons, program folder, Installed apps entry and, if you agree, the data folder. Asks for administrator rights itself. `--yes` asks nothing and also deletes the data folder. |
| `tray` | Shows the tray icon for the owner account (the service normally starts it) |
| `start` / `stop` | *Administrator.* Starts or stops the service |
| `status` | Shows the service state and, while it runs, version, uptime, Telegram connection, HTTPS transport, monitors, queue, memory, Tailscale and features |
| `set-token [--file PATH \| --stdin] [--no-verify]` | *Administrator.* Stores the bot token, encrypted with DPAPI. Without options it asks you to paste the token. The token is checked with Telegram unless you add `--no-verify`. A running service uses the new token after a restart. |
| `set-owner-sid (--user NAME \| --sid SID)` | *Administrator.* Sets the Windows account that may use the tray icon |
| `features [list \| enable KEY \| disable KEY]` | Lists the feature switches, or changes one (*Administrator*). Keys are listed in [Features screen](#features-screen). |
| `audit (status \| enable \| restore)` | *Administrator.* Shows the logon audit policy, turns on what login alerts need, or puts back the policy saved at installation |
| `performance` | Prints the live performance snapshot, the same as `/performance` in Telegram. Needs no administrator rights. |
| `screenshot [--wake] [--out FILE]` | Takes a screenshot exactly the way `/screenshot` does and prints the screen size and monitors, the captured desktop, the time and the helper's peak memory. `--out FILE` saves the JPEG (the only way Vigil ever writes a screenshot to disk); `--wake` turns the display on first. Needs no administrator rights. From a normal or elevated prompt it captures your own session, so it cannot show the lock screen; the service can. |
| `selftest [--tailscale]` | A health report that changes nothing: configuration, permissions, event-log access and Telegram reachability. `--tailscale` also queries Tailscale. Run it elevated so it can check the protected data folder. |
| `console [--token-file F] [--stdin-commands] [--dry-run]` | Runs the service in the foreground for testing. It **always** simulates power, lock, logout and Tailscale Up/Down. See [docs/BUILDING.md](docs/BUILDING.md#console-mode). |
| `version` / `help` | Prints the version, or the usage text |

Options that work with every command:

| Option | Effect |
|---|---|
| `--data-dir DIR` | Uses `DIR` instead of `%ProgramData%\Vigil`. Meant for `console` and tests; `setup`, `install`, `uninstall`, `uninstall-app`, `start` and `stop` refuse it. |
| `--verbose`, `-v` | Prints debug output |

---

## Settings

Settings live in `%ProgramData%\Vigil\settings.json`. Most of them are managed for you by
pairing, the feature switches and `set-token`. To change an option by hand, edit the file in an
editor started as administrator, then restart the service: run `Vigil.exe stop` and then
`Vigil.exe start`, or use **Restart Service** in the tray menu.

| Key | Default | Meaning |
|---|---|---|
| `features` | see [Features screen](#features-screen) | On/off state of the eleven features. Easier to change with `/features`, the tray icon or `features enable/disable`. |
| `stale_command_secs` | `300` | Commands that change something or take a screenshot and are older than this many seconds are ignored |
| `confirm_timeout_secs` | `60` | How long a shutdown, restart, sleep or hibernate confirmation stays valid |
| `lifecycle_notifications` | `true` | Send the Vigil Online, Going Offline and Resumed notices |
| `auto_clean_chat` | `true` | Delete short-lived chat messages automatically. With `false`, nothing is deleted and `/clear` only says that cleaning is off. |
| `chat_clean_after_secs` | `600` | Seconds without use before a short-lived message is deleted. Values are limited to 60 seconds … 47 hours. |
| `dry_run` | `false` | Only simulate power, lock, logout and Tailscale Up/Down. Screenshots change nothing and are real in this mode too. Read when the service starts. An empty file named `DRY_RUN` in the data folder does the same. |
| `authorized_users` | `[]` | The paired accounts (`id`, `name`, `role`, `added_unix`). Manage them by pairing and removing accounts. |
| `owner_windows_sid` | set by the setup | The Windows account that gets the tray icon (`set-owner-sid`) |
| `bot_username` | from Telegram | The bot's username, used for links |

A complete file looks like this:

```json
{
  "version": 1,
  "authorized_users": [
    { "id": 123456789, "name": "alex", "role": "admin", "added_unix": 1795766400 }
  ],
  "owner_windows_sid": "S-1-5-21-…-1001",
  "bot_username": "YourPcBot",
  "features": {
    "battery_info": true,
    "failed_login_notifications": false,
    "login_monitoring": true,
    "login_notifications": true,
    "logout_notifications": true,
    "network_info": true,
    "power_management": true,
    "ssh_monitoring": true,
    "tailscale_management": true,
    "performance_info": true,
    "screenshot": true
  },
  "dry_run": false,
  "stale_command_secs": 300,
  "confirm_timeout_secs": 60,
  "lifecycle_notifications": true,
  "auto_clean_chat": true,
  "chat_clean_after_secs": 600
}
```

The bot token is never stored in this file.

**Advanced: HTTPS transport.** Vigil normally talks to Telegram over its own direct HTTPS
connection, and uses WinHTTP only when a machine-wide proxy is configured or turns out to be
needed. The environment variable `VIGIL_HTTP_TRANSPORT` (`direct`, `winhttp` or `auto`) forces
the choice. See [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md).

---

## Files and locations

| Path | Content |
|---|---|
| `C:\Program Files\Vigil\Vigil.exe` | The installed program: service, management menu, command-line tool and tray icon |
| `%ProgramData%\Vigil\` | The data folder. Only SYSTEM and Administrators can open it. |
| `…\settings.json` | Settings and paired accounts (see [Settings](#settings)) |
| `…\token.dat` | The bot token, encrypted with DPAPI |
| `…\queue.json` | Alerts waiting to be delivered |
| `…\history.json` | The last 50 login events |
| `…\telegram-state.json` | The last Telegram update that was handled, and the bot it belongs to |
| `…\chat-cleanup.json` | IDs and times of the messages that auto-clean will delete (no message text) |
| `…\audit-backup.json` | The audit policy from before the installation, put back on uninstall |
| `…\bookmarks\security.xml`, `openssh.xml`, `openssh-admin.xml` | Read positions in the event logs, so events that happen while the service is stopped are still reported |
| `…\logs\vigil.log` | Operational log: at most 1 MiB plus one older copy. Tokens are removed from it. |
| `…\logs\security.log` | Security log: unauthorized attempts, pairing, removals, power, lock, logout, screenshot and Tailscale requests, feature changes. At most 1 MiB plus three older copies. |
| `…\DRY_RUN` | Optional, empty file: turns on simulation mode |
| Service `Vigil` | The Windows service (automatic start, LocalSystem) |
| `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Vigil` | The entry in Settings → Apps → Installed apps. Its *Uninstall* runs `"C:\Program Files\Vigil\Vigil.exe" uninstall-app`. |
| `\\.\pipe\Vigil` | The local connection between the tray icon and the service |
| Application event log, source `Vigil` | Start-up failures of the service, written when the log file cannot be used |

---

## Resource usage

The program is designed to stay out of the way. These figures were measured for version 2.1.0 on
a Windows 11 x64 PC in normal use, with both login monitors active and Telegram online. Memory,
threads and handles were sampled every 5 seconds for 3 minutes; wake-ups and CPU cycles were
counted over 5 and 10 minutes.

| Measure | `Vigil.exe` (service) | `Vigil.exe tray` |
|---|---|---|
| Private memory | ≈ 2.4 MB | ≈ 1.5 MB |
| Working set | 1–14 MB, varying; at a typical moment about 4 MB, of which about 1 MB is the service's own memory and the rest shared Windows libraries | about 2–3.6 MB, of which about 0.6 MB is its own |
| Wake-ups (context switches) | ≈ 3–6 per minute | ≈ 8 per minute, more while you use the desktop (messages from Windows to the icon) |
| CPU cycles in 10 minutes | ≈ 8–27 million | ≈ 14 million |
| CPU | effectively 0 %: no measurable CPU time in 3 minutes | effectively 0 % |
| Threads | 7–11 | 1–4 |
| Handles | ≈ 260–270 | ≈ 135–140 |
| File size | ≈ 2.5 MB, one file for both | |

The numbers on your PC depend on the hardware, the Windows build and the other software.
`scripts\measure.ps1` measures the installed service and tray icon on your own PC: CPU, memory,
threads and handles (see [docs/BUILDING.md](docs/BUILDING.md#measuring-the-footprint)).

`/performance` costs nothing while it is not used. A call starts a helper process for about one
second, which peaks at about 2 MB of private memory and then exits. The service's own memory does
not grow. Switching between the status and performance screens within 10 seconds reuses the last
measurement instead of starting the helper again.

`/screenshot` costs nothing while it is not used either, and the idle cost of the service is the
same with or without it. A request starts the capture helper, a separate process that peaks at
about 2.7 MB of private memory at 1920×1080 and exits right after the capture: well under a second
later with the display on, a few seconds later while the display is off. The service only holds
the finished JPEG, about 0.3 MB at 1920×1080, until it is uploaded.

How it stays this small:

- **Event-driven, no polling loops.** Every thread waits in the kernel: on the Telegram long poll,
  on event-log signals, on an event or on the local pipe. Apart from the long poll, no periodic
  timer runs more often than once a minute.
- **Event-log subscriptions with bookmarks.** Windows signals new Security and OpenSSH events, and
  Vigil reads only the logs that were signalled. Saved bookmarks let it pick up where it
  stopped after a restart.
- **One long poll over Windows' own TLS.** A single 50-second `getUpdates` long poll runs over a
  direct TCP connection with Windows SChannel (TLS 1.2/1.3) and HTTP/1.1 keep-alive. There is no
  HTTP thread pool; WinHTTP is only a fallback for proxies and is not even loaded otherwise.
- **Work on demand.** Network, battery and Tailscale information is read only when you ask for it.
  The Wi-Fi name, the performance snapshot and screenshots are made in short-lived helper
  processes, so COM, WinRT, the graphics and the image libraries never load into the service. The
  helpers start without a console, so no `conhost.exe` is started with them.
- **Tailscale status without a process.** The status comes straight from the Tailscale service's
  local interface (a named pipe, a few milliseconds) and without the list of peers, so the reply
  stays small however big your tailnet is. `tailscale.exe` is only started for Up and Down, or
  once as a fallback when that read fails.
- **Delay-loaded DLLs.** Libraries that are needed only for occasional work load the first time
  they are used. That includes the window and input-method libraries (`user32.dll`, `imm32.dll`,
  `gdi32.dll`): the tray icon needs them, the service does not load them. The network, TLS and
  event-log libraries are delay-loaded too: the service loads them when it needs them, the tray
  icon never does.
- **Small binary.** `opt-level = "z"`, fat LTO, one codegen unit, stripped symbols and the C
  runtime linked in statically, so no Visual C++ Redistributable is needed.
- **Memory given back after bursts.** The service trims its working set once after start-up and
  after bursts of on-demand work, never on a timer. It also runs with EcoQoS, so Windows may run
  its short bursts on efficient cores.
- **Limited state.** The queue holds at most 1000 alerts, the history 50 events and the
  auto-clean list 500 messages; log files are capped at 1 MiB.
- **A quiet tray icon.** Windows notifies the tray icon when the service starts or stops, so it
  does not poll. A safety refresh runs every 5 minutes, and the input-method machinery is switched
  off. It runs with EcoQoS except while a menu is open, gives memory back after menus, loads no
  image codecs (its small icons are plain bitmaps) and opens the dashboard link through a separate
  `explorer.exe`, so the browser-launch libraries never stay in it.

---

## Security

Vigil runs as **LocalSystem** and can shut down the PC, so it is built defensively:

- **Who can give commands.** Only Telegram accounts paired with a code created on the PC itself,
  recognised by their numeric user ID, never by username, and only in private chats.
- **Strangers.** They get `Access denied. This bot is private.`, and every paired account gets
  an alert.
- **No remote shell.** Every action is a fixed function. Telegram input is never passed to a shell
  or a command line. The only programs the service ever starts are Tailscale's own command-line
  tool and app with fixed arguments, and its own program file (the tray icon and short-lived
  helper modes).
- **Screenshots** are taken only when a paired account asks, by a helper process stripped of all
  Windows privileges. The picture goes only to the account that asked, is never written to disk, is
  deleted from the chat by the auto-clean, and every request is logged. The **Screenshot** feature
  switch turns it off.
- **The bot token** is encrypted with DPAPI in a folder that only SYSTEM and Administrators can
  open, and it is never written to a log.
- **The connection to Telegram** uses TLS 1.2/1.3 through Windows SChannel, with full certificate
  and host-name checks. Vigil listens on no network port.
- **The local connection with the tray icon** is a named pipe. Every request is checked against
  the caller's Windows account (SID), and the tray icon makes sure it is talking to the real
  service.
- **Safety rules.** Dangerous actions need a one-time confirmation that expires, and late commands
  are not carried out.

Details and how to report a vulnerability: [SECURITY.md](SECURITY.md). Keep your bot token
private. If it leaks, revoke it in @BotFather (`/revoke`) and enter the new token with
**Change the bot token** in the management menu.

---

## Building from source

You need Windows 10/11 x64, [Rust](https://rustup.rs) (stable, MSVC toolchain, 1.88 or newer) and
Visual Studio Build Tools with the *Desktop development with C++* workload.

```powershell
git clone https://github.com/4fnanK/Vigil.git
cd Vigil
.\scripts\build.ps1
```

`build.ps1` checks the formatting, builds, runs the tests and clippy, and writes
`dist\Vigil_<version>.exe` and `dist\SHA256SUMS.txt`. The full guide is in
[docs/BUILDING.md](docs/BUILDING.md). It covers the release build, console mode for testing
without touching the PC, the test and measurement scripts, and how releases are made.

---

## Troubleshooting

See [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md). It covers a service that does not start,
an invalid token, missing login or SSH alerts, black or failing screenshots, Tailscale problems,
proxies, a hidden tray icon, leftovers after an uninstall and safe testing in dry-run mode. A good first step is
`Vigil.exe status` and `Vigil.exe selftest`, run from an elevated PowerShell.

## Architecture

How the service, the Telegram dispatcher, the login monitors, the offline queue and the tray icon
fit together is described in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Contributing

Bug reports, ideas and pull requests are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md)
first. Report security problems privately, as described in [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE) © 2026 4fnanK

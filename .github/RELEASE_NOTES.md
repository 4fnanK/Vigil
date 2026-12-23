Monitor and control your Windows PC from a private Telegram bot: instant login alerts, status,
a screenshot of the screen, a verified lock, power actions with a confirmation, and Tailscale up
and down for Remote Desktop and SSH from anywhere.

## What's new in 2.1.0

- **`/screenshot`:** a photo of everything the PC's display shows, all monitors in one image, also
  the lock and sign-in screen. It works while the monitor is off and does not wake it. Send
  `/screenshot file` for the full-resolution original. The photo is deleted with the chat cleanup
  like every reply, is never stored on the PC, and every request is written to the security log.
  It can be switched off under **Features → Screenshot**.
- **Lighter:** the screenshot is taken by a short-lived helper (about 2.7 MB at 1080p) that exits
  right away, so the service uses no extra memory between screenshots. The service, tray icon and
  helpers load fewer Windows libraries, helpers no longer open a hidden console, the tray releases
  memory it no longer needs, and the Tailscale status is read from Tailscale's own service instead
  of starting `tailscale.exe` each time.
- **More reliable uploads** on slow connections: the time allowed for sending grows with the size
  of the file.
- **New look:** a new icon, a paper plane climbing over the Vigil shield, and a few emoji on the
  Telegram screens and the main menu (one per title, section or button).

**Coming from 1.1.0?** This is the first release since 1.1.0, so it also brings everything from
2.0.0: one program file instead of several, Vigil's own names for the service and folders (the
setup moves an existing installation over and keeps your token, users and settings), uninstall
from Settings → Installed apps or the tray menu, a Tailscale check in the setup, a verified `/lock`, and lock state and
battery in `/status`.

The full list is in [CHANGELOG.md](https://github.com/4fnanK/Vigil/blob/main/CHANGELOG.md).

## Download

| File | What it is |
|---|---|
| `Vigil_2.1.0.exe` | The whole program in one file: setup, service, management menu and tray icon. Windows 10/11 x64. |
| `SHA256SUMS.txt` | SHA-256 checksums for checking the download |

## Check the download

In PowerShell, in the folder with both files:

```powershell
$expected = ((Select-String -Path .\SHA256SUMS.txt -Pattern 'Vigil_.*\.exe').Line -split '\s+')[0]
(Get-FileHash .\Vigil_2.1.0.exe -Algorithm SHA256).Hash -eq $expected
```

`True` means the file is intact.

> **Windows SmartScreen:** the program is not code-signed, so Windows may show *"Windows protected
> your PC"*. Once you have checked the hash, click **More info → Run anyway**.

## Install

1. **Create a bot.** In Telegram, open [@BotFather](https://t.me/BotFather), send `/newbot` and
   copy the token it gives you.
2. **Double-click `Vigil_2.1.0.exe`** and confirm the UAC prompt.
3. **Follow the five steps.** Paste the token when asked, then pair your account: on your phone,
   open the link the setup shows and tap **Start**, or send `/pair CODE` to your bot. Your account
   becomes the first Admin.
4. **Done.** Send `/menu` to your bot. Optional but recommended: install
   [Tailscale](https://tailscale.com/download/windows) and turn on *Run unattended*, so that
   **Tailscale → Up** makes the PC reachable for Remote Desktop and SSH from anywhere.

## Upgrading

**From 1.x:** double-click `Vigil_2.1.0.exe` and confirm the UAC prompt. The setup finds the
earlier installation and moves it over automatically: your bot token, Telegram users and settings
are kept, so nobody has to pair again.

**From 2.x:** start the new file and choose **Update** in the management menu. If the service was
running and the new version does not start, the previous version is restored automatically.

## Documentation

- [README](https://github.com/4fnanK/Vigil#readme): features, every bot command and button,
  pairing, settings and the command-line reference
- [Troubleshooting](https://github.com/4fnanK/Vigil/blob/main/docs/TROUBLESHOOTING.md)
- [Security policy](https://github.com/4fnanK/Vigil/blob/main/SECURITY.md)

# Security policy

Vigil runs as **LocalSystem** and can shut down, lock or log off the PC it is
installed on. Security reports are taken seriously.

## Reporting a vulnerability

Please **do not open a public issue** for security problems. Use GitHub's private reporting instead:
**Security → Report a vulnerability** on this repository (GitHub Security Advisories).

Include:
- the version (`Vigil.exe version`, or the version shown in Settings → Apps → Installed apps),
- what an attacker needs (local account? network access? a Telegram account?),
- steps to reproduce and the impact you observed.

You will get an answer as soon as possible. Fixes are released as a new version and credited in
the release notes unless you prefer otherwise.

## Supported versions

Only the latest release receives security fixes.

## Security model (short)

| Area | Protection |
|---|---|
| Who can control the PC | Only Telegram accounts paired with a one-time code created **on the PC itself** (admin rights or the tray owner). Authorization uses the numeric Telegram user id only — never usernames. Private chats only; the bot leaves groups. |
| Pairing codes | 8 random digits, single use, 10-minute lifetime, invalidated after 5 wrong attempts, per-user attempt limits. Unauthorized users get the same generic reply whether or not a code exists. |
| Dangerous actions | Shutdown, restart, sleep and hibernate need a per-user confirmation button that expires and can be used once. Commands sent while the PC was offline are not executed late. |
| Screenshots | Taken only when a paired account asks (`/screenshot` or a button), and sent only to that account. Commands older than 5 minutes and button presses delivered after the PC was offline are not carried out. The feature switch **Screenshot** turns it off. Every request is recorded in `security.log`. See [Screenshot helper](#screenshot-helper) below. |
| Bot token | Stored encrypted with Windows DPAPI in `%ProgramData%\Vigil` (SYSTEM + Administrators only). Never logged; log lines are redacted. |
| No remote shell | Telegram input is never passed to a shell. Every action is a fixed function; the only programs ever started are Tailscale's own CLI and app with fixed arguments and the program's own file (the tray icon and short-lived helper modes). The Tailscale status is read from the Tailscale service's own local pipe, with one read-only request. |
| Network | TLS 1.2/1.3 through Windows SChannel with full certificate-chain and host-name validation. |
| Local IPC (tray) | Named pipe `\\.\pipe\Vigil`, restricted to SYSTEM, Administrators and the interactive user; every request is authorized by the caller's Windows account; the client verifies the pipe server is the real service. |
| Program file | Installed in `C:\Program Files\Vigil`, which only administrators can change; setup verifies the copy with SHA-256 and refuses a program folder that other accounts can modify. |

## Screenshot helper

A screenshot must show the lock screen and the sign-in screen too, which only a LocalSystem
process in the console session can open. Vigil therefore takes it in a separate, short-lived
process, `Vigil.exe --screenshot`, and limits what that process can do:

- **No privileges.** It runs as LocalSystem in the console session, but with a token from which
  every Windows privilege except *bypass traverse checking* (SeChangeNotify) has been removed: no
  SeTcb, SeDebug, SeImpersonate, SeAssignPrimaryToken, SeBackup or SeRestore. It keeps the SYSTEM
  identity that the sign-in screen requires, but none of the privileges that would let it act as
  the operating system, open other processes, impersonate other accounts or bypass file
  security.
- **Fixed arguments.** Its command line is exactly `--screenshot` or `--screenshot --wake`;
  anything else is refused. Nothing typed in Telegram reaches it, and it reads no input.
- **No third-party code.** The JPEG encoder is Microsoft's built-in WIC encoder, created directly
  by its class id. Vigil never asks WIC to pick a codec, so no third-party codec installed on the
  PC is ever loaded into the LocalSystem process. System DLLs are loaded from System32 only.
- **Image in memory only.** The helper streams the JPEG through a pipe to the service, which
  holds it in one buffer until the upload ends and then frees it. Vigil never writes a screenshot
  to disk or into a log; only `Vigil.exe screenshot --out FILE`, run by someone on the PC, saves
  one.
- **Bounded.** 15-second time limit, a kill-on-close job object, at most 20 MB of output, and the
  output is used only when it is one complete JPEG.
- **Paired users only.** Only paired Telegram accounts, in their own private chat, can ask; the
  picture goes only to the account that asked and is deleted from the chat by the auto-clean.
- **Feature switch.** **Screenshot** (`screenshot` in `settings.json`, on by default) can be
  switched off in `/features`, the tray menu or with `Vigil.exe features disable screenshot`.
- **Stale and backlog protection.** A `/screenshot` older than 5 minutes, and a Screenshot button
  press that Telegram delivers after Vigil was offline, are not carried out.
- **Security log.** Every request is recorded in `security.log` with the Telegram user id, and
  whether the display was woken.
- **No surprise wake-ups.** A plain screenshot never changes display power or input. Only the
  **Wake Display and Retry** button, offered after a black capture, turns the display on, which is
  visible at the PC.

Keep your bot token private. If it leaks, revoke it in @BotFather (`/revoke`) and run the program
again to enter the new token (**Change the bot token** in the management menu).

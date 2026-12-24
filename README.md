<img src="assets/logo-256.png" width="96" align="right" alt="UPS Guard logo">

# UPS Guard

A tiny replacement for **ViewPower** on Windows, for Voltronic-made UPSs on USB (`0665:5161`: BlueWalker, PowerWalker and other rebrands that speak the Voltronic "PI01" protocol).

It watches the UPS, tells you about power cuts, and shuts down (or hibernates) the PC cleanly before the battery runs out. No Java, no web server, no driver.

| | UPS Guard | ViewPower |
|---|---|---|
| Background part | one Windows service, **~1 MB RAM, 0 % CPU** (measured) | Java + Tomcat web server running 24/7 |
| Window | only while open, ~2 MB | a web page served by that web server |
| Log | one line per event, capped at 1 MB (+1 old copy) | grew to several GB on our PC |
| Install size | two small exes (~0.8 MB) | ~230 MB including its own Java |

Why it exists: ViewPower started burning **two full CPU cores** at idle on our PC. Its UDP listener failed to open, and its code retried in a loop with no pause, writing a 2.2 GB `error.log`.

## What it does

- **Service** (`UpsGuard`, starts at boot, before sign-in, restarts itself if it ever crashes):
  - reads the UPS every 5 s on mains power, every second on battery;
  - logs events only: power cut, power back (with the duration), battery low, UPS fault, each UPS warning by name (and when it clears), lost USB contact;
  - shows messages on the signed-in user's screen;
  - **acts** on battery when the UPS reports battery low, the charge falls to *x* %, the runtime left falls to *y* min, or the power has been out for *z* min. It first shows a countdown with **OK (now)** and **Cancel**, then shuts down or hibernates (hibernation falls back to shutdown if it's turned off in Windows);
  - after one Cancel, it only acts again if the UPS itself reports battery low; after a second Cancel, it leaves it to you until the power comes back;
  - optionally (`ups_off`), right before shutting down or hibernating, tells the UPS to turn its output off *n* minutes later and back on when mains power returns. That saves the battery during a long cut; with the BIOS set to power on after AC loss, the PC then starts again by itself. If the shutdown fails, it cancels this so the PC keeps its power;
  - saves one point a minute for the graphs (`history.bin`, about 400 KB a week, keeps 7 to 14 days).
- **App** (`upsguard-app.exe`, Start menu "UPS Guard"):
  - live dashboard (load in % and watts, battery, runtime, temperature, input/output voltage and frequency, and a Health card listing any fault or UPS warning in plain words);
  - history graphs over 1 hour, 6 hours, 24 hours or 7 days: load (average and peak), battery charge, wall and output voltage, with power cuts shaded;
  - events list with a *Problems only* filter;
  - settings with Save, and UPS controls: quick battery test (about 10 s), stop test, beeper sound on/off;
  - optional tray icon (green, orange or red dot, values in the tooltip) that starts at sign-in; closing the window then keeps it in the tray. About 2 MB.
- **Shared values** for other apps (for example AIO Screen boxes): shared memory `Global\UpsGuard.Status`, layout in [`src/share.rs`](src/share.rs).

Questions (`Q...`) are sent freely. The only other commands it can send are a fixed list in code (`ups::Control`): `T` (quick battery test), `CT` (stop test), `PEA` / `PDA` (beeper/alarm on or off), `S<n>` (output off in *n* minutes, back on with mains) and `CS` (cancel that). Nothing can change the UPS settings or start the deep battery test. The app asks the service for these over the pipe `\\.\pipe\UpsGuard` (signed-in users only, local only).

## Install

Download `upsguard.exe` and `upsguard-app.exe` from the [releases](https://github.com/Schorakbi/ups-guard/releases), put them in the same folder, then in PowerShell **as administrator**:

```powershell
.\upsguard.exe install
```

This copies both to `C:\Program Files\UpsGuard`, registers and starts the service, adds the Start menu shortcut and an entry in Settings > Apps. Stop ViewPower first (`sc.exe stop upsMonitor`): two programs can't talk to the UPS at once.

New installs start in **test mode** (`dry_run = true`): power cuts are handled and logged, but it only writes what it *would* do. Unplug the UPS from the wall for a minute to check, then untick *Test mode* in the app's Settings.

Uninstall from Settings > Apps, or `upsguard.exe uninstall` (administrator). Settings and log stay in `C:\ProgramData\UpsGuard`.

## Command line

```
upsguard status      read the UPS once and print everything
upsguard run         watch in a console window (Ctrl+C to stop)
upsguard simulate    pretend power cut (about 100 s, always a dry run) to test the rules and messages
upsguard install     install and start the service (administrator)
upsguard uninstall   remove the service (administrator)
```

## Settings

`C:\ProgramData\UpsGuard\config.ini` (also editable in the app; the service reloads it within seconds):

| Key | Default | |
|---|---|---|
| `action` | `hibernate` | `hibernate`, `shutdown` or `none` |
| `dry_run` | `true` | only log what would happen |
| `after_minutes` | `5` | act after this long on battery (0 = only on low battery) |
| `min_capacity` | `30` | act at this charge (%) |
| `min_runtime` | `5` | act at this runtime left (min) |
| `countdown_seconds` | `60` | warning with OK / Cancel before acting |
| `poll_seconds` | `5` | reading interval on mains power (1 to 60); on battery it reads every second |
| `notify` | `true` | messages on screen |
| `ups_off` | `false` | also turn the UPS output off after the PC shuts down for a power cut |
| `ups_off_minutes` | `2` | how long after (1 to 10 min): time for Windows to finish |

For tests, the environment variable `UPSGUARD_DIR` points the program at another data folder.

## How it talks to the UPS

The UPS shows up as a plain HID device. A command such as `QGS\r` is sent in 8-byte output reports; the answer comes back in 8-byte input reports, ending with `\r`. Used: `QMOD` (mode), `QGS` (voltages, frequency, load, battery voltage, temperature, flags), `QBV` (battery charge and runtime), `QWS` (64 warning bits, checked on every read), `QMD` (model). Commands are answered `(ACK` or `(NAK`. The status flags and the warning names are read as the [Network UPS Tools](https://networkupstools.org/docs/man/nutdrv_qx.html) voltronic driver reads them.

Tested with a BlueWalker online UPS reporting model `WPHVT1K0` (1000 VA / 900 W, 2 x 12 V).

## Build

Rust stable (the GNU toolchain works without Visual Studio). The logo is linked into both exes from `assets/upsguard-icon.o`, a resource object made by `tools/make_icon_obj.py` from the PNGs that `tools/logo.ps1` draws (no resource compiler needed):

```
cargo build --release
```

## License

MIT

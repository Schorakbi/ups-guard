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
  - after one Cancel, it only acts again if the UPS itself reports battery low; after a second Cancel, it leaves it to you until the power comes back.
- **App** (`upsguard-app.exe`, Start menu "UPS Guard"): live dashboard (load in % and watts, battery, runtime, temperature, input/output voltage and frequency, and a Health card listing any fault or UPS warning in plain words), events list with a *Problems only* filter, settings with Save (including how often to check the UPS).
- **Shared values** for other apps (for example AIO Screen boxes): shared memory `Global\UpsGuard.Status`, layout in [`src/share.rs`](src/share.rs).

Only *questions* are ever sent to the UPS (commands starting with `Q`, enforced in code): nothing here can switch the UPS off, change its settings or start a battery test.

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

## How it talks to the UPS

The UPS shows up as a plain HID device. A command such as `QGS\r` is sent in 8-byte output reports; the answer comes back in 8-byte input reports, ending with `\r`. Used: `QMOD` (mode), `QGS` (voltages, frequency, load, battery voltage, temperature, flags), `QBV` (battery charge and runtime), `QWS` (64 warning bits, checked on every read), `QMD` (model). The status flags and the warning names are read as the [Network UPS Tools](https://networkupstools.org/docs/man/nutdrv_qx.html) voltronic driver reads them.

Tested with a BlueWalker online UPS reporting model `WPHVT1K0` (1000 VA / 900 W, 2 x 12 V).

## Build

Rust stable (the GNU toolchain works without Visual Studio):

```
cargo build --release
```

## License

MIT

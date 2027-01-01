# open-ndev

Linux userspace tools for the Nintendo NDEV hardware. 

Supports ODEM for GameCube/Wii games, and running DOL or ELF files.

Communicates directly with the NDEV DI/EXI USB devices via `libusb`, with no kernel driver required.

## Building

```bash
cargo build --release
```

Requires `libusb-1.0` development headers:

```bash
# Debian/Ubuntu
sudo apt install libusb-1.0-0-dev

# Fedora
sudo dnf install libusb1-devel

# Arch
sudo pacman -S libusb
```

Binaries are placed in `target/release/`.

Install [RVT-H Tool (`rvthtool` v2.0.1, source mirror)](https://github.com/DrCrinkle/rvthtool/tree/v2.0.1) on `PATH` to convert retail Wii images or run Wii DOL/ELF files. It is not required to build the tools, run GameCube software or serve existing NDEV images.

## Tools

### ndevd (experimental)

Serve a native Wii launcher and a folder of games over DI and MrEXI. The Linux host handles navigation, layout, fonts and launching. The embedded Wii client reports Wii Remote and GameCube controller input and renders drawing commands. Normal builds need no PowerPC toolchain. Install `rvthtool` to package the launcher disc.

```bash
cargo build --release
target/release/ndevd -f firmware ~/Downloads/ndev
```

Start with a freshly powered NDEV. Press a button on a Wii Remote already paired with the console, or use a GameCube controller in port 1. Hold the Wii Remote upright. Use the D-pad to browse and A to launch. With a powered sensor bar, point at a tile and press A to launch it. D-pad input hides the pointer until you move the Remote. Use **− / +** on the Wii Remote or **L / R** on the GameCube controller to switch pages. Left and right wrap across pages. Keep the host running: it serves disc reads on demand.

The header shows the first connected Wii Remote and its approximate charge in four bars. The client reads installed IOS slots from the console at startup. A red IOS label means the game requests a missing slot. This checks presence, not whether an IOS is functional. If the inventory is unavailable, the launcher skips these warnings.

**Before launch**, `ndevd` checks the disc layout and required IOS without hashing the image. A missing IOS prompts **A** to proceed or **B** to cancel. Invalid layouts stop the launch. Use **Verify** in the dashboard to check a disc without launching it. Wii verification runs `rvthtool verify`. GameCube discs have no equivalent embedded hashes, so verification checks the boot layout, executable and file bounds. DLF layouts and temporary DOL/ELF discs skip verification.

**Return to the menu:** Press **Eject** on the NDEV during a game. For Wii games, try **HOME → Wii Menu**. If the NDEV starts booting the disc again after a drive reset, `ndevd` returns to the launcher instead. This detects a repeat Wii disc boot, not the button press itself. Normal motor stops and drive resets alone are ignored. To return manually from a second terminal, run the `kill -USR1 <pid>` command printed by `ndevd` when it launches the game. This remounts the menu and resets the console. Save first and wait for any writes to finish. There is no in-game controller shortcut: the menu client stops running when a game boots. Ctrl+C stops the host instead.

The launcher watches one directory while the menu is open. New, renamed and removed files appear after two stable polls (about a second). The selection follows the same file when possible. The footer shows conversion progress per stage and animates while the total is unknown. Use `.gc.dol` for GameCube executables. Other `.dol` and `.elf` files use Wii mode. Add `--hbc /path/to/hbc-launch.dol` for a dedicated Homebrew Channel tile using a standalone launchable build. It does not install channels or load WADs.

#### Developer console

Add `--http 127.0.0.1:8080` to the usual `ndevd` command to enable the [browser dashboard and HTTP API](homebrew/dashboard.md). Open http://127.0.0.1:8080 without logging in. Use `--origin` with a private HTTPS proxy for authenticated network access. Drop a trusted Wii ELF/DOL or native GameCube DOL to run it, browse the library, inspect DI activity or return to the launcher. No HTTP listener is started by default.

#### Launcher development

While the menu is visible, stop the host with Ctrl+C, rebuild, then run the same command with `--attach`. This reconnects without booting another disc. Use a cold boot after changing the Wii client or wire protocol.

To preview a zero-based tile selection on Linux without USB hardware:

```bash
cc -O2 launcher/preview.c -o target/preview
target/release/ndevd --preview 0 ~/Downloads/ndev | target/preview | ffplay -f rawvideo -pixel_format yuyv422 -video_size 640x480 -
```

Only client changes need `sh launcher/build.sh`. Install devkitPro’s `wii-dev` toolchain and set `DEVKITPRO` first (tested with devkitPPC GCC 16.2.0 and [libogc](launcher/libogc-LICENSE) 3.2.1). This regenerates `launcher/menu.elf`. Rebuild `ndevd` to embed it.

MrEXI shared RAM uses big-endian 32-byte headers. At offset 0 the client publishes `NDV2`, session, held buttons, displayed frame ID, tick counter and optional pointer at byte 20 (bit 31 set, X in bits 16–30 and Y in bits 0–15). Byte 24 starts a status word: bit 31 indicates a valid 32-byte IOS bitmap at offset `0x1fe0`, bits 8–15 identify the first connected Remote (1–4, zero if absent), and bits 0–7 hold its raw battery reading. At offset 32 the host publishes `HOS2`, session, frame ID, byte length and payload checksum after writing commands at offset 64. The client acknowledges each rendered frame before the host reuses the buffer. Only changed screens are sent.

### ndev-info

Display detected NDEV hardware and basic status.

```bash
ndev-info
```

Scans USB for DI (VID:057E PID:0302) and EXI (VID:057E PID:0301) devices, opens the first of each, and prints endpoint info, firmware status, and register state.

### ndev-debug

Read EXI mailbox messages from a running console. The default prints ASCII lines in console byte order. Use `--words` for 32-bit markers or binary messages, including zero. This is not the NDEV serial console.

```bash
ndev-debug --no-fw -d 0 --words
```

### ndev-fwload

Upload FX2 microcontroller firmware or program the FPGA bitstream.

```bash
# Load FX2 firmware onto DI device 0
ndev-fwload fx2 di 0 firmware/DITOUSB_fx2.bin

# Program FPGA on DI device 0
ndev-fwload fpga di 0 firmware/DITOUSB_fpga.bin

# Same for EXI
ndev-fwload fx2 exi 0 firmware/EXITOUSB_fx2.bin
ndev-fwload fpga exi 0 firmware/EXITOUSB_fpga.bin
```

The device re-enumerates after FX2 firmware upload — you may need to re-open it before programming the FPGA.

### ndev-run

Run a disc image or standalone executable. DOL and 32-bit big-endian PowerPC ELF inputs default to Wii mode.

```bash
ndev-run program.dol
ndev-run program.elf
ndev-run -v game.iso
ndev-run game.rvz
```

You could launch nanddumper@IOS this way to dump your NAND.

For Wii DOL and ELF inputs, `ndev-run` reads `src/bin/ndev_run/apploader.img` at runtime and uses `rvthtool` (tested with 2.0.1) to build a temporary IOS 33 development disc. Install `rvthtool` on `PATH`. Set `NDEV_APPLOADER` to use a different file. Disc images follow the same conversion rules as `ndev-odem`.

For a **GameCube DOL**, use `--gc`:

```bash
ndev-run --gc program.dol
```

### ndev-odem

Main disc emulator. Serves disc data to the NDEV hardware over USB, emulating a Wii/GameCube DVD drive.

**Automatic firmware**: `ndev-odem` automatically detects whether the NDEV hardware needs FX2 and/or FPGA firmware and uploads it before starting emulation. No manual `ndev-fwload` step is needed.

```bash
# Basic usage (firmware auto-detected and uploaded if needed)
ndev-odem game.dlf
ndev-odem game.gcm

# Verbose mode (logs firmware steps + all DI commands)
ndev-odem -v game.dlf

# Use a specific DI device index
ndev-odem -d 1 game.dlf

# Explicit firmware directory
ndev-odem -f /path/to/firmware game.dlf

# Skip automatic firmware (assumes device is already initialized)
ndev-odem --no-fw game.dlf
```

Firmware files are searched in order:
1. Path given via `-f` / `--firmware-dir`
2. `<executable-dir>/firmware/`
3. `./firmware/`
4. `/usr/share/ndev/firmware/`
5. `/usr/local/share/ndev/firmware/`

Supported disc formats:

| Extension | Description |
|-----------|-------------|
| `.dlf`    | NDEV disc layout file (text CSV mapping offsets to host files) |
| `.gcm`    | Raw GameCube disc image or NDEV disc image |
| `.iso`    | Raw GameCube or Wii disc image without an SDK header |
| `.wbfs`   | Wii disc image read by `rvthtool` |
| `.rvz`, `.wia`, `.gcz`, `.ciso` | Compressed Wii or GameCube images |
| `.tgc` | GameCube disc container |
| `.nfs` | Wii U Virtual Console Wii title. Open `content/hif_000000.nfs` with the original directory structure intact. |
| `.rvm`    | Raw Wii (Revolution) disc image |
| `.rpf`    | Raw partition file |

Both launchers convert retail Wii images automatically before USB setup. For split WBFS files, open the `.wbfs` file and keep the numbered parts alongside it. Raw GameCube discs and existing NDEV images open directly.

RVZ, WIA, GCZ, CISO, TGC and NFS are read using [nod](https://github.com/encounter/nod).

Converted images are saved **beside the source**. For example, `game.rvz` produces `game.gcm`. Wii conversions include the 32 KiB SDK header (`rvthtool --ndev`). GameCube conversions are raw GCMs. A retail Wii `.gcm` input produces `game.ndev.gcm` instead.

Run the same command to reuse the GCM. If the source or a split part is newer, the launcher replaces the previous conversion only after the new one succeeds. It refuses to overwrite an unrelated GCM. You can also launch the GCM directly.

The source directory must be writable, support hard links and user extended attributes, and have space for up to two full images during conversion. DOL and ELF builds remain temporary under `$XDG_CACHE_HOME/ndev` (default `~/.cache/ndev`).

Native GameCube booting is fully supported.

Press `Ctrl+C` to stop emulation.

### ndev-makedlf

Build DLF disc layout files from a directory tree or DDF definition file.

```bash
# From a directory
ndev-makedlf -d /path/to/dvdroot output.dlf

# From a DDF file
ndev-makedlf -ddf game.ddf -o game.dlf

# Wii mode (64-bit offsets)
ndev-makedlf -w -d /path/to/dvdroot output.dlf

# Explicit files with custom alignment
ndev-makedlf -a 0x10000 output.dlf system.dsf data.bin

# Verbose (prints layout table)
ndev-makedlf -v -d /path/to/dvdroot output.dlf
```

### ndev-ctl

Send control signals to the NDEV hardware and connected console.

```bash
# Reset the console (hardware reset via EXI HRESET line)
ndev-ctl reset

# Simulate disc eject (pulse the EJECT control bit)
ndev-ctl eject

# Simulate disc insert (pulse the COVER control bit)
ndev-ctl insert

# Set cover state directly
ndev-ctl cover-open
ndev-ctl cover-close

# Read DI/EXI status registers
ndev-ctl status

# Use a specific device index
ndev-ctl reset -d 1

# Verbose (shows firmware auto-init steps)
ndev-ctl reset -v
```

| Command | Signal | Interface | Description |
|---------|--------|-----------|-------------|
| `reset` | HRESET (EXI reg 0, bit 7) | EXI | Asserts then deasserts the console hardware reset line |
| `eject` | EJECT (DI reg 0x0E, bit 4) | DI | Pulses the disc eject signal |
| `insert` | COVER (DI reg 0x0E, bit 3) | DI | Pulses the disc cover signal (open → close) |
| `cover-open` | COVER (DI reg 0x0E, bit 3) | DI | Sets cover to open state |
| `cover-close` | COVER (DI reg 0x0E, bit 3) | DI | Sets cover to closed state |
| `status` | — | DI + EXI | Reads and displays device registers |

## Library Usage

The crate also exposes a public library API:

```rust
use ndev::{usb, firmware, dlffile, odem, wii_crypto};
use std::path::Path;

// Initialize USB subsystem
usb::init().unwrap();

// Open DI device with automatic firmware upload
let di = firmware::ensure_di_ready(0, None, true).unwrap();
let disc = dlffile::open(Path::new("game.dlf")).unwrap();

// Start emulation
let mut emu = odem::create_with_start(di, disc, true).unwrap();

// ... wait for Ctrl+C ...

emu.stop();
```

### Module overview

| Module | Description |
|--------|-------------|
| `ndev::usb` | Core USB transport (device enumeration, vendor requests, bulk transfers, FX2/FPGA firmware upload) |
| `ndev::ditousb` | DI (Disc Interface) — FPGA register access, FIFO control, EEPROM, status/control registers |
| `ndev::exitousb` | EXI (External Interface) — register/memory/EEPROM/flash access, 32-bit mailbox RxD/TxD |
| `ndev::dlffile` | Disc file parser (DLF text format, raw GCM/RVM/RPF images) |
| `ndev::firmware` | Automatic firmware detection and upload (FX2 + FPGA for DI and EXI devices) |
| `ndev::odem` | Emulator core — full DI command dispatch (21 commands), drive state machine, audio streaming |

## USB Permissions

On Linux, you'll likely need a udev rule to access the NDEV hardware without root:

```bash
# /etc/udev/rules.d/99-ndev.rules
SUBSYSTEM=="usb", ATTR{idVendor}=="057e", ATTR{idProduct}=="0301", MODE="0666"
SUBSYSTEM=="usb", ATTR{idVendor}=="057e", ATTR{idProduct}=="0302", MODE="0666"
```

Then reload: `sudo udevadm control --reload-rules && sudo udevadm trigger`

## Typical Workflow

1. Connect NDEV hardware via USB
2. Place firmware files in `./firmware/` (or use `-f` to point elsewhere)
3. Run emulator: `ndev-odem -v game.dlf`

Firmware upload is automatic — the tool checks the FX2 `bcdDevice` field and FPGA DONE pin, uploading only what's needed.

For manual control, `ndev-fwload` is still available:

```bash
ndev-fwload fx2 di 0 firmware/DITOUSB_fx2.bin
ndev-fwload fpga di 0 firmware/DITOUSB_fpga.bin
ndev-info
```

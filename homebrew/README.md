# Wii homebrew telemetry

Only for our own instrumented Wii builds on NDEV. With devkitPro’s Wii toolchain and `DEVKITPRO` set, run `sh homebrew/build.sh` from the project root. The optional first argument overrides the output directory (`target/homebrew`). Upload `telemetry.elf` as Wii and start the run with e.g. `{"upload_id":"<id>","telemetry":true}`. The example logs startup, then sends `frames` and a heartbeat every 60 retraces.

Link `telemetry.c` with libogc and include `telemetry.h`. Call `telemetry_init()` once at startup, then use the three send functions from the same thread. No retries or host acknowledgements. A busy channel drops the event; a transfer timeout disables sending. A true send result means local transfer, not host acceptance.

## Daemon integration

For each opted-in Wii homebrew run, call `Reader::start(exi)?` on **MrEXI**, not EXI2, just before switching. Keep that reader and call `poll(exi)?` periodically while serving (e.g. every 100 ms). Serialize access to the bridge. Drop the reader on failure, return or replacement. `Reader::default()` is inactive and does no I/O. Never reuse a reader across runs. Bound retained log entries and distinct metric names in the consumer.

## MrEXI shared RAM (big-endian)

- `0x1840`: 32-byte arm block, two copies of `NTL1` + 12 fresh random bytes. The helper latches one copy and clears the block. The reader ignores records from other sessions; RAM survives reset.
- `0x1860..0x1c60` (end exclusive): eight 128-byte slots, indexed by `(sequence - 1) % 8`. Sequence starts at 1 and wraps as u32. Each poll reads four fixed 256-byte chunks. No command or address comes from the payload.
- Slot: 16-byte session, u32 sequence, u8 kind, u8 payload length, two zero bytes, 100-byte zero-padded payload, u32 checksum. Fold the first 124 bytes from zero with `sum = sum * 31 + byte` modulo 2³².
- Kind 1: 1–100 UTF-8 bytes without control characters. Kind 2: finite binary64 followed by a name matching `[A-Za-z][A-Za-z0-9_.-]{0,31}`. Kind 3: empty heartbeat. Invalid records are ignored. The next valid sequence accounts for gaps as `Dropped(n)`.

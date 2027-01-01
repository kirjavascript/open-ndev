# NDEV developer console

Run from the crate root. One daemon owns USB. The HTTP server is optional, uses no Wii networking and serves its own HTML, CSS and JavaScript.

    cargo build --release
    target/release/ndevd --http 127.0.0.1:8080 -f firmware ~/Downloads/ndev

Open http://127.0.0.1:8080. Direct loopback access requires no login. Host and browser Origin checks still apply. Other local processes can also control the kit. Only upload trusted programs. Never forward the unauthenticated listener to a network.

Use --attach only when the existing menu is idle. Stop the previous daemon first. If the kit loses power, the dashboard stays available. The launcher reconnects automatically when all three USB devices return. Reconnect retries immediately. A failed connection does not replay the previous launch. The daemon does not recover a live title after a USB disconnect.

## Edit, build, run

Drop one executable or browse for a file. ELF is Wii only, .gc.dol means GameCube in the browser, other DOLs follow the selected target. Uploads are limited to 64 MiB each. The last five are kept in private cache directories for this session, including any pinned active upload. The library directory is not modified by uploads. Use the library for disc images.

A drop launches from the idle menu. During a run, confirm replacement of that exact run. The current disc stays mounted during preparation. Warnings require confirmation on the web or, if visible, on the Wii menu. Cancellation before switching leaves the old disc mounted. Return to launcher resets the kit; save first. A failed switch after the old disc has stopped cannot restore the running application.

**Verify** runs separately from launch and never resets the console. It checks the prepared image, so a compressed disc may need conversion first. Wii hashes are checked with rvthtool; scrubbed images may fail despite booting. For GameCube only the disc layout and file bounds are checked. Verified and failed results persist under $XDG_CACHE_HOME/ndev/verification (default ~/.cache/ndev/verification). Changed source parts or converted images invalidate the result. A launch always checks layout and IOS, never hashes, even after a failed verification.

For Makefiles or editor tasks (Python 3, no third-party packages):

    python3 homebrew/run.py build/game.elf
    python3 homebrew/run.py --gc build/demo.dol
    python3 homebrew/run.py --replace 12 build/game.elf
    sh homebrew/build.sh
    python3 homebrew/run.py --telemetry target/homebrew/telemetry.elf

Serving means disc emulation started and reset was sent. It does not mean the game reached main. The timeline shows first command and completed read when observed. Only an [instrumented Wii build](README.md) reports target logs, counters or heartbeat over MrEXI. Enable telemetry only for these builds. It does not capture retail OSReport. DI charts show delivered data, command rate and mean completed read latency, including emulated seek time, not game FPS. Samples are taken roughly four times per second while serving a title. Use -v for additional trace summaries. Menu controller data is last seen while a title runs.

## API

All paths below are relative to /api/v1. Only proxy mode requires Authorization: Bearer TOKEN. POSTs require X-Ndev: 1 and JSON ({} if no fields) except the multipart upload. Errors contain code and message. Command acceptance returns HTTP 202 with an id; poll jobs/{id} for completion. HTTP 409 means state changed, another job is in progress or an explicit replacement is required. Refresh status rather than retrying blindly.

    api=http://127.0.0.1:8080/api/v1
    ndev() { curl -fsS -H 'X-Ndev: 1' "$@"; }
    ndev "$api/status"
    ndev -F file=@build/game.elf "$api/uploads?target=wii"
    ndev --json '{"upload_id":"ID_FROM_UPLOAD"}' "$api/runs"
    ndev "$api/jobs/12"
    ndev --json '{}' "$api/launcher"
    ndev -N "$api/events"

| Method | Path | Behaviour |
| --- | --- | --- |
| GET | status | State, hardware, run, job, milestones, last error and target metrics |
| GET | library, uploads | Arrays of current source IDs. Library IDs can change after a rescan. Disc verification is unchecked, verified or failed; null for unsupported entries |
| POST | library/{id}/verify | Run a cancellable verification job without launching the disc |
| POST | uploads?target=wii or uploads?target=gc | One multipart file field, returns metadata and an ID, never launches by itself |
| POST | runs | One of upload_id or library_id. Optional numeric replace_run_id and boolean telemetry |
| GET | jobs/{id} | Latest phase, progress, warning, error, done, run_id. Last 64 jobs |
| POST | jobs/{id}/confirm or jobs/{id}/cancel | Resolve a warning or cancel preparation |
| POST | launcher | Cancel preparation and return to the launcher. No reset if already there |
| POST | reconnect | Retry immediately instead of waiting for the next automatic attempt |
| GET | metrics | Rolling 480 DI samples, tagged by run_id |
| GET | logs | Last 2,000 entries; filter by source, level, run_id, q, limit |
| GET | events | SSE JSON {type,data}. Send Last-Event-ID to resume. Refresh snapshots on snapshot or gap |
| POST | session | Proxy mode only. Browser login with bearer token; returns an HttpOnly SameSite=Strict cookie. Browser POSTs with a cookie require matching Origin |

## Phone access

With --origin the daemon prints the location of a private token file. Copy its contents into the sign-in prompt. Restarting invalidates browser sessions. For automation supply NDEV_HTTP_TOKEN before startup (at least 32 non-space printable ASCII characters, use a random value).

Keep the daemon bound to loopback. Use a private HTTPS reverse proxy reachable by your phone, with a trusted certificate. Do not forward a public port. Example for a private DNS name, replacing ndev.example.test with your own name:

    target/release/ndevd --http 127.0.0.1:8080 --origin https://ndev.example.test -f firmware ~/Downloads/ndev

Example Caddy site on the same machine, with the internal CA trusted on the phone:

    ndev.example.test {
        tls internal
        reverse_proxy 127.0.0.1:8080 {
            flush_interval -1
        }
    }

Preserve Host and Origin and disable buffering for SSE. With --origin only that HTTPS authority is accepted, including for scripts. Use the proxy URL instead of localhost for curl. The included Python helper is for direct loopback mode only. Sign in on the phone with the same session token. Never put the token in a URL.

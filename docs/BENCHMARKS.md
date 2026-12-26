# Benchmarks and comparison methodology

How we measure SuperRemote against Sunshine (host) + Moonlight (client). Numbers are only
comparable when the setup is identical. Record the setup with every result.

## Hard targets

| Metric | Host target | Client target |
|---|---|---|
| RSS idle | < 20 MB | < 40 MB |
| RSS streaming 1080p60 | < 60 MB | < 80 MB |
| CPU idle (no client) | ~0 % | — |
| CPU streaming 1080p60 (HW encode/decode) | < 3 % of one core | < 3 % |
| Static screen | 0 fps captured/encoded/sent | renders nothing new |
| Glass-to-glass latency LAN | < 16 ms at 60 fps | |
| Binary size (release, stripped) | < 8 MB | < 10 MB |

## Setup (same for both systems)

- Host and client on the same LAN, wired Ethernet (no Wi-Fi), same switch; note the NIC speeds.
- Same host machine and OS, same client machine and OS. Record CPU/GPU model, macOS version.
- Same display configuration on the host: 1920x1080 @ 60 Hz, single display, scaling 100 %.
  Both systems capture the same display.
- Client window 1920x1080, fullscreen, vsync on (Moonlight default). SuperRemote: `srclient`
  with default presenter settings.
- Same video settings: H.264 hardware encode, 20 Mbps target, 60 fps, 1080p (Moonlight: 20 Mbps,
  60 fps, 1080p, H.264). Audio at defaults (48 kHz stereo).
- Warm-up: stream for 30 s before starting any measurement. Then 3 runs of 60 s each; report
  the median run.
- Close other apps; disable Spotlight indexing and automatic updates for the test.
- Both systems use their low-power/idle defaults (no polling, hardware codecs).

## Scenarios

1. **Idle (host only, no client connected):** 60 s. Measure host RSS and CPU.
2. **Static desktop:** stream a still desktop (no cursor movement, clock hidden or frozen) for
   60 s. Measure host + client CPU, RSS, and video FPS (host `--stats`, Moonlight overlay).
   Target: 0 fps captured/encoded/sent.
3. **Desktop work:** 60 s of a scripted workload: window moves, scrolling a long document,
   cursor motion. Measure CPU/RSS and average bitrate.
4. **1080p60 full-motion video:** 60 s of a 1080p60 test clip played fullscreen (local file,
   looped). Measure CPU/RSS, fps, bitrate, dropped frames.
5. **Glass-to-glass latency:** high-speed camera (240 fps) filming host screen and client screen
   side by side, or the watermark method (host shows a counter/clock with ms resolution,
   client displays it, film both). Measure 20 samples per system; report median and p95, in ms.
   SuperRemote alternative that removes the camera: `sr-testkit` watermark latency (frame id +
   pts in the frame, read back after decode) gives pipeline latency from capture to decode,
   excluding display scan-out (~+8–16 ms). Report both if possible; compare like with like.
6. **Binary size:** `ls -l target/release/srhost target/release/srclient` after
   `cargo build --release`. Compare with the equivalent Moonlight/Sunshine executables
   (Moonlight app bundle size, Sunshine binary).
7. **Idle CPU with client connected but static:** same as scenario 2; report host and client
   CPU % of one core.

## Tools

- `scripts/measure.sh` — samples `%CPU` and RSS (`ps -o %cpu=,rss= -p PID`) every second and
  writes CSV + mean/max summary.

  ```sh
  scripts/measure.sh -d 60 -i 1 -o host-static.csv srhost
  scripts/measure.sh -d 60 -i 1 -o client-static.csv srclient
  ```

  Run it once per process (or pass a PID). Run it during each scenario.
- `top -l 0 -pid PID -stats pid,cpu,mem` as a cross-check. On macOS, `ps %CPU` is a decaying
  average over recent samples; a 1 s interval gives a usable one-second average. For CPU
  breakdown use `sample PID 5` or Activity Monitor.
- Binary size: `ls -l target/release/{srhost,srclient}`.
- Latency: camera method or `sr-testkit` watermark (`crates/sr-testkit`).
- Network: `nettop -p PID` or `nload` for bitrate cross-check; host `--stats` prints fps, bitrate,
  stage latencies every 2 s.

## Report template

| Metric | SuperRemote host | Sunshine host | SuperRemote client | Moonlight client |
|---|---|---|---|---|
| RSS idle (MB) | | | | |
| RSS static stream (MB) | | | | |
| RSS 1080p60 (MB) | | | | |
| CPU idle (%) | | | | |
| CPU static stream (%) | | | | |
| CPU 1080p60 (%) | | | | |
| Static video FPS | | | | |
| Glass-to-glass latency median (ms) | | | | |
| Glass-to-glass latency p95 (ms) | | | | |
| Binary size (MB) | | | | |

Also record: date, host hardware, client hardware, OS versions, Sunshine/Moonlight versions,
network link, bitrate setting, codec, warm-up time, number of runs.

## Fairness notes

- Compare like with like: same codec, bitrate, fps and resolution. Sunshine/Moonlight defaults
  may differ (e.g. Moonlight enables V-Sync, frame pacing, HEVC if chosen); record every setting.
- Measure both host and client; total system CPU is the sum.
- Warm caches differ between first and later runs; always discard the first 30 s.
- Do not report best-case numbers. Report median of 3 runs and keep the raw CSV files.
- Idle CPU must be measured with nothing driving input and no client inbox open for Moonlight;
  Sunshine keeps its web UI; note if it is running.

## Windows encoder comparison

Use this separate offline test to compare the video payload and decoded quality
of the host's profiles. Build the benchmark with
`sh scripts/make-windows-ffmpeg.sh --bench`. Copy `target/ffmpeg/fernlicht-bench.exe`
and `scripts/measure-windows-ffmpeg.ps1` to a folder on the Windows machine.
Use a full FFmpeg build with ffprobe, libx264, libvmaf and drawtext on PATH.
The scrolling test needs Consolas and about 1 GiB of temporary disk space.

Run the following in PowerShell from that folder on a machine with AV1 NVENC.

```powershell
foreach ($scene in "Motion", "Scroll") {
    foreach ($run in 1..3) {
        .\measure-windows-ffmpeg.ps1 -Scene $scene -Cases x264,fastAV1,AV1 |
            Export-Csv -NoTypeInformation -Path "$scene-$run.csv"
    }
}
```

Each scene contains 180 moving frames and 120 held frames at 1080p60.
`Motion` uses testsrc2. `Scroll` moves synthetic text up six pixels per frame.
The script scores every decoded frame so the sampling interval cannot line
up with periodic quality changes. `x264` is the original ultrafast baseline.
`AV1` uses the automatic profile through 60 fps. `fastAV1` runs the higher
frame rate profile on the same input for a controlled comparison.

Report the median of each metric across runs for each scene and profile.
Compute percentage savings as `100 * (1 - new Kbps / baseline Kbps)`.
Read `MotionVmaf` separately from the whole clip's `MeanVmaf` and check
`PeakHeldBytes` for large refresh frames. The test feeds all 300 frames to
each encoder. It excludes live capture, idle suppression, audio, transport
overhead, retransmissions and display latency.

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
foreach ($scene in "Continuous", "Motion", "Scroll") {
    foreach ($run in 1..3) {
        .\measure-windows-ffmpeg.ps1 -Scene $scene -Cases x264,AV1,savingAV1,qualityAV1 |
            Export-Csv -NoTypeInformation -Path "$scene-$run.csv"
    }
}
```

Each scene contains 300 frames at 1080p60. `Continuous` runs testsrc2 for
all five seconds. Its motion metrics cover the entire clip and its hold
metrics are empty. `Motion` uses testsrc2 for 180 frames and repeats the
last picture for 120 frames. `Scroll` moves synthetic text up six pixels
per frame for 180 frames and holds the last view for 120 frames.
The script scores every decoded frame so the sampling interval cannot line
up with periodic quality changes. `x264` is the original ultrafast baseline.
`AV1`, `savingAV1` and `qualityAV1` use the host's `balanced`, `saving` and
`quality` levels through 60 fps. Add `fastAV1` to test the higher frame
rate automatic profile on the same input. All three scenes use the same
18 Mbps ceiling.

Report the median of each metric across runs for each scene and profile.
Compute percentage savings as `100 * (1 - new Kbps / baseline Kbps)`.
Read `MotionVmaf` separately from the whole clip's `MeanVmaf` and check
`PeakHeldBytes` for large refresh frames. The test feeds all 300 frames to
each encoder. It excludes live capture, idle suppression, audio, transport
overhead, retransmissions and display latency.

### RTX 5070 results

These are medians of three offline runs per scene and profile on a Windows 11
VM with FFmpeg 9.1. Rates are video payload in kbit/s. Savings compare each
profile with `x264`. VMAF covers all 300 frames. The last two columns count
only the frames that move, so the still part cannot hide a drop in quality.

| Scene | Profile | kbit/s | Saved | VMAF | Saved, moving | VMAF, moving |
|---|---|---:|---:|---:|---:|---:|
| Continuous | `x264` | 17,924.1 | – | 95.24 | – | 95.24 |
| Continuous | `AV1` | 6,338.2 | 64.6% | 94.36 | 64.6% | 94.36 |
| Continuous | `savingAV1` | 3,476.8 | 80.6% | 91.92 | 80.6% | 91.92 |
| Continuous | `qualityAV1` | 9,109.7 | 49.2% | 95.49 | 49.2% | 95.49 |
| Motion | `x264` | 11,871.9 | – | 95.94 | – | 95.00 |
| Motion | `AV1` | 3,995.3 | 66.3% | 95.14 | 64.8% | 93.83 |
| Motion | `savingAV1` | 2,258.6 | 81.0% | 93.56 | 80.8% | 91.28 |
| Motion | `qualityAV1` | 5,708.5 | 51.9% | 95.88 | 49.4% | 95.04 |
| Scroll | `x264` | 3,301.6 | – | 98.91 | – | 99.93 |
| Scroll | `AV1` | 608.2 | 81.6% | 98.92 | 80.5% | 99.96 |
| Scroll | `savingAV1` | 589.8 | 82.1% | 98.86 | 81.1% | 99.96 |
| Scroll | `qualityAV1` | 640.1 | 80.6% | 98.94 | 79.5% | 99.96 |

`savingAV1` reaches 80% on every scene, also when only moving frames count.
On continuous motion it uses 45.1% less video data than automatic AV1. The
price is softer motion: on testsrc2 it falls short of 95 VMAF.

`qualityAV1` stays above 95 VMAF on every scene, also when only moving frames
count. That matches the `x264` baseline on moving frames with about half the
data. It uses 43.7% more than automatic AV1 on continuous motion.

No tested setting reached 80% and 95 VMAF together on testsrc2. Results
depend on content and the rate cap. This is synthetic video, so expect other
numbers in games.

### Choosing how much data to take

The host knows five levels. By itself it looks for the best one that the
network carries, tries a better one from time to time, and switches while the
picture goes on.

| Level | In the app | Effect |
|---|---|---|
| `quality` | Qualität | Sharper motion, more data |
| `balanced` | Ausgewogen | Balances detail and data |
| `saving` | Sparsam | Less data, softer motion |
| `ultra` | Ultrasparsam | For the road: up to 30 pictures a second, coarser |
| `extreme` | Extrem sparsam | As little as possible: up to 20 pictures a second, much coarser |

In the tables above `balanced` is called `AV1`. `ultra` and `extreme` have not
been measured on a graphics card yet.

The app decides what the automatic choice may take. With mobile data or a
phone's hotspot that is `ultra` at best, in Low Data Mode (Mac) or with Data
Saver (Android) `extreme`. A host that answers as quickly as over a cable is
not behind that hotspot, so nothing is saved there.

A level or a bitrate chosen in the app, under **Datenverbrauch**, takes
precedence. On the host `srhost --level ultra` sets the level for clients that
choose none. To keep it, also for "Mit Windows starten", put `level = ultra`
in `%APPDATA%\superremote\srhost.conf`. Create the file if it is missing. The
files `Fernlicht-Host-*.cmd` start the host with a level. Exit the running one
first, because a second start only shows its window. `--av1-profile` and
`av1_profile`, the names from when there were three, still work.

Finding the level and switching without a break take the bundled NVIDIA
encoder. Others change it when the app asks for one, with a short break.

### On the road

`cargo test -p sr-host --test levels -- --nocapture` sends a made-up stream over
a line that keeps changing. The measuring and the choice of the level are the
real ones. A train ride of 15 minutes, with bad reception for almost half of the
time and hardly any for five times four seconds, comes to

| Best level allowed | Video |
|---|---:|
| `quality` | 490 MB |
| `ultra` | 128 MB |
| `extreme` | 65 MB |

After bad reception all pictures are back within 5 seconds and good ones within
9. A hole costs no more than its own time, because what gets lost in it does not
count as too much data. How large the pictures are is a model here, so these
are no measurements of a graphics card.

### Data besides the picture

In kbit/s on the wire, with the headers of IP and UDP. The first two columns
are measured with `cargo test -p sr-host --test traffic -- --nocapture`, over a
way with 50 ms of round trip. The sound is calculated for a stream in which it
never stops. Without sound on the PC nothing is sent.

| Level | At rest, both directions | A mouse with 500 reports a second | Sound |
|---|---:|---:|---:|
| `quality`, `balanced` | 5 | 555 | 195 |
| `saving` | 5 | 280 | 130 |
| `ultra` | 5 | 73 | 98 |
| `extreme` | 5 | 39 | 49 |

From `saving` on, movements go out together, keys and clicks still at once.
Sound comes in longer packets, because each one has its headers. At `ultra`
and `extreme` a few lost packets are asked for again instead of sending more
in advance: with 0.3% loss that saves a fifth of the packets at `extreme`.

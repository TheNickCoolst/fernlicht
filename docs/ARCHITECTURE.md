# SuperRemote — Architecture

This document describes how the crates fit together. The contract types are in
`crates/sr-core/src` (read the doc comments there); this file explains the data
flow, the thread model, the dependency rules and which crate exports which
factory.

This is the original design. Most things are still like this, but where the code
differs, the code is right:

- The Windows host captures and encodes through FFmpeg, not through
  `sr-capture-windows` and `sr-codec-windows`.
- There is no PIN pairing. Host and client share a key, see `sr-crypto`.
- `sr-congestion` is not connected yet. `sr-host` adapts with simpler rules of its
  own (`adaptive`, `resolution`, `tuning`).
- The clients share most of their code in `sr-viewer`, and there is one for Android.

## Goals in one paragraph

Low-latency remote desktop / game streaming in the spirit of Sunshine + Moonlight,
written from scratch in Rust, with **much lower resource usage**: zero-copy GPU
capture → encode and decode → present, damage-driven capture (static screen =
0 fps, 0 network), hardware codecs only on the hot path (no FFmpeg), no async
runtime, minimal dependencies. Hard targets: host RSS idle < 20 MB, streaming
1080p60 < 60 MB; client idle < 40 MB, streaming < 80 MB; < 3 % of one core to
encode/decode 1080p60 on a hardware block; glass-to-glass < 16 ms on LAN;
release binaries < 8 MB (host) / < 10 MB (client).

## Data flow — host

```
 ┌──────────────────┐  CapturedFrame   ┌──────────────────┐  EncodedFrame
 │ capturer thread  │ ───────────────▶ │  encoder thread  │ ─────────────┐
 │ (capture-*)      │  NativeSurface   │  (codec-*)       │  Bytes (Annex-B)
 └──────────────────┘  damage, cursor  └──────────────────┘              │
        ▲                                        ▲                       ▼
        │ set_bitrate / set_fps / keyframe       │            ┌──────────────────┐
        │                                        │            │ packetize (proto)│
 ┌──────┴──────────────┐           control       │            │ fragment  (proto)│
 │   control thread    │ ◀─── reports ──────────┼────────────│ FEC encode (fec) │
 │  (congestion, host) │ ──── quality targets ──┘            │ encrypt   (crypto)│
 └──────┬──────────────┘                                    │ pace/send (transport)│
        │ input events from client                          └──────────────────┘
        ▼                                                           │ UDP
 ┌──────────────────┐                                               ▼
 │ injector (input) │                                            network
 └──────────────────┘

 ┌──────────────────┐  AudioFrame (PCM)  ┌─────────────┐  audio packets
 │ audio capturer   │ ─────────────────▶ │ Opus encode │ ────────────────▶ (proto,
 │ (audio)          │                    │ (audio)     │  encrypt, transport)
 └──────────────────┘                    └─────────────┘   DTX: silence sends nothing
```

1. **Capture** (damage-driven): the capturer blocks on the OS stream (SCStream
   callback + condvar on macOS) and produces a `CapturedFrame` only when pixels
   changed or on the first frame after start. It carries a `NativeSurface`
   (IOSurface / D3D11 texture / DMA-BUF) or the `Cpu` fallback, the `damage`
   rectangles, and an optional `CursorUpdate` (sprite + normalized position, sent
   separately from video).
2. **Encode**: `VideoEncoder::encode` takes the `CapturedFrame` and feeds the GPU
   surface straight into the hardware encoder (VideoToolbox / Media Foundation,
   NVENC, AMF, QSV / VA-API). No CPU readback, no color conversion. The result is
   an `EncodedFrame` (Annex-B H.264/HEVC or AV1 OBU, keyframes carry parameter
   sets). `force_keyframe` is used on session start, loss recovery and on request.
3. **Packetize**: `sr-proto` frames the `EncodedFrame` into video packets
   (frame id, pts, flags, sequence numbers) and fragments them to the MTU.
4. **FEC encode**: `sr-fec` adds parity packets according to the current FEC
   ratio from the congestion controller (0 % on a clean LAN).
5. **Encrypt**: `sr-crypto` encrypts and authenticates each packet (AEAD) with
   the session key from the pairing handshake. Header fields needed for routing
   and feedback stay cleartext (documented in `sr-proto`).
6. **Pace / send**: `sr-transport` paces packets over UDP (smooth bursts, no
   micro-bursts), keeps a small send history for retransmission, accepts NACKs
   and sender-side reports.
7. **Audio**: an independent thread captures 48 kHz stereo PCM, encodes with Opus
   (RESTRICTED_LOWDELAY, 5–10 ms frames, in-band FEC, DTX), and sends audio
   packets through the same encrypt/pace/send path (audio packets are small and
   sent without FEC fragmentation overhead).
8. **Input**: the transport delivers input packets; the control/host thread
   batches them and calls `InputInjector::inject_batch`. Input is ordered and
   deduplicated by an input sequence number.

## Data flow — client

```
 UDP recv (transport thread)
   → decrypt (crypto) → FEC recover (fec) → reassemble/dedupe (proto)
   → ┌ video: reorder/jitter buffer → decode (codec-*) → DecodedFrame
     │        (NativeSurface, zero-copy) → present (newest frame ASAP)
     └ audio: jitter buffer → Opus decode → AudioPlayer (PCM)
   → feedback: receiver reports (loss, arrival times, RTT) → transport → host
 input thread (winit): InputEvent → proto → encrypt → transport send
```

* **Video**: the receive thread decrypts, recovers FEC, reassembles frames and
  pushes complete access units to the decoder thread. The decoder returns a
  `DecodedFrame` whose `NativeSurface` is presented zero-copy (IOSurface →
  CAMetalLayer on macOS; D3D11 swapchain on Windows; EGL DMA-BUF on Linux). The
  presenter shows the newest frame as soon as it arrives, drops stale frames, and
  renders nothing when no new frame arrived (static screen = 0 GPU use).
  A NACK is sent for missing fragments; if recovery fails, the client asks for
  a keyframe.
* **Audio**: packets go through a jitter buffer with drift compensation
  (drop/insert or light time-stretch) and packet-loss concealment, then play
  through `AudioPlayer`.
* **Feedback**: receiver reports (packet loss, arrival timestamps for delay
  gradient, RTT) are sent periodically (about every 20 ms while streaming, and
  event-driven on loss). The client keeps sending until streaming stops; there
  are no polling loops, only timer waits.

## Control channel and feedback loop

* **Control channel**: reliable, ordered messages on top of the same UDP
  transport (proto message type `Control`, acknowledged/retransmitted): session
  start/stop, stream config (codec, resolution, fps, bitrate cap, cursor mode,
  audio on/off), keyframe request, clipboard/text, stats, teardown. A lightweight
  handshake precedes any session: discovery/pairing (PIN-authenticated PAKE via
  `sr-crypto`), then key confirmation and session keys.
* **Feedback loop** (host side):
  `sr-transport` + `sr-congestion` measure loss, RTT and delay gradient from
  receiver reports and ACKs → the quality controller computes target bitrate,
  fps, resolution and FEC ratio → the control thread calls
  `VideoEncoder::set_bitrate` / `set_fps`, asks the host loop to reconfigure the
  capture pipeline when resolution changes, and sets the FEC ratio. On heavy
  loss the controller requests a keyframe rather than a full restart.
* **Idle behavior**: with no client connected the host has only the control
  socket (blocked in `recv`/`poll` with no timeout) and the mDNS responder. No
  capture or encoder sessions exist. Idle CPU ≈ 0 %.

## Thread model (host and client)

Thread-based; **no async runtime** in host/client/hot paths. No busy polling.

| Thread | Owner crate | Role | Wait primitive |
|---|---|---|---|
| Capture | sr-capture-* | deliver `CapturedFrame` on damage | OS stream callback + condvar/event, `next_frame(timeout)` |
| Encode | sr-host | `encode`, `set_bitrate/set_fps`, keyframes | bounded channel recv (blocking) |
| Audio capture/encode | sr-audio | PCM → Opus → send | OS audio callback + condvar / channel |
| Send / pace | sr-transport | pace, retransmit, NACK handling | timer wait (poll/select or condvar timed wait) |
| Recv | sr-transport | UDP recv → dispatch | blocking recv (socket read timeout or poll) |
| Control | sr-host | session state machine, congestion targets, input | bounded channel recv / event wait |
| Decode | sr-client | decode access units | bounded channel recv |
| Present | sr-client | present newest frame, render nothing if unchanged | OS window event loop (winit) |
| Input | sr-client | capture input → send | OS event loop callbacks |
| Audio playback | sr-client | jitter buffer → device | audio callback + condvar |

Rules:
* Bounded channels only (`std::sync::mpsc::sync_channel` or a small hand-rolled
  ring buffer); when a channel is full, drop the *oldest* video frame, never
  block capture for a slow encoder. Audio is never dropped silently; the jitter
  buffer decides.
* Hot path: no per-frame heap allocation (reuse buffers/pools, `Bytes` for
  zero-copy handoff), no `Arc<Mutex<_>>` around per-frame data, atomics for
  flags (bitrate, shutdown).
* `NativeSurface` handles are cheap to clone (refcount++); pass clones, don't
  share mutable state.

## sr-core contract summary

Source of truth: `crates/sr-core/src/`. Highlights (see rustdoc for details):

| Item | Kind | Notes |
|---|---|---|
| `Codec { H264, Hevc, Av1 }` | enum | `as_str`, `parse` |
| `PixelFormat { Bgra8, Nv12, P010 }` | enum | |
| `Rect`, `Resolution` | structs | pixel rects, saturating helpers |
| `CursorMode { Separate, Hidden, Embedded }`, `CursorShape`, `CursorUpdate` | structs/enum | cursor as separate sprite + position |
| `NativeSurface { Cpu(CpuFrame), IoSurface(IoSurface), D3d11(D3d11Texture), DmaBuf(DmaBufSurface) }` | enum | cfg-gated per OS; `Send`, cheap `Clone`, refcounted; see `surface` module docs |
| `CapturedFrame { pts_us, size, format, damage, surface, cursor }` | struct | |
| `EncodedFrame { frame_id, pts_us, codec, keyframe, data: Bytes }` | struct | Annex-B for H.264/HEVC |
| `DecodedFrame { frame_id, pts_us, size, format, surface }` | struct | zero-copy present |
| `AudioFrame { pts_us, sample_rate, channels, data: Bytes }` | struct | 48 kHz stereo i16 LE PCM |
| `InputEvent` | enum | `MouseMoveAbs`, `MouseMoveRel`, `MouseButton`, `Scroll`, `Key`, `Text`, `Gamepad`, `Touch` |
| `GamepadState`, `GamepadButton`, `MouseButton`, `TouchPhase` | types | |
| `Capturer` | trait | `caps`, `start(&CaptureConfig)`, `next_frame(Duration) -> Result<Option<CapturedFrame>>`, `stop` |
| `VideoEncoder` | trait | `caps`, `configure(&EncoderConfig)`, `encode(&CapturedFrame, force_keyframe) -> Result<Option<EncodedFrame>>`, `set_bitrate(kbps)`, `set_fps(fps)`, `flush` |
| `VideoDecoder` | trait | `caps`, `configure(&DecoderConfig)`, `decode(&[u8], pts_us) -> Result<Option<DecodedFrame>>`, `flush` |
| `AudioCapturer` | trait | `start(&AudioConfig)`, `next_frame(Duration)`, `stop` |
| `AudioPlayer` | trait | `start(&AudioConfig)`, `play(&AudioFrame)`, `stop` |
| `InputInjector` | trait | `inject(&InputEvent)`, `inject_batch(&[InputEvent])` |
| `CaptureConfig`, `EncoderConfig`, `DecoderConfig`, `AudioConfig` | structs | all `Default`, validated by `validate()` where relevant |
| `CaptureCaps`, `EncoderCaps`, `DecoderCaps` | structs | |
| `Error`, `Result<T>` | error | `Unsupported`, `PermissionDenied`, `InvalidArgument`, `InvalidState`, `Timeout`, `Closed`, `Platform`, `Other`, `Io` |

All traits are `Send` (not `Sync`), object-safe, and implemented by the platform
crates. `next_frame` blocks and returns `Ok(None)` on timeout; `Duration::ZERO`
means "do not block" (poll). It must never busy-poll. Implementations that
hold non-`Send` platform objects must stay on one thread.

More on the contract:

- `CapturedFrame.damage` empty means "unknown / whole frame"; an explicit
  full-frame rect is also valid and makes `damaged_area()` return a concrete
  value.
- `CaptureConfig.width`/`height` may be `0`, meaning "use the display's native
  size"; `fps` must be non-zero.
- `pts_us` uses a capturer-defined monotonic clock in microseconds; values
  from different capturers are not comparable.
- `D3d11Texture::from_raw` takes ownership of exactly one COM reference.

## Factories

Each platform crate exports its factory functions; `sr-host` / `sr-client`
select them with `#[cfg(target_os = "...")]`:

| Crate | Exports (factory / main API) |
|---|---|
| `sr-core` | contract types, traits, configs, caps, `Error` |
| `sr-proto` | packet/header/message structs + encode/decode, fragmentation/reassembly, control messages, audio/input/cursor packets |
| `sr-transport` | UDP endpoint, pacing, send history, NACK, reassembly driver, receiver reports |
| `sr-fec` | FEC encoder/decoder, adaptive parity ratio |
| `sr-congestion` | bandwidth estimator, receiver reports handler, quality controller (bitrate/fps/res/FEC) |
| `sr-crypto` | pairing (PIN/PAKE), key exchange, session AEAD encrypt/decrypt, device keys |
| `sr-capture-macos` | `default_capturer()` → `ScreenCaptureKitCapturer` (also audio stream) |
| `sr-capture-windows` | `default_capturer()` → WGC / DXGI duplication capturer (stub on non-Windows) |
| `sr-capture-linux` | `default_capturer()` → PipeWire / KMS / X11 capturer (stub on non-Linux) |
| `sr-codec-apple` | `default_encoder()`, `default_decoder()` → VideoToolbox |
| `sr-codec-windows` | `default_encoder()`, `default_decoder()` → MF/NVENC/AMF/QSV, D3D11VA |
| `sr-codec-linux` | `default_encoder()`, `default_decoder()` → VA-API (+NVENC) |
| `sr-audio` | `default_audio_capturer()`, `default_audio_player()`, `OpusEncoder`, `OpusDecoder`, `JitterBuffer` |
| `sr-input` | `default_injector()`, key/HID mapping helpers, pointer lock/coalescing, gamepad reader |
| `sr-host` | binary `srhost`: wires capturer, encoder, audio, transport, congestion, injector, discovery |
| `sr-client` | binary `srclient`: wires transport, decoder, presenter, audio player, input |
| `sr-discovery` | mDNS responder/browser `_superremote._udp.local`, pairing UX helpers, optional local `webui` feature |
| `sr-testkit` | `FakeCapturer`, `FakeEncoder`, `FakeDecoder`, `RecordingInjector`, impairment sim, benchmarks, E2E tests |

Early integration: `sr-host` / `sr-client` use `sr-testkit` fakes (and
`--test-pattern` on the host) until the real platform crates are ready.

## Crate dependency graph

```
                    sr-core  (everyone depends on it; depends on nothing local)
                       ▲
   leaf crates:        │
   sr-proto ───────────┤
   sr-fec ─────────────┤
   sr-crypto ──────────┤
   sr-congestion ──────┤
                       │
   sr-transport ───────┤  may depend on: proto, fec, crypto, congestion (all leaf crates)
   sr-capture-* ───────┤  only sr-core
   sr-codec-* ─────────┤  only sr-core
   sr-audio ───────────┤  only sr-core (+ platform audio libs)
   sr-input ───────────┤  only sr-core (+ platform input libs)
   sr-discovery ───────┤  sr-core, sr-crypto (pairing API)
   sr-testkit ─────────┤  sr-core (+ whatever it fakes / benchmarks)
                       │
   sr-host ────────────┴──▶ sr-core, proto, transport, fec, congestion, crypto,
                            capture-*, codec-*, audio, input, discovery, testkit
   sr-client ─────────────▶ sr-core, proto, transport, fec, congestion, crypto,
                            codec-*, audio, input, discovery, testkit
```

Rules to keep the graph acyclic and light:

1. `sr-core` has no workspace dependencies.
2. `sr-proto`, `sr-fec`, `sr-crypto`, `sr-congestion` are **leaf crates** for the
   media path: they may depend only on `sr-core` and external crates (and
   `sr-congestion` may depend on `sr-fec` types only if unavoidable — prefer
   plain numbers in the quality decisions).
3. `sr-transport` may depend on `proto`, `fec`, `crypto`, `congestion`.
4. Platform crates (`capture-*`, `codec-*`, `audio`, `input`) depend only on
   `sr-core` (plus external crates); they never depend on each other or on
   `transport`/`host`/`client`.
5. `sr-discovery` may depend on `sr-crypto` (pairing API); not on host/client.
6. `sr-testkit` may depend on anything it needs to fake or measure, but
   `sr-host`/`sr-client` may depend on `sr-testkit` only as a normal dependency
   for fakes/loopback (no cycles: testkit must not depend on host/client).
7. `sr-host` and `sr-client` depend on everything above but **never on each
   other**.
8. No async runtime (tokio, async-std, smol) in any hot-path crate. Platform libs
   that are not always present are loaded with `libloading`. No FFmpeg.
9. Platform-specific code is behind `#[cfg(target_os = "...")]` so every crate
   compiles on every OS (stub/Unsupported on other OSes).

## Protocol outline (owned by sr-proto, summarized here)

* Transport: UDP, one media port + one control/feedback channel (same packet
  format, distinguished by a type field). Handshake/PAKE happens before any
  media; all media packets are AEAD-encrypted.
* Packet: fixed header (version, type, flags, session id, sequence number,
  length, optional frame id / fragment index / count), payload, AEAD tag.
  Types: video fragment, audio, FEC parity, control, input, cursor, feedback
  (receiver report), NACK, ping/pong.
* Video frame: one access unit → fragments with `frame_id`, `pts_us`, `keyframe`
  flag and `last_fragment` marker; reassembled at the client; missing fragments
  trigger NACK, then FEC, then keyframe request.
* Audio: Opus packet with sequence + timestamp; DTX packets are rare keepalives.
* Input: sequence number for dedupe + redundancy (last N batches repeated) over
  the unreliable path; critical events (key up) may be repeated.
* Control: reliable ordered messages (ack + retransmit) for session config,
  pairing, keyframe requests, stats.
* The exact wire layouts are in the code: `crates/sr-proto` and
  `crates/sr-transport/src/wire.rs`.

## Resource discipline checklist (all crates)

- Hot path: no heap allocation per frame; reuse buffers, pools, `Bytes`.
- No busy loops, no `sleep`-polling where an OS wait exists; all waits have
  timeouts or are event-driven.
- Idle: host blocks on the control socket; client renders nothing when no new
  frame arrived.
- Encoder/capture sessions are created only while streaming and torn down on
  disconnect.
- Measure: `cargo bench` or timing tests for hot loops; `--stats` prints latency,
  fps, bitrate, CPU % and RSS every 2 s.

## Build notes

- Rust 1.95 or newer, edition 2021, resolver 2. The release profile uses fat LTO, one
  codegen unit, panic=abort and strip at opt-level 3. Dependencies are built at
  opt-level 2 even for tests, so that those run fast.
- From another system, check the Windows and Linux crates with
  `cargo check --target x86_64-pc-windows-msvc` or `x86_64-unknown-linux-gnu`, after
  `rustup target add`.

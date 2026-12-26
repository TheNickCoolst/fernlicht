<img src="assets/icon.svg" width="64" height="64" alt="">
#Ai Slop Following
# Fernlicht

Play and work on your Windows PC from a Mac or an Android device: picture, sound,
mouse, keyboard and controllers over the network. Written from scratch in Rust, in
the spirit of Sunshine and Moonlight, but with its own protocol. The code still
uses the working name SuperRemote (`sr-`, `srhost`, `srclient`).

| Part | Runs on | State |
|---|---|---|
| Host | Windows 10 and 11 | works with NVIDIA, AMD and Intel graphics cards |
| Client | macOS 14 or newer | works |
| Client | Android 8 or newer, 64-bit ARM | works |
| Host | macOS | a first version, for the console only (`srhost`) |
| Host | Linux | unfinished, only the test pattern works |

The apps speak German.

## What it does

- **Picture:** H.264, HEVC or AV1, encoded by the graphics card. A desktop that
  stands still costs next to no data. For NVIDIA cards there is a small FFmpeg build
  of our own. It spends less on what moves, and sharpens what stands still.
- **Sound:** what the PC plays, as Opus.
- **Controls:** mouse, keyboard, touch on Android, controllers (for these the PC needs
  the ViGEmBus driver) and Joy-Con 2 over Bluetooth.
- **Smooth:** when the network can't keep up, the picture gets coarser instead of
  stuttering, and sharper again afterwards. On a fast display, the Mac can draw
  pictures in between.
- **Locked:** the host makes up a random key when it first starts. Nobody gets in
  without it, and everything is encrypted (SPAKE2 and ChaCha20-Poly1305).

Nobody has audited this. Use it at home or through a VPN, and don't open its port to
the internet.

## Build

Needs Rust 1.95 or newer. What else a script needs is written at its top.

| Command | Result |
|---|---|
| `scripts/make-windows-host.sh` | `dist/Fernlicht-Host-Windows.zip`, cross-built on macOS or Linux |
| `scripts/make-mac-app.sh` | `dist/Fernlicht.app` |
| `scripts/make-android-app.sh` | `dist/Fernlicht.apk` |
| `cargo test --workspace` | runs the tests |

Start the host and enter its address and key in the app, once. `srhost --help` shows
what the console version can do.

## What is where

```
crates/
  sr-core         types and traits that all the others share
  sr-proto        messages and packets
  sr-transport    UDP: sending, resending, pacing
  sr-fec          repairing lost packets
  sr-crypto       key exchange and encryption
  sr-congestion   a bandwidth estimator, not connected yet
  sr-discovery    announcing the host in the network
  sr-capture-*    reading the screen: macOS, Windows, Linux
  sr-codec-*      hardware encoders and decoders: Apple, Windows, Linux
  sr-audio        sound: capture, Opus, playback
  sr-input        mouse, keyboard and controllers
  sr-joycon       Joy-Con 2 over Bluetooth
  sr-host         the host: Fernlicht-Host.exe and srhost
  sr-viewer       what all clients share
  sr-client       the Mac app
  sr-android      the native part of the Android app
  sr-testkit      fakes, a network simulator and end-to-end tests
android/          the Java part of the Android app
scripts/          building and measuring
docs/             ARCHITECTURE.md (the design) and BENCHMARKS.md (how to measure)
```

## Licence

MIT or Apache-2.0, whichever you prefer: [LICENSE-MIT](LICENSE-MIT),
[LICENSE-APACHE](LICENSE-APACHE). The exception is `scripts/ffmpeg-fernlicht.patch`,
which changes FFmpeg and is under FFmpeg's own licence, LGPL 2.1 or later.

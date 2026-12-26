# srhost on Windows — service plan

`srhost` is a console program today. Two deployment options:

## Option A (recommended for the MVP): per-user startup task

Capture (Windows.Graphics.Capture / DXGI Desktop Duplication) and input
injection (`SendInput`) need the interactive user session. A Windows service
runs in session 0, where both fail. Run `srhost` at user logon instead:

```bat
schtasks /Create /TN "SuperRemote Host" /SC ONLOGON /RL LIMITED ^
  /TR "\"C:\Program Files\SuperRemote\srhost.exe\" --config \"%APPDATA%\superremote\srhost.conf\""
```

Start now without logging off:

```bat
schtasks /Run /TN "SuperRemote Host"
```

The process is idle at ~0 % CPU: it blocks on the UDP socket until a client
connects, and starts capture/encoder sessions only while streaming.

## Option B: Windows service (headless capture only)

For a headless host (no desktop capture, or a future capture backend that works
in session 0), register as a service:

```bat
sc.exe create srhost binPath= "C:\Program Files\SuperRemote\srhost.exe --config C:\ProgramData\superremote\srhost.conf" start= auto
sc.exe start srhost
```

Required follow-up for full service support (tracked under `## Next`):

1. SCM control handler: call `RegisterServiceCtrlHandlerEx` for
   `SERVICE_CONTROL_STOP` / `SERVICE_CONTROL_SHUTDOWN` early in `main` and set
   the global stop flag (same flag the signal handlers use on Unix). Report
   `SERVICE_RUNNING` / `SERVICE_STOPPED`. Requires `advapi32` FFI or the
   `windows-sys` crate.
2. `LocalService` account limits: no desktop access, no microphone; use a
   dedicated service account only when capture is not needed.
3. Log to the Windows Event Log or a rotating file under
   `%ProgramData%\superremote\logs\` (stderr is not captured for services).

Validation: `cargo check -p sr-host --target x86_64-pc-windows-msvc`.

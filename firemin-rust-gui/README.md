# Firemin-RS GUI

A native desktop GUI prototype for Windows, written in Rust with `egui/eframe`.

## Features
- Start/stop monitoring from the window.
- Configurable check interval: 500 ms to 10 seconds.
- Configurable combined Firefox working-set threshold.
- Live process count and working-set display.
- Activity log for successful trim requests.
- Background worker keeps the UI responsive.

## Build
Install Rust stable and the Visual Studio C++ Build Tools (MSVC), then run in this folder:

```powershell
cargo build --release
```

Output:
```text
target\release\firemin-rs.exe
```

## Behavior and limitations
This is a GUI prototype, not yet a complete clone of the original Firemin. It does not currently include a system-tray icon, Windows startup integration, settings persistence, or installer.

`EmptyWorkingSet` removes resident pages from a process working set. It does not free the process's allocations, and pages can be faulted back in. Aggressive trimming can hurt responsiveness and increase disk activity. Start with a relatively high threshold and a 2-5 second interval, then compare behavior with monitoring disabled.

The statistics show the combined working set measured immediately before a trim attempt. The Windows API may deny access to some processes; inaccessible processes are skipped.

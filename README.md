<p align="center">
  <img src="assets/agentdictate.svg" alt="AgentDictate microphone icon" width="72">
</p>

<h1 align="center">AgentDictate for Windows</h1>

<p align="center">
  <strong>Native Rust + GPUI voice dictation and live meeting copilot for Windows.</strong><br>
  Press <kbd>Ctrl</kbd> + <kbd>Space</kbd> to dictate into any focused Windows app,
  or press it during a call to launch the stealth Meeting Copilot.
</p>

This is the independently maintained [Windows fork](https://github.com/JamesRGosnell/agentdictate-windows)
of [Luzivog/agentdictate](https://github.com/Luzivog/agentdictate), the original
Linux project. Windows development and fixes are published here; the original
repository remains the Linux upstream. The fork preserves the project's history
and MIT license.

## What It Does

### 1. Global Voice Dictation
* Press <kbd>Ctrl</kbd> + <kbd>Space</kbd> once to start recording and again to stop.
* Transcribes via **OpenAI API** (`gpt-transcribe`, optional live streaming via `gpt-live-transcribe`) or the experimental **ChatGPT subscription** route through your Codex sign-in.
* Pastes cleanly into the window where you stopped recording, restores your previous clipboard (marked private out of Windows Clipboard History/cloud sync), and detects elevated/admin windows rather than failing silently.
* Includes crash-safe SQLite history & FTS5 search, Recovery for failed/interrupted recordings, spoken replacements, vocabulary hints, and automatic playback audio ducking.

### 2. Live Meeting Copilot
* Press <kbd>Ctrl</kbd> + <kbd>Space</kbd> during a detected call (Zoom, Teams, Google Meet, Slack, Discord, Webex, etc.)—or launch from the tray or `agentdictate copilot`—to open a top-center floating assistant **invisible to screen sharing** (`WDA_EXCLUDEFROMCAPTURE`).
* Transcribes both sides of the conversation (your mic + call audio) with multi-layer echo cancellation and optional AssemblyAI low-latency turn detection (`universal-3-6-pro`).
* Streams answers in two lanes (instant teleprompter draft + web-researched answer), tracks your spoken words on the bar, supports verbatim written-answer playbooks, queries your local knowledge folder or connected brain (Personal HQ, Leadlord, or any **MCP server**), and saves structured meeting notes & follow-up emails.
* See [docs/COPILOT.md](docs/COPILOT.md) for the full Meeting Copilot guide.

## Install & Run on Windows

See [docs/WINDOWS.md](docs/WINDOWS.md) for full prerequisites, ChatGPT sign-in, and build details.

```powershell
# Build and install into %LOCALAPPDATA%\Programs\AgentDictate
.\install.ps1

# Install without opening the Settings window (background daemon update)
.\install.ps1 -NoStart

# Build a portable ZIP in dist\
.\packaging\build-windows.ps1
```

### Everyday Commands
* Open Settings: launch **AgentDictate** from the Start Menu or run `agentdictate`
* Open Meeting Copilot: `agentdictate copilot`
* Restart the background daemon on `WinSta0\Default`: `agentdictate restart` (or right-click tray → **Restart AgentDictate**)
* Check daemon status: `agentdictate status`
* Run the comprehensive local verification gate: `.\run-tests.ps1`

## Local Data & Privacy (Windows)

* **Installed binaries:** `%LOCALAPPDATA%\Programs\AgentDictate` (`agentdictate.exe`, `agentdictated.exe`)
* **Settings:** `%LOCALAPPDATA%\AgentDictate\config.json` and `copilot.json` (protected with user-only NTFS DACLs)
* **History & Recovery:** `%LOCALAPPDATA%\AgentDictate\agentdictate.sqlite` and `recordings\` (temporary recordings are deleted after paste unless **Preserve temporary audio** is enabled)
* **Meetings & Knowledge:** `%LOCALAPPDATA%\AgentDictate\meetings\` and `knowledge\`
* **Logs:** `%LOCALAPPDATA%\AgentDictate\logs\`

When **ChatGPT subscription** is selected, AgentDictate requests an in-memory bearer token from the local Codex App Server and uploads to ChatGPT's undocumented transcription endpoint. That route does not fall back to the paid API key and can change without notice. When **OpenAI API** is selected, requests use your saved Platform API key.

## Architecture

AgentDictate ships two native binaries: `agentdictated` (background daemon owning global hotkeys, recording, STT, history, paste, and `--copilot` sessions) and `agentdictate` (GPUI desktop Settings/History/Meetings client talking to the daemon over a private Windows named pipe / Unix socket).

| Crate | Owns |
| --- | --- |
| `agentdictate-core` | Settings, protocol types, replacements, workflow state, and Copilot domain logic |
| `agentdictate-runtime` | SQLite history + FTS5, recovery, usage, pricing, and IPC |
| `agentdictate-linux` | Retained Linux platform adapters plus Windows hotkey & overlay placement |
| `agentdictate-ui` | Toolkit-free view models and GPUI presentation (`desktop` feature) |
| `agentdictate-app` | Daemon, desktop client, STT transports, and Meeting Copilot runtime |

See [docs/architecture.md](docs/architecture.md), [docs/dictation-output.md](docs/dictation-output.md), [docs/windows-parity.md](docs/windows-parity.md), and [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## Retained Linux Support (Upstream)

The original Linux installation scripts (`./install.sh`, `./run.sh`, `./run-tests.sh`, `packaging/build-deb.sh`, `packaging/build-appimage.sh`) and PipeWire/evdev/systemd adapters remain in the repository. See [docs/INSTALL.md](docs/INSTALL.md) and [packaging/NATIVE_ACCESS.md](packaging/NATIVE_ACCESS.md) for Linux setup.

Licensed under the [MIT License](LICENSE).

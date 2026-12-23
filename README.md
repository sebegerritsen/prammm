<img src="assets/prammm-wordmark.png" alt="Prammm" height="72">

# Prammm

Prammm used to be called Scribe. The first start moves its folders (`%APPDATA%\scribe`,
`%LOCALAPPDATA%\scribe`) to the new names, and the install replaces the old app and its
Claude registration.

Records every call in Teams, Zoom, Webex or Slack on this PC or Mac, and anything else on request, transcribes it locally and files the transcript as
markdown in the matching client folder, so a Claude Code session in that folder can read it.

- **Recording:** starts by itself when Teams, Zoom, Webex or Slack opens the mic, ends 60 s
  after the call. When a browser (Chrome, Edge, Firefox, Safari...) uses the mic for a while,
  a notification offers to record it, since browsers use the mic for other things too.
  Left channel = my mic ("Me"), right channel = the call ("Others").
- **Record now:** the tray (menu bar) item, or its shortcut (Ctrl+Alt+R by default, Control+Option+R on a
  Mac), records the mic and all audio, for any call or meeting. Press it again or choose Stop to
  end it; started during a call, it also ends a minute after that call. Settings picks the apps
  and the shortcut.
- **Transcription:** Parakeet TDT 0.6B v3 (English, Dutch and more) on the CPU after the call,
  in a low-priority process. Nothing leaves the PC.
- **Summary:** a short summary, the agreed actions and a suggested title, written by Qwen3.5 4B
  through llama.cpp, which Prammm starts only while it writes a summary. It uses the GPU when
  there is one (Vulkan) and the CPU otherwise. Nothing leaves the PC. Longer calls are
  summarised in parts. An OpenAI-compatible server (Ollama, LM Studio, a company endpoint)
  can be used instead.
- **Language:** the window, menu and notifications are in Dutch when the computer is set to Dutch,
  otherwise in English. Summaries are written in the computer's language. Settings changes either.
- **Filing:** the calendar event in the open Outlook app (classic Outlook) gives the title; the
  Teams meeting window helps pick the right event. Without a calendar event the suggested title
  names the file, but never picks the folder. The transcript goes to `<client>\meetings\` when
  a client folder is named in the title, to `Internal` for meetings organised inside your company,
  or to the inbox. Each folder gets an `INDEX.md`, newest first.

## Install

Download `Prammm-Setup-<version>.exe` from the [latest release](https://github.com/sebegerritsen/prammm/releases/latest) and run it.
It installs for the current user without admin rights, starts Prammm at
logon, and downloads the models (about 3.4 GB) on its own page, with progress per file. If that fails,
**Start > Prammm > Download models** runs it again and resumes. The installer is not signed yet,
so Windows SmartScreen asks for **More info > Run anyway**.

**From the repo**, in its folder:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\install.ps1
```

This builds the release, copies it to `%LOCALAPPDATA%\Programs\prammm`, starts the tray app
and starts it at logon. The models go to `%LOCALAPPDATA%\prammm\models`.
ffmpeg on the PATH compresses recordings to Opus; without it they stay WAV.
The install also runs `scripts\fetch-models.ps1`: llama.cpp's `llama-server` (Vulkan build, into
`llama\` next to Prammm), the summary model (`Qwen3.5-4B-Q4_K_M.gguf`, about 2.7 GB), and the
Parakeet and Silero VAD models for transcription, when they are not there yet.
`-NoModels` skips the downloads; `-UpdateLlama` gets the latest llama-server. `prammm doctor summary`
checks that summaries work and how fast. Calls without a summary get one later, newest first.

## Mac

Prammm also runs on Macs with Apple Silicon and **macOS 14.4 or later**. It works like on
Windows, with these differences:

- **Install:** open `Prammm-<version>.dmg` from the
  [latest release](https://github.com/sebegerritsen/prammm/releases/latest) and drag Prammm to Applications. Releases after 0.1.0 are signed and checked by Apple
  (notarized), so macOS lets them start. Prammm then lives in the menu bar
  (no Dock icon), starts at login, and downloads the models (about 3.4 GB) in the background on
  its first start; **Download models** in its menu resumes a broken download.
- **Permissions:** the first call asks for the **Microphone** (your side) and for
  **System Audio Recording Only** (the others). Without the second one the "Others" channel
  stays silent. Both are in System Settings > Privacy & Security if you said no by mistake.
  Coming from 0.1.0, macOS asks for both once more, because the signature changed.
- **Call audio:** the right channel is everything played on the Mac by any app but Prammm
  (a Core Audio tap), so mute other sound during calls.
- **Echo:** on laptop speakers the mic also hears the others. Before transcribing, Prammm
  takes what the speakers played out of the mic channel (WebRTC's echo canceller, the one
  browsers use for calls), so the others don't show up under "Me" too. The audio file keeps
  the original. A headset still gives the cleanest result.
- **Calendar:** Outlook for Mac can't be read, so a call gets the summary's suggested title and
  goes to the inbox. Pick the client folder in the window, or type a title that names it.
- **Summaries** run on the GPU (Metal); llama-server is inside the app.
- **Files:** settings, audio, models and logs are all in `~/Library/Application Support/prammm`.
- **Claude:** `/Applications/Prammm.app/Contents/MacOS/prammm connect-claude` registers the MCP
  server.
- **From the repo:** `scripts/make-macos-app.sh` builds `dist-macos/Prammm.app` and the disk image.
  The disk image's window is laid out in `installer/macos/dmg-settings.py`; its background is drawn
  by `assets/make-dmg-background.js`. Signing and notarization are off unless
  `MACOS_SIGN_IDENTITY` and `MACOS_NOTARY_PROFILE` are set (see the script); the build workflow
  sets them from the repository's secrets.

## Window

Click the tray icon (or **Open Prammm** in its menu). The window lists the calls by day, with a
search over titles, summaries and transcripts. For each call:

- **Title:** type a better one and press Enter. A typed title is filed again and picks the
  client folder like a calendar title would.
- **Folder:** Automatic, Inbox, Internal or a client folder; the call is filed again there.
- **File again** looks up the calendar again; **Summarise again** asks the model again.
- **Open** and **Show in folder** open the filed transcript.

## Updates

Prammm looks on GitHub for a newer release a minute after it starts and every four hours, and
installs it by itself. It waits until no call, recording, transcription or summary is going on, auto-recording isn't paused and
the window is closed; it is back within a minute, with a notification. **Settings > Updates** turns
this off. Version 0.1.4 is the first that does this, so older ones need one last install by hand.

Before it installs a download, Prammm checks who made it: on a Mac Apple's signature, on Windows
the `.sig` file next to the installer, against the key in `installer/update-key.pem`. A copy
that was built from the repo doesn't update itself. `prammm doctor update` shows what it finds.

## Tray

The tray icon (on a Mac: the menu bar icon) is the "17" stamp. Grey: watching. Red: recording. Green: transcribing or
summarising. Amber: paused.
Left click opens the window. The right-click menu pauses auto-recording, stops or discards the
current recording, and opens the last transcript, the inbox, the settings and the log.

## Commands

| Command | What it does |
|---|---|
| `prammm calls` | Recorded calls, their status and where they were filed |
| `prammm refile <call id or transcript.md>` | File again after changing the settings |
| `prammm summarize <call id or transcript.md>` | Summarise again, then file again |
| `prammm config [--edit]` | Show (or open) the settings file |
| `prammm mcp` | MCP server for Claude (Claude starts it; read-only) |
| `prammm connect-claude [--remove]` | Register `prammm mcp` in Claude Code and the Claude desktop app |
| `prammm doctor summary` | Start the summary model and time one short answer |
| `prammm doctor tenants` | Tenants of recent meetings, for `internal_tenant_ids` |
| `prammm doctor calendar` | Today's meetings as Prammm sees them |
| `prammm doctor windows` | Teams window titles right now |
| `prammm doctor watch` | Audio sessions every 2 s, to see what Prammm detects |
| `prammm doctor update` | Look for a new version and check its signature, without installing it |
| `prammm run` | The tray's service in a console, for debugging |

## Using meetings in Claude

`prammm mcp` is a read-only MCP server over stdio. The install registers it as `prammm` in
Claude Code (user scope, so every project) and in the Claude desktop app
(`prammm connect-claude`; undo with `prammm connect-claude --remove`). Restart the desktop app
after the first install. Claude then has three tools:

- `list_meetings`: recent calls (days, one date, or a folder), newest first.
- `search_meetings`: calls that mention every word, with the matching transcript lines.
- `get_meeting`: title, time, folder, summary and actions; the transcript on request, in parts.

Ask things like "What did we agree with the client on Tuesday?" or "List my actions from this
week's calls". The summaries are made on this PC, but what Claude reads through these tools goes
to Claude like anything else you show it.

Claude Code can also read the filed markdown. Add one line to a client folder's `CLAUDE.md`
(Prammm never edits it):

```
Meeting transcripts: meetings/INDEX.md (newest first). "Me" is me; "Others" is everyone else.
```

## Files

- `%APPDATA%\prammm\config.toml`: settings, edited in the window (Settings) or by hand. Holds client names, so it is not in the repo.
- `%LOCALAPPDATA%\prammm\audio\<call id>\`: audio, `call.json` (status, filing, summary, your
  title and folder choices), `turns.json`, `transcript.md`.
  Audio is deleted after `retention_days`; the rest is kept.
- `%LOCALAPPDATA%\prammm\logs\prammm.log`: ids, timings and errors only. No titles or text.
  `llama-server.log` next to it is the summary model's own log of its last run.
  If the model does not start on the GPU, Prammm tries the processor; the log then holds every try.

## Licence

Prammm is under the [MIT licence](LICENSE).

`THIRD-PARTY-NOTICES.txt` lists the libraries, font and models Prammm uses, with their licences. Both
installers include it. `scripts/make-notices.sh` writes it again after a dependency changes.

## Privacy

The check for updates asks GitHub for the list of releases, and sends nothing about you or your calls.

Telling the other participants that the call is recorded is up to you. Transcripts filed in
OneDrive folders sync with them; put shared folders in `exclude`.

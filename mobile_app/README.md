# Luna Mobile

The Flutter client for Luna. It connects to the Luna server over WebSocket,
streams replies and tool calls as they happen, and carries the full feature
set: chat, hands-free voice, memories, plugins, scheduled tasks, and themes.

Android is the primary target. A Wear OS watch app lives in [`wear/`](wear/README.md)
and shares most of this code; iOS and desktop platform folders exist in the
repo as well.

## What's in the app

**Chat.** Streaming markdown with inline tool calls and their results, file
attachments (picked and uploaded from the device), generated images rendered
in place, copyable text, per-conversation profile switching, and a
read-aloud toggle. When a plugin needs a sign-in mid-run, an "Authorize to
continue" card appears in the chat and opens the OAuth flow in a browser.

**Voice mode.** A full-screen overlay with an orb that listens, thinks, and
speaks. Three input modes — hands-free, tap, and hold — with live captions of
what you said. Barge-in interruption (just start talking), echo cancellation so
the loudspeaker doesn't interrupt Luna herself, and a Lock button that freezes
interruptions for noisy rooms. Recognition and voice language follow whatever
you're speaking; earcons and an ambient sound, whose loudness you can set, mark
working states.

**Phone assistant.** Luna can be the phone's digital assistant: the assistant
gesture opens a new chat in voice mode, or the last one you opened or wrote in on
this phone. Settings → Phone assistant has that choice, shows whether Luna is
chosen and opens the system screen for it. Without a remembered chat the most
recent one is taken that is neither transient nor made by a scheduled task. On Samsung phones the side
button also has to be set to the digital assistant. The app only handles
`android.intent.action.ASSIST` (`AssistActivity.kt`, `lib/assistant/`): no wake
word, no access to the screen, and a locked phone asks for
the unlock first. The watch app has none of this.

**Phone control.** Luna can set alarms and timers, open apps, maps and web pages,
and prepare calls, messages and calendar entries; with separate permissions she can
look up contacts, the calendar, the notifications shown and your location. Everything is off until
it is turned on under Settings → Phone control, and applies to messages sent from
this phone. The code is in `lib/phone/` and `Phone*.kt`, the protocol and the safety
rules in [docs/phone_tools.md](../docs/phone_tools.md). The watch app has none of
this.

**History.** Conversation list with search, swipe actions, rename, and
load-more paging.

**Memories.** Browse what Luna remembers, with importance and date; edit or
delete entries.

**Plugins.** Every MCP server with its live status and tool count. Add from
the curated gallery or by URL (the server probes it first), sign in through
OAuth, edit headers, disable, or remove.

**Scheduled tasks.** Next and last run at a glance, run-now and pause, and an
editor covering once / hourly / daily / weekly / monthly / raw cron. Each run's
chat can be opened and continued.

**Appearance.** Light, dark, or system; a pure-black option for AMOLED; and 12
colour themes — Lagoon is hand-tuned, the rest are generated from seed colours
so contrast holds in both light and dark.

**Reports.** Builds made with a `REPORT_URL` let users report AI messages and
images to the developer; see [docs/report_api.md](../docs/report_api.md).

**Settings.** Connection (QR code, host, port, API key), voice configuration
(below), and a vocabulary list that hints the STT model toward names and terms
it would otherwise mangle.

## Voice providers

Speech runs directly against provider APIs from the device; keys are kept in
the platform secure storage, not in the Luna server. Before the first recording
the app says which provider will receive it and asks for consent, and asks again
when the recipient changes.

| | Options |
|---|---|
| **STT** | Qwen3 ASR Flash (DashScope) · Groq Whisper Large v3 / Turbo · ElevenLabs Scribe v2, Voxtral, Deepgram Nova 3 (via OpenRouter) · custom OpenAI-compatible or DashScope endpoint |
| **TTS** | Built-in device TTS · OpenRouter (ElevenLabs, Microsoft MAI Voice, Gemini TTS) · Groq · Qwen / DashScope · custom endpoint |

Vocabulary hints work with Qwen3 ASR and Groq Whisper. The voice settings
screen has a 3-second microphone test and a voice preview so you can check a
setup without starting a conversation.

## Getting started

1. Install Flutter 3.24+ (Dart ≥ 3.4) and run `flutter doctor`.
2. Point `android/local.properties` at your SDKs (`sdk.dir`, `flutter.sdk`) —
   the usual Flutter requirement.
3. Install dependencies and run:

   ```bash
   flutter pub get
   flutter run
   ```

No code edits needed for configuration: on first launch a setup screen offers to
scan the pairing QR code of your server or to paste the same code as text
([docs/pairing.md](../docs/pairing.md)). You can also type in the host, port (443
unless you change it), and API key. The screen starts empty and nothing is
contacted before you choose a server. While developing you
can fill it in, for example for a server on the machine that runs the emulator:

```bash
flutter run --dart-define=LUNA_DEV_HOST=10.0.2.2 --dart-define=LUNA_DEV_PORT=8080 \
  --dart-define=LUNA_DEV_KEY=your-key
```

Release builds ignore these values. The same screen can push the connection config to a paired watch.
Everything is changeable later under Settings → Connection.

The app connects over HTTPS/WSS only. For a server without TLS on a network you
trust, turn on **Allow unencrypted connection** on that screen: the API key and
chats then travel in plain text if HTTPS does not work. Loopback and emulator
addresses don't need the switch. The watch app has no such switch, so away from
those addresses it needs a server with HTTPS.

For a release build on a connected device, use the repo-root script:

```bash
./deploy_mobile.sh            # auto-detects the device
./deploy_mobile.sh --android  # or --ios
```

For Google Play, `scripts/build_play.sh` in the repo root builds the signed phone
bundle; run it with `--help`. It needs `android/key.properties`, see
`android/key.properties.example`. **Upload only bundles made by this script**, and
only ones without `--unsigned-check`. The watch app is built from the same Gradle
module into the same `build/` folder, and is marked as a watch app: a phone bundle
with that mark could be installed on watches only. The script builds from
`lib/main.dart` again and fails if the mark or an unwanted permission is there. Store texts and graphics are in `store/`.

The Android application id is `io.github.digit1024.luna`. Earlier builds used
`com.luna.mobile`: Android treats them as a different app, so uninstall the old one
and enter the connection again.

Tests:

```bash
flutter test
```

## Background behaviour

An Android foreground service (`lib/services/foreground_guard.dart`) runs only
while there is work for it:

- **Luna is answering** (type `dataSync`): from sending a message until the reply
  is complete, fails or is cancelled. A local notification then says it is ready.
- **Voice mode is on** (type `microphone`): lets the conversation go on with the
  screen off or another app open. It also covers replies given in voice mode.

Its notification has a **Stop** button that cancels the reply and ends voice
mode. The service starts only while the app is visible; if Android refuses or
ends it, the app works on without it as long as it stays visible.

Otherwise nothing runs in the background, and Android closes the connection
sooner or later. Back in the app, it reconnects and reloads the open chat, so a
reply that was finished meanwhile is there. Losing the connection ends voice mode.

The app asks for permission to show notifications (Android 13+) once, with the
first message or voice mode, and works without it.

## The watch app

[`wear/`](wear/README.md) is a voice-first Wear OS 5+ client built from the same
`lib/` code — WebSocket client, state management, and speech services are
shared; only the UI and ambient-mode handling are watch-specific. When the
screen dims, TTS/STT pause to save battery. Connection config can be sent from
the phone's setup screen.

## Code layout

| Path | What's in it |
|---|---|
| `lib/application/` | `AppController` / state, plugin add & OAuth flows |
| `lib/core/` | Server config, theme system, STT/TTS preferences |
| `lib/data/` | WebSocket client & DTOs, HTTP clients (files, plugins, tasks) |
| `lib/phone/` | Phone control: what Luna may do and read on the phone |
| `lib/services/` | TTS pipeline, device TTS engine, notifications, foreground guard |
| `lib/tts/` | Markdown → speech chunking and playback |
| `lib/voice/` | Mic streaming, STT, barge-in, turn detection, language detection, earcons, voice catalog |
| `lib/ui/` | Screens and widgets (chat, voice overlay, orb, drawers, cards) |
| `wear/` | Wear OS entry point and watch-specific UI |

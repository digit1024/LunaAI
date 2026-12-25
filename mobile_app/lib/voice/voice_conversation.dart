import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:http/http.dart' as http;

import '../application/app_state.dart';
import '../services/tts_provider.dart';
import '../tts/message_speech.dart';
import 'audio_chunker.dart';
import 'earcons.dart';
import 'mic_stream.dart';
import 'spoken_reply_tracker.dart';
import 'stt_service.dart';
import 'turn_detector.dart';
import 'voice_models.dart';
import 'voice_preferences.dart';
import 'voice_recorder.dart' show VoiceRecorderException;

/// Drives one voice-mode session: listening with automatic end-of-turn
/// detection, speculative transcription, reading the reply out while it is
/// still streaming, and the earcons in between.
///
/// The chat screen owns it and forwards app-state changes; the session talks
/// back through the callbacks so it stays independent of Riverpod.
class VoiceConversation {
  VoiceConversation({
    required this.readState,
    required this.readPrefs,
    required this.setMode,
    required this.setError,
    required this.sendPrompt,
    required this.stopStreaming,
    required this.tts,
    required this.stt,
  });

  final AppState Function() readState;
  final VoicePreferences Function() readPrefs;
  final void Function(VoiceModeState state) setMode;
  final void Function(String message) setError;
  final Future<void> Function(String text) sendPrompt;

  /// Cancels a reply that is still being generated.
  final void Function() stopStreaming;
  final TtsProvider Function() tts;
  final SttService stt;

  /// Input loudness while listening, 0..1.
  final ValueNotifier<double> level = ValueNotifier(0);

  /// What Luna is doing right now ("Searching the web"), if anything.
  final ValueNotifier<String?> activity = ValueNotifier(null);

  /// The last thing the user said.
  final ValueNotifier<String?> userTranscript = ValueNotifier(null);

  /// The piece of the reply most recently handed to TTS.
  final ValueNotifier<String?> caption = ValueNotifier(null);

  /// True while the user holds the orb to keep the turn open.
  final ValueNotifier<bool> holding = ValueNotifier(false);

  /// True once speech was detected in the current listening turn.
  final ValueNotifier<bool> hearingSpeech = ValueNotifier(false);

  /// Seconds spent in the current listening turn.
  final ValueNotifier<int> elapsedSeconds = ValueNotifier(0);

  final MicStream _mic = MicStream();
  final EarconPlayer _earcons = EarconPlayer();
  final SpokenReplyTracker _tracker = SpokenReplyTracker();
  TurnDetector _detector = TurnDetector();

  bool _active = false;
  bool _starting = false;
  bool _listening = false;
  bool _committing = false;
  int _session = 0;
  Timer? _elapsedTimer;

  _Speculation? _speculation;
  int _speculationId = 0;

  // Turn state
  bool _inTurn = false;
  Set<String> _turnSnapshot = const {};
  SpeechStream? _stream;
  int _streamId = 0;
  bool _spokeThisTurn = false;
  DateTime _speechBusyUntil = DateTime.fromMillisecondsSinceEpoch(0);
  final Map<String, String> _toolStatus = {};
  Timer? _workingTimer;
  DateTime _lastActivityAt = DateTime.now();

  bool get isActive => _active;

  VoiceInputMode get _inputMode => readPrefs().inputMode;
  bool get _handsFree => _inputMode == VoiceInputMode.handsFree;

  VoiceModeState get _mode => readState().voiceModeState;

  Future<void> init() => _earcons.init();

  /// Called once voice mode passed its configuration checks.
  Future<void> start() async {
    _active = true;
    _session++;
    userTranscript.value = null;
    caption.value = null;
    activity.value = null;
    if (_handsFree) {
      await beginListening();
    } else {
      setMode(VoiceModeState.idle);
    }
  }

  /// Leaves voice mode: stops the mic, speech and every timer.
  Future<void> stop() async {
    _active = false;
    _session++;
    _endTurnTracking();
    _cancelSpeculation();
    _stopElapsed();
    _listening = false;
    _committing = false;
    holding.value = false;
    hearingSpeech.value = false;
    level.value = 0;
    await _mic.stop();
    _mic.clear();
    await _stopSpeech();
  }

  Future<void> dispose() async {
    await stop();
    await _mic.dispose();
    await _earcons.dispose();
    level.dispose();
    activity.dispose();
    userTranscript.dispose();
    caption.dispose();
    holding.dispose();
    hearingSpeech.dispose();
    elapsedSeconds.dispose();
  }

  // ── Listening ─────────────────────────────────────────────────────────────

  /// Opens the mic for the user's turn. Also interrupts speech in progress.
  Future<void> beginListening() async {
    if (!_active || _starting || _listening) return;
    _starting = true;
    final session = _session;
    try {
      await _stopSpeech();
      if (!_active || session != _session) return;

      final prefs = readPrefs();
      _detector = TurnDetector(
        timing: TurnTiming.forPatience(prefs.turnPatience),
        initialNoiseFloorDb: _detectorFloor,
      );
      _cancelSpeculation();
      hearingSpeech.value = false;
      holding.value = false;
      unawaited(_earcons.play(Earcon.listen));
      unawaited(HapticFeedback.selectionClick());

      await _mic.start(_onAudio);
      if (!_active || session != _session) {
        await _mic.stop();
        return;
      }
      _listening = true;
      _startElapsed();
      setMode(VoiceModeState.listening);
    } on VoiceRecorderException catch (e) {
      _fail(e.message);
    } catch (e) {
      _fail('Could not start listening: $e');
    } finally {
      _starting = false;
    }
  }

  double? _detectorFloor;

  /// Ends the turn now (tap in hands-free and tap mode, release in hold mode).
  Future<void> finishListening() => _commit(manual: true);

  /// Press-and-hold in hands-free mode: never end the turn on a pause.
  void setHold(bool value) {
    holding.value = value;
    _detector.hold = value;
  }

  /// Stops speaking and listens instead.
  Future<void> interrupt() async {
    if (!_active) return;
    await beginListening();
  }

  void _onAudio(Uint8List chunk) {
    if (!_listening) return;
    final signals = _detector.addPcm(chunk);
    level.value = _detector.level;
    for (final signal in signals) {
      switch (signal) {
        case TurnSignal.speechStarted:
          hearingSpeech.value = true;
        case TurnSignal.speculate:
          if (_handsFree) _speculate();
        case TurnSignal.speechResumed:
          _cancelSpeculation();
        case TurnSignal.endOfTurn:
          if (_handsFree) unawaited(_commit(manual: false));
        case TurnSignal.noSpeech:
          if (_handsFree) unawaited(_sleep());
        case TurnSignal.maxDuration:
          unawaited(_commit(manual: false));
      }
    }
  }

  /// Audio worth sending to STT: from just before speech began to now.
  Uint8List _turnAudio() {
    final start = _detector.speechStartMs;
    final fromMs = start == null ? 0 : math.max(0, start - 300);
    return AudioChunker.pcm16ToWav(_mic.pcm(fromMs: fromMs));
  }

  void _speculate() {
    _cancelSpeculation();
    final id = ++_speculationId;
    final client = http.Client();
    final spec = _Speculation(id, client);
    _speculation = spec;
    final wav = _turnAudio();
    spec.future = stt.transcribeWav(wav, client: client).then((text) {
      if (_speculation?.id != id) return text;
      spec.text = text.trim();
      _detector.setTranscriptCompleteness(
        complete: transcriptLooksComplete(spec.text!),
      );
      return spec.text;
    }, onError: (Object e) {
      if (_speculation?.id != id) return null;
      if (e is SttException && e.message == 'No speech detected') {
        // It was noise (a cough, a door). Keep listening for real speech.
        spec.text = '';
        _detector.discardSpeech();
        hearingSpeech.value = false;
        _speculation = null;
        return null;
      }
      spec.failed = true;
      // Fall back to the normal pause; the commit transcribes again.
      _detector.setTranscriptCompleteness(complete: true);
      return null;
    });
  }

  void _cancelSpeculation() {
    final spec = _speculation;
    _speculation = null;
    if (spec != null && spec.text == null && !spec.failed) {
      spec.client.close();
    }
  }

  Future<void> _commit({required bool manual}) async {
    if (!_listening || _committing) return;
    _committing = true;
    final session = _session;
    _listening = false;
    _stopElapsed();
    _detectorFloor = _detector.noiseFloorDb;
    final detectedSpeech = _detector.speechStartMs != null;
    final durationMs = _detector.elapsedMs;
    final spec = _speculation;
    _speculation = null;
    final wav = _turnAudio();
    await _mic.stop();
    level.value = 0;
    holding.value = false;

    try {
      if (!detectedSpeech && (durationMs < 400 || _handsFree)) {
        // A stray tap, or hands-free with nothing said.
        _mic.clear();
        if (_handsFree) {
          await beginListening();
        } else {
          setMode(VoiceModeState.idle);
        }
        return;
      }

      unawaited(_earcons.play(Earcon.captured));
      unawaited(HapticFeedback.lightImpact());
      setMode(VoiceModeState.transcribing);

      String? text;
      if (spec != null && !manual) {
        text = spec.text ??
            await spec.future!.timeout(
              const Duration(seconds: 10),
              onTimeout: () {
                spec.client.close();
                return null;
              },
            );
        if (spec.failed) text = null;
      } else {
        spec?.client.close();
      }
      text ??= await stt.transcribeWav(wav);
      _mic.clear();
      if (!_active || session != _session) return;

      final trimmed = text.trim();
      if (trimmed.isEmpty) {
        if (_handsFree) {
          await beginListening();
        } else {
          _fail('No speech detected. Try again.');
        }
        return;
      }
      userTranscript.value = trimmed;
      caption.value = null;
      setMode(VoiceModeState.thinking);
      // The user cut into a reply that is still generating: cancel it so
      // the server accepts the new message.
      if (readState().streaming) {
        stopStreaming();
        final deadline = DateTime.now().add(const Duration(seconds: 4));
        while (readState().streaming && DateTime.now().isBefore(deadline)) {
          await Future<void>.delayed(const Duration(milliseconds: 100));
        }
        if (!_active || session != _session) return;
      }
      _armTurn();
      await sendPrompt(trimmed);
    } on SttException catch (e) {
      if (!_active || session != _session) return;
      if (_handsFree && e.message == 'No speech detected') {
        await beginListening();
        return;
      }
      _fail(e.message);
    } catch (e) {
      if (!_active || session != _session) return;
      _fail('Transcription failed: $e');
    } finally {
      _committing = false;
    }
  }

  Future<void> _sleep() async {
    if (!_listening) return;
    _listening = false;
    _stopElapsed();
    _detectorFloor = _detector.noiseFloorDb;
    _cancelSpeculation();
    await _mic.stop();
    _mic.clear();
    level.value = 0;
    unawaited(_earcons.play(Earcon.sleep));
    setMode(VoiceModeState.idle);
  }

  void _fail(String message) {
    unawaited(_earcons.play(Earcon.error));
    setError(message);
  }

  void _startElapsed() {
    _stopElapsed();
    elapsedSeconds.value = 0;
    final started = DateTime.now();
    _elapsedTimer = Timer.periodic(const Duration(seconds: 1), (_) {
      elapsedSeconds.value = DateTime.now().difference(started).inSeconds;
    });
  }

  void _stopElapsed() {
    _elapsedTimer?.cancel();
    _elapsedTimer = null;
    elapsedSeconds.value = 0;
  }

  // ── The reply ─────────────────────────────────────────────────────────────

  /// Starts tracking a reply turn; messages that exist now are not part of it.
  void _armTurn() {
    _endTurnTracking();
    _inTurn = true;
    _turnSnapshot = readState().chatMessages.map((m) => m.id).toSet();
    _tracker.reset();
    _spokeThisTurn = false;
    _toolStatus.clear();
    _lastActivityAt = DateTime.now();
    _workingTimer = Timer.periodic(
      const Duration(milliseconds: 2400),
      (_) => _workingTick(),
    );
  }

  /// The server started streaming. A turn that was not started by speaking
  /// (e.g. a resumed agent) is tracked from here.
  void onStreamingStarted() {
    if (!_active || _inTurn) return;
    if (_mode == VoiceModeState.listening) return;
    _armTurn();
  }

  /// Forwarded on every chat-message change while voice mode is active.
  void onMessages(List<ChatMessage> messages) {
    if (!_active || !_inTurn) return;
    final turn =
        messages.where((m) => !_turnSnapshot.contains(m.id)).toList();
    for (var i = 0; i < turn.length; i++) {
      final m = turn[i];
      switch (m.bubbleType) {
        case BubbleType.assistant:
          final isFinal = !m.isStreaming || i < turn.length - 1;
          final piece = _tracker.take(m.id, m.content, isFinal: isFinal);
          if (piece != null) _enqueue(prepareMessageForTts(piece));
        case BubbleType.toolRequest:
          _onToolStatus(m);
        case BubbleType.user:
        case BubbleType.toolResult:
        case BubbleType.summary:
          break;
      }
    }
  }

  void _onToolStatus(ChatMessage m) {
    final id = m.toolCallId;
    final status = m.toolStatus;
    if (id == null || status == null) return;
    final previous = _toolStatus[id];
    if (previous == status) return;
    _toolStatus[id] = status;
    _lastActivityAt = DateTime.now();
    final family = toolFamilyOf(m.toolName);
    final quiet = _isSpeechBusy;

    if (status == 'planned' || status == 'running') {
      // One blip per tool, when it first shows up (planned → running is the
      // same call).
      if (previous == null && !quiet) {
        unawaited(_earcons.play(Earcon.toolStart, family: family));
      }
    } else if (status == 'done') {
      if (!quiet) unawaited(_earcons.play(Earcon.toolDone, family: family));
    } else if (status == 'error') {
      if (!quiet) unawaited(_earcons.play(Earcon.toolError, family: family));
    }
    _refreshActivity(m.toolName);
  }

  void _refreshActivity(String? latestName) {
    final running = _toolStatus.entries
        .where((e) => e.value == 'planned' || e.value == 'running')
        .length;
    if (running == 0) {
      activity.value = null;
      return;
    }
    final label = describeToolActivity(latestName);
    activity.value = running > 1 ? '$label (+${running - 1})' : label;
  }

  /// Rough guess whether speech is still audible, so earcons do not talk over
  /// it. Assumes about 14 characters per second.
  bool get _isSpeechBusy => DateTime.now().isBefore(_speechBusyUntil);

  void _enqueue(String text) {
    final speakable = text.trim();
    if (speakable.isEmpty || !_active) return;
    var stream = _stream;
    if (stream == null) {
      final id = ++_streamId;
      stream = openSpeechStream(tts(), onComplete: () => _onSpeechDone(id));
      _stream = stream;
    }
    stream.add(speakable);
    _spokeThisTurn = true;
    _lastActivityAt = DateTime.now();
    final now = DateTime.now();
    final start = _speechBusyUntil.isAfter(now) ? _speechBusyUntil : now;
    _speechBusyUntil = start.add(
      Duration(milliseconds: 600 + speakable.length * 1000 ~/ 14),
    );
    caption.value = speakable;
    if (_mode == VoiceModeState.thinking) setMode(VoiceModeState.speaking);
  }

  /// The server finished the turn: speak what is left and close the stream.
  void onTurnFinished(List<ChatMessage> messages) {
    if (!_active || !_inTurn) return;
    onMessages(messages);
    for (final m in messages.where((m) =>
        !_turnSnapshot.contains(m.id) && m.bubbleType == BubbleType.assistant)) {
      final piece = _tracker.take(m.id, m.content, isFinal: true);
      if (piece != null) _enqueue(prepareMessageForTts(piece));
    }
    _endTurnTracking();
    activity.value = null;

    final stream = _stream;
    if (stream != null) {
      stream.close();
    } else if (!_spokeThisTurn) {
      _afterReply();
    }
  }

  void _onSpeechDone(int id) {
    if (id != _streamId) return;
    _stream = null;
    _speechBusyUntil = DateTime.fromMillisecondsSinceEpoch(0);
    if (!_active) return;
    if (_inTurn) {
      // Interrupted mid-turn by a stop elsewhere; the next piece reopens it.
      return;
    }
    _afterReply();
  }

  void _afterReply() {
    if (!_active) return;
    final mode = _mode;
    if (mode == VoiceModeState.listening ||
        mode == VoiceModeState.transcribing ||
        mode == VoiceModeState.error) {
      return;
    }
    if (_handsFree) {
      unawaited(beginListening());
    } else {
      setMode(VoiceModeState.idle);
    }
  }

  void _workingTick() {
    if (!_active || !_inTurn) return;
    final mode = _mode;
    if (mode != VoiceModeState.thinking && mode != VoiceModeState.speaking) {
      return;
    }
    if (_isSpeechBusy) return;
    // Something audible happened recently; no need to fill the silence yet.
    if (DateTime.now().difference(_lastActivityAt) <
        const Duration(milliseconds: 1800)) {
      return;
    }
    unawaited(_earcons.play(Earcon.working));
  }

  void _endTurnTracking() {
    _inTurn = false;
    _workingTimer?.cancel();
    _workingTimer = null;
  }

  Future<void> _stopSpeech() async {
    final stream = _stream;
    _stream = null;
    _streamId++;
    _endTurnTracking();
    activity.value = null;
    if (stream is SequentialSpeechStream) stream.abandon();
    _speechBusyUntil = DateTime.fromMillisecondsSinceEpoch(0);
    try {
      await tts().stop();
    } catch (e) {
      debugPrint('Voice: stopping TTS failed: $e');
    }
  }
}

class _Speculation {
  _Speculation(this.id, this.client);

  final int id;
  final http.Client client;
  Future<String?>? future;
  String? text;
  bool failed = false;
}

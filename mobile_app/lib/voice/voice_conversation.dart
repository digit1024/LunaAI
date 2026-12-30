import 'dart:async';
import 'dart:math' as math;

import 'package:clock/clock.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:http/http.dart' as http;

import '../application/app_state.dart';
import '../services/tts_provider.dart';
import '../tts/message_speech.dart';
import 'ambient_sound.dart';
import 'audio_chunker.dart';
import 'barge_in.dart';
import 'earcons.dart';
import 'mic_stream.dart';
import 'spoken_reply_tracker.dart';
import 'stt_service.dart';
import 'turn_detector.dart';
import 'voice_audio_route.dart';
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
    this.audioConsentGiven,
    @visibleForTesting MicStream? mic,
  }) : _mic = mic ?? MicStream();

  final AppState Function() readState;
  final VoicePreferences Function() readPrefs;
  final void Function(VoiceModeState state) setMode;
  final void Function(String message) setError;
  /// Sends what the user said. `interruptedReply` is the end of the spoken
  /// reply they heard before cutting in, or null.
  final Future<void> Function(String text, String? interruptedReply) sendPrompt;

  /// Cancels a reply that is still being generated.
  final void Function() stopStreaming;
  final TtsProvider Function() tts;
  final SttService stt;

  /// Whether the user agreed to send recordings to the current speech
  /// provider. It can change during a session. Null means yes.
  final bool Function()? audioConsentGiven;

  /// Input loudness while listening, 0..1.
  final ValueNotifier<double> level = ValueNotifier(0);

  /// What Luna is doing right now ("Searching the web"), if anything.
  final ValueNotifier<String?> activity = ValueNotifier(null);

  /// The last thing the user said.
  final ValueNotifier<String?> userTranscript = ValueNotifier(null);

  /// The piece of the reply that is audible right now.
  final ValueNotifier<String?> caption = ValueNotifier(null);

  /// Tells that part of the current reply could not be spoken.
  final ValueNotifier<String?> speechNotice = ValueNotifier(null);

  /// True while the user holds the orb to keep the turn open.
  final ValueNotifier<bool> holding = ValueNotifier(false);

  /// True once speech was detected in the current listening turn.
  final ValueNotifier<bool> hearingSpeech = ValueNotifier(false);

  /// Hands-free lock for loud places: nothing Luna hears can interrupt her,
  /// and after a reply she waits for a tap instead of listening again.
  /// Applies to the current voice session only.
  final ValueNotifier<bool> locked = ValueNotifier(false);

  /// False where talking can't interrupt Luna, whatever the setting says.
  final ValueNotifier<bool> voiceInterrupts = ValueNotifier(true);

  /// Seconds spent in the current listening turn.
  final ValueNotifier<int> elapsedSeconds = ValueNotifier(0);

  final MicStream _mic;
  final EarconPlayer _earcons = EarconPlayer();
  final AmbientSound _ambient = AmbientSound();
  AmbientLimit _ambientLimit = AmbientLimit();
  bool _ambientSuspected = false;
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

  /// The turn began while the reply it interrupts was still streaming; the
  /// next end of streaming belongs to that one.
  bool _oldReplyStreams = false;
  Timer? _replyTimer;

  /// Longest wait for a reply to begin after the old one ended late.
  static const _replyTimeout = Duration(seconds: 20);
  SpeechStream? _stream;
  int _streamId = 0;
  bool _spokeThisTurn = false;
  DateTime _speechBusyUntil = DateTime.fromMillisecondsSinceEpoch(0);
  final Map<String, String> _toolStatus = {};
  Timer? _workingTimer;
  DateTime _lastActivityAt = clock.now();

  // Barge-in: listening while Luna speaks.
  final VoiceAudioRoute _route = VoiceAudioRoute.instance;
  bool _headset = false;
  bool _bluetoothFailed = false;
  BargeInGate? _gate;
  bool _monitoring = false;
  bool _ducked = false;

  /// The phone's own voice speaks a part. It can't be ducked, so its echo
  /// could pass for the user.
  bool _deviceVoice = false;

  /// What was learned about Luna's echo in this voice session.
  LearnedEcho _echo = LearnedEcho();

  /// Sentences of the current reply that were spoken to their end, in order.
  final List<String> _heard = [];

  /// What the user heard of the reply they cut into; sent with their turn.
  String? _pendingInterruption;

  bool get isActive => _active;

  VoiceInputMode get _inputMode => readPrefs().inputMode;
  bool get _handsFree => _inputMode == VoiceInputMode.handsFree;

  VoiceModeState get _mode => readState().voiceModeState;

  Future<void> init() async {
    await _earcons.init();
    await _ambient.init();
  }

  /// Called once voice mode passed its configuration checks.
  Future<void> start() async {
    _active = true;
    _session++;
    userTranscript.value = null;
    caption.value = null;
    speechNotice.value = null;
    activity.value = null;
    _pendingInterruption = null;
    locked.value = false;
    _echo = LearnedEcho();
    _ambientLimit = AmbientLimit();
    _bluetoothFailed = false;
    final session = _session;
    await _prepareRoute();
    if (!_active || session != _session) return;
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
    _monitoring = false;
    _gate = null;
    await _mic.stop();
    _mic.clear();
    await _stopSpeech();
    await _route.exitCall();
  }

  /// Picks the audio route for the next exchange, see [VoiceRoute].
  Future<void> _prepareRoute() async {
    final prefs = readPrefs();
    final session = _session;
    final car = await _route.isCarConnected();
    var bluetooth = false;
    if (prefs.bluetoothMic && !_bluetoothFailed) {
      final result = await _route.enterBluetoothCall();
      if (session != _session) {
        // Voice mode was closed meanwhile; a new session sets its own route.
        if (!_active) await _route.exitCall();
        return;
      }
      bluetooth = result == BluetoothCallResult.connected;
      // Don't make the user wait for it again before every answer.
      _bluetoothFailed = result == BluetoothCallResult.failed;
    }
    if (!bluetooth) {
      _headset = await _route.isHeadsetConnected();
      final route = routeWithoutBluetoothCall(
        interruptByVoice: _handsFree && prefs.bargeIn && !locked.value,
        headset: _headset,
        car: car,
      );
      if (route == VoiceRoute.speakerCall) {
        await _route.enterCall();
      } else {
        await _route.exitCall();
      }
    } else {
      // It may be the car: be as careful as on a loudspeaker.
      _headset = false;
    }
    // Voice mode was closed while the route was being set up.
    if (!_active) {
      await _route.exitCall();
      return;
    }
    voiceInterrupts.value = canInterruptByVoice(_route.route, car: car);
    unawaited(_route.logState());
  }

  Future<void> dispose() async {
    await stop();
    await _mic.dispose();
    await _earcons.dispose();
    await _ambient.dispose();
    level.dispose();
    activity.dispose();
    userTranscript.dispose();
    caption.dispose();
    speechNotice.dispose();
    holding.dispose();
    hearingSpeech.dispose();
    locked.dispose();
    voiceInterrupts.dispose();
    elapsedSeconds.dispose();
  }

  // ── Listening ─────────────────────────────────────────────────────────────

  /// Opens the mic for the user's turn. Also interrupts speech in progress.
  Future<void> beginListening() async {
    if (!_active || _starting || _listening) return;
    if (!_mayRecord) {
      _fail(_noConsent);
      return;
    }
    _starting = true;
    final session = _session;
    _monitoring = false;
    _gate = null;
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

      await _mic.start(_onAudio, source: _route.micSource);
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

  static const _noConsent =
      'The speech provider changed. Leave voice mode and start it again.';

  bool get _mayRecord => audioConsentGiven?.call() ?? true;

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
    _pendingInterruption = _captureInterruption() ?? _pendingInterruption;
    await beginListening();
  }

  /// What the user heard of the current reply, or null if nothing was spoken.
  String? _captureInterruption() {
    if (!_spokeThisTurn) return null;
    return _heard.join(' ');
  }

  void _onAudio(Uint8List chunk) {
    if (_monitoring) {
      _onMonitorAudio(chunk);
      return;
    }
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

  /// Turns the interruption lock on or off, also in the middle of a reply.
  Future<void> setLocked(bool value) async {
    if (!_active || locked.value == value) return;
    locked.value = value;
    unawaited(HapticFeedback.selectionClick());
    if (value) {
      await _stopMonitoring();
    } else if (_stream != null && _mode == VoiceModeState.speaking) {
      await _startMonitoring();
    }
  }

  /// Hands-free listens again by itself; the other modes, and hands-free
  /// while locked, wait for the user.
  Future<void> _listenOrWait() async {
    _ambient.stop();
    if (_handsFree && !locked.value) {
      await beginListening();
    } else {
      setMode(VoiceModeState.idle);
    }
  }

  // ── Barge-in ─────────────────────────────────────────────────────────────

  /// Opens the mic while Luna speaks so the user can cut in by talking.
  /// Starts when the first audio plays, so the noise floor is calibrated with
  /// whatever echo is left after cancellation.
  Future<void> _startMonitoring() async {
    if (!_active || !_handsFree || !readPrefs().bargeIn) return;
    if (locked.value || !voiceInterrupts.value || _deviceVoice) return;
    if (_monitoring || _listening || _starting || _committing) return;
    if (!_mayRecord) return;
    final remoteTts = tts() is DuckableTts;
    final config = _headset
        ? BargeInConfig.headset
        : remoteTts
            ? BargeInConfig.speaker
            : BargeInConfig.speakerNoDuck;
    _gate = BargeInGate(
      config: config,
      echo: _echo,
      initialNoiseFloorDb: _detectorFloor,
      timing: TurnTiming.forPatience(readPrefs().turnPatience),
    );
    _monitoring = true;
    hearingSpeech.value = false;
    try {
      await _mic.start(_onAudio, source: _route.micSource);
    } catch (e) {
      debugPrint('Voice: barge-in monitoring unavailable: $e');
      _monitoring = false;
      _gate = null;
    }
  }

  Future<void> _stopMonitoring() async {
    if (!_monitoring) return;
    _monitoring = false;
    _gate = null;
    hearingSpeech.value = false;
    _setDucked(false);
    await _mic.stop();
    _mic.clear();
  }

  void _onMonitorAudio(Uint8List chunk) {
    final gate = _gate;
    if (gate == null) return;
    for (final event in gate.addPcm(chunk)) {
      switch (event) {
        case BargeInEvent.suspect:
          hearingSpeech.value = true;
          // If the ambient sound was what it heard, this gives it away.
          _ambientSuspected = _ambient.isOn;
          _ambient.stop();
          _setDucked(true);
        case BargeInEvent.cancel:
          if (_ambientSuspected) {
            _ambientLimit.mistaken(readPrefs().ambientLoudness);
          }
          hearingSpeech.value = false;
          _setDucked(false);
        case BargeInEvent.confirm:
          unawaited(_bargeIn(gate));
      }
    }
  }

  /// The user is talking over Luna: stop her and turn the monitoring audio
  /// into their turn, keeping what they already said.
  Future<void> _bargeIn(BargeInGate gate) async {
    if (!_monitoring || _gate != gate) return;
    _pendingInterruption = _captureInterruption() ?? '';
    _monitoring = false;
    _gate = null;
    _detector = gate.detector;
    _detector.hold = false;
    _cancelSpeculation();
    hearingSpeech.value = true;
    holding.value = false;
    // From here audio feeds the turn detector; the mic keeps running.
    _listening = true;
    _startElapsed();
    setMode(VoiceModeState.listening);
    unawaited(HapticFeedback.lightImpact());
    _ducked = false;
    await _stopSpeech();
  }

  void _setDucked(bool ducked) {
    if (_ducked == ducked) return;
    _ducked = ducked;
    if (tts() case final DuckableTts duckable) {
      unawaited(duckable.setDucked(ducked));
    }
  }

  /// Plays an earcon; while monitoring, the gate ignores it so Luna's own
  /// sounds never count as the user cutting in.
  void _playEarcon(Earcon earcon, {ToolFamily family = ToolFamily.other}) {
    _gate?.ignoreFor(450);
    unawaited(_earcons.play(earcon, family: family));
  }

  /// Audio worth sending to STT: from just before speech began to now.
  Uint8List _turnAudio() {
    final start = _detector.speechStartMs;
    final fromMs = start == null ? 0 : math.max(0, start - 300);
    return AudioChunker.pcm16ToWav(_mic.pcm(fromMs: fromMs));
  }

  void _speculate() {
    _cancelSpeculation();
    if (!_mayRecord) return;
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
        await _listenOrWait();
        return;
      }

      unawaited(_earcons.play(Earcon.captured));
      unawaited(HapticFeedback.lightImpact());
      setMode(VoiceModeState.transcribing);
      _startAmbient();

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
      if (text == null) {
        if (!_mayRecord) throw SttException(_noConsent);
        text = await stt.transcribeWav(wav);
      }
      _mic.clear();
      if (!_active || session != _session) return;

      final trimmed = text.trim();
      if (trimmed.isEmpty) {
        if (_handsFree) {
          await _listenOrWait();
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
        final deadline = clock.now().add(const Duration(seconds: 4));
        while (readState().streaming && clock.now().isBefore(deadline)) {
          await Future<void>.delayed(const Duration(milliseconds: 100));
        }
        if (!_active || session != _session) return;
      }
      await _prepareRoute();
      if (!_active || session != _session) return;
      final interrupted = _pendingInterruption;
      _pendingInterruption = null;
      _armTurn(streaming: readState().streaming);
      await sendPrompt(trimmed, interrupted);
    } on SttException catch (e) {
      if (!_active || session != _session) return;
      if (_handsFree && e.message == 'No speech detected') {
        await _listenOrWait();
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

  void _startAmbient() {
    final prefs = readPrefs();
    if (!prefs.ambientSound) return _ambient.stop();
    _ambient
      ..loudness = _ambientLimit.apply(prefs.ambientLoudness)
      ..start();
  }

  void _fail(String message) {
    _ambient.stop();
    unawaited(_earcons.play(Earcon.error));
    setError(message);
  }

  void _startElapsed() {
    _stopElapsed();
    elapsedSeconds.value = 0;
    final started = clock.now();
    _elapsedTimer = Timer.periodic(const Duration(seconds: 1), (_) {
      elapsedSeconds.value = clock.now().difference(started).inSeconds;
    });
  }

  void _stopElapsed() {
    _elapsedTimer?.cancel();
    _elapsedTimer = null;
    elapsedSeconds.value = 0;
  }

  // ── The reply ─────────────────────────────────────────────────────────────

  /// Starts tracking a reply turn; messages that exist now are not part of it.
  ///
  /// [streaming] tells that the previous reply has not ended yet.
  void _armTurn({bool streaming = false}) {
    _endTurnTracking();
    _inTurn = true;
    _turnSnapshot = readState().chatMessages.map((m) => m.id).toSet();
    _oldReplyStreams = streaming;
    speechNotice.value = null;
    _tracker
      ..reset()
      ..minFollowUpChars = tts() is StreamingTtsProvider ? 0 : 60;
    _spokeThisTurn = false;
    _heard.clear();
    _toolStatus.clear();
    _lastActivityAt = clock.now();
    _workingTimer = Timer.periodic(
      const Duration(milliseconds: 500),
      (_) => _workingTick(),
    );
  }

  /// The server started streaming. A turn that was not started by speaking
  /// (e.g. a resumed agent) is tracked from here.
  void onStreamingStarted() {
    _replyTimer?.cancel();
    if (!_active || _inTurn) return;
    if (_mode == VoiceModeState.listening) return;
    _armTurn();
  }

  /// Forwarded on every chat-message change while voice mode is active.
  void onMessages(List<ChatMessage> messages) {
    if (!_active || !_inTurn || _oldReplyStreams) return;
    final turn = _turnMessages(messages);
    for (var i = 0; i < turn.length; i++) {
      final m = turn[i];
      switch (m.bubbleType) {
        case BubbleType.assistant:
          final isFinal = !m.isStreaming || i < turn.length - 1;
          final piece = _tracker.take(m.id, m.content, isFinal: isFinal);
          if (piece != null) _enqueue(preparePieceForTts(piece));
        case BubbleType.toolRequest:
          _onToolStatus(m);
        case BubbleType.user:
        case BubbleType.toolResult:
        case BubbleType.summary:
          break;
      }
    }
  }

  /// What came after the user's message and was not there before the turn.
  /// Ids alone don't tell: earlier messages get new ones when the
  /// conversation is loaded again.
  List<ChatMessage> _turnMessages(List<ChatMessage> messages) {
    final start =
        messages.lastIndexWhere((m) => m.bubbleType == BubbleType.user) + 1;
    return messages
        .skip(start)
        .where((m) => !_turnSnapshot.contains(m.id))
        .toList();
  }

  void _onToolStatus(ChatMessage m) {
    final id = m.toolCallId;
    final status = m.toolStatus;
    if (id == null || status == null) return;
    final previous = _toolStatus[id];
    if (previous == status) return;
    _toolStatus[id] = status;
    _lastActivityAt = clock.now();
    final family = toolFamilyOf(m.toolName);
    final quiet = _isSpeechBusy;

    if (status == 'planned' || status == 'running') {
      // One blip per tool, when it first shows up (planned → running is the
      // same call).
      if (previous == null && !quiet) {
        _playEarcon(Earcon.toolStart, family: family);
      }
    } else if (status == 'done') {
      if (!quiet) _playEarcon(Earcon.toolDone, family: family);
    } else if (status == 'error') {
      if (!quiet) _playEarcon(Earcon.toolError, family: family);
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
  bool get _isSpeechBusy => clock.now().isBefore(_speechBusyUntil);

  void _enqueue(String text) {
    if (text.trim().isEmpty || !_active) return;
    var stream = _stream;
    if (stream == null) {
      final id = ++_streamId;
      _ducked = false;
      _deviceVoice = false;
      stream = openSpeechStream(
        tts(),
        onComplete: () => _onSpeechDone(id),
        onSpeaking: (text) => _onSpeaking(id, text),
        onHeard: (text) {
          if (id == _streamId && _active) _heard.add(text);
        },
        onProblem: (problem) => _onSpeechProblem(id, problem),
      );
      _stream = stream;
    }
    stream.add(text);
    _spokeThisTurn = true;
    _lastActivityAt = clock.now();
    final now = clock.now();
    final start = _speechBusyUntil.isAfter(now)
        ? _speechBusyUntil
        : now.add(const Duration(milliseconds: 600));
    _speechBusyUntil =
        start.add(Duration(milliseconds: text.length * 1000 ~/ 14));
    if (_mode == VoiceModeState.thinking) setMode(VoiceModeState.speaking);
  }

  void _onSpeaking(int id, String text) {
    if (id != _streamId || !_active) return;
    _ambient.stop();
    caption.value = text;
    if (!_monitoring) unawaited(_startMonitoring());
  }

  void _onSpeechProblem(int id, SpeechProblem problem) {
    if (id != _streamId || !_active) return;
    switch (problem) {
      case SpeechProblem.deviceVoiceStarted:
        _deviceVoice = true;
        unawaited(_stopMonitoring());
      case SpeechProblem.deviceVoiceEnded:
        // Monitoring goes on with the next part.
        _deviceVoice = false;
      case SpeechProblem.outOfCredit:
        speechNotice.value =
            'Your speech service has no credit left. The phone\'s own voice '
            'reads the answer.';
      case SpeechProblem.partSkipped:
        speechNotice.value ??=
            'Part of the answer could not be spoken. You can read it in the '
            'chat.';
    }
  }

  /// The server finished the turn: speak what is left and close the stream.
  void onTurnFinished(List<ChatMessage> messages) {
    if (!_active || !_inTurn) return;
    if (_oldReplyStreams) {
      // That was the interrupted reply. The new one is still to come.
      _oldReplyStreams = false;
      _turnSnapshot = messages.map((m) => m.id).toSet();
      _replyTimer = Timer(
          _replyTimeout, () => onTurnFinished(readState().chatMessages));
      return;
    }
    onMessages(messages);
    for (final m in _turnMessages(messages)
        .where((m) => m.bubbleType == BubbleType.assistant)) {
      final piece = _tracker.take(m.id, m.content, isFinal: true);
      if (piece != null) _enqueue(preparePieceForTts(piece));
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
    unawaited(_stopMonitoring().then((_) => _afterReply()));
  }

  void _afterReply() {
    if (!_active) return;
    _ambient.stop();
    final mode = _mode;
    if (mode == VoiceModeState.listening ||
        mode == VoiceModeState.transcribing ||
        mode == VoiceModeState.error) {
      return;
    }
    // Audible cue that the mic stays off until a tap.
    if (_handsFree && locked.value) _playEarcon(Earcon.sleep);
    unawaited(_listenOrWait());
  }

  void _workingTick() {
    if (!_active || !_inTurn) return;
    final mode = _mode;
    if (mode != VoiceModeState.thinking && mode != VoiceModeState.speaking) {
      _ambient.stop();
      return;
    }
    if (_isSpeechBusy || (_gate?.isSuspected ?? false)) return;
    // Something audible happened recently; no need to fill the silence yet.
    if (mode == VoiceModeState.speaking &&
        clock.now().difference(_lastActivityAt) <
        const Duration(milliseconds: 1800)) {
      return;
    }
    _startAmbient();
  }

  void _endTurnTracking() {
    _inTurn = false;
    _oldReplyStreams = false;
    _replyTimer?.cancel();
    _workingTimer?.cancel();
    _workingTimer = null;
  }

  Future<void> _stopSpeech() async {
    final stream = _stream;
    _stream = null;
    _streamId++;
    _ambient.stop();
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

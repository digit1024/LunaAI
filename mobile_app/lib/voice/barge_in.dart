import 'dart:typed_data';

import 'turn_detector.dart';

/// What the gate concluded about the audio heard while Luna speaks.
enum BargeInEvent {
  /// Possible speech: lower Luna's volume and listen more closely.
  suspect,

  /// It was not the user (a cough, "mhm", leftover echo): restore volume.
  cancel,

  /// The user is talking: stop speaking and take their turn.
  confirm,
}

/// Barge-in tuning. Stricter on the loudspeaker, where leftover echo is
/// likelier, than with headphones.
class BargeInConfig {
  const BargeInConfig({
    required this.startMarginDb,
    required this.minSpeechMs,
    required this.confirmMs,
    this.windowMs = 1100,
  });

  /// Headphones: no echo path, so ordinary thresholds work.
  static const headset = BargeInConfig(
    startMarginDb: 12,
    minSpeechMs: 200,
    confirmMs: 350,
  );

  /// Loudspeaker with the platform echo canceller active.
  static const speaker = BargeInConfig(
    startMarginDb: 16,
    minSpeechMs: 260,
    confirmMs: 450,
  );

  /// Loudspeaker without call-mode echo cancellation (or on-device TTS).
  static const speakerNoEchoCancel = BargeInConfig(
    startMarginDb: 20,
    minSpeechMs: 320,
    confirmMs: 600,
    windowMs: 1400,
  );

  final double startMarginDb;
  final int minSpeechMs;

  /// Further voiced audio needed after [BargeInEvent.suspect] to confirm.
  /// Short backchannels ("mhm", "yeah") stay below it.
  final int confirmMs;

  /// Time allowed for confirmation before the suspicion is dropped.
  final int windowMs;
}

/// Decides when the user is really cutting in while Luna speaks.
///
/// Speech-like audio first raises a [BargeInEvent.suspect]; the caller ducks
/// Luna's voice. Echo then drops along with her volume, while a real speaker
/// keeps going, so only sustained voiced audio within the window confirms.
class BargeInGate {
  BargeInGate({
    required this.config,
    double? initialNoiseFloorDb,
    TurnTiming timing = const TurnTiming(),
  }) : detector = TurnDetector(
          timing: TurnTiming(
            calibrationMs: 400,
            minSpeechMs: config.minSpeechMs,
            speculateAfterMs: timing.speculateAfterMs,
            completeSilenceMs: timing.completeSilenceMs,
            incompleteSilenceMs: timing.incompleteSilenceMs,
            // Monitoring lasts as long as the reply; it never times out.
            noSpeechTimeoutMs: 1 << 30,
            maxTurnMs: timing.maxTurnMs,
          ),
          initialNoiseFloorDb: initialNoiseFloorDb,
          startMarginDb: config.startMarginDb,
        );

  final BargeInConfig config;

  /// Keeps running after [BargeInEvent.confirm] as the turn's detector, so
  /// the start of what the user said is not lost.
  final TurnDetector detector;

  bool _suspected = false;
  bool _confirmed = false;
  int _suspectAtMs = 0;
  int _voicedAtSuspectMs = 0;
  int _ignoreUntilMs = 0;

  bool get isSuspected => _suspected;
  bool get isConfirmed => _confirmed;

  /// Ignores speech-like audio for [ms] from now, e.g. while an earcon plays.
  void ignoreFor(int ms) {
    _ignoreUntilMs = detector.elapsedMs + ms;
  }

  List<BargeInEvent> addPcm(Uint8List bytes) {
    final events = <BargeInEvent>[];
    if (_confirmed) return events;
    final signals = detector.addPcm(bytes);
    final now = detector.elapsedMs;

    if (now < _ignoreUntilMs) {
      if (detector.isSpeaking) detector.discardSpeech();
      if (_suspected) {
        _suspected = false;
        events.add(BargeInEvent.cancel);
      }
      return events;
    }

    if (!_suspected && signals.contains(TurnSignal.speechStarted)) {
      _suspected = true;
      _suspectAtMs = now;
      _voicedAtSuspectMs = detector.totalVoicedMs;
      events.add(BargeInEvent.suspect);
    }

    if (_suspected) {
      final voicedSince = detector.totalVoicedMs - _voicedAtSuspectMs;
      if (voicedSince >= config.confirmMs) {
        _confirmed = true;
        // Luna is quiet from here on; ordinary thresholds apply again.
        detector.startMarginDb = TurnDetector.defaultStartMarginDb;
        events.add(BargeInEvent.confirm);
      } else if (now - _suspectAtMs >= config.windowMs) {
        _suspected = false;
        detector.discardSpeech();
        events.add(BargeInEvent.cancel);
      }
    }
    return events;
  }
}

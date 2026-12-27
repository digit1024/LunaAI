import 'dart:typed_data';

import 'package:flutter/foundation.dart' show debugPrint;

import 'turn_detector.dart';

/// What the gate concluded about the audio heard while Luna speaks.
enum BargeInEvent {
  /// Possible speech: lower Luna's volume and listen more closely.
  suspect,

  /// It was not the user (a cough, "mhm", leftover echo): restore volume.
  cancel,

  /// It sounds like the user. The caller checks the words, then calls
  /// [BargeInGate.accept] or [BargeInGate.reject].
  confirm,
}

/// Barge-in tuning. Stricter on the loudspeaker, where Luna's own echo
/// reaches the microphone, than with headphones.
class BargeInConfig {
  const BargeInConfig({
    required this.startMarginDb,
    required this.minSpeechMs,
    required this.confirmMs,
    this.windowMs = 1100,
    this.echoMarginDb,
    this.canDuck = true,
  });

  /// Headphones: no echo path, so ordinary thresholds work.
  static const headset = BargeInConfig(
    startMarginDb: 12,
    minSpeechMs: 200,
    confirmMs: 350,
  );

  /// Loudspeaker with a voice that can be turned down: whether the sound gets
  /// quieter with it tells echo from the user.
  static const speaker = BargeInConfig(
    startMarginDb: 10,
    minSpeechMs: 260,
    confirmMs: 300,
    windowMs: 1300,
    echoMarginDb: 4,
  );

  /// Loudspeaker with a voice that can't be turned down (the phone's built-in
  /// one): the user has to be clearly louder than the echo.
  static const speakerNoDuck = BargeInConfig(
    startMarginDb: 10,
    minSpeechMs: 260,
    confirmMs: 600,
    windowMs: 1400,
    echoMarginDb: 7,
    canDuck: false,
  );

  final double startMarginDb;
  final int minSpeechMs;

  /// Further voiced audio needed after [BargeInEvent.suspect] to confirm.
  /// Short backchannels ("mhm", "yeah") stay below it.
  final int confirmMs;

  /// Time allowed for confirmation before the suspicion is dropped.
  final int windowMs;

  /// How much louder than Luna's echo the user must be; null without echo.
  final double? echoMarginDb;

  /// Luna's voice is lowered on [BargeInEvent.suspect].
  final bool canDuck;
}

/// How Luna's voice sounds at the microphone. Shared by the replies of one
/// conversation, so that it is learned only once.
class LearnedEcho {
  /// Level of her louder syllables, or null when none was heard yet.
  double? levelDb;

  /// Added to the margin each time echo was mistaken for the user.
  double extraMarginDb = 0;
}

/// Decides when the user is really cutting in while Luna speaks.
///
/// On the loudspeaker the gate first learns how loud Luna's echo is. Sound
/// above that raises a [BargeInEvent.suspect] and the caller lowers her voice.
/// If the sound gets quieter with her it was echo; the user stays as loud, and
/// is confirmed after enough speech.
class BargeInGate {
  BargeInGate({
    required this.config,
    double? initialNoiseFloorDb,
    TurnTiming timing = const TurnTiming(),
    LearnedEcho? echo,
  })  : _echo = echo ?? LearnedEcho(),
        detector = TurnDetector(
          timing: TurnTiming(
            calibrationMs: 400,
            minSpeechMs: config.minSpeechMs,
            speculateAfterMs: timing.speculateAfterMs,
            completeSilenceMs: timing.completeSilenceMs,
            incompleteSilenceMs: timing.incompleteSilenceMs,
            // Monitoring lasts as long as the reply; it never times out.
            noSpeechTimeoutMs: 1 << 30,
            maxTurnMs: 1 << 30,
          ),
          initialNoiseFloorDb: initialNoiseFloorDb,
          startMarginDb: config.startMarginDb,
        ) {
    if (_hearsEcho) {
      detector
        ..onFrame = _onFrame
        // Nothing counts until the echo is known.
        ..minSpeechDb = double.infinity;
    }
  }

  /// Echo heard before the first interruption is possible. It also gives the
  /// phone's echo canceller time to settle.
  static const int _learnMs = 1000;

  /// Echo needed to judge its level.
  static const int _minEchoMs = 600;

  /// Without any echo for this long, there is none to worry about.
  static const int _noEchoMs = 4000;

  /// Recent audio the echo level is taken from, leaving out the newest part:
  /// it may already be the user.
  static const int _echoWindowMs = 3000;
  static const int _echoSkipMs = 400;

  /// Time until a volume change has reached the microphone.
  static const int _duckLatencyMs = 400;

  /// Audio that stays within this of its level before the voice was lowered
  /// (by 12 dB) did not come from Luna.
  static const double _sameLevelDb = 5;

  /// Quieter frames are pauses rather than echo.
  static const double _echoAboveFloorDb = 6;

  static const double _maxExtraEchoMarginDb = 9;

  final BargeInConfig config;

  /// Keeps running after [BargeInEvent.confirm] as the turn's detector, so
  /// the start of what the user said is not lost.
  final TurnDetector detector;

  bool _suspected = false;
  bool _confirmed = false;
  int _suspectAtMs = 0;
  int _voicedAtSuspectMs = 0;
  int _ignoreUntilMs = 0;

  /// Peak loudness around each of the last frames, newest last.
  final List<double> _recent = [];
  final LearnedEcho _echo;
  double _suspectLevelDb = 0;
  int _heldMs = 0;

  bool get isSuspected => _suspected;
  bool get isConfirmed => _confirmed;

  bool get _hearsEcho => config.echoMarginDb != null;

  /// Ignores speech-like audio for [ms] from now, e.g. while an earcon plays.
  void ignoreFor(int ms) {
    _ignoreUntilMs = detector.elapsedMs + ms;
  }

  /// The level [share] of [frames] stay below, or null when there are few.
  static double? _loudLevel(Iterable<double> frames, double share) {
    final sorted = frames.toList()..sort();
    if (sorted.length < 5) return null;
    return sorted[((sorted.length - 1) * share).round()];
  }

  void _onFrame(double db) {
    final frameMs = detector.frameMs;
    if (_suspected) {
      final since = detector.elapsedMs - _suspectAtMs;
      if (since > _duckLatencyMs && db >= _suspectLevelDb - _sameLevelDb) {
        _heldMs += frameMs;
      }
      return;
    }
    _recent.add(db);
    if (_recent.length > _echoWindowMs ~/ frameMs) _recent.removeAt(0);

    if (detector.elapsedMs < _learnMs + _echoSkipMs) return;
    final echo = _recent
        .take(_recent.length - _echoSkipMs ~/ frameMs)
        .where((l) => l > detector.noiseFloorDb + _echoAboveFloorDb)
        .toList();
    // Keep the last level through silence, e.g. while a tool runs.
    if (echo.length * frameMs >= _minEchoMs) {
      _echo.levelDb = _loudLevel(echo, 0.95);
    }
    final level = _echo.levelDb;
    if (level != null) {
      detector.minSpeechDb =
          level + config.echoMarginDb! + _echo.extraMarginDb;
    } else if (config.canDuck || detector.elapsedMs > _noEchoMs) {
      // A wrong guess is noticed when the voice is lowered; without that,
      // wait longer in case the voice has not started yet.
      detector.minSpeechDb = double.negativeInfinity;
    }
  }

  List<BargeInEvent> addPcm(Uint8List bytes) {
    final events = <BargeInEvent>[];
    final signals = detector.addPcm(bytes);
    if (_confirmed) return events;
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
      _heldMs = 0;
      _suspectLevelDb = _loudLevel(
            _recent.skip((_recent.length - config.minSpeechMs ~/ detector.frameMs)
                .clamp(0, _recent.length)),
            0.5,
          ) ??
          detector.noiseFloorDb;
      events.add(BargeInEvent.suspect);
    }

    if (_suspected) {
      final checkLevel = _hearsEcho && config.canDuck;
      final heardMs = checkLevel
          ? _heldMs
          : detector.totalVoicedMs - _voicedAtSuspectMs;
      if (heardMs >= config.confirmMs) {
        _confirmed = true;
        _log('sounds like the user', heardMs);
        // Follow what is said with ordinary thresholds, but don't end the turn
        // before it is known to be one.
        detector
          ..hold = true
          ..onFrame = null
          ..minSpeechDb = double.negativeInfinity
          ..startMarginDb = TurnDetector.defaultStartMarginDb;
        events.add(BargeInEvent.confirm);
      } else if (now - _suspectAtMs >= config.windowMs) {
        _log('not the user', heardMs);
        _dismiss(echo: _hearsEcho);
        events.add(BargeInEvent.cancel);
      }
    }
    return events;
  }

  /// The words were the user's: [detector] carries on with their turn.
  void accept() => detector.hold = false;

  /// The words were not the user's: keep watching.
  void reject({required bool echo}) {
    if (!_confirmed) return;
    _confirmed = false;
    detector
      ..hold = false
      ..startMarginDb = config.startMarginDb;
    if (_hearsEcho) {
      detector
        ..onFrame = _onFrame
        ..minSpeechDb = double.infinity;
    }
    _dismiss(echo: echo);
  }

  void _dismiss({required bool echo}) {
    _suspected = false;
    if (echo) {
      if (_echo.extraMarginDb < _maxExtraEchoMarginDb) {
        _echo.extraMarginDb += 1.5;
      }
      // It was her echo, so its level is known now.
      _echo.levelDb ??= _suspectLevelDb;
    }
    // Judge nothing while her voice is still coming back up.
    if (_hearsEcho) {
      _ignoreUntilMs =
          detector.elapsedMs + _duckLatencyMs + config.minSpeechMs;
    }
    detector.discardSpeech();
  }

  /// Visible in `adb logcat`, for tuning on real phones.
  void _log(String verdict, int heardMs) => debugPrint(
        'Barge-in: $verdict; level ${_suspectLevelDb.toStringAsFixed(0)} dB, '
        'threshold ${detector.minSpeechDb.toStringAsFixed(0)} dB, floor '
        '${detector.noiseFloorDb.toStringAsFixed(0)} dB, heard $heardMs ms, '
        'extra margin ${_echo.extraMarginDb.toStringAsFixed(1)} dB',
      );
}

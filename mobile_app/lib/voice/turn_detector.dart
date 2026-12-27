import 'dart:math' as math;
import 'dart:typed_data';

/// How long hands-free mode waits through a pause before it treats the turn
/// as finished.
enum VoiceTurnPatience { quick, balanced, relaxed }

/// Timing knobs for [TurnDetector]. All values are in milliseconds of audio.
class TurnTiming {
  const TurnTiming({
    this.calibrationMs = 300,
    this.minSpeechMs = 180,
    this.speculateAfterMs = 450,
    this.completeSilenceMs = 900,
    this.incompleteSilenceMs = 2200,
    this.noSpeechTimeoutMs = 20000,
    this.maxTurnMs = 180000,
  });

  factory TurnTiming.forPatience(VoiceTurnPatience patience) {
    switch (patience) {
      case VoiceTurnPatience.quick:
        return const TurnTiming(
          speculateAfterMs: 350,
          completeSilenceMs: 650,
          incompleteSilenceMs: 1600,
        );
      case VoiceTurnPatience.balanced:
        return const TurnTiming();
      case VoiceTurnPatience.relaxed:
        return const TurnTiming(
          speculateAfterMs: 600,
          completeSilenceMs: 1400,
          incompleteSilenceMs: 3200,
        );
    }
  }

  /// Leading audio used to measure background noise instead of detecting
  /// speech. It also hides the "listening" earcon picked up by the mic.
  final int calibrationMs;

  /// Voiced audio needed before the user counts as speaking.
  final int minSpeechMs;

  /// Pause after which the audio so far is transcribed in the background.
  final int speculateAfterMs;

  /// Pause that ends a turn whose transcript reads as a finished sentence.
  final int completeSilenceMs;

  /// Pause that ends a turn which still sounds unfinished ("and…", "so…"),
  /// or whose transcript is not known yet.
  final int incompleteSilenceMs;

  /// Listening gives up when nobody has spoken for this long.
  final int noSpeechTimeoutMs;

  /// Hard cap on one turn.
  final int maxTurnMs;
}

enum TurnSignal {
  /// Sustained speech detected for the first time this turn.
  speechStarted,

  /// Speech resumed after a pause long enough to have triggered [speculate];
  /// any speculative transcript is now stale.
  speechResumed,

  /// The user paused: a good moment to transcribe what was said so far.
  speculate,

  /// The pause is long enough to end the turn.
  endOfTurn,

  /// Nobody spoke within [TurnTiming.noSpeechTimeoutMs].
  noSpeech,

  /// The turn reached [TurnTiming.maxTurnMs].
  maxDuration,
}

/// Energy-based voice activity and end-of-turn detection over 16-bit PCM.
///
/// Feed raw microphone audio through [addPcm]; it returns the signals that
/// fired. The detector tracks the background noise floor itself, so it works
/// in a quiet room as well as in a car. Timing is derived from the sample
/// count, not the wall clock, which keeps it deterministic and testable.
class TurnDetector {
  TurnDetector({
    TurnTiming timing = const TurnTiming(),
    this.sampleRate = 16000,
    this.frameMs = 20,
    double? initialNoiseFloorDb,
    this.startMarginDb = defaultStartMarginDb,
  })  : _timing = timing,
        _noiseFloorDb = initialNoiseFloorDb ?? _defaultFloorDb,
        _floorKnown = initialNoiseFloorDb != null,
        requiredSilenceMs = timing.incompleteSilenceMs;

  static const double _defaultFloorDb = -55;
  static const double _silenceDb = -90;

  static const double defaultStartMarginDb = 11;

  /// Speech must be this far above the noise floor. Raised while Luna is
  /// speaking, so leftover echo is not mistaken for the user.
  double startMarginDb;

  /// Speech must also reach this level, e.g. that of Luna's own echo.
  /// Compared with the loudest of the last frames: between syllables even a
  /// loud voice drops for a moment.
  double minSpeechDb = double.negativeInfinity;

  /// Receives that level for every frame, before it is judged.
  void Function(double db)? onFrame;

  static const int _peakMs = 120;
  final List<double> _lastFrames = [];

  /// Below this margin above the floor, audio counts as a pause.
  static const double pauseMarginDb = 6;

  /// Nothing quieter than this is ever speech, however low the floor.
  static const double absoluteSpeechDb = -52;

  TurnTiming _timing;
  final int sampleRate;
  final int frameMs;

  int get _frameBytes => sampleRate * frameMs ~/ 1000 * 2;

  final BytesBuilder _carry = BytesBuilder(copy: true);

  double _noiseFloorDb;
  bool _floorKnown;
  double _calibrationSum = 0;
  int _calibrationFrames = 0;

  int _elapsedMs = 0;
  int _voicedRunMs = 0;
  bool _speaking = false;
  int _silenceMs = 0;
  bool _speculated = false;
  bool _ended = false;
  bool _timedOut = false;
  int? _speechStartMs;
  int _lastVoicedMs = 0;
  int _totalVoicedMs = 0;
  double _level = 0;

  /// While true the turn never ends on a pause (press-and-hold).
  bool hold = false;

  /// Pause that currently ends the turn. Starts at the conservative
  /// [TurnTiming.incompleteSilenceMs]; [setTranscriptCompleteness] lowers it.
  int requiredSilenceMs;

  TurnTiming get timing => _timing;

  set timing(TurnTiming value) {
    _timing = value;
    requiredSilenceMs = value.incompleteSilenceMs;
  }

  /// Background noise level in dBFS, carried over between turns.
  double get noiseFloorDb => _noiseFloorDb;

  /// Smoothed input loudness in 0..1, for visualisation.
  double get level => _level;

  bool get isSpeaking => _speaking;
  bool get hasEnded => _ended;
  int get elapsedMs => _elapsedMs;
  int get silenceMs => _silenceMs;

  /// Where confirmed speech began, in ms from the start of the turn.
  int? get speechStartMs => _speechStartMs;

  /// End of the last voiced frame, in ms from the start of the turn.
  int get lastVoicedMs => _lastVoicedMs;

  /// Voiced audio so far this turn, in ms.
  int get totalVoicedMs => _totalVoicedMs;

  /// Starts a new turn, keeping the learned noise floor.
  void reset() {
    _carry.clear();
    _elapsedMs = 0;
    _voicedRunMs = 0;
    _speaking = false;
    _silenceMs = 0;
    _speculated = false;
    _ended = false;
    _timedOut = false;
    _speechStartMs = null;
    _lastVoicedMs = 0;
    _totalVoicedMs = 0;
    _level = 0;
    hold = false;
    requiredSilenceMs = _timing.incompleteSilenceMs;
    _calibrationSum = 0;
    _calibrationFrames = 0;
  }

  /// Forgets the speech detected so far (it turned out to be noise) and keeps
  /// listening as if the turn had just begun.
  void discardSpeech() {
    _voicedRunMs = 0;
    _speaking = false;
    _silenceMs = 0;
    _speculated = false;
    _ended = false;
    _speechStartMs = null;
    requiredSilenceMs = _timing.incompleteSilenceMs;
  }

  /// Applies what the speculative transcript says about the turn: a finished
  /// sentence ends after a short pause, an unfinished one waits longer.
  void setTranscriptCompleteness({required bool complete}) {
    requiredSilenceMs =
        complete ? _timing.completeSilenceMs : _timing.incompleteSilenceMs;
  }

  /// Processes little-endian PCM16 mono audio and returns the signals fired.
  List<TurnSignal> addPcm(Uint8List bytes) {
    final signals = <TurnSignal>[];
    _carry.add(bytes);
    if (_carry.length < _frameBytes) return signals;

    final data = _carry.takeBytes();
    final usable = data.length - data.length % _frameBytes;
    final view = ByteData.sublistView(data);
    for (var offset = 0; offset < usable; offset += _frameBytes) {
      _processFrame(_frameDb(view, offset), signals);
    }
    if (usable < data.length) {
      _carry.add(Uint8List.sublistView(data, usable));
    }
    return signals;
  }

  double _frameDb(ByteData view, int offset) {
    var sum = 0.0;
    final samples = _frameBytes ~/ 2;
    for (var i = 0; i < samples; i++) {
      final s = view.getInt16(offset + i * 2, Endian.little) / 32768.0;
      sum += s * s;
    }
    final rms = math.sqrt(sum / samples);
    if (rms <= 1e-5) return _silenceDb;
    return 20 * math.log(rms) / math.ln10;
  }

  void _processFrame(double db, List<TurnSignal> signals) {
    _elapsedMs += frameMs;
    _lastFrames.add(db);
    if (_lastFrames.length > _peakMs ~/ frameMs) _lastFrames.removeAt(0);
    final peakDb = _lastFrames.reduce(math.max);
    onFrame?.call(peakDb);

    if (_elapsedMs <= _timing.calibrationMs) {
      _calibrationSum += db;
      _calibrationFrames++;
      if (_elapsedMs + frameMs > _timing.calibrationMs) {
        final measured = _calibrationSum / _calibrationFrames;
        // A remembered floor only moves part of the way: the calibration
        // window may have caught the earcon or the start of a word.
        _noiseFloorDb = _floorKnown
            ? math.min(_noiseFloorDb, measured) * 0.5 + measured * 0.5
            : measured;
        _noiseFloorDb = _noiseFloorDb.clamp(-85.0, -25.0);
        _floorKnown = true;
      }
      _updateLevel(db);
      return;
    }

    final loud =
        db > math.max(_noiseFloorDb + startMarginDb, absoluteSpeechDb);
    final voiced = loud && peakDb > minSpeechDb;
    final paused = db < _noiseFloorDb + pauseMarginDb;
    // Echo is no speech, but no background noise either.
    _adaptFloor(db, loud);
    _updateLevel(db);

    if (voiced) {
      _voicedRunMs += frameMs;
      _totalVoicedMs += frameMs;
      _lastVoicedMs = _elapsedMs;
    } else {
      _voicedRunMs = math.max(0, _voicedRunMs - frameMs * 2);
    }

    if (!_speaking) {
      if (_voicedRunMs >= _timing.minSpeechMs) {
        _speaking = true;
        _silenceMs = 0;
        _speechStartMs = math.max(0, _elapsedMs - _voicedRunMs);
        signals.add(TurnSignal.speechStarted);
      } else if (!_timedOut && _elapsedMs >= _timing.noSpeechTimeoutMs) {
        _timedOut = true;
        signals.add(TurnSignal.noSpeech);
      }
    } else if (!_ended) {
      if (voiced) {
        if (_speculated) {
          _speculated = false;
          requiredSilenceMs = _timing.incompleteSilenceMs;
          signals.add(TurnSignal.speechResumed);
        }
        _silenceMs = 0;
      } else if (paused || _silenceMs > 0) {
        _silenceMs += frameMs;
      }

      if (!_speculated && _silenceMs >= _timing.speculateAfterMs) {
        _speculated = true;
        signals.add(TurnSignal.speculate);
      }
      if (!hold && _silenceMs >= requiredSilenceMs) {
        _ended = true;
        signals.add(TurnSignal.endOfTurn);
      }
    }

    if (!_ended && _elapsedMs >= _timing.maxTurnMs) {
      _ended = true;
      signals.add(TurnSignal.maxDuration);
    }
  }

  void _adaptFloor(double db, bool voiced) {
    if (db < _noiseFloorDb) {
      // Quiet moments pull the floor down quickly.
      _noiseFloorDb += (db - _noiseFloorDb) * 0.2;
    } else if (!voiced) {
      _noiseFloorDb += (db - _noiseFloorDb) * 0.03;
    } else {
      // Even "speech" lifts the floor very slowly, so a steady loud noise
      // (fan, engine) cannot keep the detector stuck in speech forever.
      _noiseFloorDb += (db - _noiseFloorDb) * 0.002;
    }
    _noiseFloorDb = _noiseFloorDb.clamp(-85.0, -25.0);
  }

  void _updateLevel(double db) {
    final target =
        ((db - (_noiseFloorDb + 3)) / 36).clamp(0.0, 1.0).toDouble();
    final k = target > _level ? 0.55 : 0.12;
    _level += (target - _level) * k;
  }
}

/// Words after which a sentence is almost certainly not finished.
const Set<String> _danglingWords = {
  // English
  'and', 'or', 'but', 'so', 'because', 'if', 'then', 'that', 'which', 'who',
  'the', 'a', 'an', 'to', 'of', 'in', 'on', 'at', 'for', 'with', 'from',
  'about', 'like', 'um', 'uh', 'erm', 'hmm', 'my', 'your', 'is', 'are',
  'was', 'when', 'while', 'also', 'maybe', 'than', 'into', 'by',
  // Polish
  'i', 'oraz', 'ale', 'albo', 'lub', 'że', 'bo', 'czy', 'żeby', 'aby',
  'który', 'która', 'które', 'którzy', 'więc', 'w', 'we', 'z', 'ze', 'na',
  'do', 'o', 'od', 'po', 'przez', 'dla', 'jak', 'jeśli', 'jeżeli', 'kiedy',
  'gdy', 'no', 'yyy', 'eee', 'mmm', 'się', 'jest', 'mój', 'moja',
  // German
  'und', 'oder', 'aber', 'weil', 'dass', 'der', 'die', 'das', 'mit', 'für',
  // Spanish / French
  'y', 'pero', 'porque', 'que', 'el', 'la', 'et', 'mais', 'parce', 'le',
};

/// Whether [transcript] reads as a finished thought.
///
/// Used to decide how long to wait after a pause: "Set a timer for" or
/// "Check my calendar and" mean the user is still going.
bool transcriptLooksComplete(String transcript) {
  final text = transcript.trim();
  if (text.isEmpty) return false;
  final last = text[text.length - 1];
  if (const {',', ';', ':', '-', '–', '—', '…'}.contains(last)) return false;
  if (text.endsWith('...')) return false;
  final words = text
      .toLowerCase()
      .replaceAll(RegExp(r'[^\p{L}\p{N}\s]', unicode: true), ' ')
      .split(RegExp(r'\s+'))
      .where((w) => w.isNotEmpty)
      .toList();
  if (words.isEmpty) return false;
  if (_danglingWords.contains(words.last)) return false;
  return true;
}

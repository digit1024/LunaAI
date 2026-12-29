import 'dart:math' as math;

/// How long a speech service takes and how fast its voice speaks. Starts with
/// what Gemini Flash TTS through OpenRouter needed on a phone (62 characters:
/// 1.2 s for 4.6 s of audio; 125 characters: 1.7 to 2.8 s for 7.4 s) and learns
/// from every answer.
class SpeechTiming {
  static const double _baseMs = 600;
  static const double _msPerChar = 14;

  /// Reserve on top of the expected time: network hiccups and the handover.
  static const double _safety = 1.25;
  static const int _marginMs = 500;

  double _slowness = 1;
  double _charsPerSecond = 14.5;

  double get slowness => _slowness;
  double get charsPerSecond => _charsPerSecond;

  /// Expected length of the audio.
  Duration speech(int chars) =>
      Duration(milliseconds: (chars * 1000 / _charsPerSecond).round());

  /// Expected time from the request to the audio.
  Duration synthesis(int chars) => Duration(
      milliseconds: ((_baseMs + _msPerChar * chars) * _slowness).round());

  /// How long before it is needed a text should be requested.
  Duration lead(int chars) =>
      synthesis(chars) * _safety + const Duration(milliseconds: _marginMs);

  /// Longest text whose audio arrives within [left], at most [max].
  int charsWithin(Duration left, int max) {
    final ms = (left.inMilliseconds - _marginMs) / _safety / _slowness;
    return ((ms - _baseMs) / _msPerChar).floor().clamp(0, max);
  }

  void learnSynthesis(int chars, Duration took) {
    if (chars <= 0) return;
    final seen = took.inMilliseconds / (_baseMs + _msPerChar * chars);
    // Quick to become careful, slow to become bold.
    final weight = seen > _slowness ? 0.5 : 0.2;
    _slowness = (_slowness + (seen - _slowness) * weight).clamp(0.3, 6.0);
  }

  void learnSpeech(int chars, Duration audio) {
    if (chars < 20 || audio <= Duration.zero) return;
    final seen = chars * 1000 / audio.inMilliseconds;
    _charsPerSecond =
        (_charsPerSecond + (seen - _charsPerSecond) * 0.3).clamp(6.0, 30.0);
  }

  @override
  String toString() => 'slowness ${_slowness.toStringAsFixed(2)}, '
      '${math.max(0, _charsPerSecond).toStringAsFixed(1)} chars/s';
}

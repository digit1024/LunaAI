import 'dart:async';
import 'dart:math' as math;

import 'package:clock/clock.dart';

import 'sentences.dart';

/// Follows a piece of speech sentence by sentence. The sound tells nothing
/// about where a sentence begins, so that is estimated from the length of the
/// text.
class SpeechProgress {
  SpeechProgress({
    required String text,
    required Duration length,
    required this.onSentence,
    required this.onHeard,
    this.position,
  }) : _sentences = splitSentences(text) {
    // A pause at the end of a sentence takes about as long as this many
    // characters.
    const pause = 5;
    final total =
        _sentences.fold<int>(0, (sum, s) => sum + s.length + pause);
    var chars = 0;
    for (final sentence in _sentences) {
      chars += sentence.length + pause;
      _ends.add(length * (chars / math.max(1, total)));
    }
    if (_sentences.isEmpty) return;
    onSentence(_sentences.first);
    _schedule(Duration.zero);
  }

  /// A sentence begins.
  final void Function(String sentence) onSentence;

  /// A sentence was spoken to its end.
  final void Function(String sentence) onHeard;

  /// Where the player is, if it can tell. It may have been paused.
  final Future<Duration?> Function()? position;

  final List<String> _sentences;
  final List<Duration> _ends = [];
  final Stopwatch _clock = clock.stopwatch()..start();
  int _current = 0;
  Timer? _timer;
  bool _over = false;

  void _schedule(Duration at) {
    // The end of the last sentence is the end of the sound.
    if (_over || _current >= _sentences.length - 1) return;
    final wait = _ends[_current] - at;
    _timer = Timer(wait.isNegative ? Duration.zero : wait, _check);
  }

  Future<void> _check() async {
    Duration? at;
    try {
      at = await position?.call();
    } catch (_) {}
    if (_over) return;
    at ??= _clock.elapsed;
    if (at + const Duration(milliseconds: 60) < _ends[_current]) {
      // Paused or late. Not in a tight loop.
      _timer = Timer(
        Duration(
            milliseconds:
                math.max(100, (_ends[_current] - at).inMilliseconds)),
        _check,
      );
      return;
    }
    _advance();
    _schedule(at);
  }

  void _advance() {
    onHeard(_sentences[_current]);
    _current++;
    if (_current < _sentences.length) onSentence(_sentences[_current]);
  }

  /// Everything was spoken.
  void finish() {
    if (_over) return;
    while (_current < _sentences.length) {
      _advance();
    }
    stop();
  }

  /// The speech was cut off.
  void stop() {
    _over = true;
    _timer?.cancel();
  }
}

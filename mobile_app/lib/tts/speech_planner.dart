import 'dart:async';
import 'dart:math' as math;

import 'package:clock/clock.dart';

import 'sentences.dart';
import 'speech_timing.dart';
import 'tts_audio_sink.dart' show TtsAudioClip;
import 'tts_text_chunker.dart';

class _Sentence {
  _Sentence(this.text);
  final String text;
  bool endsParagraph = false;
}

/// Decides which text goes into the next speech request, and when.
///
/// Every request starts a new breath in the voice, so requests should be few
/// and large; but the audio has to be there before the present one ends. Text
/// is therefore kept as sentences until the latest moment at which its audio
/// still arrives in time, and leaves in one piece. While Luna says nothing, a
/// piece leaves as soon as there is something worth saying.
///
/// At most one piece is requested ahead of the one that is next to be heard:
/// what is thrown away after an interruption costs money too.
class SpeechPlanner {
  SpeechPlanner({
    required this.timing,
    required int maxChars,
    required this.release,
    required this.onDone,
    this.log,
  })  : _max = math.max(1, maxChars),
        _openerMax =
            math.max(1, math.min(maxChars, kDefaultTtsFirstChunkLength));

  final SpeechTiming timing;

  /// Hands over a piece to be requested right away.
  final void Function(String piece) release;

  /// No more pieces will come.
  final void Function() onDone;

  final void Function(String message)? log;

  final int _max;
  final int _openerMax;

  /// An opener below this takes the next sentence along: "Jasne!" alone sounds
  /// cut off, and is over before anything else can be ready.
  static const int minOpenerChars = 40;

  /// How long a short opener waits for that sentence.
  static const Duration openerPatience = Duration(milliseconds: 500);

  /// When there is no time left, a piece is at least this long if the text is
  /// there. Its audio (about 5 s) covers the next request.
  static const int _minLateChars = 80;

  /// An opener that had to leave this short is followed before it is heard;
  /// [TtsPlaybackPipeline] lets the second request pass at the same moment.
  static const int _shortOpenerChars = 60;
  static const Duration _headStart = Duration(milliseconds: 600);

  final List<_Sentence> _pending = [];
  int _pendingChars = 0;
  bool _closed = false;
  bool _done = false;
  Timer? _timer;

  int _released = 0;
  int _waiting = 0; // requested, no answer yet
  bool _failed = false; // nothing speaks in place of the last piece yet
  int _heldBy = 0; // failed parts that are being repaired
  int _lastChars = 0;
  Duration? _lastReleasedAt;
  Duration? _openerSince;
  final Map<TtsAudioClip, Duration> _buffered = Map.identity();
  Duration _audioEnds = Duration.zero;
  final Stopwatch _clock = clock.stopwatch()..start();

  // Events.

  /// More text. A line break marks the end of a paragraph.
  void add(String text) {
    if (_closed || _done) return;
    final paragraphs = text.split('\n');
    for (var p = 0; p < paragraphs.length; p++) {
      if (p > 0 && _pending.isNotEmpty) _pending.last.endsParagraph = true;
      for (final sentence in splitSentences(paragraphs[p])) {
        for (final part in chunkTextForTts(sentence, maxLen: _max)) {
          _pending.add(_Sentence(part));
          _pendingChars += part.length + 1;
        }
      }
    }
    _decide();
  }

  void close() {
    if (_closed || _done) return;
    _closed = true;
    _decide();
  }

  /// The request for a piece is over, with or without audio.
  void onAnswered(bool ok) {
    _waiting--;
    _failed = !ok;
    _decide();
  }

  void onAudioReady(TtsAudioClip clip, Duration length) =>
      _buffered[clip] = length;

  /// A buffered clip will not be played.
  void onClipLost(TtsAudioClip clip) => _buffered.remove(clip);

  void onClipStarted(TtsAudioClip clip, Duration length) {
    _buffered.remove(clip);
    onSpeechStarted(length);
  }

  /// Something else speaks, e.g. the phone's own voice.
  void onSpeechStarted(Duration length) {
    _failed = false;
    _audioEnds = _clock.elapsed + length;
    _decide();
  }

  void onSpeechEnded() {
    _audioEnds = _clock.elapsed;
    _decide();
  }

  /// A part failed and is asked for again in smaller ones ([busy]), or that is
  /// over. Nothing else is requested meanwhile.
  void onRepair({required bool busy}) {
    _heldBy += busy ? 1 : -1;
    _failed = false;
    _decide();
  }

  /// Nothing could speak a part.
  void onSkipped() {
    _failed = false;
    _decide();
  }

  void dispose() {
    _done = true;
    _timer?.cancel();
    _pending.clear();
  }

  // Decision.

  /// Audio that is still to be heard before silence.
  Duration get timeLeft {
    final playing = _audioEnds - _clock.elapsed;
    return _buffered.values
        .fold(playing.isNegative ? Duration.zero : playing, (a, b) => a + b);
  }

  void _decide() {
    if (_done) return;
    _timer?.cancel();
    if (_pending.isEmpty) {
      if (_closed) {
        _done = true;
        onDone();
      }
      return;
    }
    if (_failed || _heldBy > 0 || _buffered.isNotEmpty) return;

    var left = timeLeft;
    if (_waiting > 0) {
      // Only a short opener is followed before its audio is there.
      if (_released != 1 || _lastChars >= _shortOpenerChars) return;
      final since = _clock.elapsed - _lastReleasedAt!;
      if (since < _headStart) return _checkIn(_headStart - since);
      final rest = timing.synthesis(_lastChars) - since;
      left = timing.speech(_lastChars) +
          (rest.isNegative ? Duration.zero : rest);
    } else if (left <= Duration.zero) {
      return _open();
    }

    final fits = timing.charsWithin(left, _max);
    final everything = _pendingChars - 1;
    if (!_closed && everything < fits) {
      // More text may come; the latest moment for what is there.
      return _checkIn(left - timing.lead(everything));
    }
    _send(math.max(fits, _minLateChars), left);
  }

  /// Nothing is audible or on its way.
  void _open() {
    if (!_closed && _pendingChars - 1 < minOpenerChars) {
      final since = _openerSince ??= _clock.elapsed;
      final waited = _clock.elapsed - since;
      if (waited < openerPatience) return _checkIn(openerPatience - waited);
    }
    if (_pending.first.text.length > _openerMax) {
      final long = _pending.removeAt(0);
      final parts = chunkTextForTts(long.text,
          maxLen: _max, firstMaxLen: _openerMax);
      _pending.insertAll(0, [
        for (final part in parts) _Sentence(part),
      ]);
      _pending[parts.length - 1].endsParagraph = long.endsParagraph;
    }
    // As little as makes a good start.
    var count = 0, chars = 0;
    while (count < _pending.length && chars < minOpenerChars) {
      final next = chars + _pending[count].text.length + (count > 0 ? 1 : 0);
      if (count > 0 && next > _openerMax) break;
      chars = next;
      count++;
    }
    _take(count, chars, Duration.zero);
  }

  /// Sends whole sentences of together at most [budget] characters, or one.
  void _send(int budget, Duration left) {
    final limit = math.min(budget, _max);
    var count = 0, chars = 0;
    var paragraphCount = 0, paragraphChars = 0;
    while (count < _pending.length) {
      final next = chars + _pending[count].text.length + (count > 0 ? 1 : 0);
      if (count > 0 && next > limit) break;
      chars = next;
      count++;
      if (_pending[count - 1].endsParagraph) {
        paragraphCount = count;
        paragraphChars = chars;
      }
    }
    if (count < _pending.length) {
      final rest = _pendingChars - chars - 1;
      if (paragraphChars >= chars * 0.7) {
        count = paragraphCount;
        chars = paragraphChars;
      } else if (_closed && rest < minOpenerChars && count > 1) {
        // Not a lonely last word.
        count--;
        chars -= _pending[count].text.length + 1;
      }
    }
    _take(count, chars, left);
  }

  void _take(int count, int chars, Duration left) {
    final piece = _pending.take(count).map((s) => s.text).join(' ');
    _pending.removeRange(0, count);
    _pendingChars -= piece.length + 1;
    _openerSince = null;
    _released++;
    _waiting++;
    _lastChars = piece.length;
    _lastReleasedAt = _clock.elapsed;
    log?.call('piece ${_released - 1}: ${piece.length} chars in $count '
        'sentences, ${math.max(0, _pendingChars - 1)} chars wait'
        '${_closed ? ', text complete' : ''}, audio left '
        '${left.inMilliseconds}ms, expected '
        '${timing.synthesis(piece.length).inMilliseconds}ms, $timing');
    release(piece);
    _decide();
  }

  void _checkIn(Duration after) {
    _timer = Timer(
        after < const Duration(milliseconds: 10)
            ? const Duration(milliseconds: 10)
            : after,
        _decide);
  }
}

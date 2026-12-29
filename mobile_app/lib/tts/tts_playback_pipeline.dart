import 'dart:async';
import 'dart:math' as math;

import 'package:clock/clock.dart';
import 'package:flutter/foundation.dart';

import 'tts_audio_sink.dart';
import 'tts_text_chunker.dart';

/// Produces the audio for one text chunk, or `null` when there is nothing to
/// play for it. Throw [TtsSynthesisFailure] to signal a retryable error.
typedef TtsSynthesizer = Future<TtsAudioClip?> Function(String chunk, int index);

/// Reports a chunk that could not be synthesised after all attempts.
typedef TtsChunkFailureHandler = void Function(int index);

/// A synthesis error, optionally retryable.
class TtsSynthesisFailure implements Exception {
  const TtsSynthesisFailure(
    this.message, {
    this.retryable = false,
    this.retryAfter,
    this.oneAtATime = false,
    this.outOfCredit = false,
  });

  /// Goes to the log: no text, key or address in it.
  final String message;
  final bool retryable;

  /// How long the service asked to wait before the next attempt.
  final Duration? retryAfter;

  /// Refused because of other requests that are running or just ended.
  final bool oneAtATime;

  /// The account can't pay for it.
  final bool outOfCredit;

  @override
  String toString() => 'TtsSynthesisFailure($message, retryable: $retryable)';
}

/// Speaks a part that the chosen voice could not.
abstract class TtsFallbackVoice {
  /// Completes when [text] was spoken. False when nothing was heard.
  /// [onStart] runs when it becomes audible.
  Future<bool> speak(String text, {required void Function() onStart});

  Future<void> stop();
}

/// An append-only list of text chunks consumed by [TtsPlaybackPipeline.runFeed].
///
/// The producer [add]s chunks as they become available and [close]s the feed
/// once no more will come; the pipeline finishes after the last chunk plays.
class TtsChunkFeed {
  final List<String> _chunks = [];
  bool _closed = false;
  Completer<void>? _waiter;
  VoidCallback? _onAdded;

  int get length => _chunks.length;
  bool get isClosed => _closed;
  String operator [](int index) => _chunks[index];

  void add(String chunk) {
    if (_closed) return;
    if (chunk.trim().isEmpty) return;
    _chunks.add(chunk);
    _onAdded?.call();
    _wake();
  }

  void addAll(Iterable<String> chunks) {
    for (final chunk in chunks) {
      add(chunk);
    }
  }

  void close() {
    _closed = true;
    _wake();
  }

  Future<void> _waitForMore() {
    final waiter = _waiter ??= Completer<void>();
    return waiter.future;
  }

  void _wake() {
    final waiter = _waiter;
    _waiter = null;
    if (waiter != null && !waiter.isCompleted) waiter.complete();
  }
}

/// Feeds a [TtsAudioSink] from a [TtsSynthesizer] while keeping synthesis of
/// the next chunks in flight, so playback never waits on the network.
///
/// Chunks play strictly in order. One that gets no audio after all attempts is
/// spoken by the [fallback] voice at its place, or reported to [onChunkFailed].
///
/// One instance serves exactly one [run]; create a new pipeline per utterance.
class TtsPlaybackPipeline {
  TtsPlaybackPipeline({
    required TtsSynthesizer synthesize,
    required TtsAudioSink sink,
    this.prefetchDepth = 2,
    this.maxConcurrent,
    this.protectFirst = false,
    this.maxAttempts = 2,
    this.retryDelay = const Duration(milliseconds: 300),
    this.maxRetryWait = const Duration(seconds: 8),
    this.partTimeout,
    this.fallback,
    this.onFallback,
    this.onFallbackStarted,
    this.onChunkFailed,
    this.splitFailedAbove,
    this.onAnswered,
    this.onRepair,
    this.onClipLost,
    this.log = _defaultLog,
  })  : _synthesize = synthesize,
        _sink = sink;

  /// How many chunks may be synthesising at once, counted from the chunk that
  /// is about to play.
  final int prefetchDepth;

  /// Most requests at the same time. The chunk that has to play next is never
  /// held back.
  final int? maxConcurrent;

  /// Requests the first chunk alone, so that the ones after it can't use up a
  /// rate limit before it has its audio.
  final bool protectFirst;

  /// After an opener shorter than [_shortOpener] the next chunk is needed at
  /// once. It is requested this long after the opener, unless that has failed.
  static const Duration _headStart = Duration(milliseconds: 600);
  static const int _shortOpener = 60;

  /// Total attempts per chunk, including the first one.
  final int maxAttempts;

  /// Wait before the second attempt; doubles for each further one.
  final Duration retryDelay;

  /// A service that asks for a longer wait than this gets no further attempt.
  final Duration maxRetryWait;

  /// Limit for all attempts at one chunk and the waits between them.
  final Duration? partTimeout;

  final TtsFallbackVoice? fallback;

  /// The fallback voice takes over (true) or has ended (false).
  final void Function(bool speaking)? onFallback;

  /// Text that the fallback voice made audible.
  final void Function(String text)? onFallbackStarted;

  final TtsChunkFailureHandler? onChunkFailed;

  /// A chunk longer than this that gets no audio is asked for once more in
  /// parts of about this length, so that a single failure does not leave a long
  /// passage to the fallback voice.
  final int? splitFailedAbove;

  /// All attempts at a chunk are over; false when it got no audio.
  final void Function(int index, bool ok)? onAnswered;

  /// Requests for the parts of a failed chunk begin (true) or are over.
  final void Function(bool busy)? onRepair;

  /// The player did not accept or play a clip.
  final void Function(TtsAudioClip clip)? onClipLost;

  final void Function(String message) log;
  static void _defaultLog(String message) => debugPrint('TTS: $message');

  static final math.Random _random = math.Random();

  final TtsSynthesizer _synthesize;
  final TtsAudioSink _sink;
  final Map<int, Future<TtsAudioClip?>> _inflight = {};
  final Map<TtsAudioClip, int> _indexOf = Map.identity();
  final Completer<void> _cancelSignal = Completer<void>();

  bool _cancelled = false;
  int _position = 0;
  int _active = 0;
  bool _othersMayStart = false;
  bool _firstHadFailure = false;
  bool _oneAtATime = false;
  bool _outOfCredit = false;
  Timer? _headStartTimer;

  bool get isCancelled => _cancelled;

  /// Synthesises and plays every chunk in order, returning once the last one
  /// has finished playing.
  Future<void> run(List<String> chunks) async {
    if (chunks.isEmpty) return;
    final feed = TtsChunkFeed()..addAll(chunks);
    feed.close();
    await runFeed(feed);
  }

  /// Like [run], but chunks may still be appended to [feed] while earlier ones
  /// are playing. Returns once [feed] is closed and everything has played.
  ///
  /// Synthesis of a chunk added while the pipeline waits starts immediately,
  /// so text that arrives in pieces (a streaming reply) plays without the
  /// per-utterance setup gap of separate [run] calls.
  Future<void> runFeed(TtsChunkFeed feed) async {
    _feed = feed;
    _othersMayStart = !protectFirst;
    feed._onAdded = _ensureRequested;
    try {
      while (!_cancelled) {
        while (_position >= feed.length && !feed.isClosed && !_cancelled) {
          await feed._waitForMore();
        }
        if (_cancelled || _position >= feed.length) break;
        _ensureRequested();
        final clip = await _inflight[_position];
        if (_cancelled) break;
        await _play(feed[_position], _position, clip);
        _position++;
      }
      if (!_cancelled) {
        await _sink.drain();
      }
    } finally {
      _headStartTimer?.cancel();
      feed._onAdded = null;
      _feed = null;
      _inflight.clear();
    }
  }

  TtsChunkFeed? _feed;

  Future<void> _play(String chunk, int index, TtsAudioClip? clip) async {
    if (_cancelled) return;
    final split = splitFailedAbove;
    if (clip == null &&
        split != null &&
        chunk.length > split &&
        !_outOfCredit) {
      await _playInParts(chunkTextForTts(chunk, maxLen: split), index);
      return;
    }
    await _playOne(chunk, index, clip);
  }

  Future<void> _playInParts(List<String> parts, int index) async {
    log('part $index: again in ${parts.length} smaller ones');
    onRepair?.call(true);
    var asking = true;
    void asked() {
      if (asking) onRepair?.call(false);
      asking = false;
    }

    try {
      Future<TtsAudioClip?> fetch(int i) async {
        _active++;
        try {
          return await _fetch(parts[i], index, attempts: 2);
        } finally {
          _active--;
          if (i == parts.length - 1) asked();
        }
      }

      var next = fetch(0);
      for (var i = 0; i < parts.length && !_cancelled; i++) {
        final clip = await next;
        if (_cancelled) return;
        // One ahead, so that the voice does not wait after every part.
        if (i + 1 < parts.length) next = fetch(i + 1);
        await _playOne(parts[i], index, clip);
      }
    } finally {
      asked();
      _ensureRequested();
    }
  }

  Future<void> _playOne(String chunk, int index, TtsAudioClip? clip) async {
    if (clip != null) {
      final spoken = clip.text == null ? clip.withText(chunk) : clip;
      try {
        _indexOf[spoken] = index;
        await _sink.add(spoken);
        return;
      } catch (e) {
        log('part $index can not be played: ${e.runtimeType}');
        if (!_cancelled) onClipLost?.call(spoken);
      }
    }
    if (_cancelled) return;
    // Its turn comes after everything that is still playing.
    if (fallback != null) await _sink.drain();
    await _speakInstead(chunk, index);
  }

  /// Speaks a clip that was buffered but failed when its turn came. The sink
  /// waits for this before it goes on.
  Future<void> replaceClip(TtsAudioClip clip) async {
    final text = clip.text;
    final index = _indexOf[clip];
    if (!_cancelled) onClipLost?.call(clip);
    if (text != null && index != null) await _speakInstead(text, index);
  }

  Future<void> _speakInstead(String chunk, int index) async {
    if (_cancelled) return;
    if (await _speakFallback(chunk) || _cancelled) return;
    log('part $index was not spoken');
    onChunkFailed?.call(index);
  }

  /// False when nothing was heard.
  Future<bool> _speakFallback(String chunk) async {
    final voice = fallback;
    if (voice == null || _cancelled) return false;
    onFallback?.call(true);
    try {
      return await voice.speak(chunk, onStart: () {
        if (!_cancelled) onFallbackStarted?.call(chunk);
      });
    } catch (e) {
      log('fallback voice failed: ${e.runtimeType}');
      return false;
    } finally {
      if (!_cancelled) onFallback?.call(false);
    }
  }

  /// Aborts synthesis, stops playback and releases the sink's buffers.
  Future<void> cancel() async {
    if (!_cancelSignal.isCompleted) _cancelSignal.complete();
    _cancelled = true;
    _headStartTimer?.cancel();
    _feed?._wake();
    await Future.wait([
      _sink.stop(),
      if (fallback != null) fallback!.stop(),
    ]);
  }

  void _ensureRequested() {
    final feed = _feed;
    if (feed == null || _cancelled || feed.length == 0) return;
    final last = math.min(_position + prefetchDepth, feed.length - 1);
    for (var i = _position; i <= last; i++) {
      if (_inflight.containsKey(i)) continue;
      if (i > _position) {
        if (!_othersMayStart) break;
        if (_oneAtATime && _active > 0) break;
        if (_active >= (maxConcurrent ?? _active + 1)) break;
      }
      _inflight[i] = _request(feed[i], i);
      if (i == 0 && !_othersMayStart && feed[0].length < _shortOpener) {
        _headStartTimer = Timer(_headStart, () {
          if (!_firstHadFailure) _letOthersStart();
        });
      }
    }
  }

  void _letOthersStart() {
    _headStartTimer?.cancel();
    if (_othersMayStart) return;
    _othersMayStart = true;
    _ensureRequested();
  }

  Future<TtsAudioClip?> _request(String chunk, int index) async {
    _active++;
    TtsAudioClip? clip;
    try {
      return clip = await _fetch(chunk, index);
    } finally {
      _active--;
      if (index == 0) {
        _letOthersStart();
      }
      if (!_cancelled) onAnswered?.call(index, clip != null);
      _ensureRequested();
    }
  }

  Future<TtsAudioClip?> _fetch(String chunk, int index,
      {int? attempts}) async {
    final most = attempts ?? maxAttempts;
    final watch = clock.stopwatch()..start();
    Duration? left() =>
        partTimeout == null ? null : partTimeout! - watch.elapsed;
    var attempt = 0;
    while (true) {
      attempt++;
      if (_cancelled) return null;
      Duration? asked;
      try {
        final result = _synthesize(chunk, index);
        final limit = left();
        return await (limit == null ? result : result.timeout(limit));
      } on TtsSynthesisFailure catch (failure) {
        log('part $index attempt $attempt: ${failure.message}');
        if (failure.oneAtATime) _oneAtATime = true;
        if (failure.outOfCredit) _outOfCredit = true;
        if (!failure.retryable) return null;
        asked = failure.retryAfter;
      } catch (e) {
        // Not the message: it can hold the address.
        log('part $index attempt $attempt: ${e.runtimeType}');
      }
      if (index == 0) _firstHadFailure = true;
      if (_cancelled || attempt >= most) return null;

      var wait = retryDelay * math.pow(2, attempt - 1).toInt();
      // So that several requests don't come back at the same moment.
      wait += wait * (_random.nextDouble() * 0.3);
      if (asked != null && asked > wait) wait = asked;
      final limit = left();
      if (wait > maxRetryWait || (limit != null && wait >= limit)) {
        log('part $index: no time for another attempt');
        return null;
      }
      await Future.any([Future<void>.delayed(wait), _cancelSignal.future]);
    }
  }
}

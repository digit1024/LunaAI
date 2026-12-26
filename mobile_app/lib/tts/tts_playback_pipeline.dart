import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';

import 'tts_audio_sink.dart';

/// Produces the audio for one text chunk, or `null` when there is nothing to
/// play for it. Throw [TtsSynthesisFailure] to signal a retryable error.
typedef TtsSynthesizer = Future<TtsAudioClip?> Function(String chunk, int index);

/// Reports a chunk that could not be synthesised after all attempts.
typedef TtsChunkFailureHandler = void Function(int index);

/// A synthesis error, optionally retryable.
class TtsSynthesisFailure implements Exception {
  const TtsSynthesisFailure(this.message, {this.retryable = false});

  final String message;
  final bool retryable;

  @override
  String toString() => 'TtsSynthesisFailure($message, retryable: $retryable)';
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
/// One instance serves exactly one [run]; create a new pipeline per utterance.
class TtsPlaybackPipeline {
  TtsPlaybackPipeline({
    required TtsSynthesizer synthesize,
    required TtsAudioSink sink,
    this.prefetchDepth = 2,
    this.maxAttempts = 2,
    this.retryDelay = const Duration(milliseconds: 300),
    this.onChunkFailed,
  })  : _synthesize = synthesize,
        _sink = sink;

  /// How many chunks may be synthesising at once, counted from the chunk that
  /// is about to play.
  final int prefetchDepth;

  /// Total attempts per chunk, including the first one.
  final int maxAttempts;

  final Duration retryDelay;

  final TtsChunkFailureHandler? onChunkFailed;

  final TtsSynthesizer _synthesize;
  final TtsAudioSink _sink;
  final Map<int, Future<TtsAudioClip?>> _inflight = {};

  bool _cancelled = false;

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
    var position = 0;
    feed._onAdded = () => _ensureRequested(feed, position);
    try {
      while (!_cancelled) {
        while (position >= feed.length && !feed.isClosed && !_cancelled) {
          await feed._waitForMore();
        }
        if (_cancelled || position >= feed.length) break;
        _ensureRequested(feed, position);
        final clip = await _inflight[position];
        if (_cancelled) break;
        if (clip == null) {
          onChunkFailed?.call(position);
        } else {
          await _sink.add(clip.text == null ? clip.withText(feed[position]) : clip);
        }
        position++;
      }
      if (!_cancelled) {
        await _sink.drain();
      }
    } finally {
      feed._onAdded = null;
      _feed = null;
      _inflight.clear();
    }
  }

  TtsChunkFeed? _feed;

  /// Aborts synthesis, stops playback and releases the sink's buffers.
  Future<void> cancel() async {
    _cancelled = true;
    _feed?._wake();
    await _sink.stop();
  }

  void _ensureRequested(TtsChunkFeed feed, int from) {
    if (_cancelled || feed.length == 0) return;
    final last = math.min(from + prefetchDepth, feed.length - 1);
    for (var i = from; i <= last; i++) {
      final chunk = feed[i];
      _inflight.putIfAbsent(i, () => _fetch(chunk, i));
    }
  }

  Future<TtsAudioClip?> _fetch(String chunk, int index) async {
    var attempt = 0;
    while (true) {
      attempt++;
      if (_cancelled) return null;
      try {
        return await _synthesize(chunk, index);
      } on TtsSynthesisFailure catch (failure) {
        debugPrint('TTS: chunk $index attempt $attempt: ${failure.message}');
        if (!failure.retryable) return null;
      } catch (e) {
        debugPrint('TTS: chunk $index attempt $attempt failed: $e');
      }
      if (_cancelled || attempt >= maxAttempts) return null;
      await Future<void>.delayed(retryDelay);
    }
  }
}

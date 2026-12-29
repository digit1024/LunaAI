import 'dart:async';

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter/foundation.dart';

/// A single synthesised piece of audio, ready for playback.
class TtsAudioClip {
  const TtsAudioClip(this.bytes, this.extension, {this.text});

  final Uint8List bytes;

  /// File extension without a dot, e.g. `wav` or `mp3`.
  final String extension;

  /// The text this clip speaks, when known.
  final String? text;

  TtsAudioClip withText(String value) =>
      TtsAudioClip(bytes, extension, text: value);

  /// Length of the sound, if the format tells it easily.
  Duration? get length {
    if (extension.toLowerCase() != 'wav' || bytes.length <= 44) return null;
    // The size in the header is missing when the service streams its answer.
    final bytesPerSecond =
        ByteData.sublistView(bytes).getUint32(28, Endian.little);
    if (bytesPerSecond < 8000 || bytesPerSecond > 800000) return null;
    return Duration(
        milliseconds: (bytes.length - 44) * 1000 ~/ bytesPerSecond);
  }

  String? get mimeType => switch (extension.toLowerCase()) {
        'wav' => 'audio/wav',
        'mp3' => 'audio/mpeg',
        'ogg' => 'audio/ogg',
        'aac' => 'audio/aac',
        'm4a' => 'audio/mp4',
        _ => null,
      };
}

/// Plays a sequence of [TtsAudioClip]s back-to-back.
///
/// A sink instance represents one playback session: after [stop] or [dispose]
/// it must not receive further clips.
abstract class TtsAudioSink {
  /// Buffers [clip] and plays it once every previously added clip has finished.
  ///
  /// Returns as soon as the clip is buffered — it does not wait for the audio
  /// itself. Implementations apply backpressure when their buffers are full.
  /// Throws [TtsPlaybackFailure] when the clip can't be buffered.
  Future<void> add(TtsAudioClip clip);

  /// Completes when every clip passed to [add] has finished playing.
  Future<void> drain();

  /// Stops playback immediately. Pending [drain] futures complete.
  Future<void> stop();

  /// Releases the underlying players.
  Future<void> dispose();
}

/// A clip that no player accepted, thrown by [TtsAudioSink.add].
class TtsPlaybackFailure implements Exception {
  const TtsPlaybackFailure(this.cause);
  final Object cause;

  @override
  String toString() => 'TtsPlaybackFailure(${cause.runtimeType})';
}

typedef AudioPlayerFactory = AudioPlayer Function(String playerId);

AudioPlayer _defaultPlayerFactory(String playerId) =>
    AudioPlayer(playerId: playerId);

int _nextPlayerSuffix = 0;

/// Double-buffered [TtsAudioSink].
///
/// Two players alternate: while one is audible the other already has its
/// source set and is prepared, so handing over costs a single `resume()`
/// instead of a network round-trip plus a full media prepare.
class GaplessAudioSink implements TtsAudioSink {
  GaplessAudioSink({
    AudioPlayerFactory playerFactory = _defaultPlayerFactory,
    this.fallbackDuration = const Duration(seconds: 120),
    this.watchdogGrace = const Duration(seconds: 15),
    this.loadTimeout = const Duration(seconds: 3),
    this.audioContext,
    this.onClipStarted,
    this.onClipFinished,
    this.onUnplayable,
  })  : _playerFactory = playerFactory,
        _idSuffix = _nextPlayerSuffix++;

  /// Applied to every player, e.g. call audio for echo cancellation.
  final AudioContext? audioContext;

  /// Called when a clip becomes audible.
  final void Function(TtsAudioClip clip)? onClipStarted;

  /// Called when a clip was played to its end.
  final void Function(TtsAudioClip clip)? onClipFinished;

  /// Called when a buffered clip fails to play. The next clip waits for it.
  final Future<void> Function(TtsAudioClip clip)? onUnplayable;

  /// Longest time for a player to prepare a clip, which is in memory.
  final Duration loadTimeout;

  double _volume = 1.0;

  /// Sets the playback volume (0..1) of the current and all later clips.
  Future<void> setVolume(double volume) async {
    _volume = volume.clamp(0.0, 1.0);
    for (final slot in _slots) {
      try {
        await slot.player?.setVolume(_volume);
      } catch (_) {}
    }
  }

  /// Length of the clip that is playing, as the player reports it.
  Duration? get playingLength => _playing?.duration;

  /// Where in that clip the player is, or null when it can't tell.
  Future<Duration?> playingPosition() async =>
      await _playing?.player?.getCurrentPosition();

  /// Assumed clip length when the player cannot report one, used only to bound
  /// a stuck playback.
  final Duration fallbackDuration;

  /// Extra time allowed on top of a clip's duration before playback is
  /// considered stuck and the sink moves on.
  final Duration watchdogGrace;

  final AudioPlayerFactory _playerFactory;
  final int _idSuffix;
  final List<_Slot> _slots = [];
  final List<Completer<void>> _idleWaiters = [];
  final Set<Completer<void>> _pending = {};

  _Slot? _playing;
  bool _stopped = false;
  bool _disposed = false;
  bool _disposeStarted = false;

  /// When the previous clip stopped sounding, used to report the handover gap.
  DateTime? _previousEndAt;

  static const int _slotCount = 2;

  @override
  Future<void> add(TtsAudioClip clip) async {
    if (_stopped || _disposed || clip.bytes.isEmpty) return;

    final finished = Completer<void>();
    _pending.add(finished);

    final slot = await _acquireIdleSlot();
    if (slot == null) {
      _retire(finished);
      return;
    }

    try {
      try {
        await _load(slot, clip);
      } catch (e) {
        debugPrint('TTS: buffering failed (${e.runtimeType}), new player');
        if (_stopped || _disposed) rethrow;
        await slot.replacePlayer();
        await _load(slot, clip);
      }
    } catch (e) {
      _releaseSlot(slot);
      _retire(finished);
      if (_stopped || _disposed) return;
      throw TtsPlaybackFailure(e);
    }

    if (!slot.isReady || _stopped || _disposed) {
      _releaseSlot(slot);
      _retire(finished);
      return;
    }

    slot.pending = finished;
    if (_playing == null) {
      await _start(slot);
    }
  }

  Future<void> _load(_Slot slot, TtsAudioClip clip) => slot
      .load(clip, volume: _volume, audioContext: audioContext)
      .timeout(loadTimeout);

  @override
  Future<void> drain() async {
    while (_pending.isNotEmpty) {
      await _pending.first.future;
    }
  }

  @override
  Future<void> stop() async {
    _stopped = true;
    _playing = null;
    for (final slot in _slots) {
      slot.invalidate();
    }
    for (final slot in _slots) {
      try {
        await slot.player?.stop();
      } catch (_) {}
    }
    for (final completer in List<Completer<void>>.of(_pending)) {
      _retire(completer);
    }
    _notifyIdle();
  }

  @override
  Future<void> dispose() async {
    if (_disposeStarted) return;
    _disposeStarted = true;
    await stop();
    _disposed = true;
    for (final slot in _slots) {
      await slot.dispose();
    }
    _slots.clear();
  }

  Future<_Slot?> _acquireIdleSlot() async {
    while (!_stopped && !_disposed) {
      for (final slot in _slots) {
        if (slot.isIdle) return slot;
      }
      if (_slots.length < _slotCount) {
        final slot = _Slot(
          playerId: 'luna_tts_${_idSuffix}_${_slots.length}',
          factory: _playerFactory,
        );
        _slots.add(slot);
        return slot;
      }
      final waiter = Completer<void>();
      _idleWaiters.add(waiter);
      await waiter.future;
    }
    return null;
  }

  Future<void> _start(_Slot slot) async {
    final previousEnd = _previousEndAt;
    _previousEndAt = null;
    if (previousEnd != null) {
      // The audible silence between two chunks of one message.
      debugPrint('TTS: chunk handover gap '
          '${DateTime.now().difference(previousEnd).inMilliseconds}ms');
    }
    final token = slot.beginPlayback();
    _playing = slot;
    final clip = slot.clip;
    var reported = false;
    void audible() {
      if (reported || slot.playToken != token) return;
      reported = true;
      if (clip != null) onClipStarted?.call(clip);
    }

    // Subscribe before resuming so a very short clip cannot complete first.
    slot.completionSubscription = slot.events.listen(
      (_) {
        audible();
        _onSlotDone(slot, token);
      },
      onError: (Object e) => _onPlaybackError(slot, token, e),
    );
    slot.armWatchdog(_watchdogFor(slot), () => _onSlotDone(slot, token));
    try {
      await slot.player?.resume();
      audible();
    } catch (e) {
      await _onPlaybackError(slot, token, e);
    }
  }

  Future<void> _onPlaybackError(_Slot slot, int token, Object error) async {
    if (slot.playToken != token || slot.failed) return;
    slot.failed = true;
    slot.cancelWatchdog();
    debugPrint('TTS: playback failed (${error.runtimeType})');
    final clip = slot.clip;
    if (clip != null) await onUnplayable?.call(clip);
    _onSlotDone(slot, token);
  }

  Duration _watchdogFor(_Slot slot) {
    final reported = slot.duration;
    final base = (reported == null || reported <= Duration.zero)
        ? fallbackDuration
        : reported;
    return base + watchdogGrace;
  }

  void _onSlotDone(_Slot slot, int token) {
    if (slot.playToken != token || slot.state != _SlotState.playing) return;
    slot.cancelWatchdog();
    _previousEndAt = DateTime.now();
    if (_playing == slot) _playing = null;
    final pending = slot.pending;
    final clip = slot.clip;
    final played = !slot.failed;
    _releaseSlot(slot);
    if (clip != null && played) onClipFinished?.call(clip);
    _retire(pending);
    _notifyIdle();

    final next = _slots.firstWhere(
      (candidate) => candidate.state == _SlotState.ready,
      orElse: () => slot,
    );
    if (next != slot && !_stopped && !_disposed) {
      unawaited(_start(next));
    }
  }

  void _releaseSlot(_Slot slot) {
    slot.invalidate();
    _notifyIdle();
  }

  void _retire(Completer<void>? completer) {
    if (completer == null) return;
    _pending.remove(completer);
    if (!completer.isCompleted) completer.complete();
  }

  void _notifyIdle() {
    final waiters = List<Completer<void>>.of(_idleWaiters);
    _idleWaiters.clear();
    for (final waiter in waiters) {
      if (!waiter.isCompleted) waiter.complete();
    }
  }
}

enum _SlotState { idle, loading, ready, playing }

class _Slot {
  _Slot({required String playerId, required AudioPlayerFactory factory})
      : _playerId = playerId,
        _factory = factory;

  final String _playerId;
  final AudioPlayerFactory _factory;

  AudioPlayer? _player;
  StreamSubscription<void>? _completionSubscription;
  StreamSubscription<String>? _logSubscription;
  Timer? _watchdog;

  _SlotState state = _SlotState.idle;
  Completer<void>? pending;
  Duration? duration;
  TtsAudioClip? clip;
  int playToken = 0;

  /// Playback of the current clip failed.
  bool failed = false;
  bool _contextApplied = false;

  bool get isIdle => state == _SlotState.idle;

  bool get isReady => state == _SlotState.ready;

  AudioPlayer? get player => _player;

  Stream<void> get events =>
      _player?.onPlayerComplete ?? const Stream<void>.empty();

  set completionSubscription(StreamSubscription<void>? subscription) {
    _completionSubscription = subscription;
  }

  AudioPlayer _ensurePlayer() {
    final existing = _player;
    if (existing != null) return existing;
    final player = _factory(_playerId);
    _player = player;
    _logSubscription = player.onLog.listen(
      (message) => debugPrint('TTS[$_playerId]: $message'),
      onError: (Object _) {}, // reported by whoever loads or plays
    );
    return player;
  }

  Future<void> load(
    TtsAudioClip clip, {
    double volume = 1.0,
    AudioContext? audioContext,
  }) async {
    final token = playToken;
    state = _SlotState.loading;
    duration = null;
    this.clip = clip;
    final player = _ensurePlayer();
    if (audioContext != null && !_contextApplied) {
      _contextApplied = true;
      try {
        await player.setAudioContext(audioContext);
      } catch (e) {
        debugPrint('TTS: audio context not applied: $e');
      }
    }
    await player.setVolume(volume);
    // The player reports a clip it can't read as an event and goes on waiting.
    final failed = Completer<void>();
    final errors = player.eventStream.listen((_) {}, onError: (Object e) {
      if (!failed.isCompleted) failed.completeError(e);
    });
    final ready =
        player.setSourceBytes(clip.bytes, mimeType: clip.mimeType);
    try {
      await Future.any([ready, failed.future]);
    } finally {
      unawaited(errors.cancel());
    }
    final reported = await player.getDuration();
    // The slot may have been invalidated (stop/dispose) while preparing.
    if (playToken != token) return;
    duration = reported;
    state = _SlotState.ready;
  }

  int beginPlayback() {
    failed = false;
    state = _SlotState.playing;
    return ++playToken;
  }

  /// Marks the slot free and invalidates any in-flight completion callback.
  void invalidate() {
    cancelWatchdog();
    state = _SlotState.idle;
    duration = null;
    clip = null;
    pending = null;
    playToken++;
    final subscription = _completionSubscription;
    _completionSubscription = null;
    if (subscription != null) unawaited(subscription.cancel());
  }

  /// Starts over with a new player after an error.
  Future<void> replacePlayer() async {
    final old = _player;
    _player = null;
    _contextApplied = false;
    unawaited(_logSubscription?.cancel());
    _logSubscription = null;
    try {
      await old?.dispose().timeout(const Duration(seconds: 1));
    } catch (_) {}
  }

  void armWatchdog(Duration timeout, void Function() onTimeout) {
    cancelWatchdog();
    _watchdog = Timer(timeout, () {
      debugPrint('TTS: playback watchdog fired after ${timeout.inMilliseconds}ms');
      onTimeout();
    });
  }

  void cancelWatchdog() {
    _watchdog?.cancel();
    _watchdog = null;
  }

  Future<void> dispose() async {
    invalidate();
    await _logSubscription?.cancel();
    _logSubscription = null;
    try {
      await _player?.dispose();
    } catch (_) {}
    _player = null;
  }
}

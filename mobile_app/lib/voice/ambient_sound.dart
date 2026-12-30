import 'dart:async';
import 'dart:math' as math;

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter/foundation.dart';

import 'audio_chunker.dart';
import 'voice_audio_route.dart';

/// Keeps the working sound from being taken for the user again and again, e.g.
/// when it leaks from headphones into the microphone. The first mistake teaches
/// the [BargeInGate]; from the second on the sound gets quieter, for the rest
/// of the voice session.
class AmbientLimit {
  static const double _step = 0.15;
  static const double _lowest = 0.25;

  double _limit = 1;
  int _mistakes = 0;

  double apply(double loudness) => math.min(loudness, _limit);

  /// The sound at [loudness] was mistaken for the user.
  void mistaken(double loudness) {
    if (++_mistakes < 2) return;
    _limit = math.max(_lowest, apply(loudness) - _step);
  }
}

/// A soft, slowly breathing sound that plays while Luna works and says
/// nothing, so the silence does not feel like a dropped connection.
class AmbientSound {
  AmbientSound({String playerId = 'voice_ambient'}) : _playerId = playerId;

  final String _playerId;
  bool _disposed = false;
  static const int _rate = 24000;
  static const double _breathSeconds = 3.5;

  /// Highest sample, just below clipping. The loudness is set by the player.
  static const double _amplitude = 0.95;

  /// Position of the loudness slider that sounds like the app did before it
  /// had one: an amplitude of 0.5 played at 0.7.
  static const double defaultLoudness = 0.7;

  /// Range of the slider in decibels: equal steps sound equally large. From
  /// about 20 dB below the default, quiet but audible, to 9 dB above it.
  static const double _rangeDb = 29;

  static const Duration _fadeStep = Duration(milliseconds: 40);

  AudioPlayer? _player;
  AudioContext? _context;
  Timer? _fade;
  double _level = 0;
  double _loudness = defaultLoudness;
  bool _on = false;

  bool get isOn => _on;

  /// The volume of the player for a [loudness] of 0 to 1.
  @visibleForTesting
  static double volumeFor(double loudness) =>
      math.pow(10, -_rangeDb * (1 - loudness.clamp(0.0, 1.0)) / 20).toDouble();

  /// Position on the slider, 0 to 1. Also changes a sound that is playing.
  set loudness(double value) {
    if (value == _loudness) return;
    _loudness = value;
    if (_on) _fadeTo(volumeFor(value), const Duration(milliseconds: 120));
  }

  Future<void> init() async {
    final player = AudioPlayer(playerId: _playerId);
    try {
      await player.setReleaseMode(ReleaseMode.loop);
      await player.setVolume(0);
      await player.setSourceBytes(synthesize(), mimeType: 'audio/wav');
      if (_disposed) {
        await player.dispose();
      } else {
        _player = player;
      }
    } catch (e) {
      debugPrint('Ambient sound unavailable: $e');
      await player.dispose();
    }
  }

  void start() {
    if (_on) return;
    _on = true;
    final player = _player;
    if (player == null) return;
    unawaited(_guard(_play(player)));
    _fadeTo(volumeFor(_loudness), const Duration(milliseconds: 300));
  }

  Timer? _previewEnd;

  /// Lets the sound be heard for a moment, longer when called again.
  void preview() {
    if (!_on) {
      start();
      // It swells slowly; begin where it is well audible.
      final player = _player;
      if (player != null) {
        unawaited(_guard(player.seek(const Duration(milliseconds: 1100))));
      }
    }
    _previewEnd?.cancel();
    _previewEnd = Timer(previewLength, stop);
  }

  static const Duration previewLength = Duration(milliseconds: 2500);

  Future<void> _play(AudioPlayer player) async {
    // The voice switches between call and media audio with the route.
    final context = VoiceAudioRoute.effectsContext;
    if (!identical(context, _context)) {
      await player.setAudioContext(context);
      _context = context;
    }
    if (_on) await player.resume();
  }

  void stop() {
    _previewEnd?.cancel();
    if (!_on) return;
    _on = false;
    _fadeTo(0, const Duration(milliseconds: 240));
  }

  void _fadeTo(double target, Duration duration) {
    final player = _player;
    if (player == null) return;
    _fade?.cancel();
    final step = math.max(0.001, (target - _level).abs()) *
        _fadeStep.inMilliseconds /
        duration.inMilliseconds;
    _fade = Timer.periodic(_fadeStep, (timer) {
      _level = target > _level
          ? math.min(target, _level + step)
          : math.max(target, _level - step);
      unawaited(_guard(player.setVolume(_level)));
      if (_level != target) return;
      timer.cancel();
      // Back to the start, where the sound is silent.
      if (target == 0) unawaited(_guard(player.stop()));
    });
  }

  Future<void> _guard(Future<void> op) async {
    try {
      await op;
    } catch (e) {
      debugPrint('Ambient sound: $e');
    }
  }

  Future<void> dispose() async {
    _disposed = true;
    _on = false;
    _previewEnd?.cancel();
    _fade?.cancel();
    final player = _player;
    _player = null;
    if (player != null) await _guard(player.dispose());
  }

  /// Two breaths, each a quiet chord. Both start and end silent, so the loop
  /// has no audible seam.
  @visibleForTesting
  static Uint8List synthesize() {
    const chords = [
      [329.63, 493.88, 659.26],
      [293.66, 440.0, 587.33],
    ];
    final perBreath = (_breathSeconds * _rate).round();
    final data = ByteData(perBreath * chords.length * 2);
    for (var c = 0; c < chords.length; c++) {
      for (var i = 0; i < perBreath; i++) {
        final t = i / _rate;
        final swell = math.sin(math.pi * i / perBreath);
        var tone = 0.0;
        for (final f in chords[c]) {
          // A second, slightly detuned voice makes it shimmer.
          tone += math.sin(2 * math.pi * f * t) +
              math.sin(2 * math.pi * (f + 0.7) * t);
        }
        data.setInt16(
          (c * perBreath + i) * 2,
          (tone / 6 * swell * _amplitude * 32767).round(),
          Endian.little,
        );
      }
    }
    return AudioChunker.pcm16ToWav(data.buffer.asUint8List(),
        sampleRate: _rate);
  }
}

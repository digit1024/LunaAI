import 'dart:async';
import 'dart:math' as math;

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter/foundation.dart';

import 'audio_chunker.dart';
import 'voice_audio_route.dart';

/// A soft, slowly breathing sound that plays while Luna works and says
/// nothing, so the silence does not feel like a dropped connection.
class AmbientSound {
  static const int _rate = 24000;
  static const double _breathSeconds = 3.5;
  static const double _volume = 0.7;
  static const Duration _fadeStep = Duration(milliseconds: 40);

  AudioPlayer? _player;
  AudioContext? _context;
  Timer? _fade;
  double _level = 0;
  bool _on = false;

  bool get isOn => _on;

  /// Plays on the same volume as Luna's voice, [voice]: interface sounds would
  /// be muted while the phone is on vibrate. Never pauses other audio.
  @visibleForTesting
  static AudioContext contextFor(AudioContext? voice) {
    final android = voice?.android ?? const AudioContextAndroid();
    return AudioContext(
      android: AudioContextAndroid(
        audioMode: android.audioMode,
        isSpeakerphoneOn: android.isSpeakerphoneOn,
        contentType: android.contentType,
        usageType: android.usageType,
        audioFocus: AndroidAudioFocus.none,
      ),
      iOS: AudioContextIOS(
        category: voice?.iOS.category ?? AVAudioSessionCategory.playback,
        options: {
          ...?voice?.iOS.options,
          AVAudioSessionOptions.mixWithOthers,
        },
      ),
    );
  }

  Future<void> init() async {
    final player = AudioPlayer(playerId: 'voice_ambient');
    try {
      await player.setReleaseMode(ReleaseMode.loop);
      await player.setVolume(0);
      await player.setSourceBytes(synthesize(), mimeType: 'audio/wav');
      _player = player;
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
    _fadeTo(_volume, const Duration(milliseconds: 300));
  }

  Future<void> _play(AudioPlayer player) async {
    // The voice switches between call and media audio with the route.
    final context = contextFor(VoiceAudioRoute.ttsContext);
    if (context != _context) {
      await player.setAudioContext(context);
      _context = context;
    }
    if (_on) await player.resume();
  }

  void stop() {
    if (!_on) return;
    _on = false;
    _fadeTo(0, const Duration(milliseconds: 240));
  }

  void _fadeTo(double target, Duration duration) {
    final player = _player;
    if (player == null) return;
    _fade?.cancel();
    final step =
        _volume * _fadeStep.inMilliseconds / duration.inMilliseconds;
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
    _on = false;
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
          (tone / 6 * swell * 0.5 * 32767).round(),
          Endian.little,
        );
      }
    }
    return AudioChunker.pcm16ToWav(data.buffer.asUint8List(),
        sampleRate: _rate);
  }
}

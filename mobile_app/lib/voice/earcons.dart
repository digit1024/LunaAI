import 'dart:async';
import 'dart:math' as math;

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter/foundation.dart';

import 'audio_chunker.dart';

/// Short interface sounds for voice mode.
enum Earcon {
  /// The mic is open: your turn.
  listen,

  /// End of your turn was detected; Luna is on it.
  captured,

  /// Quiet heartbeat while Luna works without saying anything.
  working,

  /// A tool call started.
  toolStart,

  /// A tool call finished.
  toolDone,

  /// A tool call failed.
  toolError,

  /// Listening stopped because nobody spoke.
  sleep,

  /// Something went wrong.
  error,
}

/// Rough tool families, each with its own pitch, so you can tell by ear what
/// Luna is doing ("that was a web search") without looking at the screen.
enum ToolFamily { web, files, memory, shell, other }

ToolFamily toolFamilyOf(String? toolName) {
  final name = (toolName ?? '').toLowerCase();
  bool has(List<String> keys) => keys.any(name.contains);
  if (has(['search', 'web', 'fetch', 'browse', 'http', 'url'])) {
    return ToolFamily.web;
  }
  if (has(['memory', 'remember', 'recall', 'note'])) return ToolFamily.memory;
  if (has(['shell', 'exec', 'command', 'bash', 'run'])) return ToolFamily.shell;
  if (has(['file', 'read', 'write', 'edit', 'dir', 'list', 'glob', 'grep'])) {
    return ToolFamily.files;
  }
  return ToolFamily.other;
}

/// What Luna is doing, phrased for the voice screen.
String describeToolActivity(String? toolName) {
  final raw = (toolName ?? '').trim();
  switch (toolFamilyOf(raw)) {
    case ToolFamily.web:
      return 'Searching the web';
    case ToolFamily.memory:
      return 'Checking memory';
    case ToolFamily.shell:
      return 'Running a command';
    case ToolFamily.files:
      return 'Working with files';
    case ToolFamily.other:
      if (raw.isEmpty) return 'Working';
      final pretty = raw
          .replaceAll(RegExp(r'^mcp__'), '')
          .replaceAll(RegExp(r'[_\-.]+'), ' ')
          .trim();
      return 'Using $pretty';
  }
}

/// Synthesises every earcon once at start-up (soft sine tones with a gentle
/// attack and exponential decay) and plays them without taking audio focus,
/// so they never pause speech that is playing.
class EarconPlayer {
  EarconPlayer();

  static const int _rate = 24000;

  final Map<String, Uint8List> _cache = {};
  final List<AudioPlayer> _players = [];
  int _next = 0;
  bool _disposed = false;
  double volume = 1.0;

  static final AudioContext _context = AudioContext(
    android: const AudioContextAndroid(
      contentType: AndroidContentType.sonification,
      usageType: AndroidUsageType.assistanceSonification,
      audioFocus: AndroidAudioFocus.none,
    ),
    iOS: AudioContextIOS(
      category: AVAudioSessionCategory.playback,
      options: const {AVAudioSessionOptions.mixWithOthers},
    ),
  );

  Future<void> init() async {
    for (var i = 0; i < 3; i++) {
      final player = AudioPlayer(playerId: 'voice_earcon_$i');
      await player.setReleaseMode(ReleaseMode.stop);
      try {
        await player.setAudioContext(_context);
      } catch (e) {
        debugPrint('Earcons: audio context not applied: $e');
      }
      _players.add(player);
    }
    // Warm the cache so the first sound has no synthesis delay.
    for (final earcon in Earcon.values) {
      _bytes(earcon, ToolFamily.other);
    }
  }

  Future<void> play(Earcon earcon, {ToolFamily family = ToolFamily.other}) async {
    if (_disposed || _players.isEmpty) return;
    final player = _players[_next];
    _next = (_next + 1) % _players.length;
    try {
      await player.stop();
      await player.setVolume(volume.clamp(0.0, 1.0));
      await player.play(BytesSource(_bytes(earcon, family), mimeType: 'audio/wav'));
    } catch (e) {
      debugPrint('Earcons: play failed: $e');
    }
  }

  Future<void> dispose() async {
    _disposed = true;
    for (final player in _players) {
      try {
        await player.dispose();
      } catch (_) {}
    }
    _players.clear();
  }

  Uint8List _bytes(Earcon earcon, ToolFamily family) {
    final key = '${earcon.name}_${family.name}';
    return _cache.putIfAbsent(key, () => synthesizeEarcon(earcon, family));
  }

  /// Exposed for tests.
  @visibleForTesting
  static Uint8List synthesizeEarcon(Earcon earcon, ToolFamily family) {
    final base = _familyPitch(family);
    final notes = switch (earcon) {
      Earcon.listen => [
          const _Note(0, 784, 0.16, 0.30),
          const _Note(0.075, 1175, 0.22, 0.30),
        ],
      Earcon.captured => [const _Note(0, 1319, 0.10, 0.26, glide: -0.06)],
      Earcon.working => [
          const _Note(0, 220, 0.70, 0.10, attack: 0.25, harmonic: 0.5),
          const _Note(0, 330, 0.70, 0.07, attack: 0.25),
        ],
      Earcon.toolStart => [_Note(0, base, 0.07, 0.16)],
      Earcon.toolDone => [
          _Note(0, base, 0.09, 0.18),
          _Note(0.06, base * 1.5, 0.16, 0.18),
        ],
      Earcon.toolError => [
          _Note(0, base, 0.12, 0.2),
          _Note(0.09, base * 0.84, 0.22, 0.2),
        ],
      Earcon.sleep => [
          const _Note(0, 1175, 0.14, 0.22),
          const _Note(0.09, 784, 0.26, 0.22),
        ],
      Earcon.error => [
          const _Note(0, 233, 0.14, 0.28, harmonic: 0.4),
          const _Note(0.16, 220, 0.22, 0.28, harmonic: 0.4),
        ],
    };
    return _render(notes);
  }

  static double _familyPitch(ToolFamily family) => switch (family) {
        ToolFamily.web => 1047, // C6
        ToolFamily.files => 880, // A5
        ToolFamily.memory => 1319, // E6
        ToolFamily.shell => 784, // G5
        ToolFamily.other => 1175, // D6
      };

  static Uint8List _render(List<_Note> notes) {
    final length = notes
        .map((n) => n.start + n.duration)
        .reduce(math.max);
    final total = (length * _rate).ceil() + (_rate * 0.02).ceil();
    final mix = Float64List(total);
    for (final note in notes) {
      final startSample = (note.start * _rate).round();
      final count = (note.duration * _rate).round();
      final attackSamples = math.max(1, (note.attack * _rate).round());
      var phase = 0.0;
      for (var i = 0; i < count && startSample + i < total; i++) {
        final t = i / _rate;
        final progress = i / count;
        final freq = note.freq * (1 + note.glide * progress);
        phase += 2 * math.pi * freq / _rate;
        final attack = i < attackSamples
            ? math.sin(math.pi / 2 * i / attackSamples)
            : 1.0;
        // Exponential decay that reaches silence exactly at the end.
        final decay = math.exp(-4.5 * t / note.duration) * (1 - progress);
        final tone = math.sin(phase) + note.harmonic * math.sin(2 * phase) * 0.5;
        mix[startSample + i] += tone * attack * decay * note.gain;
      }
    }
    final pcm = Uint8List(total * 2);
    final view = ByteData.sublistView(pcm);
    for (var i = 0; i < total; i++) {
      final s = (mix[i].clamp(-1.0, 1.0) * 32767).round();
      view.setInt16(i * 2, s, Endian.little);
    }
    return AudioChunker.pcm16ToWav(pcm, sampleRate: _rate);
  }
}

class _Note {
  const _Note(
    this.start,
    this.freq,
    this.duration,
    this.gain, {
    this.attack = 0.005,
    this.glide = 0,
    this.harmonic = 0.15,
  });

  final double start;
  final double freq;
  final double duration;
  final double gain;
  final double attack;
  final double glide;
  final double harmonic;
}

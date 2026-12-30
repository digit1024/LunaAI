import 'dart:math' as math;
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/voice/ambient_sound.dart';
import 'package:luna_mobile/voice/barge_in.dart';

import 'barge_in_echo_test.dart' show amplitude, speech;

/// Luna speaks for 5 s, a tool runs for 20 s with the working sound on, she
/// speaks again. As in VoiceConversation, a suspicion stops the sound and
/// lowers her voice, and the sound comes back with the next half second, limited
/// by [AmbientLimit].
///
/// The loudspeaker plays the sound at [loudness]. Her voice, whose syllables
/// have about -17 dBFS, reaches the microphone at [echoDb].
({int suspects, bool confirmed}) simulate(
  BargeInConfig config, {
  required double echoDb,
  required double loudness,
}) {
  final gate = BargeInGate(config: config, initialNoiseFloorDb: -65);
  final wav = ByteData.sublistView(_wav);
  final samples = (wav.lengthInBytes - 44) ~/ 2;
  // From full scale at the loudspeaker to the microphone.
  final path = amplitude(echoDb + 17);
  final random = math.Random(5);
  var voice = 1.0, target = 0.0, level = 0.0, from = 0;
  var suspects = 0;
  var soundOn = false;
  var suspected = false;
  final limit = AmbientLimit();
  var volume = 0.0;
  for (var start = 0; start < 32000; start += 40) {
    final silent = start >= 5000 && start < 25000;
    if (start % 520 == 0 && silent && !suspected && target == 0) {
      if (level == 0) from = start;
      target = volume = AmbientSound.volumeFor(limit.apply(loudness));
    }
    if (!silent) target = 0;
    final pcm = ByteData(40 * 16 * 2);
    for (var i = 0; i < 40 * 16; i++) {
      final at = start + i ~/ 16;
      if (i % 640 == 0) {
        // Fades like AmbientSound.
        final step = volume / (target > 0 ? 7 : 6);
        level = target > level
            ? math.min(target, level + step)
            : math.max(target, level - step);
      }
      var s = amplitude(-65) * (random.nextDouble() * 2 - 1) * 1.7;
      if (!silent) {
        s += amplitude(echoDb) *
            1.4 *
            speech(at, 0) *
            voice *
            math.sin(2 * math.pi * 200 * (start * 16 + i) / 16000);
      }
      final n = (((start - from) * 24 + i * 1.5).round()) % samples;
      s += wav.getInt16(44 + n * 2, Endian.little) / 32768 * level * path;
      pcm.setInt16(i * 2, (s.clamp(-1.0, 1.0) * 32767).round(), Endian.little);
    }
    for (final e in gate.addPcm(pcm.buffer.asUint8List())) {
      switch (e) {
        case BargeInEvent.suspect:
          soundOn = target > 0;
          suspects++;
          suspected = true;
          target = 0;
          voice = 0.2;
        case BargeInEvent.cancel:
          if (soundOn) limit.mistaken(loudness);
          suspected = false;
          voice = 1;
        case BargeInEvent.confirm:
          return (suspects: suspects, confirmed: true);
      }
    }
  }
  return (suspects: suspects, confirmed: false);
}

final _wav = AmbientSound.synthesize();

void main() {
  for (final loudness in [0.0, AmbientSound.defaultLoudness, 0.85, 1.0]) {
    final percent = '${(loudness * 100).round()}%';
    for (final (name, config, echoes) in [
      ('loudspeaker', BargeInConfig.speaker,
          [-60.0, -50.0, -40.0, -30.0, -25.0, -20.0]),
      ('built-in voice', BargeInConfig.speakerNoDuck,
          [-60.0, -50.0, -40.0, -30.0, -25.0, -20.0]),
      // Headphones have next to no way to the microphone.
      ('headphones', BargeInConfig.headset, [-70.0, -60.0, -50.0]),
    ]) {
      test('$name, working sound at $percent: no interruption', () {
        for (final echo in echoes) {
          final r = simulate(config, echoDb: echo, loudness: loudness);
          expect(r.confirmed, isFalse, reason: '$echo dB');
          expect(r.suspects, lessThanOrEqualTo(3), reason: '$echo dB');
        }
      });
    }
  }
}

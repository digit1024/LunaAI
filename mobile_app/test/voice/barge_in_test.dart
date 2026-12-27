import 'dart:math' as math;
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/voice/barge_in.dart';
import 'package:luna_mobile/voice/turn_detector.dart';

Uint8List tone(int ms, {double amplitude = 0.3, double noise = 0.0005}) {
  final samples = 16 * ms;
  final data = ByteData(samples * 2);
  final random = math.Random(ms);
  for (var i = 0; i < samples; i++) {
    final s = amplitude * math.sin(2 * math.pi * 220 * i / 16000) +
        noise * (random.nextDouble() * 2 - 1);
    data.setInt16(i * 2, (s.clamp(-1.0, 1.0) * 32767).round(), Endian.little);
  }
  return data.buffer.asUint8List();
}

Uint8List quiet(int ms) => tone(ms, amplitude: 0);

List<BargeInEvent> feed(BargeInGate gate, Uint8List audio) {
  final events = <BargeInEvent>[];
  for (var i = 0; i < audio.length; i += 2048) {
    events.addAll(gate.addPcm(
      Uint8List.sublistView(audio, i, math.min(i + 2048, audio.length)),
    ));
  }
  return events;
}

void main() {
  group('BargeInGate', () {
    test('sustained speech is suspected, then confirmed', () {
      final gate = BargeInGate(config: BargeInConfig.speaker);
      feed(gate, quiet(1500));
      final events = feed(gate, tone(1300, amplitude: 0.4));
      expect(events, [BargeInEvent.suspect, BargeInEvent.confirm]);
      expect(gate.isConfirmed, isTrue);
      // The detector carries on as the user's turn.
      expect(gate.detector.isSpeaking, isTrue);
      expect(gate.detector.speechStartMs, isNotNull);
      expect(gate.detector.startMarginDb, TurnDetector.defaultStartMarginDb);
    });

    test('a short "mhm" is suspected, then dropped', () {
      final gate = BargeInGate(config: BargeInConfig.speaker);
      feed(gate, quiet(1500));
      final events = [
        ...feed(gate, tone(400, amplitude: 0.4)),
        ...feed(gate, quiet(1500)),
      ];
      expect(events, [BargeInEvent.suspect, BargeInEvent.cancel]);
      expect(gate.isConfirmed, isFalse);
      expect(gate.detector.isSpeaking, isFalse);
    });

    test('steady leftover echo is learned as background, not speech', () {
      final gate = BargeInGate(config: BargeInConfig.speaker);
      final events = feed(gate, tone(4000, amplitude: 0.02, noise: 0.01));
      expect(events, isEmpty);
    });

    test('quieter speech that passes with headphones fails on the speaker',
        () {
      // Echo residue at a moderate level, then a soft voice slightly above.
      Uint8List scene() => Uint8List.fromList([
            ...tone(1500, amplitude: 0, noise: 0.004),
            ...tone(1200, amplitude: 0.02, noise: 0.004),
          ]);
      final headset = BargeInGate(config: BargeInConfig.headset);
      final speaker = BargeInGate(config: BargeInConfig.speakerNoDuck);
      expect(feed(headset, scene()), contains(BargeInEvent.confirm));
      expect(feed(speaker, scene()), isNot(contains(BargeInEvent.confirm)));
    });

    test('ignoreFor masks an earcon', () {
      final gate = BargeInGate(config: BargeInConfig.headset);
      feed(gate, quiet(500));
      gate.ignoreFor(450);
      final events = [
        ...feed(gate, tone(400, amplitude: 0.5)),
        ...feed(gate, quiet(1500)),
      ];
      expect(events, isNot(contains(BargeInEvent.confirm)));
      expect(gate.detector.isSpeaking, isFalse);
    });

    test('ambient sound that stops when suspected is not the user', () {
      for (final config in [
        BargeInConfig.speaker,
        BargeInConfig.speakerNoDuck,
      ]) {
        final gate = BargeInGate(config: config);
        feed(gate, quiet(4500));
        var heard = false;
        for (var ms = 0; ms < 4000 && !heard; ms += 64) {
          heard = feed(gate, tone(64, amplitude: 0.05))
              .contains(BargeInEvent.suspect);
        }
        expect(heard, isTrue);
        final events = [
          ...feed(gate, tone(240, amplitude: 0.05)), // fading out
          ...feed(gate, quiet(2000)),
        ];
        expect(events, [BargeInEvent.cancel]);
      }
    });

    test('nothing happens after confirmation', () {
      final gate = BargeInGate(config: BargeInConfig.headset);
      feed(gate, quiet(500));
      feed(gate, tone(800, amplitude: 0.4));
      expect(gate.isConfirmed, isTrue);
      expect(feed(gate, tone(800, amplitude: 0.4)), isEmpty);
    });
  });
}

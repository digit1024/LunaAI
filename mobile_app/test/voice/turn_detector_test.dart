import 'dart:math' as math;
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/voice/turn_detector.dart';

/// PCM16 at 16 kHz: a sine at [amplitude] (0..1) for [ms] milliseconds,
/// optionally on top of white noise at [noise].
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

/// Feeds [audio] in 64 ms chunks, the size the mic stream delivers.
List<TurnSignal> feed(TurnDetector detector, Uint8List audio) {
  final signals = <TurnSignal>[];
  const chunk = 2048;
  for (var i = 0; i < audio.length; i += chunk) {
    signals.addAll(detector.addPcm(
      Uint8List.sublistView(audio, i, math.min(i + chunk, audio.length)),
    ));
  }
  return signals;
}

void main() {
  group('TurnDetector', () {
    test('detects speech, speculates on a pause, then ends the turn', () {
      final detector = TurnDetector();
      final signals = <TurnSignal>[
        ...feed(detector, quiet(500)),
        ...feed(detector, tone(800)),
      ];
      expect(signals, [TurnSignal.speechStarted]);
      expect(detector.speechStartMs, inInclusiveRange(480, 560));

      signals
        ..clear()
        ..addAll(feed(detector, quiet(600)));
      expect(signals, [TurnSignal.speculate]);

      // Transcript not known yet: the conservative pause applies.
      expect(feed(detector, quiet(1000)), isEmpty);
      expect(feed(detector, quiet(800)), [TurnSignal.endOfTurn]);
    });

    test('a complete transcript ends the turn after a short pause', () {
      final detector = TurnDetector();
      feed(detector, quiet(400));
      feed(detector, tone(600));
      expect(feed(detector, quiet(500)), [TurnSignal.speculate]);
      detector.setTranscriptCompleteness(complete: true);
      expect(feed(detector, quiet(500)), [TurnSignal.endOfTurn]);
    });

    test('resuming speech after speculation invalidates it', () {
      final detector = TurnDetector();
      feed(detector, quiet(400));
      feed(detector, tone(600));
      expect(feed(detector, quiet(500)), [TurnSignal.speculate]);
      detector.setTranscriptCompleteness(complete: true);
      expect(feed(detector, tone(300)), [TurnSignal.speechResumed]);
      expect(detector.requiredSilenceMs, detector.timing.incompleteSilenceMs);
    });

    test('hold keeps the turn open through a long pause', () {
      final detector = TurnDetector()..hold = true;
      feed(detector, quiet(400));
      feed(detector, tone(600));
      final signals = feed(detector, quiet(4000));
      expect(signals, [TurnSignal.speculate]);
      detector.hold = false;
      expect(feed(detector, quiet(100)), [TurnSignal.endOfTurn]);
    });

    test('a short click is not speech', () {
      final detector = TurnDetector();
      feed(detector, quiet(400));
      final signals = [
        ...feed(detector, tone(60, amplitude: 0.8)),
        ...feed(detector, quiet(1500)),
      ];
      expect(signals, isEmpty);
      expect(detector.isSpeaking, isFalse);
    });

    test('steady background noise is learned, speech above it still counts',
        () {
      final detector = TurnDetector();
      // Loud fan: ~-30 dBFS of noise.
      final fan = feed(detector, tone(3000, amplitude: 0, noise: 0.05));
      expect(fan, isEmpty);
      final signals = feed(detector, tone(600, amplitude: 0.5, noise: 0.05));
      expect(signals, [TurnSignal.speechStarted]);
    });

    test('gives up when nobody speaks', () {
      final detector = TurnDetector(
        timing: const TurnTiming(noSpeechTimeoutMs: 2000),
      );
      expect(feed(detector, quiet(2100)), [TurnSignal.noSpeech]);
    });

    test('discardSpeech returns to waiting for speech', () {
      final detector = TurnDetector();
      feed(detector, quiet(400));
      feed(detector, tone(400));
      expect(detector.isSpeaking, isTrue);
      detector.discardSpeech();
      expect(detector.isSpeaking, isFalse);
      expect(feed(detector, quiet(3000)), isEmpty);
    });

    test('level rises with loudness', () {
      final detector = TurnDetector();
      feed(detector, quiet(400));
      final idle = detector.level;
      feed(detector, tone(300, amplitude: 0.5));
      expect(detector.level, greaterThan(idle + 0.3));
    });
  });

  group('transcriptLooksComplete', () {
    test('finished sentences', () {
      expect(transcriptLooksComplete('What is the weather today?'), isTrue);
      expect(transcriptLooksComplete('Turn off the lights'), isTrue);
      expect(transcriptLooksComplete('Jaka jest dziś pogoda'), isTrue);
    });

    test('dangling endings', () {
      expect(transcriptLooksComplete('Check my calendar and'), isFalse);
      expect(transcriptLooksComplete('Set a timer for'), isFalse);
      expect(transcriptLooksComplete('I was thinking, um'), isFalse);
      expect(transcriptLooksComplete('Sprawdź pogodę i'), isFalse);
      expect(transcriptLooksComplete('so the plan is,'), isFalse);
      expect(transcriptLooksComplete('Well...'), isFalse);
      expect(transcriptLooksComplete(''), isFalse);
    });
  });
}

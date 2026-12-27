import 'dart:math' as math;
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/voice/barge_in.dart';

/// Loudness of speech at [ms], 0..1: syllables, with short pauses between
/// words and longer ones between sentences. [seed] gives another voice.
double speech(int ms, int seed) {
  final t = ms + seed * 977;
  if (t % 3100 > 2800) return 0.02;
  if (t % 530 > 460) return 0.05;
  return 0.45 +
      0.55 * math.pow(math.sin(math.pi * (t % 210) / 210), 2).toDouble();
}

double amplitude(double db) => math.pow(10, db / 20).toDouble();

/// Runs a reply of [ms] on the loudspeaker. Luna's leftover echo reaches the
/// mic at [echoDb]; from [userFrom] to [userTo] the user talks at [userDb].
/// Like the app, it lowers Luna's voice when the gate suspects something, and
/// the change takes [latencyMs] to be heard.
({List<BargeInEvent> events, int? confirmedAt}) simulate(
  BargeInGate gate, {
  required double echoDb,
  int ms = 20000,
  double noiseDb = -65,
  double userDb = -30,
  int userFrom = 1 << 30,
  int userTo = 1 << 30,
  int latencyMs = 120,
  bool canDuck = true,
  bool Function(int ms)? silent,
}) {
  final random = math.Random(7);
  final events = <BargeInEvent>[];
  var volume = 1.0;
  final changes = <(int, double)>[];
  for (var start = 0; start < ms; start += 64) {
    final pcm = ByteData(64 * 16 * 2);
    for (var i = 0; i < 64 * 16; i++) {
      final at = start + i ~/ 16;
      while (changes.isNotEmpty && changes.first.$1 <= at) {
        volume = changes.removeAt(0).$2;
      }
      final phase = 2 * math.pi * 200 * (start * 16 + i) / 16000;
      var s = amplitude(noiseDb) * (random.nextDouble() * 2 - 1) * 1.7;
      if (silent == null || !silent(at)) {
        s += amplitude(echoDb) * 1.4 * speech(at, 0) * volume * math.sin(phase);
      }
      if (at >= userFrom && at < userTo) {
        s += amplitude(userDb) * 1.4 * speech(at, 3) * math.sin(phase * 1.31);
      }
      pcm.setInt16(
          i * 2, (s.clamp(-1.0, 1.0) * 32767).round(), Endian.little);
    }
    for (final e in gate.addPcm(pcm.buffer.asUint8List())) {
      events.add(e);
      if (e == BargeInEvent.confirm) {
        return (events: events, confirmedAt: start);
      }
      if (canDuck) {
        changes.add((
          start + 64 + latencyMs,
          e == BargeInEvent.suspect ? 0.25 : 1.0,
        ));
      }
    }
  }
  return (events: events, confirmedAt: null);
}

BargeInGate gateFor(BargeInConfig config) =>
    BargeInGate(config: config, initialNoiseFloorDb: -65);

void main() {
  const echoLevels = [-60.0, -50.0, -40.0, -35.0, -30.0, -25.0, -20.0, -15.0];

  for (final (name, config) in [
    ('online voice', BargeInConfig.speaker),
    ('built-in voice', BargeInConfig.speakerNoDuck),
  ]) {
    test('$name: Luna never interrupts herself, however loud', () {
      for (final echo in echoLevels) {
        for (final latency in [60, 120, 250]) {
          final r = simulate(gateFor(config),
              echoDb: echo,
              latencyMs: latency,
              canDuck: config.canDuck,
              ms: 60000,
              // A tool runs for a while.
              silent: (ms) => ms > 20000 && ms < 28000);
          expect(r.confirmedAt, isNull, reason: 'echo $echo dB, $latency ms');
          // Each suspicion is an audible dip in her voice.
          expect(r.events.where((e) => e == BargeInEvent.suspect).length,
              lessThanOrEqualTo(3), reason: 'echo $echo dB');
        }
      }
    });
  }

  test('a voice that starts late is not mistaken for the user', () {
    for (final config in [BargeInConfig.speaker, BargeInConfig.speakerNoDuck]) {
      for (final echo in echoLevels) {
        for (final delay in [700, 1800, 2500]) {
          final r = simulate(gateFor(config),
              echoDb: echo,
              canDuck: config.canDuck,
              silent: (ms) => ms < delay);
          expect(r.confirmedAt, isNull, reason: 'echo $echo dB, $delay ms');
        }
      }
    }
  });

  test('the user can cut in when somewhat louder than the echo', () {
    for (final (echo, user) in [
      (-60.0, -35.0),
      (-45.0, -30.0),
      (-35.0, -25.0),
      (-30.0, -20.0),
    ]) {
      final r = simulate(gateFor(BargeInConfig.speaker),
          echoDb: echo, userDb: user, userFrom: 6000);
      expect(r.confirmedAt, isNotNull, reason: 'echo $echo, user $user');
      expect(r.confirmedAt! - 6000, inInclusiveRange(300, 2500),
          reason: 'echo $echo, user $user');
    }
  });

  test('with the built-in voice the user has to speak up more', () {
    final r = simulate(gateFor(BargeInConfig.speakerNoDuck),
        echoDb: -40, userDb: -26, userFrom: 6000, canDuck: false);
    expect(r.confirmedAt, isNotNull);
  });

  test('what was learned helps from the start of the next reply', () {
    final echo = LearnedEcho();
    simulate(
        BargeInGate(
            config: BargeInConfig.speakerNoDuck,
            initialNoiseFloorDb: -65,
            echo: echo),
        echoDb: -30,
        canDuck: false,
        ms: 5000);
    expect(echo.levelDb, inInclusiveRange(-32, -24));
  });

  test('a short "mhm" only dips the voice', () {
    final r = simulate(gateFor(BargeInConfig.speaker),
        echoDb: -45, userDb: -28, userFrom: 6000, userTo: 6400, ms: 12000);
    expect(r.confirmedAt, isNull);
  });
}

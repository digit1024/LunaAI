import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:flutter/foundation.dart';
import 'package:luna_mobile/services/device_fallback_voice.dart';
import 'package:luna_mobile/services/tts_provider.dart';
import 'package:luna_mobile/voice/remote_tts_provider.dart';

import 'fake_speech.dart';

const first = 'Jasne!';
const second = 'Zażółć gęślą jaźń, to jest drugie zdanie odpowiedzi.';
const third = 'A to już trzecie i ostatnie zdanie tej krótkiej odpowiedzi.';

/// The opener is too short to be asked for alone.
const opener = '$first $second';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late FakePlayers players;
  setUp(() => players = FakePlayers());

  /// Speaks the reply in the pieces voice mode hands over.
  Future<List<String>> speak(StreamingTtsProvider tts) async {
    final heard = <String>[];
    final stream = tts.openStream(onSpeaking: heard.add);
    for (final piece in [first, second, third]) {
      stream.add(piece);
    }
    stream.close();
    await stream.done;
    return heard;
  }

  test('nothing is lost to a rate limit on bursts', () async {
    final server = FakeSpeechServer(burst: 4);
    final heard = await withGeminiVoice(server, (tts, _) => speak(tts));
    expect(players.played, [opener, third]);
    expect(heard, [first, second, third]);
  });

  test('first slow, second fast: the order stays', () async {
    final server = FakeSpeechServer()
      ..answer = (text, _) async {
        if (text == opener) {
          await Future<void>.delayed(const Duration(milliseconds: 150));
        }
        return null;
      };
    await withGeminiVoice(server, (tts, _) => speak(tts));
    expect(players.played, [opener, third]);
  });

  for (final (name, bad) in <(String, http.Response Function())>[
    ('429', () => FakeSpeechServer.error(429)),
    ('429 with Retry-After',
        () => FakeSpeechServer.error(429, retryAfter: '1')),
    ('502', () => FakeSpeechServer.error(502)),
    ('200 with a JSON error',
        () => http.Response('{"error":{"code":502}}', 200,
            headers: {'content-type': 'application/json'})),
    ('200 without audio',
        () => http.Response('', 200, headers: {'content-type': 'audio/pcm'})),
  ]) {
    test('first part: $name twice, then fine', () async {
      final server = FakeSpeechServer()
        ..answer = (text, attempt) async =>
            text == opener && attempt <= 2 ? bad() : null;
      final heard = await withGeminiVoice(server, (tts, _) => speak(tts));
      expect(players.played, [opener, third]);
      expect(heard, [first, second, third]);
    });
  }

  test('a clip that fails to load once is loaded again', () async {
    var failed = false;
    players.failure = (method, text) {
      if (method != 'load' || text != opener || failed) return null;
      failed = true;
      return Exception('prepare failed');
    };
    await withGeminiVoice(FakeSpeechServer(), (tts, _) => speak(tts));
    expect(players.played, [opener, third]);
  });

  group('a part that never gets audio', () {
    Future<(List<String>, List<SpeechProblem>)> run(
        bool deviceVoiceWorks, http.Response Function() bad) async {
      final server = FakeSpeechServer()
        ..answer = (text, _) async => text == opener ? bad() : null;
      final heard = <String>[];
      final problems = <SpeechProblem>[];
      await withGeminiVoice(server, (tts, _) async {
        final stream =
            tts.openStream(onSpeaking: heard.add, onProblem: problems.add);
        [first, second, third].forEach(stream.add);
        stream.close();
        await stream.done;
      }, overrides: [
        deviceFallbackVoiceProvider.overrideWithValue(
            FakeDeviceVoice(players, works: deviceVoiceWorks)),
      ]);
      return (heard, problems);
    }

    test('is spoken by the phone, at its place', () async {
      final (heard, problems) =
          await run(true, () => FakeSpeechServer.error(400));
      expect(players.played, ['device: $opener', third]);
      expect(heard, [first, second, third]);
      expect(problems, [
        SpeechProblem.deviceVoiceStarted,
        SpeechProblem.deviceVoiceEnded,
      ]);
    });

    test('is reported when the phone has no voice either', () async {
      final (heard, problems) =
          await run(false, () => FakeSpeechServer.error(400));
      expect(players.played, [third]);
      expect(heard, [third], reason: 'only what was audible');
      expect(problems.last, SpeechProblem.partSkipped);
    });

    test('does not wait for a long Retry-After', () async {
      final clock = Stopwatch()..start();
      await run(true, () => FakeSpeechServer.error(429, retryAfter: '60'));
      expect(players.played, ['device: $opener', third]);
      expect(clock.elapsed, lessThan(const Duration(seconds: 3)));
    });
  });

  for (final failure in ['load', 'play', 'event']) {
    test('a clip that no player accepts ($failure) goes to the phone',
        () async {
      players.failure = (method, text) {
        if (text != opener) return null;
        if (failure == 'load' && method == 'load') return Exception('no');
        if (failure == 'play' && method == 'play') return Exception('no');
        return failure == 'event' && method == 'play' ? 'event' : null;
      };
      await withGeminiVoice(FakeSpeechServer(), (tts, _) => speak(tts),
          overrides: [
            deviceFallbackVoiceProvider
                .overrideWithValue(FakeDeviceVoice(players)),
          ]);
      expect(players.played, ['device: $opener', third]);
    });
  }

  test('at most two requests at once, the first one alone', () async {
    final server =
        FakeSpeechServer(latency: const Duration(milliseconds: 100));
    await withGeminiVoice(server, (tts, _) => speak(tts));
    expect(server.maxActive, lessThanOrEqualTo(2));
    expect(server.startedAt[1] - server.startedAt[0],
        greaterThanOrEqualTo(const Duration(milliseconds: 95)));
    expect(server.requests.map((r) => r.$2).toSet(), {'pcm'});
  });

  test('a healthy service starts to speak after one request', () async {
    final server =
        FakeSpeechServer(latency: const Duration(milliseconds: 300));
    await withGeminiVoice(server, (tts, _) async {
      final start = players.clock.elapsed;
      await speak(tts);
      final wait = players.playedAt.first - start;
      printOnFailure('first audio after $wait');
      expect(wait, lessThan(const Duration(milliseconds: 420)));
    });
  });

  test('stopping during a retry is immediate and final', () async {
    final server = FakeSpeechServer()
      ..answer = (_, __) async => FakeSpeechServer.error(429, retryAfter: '5');
    await withGeminiVoice(server, (tts, _) async {
      final stream = tts.openStream()..add(first);
      await Future<void>.delayed(const Duration(milliseconds: 50));
      final clock = Stopwatch()..start();
      await tts.stop();
      await stream.done;
      expect(clock.elapsed, lessThan(const Duration(milliseconds: 500)));
      final sent = server.requests.length;
      await Future<void>.delayed(const Duration(milliseconds: 100));
      expect(server.requests, hasLength(sent));
      expect(players.played, isEmpty);
    });
  });

  test('the log holds no text, key or address', () async {
    final log = <String>[];
    final original = debugPrint;
    debugPrint = (message, {wrapWidth}) => log.add(message ?? '');
    addTearDown(() => debugPrint = original);
    final server = FakeSpeechServer()
      ..answer = (text, attempt) async => attempt > 1
          ? null
          : http.Response.bytes(
              utf8.encode('{"error":"bad input $text"}'), 500);
    await withGeminiVoice(server, (tts, _) => speak(tts));
    debugPrint = original;
    final all = log.join('\n');
    expect(all, contains('error 500'));
    expect(all, isNot(contains('Jasne')));
    expect(all, isNot(contains('zdanie')));
    expect(all, isNot(contains('http')));
  });

  test('Retry-After: seconds, date, nonsense', () {
    final now = DateTime.utc(2026, 1, 1, 12);
    Duration? parse(String? v) =>
        RemoteTtsProvider.parseRetryAfter(v, now: now);
    expect(parse('2'), const Duration(seconds: 2));
    expect(parse('Thu, 01 Jan 2026 12:00:03 GMT'), const Duration(seconds: 3));
    expect(parse('Thu, 01 Jan 2026 11:00:00 GMT'), Duration.zero);
    expect(parse('soon'), isNull);
    expect(parse('-4'), isNull);
    expect(parse(null), isNull);
  });

  test('stopping one reply does not end the next', () async {
    await withGeminiVoice(FakeSpeechServer(), (tts, _) async {
      final old = tts.openStream();
      old.add(second);
      await Future<void>.delayed(const Duration(milliseconds: 5));
      final stopping = tts.stop();
      var completed = 0;
      final next = tts.openStream(onComplete: () => completed++);
      await stopping;
      await Future<void>.delayed(const Duration(milliseconds: 5));
      expect(completed, 0, reason: 'it has not spoken yet');
      next
        ..add(first)
        ..close();
      await next.done;
      expect(completed, 1);
      expect(players.played.last, first);
    });
  });
}

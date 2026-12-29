import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:luna_mobile/services/tts_provider.dart';

import 'fake_speech.dart';

const parts = [
  'Kraków to stare miasto nad Wisłą.',
  'Zażółć gęślą jaźń, to jest drugie zdanie tej odpowiedzi, trochę dłuższe.',
  'Trzecie zdanie opowiada o Wawelu, smoku i o tym, co jeszcze warto zobaczyć.',
  'A czwarte i ostatnie zdanie kończy całą tę odpowiedź w spokojny sposób.',
];

/// How they are asked for: the short first one takes the second along.
final pieces = ['${parts[0]} ${parts[1]}', parts[2], parts[3]];

/// OpenRouter holds the highest possible cost of every running and recent
/// request against a small balance.
http.Response reserved({String? retryAfter}) => http.Response(
      '{"error":{"message":"This request would exceed your available credits '
      'given your current in-flight requests. Retry after in-flight requests '
      'settle, or add credits.","code":402,"metadata":{"reason":'
      '"in_flight_budget_exhausted","limit_source":'
      '"openrouter_in_flight_budget"}}}',
      402,
      headers: {
        'content-type': 'application/json',
        if (retryAfter != null) 'retry-after': retryAfter,
      },
    );

http.Response noCredit() => http.Response(
      '{"error":{"message":"Insufficient credits","code":402,"metadata":'
      '{"limit_source":"openrouter_credits"}}}',
      402,
      headers: {'content-type': 'application/json'},
    );

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late FakePlayers players;
  setUp(() => players = FakePlayers());

  Future<List<SpeechProblem>> speak(FakeSpeechServer server) async {
    final problems = <SpeechProblem>[];
    await withGeminiVoice(server, (tts, _) async {
      final stream = tts.openStream(onProblem: problems.add);
      parts.forEach(stream.add);
      stream.close();
      await stream.done;
    });
    return problems;
  }

  for (final retryAfter in [null, '1']) {
    test('credit reserved by other requests, Retry-After $retryAfter',
        () async {
      final server = FakeSpeechServer(latency: const Duration(milliseconds: 40))
        ..answer = (text, attempt) async => text != pieces.first && attempt == 1
            ? reserved(retryAfter: retryAfter)
            : null;
      final problems = await speak(server);
      expect(players.played, pieces, reason: 'the chosen voice speaks it all');
      expect(problems, isEmpty);
    });
  }

  test('after such a refusal requests go out one at a time', () async {
    var active = 0, most = 0, refused = false;
    final server = FakeSpeechServer()
      ..answer = (text, attempt) async {
        if (text == pieces[1] && attempt == 1) {
          refused = true;
          return reserved();
        }
        active++;
        if (refused && active > most) most = active;
        await Future<void>.delayed(const Duration(milliseconds: 40));
        active--;
        return null;
      };
    await speak(server);
    expect(players.played, pieces);
    expect(most, 1);
  });

  test('no credit left: no more tries, and the user is told', () async {
    final server = FakeSpeechServer()..answer = (_, __) async => noCredit();
    final problems = await speak(server);
    expect(players.played, isEmpty);
    expect(server.requests.length, pieces.length);
    expect(problems, contains(SpeechProblem.outOfCredit));
  });
}

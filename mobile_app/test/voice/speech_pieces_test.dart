import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/services/tts_provider_resolver.dart';

import 'voice_e2e.dart';

/// 545 characters in 9 sentences of 6 to 123.
const example = 'Jasne! '
    'Kraków leży nad Wisłą i przez wieki był stolicą Polski. '
    'Najbardziej znanym miejscem jest Wawel, czyli wzgórze z zamkiem '
    'królewskim i katedrą, w której koronowano większość królów. '
    'Warto też zobaczyć Rynek Główny. '
    'Co godzinę z wieży kościoła Mariackiego słychać hejnał, który urywa się '
    'w pół dźwięku. '
    'Na Kazimierzu znajdziesz synagogi, małe galerie i dobre jedzenie. '
    'Jeśli masz więcej czasu, pojedź do kopalni soli w Wieliczce. '
    'Latem bywa tłoczno, więc bilety najlepiej kupić wcześniej. '
    'Czy mam przygotować plan na cały dzień?';

final long = List.generate(
    36,
    (i) => 'Zdanie numer ${i + 101} opowiada o górach, rzekach i starych '
        'zamkach${i.isEven ? ' w Polsce' : ''}.').join(' ');

/// Slower than speech.
int slowTokens(double charsPerSecond) => (4500 / charsPerSecond).round();

void main() {
  Future<FakePhone> answer(
    WidgetTester tester,
    List<Step> steps, {
    int Function(int chars, int request)? ttsMs,
    http.Response? Function(String text, int request)? ttsAnswer,
    String? existingChat = 'c1',
  }) async {
    final phone = FakePhone();
    if (ttsMs != null) phone.ttsMs = ttsMs;
    phone.ttsAnswer = ttsAnswer;
    await voiceSession(tester, phone, (session) => session.ask(steps),
        existingChat: existingChat);
    printOnFailure(phone.log.join('\n'));
    return phone;
  }

  void report(String name, FakePhone phone) {
    // ignore: avoid_print
    print('| $name | ${phone.ttsRequests.length} | '
        '${phone.ttsRequests.map((r) => r.length).join(', ')} | '
        '${phone.clips.first.from - phone.firstWordAt} | ${phone.silence} | '
        '${phone.longestSilence} |');
  }

  for (final (name, chat) in [('old chat', 'c1'), ('new chat', null)]) {
    testWidgets('the example, $name', (tester) async {
      final phone = await answer(tester, [Say(example)], existingChat: chat);
      report('545 characters, $name', phone);
      expect(phone.spoken.join(' '), example);
      expect(phone.ttsRequests.length, lessThanOrEqualTo(3));
      expect(phone.longestSilence, lessThanOrEqualTo(40));
    });
  }

  testWidgets('a long answer', (tester) async {
    final phone = await answer(tester, [Say(long)]);
    report('${long.length} characters', phone);
    expect(phone.spoken.join(' '), long);
    expect(phone.ttsRequests.length, lessThanOrEqualTo(7));
    expect(phone.ttsRequests.every((r) => r.length <= 600), isTrue);
    expect(phone.longestSilence, lessThanOrEqualTo(40));
  });

  testWidgets('text that comes about as fast as speech', (tester) async {
    final phone =
        await answer(tester, [Say(example, tokenMs: slowTokens(18))]);
    report('545, model writes 18 chars/s', phone);
    expect(phone.spoken.join(' '), example);
  });

  testWidgets('text that comes slower than speech', (tester) async {
    final phone =
        await answer(tester, [Say(example, tokenMs: slowTokens(9))]);
    report('545, model writes 9 chars/s', phone);
    expect(phone.spoken.join(' '), example);
  });

  testWidgets('a slow speech service', (tester) async {
    final phone = await answer(tester, [Say(example)],
        ttsMs: (chars, _) => 1800 + 40 * chars);
    report('545, speech service 3 times slower', phone);
    expect(phone.spoken.join(' '), example);
  });

  testWidgets('a tool in the middle', (tester) async {
    final phone = await answer(tester, [
      Say('Już sprawdzam prognozę.'),
      UseTool('web_search', 3000),
      Say(example),
    ]);
    report('tool in the middle', phone);
    expect(phone.spoken.join(' '), 'Już sprawdzam prognozę. $example');
  });

  testWidgets('credit reserved by the request before', (tester) async {
    final phone = await answer(tester, [Say(example)],
        ttsAnswer: (text, n) => n == 1
            ? http.Response(
                '{"error":{"code":402,"metadata":{"limit_source":'
                '"openrouter_in_flight_budget"}}}',
                402,
                headers: {'retry-after': '1'})
            : null);
    report('second request refused with 402, retry after 1 s', phone);
    expect(phone.spoken.join(' '), example);
  });

  testWidgets('the speaker button', (tester) async {
    final phone = FakePhone();
    await voiceSession(tester, phone, (session) async {
      await session.until(() => session.mode == VoiceModeState.listening, '');
      await wait(300);
      await session.container.read(ttsProviderResolver).speak(example);
    });
    expect(phone.spoken.join(' '), example);
    expect(phone.ttsRequests.length, lessThanOrEqualTo(3));
    expect(phone.longestSilence, lessThanOrEqualTo(40));
  });

  testWidgets('one word', (tester) async {
    final phone = await answer(tester, [Say('Tak.')]);
    report('"Tak."', phone);
    expect(phone.spoken, ['Tak.']);
  });

  for (final at in [1500, 6500, 14000, 30000]) {
    testWidgets('interrupted $at ms into the answer', (tester) async {
      final phone = FakePhone();
      late Map<String, dynamic> next;
      late int stoppedAt, started;
      late List<String> before;
      await voiceSession(tester, phone, (session) async {
        session.server.replies.add([Say(example)]);
        await session.until(() => session.mode == VoiceModeState.listening, '');
        await wait(500);
        await session.say();
        await session.until(() => phone.spoken.isNotEmpty, 'speech');
        started = phone.watch.elapsedMilliseconds;
        await wait(at);
        session.server.replies.add([Say('Dobrze. To już cała nowa odpowiedź.')]);
        phone.userDb = -25;
        await session.until(
            () => session.mode == VoiceModeState.listening, 'the interruption');
        stoppedAt = phone.watch.elapsedMilliseconds;
        before = [...phone.spoken];
        await wait(700);
        phone.userDb = -90;
        await session.until(() => session.server.replies.isEmpty, 'message');
        await session.finished();
        next = session.server.commands
            .lastWhere((c) => c['type'] == 'send_message');
      }, existingChat: 'c1');
      printOnFailure(phone.log.join('\n'));
      final heard = next['interrupted_reply'] as String;
      printOnFailure('heard: $heard');
      expect(example, startsWith(heard));
      expect(heard.isEmpty || '.!?'.contains(heard[heard.length - 1]), isTrue);
      // Never more than was played, and no more than a sentence less.
      final played = (stoppedAt - started) * 14.5 / 1000;
      expect(heard.length, lessThanOrEqualTo(played + 6));
      expect(heard.length, greaterThanOrEqualTo(played - 130));
      // Nothing of the old answer comes after it.
      expect(phone.spoken.skip(before.length).join(' '),
          'Dobrze. To już cała nowa odpowiedź.');
      // Of the old answer at most one piece was asked for in vain.
      final old = phone.ttsRequests.where(example.contains).length;
      expect(old, lessThanOrEqualTo(before.length + 1));
    });
  }

  testWidgets('captions follow the sentences', (tester) async {
    final phone = await answer(tester, [Say(example)]);
    expect(phone.captions.toSet().toList(), [
      for (final m in RegExp(r'[^.!?]+[.!?]').allMatches(example))
        m.group(0)!.trim(),
    ]);
  });

  testWidgets('list items are separated by a pause', (tester) async {
    final phone = await answer(tester, [
      Say('Na zakupy:\n\n1. chleb\n2. mleko 2%\n3. sześć jajek!\n\n'
          '## Potem\n\nObiad o 13. Smacznego'),
    ]);
    expect(phone.spoken.join(' '),
        'Na zakupy: chleb. mleko 2%. sześć jajek! Potem. Obiad o 13. '
        'Smacznego.');
  });

  testWidgets('a large piece that fails is asked for again in parts',
      (tester) async {
    final phone = await answer(tester, [Say(example)],
        ttsAnswer: (text, _) => text.length > 220
            ? http.Response('{"error":{"code":502}}', 502)
            : null);
    expect(phone.spoken.join(' '), example);
    final failed = phone.ttsRequests.where((r) => r.length > 220);
    expect(failed.toSet(), hasLength(1));
  });
}

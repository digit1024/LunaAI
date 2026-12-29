import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/tts/sentences.dart';
import 'package:luna_mobile/tts/speech_planner.dart';
import 'package:luna_mobile/tts/speech_timing.dart';
import 'package:luna_mobile/tts/tts_audio_sink.dart';

String sentence(int length, [String letter = 'a']) =>
    '${letter.toUpperCase()}${letter * (length - 2)}.';

void main() {
  late List<String> pieces;
  late bool done;
  late SpeechPlanner planner;

  SpeechPlanner make({int max = 600}) {
    pieces = [];
    done = false;
    planner = SpeechPlanner(
      timing: SpeechTiming(),
      maxChars: max,
      release: pieces.add,
      onDone: () => done = true,
    );
    addTearDown(planner.dispose);
    return planner;
  }

  Future<void> pass(WidgetTester tester, int ms) =>
      tester.binding.delayed(Duration(milliseconds: ms));

  /// The last piece arrives and is played for [ms].
  void play(int ms) {
    final clip = TtsAudioClip(Uint8List(1), 'mp3');
    planner
      ..onAudioReady(clip, Duration(milliseconds: ms))
      ..onAnswered(true)
      ..onClipStarted(clip, Duration(milliseconds: ms));
  }

  group('the opener', () {
    testWidgets('leaves at once when it is long enough', (tester) async {
      make().add(sentence(45));
      expect(pieces, hasLength(1));
    });

    testWidgets('takes along what is there', (tester) async {
      make().add('Jasne! ${sentence(80)} ${sentence(60)}');
      expect(pieces, ['Jasne! ${sentence(80)}']);
    });

    testWidgets('waits a moment for the next sentence', (tester) async {
      make().add('Jasne!');
      await pass(tester, 300);
      expect(pieces, isEmpty);
      planner.add(sentence(50));
      expect(pieces, ['Jasne! ${sentence(50)}']);
    });

    testWidgets('but not longer', (tester) async {
      make().add('Jasne!');
      await pass(tester, 520);
      expect(pieces, ['Jasne!']);
    });

    testWidgets('of a complete answer does not wait', (tester) async {
      make()
        ..add('Tak.')
        ..close();
      expect(pieces, ['Tak.']);
      expect(done, isTrue);
    });

    testWidgets('stays within its limit', (tester) async {
      make().add('Jasne! ${sentence(198)}');
      expect(pieces, ['Jasne!']);
      make().add(List.filled(60, 'słowo').join(' '));
      expect(pieces.single.length, inInclusiveRange(150, 200));
    });
  });

  group('later pieces', () {
    testWidgets('are collected until the last moment', (tester) async {
      make().add(sentence(50));
      play(8000);
      for (var i = 0; i < 4; i++) {
        planner.add(sentence(50, 'b'));
        await pass(tester, 1000);
      }
      // 203 characters need (600 + 14 * 203) * 1.25 + 500 = 4.8 s.
      expect(pieces, hasLength(2));
      expect(pieces[1].length, inInclusiveRange(150, 203));
    });

    testWidgets('leave in time when little text comes', (tester) async {
      make().add(sentence(50));
      play(5000);
      planner.add(sentence(30, 'b'));
      await pass(tester, 3000);
      expect(pieces, hasLength(1), reason: 'more could still come');
      await pass(tester, 600);
      expect(pieces, hasLength(2));
    });

    testWidgets('one ahead and no more', (tester) async {
      make().add(sentence(50));
      play(9000);
      planner
        ..add(List.generate(40, (_) => sentence(60, 'b')).join(' '))
        ..close();
      expect(pieces, hasLength(2));
      final clip = TtsAudioClip(Uint8List(1), 'mp3');
      planner
        ..onAudioReady(clip, const Duration(seconds: 20))
        ..onAnswered(true);
      await pass(tester, 5000);
      expect(pieces, hasLength(2), reason: 'the second is not playing yet');
      planner.onClipStarted(clip, const Duration(seconds: 20));
      expect(pieces, hasLength(3));
    });

    testWidgets('end with a paragraph if that costs little', (tester) async {
      make().add(sentence(50));
      play(30000);
      final paragraph =
          List.generate(7, (_) => sentence(70, 'b')).join(' ');
      planner
        ..add('$paragraph\n${sentence(80, 'c')} ${sentence(80, 'c')}')
        ..close();
      expect(pieces[1], paragraph);
    });

    testWidgets('leave no lonely last word', (tester) async {
      make(max: 200)
        ..add(sentence(50))
        ..add('${sentence(98, 'b')} ${sentence(98, 'b')} Pa!')
        ..close();
      play(60000);
      play(10000);
      expect(pieces.skip(1), [sentence(98, 'b'), '${sentence(98, 'b')} Pa!']);
    });

    testWidgets('respect a small limit of the service', (tester) async {
      make(max: 200).add(sentence(50));
      play(60000);
      planner
        ..add('${sentence(350, 'b')} ${sentence(90, 'c')}')
        ..close();
      play(60000);
      play(60000);
      play(60000);
      expect(done, isTrue);
      expect(pieces.every((p) => p.length <= 200), isTrue);
    });

    testWidgets('wait while a failed one is repaired', (tester) async {
      make().add('${sentence(50)} ${sentence(300, 'b')}');
      planner.onAnswered(false);
      expect(pieces, hasLength(1));
      planner.onSkipped();
      expect(pieces, hasLength(2));
    });
  });

  test('the timing learns, more quickly from slow answers', () {
    final timing = SpeechTiming();
    expect(timing.synthesis(62).inMilliseconds, inInclusiveRange(1195, 1600));
    expect(timing.synthesis(125).inMilliseconds, inInclusiveRange(1655, 2818));
    timing.learnSynthesis(100, const Duration(seconds: 6));
    expect(timing.slowness, closeTo(2, 0.01));
    timing.learnSynthesis(100, const Duration(seconds: 2));
    expect(timing.slowness, closeTo(1.8, 0.01));
    final left = timing.lead(150);
    expect(timing.charsWithin(left, 600), closeTo(150, 1));
    timing.learnSpeech(100, const Duration(seconds: 10));
    expect(timing.charsPerSecond, closeTo(13.15, 0.01));
  });

  test('Polish abbreviations and numbers do not end a sentence', () {
    expect(
      splitSentences('Spotkanie z dr. Kowalskim jest o godz. 13, np. w '
          'pok. 2. piętra. W 2024 r. było inaczej. Koszt to 3.50 zł! Ul. '
          'Długa 5, tzw. Stary Dom. Mieszka tam św. Jan.'),
      [
        'Spotkanie z dr. Kowalskim jest o godz. 13, np. w pok.',
        '2. piętra.',
        'W 2024 r. było inaczej.',
        'Koszt to 3.50 zł!',
        'Ul. Długa 5, tzw. Stary Dom.',
        'Mieszka tam św. Jan.',
      ],
    );
  });
}

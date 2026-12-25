import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/voice/spoken_reply_tracker.dart';

void main() {
  group('SpokenReplyTracker', () {
    test('hands out complete sentences as they stream in', () {
      final tracker = SpokenReplyTracker(minFollowUpChars: 0);
      expect(tracker.take('m', 'Sure, let me', isFinal: false), isNull);
      expect(
        tracker.take('m', 'Sure, let me check. The', isFinal: false),
        'Sure, let me check.',
      );
      expect(tracker.take('m', 'Sure, let me check. The weather', isFinal: false),
          isNull);
      expect(
        tracker.take('m', 'Sure, let me check. The weather is fine', isFinal: true),
        ' The weather is fine',
      );
      expect(tracker.take('m', 'Sure, let me check. The weather is fine',
          isFinal: true), isNull);
    });

    test('small follow-up pieces wait for more text', () {
      final tracker = SpokenReplyTracker(minFollowUpChars: 40);
      expect(tracker.take('m', 'Hi. Ok. ', isFinal: false), 'Hi. Ok.');
      expect(tracker.take('m', 'Hi. Ok. Yes. ', isFinal: false), isNull);
      expect(
        tracker.take('m', 'Hi. Ok. Yes. And this sentence is long enough now. ',
            isFinal: false),
        ' Yes. And this sentence is long enough now.',
      );
    });

    test('does not split inside fenced code', () {
      final tracker = SpokenReplyTracker(minFollowUpChars: 0);
      const text = 'Run this:\n\n```\necho hi. echo there. \n';
      expect(tracker.take('m', text, isFinal: false), 'Run this:\n\n');
      expect(tracker.take('m', '$text```\n\nDone. ', isFinal: false),
          '```\necho hi. echo there. \n```\n\nDone.');
    });

    test('does not split numbered list markers or abbreviations', () {
      final tracker = SpokenReplyTracker(minFollowUpChars: 0);
      expect(tracker.take('m', '1. ', isFinal: false), isNull);
      expect(tracker.take('m', 'Use e.g. ', isFinal: false), isNull);
    });

    test('waits for a table to finish', () {
      final tracker = SpokenReplyTracker(minFollowUpChars: 0);
      const table = '| a | b |\n|---|---|\n| 1. x | 2 |\n';
      expect(tracker.take('m', table, isFinal: false), isNull);
      expect(tracker.take('m', '$table\nAfter. ', isFinal: false),
          '$table\nAfter.');
    });

    test('messages are tracked independently', () {
      final tracker = SpokenReplyTracker(minFollowUpChars: 0);
      expect(tracker.take('a', 'First one.', isFinal: true), 'First one.');
      expect(tracker.take('b', 'Second. ', isFinal: false), 'Second.');
      expect(tracker.hasSpoken, isTrue);
      tracker.reset();
      expect(tracker.hasSpoken, isFalse);
    });
  });
}

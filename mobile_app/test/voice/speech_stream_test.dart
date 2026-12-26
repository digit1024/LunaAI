import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/services/tts_provider.dart';
import 'package:luna_mobile/voice/audio_chunker.dart';
import 'package:luna_mobile/voice/earcons.dart';

class _FakeTts implements TtsProvider {
  final List<String> spoken = [];
  final List<VoidCallback?> callbacks = [];

  @override
  Future<void> speak(String text, {VoidCallback? onComplete}) async {
    spoken.add(text);
    callbacks.add(onComplete);
  }

  void finish() {
    final callback = callbacks.removeAt(0);
    callback?.call();
  }

  @override
  Future<void> stop() async {
    final pending = List.of(callbacks);
    callbacks.clear();
    for (final c in pending) {
      c?.call();
    }
  }
}

void main() {
  group('SequentialSpeechStream', () {
    test('batches text that arrives while speaking', () async {
      final tts = _FakeTts();
      var completed = 0;
      final stream = openSpeechStream(tts, onComplete: () => completed++);
      stream.add('One.');
      expect(tts.spoken, ['One.']);
      stream.add('Two.');
      stream.add('Three.');
      expect(tts.spoken, ['One.']);
      tts.finish();
      expect(tts.spoken, ['One.', 'Two. Three.']);
      stream.close();
      expect(completed, 0);
      tts.finish();
      expect(completed, 1);
      await stream.done.timeout(const Duration(seconds: 1));
    });

    test('abandon stops the queue even when the provider reports completion',
        () async {
      final tts = _FakeTts();
      var completed = 0;
      final stream = openSpeechStream(tts, onComplete: () => completed++)
          as SequentialSpeechStream;
      stream.add('One.');
      stream.add('Two.');
      stream.abandon();
      await tts.stop();
      expect(tts.spoken, ['One.']);
      expect(completed, 1);
    });
  });

  test('SequentialSpeechStream reports each batch as it starts', () {
    final tts = _FakeTts();
    final heard = <String>[];
    final stream = openSpeechStream(tts, onSpeaking: heard.add);
    stream.add('One.');
    stream.add('Two.');
    expect(heard, ['One.']);
    tts.finish();
    expect(heard, ['One.', 'Two.']);
  });

  group('Earcons', () {
    test('every earcon renders as a short valid WAV', () {
      for (final earcon in Earcon.values) {
        for (final family in ToolFamily.values) {
          final wav = EarconPlayer.synthesizeEarcon(earcon, family);
          expect(String.fromCharCodes(wav.sublist(0, 4)), 'RIFF');
          // Under a second, and not silent.
          expect(wav.length, lessThan(24000 * 2));
          expect(wav.skip(44).any((b) => b != 0), isTrue);
        }
      }
    });

    test('tool families and activity labels', () {
      expect(toolFamilyOf('web_search'), ToolFamily.web);
      expect(toolFamilyOf('read_file'), ToolFamily.files);
      expect(toolFamilyOf('memory_store'), ToolFamily.memory);
      expect(toolFamilyOf('shell'), ToolFamily.shell);
      expect(toolFamilyOf('calendar_events'), ToolFamily.other);
      expect(describeToolActivity('web_search'), 'Searching the web');
      expect(describeToolActivity('mcp__calendar_events'),
          'Using calendar events');
    });
  });

  test('pcm16ToWav round-trips through the chunker', () {
    final pcm = Uint8List(16000 * 2); // one second
    final wav = AudioChunker.pcm16ToWav(pcm);
    final chunks = AudioChunker.chunkWav(wav, maxSeconds: 30);
    expect(chunks, hasLength(1));
    expect(chunks.first.length, wav.length);
  });
}

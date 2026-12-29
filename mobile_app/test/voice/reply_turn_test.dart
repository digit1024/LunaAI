import 'dart:math' as math;
import 'dart:typed_data';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_sound/flutter_sound.dart' show AudioSource;
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/services/tts_provider.dart';
import 'package:luna_mobile/voice/mic_stream.dart';
import 'package:luna_mobile/voice/spoken_reply_tracker.dart';
import 'package:luna_mobile/voice/stt_service.dart';
import 'package:luna_mobile/voice/voice_conversation.dart';
import 'package:luna_mobile/voice/voice_models.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';

class _Mic implements MicStream {
  void Function(Uint8List chunk)? onAudio;

  @override
  bool get isRecording => onAudio != null;
  @override
  int get length => 0;
  @override
  Future<void> start(void Function(Uint8List chunk) onAudio,
          {AudioSource source = AudioSource.microphone}) async =>
      this.onAudio = onAudio;
  @override
  Future<void> stop() async => onAudio = null;
  @override
  Uint8List pcm({int fromMs = 0}) => Uint8List(3200);
  @override
  void clear() {}
  @override
  Future<void> dispose() async {}
}

class _Stt extends SttService {
  _Stt(super.ref);
  @override
  Future<String> transcribeWav(Uint8List bytes, {http.Client? client}) async =>
      'Która godzina?';
}

class _Tts implements TtsProvider {
  final spoken = <String>[];
  @override
  Future<void> speak(String text, {VoidCallback? onComplete}) async {
    spoken.add(text);
    onComplete?.call();
  }

  @override
  Future<void> stop() async {}
}

/// 16 kHz PCM16 of a low tone.
Uint8List sound({required int seconds, required int volume}) {
  final samples = Int16List(16000 * seconds);
  for (var i = 0; i < samples.length; i++) {
    samples[i] = (volume * math.sin(i * 0.08)).round();
  }
  return samples.buffer.asUint8List();
}

class _FailingTts extends _Tts implements StreamingTtsProvider {
  @override
  SpeechStream openStream({
    VoidCallback? onComplete,
    SpeechProgressCallback? onSpeaking,
    SpeechProgressCallback? onHeard,
    SpeechProblemCallback? onProblem,
  }) {
    onProblem?.call(SpeechProblem.partSkipped);
    return SequentialSpeechStream(_Tts(), onComplete: onComplete);
  }
}

ChatMessage bubble(String id, String content, {bool streaming = true}) =>
    ChatMessage(
      id: id,
      role: 'assistant',
      content: content,
      timestamp: DateTime(2026),
      bubbleType: BubbleType.assistant,
      isStreaming: streaming,
    );

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  for (final inputMode in [VoiceInputMode.tap, VoiceInputMode.handsFree]) {
    test(
        'the end of the interrupted reply does not end the new one, '
        '${inputMode.name}', () async {
      final container = ProviderContainer();
      addTearDown(container.dispose);
      final mic = _Mic();
      final tts = _Tts();
      // The reply the user talks into is still streaming.
      var state = AppState.initial().copyWith(
        isVoiceModeActive: true,
        streaming: true,
        chatMessages: [bubble('old', 'Stara odpowiedź')],
      );
      final prompts = <String>[];
      final voice = VoiceConversation(
        readState: () => state,
        readPrefs: () => VoicePreferences(
            inputMode: inputMode, ambientSound: false, bargeIn: false),
        setMode: (mode) => state = state.copyWith(voiceModeState: mode),
        setError: (message) => fail('unexpected error: $message'),
        sendPrompt: (text, _) async => prompts.add(text),
        stopStreaming: () {}, // the answer to it comes late
        tts: () => tts,
        stt: container.read(Provider<SttService>(_Stt.new)),
        mic: mic,
      );
      addTearDown(voice.stop);
      await voice.start();
      await voice.beginListening();
      mic.onAudio!(sound(seconds: 1, volume: 20));
      mic.onAudio!(sound(seconds: 1, volume: 9000));
      await voice.finishListening(); // waits 4 s for the old reply to stop
      expect(prompts, ['Która godzina?']);

      // Now the old reply reports its end, as the chat screen passes it on.
      state = state.copyWith(streaming: false);
      voice.onTurnFinished(state.chatMessages);
      await Future<void>.delayed(const Duration(milliseconds: 20));

      // The new reply.
      state = state.copyWith(streaming: true);
      voice.onStreamingStarted();
      state = state.copyWith(chatMessages: [
        ...state.chatMessages,
        bubble('new', 'Jest ósma. Zaraz '),
      ]);
      voice.onMessages(state.chatMessages);
      state = state.copyWith(streaming: false, chatMessages: [
        state.chatMessages.first,
        bubble('new', 'Jest ósma. Zaraz będzie dziewiąta.', streaming: false),
      ]);
      voice.onTurnFinished(state.chatMessages);
      await Future<void>.delayed(const Duration(milliseconds: 20));
      expect(tts.spoken.join(' '), 'Jest ósma. Zaraz będzie dziewiąta.');
    });
  }

  test('a part that could not be spoken is shown until the next turn',
      () async {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    var state = AppState.initial().copyWith(isVoiceModeActive: true);
    final tts = _FailingTts();
    final voice = VoiceConversation(
      readState: () => state,
      readPrefs: () => const VoicePreferences(
          inputMode: VoiceInputMode.tap, ambientSound: false),
      setMode: (mode) => state = state.copyWith(voiceModeState: mode),
      setError: (message) => fail('unexpected error: $message'),
      sendPrompt: (_, __) async {},
      stopStreaming: () {},
      tts: () => tts,
      stt: container.read(Provider<SttService>(_Stt.new)),
      mic: _Mic(),
    );
    addTearDown(voice.stop);
    await voice.start();
    voice.onStreamingStarted();
    voice.onMessages([bubble('a', 'Jasne! Już ')]);
    expect(voice.speechNotice.value, contains('could not be spoken'));
    voice.onTurnFinished([bubble('a', 'Jasne!', streaming: false)]);
    voice.onStreamingStarted();
    expect(voice.speechNotice.value, isNull);
  });

  group('SpokenReplyTracker', () {
    test('a completed text that differs at the start loses nothing', () {
      final tracker = SpokenReplyTracker();
      expect(tracker.take('a', '\n\nJasne! Już', isFinal: false), '\n\nJasne!');
      expect(tracker.take('a', 'Jasne! Już sprawdzam.', isFinal: true)?.trim(),
          'Już sprawdzam.');
    });

    test('a completed text with something put in front is not cut', () {
      final tracker = SpokenReplyTracker();
      expect(tracker.take('a', 'Drugie zdanie. Trz', isFinal: false),
          'Drugie zdanie.');
      expect(
        tracker
            .take('a', 'Pierwsze zdanie. Drugie zdanie. Trzecie.',
                isFinal: true)
            ?.trim(),
        'Trzecie.',
      );
    });

    test('an unchanged text continues where it was', () {
      final tracker = SpokenReplyTracker();
      tracker.take('a', 'Raz. Dwa. Tr', isFinal: false);
      expect(
          tracker.take('a', 'Raz. Dwa. Trzy.', isFinal: true)?.trim(), 'Trzy.');
      expect(tracker.take('a', 'Raz. Dwa. Trzy.', isFinal: true), isNull);
    });
  });
}

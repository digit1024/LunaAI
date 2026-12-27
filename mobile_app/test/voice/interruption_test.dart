import 'dart:async';
import 'dart:math' as math;
import 'dart:typed_data' show BytesBuilder;

import 'package:flutter/foundation.dart';
import 'package:flutter_sound/flutter_sound.dart' show AudioSource;
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/services/tts_provider.dart';
import 'package:luna_mobile/voice/mic_stream.dart';
import 'package:luna_mobile/voice/stt_service.dart';
import 'package:luna_mobile/voice/voice_conversation.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';

class _Mic implements MicStream {
  void Function(Uint8List)? onAudio;
  final _buffer = BytesBuilder();

  void hear(int ms, {double amplitude = 0}) {
    for (var at = 0; at < ms; at += 64) {
      final data = ByteData(64 * 32);
      for (var i = 0; i < 64 * 16; i++) {
        data.setInt16(
            i * 2,
            (amplitude * math.sin(2 * math.pi * 220 * i / 16000) * 32767)
                .round(),
            Endian.little);
      }
      final chunk = data.buffer.asUint8List();
      _buffer.add(chunk);
      onAudio?.call(chunk);
    }
  }

  @override
  bool get isRecording => onAudio != null;
  @override
  int get length => _buffer.length;
  @override
  Future<void> start(void Function(Uint8List chunk) onAudio,
      {AudioSource source = AudioSource.microphone}) async {
    _buffer.clear();
    this.onAudio = onAudio;
  }

  @override
  Future<void> stop() async => onAudio = null;
  @override
  Uint8List pcm({int fromMs = 0}) =>
      Uint8List.sublistView(_buffer.toBytes(), math.min(fromMs * 32, length));
  @override
  void clear() => _buffer.clear();
  @override
  Future<void> dispose() async => onAudio = null;
}

class _Tts implements TtsProvider, DuckableTts {
  VoidCallback? _done;
  bool ducked = false;

  void finish() {
    final done = _done;
    _done = null;
    done?.call();
  }

  @override
  Future<void> setDucked(bool value) async => ducked = value;
  @override
  Future<void> speak(String text, {VoidCallback? onComplete}) async =>
      _done = onComplete;
  @override
  Future<void> stop() async => finish();
}

class _Stt implements SttService {
  Completer<String> answer = Completer();
  int calls = 0;

  @override
  Future<String> transcribeWav(Uint8List bytes, {http.Client? client}) {
    calls++;
    return answer.future;
  }

  @override
  Future<String> transcribeFile(String path) => throw UnimplementedError();
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late _Mic mic;
  late _Tts tts;
  late _Stt stt;
  late AppState state;
  late VoiceConversation voice;
  late List<ChatMessage> messages;

  Future<void> settle() => Future<void>.delayed(Duration.zero);

  /// Luna is in the middle of a reply and the mic picks up a loud voice.
  setUp(() async {
    mic = _Mic();
    tts = _Tts();
    stt = _Stt();
    state = AppState.initial().copyWith(isVoiceModeActive: true);
    voice = VoiceConversation(
      readState: () => state,
      readPrefs: () => const VoicePreferences(),
      setMode: (mode) => state = state.copyWith(voiceModeState: mode),
      setError: (message) => fail('unexpected error: $message'),
      sendPrompt: (_, __) async {},
      stopStreaming: () {},
      tts: () => tts,
      stt: stt,
      mic: mic,
    );
    addTearDown(() => voice.stop());
    await voice.start();
    await voice.setLocked(true);
    await voice.finishListening();
    await voice.setLocked(false);
    state = state.copyWith(voiceModeState: VoiceModeState.thinking);
    voice.onStreamingStarted();
    messages = [
      ChatMessage(
        id: 'reply',
        role: 'assistant',
        content: 'Tomorrow it will be mostly cloudy with light snow.',
        timestamp: DateTime(2026),
        bubbleType: BubbleType.assistant,
      ),
    ];
    voice.onMessages(messages);
    await settle();
    mic.hear(1500);
    mic.hear(1500, amplitude: 0.4);
    expect(stt.calls, 1);
    expect(state.voiceModeState, VoiceModeState.speaking);
    expect(tts.ducked, isTrue);
  });

  test('her own words never stop her', () async {
    stt.answer.complete('will be mostly cloudy');
    await settle();
    expect(state.voiceModeState, VoiceModeState.speaking);
    expect(tts.ducked, isFalse);
    expect(mic.isRecording, isTrue);
  });

  test('other words do', () async {
    stt.answer.complete('hang on a second');
    await settle();
    expect(state.voiceModeState, VoiceModeState.listening);
    expect(mic.isRecording, isTrue);
  });

  test('noise without words does not', () async {
    stt.answer.completeError(SttException('No speech detected'));
    await settle();
    expect(state.voiceModeState, VoiceModeState.speaking);
    expect(tts.ducked, isFalse);
  });

  test('the user can still cut in after her voice was heard', () async {
    stt.answer.complete('will be mostly cloudy');
    await settle();
    stt.answer = Completer()..complete('wait what about Friday');
    mic.hear(2500);
    mic.hear(2500, amplitude: 0.9);
    await settle();
    expect(state.voiceModeState, VoiceModeState.listening);
  });

  test('words said just before she finishes are kept', () async {
    voice.onTurnFinished(messages);
    tts.finish();
    await settle();
    final recorded = mic.length;
    stt.answer.complete('hang on a second');
    await settle();
    expect(state.voiceModeState, VoiceModeState.listening);
    expect(mic.length, recorded);
  });

  test('a turn that ended during the check is still sent', () async {
    mic.hear(1500);
    stt.answer.complete('hang on a second.');
    await settle();
    mic.hear(64);
    await settle();
    expect(state.voiceModeState, isNot(VoiceModeState.speaking));
    expect(state.voiceModeState, isNot(VoiceModeState.listening));
  });
}

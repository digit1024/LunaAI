import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_sound/flutter_sound.dart' show AudioSource;
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/ui/widgets/audio_consent_dialog.dart';
import 'package:luna_mobile/voice/audio_consent.dart';
import 'package:luna_mobile/voice/mic_stream.dart';
import 'package:luna_mobile/voice/stt_service.dart';
import 'package:luna_mobile/voice/voice_conversation.dart';
import 'package:luna_mobile/voice/voice_models.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';
import 'package:luna_mobile/services/tts_provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

class _Mic implements MicStream {
  int starts = 0;

  @override
  bool get isRecording => false;
  @override
  int get length => 0;
  @override
  Future<void> start(void Function(Uint8List chunk) onAudio,
          {AudioSource source = AudioSource.microphone}) async =>
      starts++;
  @override
  Future<void> stop() async {}
  @override
  Uint8List pcm({int fromMs = 0}) => Uint8List(0);
  @override
  void clear() {}
  @override
  Future<void> dispose() async {}
}

class _Tts implements TtsProvider {
  @override
  Future<void> speak(String text, {VoidCallback? onComplete}) async {}
  @override
  Future<void> stop() async {}
}

void main() {
  late ProviderContainer container;
  late BuildContext context;
  late WidgetRef ref;

  Future<void> pump(WidgetTester tester) async {
    container = ProviderContainer();
    addTearDown(container.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        home: Consumer(builder: (c, r, _) {
          context = c;
          ref = r;
          return const SizedBox();
        }),
      ),
    ));
  }

  /// Asks, and answers with [button] if there is a question.
  Future<(bool result, bool asked)> ask(
      WidgetTester tester, String button) async {
    final result = ensureAudioConsent(context, ref);
    await tester.pumpAndSettle();
    final asked = find.byType(AlertDialog).evaluate().isNotEmpty;
    if (asked) {
      await tester.tap(find.text(button));
      await tester.pumpAndSettle();
    }
    return (await result, asked);
  }

  setUp(() => SharedPreferences.setMockInitialValues({}));

  testWidgets('asks before the first recording and remembers the answer',
      (tester) async {
    await pump(tester);
    expect(await ask(tester, 'Not now'), (false, true));
    expect(container.read(audioConsentGivenProvider), isFalse);
    expect(await ask(tester, 'Agree'), (true, true));
    expect(await ask(tester, 'Agree'), (true, false));

    await pump(tester); // the app was restarted
    expect(await ask(tester, 'Agree'), (true, false));
  });

  testWidgets('names who gets the data and asks again for someone else',
      (tester) async {
    await pump(tester);
    ensureAudioConsent(context, ref).ignore();
    await tester.pumpAndSettle();
    expect(find.textContaining('Alibaba Cloud'), findsOneWidget);
    expect(find.textContaining('microphone'), findsOneWidget);
    await tester.tap(find.text('Agree'));
    await tester.pumpAndSettle();

    final prefs = container.read(voicePreferencesProvider.notifier);
    await prefs.setSttProvider('groq');
    expect(container.read(audioConsentGivenProvider), isFalse);
    expect(await ask(tester, 'Agree'), (true, true));
    await prefs.setSttEndpointOverride('https://stt.example/v1');
    expect(await ask(tester, 'Agree'), (true, true));
    await prefs.setSttEndpointOverride('');
    expect(await ask(tester, 'Agree'), (true, false));
  });

  test('OpenRouter models are run by different companies', () {
    AudioRecipient of(String model) => AudioRecipient.of(
        SttConfig(providerId: 'openrouter', modelId: model));
    final scribe = of('openrouter-scribe-v2');
    expect(scribe.name, allOf(contains('OpenRouter'), contains('ElevenLabs')));
    expect(scribe.id, isNot(of('openrouter-deepgram-nova-3').id));
  });

  testWidgets('voice mode does not open the microphone without consent',
      (tester) async {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    var given = false;
    var state = AppState.initial().copyWith(isVoiceModeActive: true);
    final errors = <String>[];
    final mic = _Mic();
    final voice = VoiceConversation(
      readState: () => state,
      readPrefs: () => const VoicePreferences(),
      setMode: (mode) => state = state.copyWith(voiceModeState: mode),
      setError: errors.add,
      sendPrompt: (_, __) async {},
      stopStreaming: () {},
      tts: _Tts.new,
      stt: container.read(sttServiceProvider),
      audioConsentGiven: () => given,
      mic: mic,
    );
    await tester.runAsync(() async {
      await voice.start();
      expect(mic.starts, 0);
      expect(errors, hasLength(1));
      given = true;
      await voice.beginListening();
      expect(mic.starts, 1);
      await voice.stop();
    });
  });
}

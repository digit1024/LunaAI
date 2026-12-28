import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_sound/flutter_sound.dart' show AudioSource;
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/services/tts_provider.dart';
import 'package:luna_mobile/ui/widgets/voice_mode_overlay.dart';
import 'package:luna_mobile/voice/mic_stream.dart';
import 'package:luna_mobile/voice/stt_service.dart';
import 'package:luna_mobile/voice/voice_conversation.dart';
import 'package:luna_mobile/voice/voice_models.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';

class _FakeMic implements MicStream {
  bool open = false;

  @override
  bool get isRecording => open;
  @override
  int get length => 0;
  @override
  Future<void> start(void Function(Uint8List chunk) onAudio,
      {AudioSource source = AudioSource.microphone}) async {
    open = true;
  }

  @override
  Future<void> stop() async => open = false;
  @override
  Uint8List pcm({int fromMs = 0}) => Uint8List(0);
  @override
  void clear() {}
  @override
  Future<void> dispose() async => open = false;
}

class _FakeTts implements TtsProvider {
  VoidCallback? _done;

  void finish() {
    final done = _done;
    _done = null;
    done?.call();
  }

  @override
  Future<void> speak(String text, {VoidCallback? onComplete}) async =>
      _done = onComplete;
  @override
  Future<void> stop() async => finish();
}

final _sttProvider = Provider<SttService>((ref) => SttService(ref));

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late _FakeMic mic;
  late _FakeTts tts;
  late AppState state;
  late VoiceConversation voice;

  setUp(() {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    mic = _FakeMic();
    tts = _FakeTts();
    state = AppState.initial().copyWith(isVoiceModeActive: true);
    voice = VoiceConversation(
      readState: () => state,
      readPrefs: () => const VoicePreferences(),
      setMode: (mode) => state = state.copyWith(voiceModeState: mode),
      setError: (message) => fail('unexpected error: $message'),
      sendPrompt: (_, __) async {},
      stopStreaming: () {},
      tts: () => tts,
      stt: container.read(_sttProvider),
      mic: mic,
    );
    addTearDown(() => voice.stop());
  });

  Future<void> settle() => Future<void>.delayed(Duration.zero);

  /// Puts the session in the middle of a spoken reply.
  Future<List<ChatMessage>> speakReply() async {
    await voice.start();
    await voice.setLocked(true);
    await voice.finishListening(); // nothing said: locked means wait
    expect(state.voiceModeState, VoiceModeState.idle);
    await voice.setLocked(false);
    state = state.copyWith(voiceModeState: VoiceModeState.thinking);
    voice.onStreamingStarted();
    final messages = [
      ChatMessage(
        id: 'reply',
        role: 'assistant',
        content: 'Here is the answer.',
        timestamp: DateTime(2026),
        bubbleType: BubbleType.assistant,
      ),
    ];
    voice.onMessages(messages);
    await settle();
    expect(state.voiceModeState, VoiceModeState.speaking);
    return messages;
  }

  test('unlocked: mic is open during the reply and listens after it', () async {
    final messages = await speakReply();
    expect(mic.open, isTrue);
    voice.onTurnFinished(messages);
    tts.finish();
    await settle();
    expect(state.voiceModeState, VoiceModeState.listening);
    expect(mic.open, isTrue);
  });

  test('locking mid-reply closes the mic, speech goes on, then waits for a tap',
      () async {
    final messages = await speakReply();
    await voice.setLocked(true);
    expect(mic.open, isFalse);
    expect(state.voiceModeState, VoiceModeState.speaking);

    voice.onTurnFinished(messages);
    tts.finish();
    await settle();
    expect(state.voiceModeState, VoiceModeState.idle);
    expect(mic.open, isFalse);

    await voice.beginListening(); // the tap
    expect(state.voiceModeState, VoiceModeState.listening);
    expect(mic.open, isTrue);
  });

  test('a tap still interrupts while locked', () async {
    await speakReply();
    await voice.setLocked(true);
    await voice.interrupt();
    expect(state.voiceModeState, VoiceModeState.listening);
    expect(mic.open, isTrue);
  });

  test('unlocking mid-reply opens the mic again', () async {
    await speakReply();
    await voice.setLocked(true);
    await voice.setLocked(false);
    expect(mic.open, isTrue);
    expect(state.voiceModeState, VoiceModeState.speaking);
  });

  test('the lock resets for a new voice session', () async {
    await voice.start();
    await voice.setLocked(true);
    await voice.stop();
    await voice.start();
    expect(voice.locked.value, isFalse);
    expect(state.voiceModeState, VoiceModeState.listening);
  });

  testWidgets('lock button shows its state and toggles', (tester) async {
    final locked = ValueNotifier(false);
    addTearDown(locked.dispose);
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: InterruptionLockButton(
          locked: locked,
          onChanged: (value) => locked.value = value,
        ),
      ),
    ));
    await tester.tap(find.text('Lock'));
    await tester.pumpAndSettle();
    expect(locked.value, isTrue);
    expect(find.text('Locked'), findsOneWidget);
    expect(find.byIcon(Icons.lock), findsOneWidget);
  });

  for (final mode in VoiceInputMode.values) {
    testWidgets('close button sits in the top right corner (${mode.name})',
        (tester) async {
      tester.view.physicalSize = const Size(384, 832);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(MaterialApp(
        home: VoiceModeOverlay(
          state: VoiceModeState.idle,
          inputMode: mode,
          conversation: voice,
          errorMessage: null,
          onClose: () {},
          onRetry: () {},
          onOpenSettings: () {},
        ),
      ));
      expect(tester.getTopRight(find.byTooltip('Leave voice mode')).dx,
          greaterThan(384 - 20));
      if (mode == VoiceInputMode.handsFree) {
        expect(tester.getTopLeft(find.byType(InterruptionLockButton)).dx,
            lessThan(20));
      }
      await tester.pumpWidget(const SizedBox());
    });
  }

  testWidgets('the hint offers talking only where it can interrupt',
      (tester) async {
    await tester.pumpWidget(MaterialApp(
      home: VoiceModeOverlay(
        state: VoiceModeState.speaking,
        inputMode: VoiceInputMode.handsFree,
        bargeIn: true,
        conversation: voice,
        errorMessage: null,
        onClose: () {},
        onRetry: () {},
        onOpenSettings: () {},
      ),
    ));
    expect(find.textContaining('Just start talking'), findsOneWidget);
    voice.voiceInterrupts.value = false;
    await tester.pump(); // starts the cross-fade
    await tester.pump(const Duration(seconds: 1));
    await tester.pump();
    expect(find.textContaining('Just start talking'), findsNothing);
    expect(find.text('Tap the orb to interrupt'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
  });

  test('where talking can\'t interrupt, the mic stays off during the reply',
      () async {
    await voice.start();
    voice.voiceInterrupts.value = false;
    await voice.setLocked(true);
    await voice.finishListening();
    await voice.setLocked(false);
    state = state.copyWith(voiceModeState: VoiceModeState.thinking);
    voice.onStreamingStarted();
    voice.onMessages([
      ChatMessage(
        id: 'reply',
        role: 'assistant',
        content: 'Here is the answer.',
        timestamp: DateTime(2026),
        bubbleType: BubbleType.assistant,
      ),
    ]);
    await settle();
    expect(state.voiceModeState, VoiceModeState.speaking);
    expect(mic.open, isFalse);
  });
}

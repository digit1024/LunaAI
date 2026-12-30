import 'package:flutter/material.dart';
import 'package:flutter/semantics.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/application/app_controller.dart';
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/ui/screens/voice_settings_screen.dart';
import 'package:luna_mobile/voice/ambient_sound.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../voice/voice_e2e.dart' show FakePhone;

class _Controller extends AppController {
  bool voice = false;

  @override
  AppState build() => AppState.initial().copyWith(isVoiceModeActive: voice);
}

void main() {
  const preview = 'voice_ambient_preview';
  late FakePhone phone;
  late ProviderContainer container;
  late _Controller controller;

  Future<void> pass(WidgetTester tester, int ms) async {
    for (var t = 0; t < ms; t += 40) {
      await tester.binding.delayed(const Duration(milliseconds: 40));
      await tester.runAsync(() => Future<void>.delayed(Duration.zero));
    }
    await tester.pump();
  }

  Future<void> open(WidgetTester tester, {bool voiceMode = false}) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(500, 3000);
    addTearDown(tester.view.reset);
    phone = FakePhone();
    await phone.installFor(tester);
    SharedPreferences.setMockInitialValues({
      'voice_prefs_v1':
          '{"stt":{"providerId":"groq"},"tts":{"providerId":"openrouter",'
              '"modelId":"openrouter-gemini-3.8-flash-tts"}}',
    });
    FlutterSecureStorage.setMockInitialValues({});
    container = ProviderContainer(overrides: [
      appControllerProvider
          .overrideWith(() => controller = _Controller()..voice = voiceMode),
    ]);
    addTearDown(container.dispose);
    await container.read(voicePreferencesProvider.notifier).ensureLoaded();
    container.read(appControllerProvider);
    expect(controller.voice, voiceMode);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: const MaterialApp(home: VoiceSettingsScreen()),
    ));
    await pass(tester, 100);
  }

  Finder slider() => find.byWidgetPredicate(
      (w) => w is Slider && w.semanticFormatterCallback != null);
  double saved() => container.read(voicePreferencesProvider).ambientLoudness;

  Future<void> slideTo(WidgetTester tester, double share) async {
    final box = tester.getRect(slider());
    await tester.tapAt(Offset(
        box.left + 24 + (box.width - 48) * share, box.center.dy));
    await tester.pump();
  }

  testWidgets('sliding saves, and lets it be heard for a moment',
      (tester) async {
    await open(tester);
    expect(tester.widget<Slider>(slider()).value, AmbientSound.defaultLoudness);
    expect(find.text('70%'), findsOneWidget);

    await slideTo(tester, 1);
    await pass(tester, 800);
    expect(saved(), 1);
    expect(find.text('100%'), findsWidgets);
    expect(phone.isPlaying(preview), isTrue);
    expect(phone.volumeOf(preview), closeTo(1, 0.001));

    // Another position is heard at once, and prolongs it.
    await slideTo(tester, 0);
    await pass(tester, 1000);
    expect(phone.isPlaying(preview), isTrue);
    expect(phone.volumeOf(preview), closeTo(AmbientSound.volumeFor(0), 0.001));
    await pass(tester, 2500);
    expect(phone.isPlaying(preview), isFalse);

    final prefs = await SharedPreferences.getInstance();
    expect(prefs.getString('voice_prefs_v1'), contains('"ambientLoudness":0.0'));
  });

  testWidgets('leaving the screen stops the preview', (tester) async {
    await open(tester);
    await slideTo(tester, 0.9);
    await pass(tester, 500);
    expect(phone.isPlaying(preview), isTrue);
    await tester.pumpWidget(const SizedBox());
    await pass(tester, 200);
    expect(phone.isPlaying(preview), isFalse);
  });

  testWidgets('so does leaving the app, or turning the sound off',
      (tester) async {
    await open(tester);
    await slideTo(tester, 0.9);
    await pass(tester, 500);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await pass(tester, 500);
    expect(phone.isPlaying(preview), isFalse);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);

    await slideTo(tester, 0.5);
    await pass(tester, 500);
    expect(phone.isPlaying(preview), isTrue);
    await tester.tap(find.text('Sound while working'));
    await pass(tester, 500);
    expect(phone.isPlaying(preview), isFalse);
    expect(tester.widget<Slider>(slider()).onChanged, isNull);
  });

  testWidgets('silent while voice mode uses the microphone', (tester) async {
    await open(tester, voiceMode: true);
    await slideTo(tester, 1);
    await pass(tester, 800);
    expect(saved(), 1, reason: 'the session takes it from there');
    expect(phone.isPlaying(preview), isFalse);
  });

  testWidgets('says what it is and where it stands', (tester) async {
    final semantics = tester.ensureSemantics();
    await open(tester);
    final data = tester
        .getSemantics(
            find.bySemanticsLabel(RegExp('Loudness of the working sound')))
        .getSemanticsData();
    expect(data.value, '70%');
    expect(data.hasAction(SemanticsAction.increase), isTrue);
    semantics.dispose();
  });
}

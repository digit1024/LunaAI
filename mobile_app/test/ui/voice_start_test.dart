import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/application/app_controller.dart';
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/services/app_permissions.dart';
import 'package:luna_mobile/services/foreground_guard.dart';
import 'package:luna_mobile/services/notification_service.dart';
import 'package:luna_mobile/ui/screens/chat_screen.dart';
import 'package:luna_mobile/voice/voice_models.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../services/foreground_guard_test.dart' show FakeGuardService;

/// No server connection; voice mode can be entered on any platform.
class _Controller extends AppController {
  @override
  Future<void> init() async {}

  void enterVoiceMode() => state = state.copyWith(
        isVoiceModeActive: true,
        voiceModeState: VoiceModeState.idle,
        voiceModeError: null,
      );
}

class _Permissions extends AppPermissions {
  String? micProblem;
  final asked = <String>[];

  @override
  Future<String?> microphoneProblem() async {
    asked.add('microphone');
    return micProblem;
  }

  @override
  Future<bool> askForNotifications() async {
    asked.add('notifications');
    return false;
  }
}

void main() {
  late FakeGuardService service;
  late _Permissions permissions;
  late ProviderContainer container;
  late _Controller app;

  AppState state() => container.read(appControllerProvider);

  Future<void> pump(WidgetTester tester) async {
    final messenger = tester.binding.defaultBinaryMessenger;
    // Players and the recorder do nothing here.
    messenger.setMockMethodCallHandler(
        const MethodChannel('xyz.luan/audioplayers'), (call) async {
      final id = (call.arguments as Map)['playerId'];
      final events = 'xyz.luan/audioplayers/events/$id';
      if (call.method == 'create') {
        messenger.setMockMethodCallHandler(
            MethodChannel(events), (_) async => null);
      } else if (call.method.startsWith('setSource')) {
        // The player waits for this.
        scheduleMicrotask(() => messenger.handlePlatformMessage(
              events,
              const StandardMethodCodec().encodeSuccessEnvelope(
                  {'event': 'audio.onPrepared', 'value': true}),
              (_) {},
            ));
      }
      return null;
    });
    for (final name in [
      'xyz.luan/audioplayers.global',
      'xyz.luan/audioplayers.global/events',
      'xyz.canardoux.flutter_sound_recorder',
      'com.luna.mobile/voice_audio',
    ]) {
      messenger.setMockMethodCallHandler(
          MethodChannel(name), (call) async => null);
    }
    SharedPreferences.setMockInitialValues({'audio_consent_v1': ['groq']});
    FlutterSecureStorage.setMockInitialValues({});
    service = FakeGuardService();
    permissions = _Permissions();
    container = ProviderContainer(overrides: [
      appControllerProvider.overrideWith(_Controller.new),
      notificationServiceProvider.overrideWithValue(NotificationService()),
      foregroundGuardProvider
          .overrideWithValue(ForegroundGuard(service: service)),
      appPermissionsProvider.overrideWithValue(permissions),
    ]);
    addTearDown(container.dispose);
    app = container.read(appControllerProvider.notifier) as _Controller;
    final prefs = container.read(voicePreferencesProvider.notifier);
    await prefs.ensureLoaded();
    await prefs.setSttProvider('groq');
    // Waits for a tap, so the test needs no microphone.
    await prefs.setInputMode(VoiceInputMode.tap);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: const MaterialApp(home: ChatScreen()),
    ));
    await tester.pump();
  }

  /// The orb never stops moving, so pumpAndSettle would not return.
  Future<void> pumpAWhile(WidgetTester tester) async {
    for (var i = 0; i < 20; i++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
  }

  testWidgets('Retry starts voice mode once the setup is complete',
      (tester) async {
    await pump(tester);
    app.enterVoiceMode();
    await pumpAWhile(tester);
    expect(state().voiceModeState, VoiceModeState.error);
    expect(state().voiceModeError, contains('Groq API key'));
    expect(permissions.asked, isEmpty);
    expect(service.log, isEmpty);

    // Still nothing entered: the same answer, not silence.
    await tester.tap(find.text('Retry'));
    await pumpAWhile(tester);
    expect(state().voiceModeError, contains('Groq API key'));

    await container
        .read(voicePreferencesProvider.notifier)
        .setApiKey('groq', 'k');
    permissions.micProblem = 'no microphone';
    await tester.tap(find.text('Retry'));
    await pumpAWhile(tester);
    expect(state().voiceModeError, 'no microphone');
    expect(permissions.asked, ['microphone']);
    expect(service.log, isEmpty, reason: 'not without the permission');

    permissions.micProblem = null;
    await tester.tap(find.text('Retry'));
    await pumpAWhile(tester);
    expect(permissions.asked, ['microphone', 'microphone', 'notifications']);
    expect(state().voiceModeState, VoiceModeState.idle);
    expect(service.log, ['start voice']);
    await tester.pumpWidget(const SizedBox());
    await pumpAWhile(tester);
  });

  testWidgets('leaving the chat screen stops the service', (tester) async {
    await pump(tester);
    await container
        .read(voicePreferencesProvider.notifier)
        .setApiKey('groq', 'k');
    app.enterVoiceMode();
    await pumpAWhile(tester);
    expect(service.running, isTrue);
    await tester.pumpWidget(const SizedBox());
    await pumpAWhile(tester);
    expect(tester.takeException(), isNull);
    expect(state().isVoiceModeActive, isFalse);
    expect(service.running, isFalse);
  });
}

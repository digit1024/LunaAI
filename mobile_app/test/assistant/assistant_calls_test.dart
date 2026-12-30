import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:luna_mobile/application/app_controller.dart';
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/assistant/assistant_calls.dart';
import 'package:luna_mobile/assistant/assistant_platform.dart';
import 'package:luna_mobile/core/config/assistant_preferences.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:luna_mobile/data/http/scheduled_tasks_client.dart';
import 'package:luna_mobile/data/http/server_transport.dart';
import 'package:luna_mobile/data/ws/ws_dto.dart';
import 'package:luna_mobile/main.dart';
import 'package:luna_mobile/services/app_permissions.dart';
import 'package:luna_mobile/services/foreground_guard.dart';
import 'package:luna_mobile/services/notification_service.dart';
import 'package:luna_mobile/ui/screens/connecting_screen.dart';
import 'package:luna_mobile/ui/screens/settings_screen.dart';
import 'package:luna_mobile/ui/screens/voice_settings_screen.dart';
import 'package:luna_mobile/voice/voice_models.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../services/foreground_guard_test.dart' show FakeGuardService;
import '../voice/voice_e2e.dart' show FakeLunaServer, FakePhone, Say;

/// Android: gives a call out once, to the visible app on an unlocked phone.
class _Android extends AssistantPlatform {
  bool waiting = false;
  bool allowed = true;
  void Function()? _onCalled;

  @override
  void listen(void Function() onCalled) => _onCalled = onCalled;

  @override
  Future<Duration?> takeCall() async {
    if (!waiting || !allowed) return null;
    waiting = false;
    return const Duration(milliseconds: 100);
  }

  void call() {
    waiting = true;
    _onCalled?.call();
  }
}

class _Server extends FakeLunaServer {
  bool reachable = true;

  /// The connection is dead, but looks alive.
  bool dead = false;
  int connectMs = 50;
  int connects = 0;

  @override
  Future<void> connect(ServerConfig config) async {
    connects++;
    await Future<void>.delayed(Duration(milliseconds: connectMs));
    if (!reachable) {
      online = false;
      throw const ServerUnreachableException('down');
    }
    dead = false;
    return super.connect(config);
  }

  @override
  void send(ClientCommand command) {
    if (!dead) super.send(command);
  }

  Iterable<String> get types => commands.map((c) => c['type'] as String);
}

class _Controller extends AppController {
  int started = 0;

  /// The real one works on phones only.
  @override
  void startVoiceMode() {
    if (state.isVoiceModeActive) return;
    started++;
    state = state.copyWith(
      isVoiceModeActive: true,
      voiceModeState: VoiceModeState.idle,
      voiceModeError: null,
    );
  }
}

class _Permissions extends AppPermissions {
  String? problem;
  Completer<void>? question;

  @override
  Future<String?> microphoneProblem() async {
    await question?.future;
    return problem;
  }

  @override
  Future<bool> askForNotifications() async => false;
}

class _Notifications extends NotificationService {
  @override
  Future<void> init() async {}
}

void main() {
  late _Android android;
  var chats = <(String id, String title, bool internal)>[];
  Map<String, Object?>? tasks;
  setUp(() {
    chats = [];
    tasks = null;
  });

  late _Server server;
  late _Permissions permissions;
  late FakePhone phone;
  late ProviderContainer container;

  AppState state() => container.read(appControllerProvider);
  _Controller app() =>
      container.read(appControllerProvider.notifier) as _Controller;
  int micStarts() => phone.log.where((l) => l.endsWith('mic on')).length;

  Future<void> pass(WidgetTester tester, int ms) async {
    for (var t = 0; t < ms; t += 20) {
      await tester.binding.delayed(const Duration(milliseconds: 20));
      await tester.runAsync(() => Future<void>.delayed(Duration.zero));
      if (t % 100 == 0) await tester.pump();
    }
    await tester.pump();
  }

  void lifecycle(WidgetTester tester, {required bool visible}) {
    for (final s in visible
        ? [
            AppLifecycleState.hidden,
            AppLifecycleState.inactive,
            AppLifecycleState.resumed,
          ]
        : [
            AppLifecycleState.inactive,
            AppLifecycleState.hidden,
            AppLifecycleState.paused,
          ]) {
      tester.binding.handleAppLifecycleStateChanged(s);
    }
  }

  Future<void> start(
    WidgetTester tester, {
    bool calling = false,
    bool configured = true,
    bool key = true,
    bool ttsKey = true,
    bool consent = true,
    bool reachable = true,
    int connectMs = 50,
    VoiceInputMode mode = VoiceInputMode.handsFree,
    bool continues = false,
    String? last,
    int loadMs = 0,
  }) async {
    phone = FakePhone();
    await phone.installFor(tester);
    addTearDown(() => phone.log.clear());
    SharedPreferences.setMockInitialValues({
      if (configured) 'server_host': 'a.example',
      'server_port': 443,
      if (continues) 'assistant_chat': 'last',
      if (last != null) 'assistant_last_chat': last,
      if (consent) 'audio_consent_v1': ['groq'],
      'voice_prefs_v1': '{"inputMode":"${mode.name}",'
          '"stt":{"providerId":"groq"},"tts":{"providerId":"openrouter","modelId":"openrouter-gemini-3.8-flash-tts"}}',
    });
    FlutterSecureStorage.setMockInitialValues({
      if (configured) 'server_api_key': 'k',
      if (ttsKey) 'voice_api_key_openrouter': 'k',
      if (key) 'voice_api_key_groq': 'k',
    });
    android = _Android()..waiting = calling;
    server = _Server()
      ..reachable = reachable
      ..connectMs = connectMs
      ..loadMs = loadMs;
    server.listed.addAll([
      for (final (id, title, internal) in chats)
        {
          'id': id,
          'title': title,
          'internal': internal,
          'created_at': 0,
          'updated_at': 100 - chats.indexWhere((c) => c.$1 == id),
        },
    ]);
    for (final (id, _, _) in chats) {
      server.stored[id] = [
        {'id': 'u$id', 'role': 'user', 'content': 'Q $id', 'timestamp': 0},
        {'id': 'a$id', 'role': 'assistant', 'content': 'A', 'timestamp': 0},
      ];
    }
    server.stored['old'] = [
      {'id': '1', 'role': 'user', 'content': 'Stare pytanie', 'timestamp': 0},
    ];
    permissions = _Permissions();
    container = ProviderContainer(overrides: [
      appControllerProvider.overrideWith(_Controller.new),
      assistantPlatformProvider.overrideWithValue(android),
      wsClientProvider.overrideWithValue(server),
      notificationServiceProvider.overrideWithValue(_Notifications()),
      foregroundGuardProvider
          .overrideWithValue(ForegroundGuard(service: FakeGuardService())),
      appPermissionsProvider.overrideWithValue(permissions),
      scheduledTasksClientProvider.overrideWith((ref) => ScheduledTasksClient(
            ref.watch(serverConfigProvider),
            httpClient: MockClient((_) async => tasks == null
                ? http.Response('', 500)
                : http.Response.bytes(utf8.encode(jsonEncode(tasks)), 200)),
          )),
    ]);
    container.read(assistantPreferencesProvider);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await http.runWithClient(
      () => tester.pumpWidget(UncontrolledProviderScope(
        container: container,
        child: const LunaApp(),
      )),
      () => MockClient((_) async => http.Response('', 500)),
    );
  }

  Future<void> end(WidgetTester tester) async {
    app().stopVoiceMode();
    await pass(tester, 300);
    await tester.pumpWidget(const SizedBox());
    await pass(tester, 500);
    container.dispose();
    await pass(tester, 100);
  }

  void expectListening() {
    expect(state().isVoiceModeActive, isTrue);
    expect(state().voiceModeState, VoiceModeState.listening);
    expect(app().started, 1);
    expect(micStarts(), 1);
    expect(state().pane, ActivePane.chat);
    expect(state().activeConversation, isNull);
    expect(state().chatMessages, isEmpty);
    expect(server.types, isNot(contains('start_conversation')));
    expect(server.types, isNot(contains('send_message')));
  }

  testWidgets('cold start', (tester) async {
    await start(tester, calling: true);
    await pass(tester, 2500);
    expectListening();

    // Leaving it stays in the new chat, back leads to the list.
    app().stopVoiceMode();
    await pass(tester, 300);
    expect(state().pane, ActivePane.chat);
    expect(state().activeConversation, isNull);
    await tester.binding.handlePopRoute();
    await pass(tester, 300);
    expect(state().pane, ActivePane.conversations);
    await end(tester);
  });

  testWidgets('a normal start is not a call', (tester) async {
    await start(tester);
    await pass(tester, 3000);
    expect(app().started, 0);
    // Coming back, also from the list of recent apps, is none either.
    lifecycle(tester, visible: false);
    await pass(tester, 500);
    lifecycle(tester, visible: true);
    await pass(tester, 2000);
    expect(app().started, 0);
    await end(tester);
  });

  testWidgets('warm start, over other screens and an open chat',
      (tester) async {
    await start(tester);
    await pass(tester, 1500);
    app().selectConversation('old');
    await pass(tester, 300);
    expect(state().activeConversation?.id, 'old');
    container.read(appNavigatorKeyProvider).currentState!.push(
        MaterialPageRoute<void>(builder: (_) => const SettingsScreen()));
    await pass(tester, 500);
    expect(find.byType(SettingsScreen), findsOneWidget);

    lifecycle(tester, visible: false);
    await pass(tester, 1000);
    android.call();
    lifecycle(tester, visible: true);
    await pass(tester, 1500);
    expect(find.byType(SettingsScreen), findsNothing);
    expectListening();
    await end(tester);
  });

  testWidgets('called again and again', (tester) async {
    await start(tester);
    await pass(tester, 1500);
    android
      ..call()
      ..call();
    await pass(tester, 100);
    android.call();
    await pass(tester, 1500);
    expectListening();
    android.call();
    await pass(tester, 1500);
    expectListening();

    // After leaving, the next call is a new one.
    app().stopVoiceMode();
    await pass(tester, 500);
    expect(app().started, 1);
    android.call();
    await pass(tester, 1500);
    expect(app().started, 2);
    expect(state().voiceModeState, VoiceModeState.listening);
    await end(tester);
  });

  testWidgets('voice mode of another chat goes on', (tester) async {
    await start(tester);
    await pass(tester, 1500);
    app().selectConversation('old');
    await pass(tester, 300);
    app().startVoiceMode();
    await pass(tester, 1000);
    container.read(appNavigatorKeyProvider).currentState!.push(
        MaterialPageRoute<void>(builder: (_) => const VoiceSettingsScreen()));
    await pass(tester, 500);
    android.call();
    await pass(tester, 1500);
    expect(find.byType(VoiceSettingsScreen), findsNothing);
    expect(state().activeConversation?.id, 'old');
    expect(state().isVoiceModeActive, isTrue);
    expect(app().started, 1);
    expect(micStarts(), 1);
    await end(tester);
  });

  testWidgets('a reply goes on in another chat', (tester) async {
    await start(tester);
    await pass(tester, 1500);
    app().selectConversation('old');
    await pass(tester, 300);
    server.replies.add([Say('Długa stara odpowiedź. ' * 20)]);
    unawaited(app().sendPrompt('Pytanie'));
    await pass(tester, 1200);
    expect(state().streaming, isTrue);

    android.call();
    await pass(tester, 1500);
    expect(state().streaming, isFalse);
    expect(state().chatMessages, isEmpty);
    expect(state().voiceModeState, VoiceModeState.listening);
    // Nothing of it appears here, nor stops anything.
    await pass(tester, 6000);
    expect(state().chatMessages, isEmpty);
    expect(state().activeConversation, isNull);
    expect(server.types, isNot(contains('stop_streaming')));

    // The first message creates the chat, and its reply is shown.
    server.replies.add([Say('Nowa odpowiedź.')]);
    unawaited(app().sendPrompt('Nowe pytanie', voiceMode: true));
    await pass(tester, 2500);
    final sent =
        server.commands.lastWhere((c) => c['type'] == 'send_message');
    expect(sent['conversation_id'], isNull);
    expect(state().activeConversation?.id, startsWith('conv-'));
    expect(state().chatMessages.last.content, 'Nowa odpowiedź.');

    // The old chat can be opened as ever.
    app().stopVoiceMode();
    app().selectConversation('old');
    await pass(tester, 300);
    expect(state().activeConversation?.id, 'old');
    await end(tester);
  });

  testWidgets('a new chat that the server is still creating is left',
      (tester) async {
    await start(tester);
    await pass(tester, 1500);
    app().openUnsentChat();
    server.replies.add([Say('Odpowiedź, której nikt nie widzi.')]);
    unawaited(app().sendPrompt('Pierwsze'));
    android.call();
    await pass(tester, 3000);
    expect(state().activeConversation, isNull);
    expect(state().chatMessages, isEmpty);
    expect(state().voiceModeState, VoiceModeState.listening);
    await end(tester);
  });

  for (final mode in [VoiceInputMode.tap, VoiceInputMode.hold]) {
    testWidgets('${mode.name} mode waits for the user', (tester) async {
      await start(tester, calling: true, mode: mode);
      await pass(tester, 2500);
      expect(state().isVoiceModeActive, isTrue);
      expect(state().voiceModeState, VoiceModeState.idle);
      expect(micStarts(), 0);
      await end(tester);
    });
  }

  group('connection', () {
    testWidgets('a dead one is noticed and replaced', (tester) async {
      await start(tester);
      await pass(tester, 1500);
      server.dead = true;
      lifecycle(tester, visible: false);
      await pass(tester, 500);
      android.call();
      lifecycle(tester, visible: true);
      await pass(tester, 1000);
      expect(app().started, 0);
      expect(find.byType(ConnectingScreen), findsOneWidget,
          reason: 'the user sees why it takes longer');
      await pass(tester, 2000);
      expect(find.byType(ConnectingScreen), findsNothing);
      expectListening();
      expect(server.connects, 2);
      await end(tester);
    });

    testWidgets('a slow server at a cold start', (tester) async {
      await start(tester, calling: true, connectMs: 8000);
      await pass(tester, 7000);
      expect(app().started, 0);
      expect(find.byType(ConnectingScreen), findsOneWidget);
      await pass(tester, 3000);
      expectListening();
      await end(tester);
    });

    testWidgets('no server: says so, and nothing starts later',
        (tester) async {
      await start(tester);
      await pass(tester, 1500);
      server
        ..dead = true
        ..reachable = false;
      android.call();
      await pass(tester, 9000);
      expect(find.textContaining('can\'t be reached'), findsOneWidget);
      expect(find.byType(ConnectingScreen), findsNothing);
      server.reachable = true;
      lifecycle(tester, visible: false);
      lifecycle(tester, visible: true);
      await pass(tester, 3000);
      expect(state().connection, ConnectionStatus.online);
      expect(app().started, 0);
      await end(tester);
    });

    testWidgets('Try again after a failed start still answers the call',
        (tester) async {
      await start(tester, calling: true, reachable: false);
      await pass(tester, 6000);
      expect(state().startFailed, isTrue);
      server.reachable = true;
      await tester.tap(find.text('Try again'));
      await pass(tester, 2500);
      expectListening();
      await end(tester);
    });

    testWidgets('leaving the app while it waits ends the call',
        (tester) async {
      await start(tester, calling: true, connectMs: 3000);
      await pass(tester, 1000);
      lifecycle(tester, visible: false);
      await pass(tester, 4000);
      lifecycle(tester, visible: true);
      await pass(tester, 3000);
      expect(state().connection, ConnectionStatus.online);
      expect(app().started, 0);
      await end(tester);
    });
  });

  group('something is missing', () {
    testWidgets('a server: started once it is entered', (tester) async {
      await start(tester, calling: true, configured: false);
      await pass(tester, 1500);
      expect(state().pane, ActivePane.setup);
      expect(app().started, 0);
      unawaited(app().switchServer(const ServerConfig(
          host: 'b.example', port: 443, apiKey: 'k', profile: 'default')));
      await pass(tester, 2500);
      expectListening();
      await end(tester);
    });

    testWidgets('but not minutes later', (tester) async {
      await start(tester, calling: true, configured: false);
      await pass(tester, 1000);
      await tester.binding.delayed(const Duration(minutes: 3));
      unawaited(app().switchServer(const ServerConfig(
          host: 'b.example', port: 443, apiKey: 'k', profile: 'default')));
      await pass(tester, 2500);
      expect(state().connection, ConnectionStatus.online);
      expect(app().started, 0);
      await end(tester);
    });

    testWidgets('the key: shown, and asked for again after the settings',
        (tester) async {
      await start(tester, calling: true, key: false);
      await pass(tester, 2500);
      expect(state().voiceModeState, VoiceModeState.error);
      expect(state().voiceModeError, contains('API key'));
      await tester.tap(find.text('Settings'));
      await pass(tester, 500);
      await container
          .read(voicePreferencesProvider.notifier)
          .setApiKey('groq', 'k');
      expect(micStarts(), 0);
      container.read(appNavigatorKeyProvider).currentState!.pop();
      await pass(tester, 1500);
      expectListening();
      await end(tester);
    });

    testWidgets('a voice for the answers', (tester) async {
      await start(tester, calling: true, ttsKey: false);
      await pass(tester, 2500);
      expect(find.text('Voice replies need TTS'), findsOneWidget);
      expect(app().started, 0);
      await tester.tap(find.text('Set up'));
      await pass(tester, 700);
      await container
          .read(voicePreferencesProvider.notifier)
          .setApiKey('openrouter', 'k');
      container.read(appNavigatorKeyProvider).currentState!.pop();
      await pass(tester, 1500);
      expectListening();
      await end(tester);
    });

    testWidgets('consent: asked for, also when refused', (tester) async {
      await start(tester, calling: true, consent: false);
      await pass(tester, 2500);
      expect(find.text('Your voice leaves this phone'), findsOneWidget);
      // Another call does not take the question away.
      android.call();
      await pass(tester, 500);
      expect(find.text('Your voice leaves this phone'), findsOneWidget);
      expect(micStarts(), 0);
      await tester.tap(find.text('Not now'));
      await pass(tester, 1500);
      expect(state().isVoiceModeActive, isFalse);
      expect(micStarts(), 0);

      android.call();
      await pass(tester, 1500);
      await tester.tap(find.text('Agree'));
      await pass(tester, 1500);
      expect(state().voiceModeState, VoiceModeState.listening);
      expect(micStarts(), 1);
      await end(tester);
    });

    testWidgets('the microphone permission', (tester) async {
      await start(tester);
      await pass(tester, 1500);
      permissions.question = Completer<void>();
      android.call();
      await pass(tester, 1500);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await pass(tester, 5000);
      expect(micStarts(), 0);
      // Android answers a moment before the app is in front again.
      permissions.question!.complete();
      await pass(tester, 300);
      expect(micStarts(), 0);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await pass(tester, 1000);
      expectListening();
      await end(tester);
    });

    testWidgets('permission refused', (tester) async {
      await start(tester, calling: true);
      permissions.problem = 'Voice mode needs the microphone.';
      await pass(tester, 2500);
      expect(state().voiceModeState, VoiceModeState.error);
      expect(micStarts(), 0);
      await end(tester);
    });
  });

  testWidgets('no microphone when the phone is locked in between',
      (tester) async {
    await start(tester);
    await pass(tester, 1500);
    permissions.question = Completer<void>();
    android.call();
    await pass(tester, 1500);
    lifecycle(tester, visible: false);
    permissions.question!.complete();
    await pass(tester, 5000);
    expect(micStarts(), 0);
    expect(state().isVoiceModeActive, isFalse);
    lifecycle(tester, visible: true);
    await pass(tester, 2000);
    expect(micStarts(), 0);
    await end(tester);
  });

  testWidgets('Android holds a call back while the phone is locked',
      (tester) async {
    await start(tester);
    await pass(tester, 1500);
    android
      ..allowed = false
      ..call();
    await pass(tester, 2000);
    expect(app().started, 0);
    expect(state().pane, isNot(ActivePane.setup));
    await end(tester);
  });

  group('continues the last chat', () {
    Map<String, Object?> task(String id, String prompt, String lastRun) => {
          'id': id,
          'title': null,
          'prompt': prompt,
          'repeat': {'kind': 'daily', 'time': '08:00'},
          'schedule_text': 'Every day',
          'profile': null,
          'conversation_id': null,
          'conversation_title': null,
          'state': 'scheduled',
          'next_run_text': null,
          'last_run': {
            'status': 'ok',
            'text': 'today',
            'error': null,
            'conversation_id': lastRun,
          },
        };
    Map<String, Object?> taskList(List<Object> tasks) => {
          'timezone': 'UTC',
          'now': '2026-01-01T00:00',
          'default_profile': 'default',
          'profiles': ['default'],
          'tasks': tasks,
        };
    String? remembered() =>
        container.read(assistantPreferencesProvider).lastChatId;

    void expectListeningIn(String id) {
      expect(state().voiceModeState, VoiceModeState.listening);
      expect(state().activeConversation?.id, id);
      expect(app().started, 1);
      expect(micStarts(), 1);
    }

    testWidgets('at a cold start, not the newest one', (tester) async {
      chats = [('newest', 'N', false), ('mine', 'M', false)];
      await start(tester, calling: true, continues: true, last: 'mine');
      await pass(tester, 3000);
      expectListeningIn('mine');
      await pass(tester, 3000);
      expectListeningIn('mine');
      // The words go there.
      server.replies.add([Say('Dobrze.')]);
      unawaited(app().sendPrompt('Dalej', voiceMode: true));
      await pass(tester, 1500);
      expect(
          server.commands
              .lastWhere((c) => c['type'] == 'send_message')['conversation_id'],
          'mine');
      await end(tester);
    });

    testWidgets('listens only once it is loaded', (tester) async {
      chats = [('mine', 'M', false)];
      await start(tester, continues: true, last: 'mine', loadMs: 2500);
      await pass(tester, 4000);
      app().openConversations();
      await pass(tester, 300);
      app().selectConversation('mine');
      app().openUnsentChat();
      await pass(tester, 3000);
      android.call();
      await pass(tester, 1500);
      expect(micStarts(), 0);
      expect(find.byType(ConnectingScreen), findsOneWidget);
      await pass(tester, 3000);
      expect(find.byType(ConnectingScreen), findsNothing);
      expectListeningIn('mine');
      await end(tester);
    });

    testWidgets('while a different chat is open', (tester) async {
      chats = [('auto', 'A', false), ('mine', 'M', false)];
      await start(tester, continues: true, last: 'mine');
      await pass(tester, 2000);
      expect(state().activeConversation?.id, 'auto',
          reason: 'opened by the app itself, not by the user');
      expect(remembered(), 'mine');
      android.call();
      await pass(tester, 2000);
      expectListeningIn('mine');
      await end(tester);
    });

    testWidgets('remembers what the user opens and writes in',
        (tester) async {
      chats = [('a', 'A', false), ('internal', 'I', true)];
      await start(tester, continues: true);
      await pass(tester, 2000);
      expect(remembered(), isNull);
      app().selectConversation('internal');
      await pass(tester, 300);
      expect(remembered(), 'internal', reason: 'the user chose it');

      app().openUnsentChat();
      server.replies.add([Say('Cześć.')]);
      unawaited(app().sendPrompt('Nowy'));
      await pass(tester, 1500);
      final id = state().activeConversation!.id;
      expect(id, startsWith('conv-'));
      expect(remembered(), id);
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString('assistant_last_chat'), id);

      app().selectConversation('a');
      await pass(tester, 300);
      android.call();
      await pass(tester, 1500);
      expectListeningIn('a');
      await end(tester);
    });

    testWidgets('unknown: the newest that is nobody else\'s',
        (tester) async {
      final prompt = 'Podsumuj wiadomości z całego świata, z Polski i z '
          'Krakowa, a potem dodaj prognozę pogody na dziś i jutro';
      chats = [
        ('internal', 'I', true),
        ('today', 'Renamed by the user', false),
        ('yesterday', '${prompt.substring(0, 57)}...', false),
        ('mine', 'M', false),
        ('older', 'O', false),
      ];
      tasks = taskList([task('t', prompt, 'today')]);
      await start(tester, calling: true, continues: true);
      await pass(tester, 3000);
      expectListeningIn('mine');
      await end(tester);
    });

    testWidgets('unknown, and the tasks are too: a new chat',
        (tester) async {
      chats = [('perhaps a task', 'P', false)];
      await start(tester, calling: true, continues: true);
      await pass(tester, 3000);
      expectListening();
      await end(tester);
    });

    testWidgets('no chat at all: a new one', (tester) async {
      tasks = taskList([]);
      await start(tester, calling: true, continues: true);
      await pass(tester, 5000);
      expectListening();
      await end(tester);
    });

    testWidgets('deleted: a new one, and a word about it', (tester) async {
      chats = [('other', 'O', false)];
      await start(tester, calling: true, continues: true, last: 'gone');
      await pass(tester, 3000);
      expect(state().voiceModeState, VoiceModeState.listening);
      expect(state().activeConversation, isNull);
      expect(state().chatMessages, isEmpty);
      expect(state().pane, ActivePane.chat);
      expect(find.textContaining('could not be opened'), findsOneWidget);
      expect(remembered(), isNull);
      await end(tester);
    });

    testWidgets('one that does not load in time: a new one', (tester) async {
      chats = [('mine', 'M', false)];
      await start(tester,
          calling: true, continues: true, last: 'mine', loadMs: 20000);
      await pass(tester, 5000);
      expect(micStarts(), 0);
      await pass(tester, 3500);
      expect(state().voiceModeState, VoiceModeState.listening);
      expect(state().activeConversation, isNull);
      // It comes after all, and must not take over.
      await pass(tester, 15000);
      expect(state().activeConversation, isNull);
      expect(micStarts(), 1);
      await end(tester);
    });

    testWidgets('its reply is still arriving: nothing is cut',
        (tester) async {
      chats = [('mine', 'M', false)];
      await start(tester, continues: true);
      await pass(tester, 1500);
      app().selectConversation('mine');
      await pass(tester, 300);
      final reply = 'Długa odpowiedź na pytanie. ' * 12;
      server.replies.add([Say(reply)]);
      unawaited(app().sendPrompt('Pytanie'));
      await pass(tester, 1200);
      expect(state().streaming, isTrue);
      android.call();
      await pass(tester, 1000);
      expectListeningIn('mine');
      expect(state().streaming, isTrue);
      await pass(tester, 4000);
      expect(state().streaming, isFalse);
      expect(state().chatMessages.last.content, reply);
      expect(server.types, isNot(contains('stop_streaming')));
      await end(tester);
    });

    testWidgets('left in the middle of a reply and opened again',
        (tester) async {
      chats = [('mine', 'M', false)];
      await start(tester, continues: true);
      await pass(tester, 1500);
      app().selectConversation('mine');
      await pass(tester, 300);
      final reply = 'Długa odpowiedź na pytanie. ' * 20;
      server.replies.add([Say(reply)]);
      unawaited(app().sendPrompt('Pytanie'));
      await pass(tester, 1200);
      app().openUnsentChat();
      await pass(tester, 500);
      expect(state().streaming, isFalse);
      android.call();
      await pass(tester, 1000);
      expectListeningIn('mine');
      expect(state().streaming, isTrue, reason: 'the server still writes');
      await pass(tester, 6000);
      expect(state().streaming, isFalse);
      expect(state().chatMessages.last.content, reply);
      expect(server.types, isNot(contains('stop_streaming')));
      await end(tester);
    });

    testWidgets('another server: nothing is remembered', (tester) async {
      await start(tester, continues: true, last: 'mine');
      await pass(tester, 1500);
      expect(remembered(), 'mine');
      container.read(serverConfigProvider.notifier).updateApiKey('new');
      expect(remembered(), 'mine', reason: 'the same server');
      unawaited(app().switchServer(const ServerConfig(
          host: 'b.example', port: 443, apiKey: 'k', profile: 'default')));
      await pass(tester, 1500);
      expect(remembered(), isNull);
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString('assistant_last_chat'), isNull);
      await end(tester);
    });

    testWidgets('leaving the app while it loads starts nothing',
        (tester) async {
      chats = [('mine', 'M', false)];
      await start(tester,
          calling: true, continues: true, last: 'mine', loadMs: 2000);
      await pass(tester, 1000);
      lifecycle(tester, visible: false);
      await pass(tester, 3000);
      lifecycle(tester, visible: true);
      await pass(tester, 3000);
      expect(app().started, 0);
      expect(micStarts(), 0);
      await end(tester);
    });
  });
}

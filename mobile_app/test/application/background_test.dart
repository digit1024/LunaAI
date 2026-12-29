import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/application/app_controller.dart';
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:luna_mobile/data/http/server_transport.dart';
import 'package:luna_mobile/data/ws/luna_ws_client.dart';
import 'package:luna_mobile/data/ws/ws_dto.dart';
import 'package:luna_mobile/services/foreground_guard.dart';
import 'package:luna_mobile/services/notification_service.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../services/foreground_guard_test.dart' show FakeGuardService;

class _Notifications extends NotificationService {
  @override
  Future<void> init() async {}
  @override
  Future<void> showResponseNotification(
      {required String title, required String body}) async {}
}

/// A server connection driven by the test.
class _Socket extends LunaWsClient {
  final _events = StreamController<ServerEvent>.broadcast(sync: true);
  final sent = <String>[];
  int connects = 0;
  bool online = false;
  bool answers = true;
  bool reachable = true;

  @override
  Stream<ServerEvent> get events => _events.stream;
  @override
  bool get isConnected => online;

  @override
  Future<void> connect(ServerConfig config) async {
    connects++;
    if (!reachable) {
      online = false;
      throw const ServerUnreachableException('down');
    }
    online = true;
  }

  @override
  void send(ClientCommand command) {
    final json = command.toJson();
    final type = json['type'] as String;
    if (type == 'health_check') {
      if (answers) {
        scheduleMicrotask(() => _events.add(const HealthOkEvent(
            timestamp: 0, profile: 'default', staticToken: 't')));
      }
      return;
    }
    sent.add(type);
  }

  void event(ServerEvent e) => _events.add(e);
  void drop() {
    online = false;
    event(DisconnectedEvent());
  }
}

class _Controller extends AppController {
  void debugEnterVoiceMode() =>
      state = state.copyWith(isVoiceModeActive: true);
}

ConversationLoadedEvent loaded(String id) =>
    ConversationLoadedEvent(ConversationView.fromJson({
      'id': id,
      'title': 'Chat',
      'created_at': 0,
      'updated_at': 0,
      'messages': <Object>[],
    }));

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late _Socket socket;
  late FakeGuardService service;
  late ProviderContainer container;
  late _Controller app;

  AppState state() => container.read(appControllerProvider);
  /// startVoiceMode() works on phones only.
  void enterVoiceMode() => app.debugEnterVoiceMode();
  Future<void> settle() =>
      Future<void>.delayed(const Duration(milliseconds: 20));

  Future<void> launch() async {
    SharedPreferences.setMockInitialValues({'server_host': 'a.example'});
    FlutterSecureStorage.setMockInitialValues({'server_api_key': 'k'});
    socket = _Socket();
    service = FakeGuardService();
    container = ProviderContainer(overrides: [
      notificationServiceProvider.overrideWithValue(_Notifications()),
      foregroundGuardProvider
          .overrideWithValue(ForegroundGuard(service: service)),
      wsClientProvider.overrideWithValue(socket),
      appControllerProvider.overrideWith(_Controller.new),
    ]);
    addTearDown(container.dispose);
    app = container.read(appControllerProvider.notifier) as _Controller;
    await settle();
    expect(state().connection, ConnectionStatus.online);
    expect(service.log, isEmpty, reason: 'being connected is no reason');
    socket.sent.clear();
  }

  setUp(() async {
    await launch();
    socket.event(loaded('c1'));
  });

  for (final (name, end) in <(String, void Function())>[
    ('completion', () => socket.event(const ConversationCompleteEvent('c1'))),
    ('an error', () => socket.event(const ErrorEvent('no model'))),
    ('a stop from the server',
        () => socket.event(const StreamingStoppedEvent('c1'))),
    ('cancelling', () => app.stopStreaming(conversationId: 'c1')),
    ('a lost connection', () => socket.drop()),
    ('opening another chat', () => socket.event(loaded('c2'))),
    ('closing the app', () => app.releaseGuard()),
  ]) {
    test('the service runs until $name', () async {
      await app.sendPrompt('hi');
      socket.event(const StreamingStartedEvent('c1'));
      await settle();
      expect(service.running, isTrue);
      end();
      await settle();
      expect(service.log, ['start reply', 'stop']);
    });
  }

  test('a first message keeps it while the chat is created', () async {
    await launch(); // no chat yet
    await app.sendPrompt('hi');
    socket
      ..event(const ConversationCreatedEvent('c9'))
      ..event(loaded('c9'));
    await settle();
    expect(service.running, isTrue);
    socket.event(const ConversationCompleteEvent('c9'));
    await settle();
    expect(service.running, isFalse);
  });

  test('nothing starts when the message could not be sent', () async {
    socket.online = false;
    await app.sendPrompt('hi');
    await settle();
    expect(service.log, isEmpty);
  });

  test('Stop in the notification ends voice mode and the reply', () async {
    var micStopped = 0;
    enterVoiceMode();
    app
      ..onVoiceModeStopped = (() => micStopped++)
      ..startVoiceSession();
    await app.sendPrompt('hi', voiceMode: true);
    await settle();
    expect(service.log, ['start voice']);
    service.pressStop();
    await settle();
    expect(service.running, isFalse);
    expect(micStopped, 1);
    expect(state().isVoiceModeActive, isFalse);
    expect(socket.sent, contains('stop_streaming'));
  });

  group('voice mode', () {
    setUp(() => enterVoiceMode());

    test('no service before the checks passed', () async {
      app.setVoiceModeError('Add an API key');
      await settle();
      expect(service.log, isEmpty);
    });

    test('an error releases the microphone service, retry takes it back',
        () async {
      app.startVoiceSession();
      await settle();
      app.setVoiceModeError('Transcription failed');
      await settle();
      expect(service.log, ['start voice', 'stop']);
      app.setVoiceModeState(VoiceModeState.listening);
      await settle();
      expect(service.log.last, 'start voice');
    });

    test('leaving during a reply keeps the connection only', () async {
      app.startVoiceSession();
      await app.sendPrompt('hi', voiceMode: true);
      await settle();
      app.stopVoiceMode();
      await settle();
      expect(service.log, ['start voice', 'stop', 'start reply']);
    });

    test('a lost connection ends it and says why', () async {
      app.startVoiceSession();
      await settle();
      socket.drop();
      await settle();
      expect(service.running, isFalse);
      expect(state().isVoiceModeActive, isFalse);
      expect(state().infoMessage, contains('Voice mode ended'));
    });
  });

  test('a new chat that loads while the reply streams keeps the reply',
      () async {
    await launch(); // no chat yet
    await app.sendPrompt('Cześć');
    socket
      ..event(const ConversationCreatedEvent('c9'))
      ..event(const StreamingStartedEvent('c9'))
      ..event(const AssistantDeltaEvent('c9', 'Jasne! Już ', 0))
      // The answer to the app's own request, without the reply.
      ..event(ConversationLoadedEvent(ConversationView.fromJson({
        'id': 'c9',
        'title': 'Nowy',
        'messages': [
          {'id': 'u1', 'role': 'user', 'content': 'Cześć', 'timestamp': 0},
        ],
      })))
      ..event(const AssistantDeltaEvent('c9', 'sprawdzam. ', 1));
    List<String> replies() => [
          for (final m in state().chatMessages)
            if (m.bubbleType == BubbleType.assistant) m.content,
        ];
    expect(state().activeConversation?.id, 'c9');
    expect(state().streaming, isTrue);
    expect(replies(), ['Jasne! Już sprawdzam. ']);
    expect(
        state().chatMessages.where((m) => m.bubbleType == BubbleType.user),
        hasLength(1));
    socket
      ..event(const AssistantCompleteEvent('c9', 'Jasne! Już sprawdzam.', null))
      ..event(const ConversationCompleteEvent('c9'));
    expect(replies(), ['Jasne! Już sprawdzam.']);
    expect(state().streaming, isFalse);
  });

  group('returning to the app', () {
    test('a live connection reloads the chat', () async {
      app.setBackgrounded(true);
      app.setBackgrounded(false);
      await app.checkAndReconnect();
      expect(socket.connects, 1);
      expect(socket.sent, ['load_conversation']);
    });

    test('a reply in progress is left alone', () async {
      await app.sendPrompt('hi');
      socket.sent.clear();
      await app.checkAndReconnect();
      expect(socket.sent, isEmpty);
    });

    test('a dead connection that looks open is replaced', () async {
      await app.sendPrompt('hi');
      socket
        ..sent.clear()
        ..answers = false;
      final check = app.checkAndReconnect();
      await Future<void>.delayed(const Duration(milliseconds: 4100));
      await check;
      expect(socket.connects, 2);
      expect(socket.sent, contains('load_conversation'));
      await settle();
      expect(service.running, isFalse, reason: 'the reply may be over');

      // It is not: the server goes on sending.
      socket
        ..answers = true
        ..event(loaded('c1'))
        ..event(const AssistantDeltaEvent('c1', 'more', 1));
      await settle();
      expect(service.running, isTrue);
    });

    test('a dropped connection is reopened', () async {
      socket.drop();
      await app.checkAndReconnect();
      expect(socket.connects, 2);
      expect(socket.sent, contains('load_conversation'));
    });
  });
}

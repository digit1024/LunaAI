import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/assistant/assistant_calls.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:luna_mobile/data/ws/ws_dto.dart';
import 'package:luna_mobile/phone/phone_access.dart';
import 'package:luna_mobile/phone/phone_control.dart';
import 'package:luna_mobile/phone/phone_platform.dart';
import 'package:luna_mobile/phone/phone_request.dart';
import 'package:luna_mobile/ui/screens/phone_control_screen.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:shared_preferences/shared_preferences.dart';

class _Android extends PhonePlatform {
  final ran = <String>[];
  final allowed = <PhoneSource>{};
  bool grants = true;
  int asked = 0;

  @override
  Future<String?> run(PhoneRequest request) async {
    ran.add(request.method);
    if (request.arguments['name'] == 'Nope') {
      throw const PhoneException('There is no app called "Nope".');
    }
    return request.method == 'open_app' ? 'Spotify' : null;
  }

  @override
  Future<Object?> read(PhoneSource source, Map<String, Object?> arguments) async {
    ran.add('read ${source.name}');
    return [
      {'name': 'Ala', 'phones': ['1']},
    ];
  }

  @override
  Future<bool> isAllowed(PhoneSource source) async => allowed.contains(source);

  @override
  Future<bool> ask(PhoneSource source) async {
    asked++;
    // Notifications: the user decides on a screen of Android.
    if (grants && source != PhoneSource.notifications) allowed.add(source);
    return allowed.contains(source);
  }
}

void main() {
  late _Android android;
  late ProviderContainer container;

  Future<void> start(WidgetTester tester, {Widget home = const Text('home')}) async {
    android = _Android();
    container = ProviderContainer(
        overrides: [phonePlatformProvider.overrideWithValue(android)]);
    addTearDown(container.dispose);
    await container.read(phoneAccessProvider.notifier).ensureLoaded();
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        navigatorKey: container.read(appNavigatorKeyProvider),
        home: home,
      ),
    ));
    await tester.pumpAndSettle();
  }

  setUp(() {
    SharedPreferences.setMockInitialValues({});
    FlutterSecureStorage.setMockInitialValues({});
  });

  PhoneAccessNotifier access() => container.read(phoneAccessProvider.notifier);

  Future<ClientCommand?> call(Map<String, dynamic> params,
          {String name = 'phone', String id = 'c'}) =>
      container.read(phoneControlProvider).handle(
          ServerEvent.fromJson({
            'type': 'client_tool_call',
            'conversation_id': 'x',
            'call_id': id,
            'name': name,
            'params_json': params,
          }) as ClientToolCallEvent);

  const page = {'action': 'open_uri', 'value': 'https://example.org/?q=1'};

  testWidgets('nothing is offered or done before the user turns it on',
      (tester) async {
    await start(tester);
    expect(container.read(phoneAccessProvider).offer, isNull);
    for (final (name, params) in [
      ('phone', {'action': 'timer', 'value': '1m'}),
      ('phone_read', {'source': 'contacts', 'query': 'Ala'}),
    ]) {
      final answer = await call(params, name: name);
      expect(answer!.payload['is_error'], true);
    }
    expect(android.ran, isEmpty);
  });

  testWidgets('each permission counts for itself', (tester) async {
    await start(tester);
    await access().setSource(PhoneSource.contacts, true);
    expect(container.read(phoneAccessProvider).offer, {
      'read': ['contacts'],
    });
    final answer =
        await call({'source': 'contacts', 'query': 'Ala'}, name: 'phone_read');
    expect(jsonDecode(answer!.payload['content'] as String), {
      'contacts': [
        {'name': 'Ala', 'phones': ['1']},
      ],
    });
    final other = await call({'source': 'notifications'}, name: 'phone_read');
    expect(other!.payload['is_error'], true);
    expect(android.ran, ['read contacts']);
  });

  testWidgets('answers with what is known, or with the problem',
      (tester) async {
    await start(tester);
    await access().setActions(true);
    final opened = await call({'action': 'open_app', 'value': 'spotify'});
    expect(opened!.toJson(), {
      'type': 'client_tool_result',
      'call_id': 'c',
      'content': 'Opened Spotify.',
    });
    final missing = await call({'action': 'open_app', 'value': 'Nope'});
    expect(missing!.payload['content'], contains('no app called'));
    expect(missing.payload['is_error'], true);
  });

  testWidgets('a web page opens only after a yes', (tester) async {
    await start(tester);
    await access().setActions(true);
    var answer = call(page);
    await tester.pumpAndSettle();
    expect(find.text('Open example.org?'), findsOneWidget);
    expect(find.text('https://example.org/?q=1'), findsOneWidget);
    await tester.tap(find.text('Don\'t open'));
    await tester.pumpAndSettle();
    expect((await answer)!.payload['is_error'], true);
    expect(android.ran, isEmpty);

    answer = call(page);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Open'));
    await tester.pumpAndSettle();
    expect((await answer)!.payload.containsKey('is_error'), isFalse);
    expect(android.ran, ['open_uri']);
  });

  testWidgets('the question goes when nobody waits any more', (tester) async {
    await start(tester);
    await access().setActions(true);
    final answer = call(page);
    await tester.pumpAndSettle();
    container.read(phoneControlProvider).cancel('c');
    await tester.pumpAndSettle();
    expect(find.byType(AlertDialog), findsNothing);
    expect(find.text('home'), findsOneWidget);
    expect(await answer, isNull);
    expect(android.ran, isEmpty);
  });

  testWidgets('another server starts without any permission', (tester) async {
    await start(tester);
    await container.read(serverConfigProvider.notifier).ensureLoaded();
    await access().setActions(true);
    await access().setSource(PhoneSource.calendar, true);
    container.read(serverConfigProvider.notifier).updateHost('other.example');
    await tester.pumpAndSettle();
    expect(container.read(phoneAccessProvider).offer, isNull);
    final prefs = await SharedPreferences.getInstance();
    expect(prefs.getBool('phone_actions'), false);
    expect(prefs.getStringList('phone_sources'), isEmpty);
  });

  group('settings', () {
    Finder tile(String title) => find.widgetWithText(SwitchListTile, title);
    bool isOn(WidgetTester tester, String title) =>
        tester.widget<SwitchListTile>(tile(title)).value;

    testWidgets('reading needs an informed yes and Android\'s',
        (tester) async {
      await start(tester, home: const PhoneControlScreen());
      await tester.tap(tile('Contacts'));
      await tester.pumpAndSettle();
      expect(find.textContaining('passed to the AI service'), findsOneWidget);
      await tester.tap(find.text('Not now'));
      await tester.pumpAndSettle();
      expect(android.asked, 0);

      android.grants = false;
      await tester.tap(tile('Contacts'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Agree'));
      await tester.pumpAndSettle();
      expect(isOn(tester, 'Contacts'), isFalse);
      expect(find.text('Android does not allow it yet.'), findsOneWidget);

      android.grants = true;
      await tester.tap(tile('Contacts'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Agree'));
      await tester.pumpAndSettle();
      expect(isOn(tester, 'Contacts'), isTrue);
    });

    testWidgets('notifications turn on after a visit to Android\'s screen',
        (tester) async {
      await start(tester, home: const PhoneControlScreen());
      await tester.tap(tile('Notifications'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Agree'));
      await tester.pumpAndSettle();
      expect(isOn(tester, 'Notifications'), isFalse);

      android.allowed.add(PhoneSource.notifications);
      for (final s in [
        AppLifecycleState.inactive,
        AppLifecycleState.hidden,
        AppLifecycleState.paused,
        AppLifecycleState.hidden,
        AppLifecycleState.inactive,
        AppLifecycleState.resumed,
      ]) {
        tester.binding.handleAppLifecycleStateChanged(s);
      }
      await tester.pumpAndSettle();
      expect(isOn(tester, 'Notifications'), isTrue);
    });
  });
}

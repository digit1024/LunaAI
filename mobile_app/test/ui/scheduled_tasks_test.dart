import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:luna_mobile/application/app_controller.dart';
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:luna_mobile/data/http/scheduled_tasks_client.dart';
import 'package:luna_mobile/ui/screens/scheduled_tasks_screen.dart';

const config = ServerConfig(
    host: 'luna.example', port: 8443, apiKey: 'k', profile: 'default');

Map<String, dynamic> task(String id, String state, Map<String, dynamic> repeat,
        String text, {Map<String, dynamic>? lastRun, String? next}) =>
    {
      'id': id,
      'title': 'Task $id',
      'prompt': 'Do $id',
      'repeat': repeat,
      'schedule_text': text,
      'profile': null,
      'conversation_id': null,
      'conversation_title': null,
      'state': state,
      'next_run_text': next,
      'last_run': lastRun,
    };

final _tasks = [
  task('A', 'scheduled', {'kind': 'weekly', 'days': ['mon'], 'time': '09:00'},
      'Every Monday at 09:00',
      next: 'Tomorrow at 09:00',
      lastRun: {
        'status': 'failed',
        'text': 'Mon 21 Dec at 09:00',
        'error': 'Model not reachable',
        'conversation_id': 'c1',
      }),
  task('B', 'paused', {'kind': 'daily', 'time': '07:30'}, 'Every day at 07:30'),
];

class _Controller extends AppController {
  @override
  AppState build() => AppState.initial();
}

/// Fake server; records `METHOD path body`.
class _Server {
  final log = <String>[];
  String? nextError;

  ScheduledTasksClient get client => ScheduledTasksClient(config,
      httpClient: MockClient((r) async {
        final path = r.url.path.replaceFirst('/api/scheduled-tasks', '');
        if (r.method != 'GET') log.add('${r.method} $path ${r.body}'.trim());
        final error = nextError;
        if (error != null && r.method != 'GET') {
          return http.Response(jsonEncode({'error': error, 'code': 'x'}), 400);
        }
        return http.Response.bytes(
          utf8.encode(jsonEncode(r.method != 'GET'
              ? {}
              : {
                  'timezone': 'Europe/Warsaw',
                  'now': '2026-12-26T21:40',
                  'default_profile': 'main',
                  'profiles': ['main', 'coder'],
                  'tasks': _tasks,
                })),
          200,
        );
      }));
}

Future<_Server> pumpScreen(WidgetTester tester) async {
  tester.view.devicePixelRatio = 1;
  tester.view.physicalSize = const Size(400, 1100);
  addTearDown(tester.view.reset);
  final server = _Server();
  await tester.pumpWidget(ProviderScope(
    overrides: [
      appControllerProvider.overrideWith(_Controller.new),
      scheduledTasksClientProvider.overrideWithValue(server.client),
    ],
    child: const MaterialApp(home: ScheduledTasksScreen()),
  ));
  await tester.pumpAndSettle();
  return server;
}

/// Ends the refresh timer.
Future<void> close(WidgetTester tester) =>
    tester.pumpWidget(const SizedBox.shrink());

void main() {
  test('repeats round-trip in the shape the server expects', () {
    for (final json in <Map<String, dynamic>>[
      {'kind': 'once', 'at': '2026-12-27T09:00'},
      {'kind': 'hourly', 'minute': 5},
      {'kind': 'daily', 'time': '09:00'},
      {'kind': 'weekly', 'days': ['mon', 'fri'], 'time': '09:00'},
      {'kind': 'monthly', 'day': 15, 'time': '18:00'},
      {'kind': 'cron', 'expr': '*/10 * * * *'},
    ]) {
      expect(TaskRepeat.fromJson(json).toJson(), json);
    }
  });

  test('errors are readable', () async {
    Future<String> failure(MockClient mock) async {
      try {
        await ScheduledTasksClient(config, httpClient: mock).list();
        return 'no error';
      } on TaskApiException catch (e) {
        return e.message;
      }
    }

    expect(await failure(MockClient((_) async => http.Response('', 404))),
        contains('too old'));
    expect(
        await failure(
            MockClient((_) async => throw const SocketException('refused'))),
        "Can't reach the Luna server");
  });

  testWidgets('lists tasks and acts on them', (tester) async {
    final server = await pumpScreen(tester);
    expect(find.text('Every Monday at 09:00'), findsOneWidget);
    expect(find.text('Next: Tomorrow at 09:00'), findsOneWidget);
    expect(find.text('Model not reachable'), findsOneWidget);
    expect(find.text('Paused'), findsOneWidget);
    expect(find.text('Open chat'), findsOneWidget);

    for (final (label, call) in [
      ('Pause', 'POST /A/pause'),
      ('Resume', 'POST /B/resume'),
      ('Run now', 'POST /A/run'),
    ]) {
      server.log.clear();
      await tester.tap(find.text(label).first);
      await tester.pumpAndSettle();
      expect(server.log, [call]);
    }

    server.log.clear();
    await tester.tap(find.byType(PopupMenuButton<VoidCallback>).first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Delete'));
    await tester.pumpAndSettle();
    expect(server.log, isEmpty, reason: 'asks first');
    await tester.tap(find.widgetWithText(FilledButton, 'Delete'));
    await tester.pumpAndSettle();
    expect(server.log, ['DELETE /A']);
    await close(tester);
  });

  testWidgets('creates a weekly task; server errors stay on the form',
      (tester) async {
    final server = await pumpScreen(tester);
    await tester.tap(find.text('New task'));
    await tester.pumpAndSettle();

    await tester.tap(find.text('Save'));
    await tester.pumpAndSettle();
    expect(find.text('Describe what Luna should do'), findsOneWidget);
    expect(server.log, isEmpty);

    await tester.enterText(find.byType(TextField).first, 'Read my mail');
    await tester.tap(find.text('Weekly'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Fri'));
    server.nextError = 'Nope';
    await tester.tap(find.text('Save'));
    await tester.pumpAndSettle();
    expect(find.text('Nope'), findsOneWidget);

    server
      ..nextError = null
      ..log.clear();
    await tester.tap(find.text('Save'));
    await tester.pumpAndSettle();
    expect(find.text('Scheduled tasks'), findsOneWidget);
    final body = jsonDecode(server.log.single.substring('POST '.length).trim());
    expect(body, {
      'prompt': 'Read my mail',
      'title': null,
      'profile': null,
      'conversation_id': null,
      'repeat': {'kind': 'weekly', 'days': ['mon', 'fri'], 'time': '09:00'},
    });
    await close(tester);
  });

  testWidgets('editing starts from the task and every kind renders',
      (tester) async {
    final server = await pumpScreen(tester);
    await tester.tap(find.text('Task B'));
    await tester.pumpAndSettle();
    expect(find.text('Edit task'), findsOneWidget);
    expect(find.text('At 07:30'), findsOneWidget);
    for (final kind in ['Once', 'Hourly', 'Weekly', 'Monthly', 'Advanced', 'Daily']) {
      await tester.tap(find.text(kind));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull, reason: kind);
    }
    await tester.tap(find.text('Save'));
    await tester.pumpAndSettle();
    expect(server.log.single, startsWith('PUT /B '));
    expect(server.log.single, contains('"time":"07:30"'));
    await close(tester);
  });
}

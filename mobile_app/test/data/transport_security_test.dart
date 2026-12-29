import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:luna_mobile/data/http/file_client.dart';
import 'package:luna_mobile/data/http/mcp_client.dart';
import 'package:luna_mobile/data/http/scheduled_tasks_client.dart';
import 'package:luna_mobile/data/http/server_transport.dart';
import 'package:luna_mobile/data/ws/luna_ws_client.dart';

/// Every client against a real server that has no TLS, like a Luna server
/// without a reverse proxy.
void main() {
  late HttpServer server;
  late List<String> requests;
  late ServerConfig config;
  late File file;

  setUp(() async {
    server = await HttpServer.bind(InternetAddress.anyIPv4, 0);
    requests = [];
    server.listen((request) async {
      requests.add('${request.uri.path} ${request.headers.value('x-api-key')}');
      if (WebSocketTransformer.isUpgradeRequest(request)) {
        await WebSocketTransformer.upgrade(request);
        return;
      }
      await request.drain<void>();
      request.response
        ..headers.contentType = ContentType.json
        ..write(jsonEncode({
          'uid': 'u',
          'stored_path': '/u',
          'servers': <Object>[],
          'timezone': 'UTC',
          'now': '',
          'default_profile': 'default',
          'profiles': <String>[],
          'tasks': <Object>[],
        }));
      await request.response.close();
    });
    // Reaches this machine without being a loopback name.
    config = ServerConfig(
      host: '0.0.0.0',
      port: server.port,
      apiKey: 'secret',
      profile: 'default',
    );
    final dir = await Directory.systemTemp.createTemp('luna_transport');
    addTearDown(() => dir.delete(recursive: true));
    file = await File('${dir.path}/a.txt').writeAsString('hello');
  });

  tearDown(() => server.close(force: true));

  Future<void> connect(ServerConfig config) async {
    final client = LunaWsClient();
    addTearDown(client.dispose);
    await client.connect(config);
  }

  final clients = <String, Future<void> Function(ServerConfig)>{
    'websocket': connect,
    'upload': (c) => FileClient(c).uploadFile(file),
    'remove upload': (c) => FileClient(c).removeFile('u'),
    'plugin list': (c) => FileClient(c).listMcpServers(),
    'plugins': (c) => McpClient(c).listServers(),
    'scheduled tasks': (c) => ScheduledTasksClient(c).list(),
  };

  for (final MapEntry(key: name, value: call) in clients.entries) {
    test('$name: nothing is sent in plain text by default', () async {
      Object? error;
      try {
        await call(config);
      } catch (e) {
        error = e;
      }
      expect(error.toString(), contains(kAllowUnencryptedLabel));
      expect(error.toString(), contains('encrypted connection to 0.0.0.0'));
      expect(requests, isEmpty);
    });

    test('$name: plain text works once allowed', () async {
      await call(config.copyWith(allowUnencrypted: true));
      expect(requests.single, endsWith(' secret'));
    });

    test('$name: plain text works on loopback', () async {
      await call(config.copyWith(host: '127.0.0.1'));
      expect(requests, hasLength(1));
    });
  }

  test('an attempt that was given up does not open a connection', () async {
    final client = LunaWsClient();
    addTearDown(client.dispose);
    final local = config.copyWith(host: '127.0.0.1');
    final pending = client.connect(local);
    client.cancelConnect();
    await expectLater(pending, throwsStateError);
    expect(client.isConnected, isFalse);
    await client.connect(local);
    expect(client.isConnected, isTrue);
  });

  test('a refused connection does not suggest giving up encryption', () async {
    await server.close(force: true);
    await expectLater(
      connect(config),
      throwsA(isA<ServerUnreachableException>().having((e) => e.message,
          'message', isNot(contains(kAllowUnencryptedLabel)))),
    );
  });

  test('a rejected API key is named as the problem', () async {
    final strict = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => strict.close(force: true));
    strict.listen((request) {
      request.response.statusCode = HttpStatus.unauthorized;
      request.response.close();
    });
    await expectLater(
      connect(config.copyWith(host: '127.0.0.1', port: strict.port)),
      throwsA(isA<ServerUnreachableException>()
          .having((e) => e.message, 'message', contains('API key'))),
    );
  });

  test('a problem with the local file is not blamed on the server', () async {
    await expectLater(
      FileClient(config).uploadFile(File('${file.path}.missing')),
      throwsA(isA<FileSystemException>()),
    );
  });
}

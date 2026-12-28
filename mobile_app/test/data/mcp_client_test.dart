import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:luna_mobile/data/http/mcp_client.dart';
import 'package:luna_mobile/data/http/mcp_dto.dart';

const config = ServerConfig(
  host: 'luna.example',
  port: 8443,
  apiKey: 'k',
  profile: 'default',
);

/// The user turned on "Allow unencrypted connection".
final plainTextConfig = config.copyWith(allowUnencrypted: true);

const entryJson =
    '{"name":"notion","status":"connected","tool_count":1,"tools":["a"]}';

/// Records the schemes requested; [https] answers HTTPS requests (null =
/// connection error), HTTP requests always get a valid entry.
(McpClient, List<String>) clientWith(
  http.Response? Function() https, {
  ServerConfig server = config,
}) {
  final schemes = <String>[];
  final mock = MockClient((request) async {
    schemes.add(request.url.scheme);
    expect(request.headers['x-api-key'], 'k');
    if (request.url.scheme == 'https') {
      final response = https();
      if (response == null) {
        throw const SocketException('connection refused');
      }
      return response;
    }
    return http.Response(entryJson, 200);
  });
  return (McpClient(server, httpClient: mock), schemes);
}

void main() {
  test('connection error over HTTPS falls back to HTTP when allowed', () async {
    final (client, schemes) =
        clientWith(() => null, server: plainTextConfig);
    final info = await client.restart('notion');
    expect(info.status, MCPServerStatusEnum.connected);
    expect(schemes, ['https', 'http']);
  });

  test('connection error over HTTPS never falls back by default', () async {
    final (client, schemes) = clientWith(() => null);
    await expectLater(
      client.restart('notion'),
      throwsA(
          isA<McpApiException>().having((e) => e.code, 'code', 'transport')),
    );
    expect(schemes, ['https']);
  });

  test('API error over HTTPS is final', () async {
    final (client, schemes) = clientWith(() => http.Response(
        '{"error":"no app redirect","code":"redirect_not_registered"}', 409));
    await expectLater(
      client.oauthStart('notion', OAuthRedirectKind.app),
      throwsA(isA<McpApiException>()
          .having((e) => e.code, 'code', 'redirect_not_registered')
          .having((e) => e.statusCode, 'statusCode', 409)),
    );
    expect(schemes, ['https']);
  });

  test('2xx with an unparsable body over HTTPS is final', () async {
    final (client, schemes) =
        clientWith(() => http.Response('<html>proxy</html>', 200));
    await expectLater(
      client.oauthComplete('luna://oauth/callback?code=1&state=s'),
      throwsA(isA<McpApiException>()
          .having((e) => e.code, 'code', 'invalid_response')),
    );
    expect(schemes, ['https']);
  });

  test('no response on either scheme is a transport error', () async {
    final mock = MockClient((_) async => throw const SocketException('down'));
    final client = McpClient(config, httpClient: mock);
    await expectLater(
      client.oauthCancel('notion'),
      throwsA(isA<McpApiException>().having((e) => e.code, 'code', 'transport')),
    );
  });

  test('sends the redirect kind and callback URL', () async {
    final bodies = <String>[];
    final mock = MockClient((request) async {
      bodies.add('${request.url.path} ${request.body}');
      if (request.url.path.endsWith('/oauth/start')) {
        return http.Response(
            '{"flow_id":"f","authorization_url":"https://a/x","redirect_uri":"luna://oauth/callback"}',
            200);
      }
      return http.Response(entryJson, 200);
    });
    final client = McpClient(config, httpClient: mock);
    await client.oauthStart('my server', OAuthRedirectKind.paste);
    await client.oauthComplete('luna://oauth/callback?code=1');
    expect(bodies, [
      '/api/mcp-servers/my%20server/oauth/start {"redirect_kind":"paste"}',
      '/api/mcp-servers/oauth/complete {"callback_url":"luna://oauth/callback?code=1"}',
    ]);
  });

  test('management requests: method, path and body', () async {
    final seen = <String>[];
    final mock = MockClient((request) async {
      seen.add('${request.method} ${request.url.path} ${request.body}');
      final path = request.url.path;
      if (path == '/api/mcp-gallery') {
        return http.Response(
            '[{"id":"dw","display_name":"DeepWiki","url":"https://mcp.deepwiki.com/mcp","auth":"none","description":"d","docs_url":"u","installed":false}]',
            200);
      }
      if (path.endsWith('/probe')) {
        return http.Response(
            '{"result":"needs_headers","suggested_name":"x","suggested_display_name":"X"}',
            200);
      }
      if (request.method == 'DELETE') return http.Response('', 204);
      if (request.method == 'POST') {
        return http.Response(
            '{"name":"x","status":"needs_auth","profiles_with_access":["default"],"profiles_without_access":[]}',
            201);
      }
      return http.Response(entryJson, 200);
    });
    final client = McpClient(config, httpClient: mock);

    final gallery = await client.gallery();
    expect(gallery.single.displayName, 'DeepWiki');

    final probe = await client.probe('https://x.example/mcp',
        headers: {'Authorization': 'Bearer k'});
    expect(probe.result, McpProbeKind.needsHeaders);

    final added = await client.addServer(const McpAddRequest(
      name: 'x',
      url: 'https://x.example/mcp',
      enableForProfiles: ['default'],
    ));
    expect(added.server.status, MCPServerStatusEnum.needsAuth);
    expect(added.profilesWithAccess, ['default']);

    await client.patchServer('x', disabled: true, headers: {'X-Old': null});
    await client.deleteServer('x');

    expect(seen, [
      'GET /api/mcp-gallery ',
      'POST /api/mcp-servers/probe {"url":"https://x.example/mcp","headers":{"Authorization":"Bearer k"}}',
      'POST /api/mcp-servers {"name":"x","url":"https://x.example/mcp","enable_for_profiles":["default"]}',
      'PATCH /api/mcp-servers/x {"disabled":true,"headers":{"X-Old":null}}',
      'DELETE /api/mcp-servers/x ',
    ]);
  });

  test('DELETE error is surfaced', () async {
    final mock = MockClient((_) async => http.Response(
        '{"error":"x","code":"not_editable"}', 409));
    final client = McpClient(config, httpClient: mock);
    await expectLater(
      client.deleteServer('sys'),
      throwsA(isA<McpApiException>().having((e) => e.code, 'code', 'not_editable')),
    );
  });
}

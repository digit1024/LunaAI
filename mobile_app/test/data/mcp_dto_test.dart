import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/data/http/mcp_dto.dart';
import 'package:luna_mobile/data/ws/ws_dto.dart';

void main() {
  test('parses every known MCP status and falls back to unknown', () {
    const cases = {
      'connecting': MCPServerStatusEnum.connecting,
      'connected': MCPServerStatusEnum.connected,
      'needs_auth': MCPServerStatusEnum.needsAuth,
      'authorizing': MCPServerStatusEnum.authorizing,
      'auth_expired': MCPServerStatusEnum.authExpired,
      'failed': MCPServerStatusEnum.failed,
      'disabled': MCPServerStatusEnum.disabled,
      'something_new': MCPServerStatusEnum.unknown,
    };
    cases.forEach((raw, expected) {
      expect(MCPServerStatusEnum.parse(raw), expected, reason: raw);
    });
    expect(MCPServerStatusEnum.parse(null), MCPServerStatusEnum.unknown);
  });

  test('parses list with new optional fields and legacy entries', () {
    final resp = MCPServersResponse.fromJson({
      'servers': [
        {'name': 'fs', 'tool_count': 2, 'tools': ['a', 'b'], 'status': 'connected'},
        {'name': 'bad', 'tool_count': 0, 'status': 'failed', 'error': 'boom'},
        {
          'name': 'dw',
          'display_name': 'DeepWiki',
          'transport': 'http',
          'auth': 'none',
          'url': 'https://mcp.deepwiki.com/mcp',
          'tool_count': 3,
          'tools': [],
          'status': 'connected',
        },
        {'name': 'notion', 'transport': 'http', 'auth': 'oauth', 'status': 'needs_auth'},
      ],
    });
    expect(resp.servers, hasLength(4));
    expect(resp.servers[0].transport, isNull);
    expect(resp.servers[0].label, 'fs');
    expect(resp.servers[1].status, MCPServerStatusEnum.failed);
    expect(resp.servers[1].error, 'boom');
    expect(resp.servers[2].label, 'DeepWiki');
    expect(resp.servers[2].isRemote, isTrue);
    expect(resp.servers[2].url, 'https://mcp.deepwiki.com/mcp');
    expect(resp.servers[3].status, MCPServerStatusEnum.needsAuth);
    expect(resp.servers[3].status, isNot(MCPServerStatusEnum.connected));
  });

  // ---- Tester-added (PR1 verification) ----
  test('unknown/odd statuses never map to connected', () {
    for (final raw in ['foo', 'CONNECTED', 'Connected', '', 'needsAuth', 'sse']) {
      final s = MCPServerInfo.fromJson({'name': 'x', 'status': raw}).status;
      expect(s, MCPServerStatusEnum.unknown, reason: raw);
    }
    final missing = MCPServerInfo.fromJson({'name': 'x'});
    expect(missing.status, MCPServerStatusEnum.unknown);
    expect(missing.status, isNot(MCPServerStatusEnum.connected));
    expect(missing.toolCount, 0);
    expect(missing.tools, isEmpty);
  });

  test('disabled entry and empty display_name fall back to name', () {
    final s = MCPServerInfo.fromJson({
      'name': 'off',
      'display_name': '',
      'transport': 'stdio',
      'auth': 'none',
      'status': 'disabled',
    });
    expect(s.status, MCPServerStatusEnum.disabled);
    expect(s.label, 'off');
    expect(s.isRemote, isFalse);
    expect(s.url, isNull);
  });

  // ---- OAuth fields, start response, API errors, WS events ----
  test('parses oauth fields', () {
    final s = MCPServerInfo.fromJson({
      'name': 'notion',
      'transport': 'http',
      'auth': 'oauth',
      'url': 'https://mcp.notion.com/mcp',
      'status': 'connected',
      'account_label': 'ana@example.com',
      'scopes': ['read', 'write'],
      'expires_at': 1767000000,
    });
    expect(s.isOAuth, isTrue);
    expect(s.accountLabel, 'ana@example.com');
    expect(s.scopes, ['read', 'write']);
    expect(s.expiresAt, 1767000000);
    expect(s.host, 'mcp.notion.com');

    final plain = MCPServerInfo.fromJson({'name': 'fs', 'status': 'connected'});
    expect(plain.isOAuth, isFalse);
    expect(plain.scopes, isEmpty);
    expect(plain.accountLabel, isNull);
    expect(plain.host, 'fs');
  });

  test('parses oauth start response', () {
    final start = OAuthStart.fromJson({
      'flow_id': 'f1',
      'authorization_url': 'https://auth/x',
      'redirect_uri': 'luna://oauth/callback',
      'issuer': 'https://auth',
      'expires_at': 10,
    });
    expect(start.flowId, 'f1');
    expect(start.authorizationUrl, 'https://auth/x');
    expect(start.redirectUri, 'luna://oauth/callback');
    expect(start.issuer, 'https://auth');
    expect(start.expiresAt, 10);
  });

  test('parses API errors, tolerating non-JSON bodies', () {
    final e = McpApiException.fromResponse(
        409, '{"error":"not registered","code":"redirect_not_registered"}');
    expect(e.code, 'redirect_not_registered');
    expect(e.message, 'not registered');
    expect(e.statusCode, 409);

    final raw = McpApiException.fromResponse(502, 'Bad Gateway');
    expect(raw.code, 'http_502');
    expect(raw.message, 'Bad Gateway');
  });

  test('friendly error copy', () {
    String f(String code) =>
        mcpFriendlyError(code, label: 'Notion', host: 'mcp.x.com', message: 'raw');
    expect(f('denied'), "Permission was declined. Luna can't use Notion tools.");
    expect(f('expired'), 'Sign-in link expired. Start again.');
    expect(f('unknown_state'), 'Sign-in link expired. Start again.');
    expect(f('registration_failed'),
        "Notion doesn't allow automatic sign-up. Add a client_id to the server config.");
    expect(f('connect_failed'),
        "Can't reach mcp.x.com — check the URL or your network.");
    expect(f('other'), 'raw');
    expect(
        mcpFriendlyError('other', label: 'N', host: 'h', message: ''),
        'Something went wrong.');
  });

  test('parses MCP WebSocket events', () {
    final updated = ServerEvent.fromJson({
      'type': 'mcp_server_updated',
      'server': {
        'name': 'notion',
        'status': 'auth_expired',
        'tool_count': 2,
        'tools': ['a', 'b'],
      },
    });
    expect(updated, isA<McpServerUpdatedEvent>());
    final server = (updated as McpServerUpdatedEvent).server;
    expect(server.name, 'notion');
    expect(server.status, MCPServerStatusEnum.authExpired);
    expect(server.tools, ['a', 'b']);

    final removed =
        ServerEvent.fromJson({'type': 'mcp_server_removed', 'name': 'gh'});
    expect(removed, isA<McpServerRemovedEvent>());
    expect((removed as McpServerRemovedEvent).name, 'gh');

    expect(ServerEvent.fromJson({'type': 'mcp_server_updated'}),
        isA<UnknownEvent>());
  });
}

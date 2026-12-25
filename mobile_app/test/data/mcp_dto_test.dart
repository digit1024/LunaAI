import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/data/http/mcp_dto.dart';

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
}

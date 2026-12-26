import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/application/mcp_add.dart';
import 'package:luna_mobile/data/http/mcp_dto.dart';

import 'mcp_fakes.dart';

void main() {
  group('add server', () {
    test('no-auth add inserts the entry without signing in', () async {
      final h = Harness();
      h.mcp.setServers([entry('connected', name: 'fs', tools: 1)]);

      final result = await h.mcp.addServer(
        const McpAddRequest(
          name: 'deepwiki',
          url: 'https://mcp.deepwiki.com/mcp',
          enableForProfiles: ['default'],
        ),
        authorize: false,
      );

      expect(result.server.name, 'deepwiki');
      expect(h.last.servers.map((s) => s.name), ['fs', 'deepwiki']);
      expect(h.api.calls, ['add:deepwiki']);
      expect(h.api.lastAdd!.enableForProfiles, ['default']);
      expect(h.webAuth.urls, isEmpty);
    });

    test('OAuth add starts sign-in right away', () async {
      final h = Harness();
      h.mcp.setServers(const []);
      h.api.addResult = entry('needs_auth');

      await h.mcp.addServer(
        const McpAddRequest(name: 'notion', url: 'https://mcp.notion.com/mcp'),
        authorize: true,
      );
      await pumpEventQueue();

      expect(h.api.calls, [
        'add:notion',
        'start:notion:app',
        'complete:luna://oauth/callback?code=abc&state=s1',
      ]);
      expect(h.webAuth.urls, hasLength(1));
      expect(h.server('notion').status, MCPServerStatusEnum.connected);
      expect(h.infos, ['Notion connected · 14 tools ready']);
    });

    test('authorize is skipped when the added server is already connected',
        () async {
      final h = Harness();
      await h.mcp.addServer(
        const McpAddRequest(name: 'x', url: 'https://x.example/mcp'),
        authorize: true,
      );
      await pumpEventQueue();
      expect(h.api.calls, ['add:x']);
    });

    test('API errors are rethrown for the form', () async {
      final h = Harness();
      h.api.addError = const McpApiException('name_taken', 'exists');
      await expectLater(
        h.mcp.addServer(
          const McpAddRequest(name: 'x', url: 'https://x.example/mcp'),
        ),
        throwsA(isA<McpApiException>().having((e) => e.code, 'code', 'name_taken')),
      );
      expect(h.last.servers, isEmpty);
    });
  });

  group('remove / disable', () {
    test('remove deletes and drops the entry', () async {
      final h = Harness();
      h.mcp.setServers([entry('connected'), entry('failed', name: 'gh')]);
      await h.mcp.remove('gh');
      expect(h.api.calls, ['delete:gh']);
      expect(h.last.servers.map((s) => s.name), ['notion']);
    });

    test('remove failure shows a card error and keeps the entry', () async {
      final h = Harness();
      h.mcp.setServers([entry('connected', name: 'sys')]);
      h.api.deleteError = const McpApiException('not_editable', 'nope');
      await h.mcp.remove('sys');
      expect(h.last.servers, hasLength(1));
      expect(h.last.errors['sys']!.code, 'not_editable');
      expect(h.last.errors['sys']!.message,
          "sys is defined outside mcp_config.json and can't be changed from the app");
    });

    test('disable and enable patch the server', () async {
      final h = Harness();
      h.mcp.setServers([entry('connected')]);
      await h.mcp.setDisabled('notion', true);
      expect(h.server('notion').status, MCPServerStatusEnum.disabled);
      await h.mcp.setDisabled('notion', false);
      expect(h.server('notion').status, MCPServerStatusEnum.connected);
      expect(h.api.patches.map((p) => p['disabled']), [true, false]);
    });
  });

  group('probe', () {
    test('needs_headers → re-probe with the headers', () async {
      final api = FakeApi()
        ..probeResults = const [
          McpProbeResult(result: McpProbeKind.needsHeaders, error: '401'),
          McpProbeResult(
            result: McpProbeKind.noAuth,
            toolCount: 4,
            suggestedName: 'apify',
            suggestedDisplayName: 'Apify',
          ),
        ];
      final probe = McpProbeController(() => api);

      await probe.probe(' https://mcp.apify.com/mcp ');
      expect(probe.phase, McpProbePhase.done);
      expect(probe.result!.result, McpProbeKind.needsHeaders);

      await probe.probe(probe.url,
          headers: {'Authorization': 'Bearer k'});
      expect(probe.result!.result, McpProbeKind.noAuth);
      expect(probe.result!.toolCount, 4);
      expect(probe.headers, {'Authorization': 'Bearer k'});
      expect(api.calls, [
        'probe:https://mcp.apify.com/mcp',
        'probe:https://mcp.apify.com/mcp',
      ]);
      expect(api.probeHeaders, [
        <String, String>{},
        {'Authorization': 'Bearer k'},
      ]);
    });

    test('a cancelled probe ignores the late answer', () async {
      final api = FakeApi()..probeGate = Completer<McpProbeResult>();
      final probe = McpProbeController(() => api);

      final pending = probe.probe('https://slow.example/mcp');
      expect(probe.checking, isTrue);
      probe.cancel();
      expect(probe.phase, McpProbePhase.idle);
      api.probeGate!.complete(
          const McpProbeResult(result: McpProbeKind.noAuth, toolCount: 1));
      await pending;
      expect(probe.result, isNull);
      expect(probe.phase, McpProbePhase.idle);
    });

    test('API errors become friendly copy', () async {
      final api = FakeApi();
      final probe = McpProbeController(() => api);
      api.probeError = const McpApiException('url_not_allowed', 'private');
      await probe.probe('http://10.0.0.1/mcp');
      expect(probe.phase, McpProbePhase.failed);
      expect(probe.error,
          'Luna only connects to https URLs on the public internet (local http allowed)');
    });

    test('problem copy for not_mcp and unreachable', () {
      expect(
        mcpProbeProblem(
            const McpProbeResult(result: McpProbeKind.notMcp), 'https://a.b/x'),
        "That URL doesn't look like an MCP server.",
      );
      expect(
        mcpProbeProblem(const McpProbeResult(result: McpProbeKind.unreachable),
            'https://a.b/x'),
        "Can't reach a.b — check the URL or your network.",
      );
      expect(
        mcpProbeProblem(
            const McpProbeResult(result: McpProbeKind.oauth), 'https://a.b'),
        isNull,
      );
    });
  });
}

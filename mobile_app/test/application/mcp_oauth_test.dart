import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/application/mcp_oauth.dart';
import 'package:luna_mobile/data/http/mcp_client.dart';
import 'package:luna_mobile/data/http/mcp_dto.dart';

MCPServerInfo entry(
  String status, {
  String name = 'notion',
  int tools = 0,
  String? account,
}) =>
    MCPServerInfo.fromJson({
      'name': name,
      'display_name': name == 'notion' ? 'Notion' : null,
      'transport': 'http',
      'auth': 'oauth',
      'url': 'https://mcp.notion.com/mcp',
      'tool_count': tools,
      'tools': List.generate(tools, (i) => 't$i'),
      'status': status,
      'account_label': account,
    });

class FakeApi implements McpApi {
  final List<String> calls = [];
  final Map<OAuthRedirectKind, Object> startErrors = {};
  Object? completeError;
  MCPServerInfo completeResult = entry('connected', tools: 14);
  Completer<MCPServerInfo>? completeGate;
  String? authorizationUrlOverride;

  @override
  Future<MCPServersResponse> listServers() async =>
      const MCPServersResponse(servers: []);

  @override
  Future<OAuthStart> oauthStart(String name, OAuthRedirectKind kind) async {
    calls.add('start:$name:${kind.wire}');
    final err = startErrors[kind];
    if (err != null) throw err;
    return OAuthStart(
      flowId: 'f1',
      authorizationUrl: authorizationUrlOverride ??
          'https://auth.example.com/authorize?kind=${kind.wire}',
      redirectUri: kind == OAuthRedirectKind.app
          ? 'luna://oauth/callback'
          : 'https://luna.example/paste',
    );
  }

  @override
  Future<MCPServerInfo> oauthComplete(String callbackUrl) async {
    calls.add('complete:$callbackUrl');
    if (completeError != null) throw completeError!;
    if (completeGate != null) return completeGate!.future;
    return completeResult;
  }

  @override
  Future<MCPServerInfo> oauthCancel(String name) async {
    calls.add('cancel:$name');
    return entry('needs_auth', name: name);
  }

  @override
  Future<MCPServerInfo> oauthDisconnect(String name) async {
    calls.add('disconnect:$name');
    return entry('needs_auth', name: name);
  }

  @override
  Future<MCPServerInfo> restart(String name) async {
    calls.add('restart:$name');
    return entry('connected', name: name, tools: 2);
  }
}

class FakeWebAuth implements WebAuth {
  final List<String> urls = [];
  Object? error;
  String result = 'luna://oauth/callback?code=abc&state=s1';

  @override
  Future<String> authenticate({
    required String url,
    required String callbackUrlScheme,
  }) async {
    expect(callbackUrlScheme, 'luna');
    urls.add(url);
    if (error != null) throw error!;
    return result;
  }
}

class FakeBrowser implements ExternalBrowser {
  final List<String> opened = [];
  bool succeed = true;

  @override
  Future<bool> open(String url) async {
    opened.add(url);
    return succeed;
  }
}

class Harness {
  final api = FakeApi();
  final webAuth = FakeWebAuth();
  final browser = FakeBrowser();
  final infos = <String>[];
  final expired = <String>[];
  bool backgrounded = false;
  late final McpOAuthCoordinator mcp;
  McpUiState last = const McpUiState();

  Harness() {
    mcp = McpOAuthCoordinator(
      api: () => api,
      webAuth: webAuth,
      browser: browser,
      onChanged: (s) => last = s,
      onInfo: infos.add,
      isBackgrounded: () => backgrounded,
      onExpiredInBackground: (s) => expired.add(s.label),
    );
  }

  MCPServerInfo server(String name) =>
      last.servers.firstWhere((s) => s.name == name);
}

void main() {
  test('authorize: start(app) → in-app browser → complete(callback_url)',
      () async {
    final h = Harness();
    h.mcp.setServers([entry('needs_auth')]);

    await h.mcp.authorize('notion');

    expect(h.api.calls, [
      'start:notion:app',
      'complete:luna://oauth/callback?code=abc&state=s1',
    ]);
    expect(h.webAuth.urls.single, contains('kind=app'));
    expect(h.server('notion').status, MCPServerStatusEnum.connected);
    expect(h.last.flows, isEmpty);
    expect(h.last.errors, isEmpty);
    expect(h.infos, ['Notion connected · 14 tools ready']);
  });

  test('user closes the tab → flow cancelled on the server', () async {
    final h = Harness();
    h.mcp.setServers([entry('needs_auth')]);
    h.webAuth.error = const WebAuthCancelled();

    await h.mcp.authorize('notion');

    expect(h.api.calls, ['start:notion:app', 'cancel:notion']);
    expect(h.last.flows, isEmpty);
    expect(h.last.errors, isEmpty);
    expect(h.server('notion').status, MCPServerStatusEnum.needsAuth);
    expect(h.infos, isEmpty);
  });

  test('redirect_not_registered → paste fallback opens browser and sheet',
      () async {
    final h = Harness();
    h.mcp.setServers([entry('needs_auth')]);
    h.api.startErrors[OAuthRedirectKind.app] = const McpApiException(
      'redirect_not_registered',
      'no app redirect',
      statusCode: 409,
    );

    await h.mcp.authorize('notion');

    expect(h.api.calls, ['start:notion:app', 'start:notion:paste']);
    expect(h.webAuth.urls, isEmpty);
    expect(h.browser.opened.single, contains('kind=paste'));
    final flow = h.last.flows['notion']!;
    expect(flow.kind, OAuthRedirectKind.paste);
    expect(flow.pasteOpen, isTrue);
    expect(flow.phase, McpFlowPhase.waitingBrowser);

    expect(await h.mcp.submitPaste('notion', '   '), isNotNull);
    expect(h.api.calls.where((c) => c.startsWith('complete')), isEmpty);

    final result =
        await h.mcp.submitPaste('notion', ' https://luna.example/paste?code=1 ');
    expect(result, isNull);
    expect(h.api.calls.last, 'complete:https://luna.example/paste?code=1');
    expect(h.last.flows, isEmpty);
    expect(h.infos, ['Notion connected · 14 tools ready']);
  });

  test('paste fallback notes a browser that could not be opened', () async {
    final h = Harness();
    h.mcp.setServers([entry('needs_auth')]);
    h.api.startErrors[OAuthRedirectKind.app] =
        const McpApiException('redirect_not_registered', 'x');
    h.browser.succeed = false;

    await h.mcp.authorize('notion');

    expect(h.last.flows['notion']!.notice, contains('Open this link manually'));
  });

  test('success toast fires once when HTTP response and WS event both arrive',
      () async {
    final h = Harness();
    h.mcp.setServers([entry('needs_auth')]);
    h.api.completeGate = Completer<MCPServerInfo>();

    final done = h.mcp.authorize('notion');
    await pumpEventQueue();
    // Server pushes authorizing, then connected, before HTTP returns.
    h.mcp.applyServerUpdate(entry('authorizing'));
    h.mcp.applyServerUpdate(entry('connected', tools: 14));
    h.api.completeGate!.complete(entry('connected', tools: 14));
    await done;

    expect(h.infos, ['Notion connected · 14 tools ready']);
    expect(h.last.flows, isEmpty);
  });

  test('connected via another client (authorizing → connected) toasts once',
      () {
    final h = Harness();
    h.mcp.setServers([entry('authorizing')]);
    h.mcp.applyServerUpdate(entry('connected', tools: 3));
    h.mcp.applyServerUpdate(entry('connected', tools: 3));
    expect(h.infos, ['Notion connected · 3 tools ready']);
  });

  test('WS updates replace, insert and remove entries', () {
    final h = Harness();
    h.mcp.setServers([entry('connected', tools: 1), entry('failed', name: 'gh')]);

    h.mcp.applyServerUpdate(entry('auth_expired', tools: 1));
    expect(h.server('notion').status, MCPServerStatusEnum.authExpired);
    expect(h.last.servers, hasLength(2));

    h.mcp.applyServerUpdate(entry('needs_auth', name: 'linear'));
    expect(h.last.servers.map((s) => s.name), ['notion', 'gh', 'linear']);

    h.mcp.removeServer('gh');
    expect(h.last.servers.map((s) => s.name), ['notion', 'linear']);
    expect(h.infos, isEmpty);
  });

  test('auth_expired in background asks for a reconnect notification', () {
    final h = Harness();
    h.mcp.setServers([entry('connected', tools: 1)]);
    h.mcp.applyServerUpdate(entry('auth_expired', tools: 1));
    expect(h.expired, isEmpty, reason: 'foreground: no notification');

    h.mcp.setServers([entry('connected', tools: 1)]);
    h.backgrounded = true;
    h.mcp.applyServerUpdate(entry('auth_expired', tools: 1));
    h.mcp.applyServerUpdate(entry('auth_expired', tools: 1));
    expect(h.expired, ['Notion']);
  });

  test('denied completion maps to friendly copy', () async {
    final h = Harness();
    h.mcp.setServers([entry('needs_auth')]);
    h.api.completeError = const McpApiException('denied', 'access_denied');

    await h.mcp.authorize('notion');

    expect(h.last.flows, isEmpty);
    expect(h.last.errors['notion']!.code, 'denied');
    expect(
      h.last.errors['notion']!.message,
      "Permission was declined. Luna can't use Notion tools.",
    );
  });

  test('start errors map to friendly copy', () async {
    final h = Harness();
    h.mcp.setServers([entry('needs_auth')]);
    h.api.startErrors[OAuthRedirectKind.app] =
        const McpApiException('connect_failed', 'boom');

    await h.mcp.authorize('notion');

    expect(h.last.errors['notion']!.message,
        "Can't reach mcp.notion.com — check the URL or your network.");
    expect(h.webAuth.urls, isEmpty);
  });

  test('cancel, disconnect and restart apply the returned entry', () async {
    final h = Harness();
    h.mcp.setServers([entry('connected', tools: 2), entry('failed', name: 'gh')]);

    await h.mcp.disconnect('notion');
    expect(h.server('notion').status, MCPServerStatusEnum.needsAuth);

    h.mcp.openPaste('notion');
    expect(h.last.flows['notion']!.pasteOpen, isTrue);
    h.mcp.closePaste('notion');
    expect(h.last.flows['notion']!.pasteOpen, isFalse);
    await h.mcp.cancel('notion');
    expect(h.last.flows, isEmpty);

    await h.mcp.restart('gh');
    expect(h.server('gh').status, MCPServerStatusEnum.connected);
    expect(h.api.calls, ['disconnect:notion', 'cancel:notion', 'restart:gh']);
  });

  test('a stale WS update drops a flow waiting for the browser', () async {
    final h = Harness();
    h.mcp.setServers([entry('needs_auth')]);
    h.api.startErrors[OAuthRedirectKind.app] =
        const McpApiException('redirect_not_registered', 'x');
    await h.mcp.authorize('notion');
    expect(h.last.flows, contains('notion'));

    // Cancelled from another client.
    h.mcp.applyServerUpdate(entry('needs_auth'));
    expect(h.last.flows, isEmpty);
  });

  test('a non-http(s) sign-in URL is never opened', () async {
    for (final bad in ['javascript:alert(1)', 'file:///etc/passwd', 'luna://x']) {
      final h = Harness();
      h.mcp.setServers([entry('needs_auth')]);
      h.api.authorizationUrlOverride = bad;

      await h.mcp.authorize('notion');

      expect(h.webAuth.urls, isEmpty, reason: bad);
      expect(h.last.flows, isEmpty, reason: bad);
      expect(h.last.errors['notion']!.code, 'invalid_authorization_url');
      expect(h.api.calls, ['start:notion:app', 'cancel:notion']);
    }
    expect(isHttpUrl('https://a.example/x'), isTrue);
    expect(isHttpUrl('http://127.0.0.1:1/x'), isTrue);
    expect(isHttpUrl('https:///nohost'), isFalse);
  });
}

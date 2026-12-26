import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/application/mcp_oauth.dart';
import 'package:luna_mobile/data/http/mcp_client.dart';
import 'package:luna_mobile/data/http/mcp_dto.dart';

/// Shared fakes for the MCP coordinator / add-flow tests.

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

  // ---- management ----
  List<McpGalleryEntry> galleryEntries = const [];

  /// Probe answers in order (the last one repeats).
  List<McpProbeResult> probeResults = const [
    McpProbeResult(result: McpProbeKind.noAuth, toolCount: 1),
  ];
  final List<Map<String, String>> probeHeaders = [];
  Completer<McpProbeResult>? probeGate;
  Object? probeError;
  int _probeIndex = 0;
  McpAddRequest? lastAdd;
  MCPServerInfo? addResult;
  Object? addError;
  Object? deleteError;
  final List<Map<String, Object?>> patches = [];

  @override
  Future<List<McpGalleryEntry>> gallery() async => galleryEntries;

  @override
  Future<McpProbeResult> probe(
    String url, {
    Map<String, String> headers = const {},
  }) async {
    calls.add('probe:$url');
    probeHeaders.add(headers);
    if (probeError != null) throw probeError!;
    if (probeGate != null) return probeGate!.future;
    final r = probeResults[_probeIndex.clamp(0, probeResults.length - 1)];
    _probeIndex++;
    return r;
  }

  @override
  Future<McpAddResult> addServer(McpAddRequest request) async {
    calls.add('add:${request.name}');
    lastAdd = request;
    if (addError != null) throw addError!;
    return McpAddResult(
      server: addResult ?? entry('connected', name: request.name, tools: 3),
      profilesWithAccess: request.enableForProfiles,
    );
  }

  @override
  Future<MCPServerInfo> patchServer(
    String name, {
    String? displayName,
    bool? disabled,
    String? url,
    Map<String, String?>? headers,
  }) async {
    calls.add('patch:$name');
    patches.add({'disabled': disabled, 'display_name': displayName});
    return entry(disabled == true ? 'disabled' : 'connected', name: name);
  }

  @override
  Future<void> deleteServer(String name) async {
    calls.add('delete:$name');
    if (deleteError != null) throw deleteError!;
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
  final continued = <String>[];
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
      onContinue: (conversationId) async => continued.add(conversationId),
    );
  }

  MCPServerInfo server(String name) =>
      last.servers.firstWhere((s) => s.name == name);
}

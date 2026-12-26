import 'dart:async';

import 'package:equatable/equatable.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_web_auth_2/flutter_web_auth_2.dart';
import 'package:url_launcher/url_launcher.dart';

import '../data/http/mcp_client.dart';
import '../data/http/mcp_dto.dart';

/// Custom scheme the server uses for `redirect_kind: app`
/// (`luna://oauth/callback`, see AndroidManifest.xml).
const String kOAuthCallbackScheme = 'luna';

/// Only http(s) sign-in pages are opened (never `javascript:`, `file:`, …).
bool isHttpUrl(String url) {
  final uri = Uri.tryParse(url);
  return uri != null &&
      (uri.scheme == 'https' || uri.scheme == 'http') &&
      uri.host.isNotEmpty;
}

/// The user closed the sign-in tab without finishing.
class WebAuthCancelled implements Exception {
  const WebAuthCancelled();
}

/// In-app browser sign-in (Custom Tabs / ASWebAuthenticationSession).
///
/// Returns the full callback URL. Throws [WebAuthCancelled] when the user
/// closes the tab.
abstract class WebAuth {
  Future<String> authenticate({
    required String url,
    required String callbackUrlScheme,
  });
}

class FlutterWebAuth2WebAuth implements WebAuth {
  const FlutterWebAuth2WebAuth();

  @override
  Future<String> authenticate({
    required String url,
    required String callbackUrlScheme,
  }) async {
    try {
      return await FlutterWebAuth2.authenticate(
        url: url,
        callbackUrlScheme: callbackUrlScheme,
      );
    } on PlatformException catch (e) {
      if (e.code == 'CANCELED') throw const WebAuthCancelled();
      rethrow;
    }
  }
}

/// Opens a URL in the system browser (paste fallback).
abstract class ExternalBrowser {
  Future<bool> open(String url);
}

class UrlLauncherBrowser implements ExternalBrowser {
  const UrlLauncherBrowser();

  @override
  Future<bool> open(String url) async {
    if (!isHttpUrl(url)) return false;
    final uri = Uri.parse(url);
    try {
      return await launchUrl(uri, mode: LaunchMode.externalApplication);
    } catch (e) {
      debugPrint('Failed to open browser: $e');
      return false;
    }
  }
}

enum McpFlowPhase { starting, waitingBrowser, completing }

/// A sign-in this app is driving for one server.
class McpFlow extends Equatable {
  final int id;
  final McpFlowPhase phase;
  final OAuthRedirectKind kind;
  final String? authorizationUrl;

  /// The paste sheet should be visible.
  final bool pasteOpen;

  /// Extra hint shown on the card (e.g. a link that couldn't be opened).
  final String? notice;

  const McpFlow({
    required this.id,
    required this.phase,
    this.kind = OAuthRedirectKind.app,
    this.authorizationUrl,
    this.pasteOpen = false,
    this.notice,
  });

  McpFlow copyWith({
    McpFlowPhase? phase,
    OAuthRedirectKind? kind,
    String? authorizationUrl,
    bool? pasteOpen,
    String? notice,
  }) =>
      McpFlow(
        id: id,
        phase: phase ?? this.phase,
        kind: kind ?? this.kind,
        authorizationUrl: authorizationUrl ?? this.authorizationUrl,
        pasteOpen: pasteOpen ?? this.pasteOpen,
        notice: notice ?? this.notice,
      );

  @override
  List<Object?> get props =>
      [id, phase, kind, authorizationUrl, pasteOpen, notice];
}

/// Error shown on a server card.
class McpCardError extends Equatable {
  final String code;
  final String message;

  const McpCardError(this.code, this.message);

  @override
  List<Object?> get props => [code, message];
}

/// Inline chat card: a tool call needs sign-in to [server] (ephemeral,
/// one per conversation and server).
class McpAuthPrompt extends Equatable {
  final String conversationId;
  final String server;
  final String label;
  final String? tool;
  final bool expired;

  /// The server became connected after the prompt appeared: offer Continue.
  final bool connected;

  const McpAuthPrompt({
    required this.conversationId,
    required this.server,
    required this.label,
    this.tool,
    this.expired = false,
    this.connected = false,
  });

  String get key => mcpPromptKey(conversationId, server);

  McpAuthPrompt copyWith({String? label, bool? connected}) => McpAuthPrompt(
        conversationId: conversationId,
        server: server,
        label: label ?? this.label,
        tool: tool,
        expired: expired,
        connected: connected ?? this.connected,
      );

  @override
  List<Object?> get props =>
      [conversationId, server, label, tool, expired, connected];
}

/// Cards to show in the chat of [conversationId] (none without a chat).
List<McpAuthPrompt> mcpPromptsFor(
  List<McpAuthPrompt> prompts,
  String? conversationId,
) =>
    conversationId == null
        ? const []
        : prompts.where((p) => p.conversationId == conversationId).toList();

String mcpPromptKey(String conversationId, String server) =>
    '$conversationId\u0000$server';

class McpUiState {
  final List<MCPServerInfo> servers;
  final Map<String, McpFlow> flows;
  final Map<String, McpCardError> errors;

  /// Inline sign-in cards in chats, in arrival order.
  final List<McpAuthPrompt> prompts;

  const McpUiState({
    this.servers = const [],
    this.flows = const {},
    this.errors = const {},
    this.prompts = const [],
  });
}

/// Drives OAuth sign-in, cancel, disconnect and restart for MCP servers and
/// merges WebSocket updates. Holds the MCP part of the UI state and reports
/// every change through [onChanged].
class McpOAuthCoordinator {
  McpOAuthCoordinator({
    required this.api,
    required this.webAuth,
    required this.browser,
    required this.onChanged,
    required this.onInfo,
    bool Function()? isBackgrounded,
    this.onExpiredInBackground,
    this.onContinue,
  }) : isBackgrounded = isBackgrounded ?? (() => false);

  /// Resolved per call so a changed server config is picked up.
  final McpApi Function() api;
  final WebAuth webAuth;
  final ExternalBrowser browser;
  final void Function(McpUiState) onChanged;

  /// One-shot toast (success copy, notices).
  final void Function(String) onInfo;
  final bool Function() isBackgrounded;

  /// A server went `auth_expired` while the app was in the background.
  final void Function(MCPServerInfo)? onExpiredInBackground;

  /// [Continue] on a connected chat card: resume that conversation.
  final Future<void> Function(String conversationId)? onContinue;

  List<MCPServerInfo> _servers = const [];
  Map<String, McpFlow> _flows = const {};
  Map<String, McpCardError> _errors = const {};
  List<McpAuthPrompt> _prompts = const [];
  int _nextId = 0;

  McpUiState get state => McpUiState(
        servers: _servers,
        flows: _flows,
        errors: _errors,
        prompts: _prompts,
      );

  /// WebSocket `mcp_auth_required`: show (or replace) the chat card.
  void showAuthPrompt({
    required String conversationId,
    required String server,
    required String label,
    String? tool,
    bool expired = false,
  }) {
    final prompt = McpAuthPrompt(
      conversationId: conversationId,
      server: server,
      label: label,
      tool: tool,
      expired: expired,
    );
    _prompts = List.unmodifiable([
      ..._prompts.where((p) => p.key != prompt.key),
      prompt,
    ]);
    _emit();
  }

  void dismissAuthPrompt(String conversationId, String server) {
    final key = mcpPromptKey(conversationId, server);
    if (!_prompts.any((p) => p.key == key)) return;
    _prompts = List.unmodifiable(_prompts.where((p) => p.key != key));
    _emit();
  }

  /// [Continue]: closes the card and resumes the conversation.
  Future<void> continueAfterAuth(String conversationId, String server) async {
    dismissAuthPrompt(conversationId, server);
    await onContinue?.call(conversationId);
  }

  /// Track connection changes of servers with an open prompt.
  void _updatePrompts(MCPServerInfo info) {
    if (!_prompts.any((p) => p.server == info.name)) return;
    final connected = info.status == MCPServerStatusEnum.connected;
    _prompts = List.unmodifiable(_prompts.map((p) => p.server == info.name
        ? p.copyWith(connected: connected, label: info.label)
        : p));
  }

  void _emit() => onChanged(state);

  bool _flowMatches(String name, int id) => _flows[name]?.id == id;

  void _setFlow(String name, McpFlow? flow) {
    final next = Map<String, McpFlow>.from(_flows);
    if (flow == null) {
      next.remove(name);
    } else {
      next[name] = flow;
    }
    _flows = Map.unmodifiable(next);
  }

  void _setError(String name, McpCardError? error) {
    final next = Map<String, McpCardError>.from(_errors);
    if (error == null) {
      next.remove(name);
    } else {
      next[name] = error;
    }
    _errors = Map.unmodifiable(next);
  }

  MCPServerInfo? _server(String name) {
    for (final s in _servers) {
      if (s.name == name) return s;
    }
    return null;
  }

  String _label(String name) => _server(name)?.label ?? name;

  McpCardError _cardError(String name, Object e) {
    final server = _server(name);
    final label = server?.label ?? name;
    final host = server?.host ?? label;
    if (e is McpApiException) {
      return McpCardError(
        e.code,
        mcpFriendlyError(e.code, label: label, host: host, message: e.message),
      );
    }
    return McpCardError('client', e.toString());
  }

  /// Replaces the list (e.g. after `GET /api/mcp-servers`).
  void setServers(List<MCPServerInfo> servers) {
    _servers = List.unmodifiable(servers);
    for (final s in servers) {
      if (s.status == MCPServerStatusEnum.connected) {
        _setFlow(s.name, null);
      }
    }
    _emit();
  }

  /// WebSocket `mcp_server_updated`.
  void applyServerUpdate(MCPServerInfo info) {
    _upsert(info);
    _emit();
  }

  /// WebSocket `mcp_server_removed`.
  void removeServer(String name) {
    _servers = List.unmodifiable(_servers.where((s) => s.name != name));
    _setFlow(name, null);
    _setError(name, null);
    _prompts = List.unmodifiable(_prompts.where((p) => p.server != name));
    _emit();
  }

  /// Replace or insert a server entry. Fires the success toast on the
  /// authorizing → connected transition (or when a local flow just finished),
  /// once, whether the HTTP response or the WebSocket event arrives first.
  void _upsert(MCPServerInfo info, {bool hadLocalFlow = false}) {
    final prev = _server(info.name);
    final prevStatus = prev?.status;
    final nowConnected = info.status == MCPServerStatusEnum.connected;
    final local = hadLocalFlow || _flows.containsKey(info.name);

    if (nowConnected &&
        prevStatus != MCPServerStatusEnum.connected &&
        (prevStatus == MCPServerStatusEnum.authorizing || local)) {
      onInfo('${info.label} connected · ${info.toolCount} tools ready');
    }
    if (info.status == MCPServerStatusEnum.authExpired &&
        prevStatus != null &&
        prevStatus != MCPServerStatusEnum.authExpired &&
        isBackgrounded()) {
      onExpiredInBackground?.call(info);
    }

    if (nowConnected) {
      _setFlow(info.name, null);
      _setError(info.name, null);
    } else if (_flowIsDead(_flows[info.name], info.status)) {
      // The server no longer has a pending sign-in (cancelled or replaced
      // elsewhere, failed…). The server already knows, so no cancel is sent.
      _setFlow(info.name, null);
    }

    _updatePrompts(info);

    final next = List<MCPServerInfo>.from(_servers);
    final index = next.indexWhere((s) => s.name == info.name);
    if (index >= 0) {
      next[index] = info;
    } else {
      next.add(info);
    }
    _servers = List.unmodifiable(next);
  }

  /// Only flows waiting for the browser are dropped: while starting, a stale
  /// pre-start event may still arrive, and while completing, the pending
  /// HTTP response carries the outcome.
  static bool _flowIsDead(McpFlow? flow, MCPServerStatusEnum status) =>
      flow != null &&
      flow.phase == McpFlowPhase.waitingBrowser &&
      (status == MCPServerStatusEnum.needsAuth ||
          status == MCPServerStatusEnum.failed ||
          status == MCPServerStatusEnum.disabled ||
          status == MCPServerStatusEnum.authExpired);

  /// Authorize / Reconnect / Try again.
  Future<void> authorize(String name) async {
    _setError(name, null);

    // The in-app browser handles one sign-in at a time: the newest wins.
    final others = _flows.entries
        .where((e) =>
            e.key != name &&
            e.value.kind == OAuthRedirectKind.app &&
            e.value.phase != McpFlowPhase.completing)
        .map((e) => e.key)
        .toList();
    for (final other in others) {
      _setFlow(other, null);
      onInfo('Cancelled the sign-in for ${_label(other)} '
          'to start ${_label(name)}.');
      unawaited(_entryOp(other, (a) => a.oauthCancel(other)));
    }

    final id = ++_nextId;
    _setFlow(name, McpFlow(id: id, phase: McpFlowPhase.starting));
    _emit();

    final OAuthStart start;
    try {
      start = await api().oauthStart(name, OAuthRedirectKind.app);
    } catch (e) {
      if (!_flowMatches(name, id)) return;
      if (e is McpApiException && e.code == 'redirect_not_registered') {
        await _startPaste(name, id);
        return;
      }
      _setFlow(name, null);
      _setError(name, _cardError(name, e));
      _emit();
      return;
    }
    if (!_flowMatches(name, id)) return;
    if (!isHttpUrl(start.authorizationUrl)) {
      _setFlow(name, null);
      _setError(
        name,
        const McpCardError(
          'invalid_authorization_url',
          'The sign-in page address is not a web link, so Luna won\'t open it.',
        ),
      );
      _emit();
      await _entryOp(name, (a) => a.oauthCancel(name), keepError: true);
      return;
    }
    _setFlow(
      name,
      _flows[name]!.copyWith(
        phase: McpFlowPhase.waitingBrowser,
        authorizationUrl: start.authorizationUrl,
      ),
    );
    _emit();

    final String callbackUrl;
    try {
      callbackUrl = await webAuth.authenticate(
        url: start.authorizationUrl,
        callbackUrlScheme: kOAuthCallbackScheme,
      );
    } on WebAuthCancelled {
      if (!_flowMatches(name, id)) return;
      _setFlow(name, null);
      _emit();
      await _entryOp(name, (a) => a.oauthCancel(name));
      return;
    } catch (e) {
      if (!_flowMatches(name, id)) return;
      debugPrint('In-app sign-in failed for $name: $e');
      _setFlow(name, null);
      _setError(
        name,
        McpCardError('web_auth', "Couldn't open the sign-in page: $e"),
      );
      _emit();
      await _entryOp(name, (a) => a.oauthCancel(name), keepError: true);
      return;
    }
    if (!_flowMatches(name, id)) return;
    await _complete(name, id, callbackUrl);
  }

  /// The provider can't redirect to the app: open the system browser and let
  /// the user paste the final URL.
  Future<void> _startPaste(String name, int id) async {
    final OAuthStart start;
    try {
      start = await api().oauthStart(name, OAuthRedirectKind.paste);
    } catch (e) {
      if (!_flowMatches(name, id)) return;
      _setFlow(name, null);
      _setError(name, _cardError(name, e));
      _emit();
      return;
    }
    if (!_flowMatches(name, id)) return;
    _setFlow(
      name,
      McpFlow(
        id: id,
        phase: McpFlowPhase.waitingBrowser,
        kind: OAuthRedirectKind.paste,
        authorizationUrl: start.authorizationUrl,
        pasteOpen: true,
      ),
    );
    _emit();
    await openSignInPage(name);
  }

  /// Reopens the sign-in page of a paste flow.
  Future<void> openSignInPage(String name) async {
    final url = _flows[name]?.authorizationUrl;
    if (url == null) return;
    final opened = await browser.open(url);
    final flow = _flows[name];
    if (!opened && flow != null) {
      _setFlow(
        name,
        flow.copyWith(
          notice: "Couldn't open a browser. Open this link manually: $url",
        ),
      );
      _emit();
    }
  }

  /// Shows the paste sheet. Works without a local flow (the sign-in may have
  /// been started from another client).
  void openPaste(String name) {
    final flow = _flows[name] ??
        McpFlow(
          id: ++_nextId,
          phase: McpFlowPhase.waitingBrowser,
          kind: OAuthRedirectKind.paste,
        );
    _setFlow(name, flow.copyWith(pasteOpen: true));
    _emit();
  }

  /// The paste sheet was dismissed; the sign-in stays pending.
  void closePaste(String name) {
    final flow = _flows[name];
    if (flow == null || !flow.pasteOpen) return;
    _setFlow(name, flow.copyWith(pasteOpen: false));
    _emit();
  }

  /// Relays a pasted redirect URL. Returns a validation message, or null
  /// when the URL was sent.
  Future<String?> submitPaste(String name, String text) async {
    final url = text.trim();
    if (url.isEmpty) {
      return "Paste the full URL from your browser's address bar.";
    }
    final current = _flows[name];
    final id = current?.id ?? ++_nextId;
    _setFlow(
      name,
      (current ??
              McpFlow(
                id: id,
                phase: McpFlowPhase.completing,
                kind: OAuthRedirectKind.paste,
              ))
          .copyWith(phase: McpFlowPhase.completing, pasteOpen: false),
    );
    _setError(name, null);
    _emit();
    await _complete(name, id, url);
    return null;
  }

  Future<void> _complete(String name, int id, String callbackUrl) async {
    if (_flows[name]?.phase != McpFlowPhase.completing) {
      _setFlow(name, _flows[name]!.copyWith(phase: McpFlowPhase.completing));
      _emit();
    }
    try {
      final info = await api().oauthComplete(callbackUrl);
      if (!_flowMatches(name, id)) return;
      _upsert(info, hadLocalFlow: true);
      _setFlow(name, null);
      _emit();
    } catch (e) {
      if (!_flowMatches(name, id)) return;
      _setFlow(name, null);
      _setError(name, _cardError(name, e));
      _emit();
    }
  }

  /// Cancel a pending sign-in (local and on the server).
  Future<void> cancel(String name) async {
    _setFlow(name, null);
    _setError(name, null);
    _emit();
    await _entryOp(name, (a) => a.oauthCancel(name));
  }

  /// Forget the sign-in (caller confirms first).
  Future<void> disconnect(String name) async {
    _setError(name, null);
    _emit();
    await _entryOp(name, (a) => a.oauthDisconnect(name));
  }

  /// Retry a failed server.
  Future<void> restart(String name) async {
    _setError(name, null);
    _emit();
    await _entryOp(name, (a) => a.restart(name));
  }

  /// Adds a server (`POST /api/mcp-servers`). With [authorize], an OAuth
  /// server that needs sign-in starts it right away (not awaited: it waits
  /// for the browser). API errors are rethrown for the add form.
  Future<McpAddResult> addServer(
    McpAddRequest request, {
    bool authorize = false,
  }) async {
    final result = await api().addServer(request);
    _upsert(result.server);
    _emit();
    final status = result.server.status;
    if (authorize &&
        (status == MCPServerStatusEnum.needsAuth ||
            status == MCPServerStatusEnum.authExpired)) {
      unawaited(this.authorize(result.server.name));
    }
    return result;
  }

  /// Deletes the server from the config (caller confirms first).
  Future<void> remove(String name) async {
    _setError(name, null);
    _emit();
    try {
      await api().deleteServer(name);
    } catch (e) {
      _setError(name, _cardError(name, e));
      _emit();
      return;
    }
    removeServer(name);
  }

  /// Disable / Enable (`PATCH {disabled}`).
  Future<void> setDisabled(String name, bool disabled) async {
    _setError(name, null);
    _emit();
    await _entryOp(name, (a) => a.patchServer(name, disabled: disabled));
  }

  void dismissError(String name) {
    if (!_errors.containsKey(name)) return;
    _setError(name, null);
    _emit();
  }

  Future<void> _entryOp(
    String name,
    Future<MCPServerInfo> Function(McpApi) op, {
    bool keepError = false,
  }) async {
    try {
      final info = await op(api());
      _upsert(info);
    } catch (e) {
      if (keepError && _errors.containsKey(name)) {
        debugPrint('MCP $name follow-up failed: $e');
        return;
      }
      _setError(name, _cardError(name, e));
    }
    _emit();
  }
}

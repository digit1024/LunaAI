import 'dart:convert';

/// MCP server status as reported by `GET /api/mcp-servers`.
///
/// `unknown` absorbs statuses added by newer servers so they are never shown
/// as connected.
enum MCPServerStatusEnum {
  connecting,
  connected,
  needsAuth,
  authorizing,
  authExpired,
  failed,
  disabled,
  unknown;

  static MCPServerStatusEnum parse(String? raw) {
    switch (raw) {
      case 'connecting':
        return MCPServerStatusEnum.connecting;
      case 'connected':
        return MCPServerStatusEnum.connected;
      case 'needs_auth':
        return MCPServerStatusEnum.needsAuth;
      case 'authorizing':
        return MCPServerStatusEnum.authorizing;
      case 'auth_expired':
        return MCPServerStatusEnum.authExpired;
      case 'failed':
        return MCPServerStatusEnum.failed;
      case 'disabled':
        return MCPServerStatusEnum.disabled;
      default:
        return MCPServerStatusEnum.unknown;
    }
  }
}

class MCPServerInfo {
  final String name;
  final String? displayName;

  /// `stdio` | `http` (null on older servers).
  final String? transport;

  /// `none` | `headers` | `oauth` (null on older servers).
  final String? auth;

  /// Remote endpoint (http transport only).
  final String? url;
  final int toolCount;
  final List<String> tools;
  final MCPServerStatusEnum status;
  final String? error;

  /// Signed-in account (oauth only, when the provider reports one).
  final String? accountLabel;

  /// Granted OAuth scopes (oauth only).
  final List<String> scopes;

  /// Access-token expiry, unix seconds (oauth only).
  final int? expiresAt;

  const MCPServerInfo({
    required this.name,
    required this.toolCount,
    required this.tools,
    required this.status,
    this.displayName,
    this.transport,
    this.auth,
    this.url,
    this.error,
    this.accountLabel,
    this.scopes = const [],
    this.expiresAt,
  });

  /// Name to show in the UI.
  String get label =>
      (displayName != null && displayName!.isNotEmpty) ? displayName! : name;

  bool get isRemote => transport == 'http';

  bool get isOAuth => auth == 'oauth';

  /// Host of [url] (falls back to [label]), used in error copy.
  String get host {
    final u = url;
    if (u != null) {
      final h = Uri.tryParse(u)?.host;
      if (h != null && h.isNotEmpty) return h;
    }
    return label;
  }

  factory MCPServerInfo.fromJson(Map<String, dynamic> json) {
    return MCPServerInfo(
      name: json['name'] as String? ?? '',
      displayName: json['display_name'] as String?,
      transport: json['transport'] as String?,
      auth: json['auth'] as String?,
      url: json['url'] as String?,
      toolCount: (json['tool_count'] as num?)?.toInt() ?? 0,
      tools: (json['tools'] as List<dynamic>?)
              ?.map((entry) => entry.toString())
              .toList() ??
          const [],
      status: MCPServerStatusEnum.parse(json['status'] as String?),
      error: json['error'] as String?,
      accountLabel: json['account_label'] as String?,
      scopes: (json['scopes'] as List<dynamic>?)
              ?.map((entry) => entry.toString())
              .toList() ??
          const [],
      expiresAt: (json['expires_at'] as num?)?.toInt(),
    );
  }
}

class MCPServersResponse {
  final List<MCPServerInfo> servers;

  const MCPServersResponse({required this.servers});

  factory MCPServersResponse.fromJson(Map<String, dynamic> json) {
    final rawServers = json['servers'] as List<dynamic>? ?? const [];
    return MCPServersResponse(
      servers: rawServers
          .map((entry) => MCPServerInfo.fromJson(entry as Map<String, dynamic>))
          .toList(),
    );
  }
}

/// Where the OAuth provider redirects after consent.
enum OAuthRedirectKind {
  /// `luna://oauth/callback`, caught by the app.
  app,

  /// The user copies the final URL from the browser and pastes it.
  paste;

  String get wire => name;
}

/// Response of `POST /api/mcp-servers/{name}/oauth/start`.
class OAuthStart {
  final String flowId;
  final String authorizationUrl;
  final String redirectUri;
  final String? issuer;
  final int? expiresAt;

  const OAuthStart({
    required this.flowId,
    required this.authorizationUrl,
    required this.redirectUri,
    this.issuer,
    this.expiresAt,
  });

  factory OAuthStart.fromJson(Map<String, dynamic> json) => OAuthStart(
        flowId: json['flow_id'] as String? ?? '',
        authorizationUrl: json['authorization_url'] as String? ?? '',
        redirectUri: json['redirect_uri'] as String? ?? '',
        issuer: json['issuer'] as String?,
        expiresAt: (json['expires_at'] as num?)?.toInt(),
      );
}

/// Error from the MCP management API (`{"error", "code"}`).
///
/// [code] is `transport` when the request never got an API answer.
class McpApiException implements Exception {
  final String code;
  final String message;
  final int? statusCode;

  const McpApiException(this.code, this.message, {this.statusCode});

  /// Parses an error body; tolerates non-JSON bodies.
  factory McpApiException.fromResponse(int statusCode, String body) {
    try {
      final json = jsonDecode(body);
      if (json is Map<String, dynamic>) {
        return McpApiException(
          json['code'] as String? ?? 'http_$statusCode',
          json['error'] as String? ?? body,
          statusCode: statusCode,
        );
      }
    } catch (_) {}
    return McpApiException('http_$statusCode', body, statusCode: statusCode);
  }

  @override
  String toString() => 'McpApiException($code): $message';
}

/// Friendly copy for an API error code (plan §2 error table).
String mcpFriendlyError(
  String code, {
  required String label,
  required String host,
  required String message,
}) {
  switch (code) {
    case 'denied':
      return "Permission was declined. Luna can't use $label tools.";
    case 'expired':
    case 'unknown_state':
      return 'Sign-in link expired. Start again.';
    case 'registration_failed':
      return "$label doesn't allow automatic sign-up. "
          'Add a client_id to the server config.';
    case 'connect_failed':
      return "Can't reach $host — check the URL or your network.";
    default:
      return message.isEmpty ? 'Something went wrong.' : message;
  }
}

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
    case 'name_taken':
      return 'A server with that name already exists';
    case 'url_not_allowed':
      return 'Luna only connects to https URLs on the public internet '
          '(local http allowed)';
    case 'invalid_name':
      return 'Use 1–48 characters: a–z, 0–9, _ or -';
    case 'invalid_url':
      return "That URL isn't valid or can't be resolved";
    case 'not_editable':
      return '$label is defined outside mcp_config.json and '
          "can't be changed from the app";
    case 'unknown_profile':
      return 'One of the selected profiles no longer exists';
    case 'config_write_failed':
      return "Luna couldn't save the MCP server config";
    default:
      return message.isEmpty ? 'Something went wrong.' : message;
  }
}

/// Allowed server names (`[a-z0-9_-]{1,48}`).
final RegExp kMcpServerNamePattern = RegExp(r'^[a-z0-9_-]{1,48}$');

/// A curated preset from `GET /api/mcp-gallery`.
class McpGalleryEntry {
  final String id;
  final String displayName;
  final String url;

  /// `none` | `oauth` | `headers`
  final String auth;
  final String description;
  final String docsUrl;
  final bool needsClientId;
  final String? clientIdHint;
  final String? headerHint;

  /// A configured server already uses this URL.
  final bool installed;

  const McpGalleryEntry({
    required this.id,
    required this.displayName,
    required this.url,
    required this.auth,
    this.description = '',
    this.docsUrl = '',
    this.needsClientId = false,
    this.clientIdHint,
    this.headerHint,
    this.installed = false,
  });

  factory McpGalleryEntry.fromJson(Map<String, dynamic> json) =>
      McpGalleryEntry(
        id: json['id'] as String? ?? '',
        displayName: json['display_name'] as String? ?? '',
        url: json['url'] as String? ?? '',
        auth: json['auth'] as String? ?? 'none',
        description: json['description'] as String? ?? '',
        docsUrl: json['docs_url'] as String? ?? '',
        needsClientId: json['needs_client_id'] as bool? ?? false,
        clientIdHint: json['client_id_hint'] as String?,
        headerHint: json['header_hint'] as String?,
        installed: json['installed'] as bool? ?? false,
      );
}

/// `result` of `POST /api/mcp-servers/probe`.
enum McpProbeKind {
  noAuth,
  oauth,
  needsHeaders,
  notMcp,
  unreachable;

  static McpProbeKind parse(String? raw) => switch (raw) {
        'no_auth' => McpProbeKind.noAuth,
        'oauth' => McpProbeKind.oauth,
        'needs_headers' => McpProbeKind.needsHeaders,
        'not_mcp' => McpProbeKind.notMcp,
        _ => McpProbeKind.unreachable,
      };
}

class McpProbeResult {
  final McpProbeKind result;
  final int? toolCount;
  final List<String> tools;
  final String? issuer;
  final List<String> scopes;
  final bool? dcrSupported;
  final bool needsClientId;
  final String suggestedName;
  final String suggestedDisplayName;
  final String? error;

  const McpProbeResult({
    required this.result,
    this.toolCount,
    this.tools = const [],
    this.issuer,
    this.scopes = const [],
    this.dcrSupported,
    this.needsClientId = false,
    this.suggestedName = '',
    this.suggestedDisplayName = '',
    this.error,
  });

  /// Host of [issuer] (falls back to the raw value).
  String? get issuerHost {
    final i = issuer;
    if (i == null) return null;
    final h = Uri.tryParse(i)?.host;
    return (h != null && h.isNotEmpty) ? h : i;
  }

  factory McpProbeResult.fromJson(Map<String, dynamic> json) => McpProbeResult(
        result: McpProbeKind.parse(json['result'] as String?),
        toolCount: (json['tool_count'] as num?)?.toInt(),
        tools: (json['tools'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            const [],
        issuer: json['issuer'] as String?,
        scopes: (json['scopes'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            const [],
        dcrSupported: json['dcr_supported'] as bool?,
        needsClientId: json['needs_client_id'] as bool? ?? false,
        suggestedName: json['suggested_name'] as String? ?? '',
        suggestedDisplayName: json['suggested_display_name'] as String? ?? '',
        error: json['error'] as String?,
      );
}

/// Body of `POST /api/mcp-servers`.
class McpAddRequest {
  final String name;
  final String url;
  final String? displayName;
  final Map<String, String> headers;
  final String? clientId;
  final String? clientSecret;
  final String? scope;
  final List<String> enableForProfiles;

  const McpAddRequest({
    required this.name,
    required this.url,
    this.displayName,
    this.headers = const {},
    this.clientId,
    this.clientSecret,
    this.scope,
    this.enableForProfiles = const [],
  });

  static String? _clean(String? s) {
    final t = s?.trim();
    return (t == null || t.isEmpty) ? null : t;
  }

  Map<String, dynamic> toJson() {
    final auth = {
      if (_clean(clientId) != null) 'client_id': _clean(clientId),
      if (_clean(clientSecret) != null) 'client_secret': _clean(clientSecret),
      if (_clean(scope) != null) 'scope': _clean(scope),
    };
    return {
      'name': name.trim(),
      'url': url.trim(),
      if (_clean(displayName) != null) 'display_name': _clean(displayName),
      if (headers.isNotEmpty) 'headers': headers,
      if (auth.isNotEmpty) 'auth': auth,
      if (enableForProfiles.isNotEmpty) 'enable_for_profiles': enableForProfiles,
    };
  }
}

/// `201` response of `POST /api/mcp-servers`.
class McpAddResult {
  final MCPServerInfo server;
  final List<String> profilesWithAccess;
  final List<String> profilesWithoutAccess;

  const McpAddResult({
    required this.server,
    this.profilesWithAccess = const [],
    this.profilesWithoutAccess = const [],
  });

  factory McpAddResult.fromJson(Map<String, dynamic> json) => McpAddResult(
        server: MCPServerInfo.fromJson(json),
        profilesWithAccess: (json['profiles_with_access'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            const [],
        profilesWithoutAccess:
            (json['profiles_without_access'] as List<dynamic>?)
                    ?.map((e) => e.toString())
                    .toList() ??
                const [],
      );
}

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
  });

  /// Name to show in the UI.
  String get label =>
      (displayName != null && displayName!.isNotEmpty) ? displayName! : name;

  bool get isRemote => transport == 'http';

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

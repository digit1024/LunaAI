import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:http/http.dart' as http;

import '../../core/config/server_config.dart';
import 'mcp_dto.dart';

/// MCP management endpoints (`/api/mcp-servers/...`).
///
/// Abstract so the OAuth flow can be tested without a server.
abstract class McpApi {
  Future<MCPServersResponse> listServers();

  Future<OAuthStart> oauthStart(String name, OAuthRedirectKind kind);

  /// Relays the URL the provider redirected to (`luna://oauth/callback?...`
  /// or the pasted address).
  Future<MCPServerInfo> oauthComplete(String callbackUrl);

  Future<MCPServerInfo> oauthCancel(String name);

  Future<MCPServerInfo> oauthDisconnect(String name);

  Future<MCPServerInfo> restart(String name);
}

/// HTTP implementation, authenticated with the api_key like [FileClient].
///
/// Tries HTTPS first, then plain HTTP for local servers, but only when the
/// HTTPS request got no response at all; any response over HTTPS (error
/// status or unparsable body included) is final.
class McpClient implements McpApi {
  McpClient(this.config, {http.Client? httpClient})
      : _http = httpClient ?? http.Client();

  final ServerConfig config;
  final http.Client _http;

  Map<String, String> get _headers => {
        'x-api-key': config.apiKey,
        'authorization': 'Bearer ${config.apiKey}',
        'content-type': 'application/json',
      };

  Future<Map<String, dynamic>> _send(
    String method,
    String path, [
    Map<String, dynamic>? body,
  ]) async {
    http.Response response;
    try {
      response =
          await _request(method, config.httpBaseUriSecure().resolve(path), body);
    } catch (e) {
      // The HTTPS request never reached the server (connection, TLS or
      // socket error): try plain HTTP for local servers.
      debugPrint('HTTPS $method $path failed ($e), trying HTTP...');
      try {
        response = await _request(
            method, config.httpBaseUriInsecure().resolve(path), body);
      } catch (e2) {
        throw McpApiException('transport', e2.toString());
      }
    }
    // Any response that arrived is final, whatever its status or body.
    return _decode(response);
  }

  /// Sends one request; throws only when no response was received.
  Future<http.Response> _request(
    String method,
    Uri uri,
    Map<String, dynamic>? body,
  ) {
    if (method == 'GET') return _http.get(uri, headers: _headers);
    return _http.post(
      uri,
      headers: _headers,
      body: jsonEncode(body ?? const <String, dynamic>{}),
    );
  }

  static Map<String, dynamic> _decode(http.Response response) {
    if (response.statusCode < 200 || response.statusCode >= 300) {
      throw McpApiException.fromResponse(response.statusCode, response.body);
    }
    Object? decoded;
    try {
      decoded = jsonDecode(response.body);
    } catch (_) {
      decoded = null;
    }
    if (decoded is Map<String, dynamic>) return decoded;
    throw McpApiException(
      'invalid_response',
      'Invalid response from server',
      statusCode: response.statusCode,
    );
  }

  String _seg(String name) => Uri.encodeComponent(name);

  @override
  Future<MCPServersResponse> listServers() async =>
      MCPServersResponse.fromJson(await _send('GET', '/api/mcp-servers'));

  @override
  Future<OAuthStart> oauthStart(String name, OAuthRedirectKind kind) async =>
      OAuthStart.fromJson(await _send(
        'POST',
        '/api/mcp-servers/${_seg(name)}/oauth/start',
        {'redirect_kind': kind.wire},
      ));

  @override
  Future<MCPServerInfo> oauthComplete(String callbackUrl) async =>
      MCPServerInfo.fromJson(await _send(
        'POST',
        '/api/mcp-servers/oauth/complete',
        {'callback_url': callbackUrl},
      ));

  @override
  Future<MCPServerInfo> oauthCancel(String name) async => MCPServerInfo.fromJson(
      await _send('POST', '/api/mcp-servers/${_seg(name)}/oauth/cancel'));

  @override
  Future<MCPServerInfo> oauthDisconnect(String name) async =>
      MCPServerInfo.fromJson(await _send(
          'POST', '/api/mcp-servers/${_seg(name)}/oauth/disconnect'));

  @override
  Future<MCPServerInfo> restart(String name) async => MCPServerInfo.fromJson(
      await _send('POST', '/api/mcp-servers/${_seg(name)}/restart'));
}

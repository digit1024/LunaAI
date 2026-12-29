import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:http/http.dart' as http;
import 'package:web_socket_channel/web_socket_channel.dart';

import '../../core/config/server_config.dart';

/// Name of the switch on the connection screen; error messages refer to it.
const kAllowUnencryptedLabel = 'Allow unencrypted connection';

/// Nothing more is known than that there was no answer.
const kServerUnreachable = "Can't reach the Luna server";

/// The Luna server could not be reached. [message] can be shown as is.
class ServerUnreachableException implements Exception {
  const ServerUnreachableException(this.message);

  final String message;

  @override
  String toString() => message;
}

/// Runs [request] against the first of [uris] that answers.
///
/// [uris] comes from [ServerConfig], which leaves out plain-text addresses
/// unless they are allowed. The next one is tried only when there was no
/// answer at all; other errors (an error status, a bad body) are final.
Future<T> requestFirst<T>(
  ServerConfig config,
  List<Uri> uris,
  Future<T> Function(Uri uri) request,
) async {
  Object? firstError;
  for (final uri in uris) {
    try {
      return await request(uri);
    } catch (e) {
      if (!_isNetworkError(e)) rethrow;
      debugPrint('No answer from ${uri.scheme}://${uri.authority}: $e');
      if (_upgradeStatus(e) != null) {
        // Something answered, only not with a WebSocket.
        firstError = e;
        break;
      }
      // The encrypted attempt comes first and explains the problem best.
      firstError ??= e;
    }
  }
  throw ServerUnreachableException(connectionErrorMessage(config, firstError));
}

bool _isNetworkError(Object error) =>
    error is SocketException ||
    error is TlsException ||
    error is HttpException ||
    error is http.ClientException ||
    error is WebSocketChannelException ||
    error is TimeoutException;

/// HTTP status of a refused WebSocket connection.
int? _upgradeStatus(Object? error) => switch (error) {
      WebSocketChannelException(
        inner: WebSocketException(:final httpStatusCode)
      ) =>
        httpStatusCode,
      _ => null,
    };

/// True when the other side was reached, but not over TLS.
bool isTlsFailure(Object? error) => switch (error) {
      TlsException() => true,
      WebSocketChannelException(:final inner) => isTlsFailure(inner),
      _ => false,
    };

String connectionErrorMessage(ServerConfig config, Object? error) {
  switch (_upgradeStatus(error)) {
    case null:
      break;
    case 401 || 403:
      return 'The Luna server did not accept the API key';
    case final status:
      return 'The server answered $status. Check the address and port.';
  }
  if (!isTlsFailure(error)) return kServerUnreachable;
  final address = '${config.host}:${config.port}';
  if (config.allowsPlainText) {
    return "Can't reach the Luna server at $address, encrypted or not.";
  }
  return "Can't open an encrypted connection to $address. The server needs "
      'HTTPS with a valid certificate. If it has none and you trust the '
      'network, turn on "$kAllowUnencryptedLabel" in the connection settings.';
}

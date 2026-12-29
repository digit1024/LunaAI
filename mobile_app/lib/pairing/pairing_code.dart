import '../core/config/server_config.dart';
import 'punycode.dart';

/// Why a text is no usable pairing code. [message] is for the user and never
/// quotes the text: it can hold an API key.
class PairingException implements Exception {
  const PairingException(this.message);

  final String message;

  @override
  String toString() => 'PairingException($message)';
}

/// Connection settings from the QR code of a Luna server, see
/// docs/pairing.md.
class PairingCode {
  const PairingCode({
    required this.host,
    required this.port,
    required this.tls,
    required this.apiKey,
  });

  final String host;
  final int port;
  final bool tls;
  final String apiKey;

  static const int maxLength = 2048;
  static const int maxKeyLength = 512;

  static const _foreign =
      PairingException('This is not a pairing code of a Luna server.');
  static const _damaged = PairingException(
      'This pairing code is incomplete or damaged. Create a new one on your '
      'server.');

  /// The user has to accept that the key and chats travel in plain text.
  bool get needsWarning =>
      !tls && !ServerConfig.isLoopback(host);

  /// Settings for this server, without anything of the one used before.
  ServerConfig toConfig() => ServerConfig(
        host: host,
        port: port,
        apiKey: apiKey,
        profile: 'default',
        allowUnencrypted: needsWarning,
      );

  /// Reads a scanned or pasted [text]. Throws a [PairingException].
  factory PairingCode.parse(String text) {
    final code = text.trim();
    if (!code.toLowerCase().startsWith('luna://pair')) throw _foreign;
    if (code.length > maxLength) throw _damaged;
    final rest = code.substring('luna://pair'.length);
    if (rest.isNotEmpty && !rest.startsWith('?')) throw _foreign;

    final values = <String, String>{};
    for (final part in rest.replaceFirst('?', '').split('&')) {
      if (part.isEmpty) continue;
      final equals = part.indexOf('=');
      if (equals < 1) throw _damaged;
      final String name, value;
      try {
        name = Uri.decodeComponent(part.substring(0, equals));
        value = Uri.decodeComponent(part.substring(equals + 1));
      } catch (_) {
        throw _damaged;
      }
      if (values.containsKey(name)) throw _damaged;
      values[name] = value;
    }

    final version = values['v'];
    if (version == null) throw _damaged;
    if (version != '1') {
      throw const PairingException(
          'This code is for a newer version. Please update the app.');
    }
    final port = values['port'] ?? '${ServerConfig.defaultPort}';
    final portNumber =
        RegExp(r'^\d{1,5}$').hasMatch(port) ? int.parse(port) : 0;
    if (portNumber < 1 || portNumber > 65535) {
      throw const PairingException(
          'The port in this pairing code is not valid.');
    }
    final tls = switch (values['tls'] ?? '1') {
      '1' => true,
      '0' => false,
      _ => throw _damaged,
    };
    final key = values['key'] ?? '';
    if (key.isEmpty ||
        key.length > maxKeyLength ||
        key.contains(RegExp(r'[\s\x00-\x1f\x7f-\x9f]'))) {
      throw const PairingException(
          'The API key in this pairing code is missing or not valid.');
    }
    return PairingCode(
      host: _checkHost(values['host'] ?? ''),
      port: portNumber,
      tls: tls,
      apiKey: key,
    );
  }

  static String _checkHost(String value) {
    const invalid = PairingException(
        'The server address in this pairing code is not valid.');
    if (value.isEmpty || value.length > 253) throw invalid;
    if (value.contains(':')) {
      try {
        Uri.parseIPv6Address(value);
        return value.toLowerCase();
      } on FormatException {
        throw invalid;
      }
    }
    // Shown and used in the ASCII form, so look-alike letters are noticed.
    final host = hostToAscii(value);
    if (host == null || host.length > 253) throw invalid;
    if (RegExp(r'^[\d.]+$').hasMatch(host)) {
      try {
        Uri.parseIPv4Address(host);
        return host;
      } on FormatException {
        throw invalid;
      }
    }
    final label = RegExp(r'^[a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?$');
    if (!host.split('.').every(label.hasMatch)) throw invalid;
    return host;
  }

  /// Without the key, so it can't end up in a log.
  @override
  String toString() => 'PairingCode';
}

import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';
import '../../utils/platform_utils.dart';

class ServerConfig {
  final String host;
  final int port;
  final String apiKey;
  final String profile;

  /// The user accepted that the API key and chats can travel in plain text.
  final bool allowUnencrypted;

  const ServerConfig({
    required this.host,
    required this.port,
    required this.apiKey,
    required this.profile,
    this.allowUnencrypted = false,
  });

  /// Release builds start empty: everyone connects to their own server.
  /// Other builds point at a server on the development machine.
  factory ServerConfig.defaults({bool release = kReleaseMode}) {
    if (release) {
      return const ServerConfig(
        host: '',
        port: 8080,
        apiKey: '',
        profile: 'default',
      );
    }
    var host = '127.0.0.1';
    if (!kIsWeb && Platform.isAndroid) {
      host = '10.0.2.2'; // Android emulator special IP
    } else if (isDesktop) {
      host = '127.0.0.1'; // Desktop platforms (Linux/Windows/macOS)
    }
    // Web and other platforms also default to 127.0.0.1
    return ServerConfig(
      host: host,
      port: 8080,
      apiKey: 'LUna',
      profile: 'default',
    );
  }

  /// Returns secure WebSocket URI (wss://) – WebSocket route is /ws
  Uri websocketUriSecure() {
    return Uri(
      scheme: 'wss',
      host: host,
      port: port == 443 ? null : port,
      path: '/ws',
    );
  }

  /// Returns insecure WebSocket URI (ws://) – WebSocket route is /ws
  Uri websocketUriInsecure() {
    return Uri(
      scheme: 'ws',
      host: host,
      port: port,
      path: '/ws',
    );
  }

  /// REST upload/API base (https) – same host/port semantics as [websocketUriSecure].
  Uri httpBaseUriSecure() {
    return Uri(
      scheme: 'https',
      host: host,
      port: port == 443 ? null : port,
    );
  }

  /// REST upload/API base (http) – same host/port semantics as [websocketUriInsecure].
  Uri httpBaseUriInsecure() {
    return Uri(
      scheme: 'http',
      host: host,
      port: port,
    );
  }

  /// True for loopback / emulator hosts that typically speak plain HTTP.
  bool get isLocalRestHost => _isLoopback(host);

  static bool _isLoopback(String host) {
    final h = host.toLowerCase();
    return h == 'localhost' ||
        h == '10.0.2.2' ||
        h == '::1' ||
        RegExp(r'^127(\.\d{1,3}){3}$').hasMatch(h);
  }

  /// Whether `http://` and `ws://` may be used at all. The API key goes with
  /// every request, so this never happens behind the user's back.
  bool get allowsPlainText => allowUnencrypted || isLocalRestHost;

  /// Whether the app may load [uri], on the Luna server or anywhere else.
  bool allowsUri(Uri uri) =>
      uri.isScheme('https') ||
      (uri.isScheme('http') && (allowUnencrypted || _isLoopback(uri.host)));

  /// WebSocket addresses to try, in order.
  List<Uri> websocketUris() => [
        websocketUriSecure(),
        if (allowsPlainText) websocketUriInsecure(),
      ];

  /// REST addresses to try, in order.
  List<Uri> httpBaseUris() => [
        httpBaseUriSecure(),
        if (allowsPlainText) httpBaseUriInsecure(),
      ];

  /// Why connecting makes no sense yet, or null.
  String? get problem {
    if (host.isEmpty) return 'Enter the address of your Luna server.';
    if (host.contains('/') || host.contains(RegExp(r'[\s@?#]'))) {
      return 'Enter only the host name or IP address, without "https://" '
          'or a path.';
    }
    if (host.contains(':') && !_isIPv6(host)) {
      return 'Enter the port in its own field.';
    }
    if (port < 1 || port > 65535) return 'The port must be 1 to 65535.';
    if (apiKey.isEmpty) return 'Enter the API key of your Luna server.';
    return null;
  }

  static bool _isIPv6(String value) {
    try {
      Uri.parseIPv6Address(value);
      return true;
    } on FormatException {
      return false;
    }
  }

  ServerConfig copyWith({
    String? host,
    int? port,
    String? apiKey,
    String? profile,
    bool? allowUnencrypted,
  }) {
    return ServerConfig(
      host: host ?? this.host,
      port: port ?? this.port,
      apiKey: apiKey ?? this.apiKey,
      profile: profile ?? this.profile,
      allowUnencrypted: allowUnencrypted ?? this.allowUnencrypted,
    );
  }
}

class ServerConfigNotifier extends Notifier<ServerConfig> {
  static const _hostKey = 'server_host';
  static const _portKey = 'server_port';
  static const _apiKeyKey = 'server_api_key';
  static const _profileKey = 'server_profile';
  static const _allowUnencryptedKey = 'server_allow_unencrypted';

  late final Future<void> _loadFuture;

  @override
  ServerConfig build() {
    _loadFuture = _loadFromPrefs();
    return ServerConfig.defaults();
  }

  /// Wait for saved config to be loaded from SharedPreferences.
  /// Call this before using config on startup.
  Future<void> ensureLoaded() => _loadFuture;

  Future<void> _loadFromPrefs() async {
    final prefs = await SharedPreferences.getInstance();
    final host = prefs.getString(_hostKey);
    final port = prefs.getInt(_portKey);
    final apiKey = prefs.getString(_apiKeyKey);
    final profile = prefs.getString(_profileKey);
    final allowUnencrypted = prefs.getBool(_allowUnencryptedKey);

    if (host != null ||
        port != null ||
        apiKey != null ||
        profile != null ||
        allowUnencrypted != null) {
      state = ServerConfig(
        host: host ?? ServerConfig.defaults().host,
        port: port ?? ServerConfig.defaults().port,
        apiKey: apiKey ?? ServerConfig.defaults().apiKey,
        profile: profile ?? ServerConfig.defaults().profile,
        allowUnencrypted: allowUnencrypted ?? false,
      );
    }
  }

  Future<void> _saveToPrefs() async {
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(_hostKey, state.host);
    await prefs.setInt(_portKey, state.port);
    await prefs.setString(_apiKeyKey, state.apiKey);
    await prefs.setString(_profileKey, state.profile);
    await prefs.setBool(_allowUnencryptedKey, state.allowUnencrypted);
  }

  void updateHost(String value) {
    state = state.copyWith(host: value.trim());
    _saveToPrefs();
  }

  void updatePort(int value) {
    state = state.copyWith(port: value);
    _saveToPrefs();
  }

  void updateApiKey(String value) {
    state = state.copyWith(apiKey: value.trim());
    _saveToPrefs();
  }

  void updateAllowUnencrypted(bool value) {
    state = state.copyWith(allowUnencrypted: value);
    _saveToPrefs();
  }

  void updateProfile(String value) {
    state = state.copyWith(profile: value.trim());
    _saveToPrefs();
  }
}

final serverConfigProvider =
    NotifierProvider<ServerConfigNotifier, ServerConfig>(
  ServerConfigNotifier.new,
);

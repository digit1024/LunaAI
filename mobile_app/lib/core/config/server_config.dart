import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../../phone/phone_access.dart';
import 'assistant_preferences.dart';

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

  /// The port of a server with HTTPS.
  static const int defaultPort = 443;

  /// Empty: everyone connects to their own server, and nothing is contacted
  /// before one is entered. For development a build that is not a release can
  /// be filled in with `--dart-define=LUNA_DEV_HOST=…`, `LUNA_DEV_PORT` and
  /// `LUNA_DEV_KEY`.
  factory ServerConfig.defaults({bool release = kReleaseMode}) => ServerConfig(
        host: release ? '' : const String.fromEnvironment('LUNA_DEV_HOST'),
        port: release
            ? defaultPort
            : const int.fromEnvironment('LUNA_DEV_PORT',
                defaultValue: defaultPort),
        apiKey: release ? '' : const String.fromEnvironment('LUNA_DEV_KEY'),
        profile: 'default',
      );

  /// What earlier development builds were filled in with, not a server that
  /// somebody chose.
  bool get isOldPlaceholder => host == '10.0.2.2' && apiKey == 'LUna';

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
  bool get isLocalRestHost => isLoopback(host);

  /// Traffic to these never leaves the device.
  static bool isLoopback(String host) {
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
      (uri.isScheme('http') && (allowUnencrypted || isLoopback(uri.host)));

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

  /// Set while a key is stored, to notice when it can no longer be read.
  static const _apiKeySavedKey = 'server_api_key_saved';
  static const _profileKey = 'server_profile';
  static const _allowUnencryptedKey = 'server_allow_unencrypted';

  static const _secureStorage = FlutterSecureStorage(
    aOptions: AndroidOptions(encryptedSharedPreferences: true),
  );

  late final Future<void> _loadFuture;
  Future<void> _apiKeyWrites = Future<void>.value();

  /// A key was saved, but the phone can't decrypt it: the user has to enter it
  /// again.
  bool get apiKeyLost => _apiKeyLost;
  bool _apiKeyLost = false;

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
    final apiKey = await _loadApiKey(prefs);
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
      if (state.isOldPlaceholder) await _forget(prefs);
    }
  }

  Future<void> _forget(SharedPreferences prefs) async {
    state = ServerConfig.defaults();
    for (final key in [_hostKey, _portKey, _apiKeyKey, _allowUnencryptedKey]) {
      await prefs.remove(key);
    }
    await _storeApiKey(prefs, '');
  }

  Future<String?> _loadApiKey(SharedPreferences prefs) async {
    // Earlier versions kept the key in plain preferences.
    final plain = prefs.getString(_apiKeyKey);
    if (plain != null) {
      // Kept until the encrypted copy is known to work.
      if (await _storeApiKey(prefs, plain)) await prefs.remove(_apiKeyKey);
      return plain;
    }
    String? key;
    try {
      key = await _secureStorage.read(key: _apiKeyKey);
    } catch (e) {
      debugPrint('Reading the server API key failed: ${e.runtimeType}');
    }
    if (key == null && (prefs.getBool(_apiKeySavedKey) ?? false)) {
      _apiKeyLost = true;
      return '';
    }
    return key;
  }

  /// Returns whether [key] can be read back.
  Future<bool> _storeApiKey(SharedPreferences prefs, String key) async {
    try {
      if (key.isEmpty) {
        await _secureStorage.delete(key: _apiKeyKey);
        await prefs.remove(_apiKeySavedKey);
        return true;
      }
      await prefs.setBool(_apiKeySavedKey, true);
      await _secureStorage.write(key: _apiKeyKey, value: key);
      return await _secureStorage.read(key: _apiKeyKey) == key;
    } catch (e) {
      debugPrint('Storing the server API key failed: ${e.runtimeType}');
      return false;
    }
  }

  Future<void> _saveToPrefs() async {
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(_hostKey, state.host);
    await prefs.setInt(_portKey, state.port);
    await prefs.setString(_profileKey, state.profile);
    await prefs.setBool(_allowUnencryptedKey, state.allowUnencrypted);
  }

  void updateHost(String value) {
    _leaveServer(value.trim(), state.port);
    state = state.copyWith(host: value.trim());
    _saveToPrefs();
  }

  /// The chat remembered for the assistant belongs to the server used so far,
  /// and so does the permission to use this phone.
  void _leaveServer(String host, int port) {
    if (host == state.host && port == state.port) return;
    unawaited(
        ref.read(assistantPreferencesProvider.notifier).rememberChat(null));
    unawaited(ref.read(phoneAccessProvider.notifier).forget());
  }

  void updatePort(int value) {
    _leaveServer(state.host, value);
    state = state.copyWith(port: value);
    _saveToPrefs();
  }

  void updateApiKey(String value) {
    final key = value.trim();
    _apiKeyLost = false;
    state = state.copyWith(apiKey: key);
    _apiKeyWrites = _apiKeyWrites.then((_) async {
      // Typing changes the key with every letter; store the latest one.
      if (!ref.mounted || state.apiKey != key) return;
      final prefs = await SharedPreferences.getInstance();
      await _storeApiKey(prefs, key);
      await prefs.remove(_apiKeyKey);
    });
  }

  /// Takes all settings at once, e.g. from a pairing code.
  void replaceWith(ServerConfig config) {
    _leaveServer(config.host, config.port);
    state = config;
    _saveToPrefs();
    updateApiKey(config.apiKey);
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

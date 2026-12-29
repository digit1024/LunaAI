import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/core/config/build_config.dart';
import 'package:luna_mobile/core/config/server_config.dart';

ServerConfig server(String host, {bool allow = false}) => ServerConfig(
      host: host,
      port: 8080,
      apiKey: 'k',
      profile: 'default',
      allowUnencrypted: allow,
    );

void main() {
  List<String> schemes(List<Uri> uris) => [for (final u in uris) u.scheme];

  test('only encrypted addresses unless local or allowed', () {
    for (final host in ['luna.example', '192.168.1.5', '10.0.2.20', '1.127.0.0']) {
      expect(schemes(server(host).httpBaseUris()), ['https'], reason: host);
      expect(schemes(server(host).websocketUris()), ['wss'], reason: host);
    }
    for (final config in [
      server('localhost'),
      server('127.0.0.1'),
      server('::1'),
      server('10.0.2.2'),
      server('192.168.1.5', allow: true),
    ]) {
      expect(schemes(config.httpBaseUris()), ['https', 'http']);
      expect(schemes(config.websocketUris()), ['wss', 'ws']);
    }
  });

  test('other addresses follow the same rule', () {
    final config = server('localhost');
    expect(config.allowsUri(Uri.parse('https://x.example/a')), isTrue);
    expect(config.allowsUri(Uri.parse('http://x.example/a')), isFalse);
    expect(config.allowsUri(Uri.parse('http://127.0.0.1/a')), isTrue);
    expect(config.allowsUri(Uri.parse('file:///a')), isFalse);
    expect(
      server('x', allow: true).allowsUri(Uri.parse('http://x.example/a')),
      isTrue,
    );
  });

  test('every build starts without a server, on the HTTPS port', () {
    for (final release in [true, false]) {
      final config = ServerConfig.defaults(release: release);
      expect(config.host, isEmpty);
      expect(config.port, 443);
      expect(config.apiKey, isEmpty);
      expect(config.allowUnencrypted, isFalse);
      expect(config.problem, isNotNull);
    }
  });

  test('finds what is wrong with the settings', () {
    expect(server('luna.example').problem, isNull);
    expect(server('fe80::1').problem, isNull);
    expect(server('').problem, contains('address'));
    expect(server('https://luna.example').problem, contains('host name'));
    expect(server('luna.example:8080').problem, contains('port'));
    expect(server('luna.example').copyWith(port: 0).problem, contains('port'));
    expect(server('luna.example').copyWith(apiKey: '').problem,
        contains('API key'));
  });

  test('build settings accept https addresses only', () {
    const empty = BuildConfig();
    expect(empty.reportUrl, isNull);
    expect(empty.privacyUrl, isNull);
    expect(empty.watchSync, isTrue);
    const plain = BuildConfig(reportUrl: 'http://x.example/r');
    expect(plain.reportUrl, isNull);
    const ok = BuildConfig(reportUrl: 'https://x.example/r');
    expect(ok.reportUrl.toString(), 'https://x.example/r');
  });
}

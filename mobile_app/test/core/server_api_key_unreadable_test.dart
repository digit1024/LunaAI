import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:shared_preferences/shared_preferences.dart';

// Apart from server_api_key_test.dart: the plugin's in-memory fake, once set,
// replaces this channel for good.
const _channel = MethodChannel('plugins.it_nomads.com/flutter_secure_storage');

void main() {
  final binding = TestWidgetsFlutterBinding.ensureInitialized();

  Future<(ServerConfigNotifier, ProviderContainer)> load() async {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    final notifier = container.read(serverConfigProvider.notifier);
    await notifier.ensureLoaded();
    return (notifier, container);
  }

  /// Secure storage where every call fails, or finds nothing.
  void broken({required bool throws}) {
    binding.defaultBinaryMessenger.setMockMethodCallHandler(_channel,
        (call) async {
      if (throws) throw PlatformException(code: 'Exception encountered');
      return null;
    });
    addTearDown(() => binding.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, null));
  }

  Future<SharedPreferences> prefs() => SharedPreferences.getInstance();
  Future<void> settle() => Future<void>.delayed(const Duration(milliseconds: 20));

  for (final throws in [true, false]) {
    test('unreadable storage asks again (${throws ? 'error' : 'no value'})',
        () async {
      SharedPreferences.setMockInitialValues(
          {'server_host': 'a.example', 'server_api_key_saved': true});
      broken(throws: throws);
      final (notifier, container) = await load();
      final config = container.read(serverConfigProvider);
      expect(notifier.apiKeyLost, isTrue);
      expect(config.host, 'a.example');
      expect(config.apiKey, isEmpty);
      expect(config.problem, contains('API key'));

      // Works for this session even if it can't be saved.
      notifier.updateApiKey('new');
      await settle();
      expect(container.read(serverConfigProvider).apiKey, 'new');
      expect(notifier.apiKeyLost, isFalse);
      expect((await prefs()).containsKey('server_api_key'), isFalse);
    });
  }

  test('a failed move keeps the old key for the next try', () async {
    SharedPreferences.setMockInitialValues(
        {'server_host': 'a.example', 'server_api_key': 'secret'});
    broken(throws: true);
    final (_, container) = await load();
    expect(container.read(serverConfigProvider).apiKey, 'secret');
    expect((await prefs()).getString('server_api_key'), 'secret');
  });
}

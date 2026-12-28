import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:shared_preferences/shared_preferences.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  Future<(ServerConfigNotifier, ProviderContainer)> load() async {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    final notifier = container.read(serverConfigProvider.notifier);
    await notifier.ensureLoaded();
    return (notifier, container);
  }

  Future<SharedPreferences> prefs() => SharedPreferences.getInstance();
  Future<String?> stored() =>
      const FlutterSecureStorage().read(key: 'server_api_key');
  Future<void> settle() => Future<void>.delayed(const Duration(milliseconds: 20));

  test('a plain key moves to secure storage', () async {
    SharedPreferences.setMockInitialValues(
        {'server_host': 'a.example', 'server_api_key': 'secret'});
    FlutterSecureStorage.setMockInitialValues({});
    final (_, container) = await load();
    expect(container.read(serverConfigProvider).apiKey, 'secret');
    expect(await stored(), 'secret');
    expect((await prefs()).containsKey('server_api_key'), isFalse);

    final (again, second) = await load();
    expect(second.read(serverConfigProvider).apiKey, 'secret');
    expect(again.apiKeyLost, isFalse);
  });

  test('typing stores the final key, and never in plain text', () async {
    SharedPreferences.setMockInitialValues({'server_host': 'a.example'});
    FlutterSecureStorage.setMockInitialValues({});
    final (notifier, _) = await load();
    for (final typed in ['s', 'se', 'sec']) {
      notifier.updateApiKey(typed);
    }
    notifier.updateHost('b.example');
    await settle();
    expect(await stored(), 'sec');
    expect((await prefs()).containsKey('server_api_key'), isFalse);

    notifier.updateApiKey('');
    await settle();
    expect(await stored(), isNull);
    final (cleared, _) = await load();
    expect(cleared.apiKeyLost, isFalse, reason: 'removed on purpose');
  });
}

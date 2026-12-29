import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/application/app_controller.dart';
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/core/config/build_config.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:luna_mobile/data/http/server_transport.dart';
import 'package:luna_mobile/data/ws/luna_ws_client.dart';
import 'package:luna_mobile/services/foreground_guard.dart';
import 'package:luna_mobile/services/notification_service.dart';
import 'package:luna_mobile/ui/screens/settings_screen.dart';
import 'package:luna_mobile/ui/screens/setup_screen.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../application/mcp_fakes.dart';

/// Never connects; records the attempts.
class _Socket extends LunaWsClient {
  final attempts = <ServerConfig>[];

  @override
  Future<void> connect(ServerConfig config) async {
    attempts.add(config);
    throw const ServerUnreachableException('TLS did not work');
  }
}

class _Notifications extends NotificationService {
  @override
  Future<void> init() async {}
}

void main() {
  late _Socket socket;
  late FakeBrowser browser;
  late ProviderContainer container;

  Future<void> pump(
    WidgetTester tester,
    Widget screen, {
    Map<String, Object> prefs = const {'server_host': '', 'server_api_key': ''},
    BuildConfig build = const BuildConfig(),
  }) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(400, 1200);
    addTearDown(tester.view.reset);
    SharedPreferences.setMockInitialValues(prefs);
    FlutterSecureStorage.setMockInitialValues({});
    socket = _Socket();
    browser = FakeBrowser();
    container = ProviderContainer(overrides: [
      notificationServiceProvider.overrideWithValue(_Notifications()),
      foregroundGuardProvider.overrideWithValue(ForegroundGuard()),
      wsClientProvider.overrideWithValue(socket),
      externalBrowserProvider.overrideWithValue(browser),
      buildConfigProvider.overrideWithValue(build),
    ]);
    addTearDown(container.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: MaterialApp(home: Scaffold(body: screen)),
    ));
    await tester.pumpAndSettle();
  }

  testWidgets('first run asks for a server and does not connect',
      (tester) async {
    await pump(tester, const SetupScreen());
    expect(container.read(appControllerProvider).pane, ActivePane.setup);
    expect(socket.attempts, isEmpty);

    // Coming back from the background changes nothing.
    await container.read(appControllerProvider.notifier).checkAndReconnect();
    expect(socket.attempts, isEmpty);

    await tester.tap(find.text('Connect'));
    await tester.pumpAndSettle();
    expect(find.text('Enter the address of your Luna server.'), findsOneWidget);
    await tester.enterText(find.widgetWithText(TextField, 'Host'), 'a.example');
    await tester.tap(find.text('Connect'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Enter the API key'), findsOneWidget);
    await tester.enterText(find.widgetWithText(TextField, 'API Key'), 'k');
    await tester.enterText(find.widgetWithText(TextField, 'Port'), '');
    await tester.tap(find.text('Connect'));
    await tester.pumpAndSettle();
    expect(find.text('Enter the port number.'), findsOneWidget);
    expect(socket.attempts, isEmpty);

    await tester.enterText(find.widgetWithText(TextField, 'Port'), '443');
    await tester.tap(find.text('Connect'));
    await tester.pump(const Duration(seconds: 5));
    await tester.pumpAndSettle();
    expect(socket.attempts, hasLength(3));
    expect(socket.attempts.first.port, 443);
    expect(find.text('TLS did not work'), findsOneWidget);
  });

  testWidgets('a clean install is empty and contacts nothing', (tester) async {
    await pump(tester, const SetupScreen(), prefs: const {});
    await tester.pump(const Duration(minutes: 1));
    final config = container.read(serverConfigProvider);
    expect((config.host, config.port, config.apiKey), ('', 443, ''));
    expect(container.read(appControllerProvider).pane, ActivePane.setup);
    expect(socket.attempts, isEmpty);
    expect(find.text('443'), findsWidgets);
    expect(find.textContaining('10.0.2.2'), findsNothing);
  });

  testWidgets('the values of old development builds are no server',
      (tester) async {
    await pump(tester, const SetupScreen(), prefs: {
      'server_host': '10.0.2.2',
      'server_port': 8080,
      'server_api_key': 'LUna',
    });
    await tester.pump(const Duration(minutes: 1));
    expect(socket.attempts, isEmpty);
    expect(container.read(serverConfigProvider).host, isEmpty);
    expect(container.read(serverConfigProvider).port, 443);
    final prefs = await SharedPreferences.getInstance();
    expect(prefs.getString('server_host'), isNull);
    expect(prefs.getBool('server_api_key_saved'), isNull);
  });

  testWidgets('a saved server is connected to at startup', (tester) async {
    await pump(tester, const SizedBox(), prefs: {
      'server_host': 'a.example',
      'server_api_key': 'k',
    });
    container.read(appControllerProvider);
    await tester.pump(const Duration(seconds: 5));
    await tester.pumpAndSettle();
    expect(socket.attempts, hasLength(3));
    expect(socket.attempts.first.allowUnencrypted, isFalse);
  });

  testWidgets('says when the saved key can no longer be read', (tester) async {
    await pump(tester, const SetupScreen(), prefs: {
      'server_host': 'a.example',
      'server_api_key_saved': true,
    });
    expect(socket.attempts, isEmpty);
    expect(find.textContaining('could not be read'), findsOneWidget);
    expect(find.text('a.example'), findsOneWidget);
  });

  testWidgets('links to the setup instructions', (tester) async {
    await pump(tester, const SetupScreen());
    expect(find.textContaining('your own Luna server'), findsOneWidget);
    await tester.tap(find.text('How to set up a server'));
    expect(browser.opened, [kServerSetupUrl]);
  });

  testWidgets('the API key is hidden until asked for', (tester) async {
    await pump(tester, const SetupScreen());
    bool obscured() => tester
        .widget<TextField>(find.widgetWithText(TextField, 'API Key'))
        .obscureText;
    expect(obscured(), isTrue);
    await tester.tap(find.byTooltip('Show key'));
    await tester.pump();
    expect(obscured(), isFalse);
    await tester.tap(find.byTooltip('Hide key'));
    await tester.pump();
    expect(obscured(), isTrue);
  });

  testWidgets('unencrypted connections are off, warned about and saved',
      (tester) async {
    await pump(tester, const SetupScreen());
    expect(container.read(serverConfigProvider).allowUnencrypted, isFalse);
    expect(find.textContaining('Warning:'), findsNothing);
    await tester.tap(find.text(kAllowUnencryptedLabel));
    await tester.pumpAndSettle();
    expect(container.read(serverConfigProvider).allowUnencrypted, isTrue);
    expect(find.textContaining('Warning:'), findsOneWidget);
    final prefs = await SharedPreferences.getInstance();
    expect(prefs.getBool('server_allow_unencrypted'), isTrue);
  });

  testWidgets('Send to Watch depends on the build', (tester) async {
    await pump(tester, const SetupScreen());
    expect(find.text('Send to Watch'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
    await pump(tester, const SetupScreen(),
        build: const BuildConfig(watchSync: false));
    expect(find.text('Send to Watch'), findsNothing);
  });

  testWidgets('the privacy policy can be read before connecting',
      (tester) async {
    await pump(tester, const SetupScreen());
    expect(find.text('Privacy policy'), findsNothing);
    await tester.pumpWidget(const SizedBox());
    await pump(tester, const SetupScreen(),
        build: const BuildConfig(privacyUrl: 'https://p.example/privacy'));
    await tester.tap(find.text('Privacy policy'));
    expect(browser.opened, ['https://p.example/privacy']);
  });

  testWidgets('Settings link the privacy policy and say where audio goes',
      (tester) async {
    await pump(tester, const SettingsScreen(),
        build: const BuildConfig(privacyUrl: 'https://p.example/privacy'));
    expect(find.textContaining('Alibaba Cloud'), findsOneWidget);
    expect(find.textContaining('this device only'), findsNothing);
    await tester.tap(find.text('Privacy policy'));
    expect(browser.opened, ['https://p.example/privacy']);

    await tester.pumpWidget(const SizedBox());
    await pump(tester, const SettingsScreen());
    expect(find.text('Privacy policy'), findsNothing);
  });
}

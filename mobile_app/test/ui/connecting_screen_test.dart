import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/application/app_controller.dart';
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:luna_mobile/core/config/theme_config.dart';
import 'package:luna_mobile/core/theme/app_palette.dart';
import 'package:luna_mobile/data/http/server_transport.dart';
import 'package:luna_mobile/data/ws/luna_ws_client.dart';
import 'package:luna_mobile/main.dart';
import 'package:luna_mobile/services/app_appearance.dart';
import 'package:luna_mobile/services/foreground_guard.dart';
import 'package:luna_mobile/services/notification_service.dart';
import 'package:luna_mobile/ui/screens/connecting_screen.dart';
import 'package:luna_mobile/ui/screens/setup_screen.dart';
import 'package:luna_mobile/ui/widgets/moon_logo.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// Every attempt waits for the test to end it.
class _Socket extends LunaWsClient {
  final attempts = <Completer<void>>[];
  int cancelled = 0;

  @override
  Future<void> connect(ServerConfig config) {
    attempts.add(Completer());
    return attempts.last.future;
  }

  @override
  void cancelConnect() => cancelled++;

  void fail() => attempts.last
      .completeError(const ServerUnreachableException('No route to it'));
}

class _Notifications extends NotificationService {
  @override
  Future<void> init() async {}
}

void main() {
  late _Socket socket;
  late ProviderContainer container;

  AppState state() => container.read(appControllerProvider);

  Future<void> launch(
    WidgetTester tester, {
    Size size = const Size(360, 780),
    Size? display,
    bool reducedMotion = false,
    ThemeConfig? theme,
  }) async {
    tester.view.devicePixelRatio = 3;
    tester.view.physicalSize = size * 3;
    tester.view.display.size = (display ?? size) * 3;
    addTearDown(tester.view.display.reset);
    tester.view.padding = const FakeViewPadding(top: 90, bottom: 48);
    addTearDown(tester.view.reset);
    if (reducedMotion) {
      tester.platformDispatcher.accessibilityFeaturesTestValue =
          const FakeAccessibilityFeatures(disableAnimations: true);
      addTearDown(
          tester.platformDispatcher.clearAccessibilityFeaturesTestValue);
    }
    SharedPreferences.setMockInitialValues(
        {'server_host': 'luna.example', 'server_port': 8443});
    FlutterSecureStorage.setMockInitialValues({'server_api_key': 'sekret'});
    socket = _Socket();
    container = ProviderContainer(overrides: [
      notificationServiceProvider.overrideWithValue(_Notifications()),
      foregroundGuardProvider.overrideWithValue(ForegroundGuard()),
      wsClientProvider.overrideWithValue(socket),
      if (theme != null) initialThemeConfigProvider.overrideWithValue(theme),
    ]);
    addTearDown(container.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: const LunaApp(),
    ));
  }

  /// Runs one attempt into a failure, up to the start of the next.
  Future<void> failAttempt(WidgetTester tester) async {
    socket.fail();
    await tester.pump();
    await tester.pump(const Duration(seconds: 2));
  }

  for (final size in const [Size(360, 780), Size(780, 360), Size(320, 480)]) {
    testWidgets('the moon is where the splash shows it, at $size',
        (tester) async {
      await launch(tester, size: size);
      Offset moon() => tester.getCenter(find.byType(MoonLogo));
      expect(moon(), size.center(Offset.zero));
      expect(tester.getSize(find.byType(MoonLogo)), const Size(120, 120));
      await tester.pump(const Duration(seconds: 1));
      await failAttempt(tester);
      expect(moon(), size.center(Offset.zero), reason: 'never moves');
      expect(tester.takeException(), isNull);
      container.read(appControllerProvider.notifier).openSetup();
      await tester.pump(const Duration(seconds: 3));
    });
  }

  testWidgets('a navigation bar of its own does not move the moon',
      (tester) async {
    await launch(tester,
        size: const Size(360, 732), display: const Size(360, 780));
    expect(tester.getCenter(find.byType(MoonLogo)).dy, 390);
    container.read(appControllerProvider.notifier).openSetup();
    await tester.pump();
  });

  testWidgets('the first frame has the saved theme', (tester) async {
    await launch(
      tester,
      theme: const ThemeConfig(
        preference: ThemePreference.dark,
        palette: AppPalette.ember,
        pureBlack: true,
      ),
    );
    final scheme = Theme.of(tester.element(find.byType(ConnectingScreen)))
        .colorScheme;
    expect(scheme, AppPalette.ember.scheme(Brightness.dark, pureBlack: true));
    container.read(appControllerProvider.notifier).openSetup();
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('connecting, trying again, failed, and another try',
      (tester) async {
    await launch(tester);
    await tester.pump(const Duration(milliseconds: 100));
    double opacity() => tester
        .widget<AnimatedOpacity>(find.descendant(
            of: find.byType(ConnectingScreen),
            matching: find.byType(AnimatedOpacity)))
        .opacity;
    expect(opacity(), 0, reason: 'a quick start shows only the moon');
    await tester.pump(const Duration(seconds: 1));
    expect(opacity(), 1);
    expect(find.text('Connecting to luna.example:8443'), findsOneWidget);
    expect(find.byType(LinearProgressIndicator), findsOneWidget);

    await failAttempt(tester);
    expect(find.text('Trying again (1 of 2)'), findsOneWidget);
    expect(find.textContaining('Is your Luna server running'), findsOneWidget);
    await failAttempt(tester);
    await failAttempt(tester);

    expect(find.text("Can't connect to luna.example:8443"), findsOneWidget);
    expect(find.text('No route to it'), findsOneWidget);
    expect(find.byType(LinearProgressIndicator), findsNothing);
    expect(find.textContaining('sekret'), findsNothing);
    expect(find.textContaining('--server'), findsNothing);

    await tester.tap(find.text('Try again'));
    await tester.pump(const Duration(seconds: 1));
    expect(socket.attempts, hasLength(4));
    expect(find.text('Connecting to luna.example:8443'), findsOneWidget);
    await failAttempt(tester);
    await failAttempt(tester);
    await failAttempt(tester);
    expect(find.text('Try again'), findsOneWidget, reason: 'still the start');

    await tester.ensureVisible(find.text('Connection settings'));
    await tester.tap(find.text('Connection settings'));
    await tester.pump();
    expect(find.byType(SetupScreen), findsOneWidget);
  });

  testWidgets('opening the settings gives up connecting', (tester) async {
    await launch(tester);
    await tester.pump(const Duration(seconds: 1));
    await tester.tap(find.text('Connection settings'));
    await tester.pump();
    expect(find.byType(SetupScreen), findsOneWidget);
    expect(socket.cancelled, 1);
    final button = tester.widget<FilledButton>(
        find.widgetWithText(FilledButton, 'Connect'));
    expect(button.onPressed, isNotNull);

    // The attempt that was under way ends later and changes nothing.
    socket.fail();
    await tester.pump(const Duration(seconds: 10));
    expect(socket.attempts, hasLength(1));
    expect(state().pane, ActivePane.setup);
    expect(state().error, isNull);

    // A new one started meanwhile is not disturbed.
    unawaited(container.read(appControllerProvider.notifier).connect());
    await tester.pump();
    expect(socket.attempts, hasLength(2));
    for (var i = 0; i < 3; i++) {
      await failAttempt(tester);
    }
    expect(state().startFailed, isFalse, reason: 'started from the settings');
    expect(find.text('No route to it'), findsOneWidget);
  });

  testWidgets('no animation with reduced motion', (tester) async {
    await launch(tester, reducedMotion: true);
    await tester.pump(const Duration(seconds: 1));
    expect(find.byType(LinearProgressIndicator), findsNothing);
    expect(find.text('Connecting to luna.example:8443'), findsOneWidget);
    expect(tester.hasRunningAnimations, isFalse);
    container.read(appControllerProvider.notifier).openSetup();
    await tester.pump();
  });

  test('system bars can be read on every background', () {
    for (final palette in AppPalette.values) {
      for (final (brightness, black) in [
        (Brightness.light, false),
        (Brightness.dark, false),
        (Brightness.dark, true),
      ]) {
        final scheme = palette.scheme(brightness, pureBlack: black);
        for (final sdk in [24, 26, 28, 29, 31, 36]) {
          final bars = AppAppearance(sdkInt: sdk).systemBars(scheme);
          final light = brightness == Brightness.light;
          expect(bars.statusBarColor, Colors.transparent);
          expect(bars.statusBarIconBrightness,
              light ? Brightness.dark : Brightness.light);
          final nav = bars.systemNavigationBarColor!;
          if (sdk >= 29) {
            expect(nav, Colors.transparent);
          } else if (sdk < 26) {
            expect(nav.computeLuminance(), lessThan(0.05),
                reason: 'white icons only');
          } else {
            expect(nav, scheme.surface);
          }
        }
      }
    }
  });

  testWidgets('screens with an app bar follow the theme too', (tester) async {
    await launch(
      tester,
      theme: const ThemeConfig(preference: ThemePreference.dark),
    );
    container.read(appControllerProvider.notifier).openSetup();
    await tester.pump(const Duration(seconds: 1));
    final style = SystemChrome.latestStyle!;
    expect(style.statusBarIconBrightness, Brightness.light);
    expect(style.systemNavigationBarIconBrightness, Brightness.light);
    unawaited(tester
        .state<NavigatorState>(find.byType(Navigator).first)
        .push(MaterialPageRoute<void>(
            builder: (_) => Scaffold(appBar: AppBar()))));
    await tester.pumpAndSettle();
    expect(SystemChrome.latestStyle!.statusBarIconBrightness, Brightness.light);
    expect(SystemChrome.latestStyle!.systemNavigationBarColor,
        Colors.transparent);
  });
}

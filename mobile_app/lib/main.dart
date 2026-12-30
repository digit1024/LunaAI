import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'application/app_controller.dart';
import 'application/app_state.dart';
import 'assistant/assistant_calls.dart';
import 'core/config/theme_config.dart';
import 'services/app_appearance.dart';
import 'services/foreground_guard.dart';
import 'services/notification_service.dart';
import 'ui/screens/chat_screen.dart';
import 'ui/screens/connecting_screen.dart';
import 'ui/screens/conversations_screen.dart';
import 'ui/screens/memories_screen.dart';
import 'ui/screens/mcp_servers_screen.dart';
import 'ui/screens/settings_screen.dart';
import 'ui/screens/setup_screen.dart';

void main() async {
  WidgetsFlutterBinding.ensureInitialized();
  // The system splash stays until runApp, so the first frame has the right
  // theme already.
  final (theme, appearance) = await (_readTheme(), AppAppearance.load()).wait;
  await appearance.useWholeScreen();
  final notificationService = NotificationService();
  final foregroundGuard = ForegroundGuard();

  runApp(
    ProviderScope(
      overrides: [
        initialThemeConfigProvider.overrideWithValue(theme),
        appAppearanceProvider.overrideWithValue(appearance),
        notificationServiceProvider.overrideWithValue(notificationService),
        foregroundGuardProvider.overrideWithValue(foregroundGuard),
      ],
      child: const LunaApp(),
    ),
  );
}

/// Null when the preferences can't be read quickly; they are applied later then.
Future<ThemeConfig?> _readTheme() async {
  try {
    return await ThemeConfigNotifier.read()
        .timeout(const Duration(seconds: 1));
  } catch (e) {
    debugPrint('Theme not known at start: $e');
    return null;
  }
}

class LunaApp extends ConsumerStatefulWidget {
  const LunaApp({super.key});

  @override
  ConsumerState<LunaApp> createState() => _LunaAppState();
}

class _LunaAppState extends ConsumerState<LunaApp> with WidgetsBindingObserver {
  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    // Note: init() is called automatically in AppController.build() via Future.microtask
    // No need to call it explicitly here

    // Finds out whether the assistant gesture started the app.
    ref.read(assistantCallsProvider);

    // After the first frame, not to delay it.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      _rememberAppearance(ref.read(themeConfigProvider));
      ref.listenManual(
          themeConfigProvider, (_, config) => _rememberAppearance(config));
    });
  }

  void _rememberAppearance(ThemeConfig config) {
    final brightness = switch (config.themeMode) {
      ThemeMode.light => Brightness.light,
      ThemeMode.dark => Brightness.dark,
      ThemeMode.system =>
        WidgetsBinding.instance.platformDispatcher.platformBrightness,
    };
    unawaited(ref.read(appAppearanceProvider).remember(config, brightness));
  }

  @override
  void didChangePlatformBrightness() {
    super.didChangePlatformBrightness();
    final config = ref.read(themeConfigProvider);
    if (config.preference == ThemePreference.system) {
      _rememberAppearance(config);
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    super.didChangeAppLifecycleState(state);
    
    if (state == AppLifecycleState.paused ||
        state == AppLifecycleState.detached) {
      // App going to background
      ref.read(appControllerProvider.notifier).setBackgrounded(true);
      if (state == AppLifecycleState.detached) {
        ref.read(appControllerProvider.notifier).releaseGuard();
      }
    } else if (state == AppLifecycleState.resumed) {
      // App resuming from background
      ref.read(appControllerProvider.notifier).setBackgrounded(false);
      // Check connection and reconnect if needed
      unawaited(
        ref.read(appControllerProvider.notifier).checkAndReconnect(),
      );
    }
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final themeConfig = ref.watch(themeConfigProvider);
    final appearance = ref.watch(appAppearanceProvider);

    return MaterialApp(
      title: 'Luna AI',
      navigatorKey: ref.watch(appNavigatorKeyProvider),
      scaffoldMessengerKey: ref.watch(appMessengerKeyProvider),
      themeMode: themeConfig.themeMode,
      theme: themeConfig.palette.theme(Brightness.light),
      darkTheme: themeConfig.palette.theme(
        Brightness.dark,
        pureBlack: themeConfig.pureBlack,
      ),
      builder: (context, child) => AnnotatedRegion<SystemUiOverlayStyle>(
        value: appearance.systemBars(Theme.of(context).colorScheme),
        child: child!,
      ),
      home: const _HomeRouter(),
    );
  }
}

class _HomeRouter extends ConsumerWidget {
  const _HomeRouter();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(appControllerProvider);

    if (state.pane == ActivePane.connecting || state.startFailed) {
      return const Scaffold(body: ConnectingScreen());
    }

    final child = switch (state.pane) {
      ActivePane.setup => const SetupScreen(),
      ActivePane.connecting => const ConnectingScreen(),
      ActivePane.conversations => const ConversationsScreen(),
      ActivePane.chat => const ChatScreen(),
      ActivePane.memories => const MemoriesScreen(),
      ActivePane.mcp => const McpServersScreen(),
      ActivePane.settings => const SettingsScreen(),
    };

    // Laid over the screen, which keeps e.g. a message being typed.
    final waits = state.pane != ActivePane.setup &&
        ref.watch(assistantCallsProvider) == AssistantStage.waitingVisibly;
    return Stack(
      children: [
        Scaffold(body: SafeArea(child: child)),
        if (waits)
          const Positioned.fill(child: Scaffold(body: ConnectingScreen())),
      ],
    );
  }
}

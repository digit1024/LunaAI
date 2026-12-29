import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../core/config/theme_config.dart';
import '../core/theme/splash_resources.dart';
import '../utils/platform_utils.dart';

/// Keeps the parts of the screen that Android draws in line with the app: the
/// splash of the next start and the system bars.
class AppAppearance {
  const AppAppearance({this.sdkInt = 35});

  /// Android API level; the newest look where it is not known.
  final int sdkInt;

  static const _channel = MethodChannel('com.luna.mobile/appearance');

  static Future<AppAppearance> load() async {
    if (!isAndroid) return const AppAppearance();
    try {
      return AppAppearance(
          sdkInt: await _channel.invokeMethod<int>('sdkInt') ?? 35);
    } catch (e) {
      debugPrint('Android version unknown: $e');
      return const AppAppearance();
    }
  }

  /// Draws the app behind the system bars, as Android 15 does anyway. Needs
  /// Android 10; older versions keep a navigation bar of their own.
  Future<void> useWholeScreen() =>
      SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge);

  /// Hands the theme to Android for the next start.
  Future<void> remember(ThemeConfig config, Brightness brightness) async {
    if (!isAndroid) return;
    final scheme =
        config.palette.scheme(brightness, pureBlack: config.pureBlack);
    try {
      await _channel.invokeMethod<void>('apply', {
        'mode': config.preference.name,
        'splashTheme':
            splashThemeName(config.palette, pureBlack: config.pureBlack),
        'background': scheme.surface.toARGB32(),
      });
    } catch (e) {
      debugPrint('Appearance not passed to Android: $e');
    }
  }

  /// System bars for screens with the background of [scheme].
  SystemUiOverlayStyle systemBars(ColorScheme scheme) {
    final dark = scheme.brightness == Brightness.dark;
    final icons = dark ? Brightness.light : Brightness.dark;
    return SystemUiOverlayStyle(
      statusBarColor: Colors.transparent,
      statusBarIconBrightness: icons,
      statusBarBrightness: scheme.brightness, // iOS
      systemStatusBarContrastEnforced: false,
      systemNavigationBarIconBrightness: icons,
      systemNavigationBarDividerColor: Colors.transparent,
      systemNavigationBarContrastEnforced: false,
      systemNavigationBarColor: switch (sdkInt) {
        >= 29 => Colors.transparent,
        // Before Android 8 the icons are always white.
        < 26 when !dark => Colors.black,
        _ => scheme.surface,
      },
    );
  }
}

/// Overridden in main.dart with what the device reports.
final appAppearanceProvider =
    Provider<AppAppearance>((_) => const AppAppearance());

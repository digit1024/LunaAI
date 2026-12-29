import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../theme/app_palette.dart';

/// Theme mode preference: system, light, or dark
enum ThemePreference { system, light, dark }

class ThemeConfig {
  final ThemePreference preference;

  /// Colour theme, used in both light and dark mode.
  final AppPalette palette;

  /// Black background in dark mode, for OLED screens.
  final bool pureBlack;

  const ThemeConfig({
    required this.preference,
    this.palette = AppPalette.lagoon,
    this.pureBlack = false,
  });

  factory ThemeConfig.defaults() => const ThemeConfig(
        preference: ThemePreference.system,
      );

  ThemeMode get themeMode {
    switch (preference) {
      case ThemePreference.light:
        return ThemeMode.light;
      case ThemePreference.dark:
        return ThemeMode.dark;
      case ThemePreference.system:
        return ThemeMode.system;
    }
  }

  ThemeConfig copyWith({
    ThemePreference? preference,
    AppPalette? palette,
    bool? pureBlack,
  }) {
    return ThemeConfig(
      preference: preference ?? this.preference,
      palette: palette ?? this.palette,
      pureBlack: pureBlack ?? this.pureBlack,
    );
  }
}

class ThemeConfigNotifier extends Notifier<ThemeConfig> {
  static const _themeKey = 'theme_preference';
  static const _paletteKey = 'theme_palette';
  static const _pureBlackKey = 'theme_pure_black';

  late final Future<void> _loadFuture;

  @override
  ThemeConfig build() {
    final initial = ref.watch(initialThemeConfigProvider);
    if (initial != null) {
      _loadFuture = Future<void>.value();
      return initial;
    }
    _loadFuture = _loadFromPrefs();
    return ThemeConfig.defaults();
  }

  Future<void> ensureLoaded() => _loadFuture;

  Future<void> _loadFromPrefs() async => state = await read();

  /// The saved choice.
  static Future<ThemeConfig> read() async {
    final prefs = await SharedPreferences.getInstance();
    // Unknown names (e.g. after a downgrade) fall back to the defaults.
    return ThemeConfig(
      preference:
          ThemePreference.values.asNameMap()[prefs.getString(_themeKey)] ??
              ThemePreference.system,
      palette: AppPalette.values.asNameMap()[prefs.getString(_paletteKey)] ??
          AppPalette.lagoon,
      pureBlack: prefs.getBool(_pureBlackKey) ?? false,
    );
  }

  Future<void> _saveToPrefs() async {
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(_themeKey, state.preference.name);
    await prefs.setString(_paletteKey, state.palette.name);
    await prefs.setBool(_pureBlackKey, state.pureBlack);
  }

  void setTheme(ThemePreference preference) {
    state = state.copyWith(preference: preference);
    _saveToPrefs();
  }

  void setPalette(AppPalette palette) {
    state = state.copyWith(palette: palette);
    _saveToPrefs();
  }

  void setPureBlack(bool value) {
    state = state.copyWith(pureBlack: value);
    _saveToPrefs();
  }

  void toggleDarkMode() {
    final next = switch (state.preference as ThemePreference) {
      ThemePreference.system => ThemePreference.dark,
      ThemePreference.dark => ThemePreference.light,
      ThemePreference.light => ThemePreference.system,
    };
    setTheme(next);
  }
}

/// The saved choice when it was read before the first frame, see main.dart.
final initialThemeConfigProvider = Provider<ThemeConfig?>((_) => null);

final themeConfigProvider =
    NotifierProvider<ThemeConfigNotifier, ThemeConfig>(
  ThemeConfigNotifier.new,
);


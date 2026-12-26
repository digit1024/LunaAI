import 'package:flutter/material.dart';

import 'app_theme.dart';

/// The colour themes the user can pick. Each has a light and a dark version.
///
/// All but [lagoon], the hand-tuned default, are generated from a seed colour,
/// which keeps text and background contrast right in both versions. Names are
/// stored in preferences: do not rename existing entries.
enum AppPalette {
  lagoon('Lagoon', Color(0xFF00677F), DynamicSchemeVariant.tonalSpot),
  ocean('Ocean', Color(0xFF1565E0), DynamicSchemeVariant.vibrant),
  midnight('Midnight', Color(0xFF3F51B5), DynamicSchemeVariant.tonalSpot),
  aurora('Aurora', Color(0xFF7C3AED), DynamicSchemeVariant.vibrant),
  orchid('Orchid', Color(0xFFB5179E), DynamicSchemeVariant.vibrant),
  rose('Rose', Color(0xFFC2416B), DynamicSchemeVariant.tonalSpot),
  ember('Ember', Color(0xFFE5391B), DynamicSchemeVariant.vibrant),
  honey('Honey', Color(0xFFE0A100), DynamicSchemeVariant.vibrant),
  forest('Forest', Color(0xFF2E7D32), DynamicSchemeVariant.tonalSpot),
  mint('Mint', Color(0xFF00A884), DynamicSchemeVariant.tonalSpot),
  mocha('Mocha', Color(0xFF7B5236), DynamicSchemeVariant.tonalSpot),
  graphite('Graphite', Color(0xFF6B7280), DynamicSchemeVariant.monochrome);

  const AppPalette(this.label, this.seed, this.variant);

  final String label;
  final Color seed;
  final DynamicSchemeVariant variant;

  static final Map<(AppPalette, Brightness, bool), ColorScheme> _schemes = {};
  static final Map<(AppPalette, Brightness, bool), ThemeData> _themes = {};

  /// The colours for [brightness]. [pureBlack] only affects the dark version.
  ColorScheme scheme(Brightness brightness, {bool pureBlack = false}) {
    final black = pureBlack && brightness == Brightness.dark;
    return _schemes.putIfAbsent((this, brightness, black), () {
      if (black) return _toPureBlack(scheme(brightness));
      if (this == lagoon) {
        return brightness == Brightness.dark
            ? AppTheme.darkScheme()
            : AppTheme.lightScheme();
      }
      return ColorScheme.fromSeed(
        seedColor: seed,
        brightness: brightness,
        dynamicSchemeVariant: variant,
      );
    });
  }

  ThemeData theme(Brightness brightness, {bool pureBlack = false}) {
    final black = pureBlack && brightness == Brightness.dark;
    return _themes.putIfAbsent(
      (this, brightness, black),
      () => AppTheme.theme(scheme(brightness, pureBlack: black)),
    );
  }

  /// Black background for OLED screens; raised surfaces stay just visible.
  static ColorScheme _toPureBlack(ColorScheme s) {
    Color darker(Color color) => Color.lerp(color, Colors.black, 0.4)!;
    return s.copyWith(
      surface: Colors.black,
      surfaceDim: Colors.black,
      surfaceContainerLowest: Colors.black,
      surfaceContainerLow: darker(s.surfaceContainerLow),
      surfaceContainer: darker(s.surfaceContainer),
      surfaceContainerHigh: darker(s.surfaceContainerHigh),
      surfaceContainerHighest: darker(s.surfaceContainerHighest),
    );
  }
}

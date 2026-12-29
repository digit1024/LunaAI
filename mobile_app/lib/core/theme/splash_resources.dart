import 'package:flutter/material.dart';

import 'app_palette.dart';

/// Name of the Android splash theme (`splash_themes.xml`) for a colour theme.
String splashThemeName(AppPalette palette, {required bool pureBlack}) =>
    'Splash_${palette.name}${pureBlack ? '_black' : ''}';

/// The Android resources that repeat the app's background colours, by path
/// under `res/`. Android shows them before any Dart code runs.
///
/// test/core/splash_resources_test.dart compares and writes the files.
Map<String, String> splashResources() {
  String hex(Color c) =>
      '#${(c.toARGB32() & 0xFFFFFF).toRadixString(16).padLeft(6, '0').toUpperCase()}';
  String colors(Brightness brightness) => [
        for (final palette in AppPalette.values)
          for (final black in [false, true])
            '    <color name="splash_${palette.name}${black ? '_black' : ''}">'
                '${hex(palette.scheme(brightness, pureBlack: black).surface)}'
                '</color>',
        '    <bool name="splash_is_light">${brightness == Brightness.light}</bool>',
      ].join('\n');
  String file(String body) => '<?xml version="1.0" encoding="utf-8"?>\n'
      '<!-- Generated from AppPalette, see lib/core/theme/splash_resources.dart -->\n'
      '<resources>\n$body\n</resources>\n';

  return {
    'values/splash_colors.xml': file(colors(Brightness.light)),
    'values-night/splash_colors.xml': file(colors(Brightness.dark)),
    'values-v31/splash_themes.xml': file([
      for (final palette in AppPalette.values)
        for (final black in [false, true])
          '    <style name="${splashThemeName(palette, pureBlack: black)}" parent="Theme.LunaMobile">\n'
              '        <item name="android:windowSplashScreenBackground">'
              '@color/splash_${palette.name}${black ? '_black' : ''}</item>\n'
              '    </style>',
    ].join('\n')),
  };
}

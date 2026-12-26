import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/core/config/theme_config.dart';
import 'package:luna_mobile/core/theme/app_palette.dart';
import 'package:luna_mobile/core/theme/app_theme.dart';
import 'package:luna_mobile/ui/screens/appearance_screen.dart';
import 'package:luna_mobile/ui/widgets/bubble_colors.dart';
import 'package:shared_preferences/shared_preferences.dart';

double contrast(Color a, Color b) {
  final x = a.computeLuminance(), y = b.computeLuminance();
  return (math.max(x, y) + 0.05) / (math.min(x, y) + 0.05);
}

void main() {
  test('text is readable in every theme', () {
    for (final palette in AppPalette.values) {
      for (final (brightness, black) in [
        (Brightness.light, false),
        (Brightness.dark, false),
        (Brightness.dark, true),
      ]) {
        final s = palette.scheme(brightness, pureBlack: black);
        for (final (name, text, background) in [
          ('surface', s.onSurface, s.surface),
          ('muted', s.onSurfaceVariant, s.surfaceContainerHighest),
          ('user bubble', s.onPrimaryContainer, s.primaryContainer),
          ('assistant bubble', s.onSecondaryContainer, s.secondaryContainer),
          ('button', s.onPrimary, s.primary),
          ('link', s.primary, s.surface),
        ]) {
          expect(contrast(text, background), greaterThanOrEqualTo(4.5),
              reason: '${palette.name} $brightness black=$black: $name');
        }
      }
    }
  });

  test('bubbles, code, quotes and links are readable in every theme', () {
    for (final palette in AppPalette.values) {
      for (final (brightness, black) in [
        (Brightness.light, false),
        (Brightness.dark, false),
        (Brightness.dark, true),
      ]) {
        final scheme = palette.scheme(brightness, pureBlack: black);
        for (final c in [
          BubbleColors.user(scheme),
          BubbleColors.assistant(scheme),
        ]) {
          final md = c.markdownStyle(const TextTheme());
          final quote = md.blockquoteDecoration! as BoxDecoration;
          final block = md.codeblockDecoration! as BoxDecoration;
          for (final (name, text, background) in [
            ('text', md.p!.color!, c.background),
            ('heading', md.h1!.color!, c.background),
            ('table', md.tableBody!.color!, c.background),
            ('timestamp', c.muted, c.background),
            ('link', md.a!.color!, c.background),
            ('quote', md.blockquote!.color!, quote.color!),
            ('inline code', md.code!.color!, md.code!.backgroundColor!),
            ('code block', md.code!.color!, block.color!),
          ]) {
            expect(contrast(text, background), greaterThanOrEqualTo(4.5),
                reason: '${palette.name} $brightness black=$black: $name');
          }
        }
        // Status icons in tool bubbles.
        for (final icon in [scheme.success, scheme.error, scheme.tertiary]) {
          expect(contrast(icon, scheme.surfaceContainerHighest),
              greaterThanOrEqualTo(3),
              reason: '${palette.name} $brightness black=$black: icon $icon');
        }
      }
    }
  });

  test('the default theme is unchanged; pure black only affects dark', () {
    expect(AppPalette.lagoon.scheme(Brightness.light), AppTheme.lightScheme());
    expect(AppPalette.lagoon.scheme(Brightness.dark), AppTheme.darkScheme());
    expect(AppPalette.rose.scheme(Brightness.dark, pureBlack: true).surface,
        Colors.black);
    expect(AppPalette.rose.scheme(Brightness.light, pureBlack: true),
        AppPalette.rose.scheme(Brightness.light));
  });

  test('loads saved choices and tolerates unknown ones', () async {
    Future<ThemeConfig> load(Map<String, Object> values) async {
      SharedPreferences.setMockInitialValues(values);
      final container = ProviderContainer();
      addTearDown(container.dispose);
      await container.read(themeConfigProvider.notifier).ensureLoaded();
      return container.read(themeConfigProvider);
    }

    // Saved by an older version of the app.
    final old = await load({'theme_preference': 'dark'});
    expect(old.preference, ThemePreference.dark);
    expect(old.palette, AppPalette.lagoon);

    final saved = await load({'theme_palette': 'ember', 'theme_pure_black': true});
    expect(saved.palette, AppPalette.ember);
    expect(saved.pureBlack, isTrue);

    expect((await load({'theme_palette': 'gone'})).palette, AppPalette.lagoon);
  });

  testWidgets('picking a theme applies and saves it', (tester) async {
    SharedPreferences.setMockInitialValues({});
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(400, 1000);
    addTearDown(tester.view.reset);
    final container = ProviderContainer();
    addTearDown(container.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: const MaterialApp(home: AppearanceScreen()),
    ));
    await tester.pumpAndSettle();
    for (final palette in AppPalette.values) {
      expect(find.text(palette.label), findsOneWidget);
    }
    await tester.tap(find.text('Aurora'));
    await tester.pumpAndSettle();
    expect(container.read(themeConfigProvider).palette, AppPalette.aurora);
    final prefs = await SharedPreferences.getInstance();
    expect(prefs.getString('theme_palette'), 'aurora');
  });
}

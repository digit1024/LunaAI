import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../core/config/theme_config.dart';
import '../../core/theme/app_palette.dart';

/// Light/dark mode, colour theme and the pure black option.
class AppearanceScreen extends ConsumerWidget {
  const AppearanceScreen({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final config = ref.watch(themeConfigProvider);
    final notifier = ref.read(themeConfigProvider.notifier);
    final brightness = Theme.of(context).brightness;
    final titleStyle = Theme.of(context).textTheme.titleMedium;

    return Scaffold(
      appBar: AppBar(title: const Text('Appearance')),
      body: SafeArea(
        top: false,
        child: ListView(
          padding: const EdgeInsets.all(16),
          children: [
            Text('Mode', style: titleStyle),
            const SizedBox(height: 12),
            SegmentedButton<ThemePreference>(
              segments: const [
                ButtonSegment(
                  value: ThemePreference.system,
                  label: Text('Auto'),
                  icon: Icon(Icons.brightness_auto),
                ),
                ButtonSegment(
                  value: ThemePreference.light,
                  label: Text('Light'),
                  icon: Icon(Icons.light_mode),
                ),
                ButtonSegment(
                  value: ThemePreference.dark,
                  label: Text('Dark'),
                  icon: Icon(Icons.dark_mode),
                ),
              ],
              selected: {config.preference},
              onSelectionChanged: (selected) =>
                  notifier.setTheme(selected.first),
            ),
            const SizedBox(height: 8),
            SwitchListTile(
              contentPadding: EdgeInsets.zero,
              title: const Text('Pure black'),
              subtitle: const Text('Black background in dark mode'),
              value: config.pureBlack,
              onChanged: config.preference == ThemePreference.light
                  ? null
                  : notifier.setPureBlack,
            ),
            const SizedBox(height: 16),
            Text('Colour theme', style: titleStyle),
            const SizedBox(height: 12),
            GridView.extent(
              shrinkWrap: true,
              physics: const NeverScrollableScrollPhysics(),
              maxCrossAxisExtent: 130,
              mainAxisSpacing: 12,
              crossAxisSpacing: 12,
              childAspectRatio: 0.78,
              children: [
                for (final palette in AppPalette.values)
                  _PaletteCard(
                    palette: palette,
                    scheme: palette.scheme(
                      brightness,
                      pureBlack: config.pureBlack,
                    ),
                    selected: palette == config.palette,
                    onTap: () => notifier.setPalette(palette),
                  ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

/// A miniature chat drawn in the palette's own colours.
class _PaletteCard extends StatelessWidget {
  const _PaletteCard({
    required this.palette,
    required this.scheme,
    required this.selected,
    required this.onTap,
  });

  final AppPalette palette;
  final ColorScheme scheme;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final current = Theme.of(context).colorScheme;
    return Semantics(
      button: true,
      selected: selected,
      label: '${palette.label} theme',
      excludeSemantics: true,
      onTap: onTap,
      child: Material(
        color: scheme.surface,
        clipBehavior: Clip.antiAlias,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(16),
          side: BorderSide(
            color: selected ? current.primary : current.outlineVariant,
            width: selected ? 3 : 1,
          ),
        ),
        child: InkWell(
          onTap: onTap,
          child: Padding(
            padding: const EdgeInsets.all(10),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Expanded(
                  child: Column(
                    mainAxisAlignment: MainAxisAlignment.spaceEvenly,
                    children: [
                      _bubble(scheme.primaryContainer,
                          scheme.onPrimaryContainer, Alignment.centerRight, 0.6),
                      _bubble(
                          scheme.secondaryContainer,
                          scheme.onSecondaryContainer,
                          Alignment.centerLeft,
                          0.8),
                      Row(
                        children: [
                          _dot(scheme.primary),
                          _dot(scheme.secondary),
                          _dot(scheme.tertiary),
                        ],
                      ),
                    ],
                  ),
                ),
                Row(
                  children: [
                    Expanded(
                      child: Text(
                        palette.label,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: Theme.of(context)
                            .textTheme
                            .labelLarge
                            ?.copyWith(color: scheme.onSurface),
                      ),
                    ),
                    if (selected)
                      Icon(Icons.check_circle, size: 18, color: scheme.primary),
                  ],
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  Widget _bubble(Color fill, Color line, Alignment side, double width) {
    return Align(
      alignment: side,
      child: FractionallySizedBox(
        widthFactor: width,
        child: Container(
          height: 20,
          padding: const EdgeInsets.symmetric(horizontal: 8),
          alignment: Alignment.centerLeft,
          decoration: BoxDecoration(
            color: fill,
            borderRadius: BorderRadius.circular(8),
          ),
          child: Container(
            height: 3,
            decoration: BoxDecoration(
              color: line.withValues(alpha: 0.7),
              borderRadius: BorderRadius.circular(2),
            ),
          ),
        ),
      ),
    );
  }

  Widget _dot(Color color) => Container(
        width: 14,
        height: 14,
        margin: const EdgeInsets.only(right: 6),
        decoration: BoxDecoration(color: color, shape: BoxShape.circle),
      );
}

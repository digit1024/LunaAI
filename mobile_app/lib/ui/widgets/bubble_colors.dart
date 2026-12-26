import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_markdown_plus/flutter_markdown_plus.dart';

/// Every colour used inside a filled chat bubble.
///
/// Text on a bubble must use the colour paired with that bubble: the general
/// `onSurface` is only guaranteed to be readable on plain surfaces, and in
/// some themes a dark-mode bubble is light.
class BubbleColors {
  BubbleColors._(ColorScheme scheme, this.background, this.text)
      : muted = Color.alphaBlend(text.withValues(alpha: 0.88), background),
        accent = _contrast(scheme.primary, background) >= 4.5
            ? scheme.primary
            : text,
        line = Color.alphaBlend(text.withValues(alpha: 0.3), background),
        quoteBackground =
            Color.alphaBlend(text.withValues(alpha: 0.08), background),
        codeBackground = scheme.surfaceContainerLowest,
        codeText = scheme.onSurface;

  BubbleColors.user(ColorScheme scheme)
      : this._(scheme, scheme.primaryContainer, scheme.onPrimaryContainer);

  BubbleColors.assistant(ColorScheme scheme)
      : this._(scheme, scheme.secondaryContainer, scheme.onSecondaryContainer);

  final Color background;
  final Color text;

  /// Timestamps and secondary icons.
  final Color muted;

  /// Links and active icons: the theme's primary where it is readable on the
  /// bubble, otherwise the text colour.
  final Color accent;

  /// Borders and rules.
  final Color line;
  final Color quoteBackground;
  final Color codeBackground;
  final Color codeText;

  static double _contrast(Color a, Color b) {
    final x = a.computeLuminance(), y = b.computeLuminance();
    return (math.max(x, y) + 0.05) / (math.min(x, y) + 0.05);
  }

  /// Markdown styling for this bubble. Sets every colour explicitly: the
  /// package defaults use fixed blues for links and quotes.
  MarkdownStyleSheet markdownStyle(TextTheme textTheme) {
    TextStyle on(TextStyle? style) =>
        (style ?? const TextStyle()).copyWith(color: text);
    final body = on(textTheme.bodyMedium);
    return MarkdownStyleSheet(
      p: body,
      h1: on(textTheme.headlineSmall),
      h2: on(textTheme.titleLarge),
      h3: on(textTheme.titleMedium),
      h4: on(textTheme.bodyLarge),
      h5: on(textTheme.bodyLarge),
      h6: on(textTheme.bodyLarge),
      listBullet: body,
      img: body,
      tableHead: body.copyWith(fontWeight: FontWeight.w600),
      tableBody: body,
      tableBorder: TableBorder.all(color: line),
      checkbox: body.copyWith(color: accent),
      a: TextStyle(
        color: accent,
        decoration: TextDecoration.underline,
        decorationColor: accent,
      ),
      code: body.copyWith(
        color: codeText,
        backgroundColor: codeBackground,
        fontFamily: 'monospace',
        fontSize: (body.fontSize ?? 14) * 0.9,
      ),
      codeblockPadding: const EdgeInsets.all(10),
      codeblockDecoration: BoxDecoration(
        color: codeBackground,
        border: Border.all(color: line),
        borderRadius: BorderRadius.circular(8),
      ),
      blockquote: body,
      blockquotePadding: const EdgeInsets.fromLTRB(12, 8, 8, 8),
      blockquoteDecoration: BoxDecoration(
        color: quoteBackground,
        border: Border(left: BorderSide(color: accent, width: 3)),
      ),
      horizontalRuleDecoration: BoxDecoration(
        border: Border(top: BorderSide(color: line)),
      ),
    );
  }
}

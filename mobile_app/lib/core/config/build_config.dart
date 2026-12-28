import 'package:flutter_riverpod/flutter_riverpod.dart';

/// Where to read how to set up a Luna server.
const kServerSetupUrl =
    'https://github.com/digit1024/LunaAI#getting-started';

/// Choices made at build time with `--dart-define`; see scripts/build_play.sh.
class BuildConfig {
  const BuildConfig({
    this.watchSync = const bool.fromEnvironment(
      'WATCH_SYNC',
      defaultValue: true,
    ),
    String reportUrl = const String.fromEnvironment('REPORT_URL'),
    String privacyUrl = const String.fromEnvironment('PRIVACY_URL'),
  })  : _reportUrl = reportUrl,
        _privacyUrl = privacyUrl;

  /// Offers "Send to Watch" on the connection screen.
  final bool watchSync;

  final String _reportUrl;
  final String _privacyUrl;

  /// Receives reports about AI content, see docs/report_api.md. Null hides
  /// the report actions.
  Uri? get reportUrl => _https(_reportUrl);

  /// Null hides the link in Settings.
  Uri? get privacyUrl => _https(_privacyUrl);

  static Uri? _https(String value) {
    final uri = Uri.tryParse(value.trim());
    return uri != null && uri.isScheme('https') && uri.host.isNotEmpty
        ? uri
        : null;
  }
}

/// Overridable in tests.
final buildConfigProvider = Provider<BuildConfig>((_) => const BuildConfig());

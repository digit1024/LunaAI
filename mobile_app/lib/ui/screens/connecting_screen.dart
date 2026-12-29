import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../application/app_controller.dart';
import '../../core/config/server_config.dart';
import '../../data/http/server_transport.dart';
import '../widgets/moon_logo.dart';
import '../widgets/moon_shapes.dart';

/// Shown from the first frame until the server answers. Takes over from the
/// system splash: the same background, and the moon in the same place.
///
/// Fills the whole window, including the space under the system bars.
class ConnectingScreen extends ConsumerStatefulWidget {
  const ConnectingScreen({super.key});

  @override
  ConsumerState<ConnectingScreen> createState() => _ConnectingScreenState();
}

class _ConnectingScreenState extends ConsumerState<ConnectingScreen> {
  /// A server nearby answers sooner; then only the moon is seen.
  static const _detailsDelay = Duration(milliseconds: 600);

  bool _showDetails = false;
  late final Timer _detailsTimer;

  @override
  void initState() {
    super.initState();
    _detailsTimer =
        Timer(_detailsDelay, () => setState(() => _showDetails = true));
  }

  @override
  void dispose() {
    _detailsTimer.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final failed =
        ref.watch(appControllerProvider.select((s) => s.startFailed));
    final reducedMotion = MediaQuery.disableAnimationsOf(context);
    final details = AnimatedOpacity(
      opacity: _showDetails || failed ? 1 : 0,
      duration:
          reducedMotion ? Duration.zero : const Duration(milliseconds: 250),
      child: IgnorePointer(
        ignoring: !_showDetails && !failed,
        child: _Details(reducedMotion: reducedMotion),
      ),
    );

    return LayoutBuilder(builder: (context, constraints) {
      final size = constraints.biggest;
      final center = _windowCenter(context, size);
      final padding = MediaQuery.paddingOf(context);
      const half = kSplashMoonSize / 2;
      final below = center.dy + half + 16;
      final beside = center.dx + half + 24;
      // Little room under the moon, e.g. in landscape: use the side.
      final sideways = size.height - below < 300 && size.width - beside > 260;

      return Stack(
        children: [
          Positioned(
            left: center.dx - half,
            top: center.dy - half,
            child: const MoonLogo(),
          ),
          if (sideways)
            Positioned(
              left: beside,
              right: math.max(24, padding.right),
              top: padding.top,
              bottom: padding.bottom,
              child: Center(child: SingleChildScrollView(child: details)),
            )
          else
            Positioned(
              left: 24,
              right: 24,
              top: below,
              bottom: padding.bottom,
              child: Align(
                alignment: Alignment.topCenter,
                child: SingleChildScrollView(
                  padding: const EdgeInsets.only(bottom: 16),
                  child: details,
                ),
              ),
            ),
        ],
      );
    });
  }

  /// The splash is centred in the window. Up to Android 9 the navigation bar
  /// takes a part of it away from Flutter, at the bottom or on the right.
  static Offset _windowCenter(BuildContext context, Size size) {
    final view = View.of(context);
    final display = view.display.size / view.devicePixelRatio;
    final dx = display.width - size.width;
    final dy = display.height - size.height;
    // More than a bar: a split screen or a window, with a centre of its own.
    if (dx < 0 || dy < 0 || dx > 96 || dy > 96) {
      return size.center(Offset.zero);
    }
    return display.center(Offset.zero);
  }
}

class _Details extends ConsumerWidget {
  const _Details({required this.reducedMotion});

  final bool reducedMotion;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(appControllerProvider);
    final controller = ref.read(appControllerProvider.notifier);
    final config = ref.watch(serverConfigProvider);
    final theme = Theme.of(context);
    final muted = theme.colorScheme.onSurfaceVariant;
    final server =
        config.port == 443 ? config.host : '${config.host}:${config.port}';
    final attempt = state.connectionAttempt;
    final failed = state.startFailed;

    final status = failed
        ? "Can't connect to $server"
        : attempt > 1
            ? 'Trying again (${attempt - 1} of '
                '${AppController.maxConnectionAttempts - 1})'
            : 'Connecting to $server';

    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        Text('Luna AI', style: theme.textTheme.headlineSmall),
        const SizedBox(height: 8),
        Semantics(
          liveRegion: true,
          child: Text(
            // Nothing to name before the settings are loaded.
            config.host.isEmpty ? 'Starting' : status,
            textAlign: TextAlign.center,
            style: theme.textTheme.bodyLarge
                ?.copyWith(color: failed ? null : muted),
          ),
        ),
        const SizedBox(height: 16),
        if (failed)
          Text(
            state.error ?? '',
            textAlign: TextAlign.center,
            style: theme.textTheme.bodyMedium
                ?.copyWith(color: theme.colorScheme.error),
          )
        else
          SizedBox(
            width: 120,
            height: 3,
            // Without motion the text alone tells what is going on.
            child: reducedMotion
                ? null
                : LinearProgressIndicator(
                    borderRadius: BorderRadius.circular(2),
                    backgroundColor: theme.colorScheme.surfaceContainerHighest,
                  ),
          ),
        // Other errors say themselves what to do.
        if (failed ? state.error == kServerUnreachable : attempt > 1) ...[
          const SizedBox(height: 12),
          Text(
            'Is your Luna server running, and can this phone reach it over '
            'the current network?',
            textAlign: TextAlign.center,
            style: theme.textTheme.bodySmall?.copyWith(color: muted),
          ),
        ],
        const SizedBox(height: 20),
        if (failed)
          FilledButton(
            onPressed: () => unawaited(controller.connect()),
            child: const Text('Try again'),
          ),
        TextButton(
          onPressed: controller.openSetup,
          child: const Text('Connection settings'),
        ),
      ],
    );
  }
}

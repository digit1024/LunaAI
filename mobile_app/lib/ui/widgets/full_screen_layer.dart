import 'package:flutter/material.dart';

/// Shows [layer] over the whole window, wherever this widget sits in the tree.
///
/// The layer escapes parent layouts and any enclosing [SafeArea], so it also
/// covers the area behind the system bars. Routes pushed later (settings,
/// dialogs) still appear above it. [layer] gets the real window insets and can
/// use its own [SafeArea].
class FullScreenLayer extends StatefulWidget {
  const FullScreenLayer({super.key, required this.layer, required this.child});

  /// The full-screen content, or null to show only [child].
  final Widget? layer;
  final Widget child;

  @override
  State<FullScreenLayer> createState() => _FullScreenLayerState();
}

class _FullScreenLayerState extends State<FullScreenLayer> {
  // Always "showing": an absent layer simply builds to nothing, which avoids
  // toggling the portal while the tree is building.
  final OverlayPortalController _portal = OverlayPortalController()..show();

  @override
  Widget build(BuildContext context) {
    return OverlayPortal(
      controller: _portal,
      overlayChildBuilder: (context) {
        final layer = widget.layer;
        if (layer == null) return const SizedBox.shrink();
        return Positioned.fill(
          // An enclosing SafeArea zeroes the inherited padding; read the
          // insets from the window again.
          child: MediaQuery.fromView(view: View.of(context), child: layer),
        );
      },
      child: widget.child,
    );
  }
}

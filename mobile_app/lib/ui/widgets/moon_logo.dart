import 'package:flutter/material.dart';

import 'moon_shapes.dart';

/// The Luna moon, the same drawing as on the system splash.
class MoonLogo extends StatelessWidget {
  const MoonLogo({super.key, this.size = kSplashMoonSize});

  final double size;

  @override
  Widget build(BuildContext context) => ExcludeSemantics(
        child: RepaintBoundary(
          child: CustomPaint(
            size: Size.square(size),
            painter: const _MoonPainter(),
          ),
        ),
      );
}

class _MoonPainter extends CustomPainter {
  const _MoonPainter();

  @override
  void paint(Canvas canvas, Size size) {
    canvas
      ..translate(size.width / 2, size.height / 2)
      ..scale(size.width / moonWidth)
      ..translate(-moonCenter.dx, -moonCenter.dy)
      ..drawPath(moonBody, Paint()..color = moonDark)
      ..drawPath(moonShade, Paint()..color = moonLight)
      ..drawPath(
        moonTraces,
        Paint()
          ..color = moonCyan
          ..style = PaintingStyle.stroke
          ..strokeWidth = moonTraceWidth
          ..strokeCap = StrokeCap.round
          ..strokeJoin = StrokeJoin.round,
      );
    final dot = Paint()..color = moonCyan;
    for (final center in moonDots) {
      canvas.drawCircle(center, moonDotRadius, dot);
    }
  }

  @override
  bool shouldRepaint(_MoonPainter oldDelegate) => false;
}

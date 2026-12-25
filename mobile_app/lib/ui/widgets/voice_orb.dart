import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import '../../application/app_state.dart';

/// Colours of the orb for each voice state: (primary, secondary).
(Color, Color) voiceOrbPalette(VoiceModeState state) {
  switch (state) {
    case VoiceModeState.idle:
      return (const Color(0xFF5C6BC0), const Color(0xFF26C6DA));
    case VoiceModeState.listening:
      return (const Color(0xFF00E5FF), const Color(0xFF2979FF));
    case VoiceModeState.transcribing:
    case VoiceModeState.thinking:
      return (const Color(0xFF9575FF), const Color(0xFF00B8D4));
    case VoiceModeState.speaking:
      return (const Color(0xFFFF8A65), const Color(0xFFFFCA28));
    case VoiceModeState.error:
      return (const Color(0xFFFF5252), const Color(0xFF8E24AA));
  }
}

/// A living blob that breathes when idle, follows your voice while listening,
/// swirls while thinking and pulses with speech while Luna talks.
class VoiceOrb extends StatefulWidget {
  const VoiceOrb({
    super.key,
    required this.state,
    required this.level,
    required this.hearingSpeech,
    required this.working,
    required this.holding,
    this.size = 260,
  });

  final VoiceModeState state;

  /// Mic loudness 0..1 (only meaningful while listening).
  final ValueListenable<double> level;
  final ValueListenable<bool> hearingSpeech;

  /// A tool is running.
  final bool working;
  final ValueListenable<bool> holding;
  final double size;

  @override
  State<VoiceOrb> createState() => _VoiceOrbState();
}

class _VoiceOrbState extends State<VoiceOrb>
    with SingleTickerProviderStateMixin {
  late final AnimationController _clock;
  double _energy = 0;
  double _lastT = 0;
  Color _primary = voiceOrbPalette(VoiceModeState.idle).$1;
  Color _secondary = voiceOrbPalette(VoiceModeState.idle).$2;

  @override
  void initState() {
    super.initState();
    _clock = AnimationController(
      vsync: this,
      duration: const Duration(seconds: 60),
    )..repeat();
    final palette = voiceOrbPalette(widget.state);
    _primary = palette.$1;
    _secondary = palette.$2;
  }

  @override
  void dispose() {
    _clock.dispose();
    super.dispose();
  }

  double _targetEnergy(double t) {
    switch (widget.state) {
      case VoiceModeState.listening:
        final base = widget.hearingSpeech.value ? 0.12 : 0.05;
        return math.max(base, widget.level.value);
      case VoiceModeState.speaking:
        // Syllable-rate wobble: a few incommensurate sines read as speech.
        final s = 0.5 +
            0.5 * math.sin(t * 11.0) * math.sin(t * 3.3 + 1.1) +
            0.15 * math.sin(t * 23.0);
        return 0.22 + 0.4 * s.clamp(0.0, 1.0);
      case VoiceModeState.transcribing:
      case VoiceModeState.thinking:
        return 0.10 + 0.05 * math.sin(t * 2.2);
      case VoiceModeState.idle:
        return 0.04 + 0.03 * math.sin(t * 1.3);
      case VoiceModeState.error:
        return 0.03;
    }
  }

  @override
  Widget build(BuildContext context) {
    return RepaintBoundary(
      child: AnimatedBuilder(
        animation: Listenable.merge([_clock, widget.holding]),
        builder: (context, _) {
          final t = _clock.value * 60;
          final dt = (t - _lastT).abs().clamp(0.0, 0.1);
          _lastT = t;
          final target = _targetEnergy(t);
          final k = target > _energy ? 0.35 : 0.08;
          _energy += (target - _energy) * k;

          // Glide between palettes instead of snapping on state changes.
          final palette = voiceOrbPalette(widget.state);
          final c = (dt * 4).clamp(0.02, 0.25);
          _primary = Color.lerp(_primary, palette.$1, c)!;
          _secondary = Color.lerp(_secondary, palette.$2, c)!;

          return CustomPaint(
            size: Size.square(widget.size),
            painter: _OrbPainter(
              t: t,
              energy: _energy,
              primary: _primary,
              secondary: _secondary,
              swirling: widget.state == VoiceModeState.thinking ||
                  widget.state == VoiceModeState.transcribing,
              working: widget.working,
              holding: widget.holding.value,
            ),
          );
        },
      ),
    );
  }
}

class _OrbPainter extends CustomPainter {
  _OrbPainter({
    required this.t,
    required this.energy,
    required this.primary,
    required this.secondary,
    required this.swirling,
    required this.working,
    required this.holding,
  });

  final double t;
  final double energy;
  final Color primary;
  final Color secondary;
  final bool swirling;
  final bool working;
  final bool holding;

  @override
  void paint(Canvas canvas, Size size) {
    final center = size.center(Offset.zero);
    final base = size.width * 0.27;
    final radius = base * (1 + energy * 0.35);

    // Outer glow.
    final glow = Paint()
      ..shader = RadialGradient(
        colors: [
          primary.withValues(alpha: 0.35 + energy * 0.35),
          secondary.withValues(alpha: 0.10),
          Colors.transparent,
        ],
        stops: const [0.0, 0.55, 1.0],
      ).createShader(Rect.fromCircle(center: center, radius: size.width / 2));
    canvas.drawCircle(center, size.width / 2, glow);

    // Two soft layers of the blob, slightly out of phase.
    for (var layer = 0; layer < 2; layer++) {
      final path = _blobPath(
        center,
        radius * (layer == 0 ? 1.08 : 1.0),
        phase: layer * 1.7,
        wobble: 0.04 + energy * (layer == 0 ? 0.22 : 0.16),
      );
      final rect = Rect.fromCircle(center: center, radius: radius * 1.3);
      final paint = Paint()
        ..shader = SweepGradient(
          colors: [primary, secondary, primary],
          transform: GradientRotation(t * (swirling ? 1.6 : 0.35) + layer),
        ).createShader(rect);
      if (layer == 0) {
        paint.color = primary.withValues(alpha: 0.35);
        paint.maskFilter = const MaskFilter.blur(BlurStyle.normal, 14);
      }
      canvas.drawPath(path, paint);
    }

    // Glassy highlight.
    final highlight = Paint()
      ..shader = RadialGradient(
        center: const Alignment(-0.35, -0.45),
        radius: 0.9,
        colors: [
          Colors.white.withValues(alpha: 0.45),
          Colors.white.withValues(alpha: 0.0),
        ],
      ).createShader(Rect.fromCircle(center: center, radius: radius));
    canvas.drawCircle(center, radius * 0.92, highlight);

    if (swirling) _drawComet(canvas, center, radius * 1.32);
    if (working) _drawSatellites(canvas, center, radius * 1.5);
    if (holding) {
      final ring = Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 3
        ..color = Colors.white.withValues(alpha: 0.75);
      canvas.drawCircle(center, radius * 1.22, ring);
    }
  }

  Path _blobPath(
    Offset center,
    double radius, {
    required double phase,
    required double wobble,
  }) {
    const points = 96;
    final path = Path();
    for (var i = 0; i <= points; i++) {
      final a = i / points * 2 * math.pi;
      final r = radius *
          (1 +
              wobble *
                  (0.55 * math.sin(3 * a + t * 1.9 + phase) +
                      0.30 * math.sin(5 * a - t * 2.7 + phase * 2) +
                      0.15 * math.sin(7 * a + t * 4.1)));
      final p = center + Offset(math.cos(a) * r, math.sin(a) * r);
      if (i == 0) {
        path.moveTo(p.dx, p.dy);
      } else {
        path.lineTo(p.dx, p.dy);
      }
    }
    return path..close();
  }

  void _drawComet(Canvas canvas, Offset center, double radius) {
    final rect = Rect.fromCircle(center: center, radius: radius);
    final start = t * 3.2;
    final paint = Paint()
      ..style = PaintingStyle.stroke
      ..strokeCap = StrokeCap.round
      ..strokeWidth = 3.5
      ..shader = SweepGradient(
        colors: [
          Colors.transparent,
          secondary.withValues(alpha: 0.9),
          Colors.white,
        ],
        stops: const [0.0, 0.85, 1.0],
        transform: GradientRotation(start),
      ).createShader(rect);
    canvas.drawArc(rect, start, math.pi * 1.2, false, paint);
  }

  void _drawSatellites(Canvas canvas, Offset center, double radius) {
    for (var i = 0; i < 3; i++) {
      final a = t * 1.8 + i * 2 * math.pi / 3;
      final p = center + Offset(math.cos(a) * radius, math.sin(a) * radius);
      final dot = Paint()..color = Colors.white.withValues(alpha: 0.85);
      canvas.drawCircle(p, 4.5 - i * 0.8, dot);
    }
  }

  @override
  bool shouldRepaint(_OrbPainter old) => true;
}

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../application/app_state.dart';
import '../../voice/voice_conversation.dart';
import '../../voice/voice_models.dart';
import 'voice_orb.dart';

class VoiceModeOverlay extends StatefulWidget {
  const VoiceModeOverlay({
    super.key,
    required this.state,
    required this.inputMode,
    this.bargeIn = false,
    required this.conversation,
    required this.errorMessage,
    required this.onClose,
    required this.onRetry,
    required this.onOpenSettings,
  });

  final VoiceModeState state;
  final VoiceInputMode inputMode;

  /// Interrupting by voice is on (hands-free only).
  final bool bargeIn;
  final VoiceConversation conversation;
  final String? errorMessage;
  final VoidCallback onClose;
  final VoidCallback onRetry;
  final VoidCallback onOpenSettings;

  @override
  State<VoiceModeOverlay> createState() => _VoiceModeOverlayState();
}

class _VoiceModeOverlayState extends State<VoiceModeOverlay> {
  bool _pointerDown = false;
  DateTime? _pressedAt;
  bool _holdEngaged = false;

  VoiceConversation get _voice => widget.conversation;

  static const Duration _holdThreshold = Duration(milliseconds: 280);

  @override
  void didUpdateWidget(VoiceModeOverlay oldWidget) {
    super.didUpdateWidget(oldWidget);
    // Hold mode: the mic opened but the finger is already gone.
    if (widget.inputMode == VoiceInputMode.hold &&
        widget.state == VoiceModeState.listening &&
        oldWidget.state != VoiceModeState.listening &&
        !_pointerDown) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && widget.state == VoiceModeState.listening) {
          _voice.finishListening();
        }
      });
    }
  }

  bool get _canStart =>
      widget.state == VoiceModeState.idle ||
      widget.state == VoiceModeState.speaking ||
      widget.state == VoiceModeState.error;

  void _onPointerDown(PointerDownEvent _) {
    _pointerDown = true;
    _pressedAt = DateTime.now();
    _holdEngaged = false;
    switch (widget.inputMode) {
      case VoiceInputMode.hold:
        if (_canStart) _voice.beginListening();
      case VoiceInputMode.handsFree:
        if (widget.state == VoiceModeState.listening) {
          // Becomes a hold if the finger stays down.
          Future<void>.delayed(_holdThreshold, () {
            if (!mounted || !_pointerDown) return;
            if (widget.state != VoiceModeState.listening) return;
            _holdEngaged = true;
            _voice.setHold(true);
          });
        }
      case VoiceInputMode.tap:
        break;
    }
  }

  void _onPointerUp(PointerEvent event) {
    final wasDown = _pointerDown;
    _pointerDown = false;
    if (!wasDown) return;
    final pressed = _pressedAt;
    final quick = pressed != null &&
        DateTime.now().difference(pressed) < _holdThreshold;
    final cancelled = event is PointerCancelEvent;

    switch (widget.inputMode) {
      case VoiceInputMode.hold:
        if (widget.state == VoiceModeState.listening) {
          _voice.finishListening();
        }
      case VoiceInputMode.tap:
        if (cancelled) return;
        if (_canStart) {
          _voice.beginListening();
        } else if (widget.state == VoiceModeState.listening) {
          _voice.finishListening();
        }
      case VoiceInputMode.handsFree:
        if (_holdEngaged) {
          _holdEngaged = false;
          _voice.setHold(false);
          return;
        }
        if (cancelled || !quick) return;
        switch (widget.state) {
          case VoiceModeState.listening:
            _voice.finishListening();
          case VoiceModeState.speaking:
          case VoiceModeState.thinking:
            _voice.interrupt();
          case VoiceModeState.idle:
          case VoiceModeState.error:
            _voice.beginListening();
          case VoiceModeState.transcribing:
            break;
        }
    }
  }

  @override
  Widget build(BuildContext context) {
    final palette = voiceOrbPalette(widget.state);
    return AnnotatedRegion<SystemUiOverlayStyle>(
      // Light icons on the dark background, which runs behind both bars.
      value: SystemUiOverlayStyle.light.copyWith(
        statusBarColor: Colors.transparent,
        systemNavigationBarColor: Colors.transparent,
        systemNavigationBarIconBrightness: Brightness.light,
        systemNavigationBarContrastEnforced: false,
      ),
      child: Material(
      color: Colors.transparent,
      child: Stack(
        fit: StackFit.expand,
        children: [
          AnimatedContainer(
            duration: const Duration(milliseconds: 700),
            curve: Curves.easeOut,
            decoration: BoxDecoration(
              gradient: RadialGradient(
                center: const Alignment(0, -0.1),
                radius: 1.1,
                colors: [
                  Color.lerp(palette.$1, Colors.black, 0.72)!,
                  Color.lerp(palette.$2, Colors.black, 0.88)!,
                  Colors.black,
                ],
                stops: const [0.0, 0.55, 1.0],
              ),
            ),
          ),
          SafeArea(
            child: Column(
              children: [
                Padding(
                  padding: const EdgeInsets.fromLTRB(16, 4, 8, 0),
                  child: Row(
                    children: [
                      Expanded(
                        child: Align(
                          alignment: Alignment.centerLeft,
                          child: widget.inputMode == VoiceInputMode.handsFree
                              ? InterruptionLockButton(
                                  locked: _voice.locked,
                                  onChanged: _voice.setLocked,
                                )
                              : null,
                        ),
                      ),
                      IconButton(
                        icon: const Icon(Icons.close, size: 30),
                        color: Colors.white70,
                        tooltip: 'Leave voice mode',
                        onPressed: widget.onClose,
                      ),
                    ],
                  ),
                ),
                _UserTranscript(listenable: _voice.userTranscript),
                Expanded(
                  child: widget.state == VoiceModeState.error
                      ? Center(
                          child: Padding(
                            padding: const EdgeInsets.symmetric(horizontal: 32),
                            child: _ErrorPanel(
                              message:
                                  widget.errorMessage ?? 'Voice mode failed',
                              onRetry: widget.onRetry,
                              onOpenSettings: widget.onOpenSettings,
                            ),
                          ),
                        )
                      : _buildCenter(),
                ),
                ListenableBuilder(
                  listenable: Listenable.merge(
                      [_voice.locked, _voice.voiceInterrupts]),
                  builder: (context, _) =>
                      _Footer(hint: _footerHint(_voice.locked.value)),
                ),
              ],
            ),
          ),
        ],
      ),
      ),
    );
  }

  Widget _buildCenter() {
    return ListenableBuilder(
      listenable: Listenable.merge(
        [_voice.activity, _voice.hearingSpeech, _voice.holding],
      ),
      builder: (context, _) {
        final activity = _voice.activity.value;
        return Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            Listener(
              behavior: HitTestBehavior.opaque,
              onPointerDown: _onPointerDown,
              onPointerUp: _onPointerUp,
              onPointerCancel: _onPointerUp,
              child: Semantics(
                button: true,
                label: _statusText(activity),
                child: VoiceOrb(
                  state: widget.state,
                  level: _voice.level,
                  hearingSpeech: _voice.hearingSpeech,
                  holding: _voice.holding,
                  working: activity != null,
                ),
              ),
            ),
            const SizedBox(height: 8),
            AnimatedSwitcher(
              duration: const Duration(milliseconds: 250),
              child: Text(
                _statusText(activity),
                key: ValueKey('${widget.state}_$activity'),
                textAlign: TextAlign.center,
                style: const TextStyle(
                  color: Colors.white,
                  fontSize: 18,
                  fontWeight: FontWeight.w300,
                  letterSpacing: 0.6,
                ),
              ),
            ),
            const SizedBox(height: 6),
            _Elapsed(listenable: _voice.elapsedSeconds, state: widget.state),
            const SizedBox(height: 18),
            _Caption(
              listenable: _voice.caption,
              visible: widget.state == VoiceModeState.speaking,
            ),
            _SpeechNotice(listenable: _voice.speechNotice),
          ],
        );
      },
    );
  }

  String _statusText(String? activity) {
    if (activity != null &&
        (widget.state == VoiceModeState.thinking ||
            widget.state == VoiceModeState.speaking)) {
      return '$activity…';
    }
    switch (widget.state) {
      case VoiceModeState.idle:
        return switch (widget.inputMode) {
          VoiceInputMode.handsFree => 'Tap to talk',
          VoiceInputMode.tap => 'Tap to speak',
          VoiceInputMode.hold => 'Hold to speak',
        };
      case VoiceModeState.listening:
        if (_voice.holding.value) return 'Holding… release when done';
        return _voice.hearingSpeech.value ? 'Listening…' : 'Go ahead, I\'m listening';
      case VoiceModeState.transcribing:
        return 'Got it…';
      case VoiceModeState.thinking:
        return 'Thinking…';
      case VoiceModeState.speaking:
        // Barge-in heard something and turned Luna down to check.
        return _voice.hearingSpeech.value ? 'Listening…' : 'Speaking';
      case VoiceModeState.error:
        return 'Voice mode error';
    }
  }

  String _footerHint(bool locked) {
    switch (widget.inputMode) {
      case VoiceInputMode.handsFree:
        return switch (widget.state) {
          VoiceModeState.listening =>
            'Pause to send · tap to send now · hold to keep talking',
          VoiceModeState.speaking || VoiceModeState.thinking =>
            widget.bargeIn && !locked && _voice.voiceInterrupts.value
                ? 'Just start talking to interrupt · or tap the orb'
                : 'Tap the orb to interrupt',
          VoiceModeState.idle when locked =>
            'Locked: Luna only listens when you tap',
          _ => '',
        };
      case VoiceInputMode.tap:
        return switch (widget.state) {
          VoiceModeState.listening => 'Tap to stop',
          VoiceModeState.speaking => 'Tap to interrupt',
          _ => '',
        };
      case VoiceInputMode.hold:
        return switch (widget.state) {
          VoiceModeState.listening => 'Release to send',
          VoiceModeState.speaking => 'Hold to interrupt',
          _ => '',
        };
    }
  }
}

/// Toggles the hands-free interruption lock.
class InterruptionLockButton extends StatelessWidget {
  const InterruptionLockButton({
    super.key,
    required this.locked,
    required this.onChanged,
  });

  final ValueListenable<bool> locked;
  final ValueChanged<bool> onChanged;

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<bool>(
      valueListenable: locked,
      builder: (context, isLocked, _) => Semantics(
        toggled: isLocked,
        child: TextButton.icon(
          onPressed: () => onChanged(!isLocked),
          style: TextButton.styleFrom(
            minimumSize: const Size(48, 48),
            padding: const EdgeInsets.symmetric(horizontal: 16),
            foregroundColor: isLocked ? Colors.black : Colors.white70,
            backgroundColor: isLocked ? Colors.white : Colors.white12,
            shape: const StadiumBorder(),
          ),
          icon: Icon(isLocked ? Icons.lock : Icons.lock_open, size: 20),
          label: Text(
            isLocked ? 'Locked' : 'Lock',
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
          ),
        ),
      ),
    );
  }
}

class _UserTranscript extends StatelessWidget {
  const _UserTranscript({required this.listenable});

  final ValueListenable<String?> listenable;

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<String?>(
      valueListenable: listenable,
      builder: (context, text, _) {
        return AnimatedOpacity(
          duration: const Duration(milliseconds: 300),
          opacity: text == null ? 0 : 1,
          child: Padding(
            padding: const EdgeInsets.fromLTRB(32, 8, 32, 0),
            child: Text(
              text == null ? '' : '“$text”',
              maxLines: 3,
              overflow: TextOverflow.ellipsis,
              textAlign: TextAlign.center,
              style: const TextStyle(
                color: Colors.white60,
                fontSize: 15,
                fontStyle: FontStyle.italic,
                height: 1.35,
              ),
            ),
          ),
        );
      },
    );
  }
}

class _Caption extends StatelessWidget {
  const _Caption({required this.listenable, required this.visible});

  final ValueListenable<String?> listenable;
  final bool visible;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      height: 72,
      child: ValueListenableBuilder<String?>(
        valueListenable: listenable,
        builder: (context, text, _) {
          return AnimatedSwitcher(
            duration: const Duration(milliseconds: 350),
            child: !visible || text == null
                ? const SizedBox.shrink()
                : Padding(
                    key: ValueKey(text),
                    padding: const EdgeInsets.symmetric(horizontal: 36),
                    child: Text(
                      text,
                      maxLines: 3,
                      overflow: TextOverflow.ellipsis,
                      textAlign: TextAlign.center,
                      style: const TextStyle(
                        color: Colors.white70,
                        fontSize: 15,
                        height: 1.4,
                      ),
                    ),
                  ),
          );
        },
      ),
    );
  }
}

/// Says that a part of the reply was not spoken.
class _SpeechNotice extends StatelessWidget {
  const _SpeechNotice({required this.listenable});

  final ValueListenable<String?> listenable;

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<String?>(
      valueListenable: listenable,
      builder: (context, text, _) => text == null
          ? const SizedBox.shrink()
          : Padding(
              padding: const EdgeInsets.fromLTRB(36, 8, 36, 0),
              child: Semantics(
                liveRegion: true,
                child: Text(
                  text,
                  textAlign: TextAlign.center,
                  style: const TextStyle(
                    color: Color(0xFFFFD79A),
                    fontSize: 14,
                    height: 1.35,
                  ),
                ),
              ),
            ),
    );
  }
}

class _Elapsed extends StatelessWidget {
  const _Elapsed({required this.listenable, required this.state});

  final ValueListenable<int> listenable;
  final VoiceModeState state;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      height: 18,
      child: ValueListenableBuilder<int>(
        valueListenable: listenable,
        builder: (context, seconds, _) {
          // Only worth showing for long dictation.
          if (state != VoiceModeState.listening || seconds < 10) {
            return const SizedBox.shrink();
          }
          return Text(
            '${seconds ~/ 60}:${(seconds % 60).toString().padLeft(2, '0')}',
            style: const TextStyle(
              color: Colors.white54,
              fontSize: 13,
              fontFeatures: [FontFeature.tabularFigures()],
            ),
          );
        },
      ),
    );
  }
}

class _Footer extends StatelessWidget {
  const _Footer({required this.hint});

  final String hint;

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.fromLTRB(24, 0, 24, 24),
      child: AnimatedSwitcher(
        duration: const Duration(milliseconds: 250),
        child: Text(
          hint,
          key: ValueKey(hint),
          textAlign: TextAlign.center,
          style: const TextStyle(color: Colors.white38, fontSize: 13),
        ),
      ),
    );
  }
}

class _ErrorPanel extends StatelessWidget {
  const _ErrorPanel({
    required this.message,
    required this.onRetry,
    required this.onOpenSettings,
  });

  final String message;
  final VoidCallback onRetry;
  final VoidCallback onOpenSettings;

  @override
  Widget build(BuildContext context) {
    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        const Icon(Icons.error_outline, color: Colors.white, size: 56),
        const SizedBox(height: 16),
        Text(
          message,
          textAlign: TextAlign.center,
          style: const TextStyle(color: Colors.white, fontSize: 16),
        ),
        const SizedBox(height: 24),
        Row(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            FilledButton.icon(
              onPressed: onRetry,
              icon: const Icon(Icons.refresh),
              label: const Text('Retry'),
            ),
            const SizedBox(width: 12),
            OutlinedButton.icon(
              onPressed: onOpenSettings,
              icon: const Icon(Icons.settings),
              label: const Text('Settings'),
              style: OutlinedButton.styleFrom(foregroundColor: Colors.white),
            ),
          ],
        ),
      ],
    );
  }
}

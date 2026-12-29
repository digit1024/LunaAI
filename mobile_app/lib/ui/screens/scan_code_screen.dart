import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../pairing/pairing_code.dart';
import '../../pairing/qr_decoder.dart';
import '../../pairing/scan_camera.dart';
import '../../services/app_permissions.dart';

/// Decodes one picture away from the UI thread. Overridable in tests.
final qrDecoderProvider = Provider<Future<String?> Function(LumaFrame)>(
  (_) => (frame) => compute(decodeQr, frame),
);

enum _Scan { starting, running, denied, unavailable }

/// Looks for the pairing code of a Luna server. Pops with a [PairingCode], or
/// null when the user leaves.
class ScanCodeScreen extends ConsumerStatefulWidget {
  const ScanCodeScreen({super.key});

  @override
  ConsumerState<ScanCodeScreen> createState() => _ScanCodeScreenState();
}

class _ScanCodeScreenState extends ConsumerState<ScanCodeScreen>
    with WidgetsBindingObserver {
  late final ScanCamera _camera;
  late final Future<String?> Function(LumaFrame) _decode;

  _Scan _state = _Scan.starting;
  String? _error;
  bool _decoding = false;
  bool _found = false;
  bool _visitingSettings = false;
  bool _opening = false;

  /// Every start and stop of the camera waits for the one before.
  Future<void> _cameraWork = Future<void>.value();

  @override
  void initState() {
    super.initState();
    _camera = ref.read(scanCameraProvider)();
    _decode = ref.read(qrDecoderProvider);
    WidgetsBinding.instance.addObserver(this);
    _start();
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _release();
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.paused && _state == _Scan.running) {
      setState(() => _state = _Scan.starting);
      _release();
    } else if (state == AppLifecycleState.resumed) {
      // The question for the permission also pauses the app, so a denial must
      // not lead straight to the next question.
      if (_state == _Scan.denied && !_visitingSettings) return;
      _visitingSettings = false;
      if (_state != _Scan.running && !_opening) _start();
    }
  }

  void _start() {
    _opening = true;
    if (_state != _Scan.starting) setState(() => _state = _Scan.starting);
    _cameraWork = _cameraWork.then((_) async {
      if (!mounted) return;
      _Scan result;
      try {
        await _camera.start(_onFrame);
        result = _Scan.running;
      } on CameraDeniedException {
        result = _Scan.denied;
      } catch (e) {
        debugPrint('Opening the camera failed: ${e.runtimeType}');
        result = _Scan.unavailable;
      } finally {
        _opening = false;
      }
      if (!mounted) return; // dispose() has queued the release
      setState(() => _state = result);
    });
  }

  void _release() {
    _cameraWork = _cameraWork.then((_) => _camera.stop());
  }

  Future<void> _onFrame(LumaFrame frame) async {
    if (_decoding || _found || !mounted) return;
    _decoding = true;
    try {
      final text = await _decode(frame);
      if (text == null || _found || !mounted) return;
      final PairingCode code;
      try {
        code = PairingCode.parse(text);
      } on PairingException catch (e) {
        if (_error != e.message) setState(() => _error = e.message);
        return;
      }
      _found = true;
      unawaited(HapticFeedback.mediumImpact());
      Navigator.of(context).pop(code);
    } catch (e) {
      debugPrint('Reading a camera picture failed: ${e.runtimeType}');
    } finally {
      _decoding = false;
    }
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text('Scan QR code')),
      body: SafeArea(
        child: switch (_state) {
          _Scan.starting => const Center(child: CircularProgressIndicator()),
          _Scan.running => _buildScanner(context),
          _Scan.denied => _Problem(
              icon: Icons.no_photography_outlined,
              title: 'The camera is not allowed',
              text: 'Luna uses it only to read the QR code. The picture stays '
                  'on this phone and is not saved. You can also go back and '
                  'paste the code or type in the address.',
              actions: [
                FilledButton(
                  onPressed: _start,
                  child: const Text('Try again'),
                ),
                TextButton(
                  onPressed: () {
                    _visitingSettings = true;
                    unawaited(
                        ref.read(appPermissionsProvider).openSettings());
                  },
                  child: const Text('Open Android settings'),
                ),
              ],
            ),
          _Scan.unavailable => _Problem(
              icon: Icons.videocam_off_outlined,
              title: 'The camera can\'t be used',
              text: 'Another app may be using it. You can also go back and '
                  'paste the code or type in the address.',
              actions: [
                FilledButton(
                  onPressed: _start,
                  child: const Text('Try again'),
                ),
              ],
            ),
        },
      ),
    );
  }

  Widget _buildScanner(BuildContext context) {
    final error = _error;
    final colors = Theme.of(context).colorScheme;
    return Column(
      children: [
        Expanded(
          child: Semantics(
            label: 'Camera picture. Point the camera at the QR code.',
            image: true,
            child: Stack(
              fit: StackFit.expand,
              children: [
                _camera.buildPreview(context),
                Center(
                  child: FractionallySizedBox(
                    widthFactor: 0.7,
                    child: AspectRatio(
                      aspectRatio: 1,
                      child: DecoratedBox(
                        decoration: BoxDecoration(
                          border: Border.all(color: Colors.white, width: 3),
                          borderRadius: BorderRadius.circular(20),
                        ),
                      ),
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
        Padding(
          padding: const EdgeInsets.all(20),
          child: Semantics(
            liveRegion: true,
            child: Text(
              error ??
                  'Show the pairing code on your Luna server and point the '
                      'camera at it.',
              textAlign: TextAlign.center,
              style: TextStyle(color: error == null ? null : colors.error),
            ),
          ),
        ),
      ],
    );
  }
}

class _Problem extends StatelessWidget {
  const _Problem({
    required this.icon,
    required this.title,
    required this.text,
    required this.actions,
  });

  final IconData icon;
  final String title;
  final String text;
  final List<Widget> actions;

  @override
  Widget build(BuildContext context) {
    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(32),
        child: Column(
          children: [
            Icon(icon, size: 48),
            const SizedBox(height: 16),
            Text(
              title,
              textAlign: TextAlign.center,
              style: Theme.of(context).textTheme.titleLarge,
            ),
            const SizedBox(height: 8),
            Text(text, textAlign: TextAlign.center),
            const SizedBox(height: 24),
            ...actions,
          ],
        ),
      ),
    );
  }
}

import 'package:camera/camera.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../utils/platform_utils.dart';
import 'qr_decoder.dart';

/// The user did not allow the camera.
class CameraDeniedException implements Exception {
  const CameraDeniedException();
}

/// The camera as the scan screen needs it. Takes no photos and no videos.
abstract class ScanCamera {
  /// Asks for the permission if needed and opens the camera. Throws
  /// [CameraDeniedException], or anything else when there is no usable camera.
  Future<void> start(void Function(LumaFrame frame) onFrame);

  Widget buildPreview(BuildContext context);

  /// Releases the camera.
  Future<void> stop();
}

/// Whether this device can scan at all.
final canScanProvider = Provider<bool>((_) => isMobile);

final scanCameraProvider =
    Provider<ScanCamera Function()>((_) => _PluginCamera.new);

class _PluginCamera implements ScanCamera {
  CameraController? _controller;

  @override
  Future<void> start(void Function(LumaFrame frame) onFrame) async {
    final cameras = await availableCameras();
    if (cameras.isEmpty) throw StateError('no camera');
    final controller = CameraController(
      cameras.firstWhere(
        (c) => c.lensDirection == CameraLensDirection.back,
        orElse: () => cameras.first,
      ),
      ResolutionPreset.high,
      enableAudio: false,
      imageFormatGroup: ImageFormatGroup.yuv420,
    );
    try {
      await controller.initialize();
      await controller.startImageStream((image) {
        final brightness = image.planes.first;
        onFrame(LumaFrame(
          bytes: brightness.bytes,
          width: image.width,
          height: image.height,
          rowStride: brightness.bytesPerRow,
        ));
      });
    } catch (e) {
      try {
        await controller.dispose();
      } catch (_) {}
      if (e is CameraException && e.code.startsWith('CameraAccess')) {
        throw const CameraDeniedException();
      }
      rethrow;
    }
    _controller = controller;
  }

  @override
  Widget buildPreview(BuildContext context) {
    final controller = _controller;
    final size = controller?.value.previewSize;
    if (controller == null || size == null) return const SizedBox.expand();
    final upright =
        MediaQuery.orientationOf(context) == Orientation.portrait;
    return ClipRect(
      child: FittedBox(
        fit: BoxFit.cover,
        child: SizedBox(
          width: upright ? size.shortestSide : size.longestSide,
          height: upright ? size.longestSide : size.shortestSide,
          child: CameraPreview(controller),
        ),
      ),
    );
  }

  @override
  Future<void> stop() async {
    final controller = _controller;
    _controller = null;
    try {
      await controller?.dispose();
    } catch (e) {
      debugPrint('Closing the camera failed: ${e.runtimeType}');
    }
  }
}

import 'dart:math' as math;
import 'dart:typed_data';

import 'package:zxing2/qrcode.dart';

/// The brightness of one camera picture.
class LumaFrame {
  const LumaFrame({
    required this.bytes,
    required this.width,
    required this.height,
    required this.rowStride,
  });

  /// One byte per pixel, [rowStride] bytes per row.
  final Uint8List bytes;
  final int width;
  final int height;
  final int rowStride;
}

/// Text of the QR code in the middle of [frame], or null. Runs on the device
/// and keeps nothing; pure Dart, so it can run in an isolate.
String? decodeQr(LumaFrame frame) {
  final side = math.min(frame.width, frame.height);
  final left = (frame.width - side) ~/ 2, top = (frame.height - side) ~/ 2;
  final square = Int8List(side * side);
  for (var y = 0; y < side; y++) {
    final start = (top + y) * frame.rowStride + left;
    if (start + side > frame.bytes.length) return null;
    square.setRange(y * side, (y + 1) * side, frame.bytes, start);
  }
  final source = _SquareSource(square, side);
  final hints = DecodeHints()..put(DecodeHintType.tryHarder);
  // Codes in a dark terminal are light on dark.
  for (final candidate in [source, source.invert()]) {
    try {
      return QRCodeReader()
          .decode(BinaryBitmap(HybridBinarizer(candidate)), hints: hints)
          .text;
    } catch (_) {
      // Nothing found, or not readable in this picture.
    }
  }
  return null;
}

class _SquareSource extends LuminanceSource {
  _SquareSource(this._pixels, int side) : super(side, side);

  final Int8List _pixels;

  @override
  Int8List getMatrix() => _pixels;

  @override
  Int8List getRow(int y, Int8List? row) {
    final result = row != null && row.length >= width ? row : Int8List(width);
    result.setRange(0, width, _pixels, y * width);
    return result;
  }
}

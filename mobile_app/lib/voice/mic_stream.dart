import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/foundation.dart';
import 'package:flutter_sound/flutter_sound.dart';
import 'package:permission_handler/permission_handler.dart';

import 'voice_recorder.dart' show VoiceRecorderException;

/// Streams 16 kHz mono PCM16 from the microphone and keeps the whole turn in
/// memory, so any prefix of it can be turned into a WAV at any time (needed
/// for transcribing speculatively while the user is still pausing).
class MicStream {
  MicStream();

  static const int sampleRate = 16000;
  static const int bytesPerMs = sampleRate * 2 ~/ 1000;

  final FlutterSoundRecorder _recorder = FlutterSoundRecorder();
  bool _opened = false;
  StreamController<Uint8List>? _controller;
  StreamSubscription<Uint8List>? _subscription;
  final BytesBuilder _buffer = BytesBuilder(copy: true);
  Uint8List? _snapshot;
  int _snapshotLength = -1;

  bool get isRecording => _opened && _recorder.isRecording;

  /// Bytes captured in this turn so far.
  int get length => _buffer.length;

  Future<void> _lastOp = Future<void>.value();

  /// Runs recorder operations one at a time: monitoring and listening may
  /// start and stop the mic in quick succession.
  Future<T> _serial<T>(Future<T> Function() op) {
    final result = _lastOp.then((_) => op());
    _lastOp = result.then((_) {}, onError: (_) {});
    return result;
  }

  Future<void> _ensureOpen() async {
    if (_opened) return;
    await _recorder.openRecorder();
    _opened = true;
  }

  /// Starts capturing. [onAudio] receives every chunk as it arrives.
  Future<void> start(
    void Function(Uint8List chunk) onAudio, {
    AudioSource source = AudioSource.microphone,
  }) =>
      _serial(() => _start(onAudio, source));

  Future<void> _start(
    void Function(Uint8List chunk) onAudio,
    AudioSource source,
  ) async {
    final status = await Permission.microphone.request();
    if (!status.isGranted) {
      throw VoiceRecorderException('Microphone permission denied');
    }
    await _ensureOpen();
    await _stop();
    _buffer.clear();
    _snapshot = null;
    _snapshotLength = -1;

    final controller = StreamController<Uint8List>();
    _controller = controller;
    _subscription = controller.stream.listen((chunk) {
      _buffer.add(chunk);
      onAudio(chunk);
    });

    try {
      await _recorder.startRecorder(
        toStream: controller.sink,
        codec: Codec.pcm16,
        sampleRate: sampleRate,
        numChannels: 1,
        // Small buffers keep end-of-turn detection responsive.
        bufferSize: 2048,
        audioSource: source,
        enableNoiseSuppression: true,
        enableEchoCancellation: true,
      );
    } catch (e) {
      debugPrint('MicStream: start failed: $e');
      await _closeStream();
      throw VoiceRecorderException('Could not start recording');
    }
  }

  /// PCM16 captured so far, optionally starting at [fromMs].
  Uint8List pcm({int fromMs = 0}) {
    if (_snapshotLength != _buffer.length || _snapshot == null) {
      _snapshot = _buffer.toBytes();
      _snapshotLength = _snapshot!.length;
    }
    final all = _snapshot!;
    var start = fromMs * bytesPerMs;
    start = start.clamp(0, all.length);
    start -= start % 2;
    return Uint8List.sublistView(all, start);
  }

  /// Stops capturing; the captured audio stays available through [pcm].
  Future<void> stop() => _serial(_stop);

  Future<void> _stop() async {
    try {
      if (_opened && _recorder.isRecording) {
        await _recorder.stopRecorder();
      }
    } catch (e) {
      debugPrint('MicStream: stop failed: $e');
    }
    await _closeStream();
  }

  Future<void> _closeStream() async {
    final subscription = _subscription;
    final controller = _controller;
    _subscription = null;
    _controller = null;
    await subscription?.cancel();
    if (controller != null && !controller.isClosed) {
      await controller.close();
    }
  }

  /// Drops the captured audio.
  void clear() {
    _buffer.clear();
    _snapshot = null;
    _snapshotLength = -1;
  }

  Future<void> dispose() async {
    await stop();
    clear();
    try {
      if (_opened) await _recorder.closeRecorder();
    } catch (_) {}
    _opened = false;
  }
}

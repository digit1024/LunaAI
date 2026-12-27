import 'dart:io';

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_sound/flutter_sound.dart' show AudioSource;

/// Audio routing for voice mode.
///
/// To let the user talk over Luna on the loudspeaker, the phone runs in call
/// audio mode: TTS plays as call audio and the mic records through the call
/// path, so the platform echo canceller removes Luna's own voice. With
/// headphones there is no echo to cancel; normal mode keeps Bluetooth in
/// full-quality media audio instead of the call profile.
class VoiceAudioRoute {
  VoiceAudioRoute._();

  static final VoiceAudioRoute instance = VoiceAudioRoute._();

  static const MethodChannel _channel =
      MethodChannel('com.luna.mobile/voice_audio');

  bool _inCall = false;

  /// True while call audio mode is active.
  bool get inCall => _inCall;

  /// Audio context for TTS players, or null for the default media route.
  /// Read by [GaplessAudioSink] whenever it creates a player.
  static AudioContext? ttsContext;

  static AudioContext _effects = effectsContextFor(null);
  static AudioContext? _effectsFor;

  /// Audio context for chimes and the working sound. The same object is
  /// returned until the route changes.
  static AudioContext get effectsContext {
    if (!identical(_effectsFor, ttsContext)) {
      _effectsFor = ttsContext;
      _effects = effectsContextFor(ttsContext);
    }
    return _effects;
  }

  /// Same channel as Luna's voice, [voice]: interface sounds would be muted
  /// while the phone is on vibrate. Never pauses other audio.
  @visibleForTesting
  static AudioContext effectsContextFor(AudioContext? voice) {
    final android = voice?.android ?? const AudioContextAndroid();
    return AudioContext(
      android: AudioContextAndroid(
        audioMode: android.audioMode,
        isSpeakerphoneOn: android.isSpeakerphoneOn,
        contentType: android.contentType,
        usageType: android.usageType,
        audioFocus: AndroidAudioFocus.none,
      ),
      iOS: AudioContextIOS(
        category: voice?.iOS.category ?? AVAudioSessionCategory.playback,
        options: {
          ...?voice?.iOS.options,
          AVAudioSessionOptions.mixWithOthers,
        },
      ),
    );
  }

  /// Microphone source matching the current route.
  AudioSource get micSource =>
      _inCall ? AudioSource.voice_communication : AudioSource.microphone;

  Future<bool> isHeadsetConnected() async {
    if (!Platform.isAndroid) return false;
    try {
      return await _channel.invokeMethod<bool>('isHeadsetConnected') ?? false;
    } catch (e) {
      debugPrint('VoiceAudioRoute: headset check failed: $e');
      return false;
    }
  }

  /// Logs mode, output and echo canceller; visible in `adb logcat`.
  Future<void> logState() async {
    if (!Platform.isAndroid) return;
    try {
      debugPrint(
          'Voice route: ${await _channel.invokeMethod<String>('describe')}');
    } catch (_) {}
  }

  /// Switches to call audio on the loudspeaker. Returns false where it is
  /// unavailable; voice mode then falls back to stricter barge-in thresholds.
  Future<bool> enterCall() async {
    if (_inCall) return true;
    if (!Platform.isAndroid) return false;
    try {
      final ok =
          await _channel.invokeMethod<bool>('enterCommunicationMode') ?? false;
      if (!ok) {
        await _channel.invokeMethod<bool>('exitCommunicationMode');
        return false;
      }
      _inCall = true;
      ttsContext = AudioContext(
        android: const AudioContextAndroid(
          // Must match the mode set natively: audioplayers applies these
          // AudioManager values globally whenever a context is set.
          audioMode: AndroidAudioMode.inCommunication,
          isSpeakerphoneOn: true,
          contentType: AndroidContentType.speech,
          usageType: AndroidUsageType.voiceCommunication,
          audioFocus: AndroidAudioFocus.gain,
        ),
        iOS: AudioContextIOS(
          category: AVAudioSessionCategory.playAndRecord,
          options: const {AVAudioSessionOptions.defaultToSpeaker},
        ),
      );
      return true;
    } catch (e) {
      debugPrint('VoiceAudioRoute: could not enter call mode: $e');
      return false;
    }
  }

  Future<void> exitCall() async {
    ttsContext = null;
    if (!_inCall) return;
    _inCall = false;
    try {
      await _channel.invokeMethod<bool>('exitCommunicationMode');
    } catch (e) {
      debugPrint('VoiceAudioRoute: could not leave call mode: $e');
    }
  }
}

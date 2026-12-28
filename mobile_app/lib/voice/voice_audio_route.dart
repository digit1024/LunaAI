import 'dart:io';

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_sound/flutter_sound.dart' show AudioSource;

/// Where Luna's voice plays and which microphone listens.
enum VoiceRoute {
  /// Media audio, following the system: headphones, the car or the phone.
  /// Bluetooth microphones stay off.
  media,

  /// Call audio on the phone's loudspeaker, so that the platform echo
  /// canceller removes Luna's own voice and the user can talk over her.
  speakerCall,

  /// Call audio through Bluetooth headphones or the car, with their mic.
  bluetoothCall,
}

/// The route for what is connected and set. Bluetooth calls are tried first
/// and end up here only when there is no such device, or it failed.
VoiceRoute routeWithoutBluetoothCall({
  required bool interruptByVoice,
  required bool headset,
  required bool car,
}) =>
    // Headphones have no echo to cancel, and in the car the sound stays there.
    interruptByVoice && !headset && !car
        ? VoiceRoute.speakerCall
        : VoiceRoute.media;

/// Whether the user can interrupt by talking. On the car's loudspeakers that
/// takes the car's own echo cancellation, which only calls have.
bool canInterruptByVoice(VoiceRoute route, {required bool car}) =>
    !car || route == VoiceRoute.bluetoothCall;

/// Switches the phone between the [VoiceRoute]s.
class VoiceAudioRoute {
  VoiceAudioRoute._();

  static final VoiceAudioRoute instance = VoiceAudioRoute._();

  static const MethodChannel _channel =
      MethodChannel('com.luna.mobile/voice_audio');

  VoiceRoute _route = VoiceRoute.media;
  VoiceRoute get route => _route;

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
  AudioSource get micSource => _route == VoiceRoute.media
      ? AudioSource.microphone
      : AudioSource.voice_communication;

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

  Future<bool> isCarConnected() async {
    if (!Platform.isAndroid) return false;
    try {
      return await _channel.invokeMethod<bool>('isCarConnected') ?? false;
    } catch (e) {
      debugPrint('VoiceAudioRoute: car check failed: $e');
      return false;
    }
  }

  /// Uses Bluetooth headphones or the car like in a call. Takes up to a few
  /// seconds the first time. Changes nothing when no such device is there.
  Future<BluetoothCallResult> enterBluetoothCall() async {
    if (!Platform.isAndroid) return BluetoothCallResult.none;
    try {
      final answer = await _channel.invokeMethod<String>('enterBluetoothCall');
      if (answer == 'connected') {
        // The speaker must stay off, see [_callContext].
        if (_route != VoiceRoute.bluetoothCall) {
          ttsContext = _callContext(speaker: false);
        }
        _route = VoiceRoute.bluetoothCall;
        return BluetoothCallResult.connected;
      }
      if (_route == VoiceRoute.bluetoothCall) await exitCall();
      if (answer != 'none') return BluetoothCallResult.failed;
      return BluetoothCallResult.none;
    } catch (e) {
      debugPrint('VoiceAudioRoute: no Bluetooth call: $e');
      await exitCall(force: true);
      return BluetoothCallResult.failed;
    }
  }

  /// Switches to call audio on the loudspeaker. Returns false where it is
  /// unavailable; voice mode then relies on the barge-in gate alone.
  Future<bool> enterCall() async {
    if (_route == VoiceRoute.speakerCall) return true;
    if (!Platform.isAndroid) return false;
    await exitCall();
    try {
      final ok =
          await _channel.invokeMethod<bool>('enterCommunicationMode') ?? false;
      if (!ok) {
        await _channel.invokeMethod<bool>('exitCommunicationMode');
        return false;
      }
      _route = VoiceRoute.speakerCall;
      ttsContext = _callContext(speaker: true);
      return true;
    } catch (e) {
      debugPrint('VoiceAudioRoute: could not enter call mode: $e');
      return false;
    }
  }

  /// Must match what is set natively: audioplayers applies mode and speaker
  /// to the whole phone whenever a context is set.
  static AudioContext _callContext({required bool speaker}) => AudioContext(
        android: AudioContextAndroid(
          audioMode: AndroidAudioMode.inCommunication,
          isSpeakerphoneOn: speaker,
          contentType: AndroidContentType.speech,
          usageType: AndroidUsageType.voiceCommunication,
          audioFocus: AndroidAudioFocus.gain,
        ),
        iOS: AudioContextIOS(
          category: AVAudioSessionCategory.playAndRecord,
          options: const {AVAudioSessionOptions.defaultToSpeaker},
        ),
      );

  Future<void> exitCall({bool force = false}) async {
    ttsContext = null;
    if (_route == VoiceRoute.media && !force) return;
    _route = VoiceRoute.media;
    try {
      await _channel.invokeMethod<bool>('exitCommunicationMode');
    } catch (e) {
      debugPrint('VoiceAudioRoute: could not leave call mode: $e');
    }
  }
}

enum BluetoothCallResult { connected, none, failed }

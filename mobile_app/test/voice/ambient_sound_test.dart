import 'dart:math' as math;
import 'dart:typed_data';

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/voice/ambient_sound.dart';
import 'package:luna_mobile/voice/voice_audio_route.dart';

void main() {
  test('chimes and working sound use the channel of her voice', () {
    final media = VoiceAudioRoute.effectsContextFor(null).android;
    expect(media.usageType, AndroidUsageType.media);
    expect(media.audioFocus, AndroidAudioFocus.none);

    final call = VoiceAudioRoute.effectsContextFor(AudioContext(
      android: const AudioContextAndroid(
        audioMode: AndroidAudioMode.inCommunication,
        isSpeakerphoneOn: true,
        usageType: AndroidUsageType.voiceCommunication,
      ),
      iOS: AudioContextIOS(category: AVAudioSessionCategory.playAndRecord),
    )).android;
    // Mode and speaker apply to the whole phone: they must not end the call.
    expect(call.audioMode, AndroidAudioMode.inCommunication);
    expect(call.isSpeakerphoneOn, isTrue);
    expect(call.usageType, AndroidUsageType.voiceCommunication);
    expect(call.audioFocus, AndroidAudioFocus.none);
  });

  test('the channel follows her voice when the route changes', () {
    addTearDown(() => VoiceAudioRoute.ttsContext = null);
    final media = VoiceAudioRoute.effectsContext;
    expect(identical(VoiceAudioRoute.effectsContext, media), isTrue);
    VoiceAudioRoute.ttsContext = AudioContext(
      android: const AudioContextAndroid(
        usageType: AndroidUsageType.voiceCommunication,
      ),
    );
    expect(VoiceAudioRoute.effectsContext.android.usageType,
        AndroidUsageType.voiceCommunication);
    VoiceAudioRoute.ttsContext = null;
    expect(VoiceAudioRoute.effectsContext.android.usageType,
        AndroidUsageType.media);
  });

  test('is heard within a second, and loops without a click', () {
    final wav = ByteData.sublistView(AmbientSound.synthesize());
    final n = (wav.lengthInBytes - 44) ~/ 2;
    double at(int i) => wav.getInt16(44 + i * 2, Endian.little) / 32768;
    expect(at(0).abs(), lessThan(0.001));
    expect(at(n - 1).abs(), lessThan(0.001));
    var sum = 0.0;
    var peak = 0.0;
    for (var i = 0; i < n; i++) {
      peak = math.max(peak, at(i).abs());
      if (i >= 12000 && i < 24000) sum += at(i) * at(i);
    }
    expect(math.sqrt(sum / 12000), greaterThan(0.03));
    expect(peak, lessThan(0.6)); // far from clipping
  });
}

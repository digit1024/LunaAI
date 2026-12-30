import 'dart:math' as math;
import 'dart:typed_data';

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/voice/ambient_sound.dart';
import 'package:luna_mobile/voice/voice_audio_route.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';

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
    final usual = AmbientSound.volumeFor(AmbientSound.defaultLoudness);
    expect(math.sqrt(sum / 12000) * usual, greaterThan(0.03));
    expect(peak * AmbientSound.volumeFor(1), lessThan(0.96)); // no clipping
    // As loud as before there was a slider: half of full scale, played at 0.7.
    expect(0.95 * usual, closeTo(0.5 * 0.7, 0.005));
  });

  test('the loudness rises in even steps for the ear', () {
    double db(double loudness) =>
        20 * math.log(AmbientSound.volumeFor(loudness)) / math.ln10;
    const usual = AmbientSound.defaultLoudness;
    expect(db(1), 0);
    expect(db(1) - db(usual), closeTo(8.7, 0.1), reason: 'clearly louder');
    expect(db(usual) - db(0), closeTo(20.3, 0.1), reason: 'very quiet');
    for (var i = 0; i < 10; i++) {
      expect(db((i + 1) / 10) - db(i / 10), closeTo(2.9, 0.01));
    }
  });

  test('preferences: the usual loudness unless set', () {
    double read(Map<String, dynamic> json) =>
        VoicePreferences.fromJson(json).ambientLoudness;
    expect(read({}), AmbientSound.defaultLoudness);
    expect(read({'ambientLoudness': 1}), 1);
    expect(read({'ambientLoudness': 7}), 1);
    expect(read(const VoicePreferences(ambientLoudness: 0.25).toJson()), 0.25);
  });

  test('gets quieter only after a second mistake', () {
    final limit = AmbientLimit()..mistaken(1);
    expect(limit.apply(1), 1);
    limit.mistaken(1);
    expect(limit.apply(1), closeTo(0.85, 0.001));
    expect(limit.apply(0.5), 0.5);
    for (var i = 0; i < 20; i++) {
      limit.mistaken(1);
    }
    expect(limit.apply(1), 0.25);
  });
}

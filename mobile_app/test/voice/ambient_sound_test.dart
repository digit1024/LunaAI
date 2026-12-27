import 'dart:math' as math;
import 'dart:typed_data';

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/voice/ambient_sound.dart';

void main() {
  test('plays like her voice, not as an interface sound', () {
    final media = AmbientSound.contextFor(null).android;
    expect(media.usageType, AndroidUsageType.media);
    expect(media.audioFocus, AndroidAudioFocus.none);

    final call = AmbientSound.contextFor(AudioContext(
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

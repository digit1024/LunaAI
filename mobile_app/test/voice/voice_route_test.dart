import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/voice/voice_audio_route.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  VoiceRoute route({bool talk = true, bool headset = false, bool car = false}) =>
      routeWithoutBluetoothCall(
          interruptByVoice: talk, headset: headset, car: car);

  test('only the phone\'s own loudspeaker needs call audio', () {
    expect(route(), VoiceRoute.speakerCall);
    expect(route(talk: false), VoiceRoute.media);
    expect(route(headset: true), VoiceRoute.media);
    // The sound stays in the car.
    expect(route(car: true), VoiceRoute.media);
  });

  test('in the car, talking interrupts only through its own microphone', () {
    expect(canInterruptByVoice(VoiceRoute.media, car: true), isFalse);
    expect(canInterruptByVoice(VoiceRoute.bluetoothCall, car: true), isTrue);
    expect(canInterruptByVoice(VoiceRoute.media, car: false), isTrue);
    expect(canInterruptByVoice(VoiceRoute.speakerCall, car: false), isTrue);
  });

  test('the Bluetooth microphone is off unless chosen, and is remembered', () {
    expect(const VoicePreferences().bluetoothMic, isFalse);
    expect(VoicePreferences.fromJson(const {}).bluetoothMic, isFalse);
    final on = const VoicePreferences().copyWith(bluetoothMic: true);
    expect(VoicePreferences.fromJson(on.toJson()).bluetoothMic, isTrue);
  });

  test('without Android nothing is switched', () async {
    expect(await VoiceAudioRoute.instance.enterBluetoothCall(),
        BluetoothCallResult.none);
    expect(await VoiceAudioRoute.instance.isCarConnected(), isFalse);
    expect(VoiceAudioRoute.instance.route, VoiceRoute.media);
  });
}

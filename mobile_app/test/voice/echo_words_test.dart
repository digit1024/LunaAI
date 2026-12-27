import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/voice/echo_words.dart';

void main() {
  const weather = 'Tomorrow in Warsaw it will be mostly cloudy, with a high of '
      '4°C and light snow in the evening. Is there anything else you want to '
      'know about the weather?';
  const polish = 'Jutro w Warszawie będzie pochmurno, a wieczorem spadnie '
      'lekki śnieg. Czy chcesz wiedzieć coś jeszcze?';

  bool own(String heard, String spoken) =>
      isOwnVoice(heard: heard, spoken: spoken);

  test('recognises her own words', () {
    expect(own('it will be mostly cloudy', weather), isTrue);
    expect(own('Mostly cloudy with a', weather), isTrue);
    // Cut off at both ends and misheard.
    expect(own('saw it will be mostly clouds with', weather), isTrue);
    // Numbers read out.
    expect(own('a high of four degrees celsius and light', weather), isTrue);
    expect(own('będzie pochmurno a wieczorem spadnie', polish), isTrue);
    expect(own('明天华沙多云', '明天华沙多云，晚上有小雪。'), isTrue);
  });

  test('recognises the user', () {
    for (final said in [
      'stop',
      'wait',
      'Stop, stop.',
      'okay thanks that is enough',
      'what about Krakow on Friday',
      'no I meant the day after',
      'can you tell me about the trains',
    ]) {
      expect(own(said, weather), isFalse, reason: said);
    }
    expect(own('poczekaj a co z Krakowem', polish), isFalse);
    expect(own('stop wystarczy', polish), isFalse);
    expect(own('等一下', '明天华沙多云，晚上有小雪。'), isFalse);
  });

  test('nothing heard or nothing spoken is not her voice', () {
    expect(own('', weather), isFalse);
    expect(own('hello', ''), isFalse);
  });
}

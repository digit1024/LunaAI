import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/voice/language_detector.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';

void main() {
  test('detects typical spoken replies', () {
    final wrong = <String>[];
    for (final (language, texts) in [
      ('en', ['Sure, let me check your calendar.', 'You have two meetings today.', 'Done, I added it to your list.', 'Here are three new messages.', 'The weather is fine and it will not rain.']),
      ('pl', ['Jasne, już sprawdzam.', 'Masz dzisiaj dwa spotkania.', 'To jest bardzo dobry pomysł.', 'Nie ma sprawy, zaraz to zrobię.', 'Gotowe, dodałam to do listy.', 'Jutro bez deszczu, dwa stopnie.', 'Mam trzy nowe wiadomości.']),
      ('de', ['Du hast heute zwei Termine.', 'Das ist eine gute Idee, ich mache das.']),
      ('fr', ['Vous avez deux réunions dans la journée.', 'Je vais vérifier votre agenda.']),
      ('es', ['Hoy tienes dos reuniones por la tarde.', '¿Qué quieres que haga?']),
      ('it', ['Oggi hai due riunioni e non sono lunghe.']),
      ('pt', ['Hoje você tem duas reuniões.', 'Não se preocupe, está tudo bem.']),
      ('nl', ['Je hebt vandaag twee afspraken en het is niet druk.']),
      ('cs', ['Dnes máte dvě schůzky, můžu je přesunout.']),
      ('sv', ['Du har två möten idag och det är inte sent.']),
      ('hu', ['Ma két találkozó van, és ez nem sok.']),
      ('tr', ['Bugün iki toplantı var ve çok uzun değil.']),
      ('ru', ['Сегодня у вас две встречи.']),
      ('uk', ['Сьогодні у вас дві зустрічі.']),
      ('el', ['Έχετε δύο συναντήσεις σήμερα.']),
      ('ja', ['今日は会議が二つあります。']),
      ('zh', ['你今天有两个会议。']),
      ('ko', ['오늘 회의가 두 개 있습니다.']),
      ('ar', ['لديك اجتماعان اليوم.']),
    ]) {
      for (final text in texts) {
        final found = detectLanguage(text);
        if (found != language) wrong.add('$language, got $found: $text');
      }
    }
    expect(wrong, isEmpty);
  });

  test('names and code words do not change the language', () {
    expect(detectLanguage('Otwórz GitHub i sprawdź pull request, bo jest nowy.'), 'pl');
    expect(detectLanguage('I will ask Zażółć about it, if that is fine for you.'), isNot('de'));
    expect(detectLanguage('OK.'), isNull);
    expect(detectLanguage('12:30, 45%'), isNull);
    expect(detectLanguage(''), isNull);
  });

  test('short texts keep the language of the conversation', () {
    final guess = LanguageGuess(deviceLocale: () => 'en-GB');
    expect(guess.localeFor('OK.'), 'en-GB', reason: 'phone language at first');
    expect(guess.localeFor('Jaka jest dziś pogoda?'), 'pl-PL');
    expect(guess.localeFor('OK.'), 'pl-PL');
    expect(guess.localeFor('What is the weather like?'), 'en-GB');
  });

  test('automatic is the default and survives saving', () {
    expect(const VoicePreferences().language, kAutoLanguage);
    expect(VoicePreferences.fromJson(const {}).language, kAutoLanguage);
    final saved = jsonDecode(jsonEncode(const VoicePreferences().toJson()));
    expect(VoicePreferences.fromJson(saved as Map<String, dynamic>).language, kAutoLanguage);
    expect(VoicePreferences.fromJson(const {'language': 'pl-PL'}).language, 'pl-PL');
    expect(VoicePreferencesNotifier.languageToQwenName(kAutoLanguage), 'Auto');
    expect(ProviderContainer().read(languageGuessProvider), isNotNull);
  });
}

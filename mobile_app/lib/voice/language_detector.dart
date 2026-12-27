import 'dart:ui' show PlatformDispatcher;

import 'package:flutter_riverpod/flutter_riverpod.dart';

/// Value of the language setting that means "work it out".
const String kAutoLanguage = 'auto';

/// Best guess of the language of [text] as an ISO 639-1 code, or null when
/// there is too little to go on. Runs on the device.
String? detectLanguage(String text) {
  final byScript = _detectScript(text);
  if (byScript != null) return byScript;

  final lower = text.toLowerCase();
  final scores = <String, double>{};
  final words = RegExp(r'\p{L}+', unicode: true)
      .allMatches(lower)
      .map((m) => m.group(0)!)
      .toList();
  for (final MapEntry(key: language, value: common) in _commonWords.entries) {
    scores[language] = words.where(common.contains).length.toDouble();
  }
  for (final MapEntry(key: language, value: letters) in _letters.entries) {
    final hits = letters.allMatches(lower).length;
    scores[language] = (scores[language] ?? 0) + hits * 1.5;
  }

  final ranked = scores.entries.toList()
    ..sort((a, b) => b.value.compareTo(a.value));
  final best = ranked[0], second = ranked[1];
  if (best.value < 1.5 || best.value < second.value * 1.15) return null;
  return best.key;
}

/// Languages with an alphabet of their own.
String? _detectScript(String text) {
  final counts = <String, int>{};
  var latin = 0;
  for (final c in text.runes) {
    final script = switch (c) {
      >= 0x0041 && <= 0x024F => 'latin',
      >= 0x0370 && <= 0x03FF => 'el',
      >= 0x0400 && <= 0x04FF => 'cyrillic',
      >= 0x0590 && <= 0x05FF => 'he',
      >= 0x0600 && <= 0x06FF => 'ar',
      >= 0x0900 && <= 0x097F => 'hi',
      >= 0x0E00 && <= 0x0E7F => 'th',
      >= 0x3040 && <= 0x30FF => 'ja',
      >= 0x4E00 && <= 0x9FFF => 'zh',
      >= 0xAC00 && <= 0xD7AF => 'ko',
      _ => null,
    };
    if (script == 'latin') {
      latin++;
    } else if (script != null) {
      counts[script] = (counts[script] ?? 0) + 1;
    }
  }
  if (counts.isEmpty) return null;
  // Japanese mixes kana with Chinese characters.
  if (counts.containsKey('ja')) {
    counts['ja'] = counts['ja']! + (counts.remove('zh') ?? 0);
  }
  final best = counts.entries.reduce((a, b) => a.value >= b.value ? a : b);
  // One character of these scripts often stands for a whole syllable or word.
  if (best.value * 2 < latin) return null;
  if (best.key == 'cyrillic') {
    return RegExp('[іїєґ]', caseSensitive: false).hasMatch(text) ? 'uk' : 'ru';
  }
  return best.key;
}

/// Letters that (nearly) only occur in one language of [_commonWords].
final Map<String, RegExp> _letters = {
  'pl': RegExp('[ąęłżźćńś]'),
  'cs': RegExp('[ěřů]'),
  'sk': RegExp('[ľĺŕ]'),
  'hu': RegExp('[őű]'),
  'ro': RegExp('[ăâțţ]'),
  'tr': RegExp('[ğı]'),
  'de': RegExp('ß'),
  'es': RegExp('[ñ¿¡]'),
  'pt': RegExp('[ãõ]'),
  'fr': RegExp('[œêçù]'),
};

Set<String> _words(String s) => s.split(' ').toSet();

final Map<String, Set<String>> _commonWords = {
  'en': _words('the and is are you your to of in it that this for with on have i was be not do can will what how here there from they we my me would yes hello sure'),
  'pl': _words('i w nie na się z do to jest że o co jak ale za po tak od czy już dla ma ten jego tylko mnie był może bardzo są ta masz możesz cześć dzień dobry proszę dziś dzisiaj jutro teraz oto twój w ze ale więc tu tam mam mogę chcesz jeszcze wszystko dobrze dwa dwie trzy gdzie kiedy przez przy bo ci cię go jej ich tym tej tego'),
  'de': _words('der die das und ist ich nicht ein eine zu in den mit sie es für auf dem du wie was auch sich von dein sind im hier kann hallo ja wird haben heute noch'),
  'fr': _words('le la les de des et est un une je tu vous pas que pour dans ce il elle sur avec au du ne votre bonjour oui voici mais sont plus nous ai'),
  'es': _words('el la los las de y es un una que en no por con para se lo tu está como más hola sí pero son del al su hoy aquí tienes qué muy'),
  'it': _words('il la di e è un una che non per in sono con si lo del della ti mi ciao come più hai anche ma gli oggi ecco questo sì'),
  'pt': _words('o a os as de e é um uma que não em para com por se do da você está mais como seu olá sim mas são hoje aqui tem muito no na'),
  'nl': _words('de het een en is ik je niet van dat in te op zijn met voor er maar hoe wat hallo ja naar heb kan hier vandaag ook jouw wordt aan'),
  'cs': _words('a je se na to v že s z do jak co ale by pro tak už jsem jste máte dobrý den dnes ano není jsou které nebo také tady'),
  'sk': _words('a je sa na to v že s z do ako čo ale by pre tak už som ste máte dobrý deň dnes áno nie sú ktoré alebo tiež tu'),
  'sv': _words('och är det att en jag inte på som för med har du den av till om vad hur här hej ja kan ett idag din vi från också'),
  'da': _words('og er det at en jeg ikke på som for med har du den af til om hvad hvordan her hej ja kan et dag din vi fra også dig'),
  'nb': _words('og er det at en jeg ikke på som for med har du den av til om hva hvordan her hei ja kan et dag din vi fra også deg'),
  'fi': _words('ja on ei se että hän minä sinä mutta niin kuin myös tämä hei kyllä mitä miten olen ovat tänään sinun voin tässä voi sekä'),
  'hu': _words('a az és nem hogy is egy van ez de meg csak mi szia igen itt ma mit hogyan vagy lesz már még most el önnek neked'),
  'ro': _words('și în de la este nu un o cu pe ce să mai din că pentru sunt ai care da bună azi aici cum dar te tău au'),
  'tr': _words('ve bir bu için ne var çok da de mi ben sen evet hayır merhaba nasıl ama ile gibi bugün burada daha olarak değil'),
};

/// Remembers the language of the conversation, for texts too short to tell
/// ("OK."). Fed with what the user says and what Luna answers.
class LanguageGuess {
  LanguageGuess({String Function()? deviceLocale})
      : _deviceLocale = deviceLocale ??
            (() => PlatformDispatcher.instance.locale.toLanguageTag());

  final String Function() _deviceLocale;
  String? _last;

  /// A locale for speaking [text], e.g. `pl-PL`.
  String localeFor(String text) {
    final device = _deviceLocale();
    final deviceLanguage = device.split(RegExp('[-_]')).first.toLowerCase();
    _last = detectLanguage(text) ?? _last;
    final language = _last ?? deviceLanguage;
    // Keep the user's own variant, e.g. British English.
    if (language == deviceLanguage) return device;
    return _defaultLocales[language] ?? language;
  }
}

const Map<String, String> _defaultLocales = {
  'en': 'en-US', 'pl': 'pl-PL', 'de': 'de-DE', 'fr': 'fr-FR', 'es': 'es-ES',
  'it': 'it-IT', 'pt': 'pt-BR', 'ru': 'ru-RU', 'uk': 'uk-UA', 'cs': 'cs-CZ',
  'sk': 'sk-SK', 'nl': 'nl-NL', 'sv': 'sv-SE', 'da': 'da-DK', 'fi': 'fi-FI',
  'nb': 'nb-NO', 'hu': 'hu-HU', 'ro': 'ro-RO', 'tr': 'tr-TR', 'el': 'el-GR',
  'he': 'he-IL', 'ar': 'ar-SA', 'hi': 'hi-IN', 'th': 'th-TH', 'ja': 'ja-JP',
  'zh': 'zh-CN', 'ko': 'ko-KR',
};

final languageGuessProvider = Provider<LanguageGuess>((_) => LanguageGuess());

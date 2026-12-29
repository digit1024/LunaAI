/// Words whose full stop does not end a sentence, English and Polish.
const Set<String> _abbreviations = {
  'e.g', 'i.e', 'etc', 'vs', 'dr', 'mr', 'mrs', 'ms', 'prof', 'st', 'no',
  'np', 'tzn', 'itd', 'itp', 'ul', 'nr', 'tj', 'm.in', 'wg', 'ds', //
  'tzw', 'godz', 'inż', 'mgr', 'św', 'al', 'pl', 'tys', 'mln',
  'mld', 'zob', 'por', 'pt', 'gen', 'płk', 'ks', 'tel', 'str',
};

/// Whether the character at [i] ends a sentence that is followed by more text.
/// In doubt it does not: "1. item", "J. Kowalski", "np. to", "w 2024 r. był".
bool isSentenceEnd(String text, int i) {
  final c = text[i];
  if (c != '.' && c != '!' && c != '?' && c != '…') return false;
  // Must be followed by whitespace that is already there.
  if (i + 1 >= text.length) return false;
  final next = text[i + 1];
  if (next != ' ' && next != '\n') return false;
  if (c != '.') return true;

  // Word right before the full stop.
  var start = i;
  while (start > 0 && text[start - 1].trim().isNotEmpty) {
    start--;
  }
  final word = text.substring(start, i).toLowerCase();
  if (word.isEmpty) return false;
  if (RegExp(r'^\d+$').hasMatch(word)) return false; // "1. item", "3. "
  final bare = word.replaceAll(RegExp(r'^[(\["“„]+'), '');
  if (_abbreviations.contains(bare)) return false;
  return !RegExp(r'^\p{L}$', unicode: true).hasMatch(bare);
}

/// [text] cut after every sentence. Nothing but the space between them is lost.
List<String> splitSentences(String text) {
  final result = <String>[];
  var start = 0;
  void take(int end) {
    final sentence = text.substring(start, end).trim();
    if (sentence.isNotEmpty) result.add(sentence);
    start = end;
  }

  for (var i = 0; i < text.length; i++) {
    if (isSentenceEnd(text, i)) take(i + 1);
  }
  take(text.length);
  return result;
}

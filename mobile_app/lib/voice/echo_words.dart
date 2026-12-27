import 'dart:math' as math;

/// Whether [heard] is just Luna's own voice picked up by the microphone:
/// most of its words appear in the same order somewhere in [spoken], the text
/// she is saying.
///
/// Unlike loudness this does not depend on the phone, the room or the volume.
bool isOwnVoice({required String heard, required String spoken}) {
  final words = _words(heard);
  final own = _words(spoken);
  if (words.isEmpty || own.isEmpty) return false;

  // Compare with passages about as long as what was heard. In all of a long
  // reply, common words like "the" would match nearly anything.
  final span = words.length + words.length ~/ 2 + 1;
  var best = 0;
  for (var start = 0; start < own.length; start++) {
    final end = math.min(own.length, start + span);
    best = math.max(best, _matches(words, own.sublist(start, end)));
    if (end == own.length) break;
  }
  return best * 2 > words.length;
}

/// Lower-case words. Scripts written without spaces are split into characters.
List<String> _words(String text) => RegExp(
      r'[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}]'
      r'|[\p{L}\p{M}\p{N}]+',
      unicode: true,
    )
        .allMatches(text.toLowerCase().replaceAll(RegExp("['’]"), ''))
        .map((m) => m[0]!)
        .toList();

final _digit = RegExp(r'\p{N}', unicode: true);

/// Words a number may be read out as ("25" → "twenty five").
const _maxNumberWords = 3;

/// Length of the longest common subsequence of similar words. A number in
/// [own] also covers a few heard words when enough others really match.
int _matches(List<String> heard, List<String> own) {
  // [exact] counts only real matches, [loose] also words covered by numbers.
  List<List<int>> table() =>
      List.generate(heard.length + 1, (_) => List.filled(own.length + 1, 0));
  final exact = table();
  final loose = table();
  for (var i = 1; i <= heard.length; i++) {
    for (var j = 1; j <= own.length; j++) {
      final same = _similar(heard[i - 1], own[j - 1]);
      exact[i][j] = math.max(
        math.max(exact[i - 1][j], exact[i][j - 1]),
        same ? exact[i - 1][j - 1] + 1 : 0,
      );
      loose[i][j] = math.max(
        math.max(loose[i - 1][j], loose[i][j - 1]),
        same ? loose[i - 1][j - 1] + 1 : 0,
      );
      if (_digit.hasMatch(own[j - 1])) {
        for (var n = 1; n <= math.min(i, _maxNumberWords); n++) {
          loose[i][j] = math.max(loose[i][j], loose[i - n][j - 1] + n);
        }
      }
    }
  }
  final real = exact[heard.length][own.length];
  // One stray "the" next to a number proves nothing.
  return real >= 2 && real * 3 >= heard.length
      ? loose[heard.length][own.length]
      : real;
}

/// Same word, allowing for small transcription errors and for a word that was
/// cut off at either end of the recording. Short words must match exactly:
/// "wait" is not "want".
bool _similar(String a, String b) {
  if (a == b) return true;
  final shorter = math.min(a.length, b.length);
  if (shorter < 4) return false;
  if (a.startsWith(b) || b.startsWith(a)) return true;
  if (a.endsWith(b) || b.endsWith(a)) return true;
  return _editDistance(a, b) <= math.max(a.length, b.length) ~/ 5;
}

int _editDistance(String a, String b) {
  var previous = List.generate(b.length + 1, (j) => j);
  for (var i = 1; i <= a.length; i++) {
    final row = [i, ...List.filled(b.length, 0)];
    for (var j = 1; j <= b.length; j++) {
      row[j] = math.min(
        math.min(row[j - 1], previous[j]) + 1,
        previous[j - 1] + (a[i - 1] == b[j - 1] ? 0 : 1),
      );
    }
    previous = row;
  }
  return previous.last;
}

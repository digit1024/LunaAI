import 'dart:math' as math;

import '../tts/sentences.dart';

/// Splits assistant replies that are still streaming into pieces that are
/// safe to speak right away.
///
/// A piece always ends on a sentence or paragraph boundary outside fenced
/// code and tables, so the markdown-to-speech conversion sees well-formed
/// fragments. Each message keeps its own offset; text is never handed out
/// twice.
class SpokenReplyTracker {
  SpokenReplyTracker({this.minFollowUpChars = 60});

  /// After the first piece of a turn, shorter pieces wait for more text. For a
  /// voice that speaks every piece by itself; 0 for one that joins them.
  int minFollowUpChars;

  /// The text handed out so far, per message.
  final Map<String, String> _consumed = {};
  bool _anyTaken = false;

  /// Whether anything was handed out since the last [reset].
  bool get hasSpoken => _anyTaken;

  void reset() {
    _consumed.clear();
    _anyTaken = false;
  }

  /// Returns the next speakable raw-markdown piece of message [id], or null.
  ///
  /// Pass [isFinal] once the message is complete (or another bubble followed
  /// it); the remainder is then returned whatever its shape.
  String? take(String id, String content, {required bool isFinal}) {
    final consumed = _continueAt(content, _consumed[id] ?? '');

    int end;
    if (isFinal) {
      end = content.length;
    } else {
      end = _lastBoundary(content, consumed);
      if (end <= consumed) return null;
      final piece = content.substring(consumed, end);
      final paragraphBreak = content.startsWith('\n\n', end) ||
          (end >= 2 && content.substring(end - 2, end) == '\n\n');
      if (_anyTaken &&
          piece.trim().length < minFollowUpChars &&
          !paragraphBreak) {
        return null;
      }
    }

    if (end <= consumed) {
      _consumed[id] = content.substring(0, consumed);
      return null;
    }
    final piece = content.substring(consumed, end);
    _consumed[id] = content.substring(0, end);
    if (piece.trim().isEmpty) return null;
    _anyTaken = true;
    return piece;
  }

  /// Where [content] goes on after [taken]. The completed message may differ
  /// from the streamed deltas, e.g. in whitespace or in an added opening.
  static int _continueAt(String content, String taken) {
    if (content.startsWith(taken)) return taken.length;

    bool blank(String s, int i) => s[i].trim().isEmpty;
    var i = 0, j = 0;
    while (true) {
      while (i < taken.length && blank(taken, i)) {
        i++;
      }
      if (i == taken.length) return j;
      while (j < content.length && blank(content, j)) {
        j++;
      }
      if (j == content.length || content[j] != taken[i]) break;
      i++;
      j++;
    }

    // Look for the end of what was handed out.
    final said = taken.trimRight();
    for (final length in const [60, 30, 12]) {
      if (said.length < length && length > 12) continue;
      final tail = said.substring(math.max(0, said.length - length));
      final at = content.lastIndexOf(tail);
      if (tail.isNotEmpty && at >= 0) return at + tail.length;
    }

    // Rewritten: go on at about the same place, on a whole word.
    if (taken.length >= content.length) return content.length;
    return content.lastIndexOf(RegExp(r'\s'), taken.length) + 1;
  }

  /// Index just past the last safe boundary at or after [from], or -1.
  static int _lastBoundary(String text, int from) {
    var best = -1;
    var inFence = false;
    var lineStart = 0;
    var i = 0;
    while (i < text.length) {
      if (text.startsWith('```', i) && _onlyIndentBefore(text, lineStart, i)) {
        inFence = !inFence;
        i += 3;
        continue;
      }
      final c = text[i];
      if (c == '\n') {
        final line = text.substring(lineStart, i).trimLeft();
        final next = i + 1;
        if (!inFence && i >= from) {
          final blank = next < text.length && text[next] == '\n';
          if (blank && !_isTableLine(line)) {
            best = next + 1;
          } else if (!_isTableLine(line) &&
              (_isListOrHeading(line) || blank)) {
            best = next;
          }
        }
        lineStart = next;
        i = next;
        continue;
      }
      if (!inFence &&
          i >= from &&
          isSentenceEnd(text, i) &&
          !_isTableLine(text.substring(lineStart, i).trimLeft())) {
        best = i + 1;
      }
      i++;
    }
    return best;
  }

  static bool _onlyIndentBefore(String text, int lineStart, int index) =>
      text.substring(lineStart, index).trim().isEmpty;

  static bool _isTableLine(String line) => line.startsWith('|');

  static bool _isListOrHeading(String line) =>
      line.startsWith('#') ||
      line.startsWith('- ') ||
      line.startsWith('* ') ||
      line.startsWith('+ ') ||
      RegExp(r'^\d+[.)]\s').hasMatch(line);
}

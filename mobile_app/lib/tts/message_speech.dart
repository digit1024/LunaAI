import '../utils/emoji_strip.dart';
import 'markdown_to_speech.dart';
import 'speech_config.dart';

final _defaultConverter = MarkdownToSpeechConverter();

/// Prepares assistant message markdown for text-to-speech playback.
///
/// [paragraphs] keeps a line break between paragraphs, for voices that choose
/// by themselves where to divide the text.
String prepareMessageForTts(
  String markdown, {
  SpeechConfig config = SpeechConfig.defaults,
  bool paragraphs = false,
}) {
  final trimmed = markdown.trim();
  if (trimmed.isEmpty) return '';

  final converter = identical(config, SpeechConfig.defaults)
      ? _defaultConverter
      : MarkdownToSpeechConverter(config: config);

  // Emojis first: a sentence that ends in one still has its punctuation.
  final speechText =
      converter.convert(stripEmojis(trimmed), paragraphs: paragraphs);
  return speechText
      .replaceAll(RegExp(r'[^\S\n]+'), ' ')
      .replaceAll(RegExp(r' *\n\s*'), paragraphs ? '\n' : ' ')
      .trim();
}

/// The same for a [piece] of a message that is still arriving. It ends where a
/// sentence, a list item or a paragraph does, so it always closes with a pause.
String preparePieceForTts(String piece) {
  final text = prepareMessageForTts(piece, paragraphs: true);
  if (text.isEmpty) return '';
  return '${piece.startsWith('\n\n') ? '\n' : ''}'
      '${MarkdownToSpeechConverter.endWithPause(text)}'
      '${piece.endsWith('\n\n') ? '\n' : ''}';
}

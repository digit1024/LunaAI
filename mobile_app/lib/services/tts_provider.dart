import 'dart:async';

import 'package:flutter/foundation.dart';

/// Abstract interface for TTS providers (device, OpenAI-compatible or DashScope).
/// All TTS usage in the app goes through this interface.
abstract class TtsProvider {
  /// Speak the given text. Calls [onComplete] when done (or immediately on error).
  Future<void> speak(
    String text, {
    VoidCallback? onComplete,
  });

  /// Stop any ongoing speech and cancel any in-flight requests.
  Future<void> stop();
}

/// One utterance whose text arrives in pieces, e.g. a reply that is still
/// streaming. Text passed to [add] is spoken in order, after what came before.
abstract class SpeechStream {
  /// Queues [text] after everything added so far. A line break in it marks the
  /// end of a paragraph.
  void add(String text);

  /// No more text will be added; the stream completes after it has played.
  void close();

  /// Completes once the stream was closed and everything has played, or it
  /// was stopped.
  Future<void> get done;
}

/// Reports the text that just became audible.
typedef SpeechProgressCallback = void Function(String text);

/// Something the listener should know about the speech.
enum SpeechProblem {
  /// The phone's own voice takes over for a part.
  deviceVoiceStarted,
  deviceVoiceEnded,

  /// The speech service refuses because the account has no credit left.
  outOfCredit,

  /// A part could not be spoken at all.
  partSkipped,
}

typedef SpeechProblemCallback = void Function(SpeechProblem problem);

/// A provider that can start speaking before the whole text is known.
abstract class StreamingTtsProvider implements TtsProvider {
  /// Starts a new utterance, superseding any current speech.
  ///
  /// [onComplete] runs once, when the stream finishes or is stopped.
  /// [onSpeaking] runs each time a new sentence starts, [onHeard] when one was
  /// spoken to its end. Both are estimates within a longer sound.
  SpeechStream openStream({
    VoidCallback? onComplete,
    SpeechProgressCallback? onSpeaking,
    SpeechProgressCallback? onHeard,
    SpeechProblemCallback? onProblem,
  });
}

/// A provider whose playback volume can be lowered while it keeps speaking,
/// e.g. while checking whether the user is trying to cut in.
abstract class DuckableTts {
  Future<void> setDucked(bool ducked);
}

/// Opens a [SpeechStream] on any provider. Providers without native streaming
/// get the queued text spoken in batches through [TtsProvider.speak]; they
/// don't tell how far they are, so [onHeard] runs with [onSpeaking].
SpeechStream openSpeechStream(
  TtsProvider provider, {
  VoidCallback? onComplete,
  SpeechProgressCallback? onSpeaking,
  SpeechProgressCallback? onHeard,
  SpeechProblemCallback? onProblem,
}) {
  if (provider is StreamingTtsProvider) {
    return provider.openStream(
      onComplete: onComplete,
      onSpeaking: onSpeaking,
      onHeard: onHeard,
      onProblem: onProblem,
    );
  }
  return SequentialSpeechStream(
    provider,
    onComplete: onComplete,
    onSpeaking: (text) {
      onSpeaking?.call(text);
      onHeard?.call(text);
    },
  );
}

/// [SpeechStream] fallback: whatever text is pending when the previous batch
/// finishes is spoken as the next [TtsProvider.speak] call.
class SequentialSpeechStream implements SpeechStream {
  SequentialSpeechStream(
    this._provider, {
    VoidCallback? onComplete,
    SpeechProgressCallback? onSpeaking,
  })  : _onComplete = onComplete,
        _onSpeaking = onSpeaking;

  final TtsProvider _provider;
  final SpeechProgressCallback? _onSpeaking;
  VoidCallback? _onComplete;
  final List<String> _pending = [];
  final Completer<void> _done = Completer<void>();
  bool _closed = false;
  bool _speaking = false;
  bool _finished = false;

  @override
  Future<void> get done => _done.future;

  @override
  void add(String text) {
    if (_closed || _finished || text.trim().isEmpty) return;
    _pending.add(text.trim());
    _pump();
  }

  @override
  void close() {
    if (_closed) return;
    _closed = true;
    _pump();
  }

  /// Ends the stream without speaking what is left. The caller is responsible
  /// for stopping the provider itself.
  void abandon() => _finish();

  void _pump() {
    if (_finished || _speaking) return;
    if (_pending.isEmpty) {
      if (_closed) _finish();
      return;
    }
    final text = _pending.join(' ');
    _pending.clear();
    _speaking = true;
    _onSpeaking?.call(text);
    unawaited(_provider.speak(text, onComplete: () {
      _speaking = false;
      // A stop() on the provider reports completion too; once abandoned we
      // must not start the next batch.
      if (_finished) return;
      _pump();
    }));
  }

  void _finish() {
    if (_finished) return;
    _finished = true;
    _pending.clear();
    final callback = _onComplete;
    _onComplete = null;
    callback?.call();
    if (!_done.isCompleted) _done.complete();
  }
}

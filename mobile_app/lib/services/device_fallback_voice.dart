import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../tts/tts_playback_pipeline.dart';
import '../voice/language_detector.dart';
import '../voice/voice_preferences.dart';
import 'tts_service.dart';

/// The phone's own voice, for single parts that the chosen speech service
/// gave no audio for. Nothing is sent anywhere.
final deviceFallbackVoiceProvider = Provider<TtsFallbackVoice>(
  (ref) => _DeviceFallbackVoice(ref),
);

class _DeviceFallbackVoice implements TtsFallbackVoice {
  _DeviceFallbackVoice(this._ref);

  final Ref _ref;
  Completer<bool>? _stopped;

  @override
  Future<bool> speak(String text, {required void Function() onStart}) async {
    final language = _ref.read(voicePreferencesProvider).language;
    final stopped = _stopped = Completer<bool>();
    try {
      // The engine reports nothing for speech that is stopped.
      return await Future.any([
        stopped.future,
        _ref.read(ttsServiceProvider).speakOnce(
          text,
          languageCode: language == kAutoLanguage
              ? _ref.read(languageGuessProvider).localeFor(text)
              : language,
          onStart: () {
            if (!stopped.isCompleted) onStart();
          },
        ),
      ]);
    } finally {
      if (_stopped == stopped) _stopped = null;
    }
  }

  @override
  Future<void> stop() async {
    final stopped = _stopped;
    if (stopped == null) return;
    _stopped = null;
    stopped.complete(true);
    await _ref.read(ttsServiceProvider).stop();
  }
}

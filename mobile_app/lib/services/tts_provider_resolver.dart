import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../voice/language_detector.dart';
import '../voice/remote_tts_provider.dart';
import '../voice/voice_preferences.dart';
import 'built_in_tts_provider.dart';
import 'device_fallback_voice.dart';
import 'tts_provider.dart';
import 'tts_service.dart';

/// Resolves the active TTS provider from voice preferences.
final ttsProviderResolver = Provider<TtsProvider>((ref) {
  // Not for other voice settings: that would cut off what is being spoken.
  final tts = ref.watch(voicePreferencesProvider.select((p) => p.tts));
  final ttsService = ref.read(ttsServiceProvider);

  if (tts.providerId == 'builtin') {
    return BuiltInTtsProvider(
      engine: ttsService,
      getLanguage: (text) {
        final language = ref.read(voicePreferencesProvider).language;
        return language == kAutoLanguage
            ? ref.read(languageGuessProvider).localeFor(text)
            : language;
      },
    );
  }

  final remote = RemoteTtsProvider(
    ref,
    fallback: ref.read(deviceFallbackVoiceProvider),
  );
  ref.onDispose(remote.dispose);
  return remote;
});

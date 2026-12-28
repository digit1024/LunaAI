import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'voice_catalog.dart';
import 'voice_models.dart';
import 'voice_preferences.dart';

/// Who gets the user's recordings with the current voice settings.
class AudioRecipient {
  const AudioRecipient({required this.id, required this.name});

  factory AudioRecipient.of(SttConfig stt) {
    final provider = VoiceCatalog.provider(stt.providerId);
    final preset = VoiceCatalog.sttModel(stt.providerId, stt.modelId);
    final model =
        stt.modelOverride.isNotEmpty ? stt.modelOverride : preset.model;
    if (stt.endpointOverride.isNotEmpty) {
      return AudioRecipient(
        id: stt.endpointOverride,
        name: _host(stt.endpointOverride),
      );
    }
    return switch (stt.providerId) {
      // A router: the model decides which company hears the recording.
      'openrouter' => AudioRecipient(
          id: 'openrouter|$model',
          name: 'OpenRouter, which passes them on to the company that runs '
              '"${stt.modelOverride.isNotEmpty ? model : preset.label}"',
        ),
      'qwen' => const AudioRecipient(
          id: 'qwen',
          name: 'Alibaba Cloud (Qwen / DashScope)',
        ),
      _ => AudioRecipient(id: stt.providerId, name: provider.label),
    };
  }

  /// Consent is given per recipient.
  final String id;
  final String name;
}

/// Who gets the text of Luna's replies to speak it, or null when the phone's
/// own speech engine does it.
String? speechTextRecipient(TtsConfig tts) {
  final provider = VoiceCatalog.provider(tts.providerId);
  if (provider.isBuiltIn) return null;
  if (tts.endpointOverride.isNotEmpty) return _host(tts.endpointOverride);
  return switch (tts.providerId) {
    'openrouter' => 'OpenRouter and the company that runs the voice model',
    'qwen' => 'Alibaba Cloud (Qwen / DashScope)',
    _ => provider.label,
  };
}

/// Whether the vocabulary list goes along with recordings.
bool sendsVocabulary(VoicePreferences prefs) {
  if (prefs.vocabulary.isEmpty) return false;
  final provider = VoiceCatalog.provider(prefs.stt.providerId);
  return provider.sttProtocol == VoiceApiProtocol.dashScopeAsr ||
      VoiceCatalog.sttModel(prefs.stt.providerId, prefs.stt.modelId)
          .supportsVocabularyHint;
}

String _host(String endpoint) {
  final host = Uri.tryParse(endpoint)?.host ?? '';
  return host.isEmpty ? endpoint : host;
}

/// Recipients the user agreed to send recordings to.
class AudioConsentNotifier extends Notifier<Set<String>> {
  static const _prefsKey = 'audio_consent_v1';

  late Future<void> _loadFuture;

  @override
  Set<String> build() {
    _loadFuture = _load();
    return const {};
  }

  Future<void> ensureLoaded() => _loadFuture;

  Future<void> _load() async {
    final prefs = await SharedPreferences.getInstance();
    state = {...state, ...?prefs.getStringList(_prefsKey)};
  }

  Future<void> agree(AudioRecipient recipient) async {
    state = {...state, recipient.id};
    final prefs = await SharedPreferences.getInstance();
    await prefs.setStringList(_prefsKey, state.toList());
  }
}

final audioConsentProvider =
    NotifierProvider<AudioConsentNotifier, Set<String>>(
  AudioConsentNotifier.new,
);

/// True when recordings may go to the speech provider selected right now.
final audioConsentGivenProvider = Provider<bool>((ref) {
  final stt = ref.watch(voicePreferencesProvider.select((p) => p.stt));
  return ref
      .watch(audioConsentProvider)
      .contains(AudioRecipient.of(stt).id);
});

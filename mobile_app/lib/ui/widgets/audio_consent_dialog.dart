import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../voice/audio_consent.dart';
import '../../voice/voice_preferences.dart';

/// Explains where recordings go and asks before the first one, and again when
/// someone else would receive them. Call it before anything that opens the
/// microphone. Returns whether recording is fine.
Future<bool> ensureAudioConsent(BuildContext context, WidgetRef ref) async {
  await ref.read(voicePreferencesProvider.notifier).ensureLoaded();
  await ref.read(audioConsentProvider.notifier).ensureLoaded();
  if (ref.read(audioConsentGivenProvider)) return true;
  if (!context.mounted) return false;

  final prefs = ref.read(voicePreferencesProvider);
  final recipient = AudioRecipient.of(prefs.stt);
  final replies = speechTextRecipient(prefs.tts);
  final agreed = await showDialog<bool>(
    context: context,
    barrierDismissible: false,
    builder: (dialogContext) => AlertDialog(
      title: const Text('Your voice leaves this phone'),
      scrollable: true,
      content: Text(
        [
          'Luna records what you say with the microphone in voice mode and in '
              'the microphone test.',
          'To turn speech into text, the app sends your recordings over the '
              'internet to ${recipient.name}, using the API key you entered. '
              'What happens to them there depends on that provider\'s terms.',
          'The recordings do not go to your Luna server. The text does, as '
              'your message.',
          if (sendsVocabulary(prefs))
            'Your vocabulary list is sent with the recordings.',
          if (replies != null)
            'The text of Luna\'s replies is sent to $replies to be spoken.',
          'You can choose another provider in Settings > Voice Mode.',
        ].join('\n\n'),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(dialogContext).pop(false),
          child: const Text('Not now'),
        ),
        FilledButton(
          onPressed: () => Navigator.of(dialogContext).pop(true),
          child: const Text('Agree'),
        ),
      ],
    ),
  );
  if (agreed != true) return false;
  await ref.read(audioConsentProvider.notifier).agree(recipient);
  return true;
}

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../application/app_controller.dart';
import '../../assistant/assistant_platform.dart';
import '../../core/config/build_config.dart';
import '../../voice/audio_consent.dart';
import '../../voice/voice_preferences.dart';
import 'appearance_screen.dart';
import 'phone_assistant_screen.dart';
import 'phone_control_screen.dart';
import 'vocabulary_screen.dart';
import 'voice_settings_screen.dart';

class SettingsScreen extends ConsumerWidget {
  const SettingsScreen({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final controller = ref.read(appControllerProvider.notifier);
    final privacyUrl = ref.watch(buildConfigProvider).privacyUrl;
    final voice = ref.watch(voicePreferencesProvider);
    final replies = speechTextRecipient(voice.tts);

    return Scaffold(
      appBar: AppBar(
        title: const Text('Settings'),
        leading: IconButton(
          icon: const Icon(Icons.arrow_back),
          onPressed: () {
            final navigator = Navigator.of(context);
            if (navigator.canPop()) {
              navigator.pop();
            } else {
              controller.openConversations();
            }
          },
        ),
      ),
      body: ListView(
        children: [
          ListTile(
            leading: const Icon(Icons.mic_none),
            title: const Text('Voice Mode'),
            subtitle: const Text('Input mode, STT, TTS and providers'),
            trailing: const Icon(Icons.chevron_right),
            onTap: () {
              Navigator.of(context).push(
                MaterialPageRoute<void>(
                  builder: (_) => const VoiceSettingsScreen(),
                ),
              );
            },
          ),
          ListTile(
            leading: const Icon(Icons.text_fields),
            title: const Text('Vocabulary'),
            subtitle: const Text('Hint the STT model toward names and terms'),
            trailing: const Icon(Icons.chevron_right),
            onTap: () {
              Navigator.of(context).push(
                MaterialPageRoute<void>(
                  builder: (_) => const VocabularyScreen(),
                ),
              );
            },
          ),
          ListTile(
            leading: const Icon(Icons.palette_outlined),
            title: const Text('Appearance'),
            subtitle: const Text('Light or dark mode, colour themes'),
            trailing: const Icon(Icons.chevron_right),
            onTap: () {
              Navigator.of(context).push(
                MaterialPageRoute<void>(
                  builder: (_) => const AppearanceScreen(),
                ),
              );
            },
          ),
          if (ref.watch(hasPhoneAssistantProvider)) ...[
            ListTile(
              leading: const Icon(Icons.assistant_outlined),
              title: const Text('Phone assistant'),
              subtitle: const Text('Call Luna with the assistant gesture'),
              trailing: const Icon(Icons.chevron_right),
              onTap: () {
                Navigator.of(context).push(
                  MaterialPageRoute<void>(
                    builder: (_) => const PhoneAssistantScreen(),
                  ),
                );
              },
            ),
            ListTile(
              leading: const Icon(Icons.touch_app_outlined),
              title: const Text('Phone control'),
              subtitle: const Text('What Luna may do and read on this phone'),
              trailing: const Icon(Icons.chevron_right),
              onTap: () {
                Navigator.of(context).push(
                  MaterialPageRoute<void>(
                    builder: (_) => const PhoneControlScreen(),
                  ),
                );
              },
            ),
          ],
          const Divider(),
          ListTile(
            leading: const Icon(Icons.dns_outlined),
            title: const Text('Connection'),
            subtitle: const Text('Server address, API key and QR code'),
            trailing: const Icon(Icons.chevron_right),
            onTap: () {
              final navigator = Navigator.of(context);
              if (navigator.canPop()) navigator.pop();
              controller.openSetup();
            },
          ),
          if (privacyUrl != null)
            ListTile(
              leading: const Icon(Icons.privacy_tip_outlined),
              title: const Text('Privacy policy'),
              trailing: const Icon(Icons.open_in_new),
              onTap: () => unawaited(
                ref.read(externalBrowserProvider).open(privacyUrl.toString()),
              ),
            ),
          const Divider(),
          Padding(
            padding: const EdgeInsets.all(16),
            child: Text(
              'In voice mode this app sends your recordings to '
              '${AudioRecipient.of(voice.stt).name} to turn them into text. '
              '${replies == null ? 'Replies are spoken by the speech engine of this phone.' : 'The text of replies is sent to $replies to be spoken.'} '
              'You can change both under Voice Mode; your Luna server\'s '
              'settings are not involved.',
              style: const TextStyle(fontSize: 12),
            ),
          ),
        ],
      ),
    );
  }
}

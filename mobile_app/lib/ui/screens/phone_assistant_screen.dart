import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../assistant/assistant_platform.dart';
import '../../core/config/assistant_preferences.dart';

/// Explains how to call Luna with the phone's assistant gesture, and leads to
/// the system screen where she is chosen.
class PhoneAssistantScreen extends ConsumerStatefulWidget {
  const PhoneAssistantScreen({super.key});

  @override
  ConsumerState<PhoneAssistantScreen> createState() =>
      _PhoneAssistantScreenState();
}

class _PhoneAssistantScreenState extends ConsumerState<PhoneAssistantScreen> {
  late final AppLifecycleListener _lifecycle;
  AssistantRole? _role;

  @override
  void initState() {
    super.initState();
    // Back from the system settings.
    _lifecycle = AppLifecycleListener(onResume: () => unawaited(_refresh()));
    unawaited(_refresh());
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  Future<void> _refresh() async {
    final role = await ref.read(assistantPlatformProvider).role();
    if (mounted) setState(() => _role = role);
  }

  Future<void> _openSettings() async {
    final messenger = ScaffoldMessenger.of(context);
    if (await ref.read(assistantPlatformProvider).openSettings()) return;
    messenger.showSnackBar(const SnackBar(
      content: Text('Open the Android settings and search for "assistant".'),
    ));
  }

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final (icon, status) = switch (_role) {
      AssistantRole.yes => (Icons.check_circle, 'Luna is your phone assistant'),
      AssistantRole.no => (
          Icons.info_outline, // not to be taken for a choice
          'Another app, or none, is your phone assistant'
        ),
      AssistantRole.unavailable => (
          Icons.block,
          'This phone has no choice of an assistant'
        ),
      AssistantRole.unknown => (
          Icons.help_outline,
          'This phone does not tell which app is the assistant'
        ),
      null => (Icons.hourglass_empty, 'Checking…'),
    };

    return Scaffold(
      appBar: AppBar(title: const Text('Phone assistant')),
      body: ListView(
        padding: const EdgeInsets.all(16),
        children: [
          Semantics(
            liveRegion: true,
            child: ListTile(
              contentPadding: EdgeInsets.zero,
              leading: Icon(
                icon,
                color: _role == AssistantRole.yes ? colors.primary : null,
              ),
              title: Text(status),
            ),
          ),
          const SizedBox(height: 8),
          const Text(
            'Call Luna from anywhere with the gesture for the assistant, for '
            'example a long press on the power button or a swipe from a lower '
            'corner. Voice mode starts right away.',
          ),
          const SizedBox(height: 16),
          RadioGroup<AssistantChat>(
            groupValue: ref.watch(assistantPreferencesProvider).chat,
            onChanged: (chat) {
              if (chat == null) return;
              unawaited(ref
                  .read(assistantPreferencesProvider.notifier)
                  .setChat(chat));
            },
            child: const Column(
              children: [
                RadioListTile(
                  contentPadding: EdgeInsets.zero,
                  title: Text('Start a new chat'),
                  value: AssistantChat.fresh,
                ),
                RadioListTile(
                  contentPadding: EdgeInsets.zero,
                  title: Text('Continue the last chat'),
                  subtitle: Text('The one you last opened or wrote in on this '
                      'phone'),
                  value: AssistantChat.last,
                ),
              ],
            ),
          ),
          const SizedBox(height: 16),
          const Text(
            'Choose Luna AI as the "digital assistant app". On a Samsung phone, '
            'also set the long press of the side button to the digital '
            'assistant.',
          ),
          const SizedBox(height: 12),
          const Text(
            'Luna does not listen for a wake word and does not read your '
            'screen. A locked phone has to be unlocked first.',
          ),
          const SizedBox(height: 24),
          FilledButton(
            onPressed:
                _role == AssistantRole.unavailable ? null : _openSettings,
            child: Text(_role == AssistantRole.yes
                ? 'Change in Android settings'
                : 'Choose in Android settings'),
          ),
        ],
      ),
    );
  }
}

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../phone/phone_access.dart';
import '../../phone/phone_platform.dart';
import '../../phone/phone_request.dart';
import '../../services/app_permissions.dart';

/// Where the user decides what Luna may do and read on this phone.
class PhoneControlScreen extends ConsumerStatefulWidget {
  const PhoneControlScreen({super.key});

  @override
  ConsumerState<PhoneControlScreen> createState() => _PhoneControlScreenState();
}

class _PhoneControlScreenState extends ConsumerState<PhoneControlScreen> {
  late final AppLifecycleListener _lifecycle;

  /// What Android allows, as far as it is known.
  final _allowed = <PhoneSource, bool>{};

  /// The user is deciding about this one on a screen of Android.
  PhoneSource? _deciding;

  static const _texts = {
    PhoneSource.contacts: (
      icon: Icons.contacts_outlined,
      title: 'Contacts',
      subtitle: 'Find a phone number or e-mail address by name',
      what: 'the names, phone numbers and e-mail addresses that match',
    ),
    PhoneSource.calendar: (
      icon: Icons.event_outlined,
      title: 'Calendar',
      subtitle: 'Entries of the days you ask about',
      what: 'the title, time and place of the entries on the days in question',
    ),
    PhoneSource.notifications: (
      icon: Icons.notifications_outlined,
      title: 'Notifications',
      subtitle: 'Those your phone shows at that moment',
      what: 'the app, title and text of the notifications your phone shows, '
          'which can include private messages. Luna hides numbers of four or '
          'more digits, such as sign-in codes, but codes with letters can get '
          'through',
    ),
    PhoneSource.location: (
      icon: Icons.location_on_outlined,
      title: 'Location',
      subtitle: 'Where you are, only while Luna is on the screen',
      what: 'where your phone is at that moment. She does not follow you and '
          'reads nothing in the background. Android lets you choose between a '
          'precise and an approximate location',
    ),
  };

  @override
  void initState() {
    super.initState();
    _lifecycle = AppLifecycleListener(onResume: () => unawaited(_refresh()));
    unawaited(_refresh());
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  Future<void> _refresh() async {
    final phone = ref.read(phonePlatformProvider);
    for (final source in PhoneSource.values) {
      final allowed = await phone.isAllowed(source);
      if (!mounted) return;
      setState(() => _allowed[source] = allowed);
    }
    // Back from Android's screen.
    final decided = _deciding;
    _deciding = null;
    if (decided != null && _allowed[decided]!) {
      await ref.read(phoneAccessProvider.notifier).setSource(decided, true);
    }
  }

  Future<void> _setSource(PhoneSource source, bool on) async {
    final access = ref.read(phoneAccessProvider.notifier);
    if (!on) return access.setSource(source, false);
    if (!await _agrees(source) || !mounted) return;

    final messenger = ScaffoldMessenger.of(context);
    final bySystemScreen = source == PhoneSource.notifications;
    if (bySystemScreen) _deciding = source;
    final allowed = await ref.read(phonePlatformProvider).ask(source);
    if (!mounted) return;
    if (allowed) {
      _deciding = null;
      setState(() => _allowed[source] = true);
      await access.setSource(source, true);
    } else if (!bySystemScreen) {
      messenger.showSnackBar(SnackBar(
        content: const Text('Android does not allow it yet.'),
        action: SnackBarAction(
          label: 'Settings',
          onPressed: () =>
              unawaited(ref.read(appPermissionsProvider).openSettings()),
        ),
      ));
    }
  }

  Future<bool> _agrees(PhoneSource source) async {
    final text = _texts[source]!;
    final agreed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text('Let Luna read: ${text.title}'),
        scrollable: true,
        content: Text(
          'When she needs it for an answer, Luna reads ${text.what}.\n\n'
          'This is sent to your Luna server, stays there in the chat, and is '
          'passed to the AI service set up on the server.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(false),
            child: const Text('Not now'),
          ),
          FilledButton(
            onPressed: () => Navigator.of(context).pop(true),
            child: const Text('Agree'),
          ),
        ],
      ),
    );
    return agreed ?? false;
  }

  @override
  Widget build(BuildContext context) {
    final access = ref.watch(phoneAccessProvider);
    final small = Theme.of(context).textTheme.bodySmall;
    Widget text(String value, [TextStyle? style]) => Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
          child: Text(value, style: style),
        );

    return Scaffold(
      appBar: AppBar(title: const Text('Phone control')),
      body: ListView(
        children: [
          SwitchListTile(
            secondary: const Icon(Icons.touch_app_outlined),
            title: const Text('Let Luna use this phone'),
            subtitle: const Text('Set alarms and timers, open apps, maps and '
                'web pages, prepare calls, messages and calendar entries'),
            value: access.actions,
            onChanged: (on) => unawaited(
                ref.read(phoneAccessProvider.notifier).setActions(on)),
          ),
          text('Luna only prepares calls, messages and calendar entries; you '
              'start, send or save them. She asks before opening a web page. '
              'All this works only while Luna is on the screen.'),
          const Divider(),
          text('Luna may read', Theme.of(context).textTheme.titleSmall),
          for (final source in PhoneSource.values)
            SwitchListTile(
              secondary: Icon(_texts[source]!.icon),
              title: Text(_texts[source]!.title),
              subtitle: Text(
                access.sources.contains(source) && _allowed[source] == false
                    ? 'No longer allowed in Android settings'
                    : _texts[source]!.subtitle,
              ),
              value: access.sources.contains(source) &&
                  _allowed[source] != false,
              onChanged: (on) => unawaited(_setSource(source, on)),
            ),
          const Divider(),
          text(
            'This applies to messages you send from this phone. Scheduled tasks '
            'can\'t use it. Everything is turned off again when you connect to '
            'another server. The server needs a version that supports this, and '
            'the tools policy of the profile has to allow "phone" and '
            '"phone_read".',
            small,
          ),
        ],
      ),
    );
  }
}

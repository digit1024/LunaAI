import 'package:flutter/material.dart';

import '../../pairing/pairing_code.dart';

/// Shows what a pairing code would connect to and asks. [currentHost] is the
/// server that would be replaced, or empty.
Future<bool> confirmPairing(
  BuildContext context,
  PairingCode code, {
  required String currentHost,
}) async =>
    await showDialog<bool>(
      context: context,
      builder: (_) => _PairingDialog(code: code, currentHost: currentHost),
    ) ??
    false;

class _PairingDialog extends StatefulWidget {
  const _PairingDialog({required this.code, required this.currentHost});

  final PairingCode code;
  final String currentHost;

  @override
  State<_PairingDialog> createState() => _PairingDialogState();
}

class _PairingDialogState extends State<_PairingDialog> {
  bool _accepted = false;

  @override
  Widget build(BuildContext context) {
    final code = widget.code;
    final colors = Theme.of(context).colorScheme;
    Widget row(String label, String value) => MergeSemantics(
          child: Padding(
            padding: const EdgeInsets.only(bottom: 8),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(label, style: Theme.of(context).textTheme.labelMedium),
                Text(value, style: Theme.of(context).textTheme.bodyLarge),
              ],
            ),
          ),
        );

    return AlertDialog(
      title: const Text('Connect to this server?'),
      scrollable: true,
      content: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          row('Host', code.host),
          row('Port', '${code.port}'),
          row('Connection', code.tls ? 'Encrypted' : 'Not encrypted'),
          row('API key', 'Included in the code'),
          if (widget.currentHost.isNotEmpty)
            Padding(
              padding: const EdgeInsets.only(top: 4, bottom: 8),
              child: Text(
                widget.currentHost == code.host
                    ? 'This replaces the present settings for this server.'
                    : 'This replaces the server that is set up now: '
                        '${widget.currentHost}',
              ),
            ),
          if (code.needsWarning) ...[
            Text(
              'Warning: anyone on the network can read your API key, chats and '
              'files. Use this only on a network you trust.',
              style: TextStyle(color: colors.error),
            ),
            CheckboxListTile(
              contentPadding: EdgeInsets.zero,
              controlAffinity: ListTileControlAffinity.leading,
              title: const Text('Allow the unencrypted connection'),
              value: _accepted,
              onChanged: (value) => setState(() => _accepted = value ?? false),
            ),
          ],
        ],
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(false),
          child: const Text('Cancel'),
        ),
        FilledButton(
          onPressed: code.needsWarning && !_accepted
              ? null
              : () => Navigator.of(context).pop(true),
          child: const Text('Connect'),
        ),
      ],
    );
  }
}

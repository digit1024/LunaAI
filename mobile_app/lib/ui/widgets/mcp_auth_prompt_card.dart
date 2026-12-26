import 'package:flutter/material.dart';

import '../../application/mcp_oauth.dart';

/// Inline chat card shown when a tool call needs sign-in to an MCP server.
class McpAuthPromptCard extends StatelessWidget {
  const McpAuthPromptCard({
    super.key,
    required this.prompt,
    required this.waiting,
    required this.onAuthorize,
    required this.onCancel,
    required this.onContinue,
    required this.onDismiss,
    this.error,
  });

  final McpAuthPrompt prompt;

  /// A sign-in for this server is in progress.
  final bool waiting;
  final McpCardError? error;
  final VoidCallback onAuthorize;
  final VoidCallback onCancel;
  final VoidCallback onContinue;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final text = Theme.of(context).textTheme;

    final String title;
    final List<Widget> actions;
    Widget? leading;
    if (prompt.connected) {
      title = '${prompt.label} connected';
      leading = Icon(Icons.check_circle, color: colors.primary, size: 20);
      actions = [
        TextButton(onPressed: onDismiss, child: const Text('Dismiss')),
        FilledButton(onPressed: onContinue, child: const Text('Continue')),
      ];
    } else if (waiting) {
      title = 'Waiting for browser…';
      leading = const SizedBox(
        width: 18,
        height: 18,
        child: CircularProgressIndicator(strokeWidth: 2),
      );
      actions = [
        OutlinedButton(onPressed: onCancel, child: const Text('Cancel')),
      ];
    } else {
      title = prompt.expired
          ? 'Your ${prompt.label} session expired'
          : '${prompt.label} needs your permission to continue';
      leading = Icon(Icons.lock_outline, color: colors.tertiary, size: 20);
      final label = error?.code == 'denied'
          ? 'Try again'
          : (prompt.expired ? 'Reconnect' : 'Authorize');
      actions = [
        TextButton(onPressed: onDismiss, child: const Text('Dismiss')),
        FilledButton(onPressed: onAuthorize, child: Text(label)),
      ];
    }

    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Card(
        margin: EdgeInsets.zero,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 12, 8),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  leading,
                  const SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      title,
                      style: text.titleSmall?.copyWith(fontWeight: FontWeight.w600),
                    ),
                  ),
                ],
              ),
              if (!prompt.connected && !waiting && prompt.tool != null) ...[
                const SizedBox(height: 4),
                Text(
                  'Needed for ${prompt.tool}',
                  style: text.bodySmall?.copyWith(color: colors.outline),
                ),
              ],
              if (error != null && !prompt.connected && !waiting) ...[
                const SizedBox(height: 6),
                Text(error!.message, style: TextStyle(color: colors.error)),
              ],
              const SizedBox(height: 4),
              Wrap(
                alignment: WrapAlignment.end,
                spacing: 8,
                children: actions,
              ),
            ],
          ),
        ),
      ),
    );
  }
}

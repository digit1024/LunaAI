import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../application/app_controller.dart';
import '../../application/app_state.dart';
import '../../application/mcp_oauth.dart';
import '../../data/http/mcp_dto.dart';
import '../widgets/mcp_status_badge.dart';
import 'mcp_add_screen.dart';
import '../widgets/swipe_list_tile.dart';

class McpServersScreen extends ConsumerStatefulWidget {
  const McpServersScreen({super.key});

  @override
  ConsumerState<McpServersScreen> createState() => _McpServersScreenState();
}

class _McpServersScreenState extends ConsumerState<McpServersScreen> {
  /// Servers whose paste sheet is currently shown.
  final Set<String> _pasteSheets = {};

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      ref.read(appControllerProvider.notifier).loadMcpServers();
      _syncPasteSheets(ref.read(appControllerProvider).mcpFlows);
    });
  }

  void _syncPasteSheets(Map<String, McpFlow> flows) {
    for (final entry in flows.entries) {
      if (entry.value.pasteOpen && !_pasteSheets.contains(entry.key)) {
        _showPasteSheet(entry.key);
      }
    }
  }

  Future<void> _showPasteSheet(String name) async {
    _pasteSheets.add(name);
    final controller = ref.read(appControllerProvider.notifier);
    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      showDragHandle: true,
      builder: (_) => _PasteSheet(name: name),
    );
    _pasteSheets.remove(name);
    controller.closeMcpPaste(name);
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(appControllerProvider);
    final controller = ref.read(appControllerProvider.notifier);

    ref.listen<String?>(
      appControllerProvider.select((s) => s.error),
      (_, error) {
        if (error != null &&
            error.isNotEmpty &&
            error.contains('MCP servers')) {
          ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(content: Text(error)),
          );
        }
      },
    );
    ref.listen<String?>(
      appControllerProvider.select((s) => s.infoMessage),
      (_, infoMessage) {
        if (infoMessage != null && infoMessage.isNotEmpty) {
          ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(content: Text(infoMessage)),
          );
          controller.clearInfoMessage();
        }
      },
    );
    ref.listen<Map<String, McpFlow>>(
      appControllerProvider.select((s) => s.mcpFlows),
      (_, flows) => _syncPasteSheets(flows),
    );

    return Scaffold(
      appBar: AppBar(
        title: const Text('MCP Servers'),
        leading: IconButton(
          icon: const Icon(Icons.arrow_back),
          onPressed: controller.openConversations,
        ),
        actions: [
          IconButton(
            tooltip: 'Refresh',
            icon: const Icon(Icons.refresh),
            onPressed: () => controller.loadMcpServers(),
          ),
        ],
      ),
      body: _McpServersBody(state: state, controller: controller),
      floatingActionButton: state.connection == ConnectionStatus.online
          ? FloatingActionButton.extended(
              onPressed: () => Navigator.of(context).push(
                MaterialPageRoute<void>(builder: (_) => const McpAddScreen()),
              ),
              icon: const Icon(Icons.add),
              label: const Text('Add connector'),
            )
          : null,
    );
  }
}

class _McpServersBody extends StatelessWidget {
  const _McpServersBody({
    required this.state,
    required this.controller,
  });

  final AppState state;
  final AppController controller;

  @override
  Widget build(BuildContext context) {
    if (state.connection != ConnectionStatus.online) {
      return const Center(
        child: Padding(
          padding: EdgeInsets.all(24),
          child: Text('Connect to a server to view MCP servers'),
        ),
      );
    }

    if (state.mcpServers.isEmpty) {
      return const Center(
        child: Padding(
          padding: EdgeInsets.all(24),
          child: Text('No MCP servers found'),
        ),
      );
    }

    return RefreshIndicator(
      onRefresh: controller.loadMcpServers,
      child: ListView.builder(
        padding: const EdgeInsets.only(top: 8, bottom: 88),
        itemCount: state.mcpServers.length,
        itemBuilder: (context, index) {
          final server = state.mcpServers[index];
          return _McpServerCard(
            server: server,
            flow: state.mcpFlows[server.name],
            error: state.mcpErrors[server.name],
            controller: controller,
            expanded: state.expandedMcpServers.contains(server.name),
            onExpansionChanged: (expanded) {
              if (expanded != state.expandedMcpServers.contains(server.name)) {
                controller.toggleMcpServerExpand(server.name);
              }
            },
          );
        },
      ),
    );
  }
}

class _McpServerCard extends StatelessWidget {
  const _McpServerCard({
    required this.server,
    required this.flow,
    required this.error,
    required this.controller,
    required this.expanded,
    required this.onExpansionChanged,
  });

  final MCPServerInfo server;
  final McpFlow? flow;
  final McpCardError? error;
  final AppController controller;
  final bool expanded;
  final ValueChanged<bool> onExpansionChanged;

  bool get _authorizing =>
      flow != null || server.status == MCPServerStatusEnum.authorizing;

  bool get _canDisconnect =>
      server.isOAuth &&
      !_authorizing &&
      (server.status == MCPServerStatusEnum.connected ||
          server.status == MCPServerStatusEnum.authExpired);

  Future<void> _confirmDisconnect(BuildContext context) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text('Disconnect ${server.label}?'),
        content: const Text(
          'Luna will forget this sign-in and stop using its tools '
          'until you authorize again.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(false),
            child: const Text('Cancel'),
          ),
          TextButton(
            style: TextButton.styleFrom(
              foregroundColor: Theme.of(ctx).colorScheme.error,
            ),
            onPressed: () => Navigator.of(ctx).pop(true),
            child: const Text('Disconnect'),
          ),
        ],
      ),
    );
    if (confirmed == true) {
      await controller.disconnectMcp(server.name);
    }
  }

  bool get _disabled => server.status == MCPServerStatusEnum.disabled;

  Future<void> _confirmRemove(BuildContext context) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text('Remove ${server.label}?'),
        content: Text(
          'Luna will delete ${server.label} from its MCP config'
          '${server.isOAuth ? ' and forget its sign-in' : ''}. '
          'You can add it again later.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(false),
            child: const Text('Cancel'),
          ),
          TextButton(
            style: TextButton.styleFrom(
              foregroundColor: Theme.of(ctx).colorScheme.error,
            ),
            onPressed: () => Navigator.of(ctx).pop(true),
            child: const Text('Remove'),
          ),
        ],
      ),
    );
    if (confirmed == true) {
      await controller.removeMcp(server.name);
    }
  }

  Widget _overflowMenu(BuildContext context) {
    return PopupMenuButton<_CardAction>(
      tooltip: 'More',
      padding: EdgeInsets.zero,
      icon: const Icon(Icons.more_vert, size: 20),
      onSelected: (action) {
        switch (action) {
          case _CardAction.disconnect:
            _confirmDisconnect(context);
          case _CardAction.toggleDisabled:
            controller.setMcpDisabled(server.name, !_disabled);
          case _CardAction.remove:
            _confirmRemove(context);
        }
      },
      itemBuilder: (_) => [
        if (_canDisconnect)
          const PopupMenuItem(
            value: _CardAction.disconnect,
            child: Text('Disconnect'),
          ),
        PopupMenuItem(
          value: _CardAction.toggleDisabled,
          child: Text(_disabled ? 'Enable' : 'Disable'),
        ),
        const PopupMenuItem(
          value: _CardAction.remove,
          child: Text('Remove'),
        ),
      ],
    );
  }

  void _showDetails(BuildContext context) {
    showDialog<void>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(server.label),
        content: SelectableText(server.error ?? 'Connection failed'),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(),
            child: const Text('Close'),
          ),
        ],
      ),
    );
  }

  List<Widget> _actions(BuildContext context) {
    final name = server.name;
    if (_authorizing) {
      return [
        OutlinedButton(
          onPressed: () => controller.cancelMcpAuth(name),
          child: const Text('Cancel'),
        ),
        if (!(flow?.pasteOpen ?? false))
          TextButton(
            onPressed: () => controller.openMcpPaste(name),
            child: const Text('Paste URL'),
          ),
        if (flow?.kind == OAuthRedirectKind.paste &&
            flow?.authorizationUrl != null &&
            flow?.phase == McpFlowPhase.waitingBrowser)
          TextButton(
            onPressed: () => controller.openMcpSignInPage(name),
            child: const Text('Open sign-in page'),
          ),
      ];
    }
    return switch (server.status) {
      MCPServerStatusEnum.needsAuth => [
          FilledButton(
            onPressed: () => controller.authorizeMcp(name),
            child: Text(error?.code == 'denied' ? 'Try again' : 'Authorize'),
          ),
        ],
      MCPServerStatusEnum.authExpired => [
          FilledButton(
            onPressed: () => controller.authorizeMcp(name),
            child: const Text('Reconnect'),
          ),
        ],
      MCPServerStatusEnum.disabled => [
          OutlinedButton(
            onPressed: () => controller.setMcpDisabled(name, false),
            child: const Text('Enable'),
          ),
        ],
      MCPServerStatusEnum.failed => [
          OutlinedButton(
            onPressed: () => controller.restartMcp(name),
            child: const Text('Retry'),
          ),
          if (server.error != null && server.error!.isNotEmpty)
            TextButton(
              onPressed: () => _showDetails(context),
              child: const Text('Details'),
            ),
        ],
      _ => const [],
    };
  }

  @override
  Widget build(BuildContext context) {
    final colorScheme = Theme.of(context).colorScheme;
    final view = McpStatusView.of(server, flow, colorScheme);
    final url = server.url;
    final subtitle = (server.isRemote && url != null && url.isNotEmpty)
        ? '${view.subtitle}\n$url'
        : view.subtitle;
    final toolsEnabled = server.status != MCPServerStatusEnum.authExpired;
    final actions = _actions(context);
    final notice = flow?.notice;

    final card = Card(
      margin: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
      clipBehavior: Clip.antiAlias,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          ExpansionTile(
            key: PageStorageKey<String>(server.name),
            initiallyExpanded: expanded,
            onExpansionChanged: onExpansionChanged,
            shape: const Border(),
            collapsedShape: const Border(),
            title: Row(
              children: [
                Expanded(
                  child: Text(
                    server.label,
                    style: const TextStyle(fontWeight: FontWeight.w600),
                  ),
                ),
                if (server.transport != null)
                  Padding(
                    padding: const EdgeInsets.only(right: 6),
                    child: Text(
                      server.isRemote ? 'HTTP' : 'stdio',
                      style: TextStyle(color: colorScheme.outline, fontSize: 11),
                    ),
                  ),
                McpStatusBadge(view: view),
                SizedBox(
                  width: 36,
                  height: 36,
                  child: _overflowMenu(context),
                ),
              ],
            ),
            subtitle: Text(subtitle),
            children: server.tools.isEmpty
                ? const [
                    ListTile(dense: true, title: Text('No tools available')),
                  ]
                : server.tools
                    .map(
                      (toolName) => ListTile(
                        dense: true,
                        enabled: toolsEnabled,
                        leading: const Icon(Icons.build_outlined, size: 18),
                        title: Text(toolName),
                      ),
                    )
                    .toList(),
          ),
          if (notice != null)
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
              child: SelectableText(
                notice,
                style: TextStyle(color: colorScheme.outline, fontSize: 12),
              ),
            ),
          if (error != null)
            Container(
              margin: const EdgeInsets.fromLTRB(12, 0, 12, 8),
              padding: const EdgeInsets.only(left: 12),
              decoration: BoxDecoration(
                color: colorScheme.errorContainer,
                borderRadius: BorderRadius.circular(8),
              ),
              child: Row(
                children: [
                  Expanded(
                    child: Text(
                      error!.message,
                      style: TextStyle(color: colorScheme.onErrorContainer),
                    ),
                  ),
                  IconButton(
                    tooltip: 'Dismiss',
                    icon: Icon(
                      Icons.close,
                      size: 18,
                      color: colorScheme.onErrorContainer,
                    ),
                    onPressed: () => controller.dismissMcpError(server.name),
                  ),
                ],
              ),
            ),
          if (actions.isNotEmpty)
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 0, 16, 12),
              child: Wrap(spacing: 8, runSpacing: 4, children: actions),
            ),
        ],
      ),
    );

    return SwipeListTile(
      slidableKey: ValueKey('mcp-${server.name}'),
      startActions: [
        SwipeAction(
          icon: _disabled ? Icons.play_arrow : Icons.pause,
          label: _disabled ? 'Enable' : 'Disable',
          backgroundColor: colorScheme.secondary,
          onPressed: () => controller.setMcpDisabled(server.name, !_disabled),
        ),
      ],
      endActions: [
        if (_canDisconnect)
          SwipeAction(
            icon: Icons.link_off,
            label: 'Disconnect',
            backgroundColor: colorScheme.tertiary,
            onPressed: () => _confirmDisconnect(context),
          ),
        SwipeAction(
          icon: Icons.delete_outline,
          label: 'Remove',
          backgroundColor: colorScheme.error,
          onPressed: () => _confirmRemove(context),
        ),
      ],
      child: card,
    );
  }
}

enum _CardAction { disconnect, toggleDisabled, remove }

/// "Paste the URL you were redirected to" fallback.
class _PasteSheet extends ConsumerStatefulWidget {
  const _PasteSheet({required this.name});

  final String name;

  @override
  ConsumerState<_PasteSheet> createState() => _PasteSheetState();
}

class _PasteSheetState extends ConsumerState<_PasteSheet> {
  final TextEditingController _text = TextEditingController();
  String? _validation;
  bool _popped = false;

  @override
  void dispose() {
    _text.dispose();
    super.dispose();
  }

  void _pop() {
    if (_popped || !mounted) return;
    _popped = true;
    Navigator.of(context).pop();
  }

  Future<void> _submit() async {
    final controller = ref.read(appControllerProvider.notifier);
    final message = await controller.submitMcpPaste(widget.name, _text.text);
    if (!mounted) return;
    if (message != null) {
      setState(() => _validation = message);
    } else {
      _pop();
    }
  }

  @override
  Widget build(BuildContext context) {
    final controller = ref.read(appControllerProvider.notifier);
    // Close when the flow ends elsewhere (connected, cancelled, submitted).
    ref.listen<bool>(
      appControllerProvider
          .select((s) => s.mcpFlows[widget.name]?.pasteOpen ?? false),
      (_, open) {
        if (!open) _pop();
      },
    );
    final label = ref.watch(appControllerProvider.select((s) {
      for (final server in s.mcpServers) {
        if (server.name == widget.name) return server.label;
      }
      return widget.name;
    }));
    final hasLink = ref.watch(appControllerProvider
        .select((s) => s.mcpFlows[widget.name]?.authorizationUrl != null));

    return Padding(
      padding: EdgeInsets.fromLTRB(
        16,
        0,
        16,
        16 + MediaQuery.of(context).viewInsets.bottom,
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(
            'Finish signing in to $label',
            style: Theme.of(context).textTheme.titleMedium,
          ),
          const SizedBox(height: 8),
          const Text(
            'After signing in, copy the address your browser ends up on '
            'and paste it here.',
          ),
          const SizedBox(height: 12),
          TextField(
            controller: _text,
            autofocus: true,
            keyboardType: TextInputType.url,
            decoration: InputDecoration(
              labelText: 'Redirect URL',
              border: const OutlineInputBorder(),
              errorText: _validation,
            ),
            onChanged: (_) {
              if (_validation != null) setState(() => _validation = null);
            },
            onSubmitted: (_) => _submit(),
          ),
          const SizedBox(height: 12),
          Row(
            children: [
              if (hasLink)
                TextButton(
                  onPressed: () => controller.openMcpSignInPage(widget.name),
                  child: const Text('Open sign-in page'),
                ),
              const Spacer(),
              TextButton(onPressed: _pop, child: const Text('Close')),
              const SizedBox(width: 8),
              FilledButton(onPressed: _submit, child: const Text('Connect')),
            ],
          ),
        ],
      ),
    );
  }
}

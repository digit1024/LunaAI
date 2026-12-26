import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../application/app_controller.dart';
import '../../core/config/server_config.dart';
import '../../core/theme/app_theme.dart';
import '../../data/http/scheduled_tasks_client.dart';
import 'task_editor_screen.dart';

final scheduledTasksClientProvider = Provider<ScheduledTasksClient>(
  (ref) => ScheduledTasksClient(ref.watch(serverConfigProvider)),
);

void openScheduledTasks(BuildContext context) {
  Navigator.of(context).push(
    MaterialPageRoute<void>(builder: (_) => const ScheduledTasksScreen()),
  );
}

/// All scheduled tasks, whether created here or by asking Luna.
class ScheduledTasksScreen extends ConsumerStatefulWidget {
  const ScheduledTasksScreen({super.key});

  @override
  ConsumerState<ScheduledTasksScreen> createState() =>
      _ScheduledTasksScreenState();
}

class _ScheduledTasksScreenState extends ConsumerState<ScheduledTasksScreen> {
  ScheduledTaskList? _list;
  String? _error;
  Timer? _timer;

  /// Tasks with a request in flight.
  final Set<String> _busy = {};

  ScheduledTasksClient get _client => ref.read(scheduledTasksClientProvider);

  @override
  void initState() {
    super.initState();
    unawaited(_load());
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  Future<void> _load() async {
    _timer?.cancel();
    try {
      final list = await _client.list();
      if (!mounted) return;
      setState(() {
        _list = list;
        _error = null;
      });
    } on TaskApiException catch (e) {
      if (!mounted) return;
      setState(() => _error = e.message);
    }
    // Keep up with running tasks and ones created by asking Luna.
    final running =
        _list?.tasks.any((t) => t.state == TaskState.running) ?? false;
    _timer?.cancel();
    _timer = Timer(Duration(seconds: running ? 3 : 20), _load);
  }

  Future<void> _act(ScheduledTask task, Future<void> Function() action) async {
    setState(() => _busy.add(task.id));
    try {
      await action();
    } on TaskApiException catch (e) {
      if (mounted) {
        ScaffoldMessenger.of(context)
            .showSnackBar(SnackBar(content: Text(e.message)));
      }
    }
    if (!mounted) return;
    await _load();
    if (mounted) setState(() => _busy.remove(task.id));
  }

  Future<void> _edit([ScheduledTask? task]) async {
    final list = _list;
    if (list == null) return;
    final saved = await Navigator.of(context).push<bool>(
      MaterialPageRoute(
        builder: (_) => TaskEditorScreen(
          task: task,
          info: list,
          conversations: [
            for (final c in ref.read(appControllerProvider).conversations)
              if (!c.internal) (id: c.id, title: c.title),
          ],
          onSave: (draft) => _client.save(draft, id: task?.id),
        ),
      ),
    );
    if (saved == true && mounted) await _load();
  }

  Future<void> _delete(ScheduledTask task) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Delete task?'),
        content: Text(
          '"${task.label}" will not run again. '
          'Its conversations are kept.',
          maxLines: 5,
          overflow: TextOverflow.ellipsis,
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            style: FilledButton.styleFrom(
              backgroundColor: Theme.of(context).colorScheme.error,
              foregroundColor: Theme.of(context).colorScheme.onError,
            ),
            child: const Text('Delete'),
          ),
        ],
      ),
    );
    if (confirmed == true) await _act(task, () => _client.delete(task.id));
  }

  void _openConversation(String id) {
    Navigator.of(context).popUntil((route) => route.isFirst);
    ref.read(appControllerProvider.notifier).selectConversation(id);
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(
        title: const Text('Scheduled tasks'),
        actions: [
          IconButton(
            tooltip: 'Refresh',
            icon: const Icon(Icons.refresh),
            onPressed: _load,
          ),
        ],
      ),
      floatingActionButton: _list == null
          ? null
          : FloatingActionButton.extended(
              onPressed: _edit,
              icon: const Icon(Icons.add),
              label: const Text('New task'),
            ),
      body: SafeArea(top: false, child: _body(context)),
    );
  }

  Widget _body(BuildContext context) {
    final list = _list;
    final theme = Theme.of(context);
    if (list == null) {
      return Center(
        child: _error == null
            ? const CircularProgressIndicator()
            : Padding(
                padding: const EdgeInsets.all(24),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Text(_error!, textAlign: TextAlign.center),
                    const SizedBox(height: 16),
                    FilledButton(
                      onPressed: _load,
                      child: const Text('Try again'),
                    ),
                  ],
                ),
              ),
      );
    }
    return RefreshIndicator(
      onRefresh: _load,
      child: ListView(
        padding: const EdgeInsets.fromLTRB(8, 8, 8, 96),
        children: [
          if (_error != null)
            Padding(
              padding: const EdgeInsets.all(8),
              child: Text(
                '${_error!}. This list may be out of date.',
                style: TextStyle(color: theme.colorScheme.error),
              ),
            ),
          if (list.tasks.isEmpty)
            Padding(
              padding: const EdgeInsets.fromLTRB(24, 96, 24, 24),
              child: Column(
                children: [
                  const Icon(Icons.event_repeat, size: 48),
                  const SizedBox(height: 12),
                  Text('No scheduled tasks', style: theme.textTheme.titleMedium),
                  const SizedBox(height: 8),
                  const Text(
                    'Create one here, or ask Luna: "Every weekday at 8, '
                    'tell me what\'s on my calendar."',
                    textAlign: TextAlign.center,
                  ),
                ],
              ),
            ),
          for (final task in list.tasks)
            _TaskCard(
              task: task,
              busy: _busy.contains(task.id),
              onEdit: () => _edit(task),
              onDelete: () => _delete(task),
              onRun: () => _act(task, () => _client.runNow(task.id)),
              onPause: () => _act(task, () => _client.pause(task.id)),
              onResume: () => _act(task, () => _client.resume(task.id)),
              onOpen: _openConversation,
            ),
          if (list.tasks.isNotEmpty)
            Padding(
              padding: const EdgeInsets.all(12),
              child: Text(
                'Times are in ${list.timezone}, the server\'s time zone.',
                style: theme.textTheme.bodySmall
                    ?.copyWith(color: theme.colorScheme.onSurfaceVariant),
                textAlign: TextAlign.center,
              ),
            ),
        ],
      ),
    );
  }
}

class _TaskCard extends StatelessWidget {
  const _TaskCard({
    required this.task,
    required this.busy,
    required this.onEdit,
    required this.onDelete,
    required this.onRun,
    required this.onPause,
    required this.onResume,
    required this.onOpen,
  });

  final ScheduledTask task;
  final bool busy;
  final VoidCallback onEdit;
  final VoidCallback onDelete;
  final VoidCallback onRun;
  final VoidCallback onPause;
  final VoidCallback onResume;
  final ValueChanged<String> onOpen;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final running = task.state == TaskState.running;
    final lastRun = task.lastRun;
    final conversation = lastRun?.conversationId;
    final muted =
        theme.textTheme.bodySmall?.copyWith(color: scheme.onSurfaceVariant);

    return Card(
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: running || busy ? null : onEdit,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 4, 4),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Row(
                children: [
                  Expanded(
                    child: Text(
                      task.label,
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: theme.textTheme.titleMedium,
                    ),
                  ),
                  _stateBadge(theme),
                  PopupMenuButton<VoidCallback>(
                    enabled: !busy,
                    onSelected: (action) => action(),
                    itemBuilder: (_) => [
                      PopupMenuItem(
                        value: onEdit,
                        enabled: !running,
                        child: const Text('Edit'),
                      ),
                      PopupMenuItem(value: onDelete, child: const Text('Delete')),
                    ],
                  ),
                ],
              ),
              Text(task.scheduleText),
              if (task.nextRunText != null)
                Text('Next: ${task.nextRunText}', style: muted),
              if (lastRun != null && !running) ...[
                Text(_lastRunText(lastRun), style: muted),
                if (lastRun.status != 'ok' && lastRun.error != null)
                  Padding(
                    padding: const EdgeInsets.only(right: 12, top: 2),
                    child: Text(
                      lastRun.error!,
                      maxLines: 3,
                      overflow: TextOverflow.ellipsis,
                      style: theme.textTheme.bodySmall
                          ?.copyWith(color: scheme.error),
                    ),
                  ),
              ],
              Wrap(
                children: [
                  if (!running)
                    _action(Icons.play_arrow, 'Run now', busy ? null : onRun),
                  if (task.state == TaskState.scheduled)
                    _action(Icons.pause, 'Pause', busy ? null : onPause),
                  if (task.state == TaskState.paused ||
                      (task.state == TaskState.failed &&
                          task.repeat.kind != RepeatKind.once))
                    _action(Icons.event_repeat, 'Resume', busy ? null : onResume),
                  if (conversation != null)
                    _action(Icons.chat_bubble_outline, 'Open chat',
                        () => onOpen(conversation)),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }

  static String _lastRunText(TaskLastRun run) => switch (run.status) {
        'ok' => 'Last run: ${run.text}',
        'stopped' => 'Stopped: ${run.text}',
        'skipped' => 'Skipped: ${run.text}',
        _ => 'Failed: ${run.text}',
      };

  Widget _action(IconData icon, String label, VoidCallback? onPressed) =>
      TextButton.icon(
        onPressed: onPressed,
        style: TextButton.styleFrom(
          padding: const EdgeInsets.symmetric(horizontal: 8),
        ),
        icon: Icon(icon, size: 18),
        label: Text(label),
      );

  Widget _stateBadge(ThemeData theme) {
    final scheme = theme.colorScheme;
    final (label, color) = switch (task.state) {
      TaskState.scheduled => ('', scheme.onSurface),
      TaskState.running => ('Running', scheme.primary),
      TaskState.paused => ('Paused', scheme.warning),
      TaskState.finished => ('Finished', scheme.onSurfaceVariant),
      TaskState.failed => ('Failed', scheme.error),
    };
    if (label.isEmpty) return const SizedBox.shrink();
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        if (task.state == TaskState.running)
          Padding(
            padding: const EdgeInsets.only(left: 8, right: 6),
            child: SizedBox.square(
              dimension: 12,
              child: CircularProgressIndicator(strokeWidth: 2, color: color),
            ),
          ),
        Text(label, style: theme.textTheme.labelMedium?.copyWith(color: color)),
      ],
    );
  }
}

import 'package:flutter/material.dart';

import '../../data/http/scheduled_tasks_client.dart';

typedef ConversationChoice = ({String id, String title});

/// Creates a scheduled task, or edits [task]. Pops `true` once saved.
class TaskEditorScreen extends StatefulWidget {
  const TaskEditorScreen({
    super.key,
    this.task,
    required this.info,
    required this.conversations,
    required this.onSave,
  });

  final ScheduledTask? task;
  final ScheduledTaskList info;
  final List<ConversationChoice> conversations;
  final Future<void> Function(TaskDraft draft) onSave;

  @override
  State<TaskEditorScreen> createState() => _TaskEditorScreenState();
}

class _TaskEditorScreenState extends State<TaskEditorScreen> {
  late final _prompt = TextEditingController(text: widget.task?.prompt);
  late final _title = TextEditingController(text: widget.task?.title);
  late final _cron = TextEditingController(text: widget.task?.repeat.expr);
  late TaskRepeat _repeat = _initialRepeat();
  late String? _profile = widget.info.profiles.contains(widget.task?.profile)
      ? widget.task?.profile
      : null;
  late String? _conversationId = widget.task?.conversationId;
  bool _saving = false;
  String? _error;

  @override
  void dispose() {
    _prompt.dispose();
    _title.dispose();
    _cron.dispose();
    super.dispose();
  }

  /// Server time; phone time may differ.
  DateTime get _serverNow => DateTime.parse(widget.info.now);

  TaskRepeat _initialRepeat() {
    final nextHour = _serverNow.add(const Duration(hours: 1));
    final at = _isoMinutes(DateTime(
        nextHour.year, nextHour.month, nextHour.day, nextHour.hour));
    final existing = widget.task?.repeat;
    if (existing == null) return TaskRepeat(kind: RepeatKind.daily, at: at);
    return existing.at.isEmpty ? existing.copyWith(at: at) : existing;
  }

  static String _two(int n) => n.toString().padLeft(2, '0');

  static String _isoMinutes(DateTime t) =>
      '${t.year}-${_two(t.month)}-${_two(t.day)}T${_two(t.hour)}:${_two(t.minute)}';

  Future<TimeOfDay?> _pickTime(int hour, int minute) => showTimePicker(
        context: context,
        initialTime: TimeOfDay(hour: hour, minute: minute),
        // The rest of the screen uses 24-hour times.
        builder: (context, child) => MediaQuery(
          data: MediaQuery.of(context).copyWith(alwaysUse24HourFormat: true),
          child: child!,
        ),
      );

  Future<void> _pickRepeatTime() async {
    final parts = _repeat.time.split(':').map(int.parse).toList();
    final t = await _pickTime(parts[0], parts[1]);
    if (t == null || !mounted) return;
    setState(() => _repeat =
        _repeat.copyWith(time: '${_two(t.hour)}:${_two(t.minute)}'));
  }

  Future<void> _pickDate() async {
    final at = DateTime.parse(_repeat.at);
    final now = _serverNow;
    final date = await showDatePicker(
      context: context,
      initialDate: at.isBefore(now) ? now : at,
      firstDate: now,
      lastDate: DateTime(now.year + 5, 12, 31),
    );
    if (date == null || !mounted) return;
    setState(() => _repeat = _repeat.copyWith(
          at: _isoMinutes(DateTime(
              date.year, date.month, date.day, at.hour, at.minute)),
        ));
  }

  Future<void> _pickOnceTime() async {
    final at = DateTime.parse(_repeat.at);
    final t = await _pickTime(at.hour, at.minute);
    if (t == null || !mounted) return;
    setState(() => _repeat = _repeat.copyWith(
          at: _isoMinutes(
              DateTime(at.year, at.month, at.day, t.hour, t.minute)),
        ));
  }

  Future<void> _save() async {
    if (_prompt.text.trim().isEmpty) {
      setState(() => _error = 'Describe what Luna should do');
      return;
    }
    setState(() {
      _saving = true;
      _error = null;
    });
    final title = _title.text.trim();
    try {
      await widget.onSave(TaskDraft(
        prompt: _prompt.text.trim(),
        title: title.isEmpty ? null : title,
        repeat: _repeat.copyWith(expr: _cron.text),
        profile: _profile,
        conversationId: _conversationId,
      ));
      if (mounted) Navigator.of(context).pop(true);
    } on TaskApiException catch (e) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = e.message;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    const gap = SizedBox(height: 16);
    return Scaffold(
      appBar: AppBar(
        title: Text(widget.task == null ? 'New task' : 'Edit task'),
        actions: [
          Padding(
            padding: const EdgeInsets.only(right: 8),
            child: TextButton(
              onPressed: _saving ? null : _save,
              child: Text(_saving ? 'Saving…' : 'Save'),
            ),
          ),
        ],
      ),
      body: SafeArea(
        top: false,
        child: ListView(
          padding: const EdgeInsets.all(16),
          children: [
            if (_error != null) ...[
              Text(_error!, style: TextStyle(color: theme.colorScheme.error)),
              gap,
            ],
            TextField(
              controller: _prompt,
              minLines: 3,
              maxLines: 8,
              textCapitalization: TextCapitalization.sentences,
              decoration: const InputDecoration(
                labelText: 'What should Luna do?',
                hintText: "Tell me what's on my calendar today",
                alignLabelWithHint: true,
              ),
            ),
            gap,
            TextField(
              controller: _title,
              textCapitalization: TextCapitalization.sentences,
              decoration: const InputDecoration(labelText: 'Title (optional)'),
            ),
            const SizedBox(height: 24),
            Text('When', style: theme.textTheme.titleMedium),
            const SizedBox(height: 8),
            Wrap(
              spacing: 8,
              children: [
                for (final (kind, label) in const [
                  (RepeatKind.once, 'Once'),
                  (RepeatKind.hourly, 'Hourly'),
                  (RepeatKind.daily, 'Daily'),
                  (RepeatKind.weekly, 'Weekly'),
                  (RepeatKind.monthly, 'Monthly'),
                  (RepeatKind.cron, 'Advanced'),
                ])
                  ChoiceChip(
                    label: Text(label),
                    selected: _repeat.kind == kind,
                    showCheckmark: false,
                    padding: const EdgeInsets.all(8),
                    onSelected: (_) => setState(
                        () => _repeat = _repeat.copyWith(kind: kind)),
                  ),
              ],
            ),
            const SizedBox(height: 12),
            ..._timing(theme),
            const SizedBox(height: 8),
            Text(
              'Times are in ${widget.info.timezone}, the server\'s time zone.',
              style: theme.textTheme.bodySmall
                  ?.copyWith(color: theme.colorScheme.onSurfaceVariant),
            ),
            const SizedBox(height: 24),
            _conversationField(),
            gap,
            DropdownButtonFormField<String?>(
              initialValue: _profile,
              isExpanded: true,
              decoration: const InputDecoration(labelText: 'Profile'),
              items: [
                DropdownMenuItem(
                  child: Text('Default (${widget.info.defaultProfile})'),
                ),
                for (final p in widget.info.profiles)
                  DropdownMenuItem(value: p, child: Text(p)),
              ],
              onChanged: (p) => setState(() => _profile = p),
            ),
          ],
        ),
      ),
    );
  }

  Widget _conversationField() {
    final task = widget.task;
    final choices = {
      // The task's own conversation may not be in the loaded history.
      if (task?.conversationId != null)
        task!.conversationId!: task.conversationTitle ?? 'Deleted conversation',
      for (final c in widget.conversations.take(30)) c.id: c.title,
    };
    return DropdownButtonFormField<String?>(
      initialValue: _conversationId,
      isExpanded: true,
      decoration: const InputDecoration(labelText: 'Where to answer'),
      items: [
        const DropdownMenuItem(child: Text('A new conversation each time')),
        for (final MapEntry(:key, :value) in choices.entries)
          DropdownMenuItem(
            value: key,
            child: Text(value, maxLines: 1, overflow: TextOverflow.ellipsis),
          ),
      ],
      onChanged: (id) => setState(() => _conversationId = id),
    );
  }

  Widget _picker(IconData icon, String label, VoidCallback onPressed) =>
      OutlinedButton.icon(
        onPressed: onPressed,
        icon: Icon(icon, size: 18),
        label: Text(label),
      );

  List<Widget> _timing(ThemeData theme) {
    final timeButton =
        _picker(Icons.schedule, 'At ${_repeat.time}', _pickRepeatTime);
    switch (_repeat.kind) {
      case RepeatKind.once:
        final at = DateTime.parse(_repeat.at);
        final date = MaterialLocalizations.of(context).formatMediumDate(at);
        return [
          Wrap(spacing: 8, runSpacing: 8, children: [
            _picker(Icons.event, date, _pickDate),
            _picker(Icons.schedule, 'At ${_two(at.hour)}:${_two(at.minute)}',
                _pickOnceTime),
          ]),
        ];
      case RepeatKind.hourly:
        return [
          DropdownButtonFormField<int>(
            initialValue: _repeat.minute,
            decoration:
                const InputDecoration(labelText: 'Minutes past the hour'),
            items: [
              for (final m in {
                for (var i = 0; i < 60; i += 5) i,
                _repeat.minute,
              }.toList()
                ..sort())
                DropdownMenuItem(value: m, child: Text(':${_two(m)}')),
            ],
            onChanged: (m) =>
                setState(() => _repeat = _repeat.copyWith(minute: m)),
          ),
        ];
      case RepeatKind.daily:
        return [Wrap(children: [timeButton])];
      case RepeatKind.weekly:
        return [
          Wrap(spacing: 6, children: [
            for (final d in weekDays)
              FilterChip(
                label: Text('${d[0].toUpperCase()}${d.substring(1)}'),
                selected: _repeat.days.contains(d),
                showCheckmark: false,
                padding: const EdgeInsets.all(4),
                onSelected: (on) => setState(() => _repeat = _repeat.copyWith(
                      days: on
                          ? {..._repeat.days, d}
                          : ({..._repeat.days}..remove(d)),
                    )),
              ),
          ]),
          const SizedBox(height: 8),
          Wrap(children: [timeButton]),
        ];
      case RepeatKind.monthly:
        return [
          DropdownButtonFormField<int>(
            initialValue: _repeat.day,
            decoration: InputDecoration(
              labelText: 'Day of the month',
              helperText:
                  _repeat.day > 28 ? 'Skipped in months without this day' : null,
            ),
            items: [
              for (var d = 1; d <= 31; d++)
                DropdownMenuItem(value: d, child: Text('$d')),
            ],
            onChanged: (d) => setState(() => _repeat = _repeat.copyWith(day: d)),
          ),
          const SizedBox(height: 8),
          Wrap(children: [timeButton]),
        ];
      case RepeatKind.cron:
        return [
          TextField(
            controller: _cron,
            autocorrect: false,
            decoration: const InputDecoration(
              labelText: 'Cron expression',
              hintText: '*/15 8-16 * * mon-fri',
              helperText: 'minute, hour, day of month, month, day of week',
            ),
          ),
        ];
    }
  }
}

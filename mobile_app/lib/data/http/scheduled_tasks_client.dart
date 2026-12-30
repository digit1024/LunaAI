import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:http/http.dart' as http;

import '../../core/config/server_config.dart';
import 'server_transport.dart';

enum RepeatKind { once, hourly, daily, weekly, monthly, cron }

const weekDays = ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'];

/// When a task runs. All times are in the server's time zone. Holds a value
/// for every kind, so switching between them in the editor loses nothing.
@immutable
class TaskRepeat {
  const TaskRepeat({
    required this.kind,
    this.at = '',
    this.minute = 0,
    this.time = '09:00',
    this.days = const {'mon'},
    this.day = 1,
    this.expr = '',
  });

  factory TaskRepeat.fromJson(Map<String, dynamic> json) => TaskRepeat(
        // Unknown kinds from a newer server are kept out of the simple picker.
        kind: RepeatKind.values.asNameMap()[json['kind']] ?? RepeatKind.cron,
        at: json['at'] as String? ?? '',
        minute: json['minute'] as int? ?? 0,
        time: json['time'] as String? ?? '09:00',
        days: (json['days'] as List<dynamic>?)?.cast<String>().toSet() ??
            const {'mon'},
        day: json['day'] as int? ?? 1,
        expr: json['expr'] as String? ?? '',
      );

  final RepeatKind kind;

  /// `YYYY-MM-DDTHH:MM`.
  final String at;
  final int minute;

  /// `HH:MM`.
  final String time;
  final Set<String> days;
  final int day;
  final String expr;

  TaskRepeat copyWith({
    RepeatKind? kind,
    String? at,
    int? minute,
    String? time,
    Set<String>? days,
    int? day,
    String? expr,
  }) =>
      TaskRepeat(
        kind: kind ?? this.kind,
        at: at ?? this.at,
        minute: minute ?? this.minute,
        time: time ?? this.time,
        days: days ?? this.days,
        day: day ?? this.day,
        expr: expr ?? this.expr,
      );

  Map<String, dynamic> toJson() => {
        'kind': kind.name,
        ...switch (kind) {
          RepeatKind.once => {'at': at},
          RepeatKind.hourly => {'minute': minute},
          RepeatKind.daily => {'time': time},
          RepeatKind.weekly => {
              'days': weekDays.where(days.contains).toList(),
              'time': time,
            },
          RepeatKind.monthly => {'day': day, 'time': time},
          RepeatKind.cron => {'expr': expr.trim()},
        },
      };
}

enum TaskState { scheduled, running, paused, finished, failed }

class TaskLastRun {
  TaskLastRun.fromJson(Map<String, dynamic> json)
      : status = json['status'] as String,
        text = json['text'] as String,
        error = json['error'] as String?,
        conversationId = json['conversation_id'] as String?;

  /// `running`, `ok`, `stopped`, `skipped` or `failed`.
  final String status;
  final String text;
  final String? error;

  /// Null once the conversation was deleted.
  final String? conversationId;
}

class ScheduledTask {
  ScheduledTask.fromJson(Map<String, dynamic> json)
      : id = json['id'] as String,
        title = json['title'] as String?,
        prompt = json['prompt'] as String,
        repeat = TaskRepeat.fromJson(json['repeat'] as Map<String, dynamic>),
        scheduleText = json['schedule_text'] as String,
        profile = json['profile'] as String?,
        conversationId = json['conversation_id'] as String?,
        conversationTitle = json['conversation_title'] as String?,
        state = TaskState.values.asNameMap()[json['state']] ??
            TaskState.scheduled,
        nextRunText = json['next_run_text'] as String?,
        lastRun = json['last_run'] == null
            ? null
            : TaskLastRun.fromJson(json['last_run'] as Map<String, dynamic>);

  final String id;
  final String? title;
  final String prompt;
  final TaskRepeat repeat;

  /// "Every Monday at 09:00".
  final String scheduleText;
  final String? profile;

  /// Null when every run starts a new conversation.
  final String? conversationId;
  final String? conversationTitle;
  final TaskState state;
  final String? nextRunText;
  final TaskLastRun? lastRun;

  String get label => title ?? prompt;
}

class ScheduledTaskList {
  ScheduledTaskList.fromJson(Map<String, dynamic> json)
      : timezone = json['timezone'] as String,
        now = json['now'] as String,
        defaultProfile = json['default_profile'] as String,
        profiles = (json['profiles'] as List<dynamic>).cast<String>(),
        tasks = (json['tasks'] as List<dynamic>)
            .map((t) => ScheduledTask.fromJson(t as Map<String, dynamic>))
            .toList();

  /// Zone of every time shown, e.g. `Europe/Warsaw`.
  final String timezone;

  /// Current server time, `YYYY-MM-DDTHH:MM`.
  final String now;
  final String defaultProfile;
  final List<String> profiles;
  final List<ScheduledTask> tasks;
}

/// What the editor saves.
class TaskDraft {
  const TaskDraft({
    required this.prompt,
    required this.repeat,
    this.title,
    this.profile,
    this.conversationId,
  });

  final String prompt;
  final TaskRepeat repeat;
  final String? title;
  final String? profile;
  final String? conversationId;

  Map<String, dynamic> toJson() => {
        'prompt': prompt,
        'repeat': repeat.toJson(),
        'title': title,
        'profile': profile,
        'conversation_id': conversationId,
      };
}

/// A failure with a message that can be shown as is.
class TaskApiException implements Exception {
  TaskApiException(this.message);

  final String message;

  @override
  String toString() => message;
}

/// `/api/scheduled-tasks`.
class ScheduledTasksClient {
  ScheduledTasksClient(this.config, {http.Client? httpClient})
      : _http = httpClient ?? http.Client();

  final ServerConfig config;
  final http.Client _http;

  static const _root = '/api/scheduled-tasks';

  Future<ScheduledTaskList> list() async =>
      ScheduledTaskList.fromJson(await _send('GET', _root));

  /// Creates a task, or replaces task [id].
  Future<void> save(TaskDraft draft, {String? id}) => id == null
      ? _send('POST', _root, draft.toJson())
      : _send('PUT', '$_root/${Uri.encodeComponent(id)}', draft.toJson());

  Future<void> delete(String id) =>
      _send('DELETE', '$_root/${Uri.encodeComponent(id)}');

  Future<void> pause(String id) => _action(id, 'pause');
  Future<void> resume(String id) => _action(id, 'resume');
  Future<void> runNow(String id) => _action(id, 'run');

  Future<void> _action(String id, String action) =>
      _send('POST', '$_root/${Uri.encodeComponent(id)}/$action');

  /// Uses the addresses allowed by [ServerConfig.httpBaseUris].
  Future<Map<String, dynamic>> _send(
    String method,
    String path, [
    Map<String, dynamic>? body,
  ]) async {
    final http.Response response;
    try {
      response = await requestFirst(config, config.httpBaseUris(),
          (base) => _request(method, base.resolve(path), body));
    } on ServerUnreachableException catch (e) {
      throw TaskApiException(e.message);
    }

    Object? json;
    try {
      json = jsonDecode(utf8.decode(response.bodyBytes));
    } catch (_) {}
    if (response.statusCode >= 200 && response.statusCode < 300) {
      if (json is Map<String, dynamic>) return json;
      throw TaskApiException('Invalid response from the server');
    }
    if (json is Map<String, dynamic> && json['error'] is String) {
      throw TaskApiException(json['error'] as String);
    }
    // Our own 404s have a JSON body; this one is an unknown route.
    if (response.statusCode == 404) {
      throw TaskApiException(
        'This Luna server is too old to manage scheduled tasks. Update it first.',
      );
    }
    throw TaskApiException('The server answered ${response.statusCode}');
  }

  Future<http.Response> _request(
    String method,
    Uri uri,
    Map<String, dynamic>? body,
  ) async {
    final request = http.Request(method, uri)
      ..headers.addAll({
        'x-api-key': config.apiKey,
        'authorization': 'Bearer ${config.apiKey}',
      });
    if (body != null) {
      request.headers['content-type'] = 'application/json';
      request.body = jsonEncode(body);
    }
    final streamed =
        await _http.send(request).timeout(const Duration(seconds: 20));
    return http.Response.fromStream(streamed);
  }
}

final scheduledTasksClientProvider = Provider<ScheduledTasksClient>(
  (ref) => ScheduledTasksClient(ref.watch(serverConfigProvider)),
);

/// The title that the server gives to the chat of a run of [task], see
/// `truncate_preview` in src/server/handlers/helpers.rs.
String taskChatTitle(ScheduledTask task) {
  final title = task.title;
  if (title != null) return title;
  final prompt = task.prompt.runes;
  return prompt.length > 60
      ? '${String.fromCharCodes(prompt.take(57))}...'
      : task.prompt;
}

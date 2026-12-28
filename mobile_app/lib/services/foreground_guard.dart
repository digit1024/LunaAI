import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_foreground_task/flutter_foreground_task.dart';

import '../utils/platform_utils.dart';

/// Work that has to go on while the app is not visible.
enum GuardMode {
  /// Luna is answering: keeps the connection to the server.
  reply,

  /// Voice mode: also keeps the microphone.
  voice,
}

/// The Android foreground service, replaceable in tests.
abstract class GuardService {
  /// [onStopPressed]: the notification's Stop button. [onChanged]: the service
  /// started or stopped, whoever caused it.
  Future<void> init({
    required VoidCallback onStopPressed,
    required VoidCallback onChanged,
  });

  Future<bool> get isRunning;

  /// False when Android refused.
  Future<bool> start(GuardMode mode);
  Future<void> stop();

  /// Shows the notification again, after the user allowed notifications.
  Future<void> refreshNotification();
}

/// Runs the foreground service only while there is a reason to: a reply in
/// progress or voice mode. Everything works without the service too, as long as
/// the app stays visible, so a refused start is not an error.
class ForegroundGuard {
  ForegroundGuard({GuardService? service})
      : _service = service ?? (isMobile ? _PluginGuardService() : null);

  /// Null where apps need no service to stay alive.
  final GuardService? _service;

  /// Called when the user presses Stop in the notification.
  VoidCallback? onStopRequested;

  bool _reply = false;
  bool _voice = false;
  bool _visible = true;

  /// What the service was last started for.
  GuardMode? _mode;
  Future<void>? _initialized;
  Future<void> _queue = Future<void>.value();

  bool get isRunning => _mode != null;

  Future<void> init() => _initialized ??= _init();

  Future<void> _init() async {
    final service = _service;
    if (service == null) return;
    try {
      await service.init(
        onStopPressed: () => onStopRequested?.call(),
        onChanged: () => unawaited(_enqueue(_checkActual)),
      );
      // Left over from an activity that Android destroyed.
      if (await service.isRunning) await service.stop();
    } catch (e) {
      debugPrint('Foreground service is not available: $e');
    }
  }

  /// Says what is going on now. Starts, switches or stops the service to match.
  Future<void> update({
    required bool reply,
    required bool voice,
    required bool visible,
  }) {
    if (reply == _reply && voice == _voice && visible == _visible) {
      return _queue;
    }
    _reply = reply;
    _voice = voice;
    _visible = visible;
    return _enqueue(_reconcile);
  }

  Future<void> refreshNotification() => _enqueue(() async {
        if (_mode != null) await _service?.refreshNotification();
      });

  GuardMode? get _wanted => _voice
      ? GuardMode.voice
      : _reply
          ? GuardMode.reply
          : null;

  /// One step at a time: the service takes a moment to start and to stop.
  Future<void> _enqueue(Future<void> Function() step) =>
      _queue = _queue.then((_) async {
        await init();
        try {
          await step();
        } catch (e) {
          debugPrint('Foreground service: $e');
        }
      });

  Future<void> _reconcile() async {
    final service = _service;
    if (service == null) return;
    await _checkActual();
    final wanted = _wanted;
    if (_mode == wanted) return;
    if (_mode != null) {
      // The type of a running service can't be changed.
      await service.stop();
      _mode = null;
    }
    // Android refuses a start from the background, and with the microphone it
    // may even end the app. The next [update] with visible: true tries again.
    if (wanted == null || !_visible) return;
    if (await service.start(wanted)) _mode = wanted;
  }

  /// Android can stop the service by itself, e.g. when its time is used up.
  Future<void> _checkActual() async {
    final service = _service;
    if (service == null) return;
    final running = await service.isRunning;
    if (!running) {
      _mode = null;
    } else if (_mode == null) {
      // A start that was given up on came through late.
      await service.stop();
    }
  }
}

class _PluginGuardService implements GuardService {
  /// The name of a meta-data entry in AndroidManifest.xml.
  static const _icon = NotificationIcon(metaDataName: 'luna_notification_icon');

  @override
  Future<void> init({
    required VoidCallback onStopPressed,
    required VoidCallback onChanged,
  }) async {
    FlutterForegroundTask.initCommunicationPort();
    FlutterForegroundTask.addTaskDataCallback(
      (data) => data == _LunaTaskHandler.stopPressed
          ? onStopPressed()
          : onChanged(),
    );
    FlutterForegroundTask.init(
      foregroundTaskOptions: ForegroundTaskOptions(
        eventAction: ForegroundTaskEventAction.nothing(),
        autoRunOnBoot: false,
        allowWakeLock: true,
        allowWifiLock: true,
      ),
      androidNotificationOptions: AndroidNotificationOptions(
        channelId: 'luna_activity',
        channelName: 'Luna at work',
        channelDescription: 'Shown while Luna answers or voice mode is on.',
        channelImportance: NotificationChannelImportance.LOW,
        priority: NotificationPriority.LOW,
        onlyAlertOnce: true,
      ),
      iosNotificationOptions: const IOSNotificationOptions(),
    );
  }

  @override
  Future<bool> get isRunning => FlutterForegroundTask.isRunningService;

  @override
  Future<bool> start(GuardMode mode) async {
    final voice = mode == GuardMode.voice;
    return _succeeded(await FlutterForegroundTask.startService(
      serviceTypes: [
        voice
            ? ForegroundServiceTypes.microphone
            : ForegroundServiceTypes.dataSync,
      ],
      notificationTitle: voice ? 'Voice mode is on' : 'Luna is answering…',
      notificationText: voice
          ? 'Luna can use the microphone'
          : 'Connected to your server until the reply is ready',
      notificationIcon: _icon,
      notificationButtons: const [
        NotificationButton(id: _LunaTaskHandler.stopPressed, text: 'Stop'),
      ],
      callback: startLunaService,
    ));
  }

  @override
  Future<void> stop() async =>
      _succeeded(await FlutterForegroundTask.stopService());

  @override
  Future<void> refreshNotification() async =>
      _succeeded(await FlutterForegroundTask.updateService());

  static bool _succeeded(ServiceRequestResult result) {
    if (result case ServiceRequestFailure(:final error)) {
      debugPrint('Foreground service: $error');
      return false;
    }
    return true;
  }
}

@pragma('vm:entry-point')
void startLunaService() {
  FlutterForegroundTask.setTaskHandler(_LunaTaskHandler());
}

/// Runs in the service's own isolate and only passes events on to the app.
class _LunaTaskHandler extends TaskHandler {
  static const stopPressed = 'stop';
  static const _changed = 'changed';

  @override
  Future<void> onStart(DateTime timestamp, TaskStarter starter) async =>
      FlutterForegroundTask.sendDataToMain(_changed);

  @override
  void onRepeatEvent(DateTime timestamp) {}

  @override
  void onNotificationButtonPressed(String id) {
    FlutterForegroundTask.sendDataToMain(stopPressed);
    // Not left to the app alone, in case it no longer responds.
    unawaited(FlutterForegroundTask.stopService());
  }

  @override
  Future<void> onDestroy(DateTime timestamp, bool isTimeout) async =>
      FlutterForegroundTask.sendDataToMain(_changed);
}

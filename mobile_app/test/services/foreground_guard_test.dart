import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/services/foreground_guard.dart';

/// Behaves like the Android service; records what was asked of it.
class FakeGuardService implements GuardService {
  final log = <String>[];
  bool running = false;
  bool refuse = false;
  Object? error;
  Completer<void>? startGate;
  late VoidCallback pressStop;
  late VoidCallback changed;

  /// Android ends the service, e.g. after its six hours.
  void killedBySystem() {
    running = false;
    changed();
  }

  @override
  Future<void> init({
    required VoidCallback onStopPressed,
    required VoidCallback onChanged,
  }) async {
    pressStop = onStopPressed;
    changed = onChanged;
  }

  @override
  Future<bool> get isRunning async => running;

  @override
  Future<bool> start(GuardMode mode) async {
    log.add('start ${mode.name}');
    await startGate?.future;
    if (error != null) throw error!;
    if (refuse) return false;
    return running = true;
  }

  @override
  Future<void> stop() async {
    log.add('stop');
    running = false;
  }

  @override
  Future<void> refreshNotification() async => log.add('refresh');
}

void main() {
  late FakeGuardService service;
  late ForegroundGuard guard;

  setUp(() async {
    service = FakeGuardService();
    guard = ForegroundGuard(service: service);
    await guard.init();
  });

  Future<void> update({
    bool reply = false,
    bool voice = false,
    bool visible = true,
  }) =>
      guard.update(reply: reply, voice: voice, visible: visible);

  test('runs only during a reply', () async {
    expect(service.log, isEmpty, reason: 'nothing at launch');
    await update(reply: true);
    expect(guard.isRunning, isTrue);
    await update(reply: true, visible: false);
    await update(visible: false);
    expect(service.log, ['start reply', 'stop']);
    expect(guard.isRunning, isFalse);
  });

  test('a reply during voice mode', () async {
    await update(voice: true);
    await update(voice: true, reply: true);
    await update(voice: true);
    expect(service.log, ['start voice'], reason: 'one service covers both');
    await update(voice: true, reply: true);
    await update(reply: true);
    expect(service.log, ['start voice', 'stop', 'start reply']);
    await update();
    expect(service.log.last, 'stop');
  });

  test('voice mode during a reply gets the microphone type', () async {
    await update(reply: true);
    await update(reply: true, voice: true);
    expect(service.log, ['start reply', 'stop', 'start voice']);
  });

  test('never starts while the app is not visible', () async {
    await update(voice: true, reply: true);
    await update(reply: true, visible: false);
    expect(service.log, ['start voice', 'stop'],
        reason: 'no microphone after voice mode, and no new start');
    await update(reply: true);
    expect(service.log.last, 'start reply', reason: 'visible again');
  });

  test('stopped by Android: noticed, not restarted until visible', () async {
    await update(reply: true);
    await update(reply: true, visible: false);
    service.killedBySystem();
    await guard.refreshNotification(); // waits for the queue
    expect(guard.isRunning, isFalse);
    expect(service.log, ['start reply']);
    await update(reply: true);
    expect(service.log, ['start reply', 'start reply']);
    expect(guard.isRunning, isTrue);
  });

  test('stopped by Android without a word: noticed on return', () async {
    await update(reply: true);
    await update(reply: true, visible: false);
    service.running = false;
    await update(reply: true);
    expect(service.log, ['start reply', 'start reply']);
  });

  test('a refused start is not repeated in a loop', () async {
    service.refuse = true;
    await update(reply: true);
    await update(reply: true);
    expect(guard.isRunning, isFalse);
    expect(service.log, ['start reply']);
    await update();
    expect(service.log, ['start reply'], reason: 'nothing to stop');
  });

  test('an exception does not break later changes', () async {
    service.error = StateError('not allowed');
    await update(reply: true);
    expect(guard.isRunning, isFalse);
    service.error = null;
    await update();
    await update(voice: true);
    expect(guard.isRunning, isTrue);
  });

  test('a reply that ends while the service starts', () async {
    service.startGate = Completer();
    unawaited(update(reply: true));
    await Future<void>.delayed(Duration.zero);
    final done = update();
    service.startGate!.complete();
    await done;
    expect(service.log, ['start reply', 'stop']);
    expect(service.running, isFalse);
  });

  test('a start that comes through late is undone', () async {
    service.refuse = true;
    await update(reply: true);
    service.running = true;
    service.changed();
    await guard.refreshNotification();
    expect(service.running, isFalse);
  });

  test('a service left over from before is stopped', () async {
    final old = FakeGuardService()..running = true;
    await ForegroundGuard(service: old).init();
    expect(old.log, ['stop']);
  });

  test('Stop in the notification is passed on', () {
    var pressed = 0;
    guard.onStopRequested = () => pressed++;
    service.pressStop();
    expect(pressed, 1);
  });
}

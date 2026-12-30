import 'dart:async';

import 'package:clock/clock.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../application/app_controller.dart';
import '../application/app_state.dart';
import '../core/config/assistant_preferences.dart';
import '../voice/voice_preferences.dart';
import 'assistant_platform.dart';

/// Where a call for the assistant stands.
enum AssistantStage {
  /// No call, or it was answered.
  idle,

  /// The app is being made ready: connecting, or the user sets it up.
  waiting,

  /// Taking longer than a moment; the screen says so.
  waitingVisibly,

  /// The chat is open and starts voice mode, or shows what it lacks.
  starting,
}

/// The app's navigator and messages, for calls that come at any time.
final appNavigatorKeyProvider =
    Provider((_) => GlobalKey<NavigatorState>());
final appMessengerKeyProvider =
    Provider((_) => GlobalKey<ScaffoldMessengerState>());

/// Answers the assistant gesture: a new chat, or the last one, in voice mode.
///
/// One call starts voice mode at most once. It waits for what is missing while
/// the user stays with it, and is forgotten when they leave the app, turn to
/// something else, or after [longestWait].
class AssistantCalls extends Notifier<AssistantStage> {
  /// To reach the server.
  static const connectionWait = Duration(seconds: 30);

  /// For the user to enter a server or to fix the connection.
  static const longestWait = Duration(minutes: 3);

  static const _visibleAfter = Duration(milliseconds: 300);

  /// For the chat screen to appear.
  static const _screenWait = Duration(seconds: 5);

  late AssistantPlatform _platform;
  late AppLifecycleListener _lifecycle;
  ProviderSubscription<AppState>? _appState;
  Timer? _limit;
  Timer? _visible;
  bool _checking = false;
  bool _opening = false;
  bool _startReady = false;
  String? _notice;

  /// The call that is being answered still has the user's attention.
  bool _wanted = false;

  final Stopwatch _sinceCall = clock.stopwatch();
  Duration _age = Duration.zero;
  int? _onlineAfter;

  AppController get _app => ref.read(appControllerProvider.notifier);
  AppState get _state => ref.read(appControllerProvider);

  @override
  AssistantStage build() {
    _platform = ref.read(assistantPlatformProvider);
    _platform.listen(() {
      // Before the check that every return to the app begins.
      _app.hurryConnectionCheck();
      unawaited(_look());
    });
    _lifecycle = AppLifecycleListener(onPause: _forget);
    ref.onDispose(() {
      _lifecycle.dispose();
      _stopWaiting();
    });
    // The call that started the app.
    unawaited(_look());
    return AssistantStage.idle;
  }

  Future<void> _look() async {
    final age = await _platform.takeCall();
    if (age != null && ref.mounted) _called(age);
  }

  void _called(Duration age) {
    if (_state.isVoiceModeActive) {
      // Already there. Screens on top of it go, its own questions stay.
      _showHome();
      return;
    }
    if (state != AssistantStage.idle) return;

    _age = age;
    _onlineAfter = null;
    _sinceCall
      ..reset()
      ..start();
    _wanted = true;
    state = AssistantStage.waiting;
    ref
        .read(appNavigatorKeyProvider)
        .currentState
        ?.popUntil((route) => route.isFirst);

    _visible = Timer(_visibleAfter, () {
      if (state == AssistantStage.waiting) {
        state = AssistantStage.waitingVisibly;
      }
    });
    _limit = Timer(connectionWait, _connectionTookTooLong);
    _appState = ref.listen(appControllerProvider, _onAppState);
    unawaited(_checkConnection());
    // Read meanwhile; voice mode needs them.
    unawaited(ref.read(voicePreferencesProvider.notifier).ensureLoaded());
  }

  void _showHome() => ref
      .read(appNavigatorKeyProvider)
      .currentState
      ?.popUntil((route) => route.isFirst || route is! PageRoute);

  bool get _isWaiting =>
      state == AssistantStage.waiting ||
      state == AssistantStage.waitingVisibly;

  /// The user has to do something before the server can be reached.
  bool get _userIsAsked =>
      _state.pane == ActivePane.setup || _state.startFailed;

  Future<void> _checkConnection() async {
    if (_state.pane != ActivePane.connecting && !_userIsAsked) {
      // Android may have cut it without the app noticing. This also waits for
      // a check that is under way.
      _checking = true;
      await _app.checkAndReconnect();
      _checking = false;
    }
    if (ref.mounted && _isWaiting) _proceed();
  }

  void _onAppState(AppState? previous, AppState next) {
    // The chat being opened moves the panes, too.
    if (!_isWaiting || _opening) return;
    final from = previous?.pane;
    if (from != null &&
        from != next.pane &&
        from != ActivePane.connecting &&
        from != ActivePane.setup &&
        next.pane != ActivePane.setup) {
      // The user went somewhere else meanwhile.
      _forget();
      return;
    }
    _proceed();
  }

  void _proceed() {
    if (_checking || _opening) return;
    if (_app.isOnline) {
      // Not in the middle of a state change.
      scheduleMicrotask(_start);
    } else if (_state.connection == ConnectionStatus.error &&
        !_userIsAsked &&
        !_app.isReconnecting) {
      _giveUp();
    }
  }

  void _connectionTookTooLong() {
    if (!_isWaiting) return;
    if (_userIsAsked) {
      _limit = Timer(longestWait - connectionWait, _forget);
    } else {
      _giveUp();
    }
  }

  void _giveUp() {
    _forget();
    ref.read(appMessengerKeyProvider).currentState?.showSnackBar(
          const SnackBar(
            content: Text('Your Luna server can\'t be reached. Voice mode was '
                'not started.'),
          ),
        );
  }

  Future<void> _start() async {
    if (!ref.mounted || !_isWaiting || _opening || !_app.isOnline) return;
    _opening = true;
    _onlineAfter = _sinceCall.elapsedMilliseconds;
    try {
      final opened = await _openChat();
      // Left the app, or lost the server, in the meantime.
      if (!ref.mounted || !_isWaiting) return;
      if (!_app.isOnline) return _giveUp();
      if (!opened) _app.openUnsentChat();
    } finally {
      _opening = false;
    }
    _stopWaiting();
    _startReady = true;
    state = AssistantStage.starting;
    _limit = Timer(_screenWait, () {
      if (_startReady) _forget();
    });
  }

  /// Opens the last chat if that is what the user wants. False: a new one.
  Future<bool> _openChat() async {
    _notice = null;
    final notifier = ref.read(assistantPreferencesProvider.notifier);
    await notifier.ensureLoaded();
    if (!ref.mounted) return false;
    final preferences = ref.read(assistantPreferencesProvider);
    if (preferences.chat == AssistantChat.fresh) return false;
    switch (await _app.openLastChat(preferences.lastChatId)) {
      case LastChat.opened:
        return true;
      case LastChat.none:
        return false;
      case LastChat.failed:
        _notice = 'Your last chat could not be opened. This is a new one.';
        if (ref.mounted && _app.isOnline) {
          unawaited(notifier.rememberChat(null));
        }
        return false;
    }
  }

  /// Something to tell the user in voice mode, once.
  String? takeNotice() {
    final notice = _notice;
    _notice = null;
    return notice;
  }

  /// For the chat screen: true once per call, when it is to start voice mode.
  /// It reports back with [finished].
  bool takeStart() {
    if (!_startReady) return false;
    _startReady = false;
    _limit?.cancel();
    return true;
  }

  /// False when the user has left the app since the call.
  bool get isWanted => _wanted;

  /// Voice mode is on, or the user decided against it.
  void finished() {
    if (state == AssistantStage.starting) state = AssistantStage.idle;
  }

  /// The microphone is on. The times help to find delays.
  void listening() {
    if (!_sinceCall.isRunning) return;
    _sinceCall.stop();
    debugPrint('Assistant: ready ${_age.inMilliseconds + _sinceCall.elapsedMilliseconds}ms '
        'after the call (app ${_age.inMilliseconds}ms, connection '
        '${_onlineAfter}ms, voice mode '
        '${_sinceCall.elapsedMilliseconds - (_onlineAfter ?? 0)}ms)');
  }

  void _forget() {
    _stopWaiting();
    _wanted = false;
    _startReady = false;
    _sinceCall.stop();
    // While starting, the chat screen may show a question; it reports itself.
    if (_isWaiting) state = AssistantStage.idle;
  }

  void _stopWaiting() {
    _visible?.cancel();
    _limit?.cancel();
    _appState?.close();
    _appState = null;
  }
}

final assistantCallsProvider =
    NotifierProvider<AssistantCalls, AssistantStage>(AssistantCalls.new);

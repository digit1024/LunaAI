import 'dart:async';
import 'dart:convert';

import 'package:clock/clock.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../assistant/assistant_calls.dart' show appNavigatorKeyProvider;
import '../data/ws/ws_dto.dart';
import 'phone_access.dart';
import 'phone_platform.dart';
import 'phone_request.dart';

/// Carries out what the server asks this phone for, if the user allows it.
///
/// The settings are checked again here: they may have changed since the
/// message was sent, and the server is not trusted to stick to the offer.
class PhoneControl {
  PhoneControl(this._ref);

  final Ref _ref;

  /// Calls under way; completed when nobody waits for one any more.
  final _running = <String, Completer<void>>{};

  /// Always answers, except when the call was taken back.
  Future<ClientCommand?> handle(ClientToolCallEvent call) async {
    final cancelled = _running[call.callId] = Completer<void>();
    try {
      final content = switch (call.name) {
        'phone' => await _act(call.params, cancelled),
        'phone_read' => await _read(call.params),
        _ => throw PhoneException('Unknown tool "${call.name}".'),
      };
      if (cancelled.isCompleted) return null;
      return ClientCommand.clientToolResult(call.callId, content);
    } catch (e) {
      if (cancelled.isCompleted) return null;
      if (e is! PhoneException) debugPrint('Phone: ${e.runtimeType}');
      return ClientCommand.clientToolResult(
        call.callId,
        e is PhoneException ? e.message : 'This failed on the phone.',
        isError: true,
      );
    } finally {
      _running.remove(call.callId);
    }
  }

  void cancel(String callId) {
    final running = _running[callId];
    if (running != null && !running.isCompleted) running.complete();
  }

  void cancelAll() => _running.keys.toList().forEach(cancel);

  Future<String> _act(Object? params, Completer<void> cancelled) async {
    if (!_ref.read(phoneAccessProvider).actions) throw _turnedOff;
    final request = parsePhoneAction(params);
    final page = request.confirm;
    if (page != null && !await _agrees(page, cancelled.future)) {
      throw const PhoneException(
          'The user did not agree to open the page. Do not try again.');
    }
    if (cancelled.isCompleted) return '';
    final opened = await _ref.read(phonePlatformProvider).run(request);
    return opened == null ? request.done : 'Opened $opened.';
  }

  Future<String> _read(Object? params) async {
    final (source, arguments) = parsePhoneRead(params, clock.now());
    if (!_ref.read(phoneAccessProvider).sources.contains(source)) {
      throw _turnedOff;
    }
    return jsonEncode({
      source.name: await _ref.read(phonePlatformProvider).read(source, arguments),
    });
  }

  static const _turnedOff = PhoneException(
      'The user has not allowed this. They can in Luna under Settings > Phone '
      'control.');

  Future<bool> _agrees(Uri page, Future<void> cancelled) async {
    final navigator = _ref.read(appNavigatorKeyProvider).currentState;
    final visible = WidgetsBinding.instance.lifecycleState;
    if (navigator == null ||
        (visible != null && visible != AppLifecycleState.resumed)) {
      throw const PhoneException('Luna is not on the screen, so the user can\'t '
          'be asked. Ask them to open Luna and to say so again.');
    }
    final route = DialogRoute<bool>(
      context: navigator.context,
      barrierDismissible: false,
      builder: (context) => AlertDialog(
        title: Text('Open ${page.host}?'),
        scrollable: true,
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text('Luna wants to open this page:'),
            const SizedBox(height: 12),
            SelectableText(page.toString()),
          ],
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(false),
            child: const Text('Don\'t open'),
          ),
          FilledButton(
            onPressed: () => Navigator.of(context).pop(true),
            child: const Text('Open'),
          ),
        ],
      ),
    );
    final answer = navigator.push(route);
    final agreed = await Future.any<bool?>([
      answer,
      cancelled.then((_) => false),
    ]);
    if (route.isActive) navigator.removeRoute(route);
    return agreed ?? false;
  }
}

final phoneControlProvider = Provider<PhoneControl>(PhoneControl.new);

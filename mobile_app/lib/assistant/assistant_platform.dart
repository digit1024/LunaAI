import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../utils/platform_utils.dart';

/// Whether Luna is the phone's digital assistant.
enum AssistantRole {
  yes,
  no,

  /// This phone has no choice of an assistant.
  unavailable,

  /// It can't be told, before Android 10.
  unknown,
}

/// The Android side: AssistActivity.kt, AssistantRole.kt and MainActivity.kt.
class AssistantPlatform {
  const AssistantPlatform();

  static const _channel = MethodChannel('com.luna.mobile/assistant');

  /// [onCalled] runs when the visible app was called; [takeCall] has it then.
  void listen(void Function() onCalled) {
    if (!isAndroid) return;
    _channel.setMethodCallHandler((call) async {
      if (call.method == 'called') onCalled();
    });
  }

  /// The age of a call that nobody has taken yet, or null. Android gives it out
  /// once, and only to the visible app on an unlocked phone.
  Future<Duration?> takeCall() async {
    if (!isAndroid) return null;
    try {
      final age = await _channel.invokeMethod<int>('takeCall');
      return age == null ? null : Duration(milliseconds: age);
    } catch (e) {
      debugPrint('Assistant: no answer from Android: ${e.runtimeType}');
      return null;
    }
  }

  Future<AssistantRole> role() async {
    try {
      final name = await _channel.invokeMethod<String>('state');
      return AssistantRole.values.asNameMap()[name] ?? AssistantRole.unknown;
    } catch (_) {
      return AssistantRole.unknown;
    }
  }

  /// Opens the system screen where the assistant is chosen.
  Future<bool> openSettings() async {
    try {
      return await _channel.invokeMethod<bool>('openSettings') ?? false;
    } catch (_) {
      return false;
    }
  }
}

final assistantPlatformProvider =
    Provider<AssistantPlatform>((_) => const AssistantPlatform());

/// Whether apps can be the assistant of this device.
final hasPhoneAssistantProvider = Provider<bool>((_) => isAndroid);

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:permission_handler/permission_handler.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../utils/platform_utils.dart';

/// Permission questions asked by the app itself.
class AppPermissions {
  const AppPermissions();

  static const _askedKey = 'notifications_asked';

  /// Asks for the microphone if needed. Returns why it can't be used, or null.
  Future<String?> microphoneProblem() async {
    final status = await Permission.microphone.request();
    if (status.isGranted) return null;
    return status.isPermanentlyDenied
        ? 'Allow the microphone for Luna AI in Android settings, then retry.'
        : 'Voice mode needs the microphone.';
  }

  /// Opens the page of this app in the system settings.
  Future<void> openSettings() async => openAppSettings();

  /// Asks once whether notifications are fine (Android 13+ requires it).
  /// Returns true when the user has just agreed; nothing depends on it.
  Future<bool> askForNotifications() async {
    if (!isAndroid) return false;
    try {
      final prefs = await SharedPreferences.getInstance();
      if (prefs.getBool(_askedKey) ?? false) return false;
      await prefs.setBool(_askedKey, true);
      return (await Permission.notification.request()).isGranted;
    } catch (e) {
      debugPrint('Asking for notifications failed: $e');
      return false;
    }
  }
}

/// Overridable in tests.
final appPermissionsProvider =
    Provider<AppPermissions>((_) => const AppPermissions());

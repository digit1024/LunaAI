import 'dart:io';
import 'package:flutter/foundation.dart';
import 'package:flutter_local_notifications/flutter_local_notifications.dart';
import '../utils/platform_utils.dart';

class NotificationService {
  final FlutterLocalNotificationsPlugin _plugin =
      FlutterLocalNotificationsPlugin();
  bool _initialized = false;

  Future<void> init() async {
    if (_initialized) return;
    
    // Initialize based on platform
    if (Platform.isAndroid) {
      const androidSettings =
          AndroidInitializationSettings('@mipmap/ic_launcher');
      const initializationSettings = InitializationSettings(
        android: androidSettings,
      );
      await _plugin.initialize(initializationSettings);
      _initialized = true;
    } else if (Platform.isIOS) {
      // iOS initialization if needed
      const initializationSettings = InitializationSettings(
        iOS: DarwinInitializationSettings(),
      );
      await _plugin.initialize(initializationSettings);
      _initialized = true;
    } else if (isDesktop) {
      // Desktop: Try to initialize, but handle gracefully if not supported
      try {
        const initializationSettings = InitializationSettings();
        await _plugin.initialize(initializationSettings);
        _initialized = true;
      } catch (e) {
        debugPrint('Notifications not available on desktop: $e');
        _initialized = false;
      }
    } else {
      // Web or other platforms: Notifications not supported
      debugPrint('Notifications not available on this platform');
      _initialized = false;
    }
  }

  Future<void> showResponseNotification({
    required String title,
    required String body,
  }) async {
    if (!_initialized) {
      await init();
    }
    
    // Don't show notification if initialization failed (e.g., on desktop without support)
    if (!_initialized) {
      debugPrint('Cannot show notification: service not initialized');
      return;
    }
    
    // Platform-specific notification details
    NotificationDetails notificationDetails;
    if (Platform.isAndroid) {
      const androidDetails = AndroidNotificationDetails(
        'luna_responses',
        'Luna responses',
        channelDescription: 'Notifications when Luna finishes a response.',
        importance: Importance.defaultImportance,
        priority: Priority.defaultPriority,
      );
      notificationDetails = NotificationDetails(android: androidDetails);
    } else if (Platform.isIOS) {
      const iosDetails = DarwinNotificationDetails();
      notificationDetails = NotificationDetails(iOS: iosDetails);
    } else {
      // Desktop: Use default settings
      notificationDetails = const NotificationDetails();
    }
    
    try {
      await _plugin.show(
        DateTime.now().millisecondsSinceEpoch ~/ 1000,
        title,
        body,
        notificationDetails,
      );
    } catch (e) {
      debugPrint('Failed to show notification: $e');
    }
  }

  /// "Reconnect `server`" when an MCP sign-in expired in the background.
  Future<void> showMcpReconnectNotification(String serverLabel) => _showMcp(
        serverLabel,
        'Reconnect $serverLabel',
        'Your $serverLabel session expired. Open Luna to sign in again.',
      );

  /// A chat turn is waiting for sign-in to an MCP server.
  Future<void> showMcpAccessNotification(String serverLabel) => _showMcp(
        serverLabel,
        'Luna needs access to $serverLabel',
        'Open Luna to authorize $serverLabel and continue.',
      );

  Future<void> _showMcp(String serverLabel, String title, String body) async {
    if (!_initialized) {
      await init();
    }
    if (!_initialized) return;

    NotificationDetails notificationDetails;
    if (Platform.isAndroid) {
      const androidDetails = AndroidNotificationDetails(
        'luna_mcp',
        'MCP servers',
        channelDescription: 'Sign-in reminders for MCP servers.',
        importance: Importance.defaultImportance,
        priority: Priority.defaultPriority,
      );
      notificationDetails = NotificationDetails(android: androidDetails);
    } else if (Platform.isIOS) {
      notificationDetails =
          const NotificationDetails(iOS: DarwinNotificationDetails());
    } else {
      notificationDetails = const NotificationDetails();
    }

    try {
      await _plugin.show(
        // Stable per server, so repeated expiries replace each other.
        'mcp:$serverLabel'.hashCode & 0x7fffffff,
        title,
        body,
        notificationDetails,
      );
    } catch (e) {
      debugPrint('Failed to show notification: $e');
    }
  }
}











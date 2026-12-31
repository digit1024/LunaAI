import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'phone_request.dart';

/// The Android side: PhoneChannel.kt, PhoneActions.kt and PhoneData.kt.
class PhonePlatform {
  const PhonePlatform();

  static const _channel = MethodChannel('com.luna.mobile/phone');

  /// Hands [request] to the app in charge. Returns the name of an opened app.
  Future<String?> run(PhoneRequest request) =>
      _call<String>(request.method, request.arguments);

  Future<Object?> read(PhoneSource source, Map<String, Object?> arguments) =>
      _call<Object>('read', {'source': source.name, ...arguments});

  Future<bool> isAllowed(PhoneSource source) async {
    try {
      return await _call<bool>('is_allowed', {'source': source.name}) ?? false;
    } on PhoneException {
      return false;
    }
  }

  /// Asks for access. For notifications this only opens the system screen where
  /// the user decides; false until they did.
  Future<bool> ask(PhoneSource source) async {
    try {
      return await _call<bool>('ask', {'source': source.name}) ?? false;
    } on PhoneException {
      return false;
    }
  }

  Future<T?> _call<T>(String method, Map<String, Object?> arguments) async {
    try {
      return await _channel.invokeMethod<T>(method, arguments);
    } on PlatformException catch (e) {
      throw PhoneException(e.message ?? 'Android refused it.');
    } on MissingPluginException {
      throw const PhoneException('This device can\'t do that.');
    }
  }
}

final phonePlatformProvider =
    Provider<PhonePlatform>((_) => const PhonePlatform());

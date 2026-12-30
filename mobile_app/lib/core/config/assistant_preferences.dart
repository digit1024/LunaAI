import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// Which chat a call for the phone's assistant opens.
enum AssistantChat { fresh, last }

class AssistantPreferences {
  const AssistantPreferences({this.chat = AssistantChat.fresh, this.lastChatId});

  final AssistantChat chat;

  /// The chat that the user last opened or wrote in on this phone, if known.
  /// Only the id is kept.
  final String? lastChatId;
}

class AssistantPreferencesNotifier extends Notifier<AssistantPreferences> {
  static const _chatKey = 'assistant_chat';
  static const _lastChatKey = 'assistant_last_chat';

  late final Future<void> _loaded;

  /// Changed before the stored value was read: that one is out of date.
  bool _lastChatKnown = false;

  @override
  AssistantPreferences build() {
    _loaded = _load();
    return const AssistantPreferences();
  }

  Future<void> ensureLoaded() => _loaded;

  Future<void> _load() async {
    final prefs = await SharedPreferences.getInstance();
    if (!ref.mounted) return;
    state = AssistantPreferences(
      chat: AssistantChat.values.asNameMap()[prefs.getString(_chatKey)] ??
          AssistantChat.fresh,
      lastChatId:
          _lastChatKnown ? state.lastChatId : prefs.getString(_lastChatKey),
    );
  }

  Future<void> setChat(AssistantChat chat) async {
    await _loaded;
    state = AssistantPreferences(chat: chat, lastChatId: state.lastChatId);
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(_chatKey, chat.name);
  }

  /// The user opened chat [id] or wrote in it. Null: there is none any more,
  /// e.g. because another server is used now.
  Future<void> rememberChat(String? id) async {
    _lastChatKnown = true;
    if (state.lastChatId == id && id != null) return;
    state = AssistantPreferences(chat: state.chat, lastChatId: id);
    final prefs = await SharedPreferences.getInstance();
    if (id == null) {
      await prefs.remove(_lastChatKey);
    } else {
      await prefs.setString(_lastChatKey, id);
    }
  }
}

final assistantPreferencesProvider =
    NotifierProvider<AssistantPreferencesNotifier, AssistantPreferences>(
        AssistantPreferencesNotifier.new);

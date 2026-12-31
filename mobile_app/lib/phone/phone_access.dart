import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'phone_request.dart';

/// What the user lets Luna do on this phone. Nothing, unless they say so.
class PhoneAccess {
  const PhoneAccess({this.actions = false, this.sources = const {}});

  final bool actions;
  final Set<PhoneSource> sources;

  /// Sent with every message, so that the server gives the model these tools
  /// for the answer. Null: none.
  Map<String, dynamic>? get offer => !actions && sources.isEmpty
      ? null
      : {
          if (actions) 'actions': phoneActions,
          if (sources.isNotEmpty) 'read': [for (final s in sources) s.name],
        };
}

class PhoneAccessNotifier extends Notifier<PhoneAccess> {
  static const _actionsKey = 'phone_actions';
  static const _sourcesKey = 'phone_sources';

  late final Future<void> _loaded;

  /// Changed before the stored value was read: that one is out of date.
  bool _changed = false;

  @override
  PhoneAccess build() {
    _loaded = _load();
    return const PhoneAccess();
  }

  Future<void> ensureLoaded() => _loaded;

  Future<void> _load() async {
    try {
      final prefs = await SharedPreferences.getInstance();
      if (!ref.mounted || _changed) return;
      final names = prefs.getStringList(_sourcesKey) ?? const [];
      state = PhoneAccess(
        actions: prefs.getBool(_actionsKey) ?? false,
        sources: {
          for (final s in PhoneSource.values)
            if (names.contains(s.name)) s,
        },
      );
    } catch (e) {
      debugPrint('Phone access could not be read: ${e.runtimeType}');
    }
  }

  Future<void> setActions(bool on) =>
      _set(PhoneAccess(actions: on, sources: state.sources));

  Future<void> setSource(PhoneSource source, bool on) => _set(PhoneAccess(
        actions: state.actions,
        sources: on
            ? {...state.sources, source}
            : ({...state.sources}..remove(source)),
      ));

  /// The user agreed to it for the server used so far, not for another one.
  Future<void> forget() => _set(const PhoneAccess());

  Future<void> _set(PhoneAccess access) async {
    _changed = true;
    state = access;
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_actionsKey, access.actions);
    await prefs.setStringList(
        _sourcesKey, [for (final s in access.sources) s.name]);
  }
}

final phoneAccessProvider =
    NotifierProvider<PhoneAccessNotifier, PhoneAccess>(PhoneAccessNotifier.new);

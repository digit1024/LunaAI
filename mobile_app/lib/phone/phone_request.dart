/// What the model wants the phone to do, checked before anything happens.
///
/// The values come from a language model, which may follow text it read
/// somewhere. So only what is listed here gets through.
library;

/// Data that Luna may read, each allowed by the user separately.
enum PhoneSource { contacts, calendar, notifications, location }

/// Not done; [message] tells the model why, so that it can correct itself.
class PhoneException implements Exception {
  const PhoneException(this.message);

  final String message;

  @override
  String toString() => message;
}

/// A checked request for the Android side.
class PhoneRequest {
  const PhoneRequest(this.method, this.arguments, this.done, {this.confirm});

  /// Method of the channel, and what it gets.
  final String method;
  final Map<String, Object?> arguments;

  /// What the model is told afterwards. Only what is really known: Android does
  /// not say whether the other app did it.
  final String done;

  /// A page to open only after the user agreed: its address can carry away
  /// what Luna knows.
  final Uri? confirm;
}

/// Names sent to the server; it knows the explanations.
const phoneActions = ['alarm', 'timer', 'event', 'open_app', 'open_uri'];

PhoneRequest parsePhoneAction(Object? params) {
  final map = params is Map ? params : const <Object?, Object?>{};
  final action = map['action'];
  final value = _text(map['value']);
  final label = _text(map['label']);
  if (value == null) throw const PhoneException('"value" is missing.');
  final named = {if (label != null) 'label': _short(label)};
  return switch (action) {
    'alarm' => _alarm(value, named),
    'timer' => _timer(value, named),
    'event' => _event(value, named),
    'open_app' => PhoneRequest(
        'open_app', {'name': _short(value)}, 'Opened the app.'),
    'open_uri' => _uri(value),
    _ => throw PhoneException('Unknown action "$action".'),
  };
}

PhoneRequest _alarm(String value, Map<String, Object?> named) {
  final match = RegExp(r'^(\d{1,2}):(\d{2})$').firstMatch(value);
  final hour = int.parse(match?[1] ?? '99');
  final minute = int.parse(match?[2] ?? '99');
  if (hour > 23 || minute > 59) {
    throw const PhoneException('An alarm needs a time like "07:30" (24 h).');
  }
  return PhoneRequest(
    'alarm',
    {'hour': hour, 'minute': minute, ...named},
    'Passed to the clock app: an alarm at $value, for the next time it is '
        'that late.',
  );
}

PhoneRequest _timer(String value, Map<String, Object?> named) {
  final match = RegExp(r'^(?:(\d{1,4})h)?(?:(\d{1,5})m(?:in)?)?(?:(\d{1,6})s)?$')
      .firstMatch(value.toLowerCase().replaceAll(' ', ''));
  int part(int group) => int.parse(match?[group] ?? '0');
  final seconds = part(1) * 3600 + part(2) * 60 + part(3);
  if (seconds < 1 || seconds > 86400) {
    throw const PhoneException(
        'A timer needs a length like "10m", "1h30m" or "45s", at most 24 h.');
  }
  return PhoneRequest('timer', {'seconds': seconds, ...named},
      'Passed to the clock app: a timer of $value.');
}

PhoneRequest _event(String value, Map<String, Object?> named) {
  const problem = PhoneException('An event needs a start like '
      '"2027-01-15T15:00", optionally followed by "/" and the end.');
  final parts = value.split('/');
  if (parts.length > 2) throw problem;
  DateTime time(String text) {
    final trimmed = text.trim();
    final match =
        RegExp(r'^\d{4}-(\d{2})-(\d{2})[T ]\d{2}:\d{2}').firstMatch(trimmed);
    final parsed = DateTime.tryParse(trimmed);
    if (match == null || parsed == null) throw problem;
    // Dart makes 3 March of 31 February.
    if (!parsed.isUtc && parsed.day != int.parse(match[2]!)) throw problem;
    return parsed;
  }

  final begin = time(parts.first);
  final end =
      parts.length == 2 ? time(parts[1]) : begin.add(const Duration(hours: 1));
  if (!end.isAfter(begin)) {
    throw const PhoneException('The event ends before it starts.');
  }
  return PhoneRequest(
    'event',
    {
      'begin': begin.millisecondsSinceEpoch,
      'end': end.millisecondsSinceEpoch,
      ...named,
    },
    'The new entry is open in the calendar app. It is not saved until the '
        'user does that.',
  );
}

PhoneRequest _uri(String value) {
  final Uri uri;
  final Map<String, String> query;
  final String path;
  try {
    uri = Uri.parse(value);
    query = uri.queryParameters;
    path = Uri.decodeComponent(uri.path);
  } catch (_) {
    throw const PhoneException('This is not a valid link.');
  }

  PhoneRequest open(String done, {Uri? confirm, String? body}) => PhoneRequest(
        'open_uri',
        {'uri': uri.toString(), if (body != null) 'body': body},
        done,
        confirm: confirm,
      );
  // Signs such as * and # can change settings of the phone when dialled.
  void checkNumber() {
    if (!RegExp(r'^\+?[\d\s().\-]{2,30}$').hasMatch(path) || uri.hasFragment) {
      throw const PhoneException('This is not a plain phone number.');
    }
  }

  void checkQuery(Set<String> allowed) {
    final other =
        query.keys.where((key) => !allowed.contains(key.toLowerCase()));
    if (other.isNotEmpty) {
      throw PhoneException('"${other.first}" is not possible in this link.');
    }
  }

  switch (uri.scheme) {
    case 'geo':
      return open('The map app is open.');
    case 'google.navigation':
      return open('Navigation is open.');
    case 'tel':
      checkNumber();
      checkQuery(const {});
      return open('The dialler shows the number. The user starts the call.');
    case 'sms':
      checkNumber();
      checkQuery(const {'body'});
      return open('A draft is open. It is not sent until the user does that.',
          body: query['body']);
    case 'mailto':
      // Some mail apps attach files named in the link.
      checkQuery(const {'to', 'cc', 'bcc', 'subject', 'body'});
      return open('A draft is open. It is not sent until the user does that.');
    case 'https':
      if (uri.host.isEmpty || uri.userInfo.isNotEmpty) {
        throw const PhoneException('This is not a valid web address.');
      }
      return open('The page is open.', confirm: uri);
    default:
      throw const PhoneException('Only these links are possible: geo:, '
          'google.navigation:, tel:, sms:, mailto: and https:.');
  }
}

/// The source to read and the arguments for the Android side.
(PhoneSource, Map<String, Object?>) parsePhoneRead(
    Object? params, DateTime today) {
  final map = params is Map ? params : const <Object?, Object?>{};
  final source = PhoneSource.values.asNameMap()[map['source']];
  switch (source) {
    case null:
      throw PhoneException('Unknown source "${map['source']}".');
    case PhoneSource.notifications || PhoneSource.location:
      return (source, const {});
    case PhoneSource.contacts:
      final query = _text(map['query']);
      // Not a way to read the whole address book.
      if (query == null || query.length < 2) {
        throw const PhoneException(
            '"query" needs at least two letters of a name.');
      }
      return (source, {'query': _short(query)});
    case PhoneSource.calendar:
      final from = _text(map['from']) ?? _day(today);
      final parsed = DateTime.tryParse(from);
      if (parsed == null || _day(parsed) != from) {
        throw const PhoneException('"from" needs a day like "2027-01-15".');
      }
      final days = map['days'] ?? 1;
      if (days is! num || days < 1 || days > 31) {
        throw const PhoneException('"days" can be 1 to 31.');
      }
      return (source, {'from': from, 'days': days.toInt()});
  }
}

String _day(DateTime time) => '${time.year.toString().padLeft(4, '0')}-'
    '${time.month.toString().padLeft(2, '0')}-'
    '${time.day.toString().padLeft(2, '0')}';

String? _text(Object? value) {
  final text = value is String ? value.trim() : '';
  return text.isEmpty ? null : text;
}

String _short(String text) =>
    text.length <= 200 ? text : text.substring(0, 200);

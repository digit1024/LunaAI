import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/phone/phone_request.dart';

void main() {
  PhoneRequest action(String action, String value, [String? label]) =>
      parsePhoneAction({
        'action': action,
        'value': value,
        if (label != null) 'label': label,
      });
  final refused = throwsA(isA<PhoneException>());

  test('alarm', () {
    expect(action('alarm', '7:05', 'Up').arguments,
        {'hour': 7, 'minute': 5, 'label': 'Up'});
    for (final bad in ['24:00', '7:60', '7', '7:30 pm', 'tomorrow']) {
      expect(() => action('alarm', bad), refused, reason: bad);
    }
  });

  test('timer', () {
    int seconds(String v) => action('timer', v).arguments['seconds']! as int;
    expect(seconds('10m'), 600);
    expect(seconds('1h 30min'), 5400);
    expect(seconds('45s'), 45);
    for (final bad in ['', '10', '0m', '25h', '-5m', '99999m']) {
      expect(() => action('timer', bad), refused, reason: bad);
    }
  });

  test('event', () {
    final one = action('event', '2027-01-15T15:00', 'Dentist').arguments;
    expect(one['begin'], DateTime(2027, 1, 15, 15).millisecondsSinceEpoch);
    expect(one['end'], DateTime(2027, 1, 15, 16).millisecondsSinceEpoch);
    expect(one['label'], 'Dentist');
    final two = action('event', '2027-01-15T15:00/2027-01-16T01:30').arguments;
    expect(two['end'], DateTime(2027, 1, 16, 1, 30).millisecondsSinceEpoch);
    for (final bad in [
      '2027-01-15',
      '2027-02-31T10:00',
      '2027-01-15T15:00/2027-01-15T14:00',
      'a/b/c',
    ]) {
      expect(() => action('event', bad), refused, reason: bad);
    }
  });

  test('links that open without a question', () {
    expect(action('open_uri', 'geo:0,0?q=Wawel, Kraków').arguments['uri'],
        'geo:0,0?q=Wawel,%20Krak%C3%B3w');
    for (final uri in [
      'google.navigation:q=Wawel',
      'tel:+48 123-456-789',
      'mailto:a@example.org?subject=Hi&body=There',
    ]) {
      expect(action('open_uri', uri).confirm, isNull, reason: uri);
    }
    final sms = action('open_uri', 'sms:+48123456789?body=On%20my%20way');
    expect(sms.arguments['body'], 'On my way');
  });

  test('a web page needs a yes', () {
    expect(action('open_uri', 'https://example.org/a').confirm?.host,
        'example.org');
  });

  test('other links are refused', () {
    for (final bad in [
      'tel:*21*123456789#',
      'tel:%2A%2306%23',
      'tel:123#',
      'sms:123?attach=/x',
      'mailto:a@example.org?attach=/sdcard/x',
      'http://example.org',
      'https://bank.example@evil.example/',
      'https:///x',
      'intent://x#Intent;end',
      'content://contacts',
      'file:///sdcard/x',
      'luna://oauth/callback',
      'javascript:alert(1)',
      'example.org',
      'tel:%ZZ',
    ]) {
      expect(() => action('open_uri', bad), refused, reason: bad);
    }
  });

  test('nonsense is refused with a reason', () {
    expect(() => parsePhoneAction(null), refused);
    expect(() => parsePhoneAction({'action': 'alarm', 'value': 730}), refused);
    expect(() => action('format', 'x'), refused);
  });

  test('reading', () {
    final today = DateTime(2026, 12, 31, 23, 50);
    expect(parsePhoneRead({'source': 'calendar'}, today),
        isA<(PhoneSource, Map<String, Object?>)>()
            .having((r) => r.$2, 'arguments', {'from': '2026-12-31', 'days': 1}));
    expect(
        parsePhoneRead(
            {'source': 'calendar', 'from': '2027-01-04', 'days': 7}, today).$2,
        {'from': '2027-01-04', 'days': 7});
    expect(parsePhoneRead({'source': 'location', 'query': 'x'}, today),
        isA<(PhoneSource, Map<String, Object?>)>()
            .having((r) => r.$1, 'source', PhoneSource.location)
            .having((r) => r.$2, 'arguments', isEmpty));
    for (final bad in [
      {'source': 'photos'},
      {'source': 'contacts'},
      {'source': 'contacts', 'query': 'a'},
      {'source': 'calendar', 'from': '2027-02-31'},
      {'source': 'calendar', 'days': 365},
      {'source': 'calendar', 'days': '7'},
    ]) {
      expect(() => parsePhoneRead(bad, today), refused, reason: '$bad');
    }
  });
}

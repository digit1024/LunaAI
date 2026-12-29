import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/pairing/pairing_code.dart';
import 'package:luna_mobile/pairing/punycode.dart';
import 'package:luna_mobile/pairing/qr_decoder.dart';
import 'package:zxing2/qrcode.dart';

const good = 'luna://pair?v=1&host=luna.example.com&port=8443&tls=1'
    '&key=s3cret%2Bkey%2F1';

/// A camera picture of a QR code, wider than high, with padded rows.
LumaFrame picture(String text, {bool inverted = false, int scale = 6}) {
  final matrix = Encoder.encode(text, ErrorCorrectionLevel.m).matrix!;
  const margin = 40, side = 24;
  final size = matrix.width * scale + 2 * margin;
  final width = size + 2 * side, stride = width + 13;
  final dark = inverted ? 215 : 35, light = inverted ? 35 : 215;
  final bytes = Uint8List(stride * size)..fillRange(0, stride * size, light);
  for (var y = 0; y < matrix.height * scale; y++) {
    for (var x = 0; x < matrix.width * scale; x++) {
      if (matrix.get(x ~/ scale, y ~/ scale) == 1) {
        bytes[(y + margin) * stride + side + margin + x] = dark;
      }
    }
  }
  return LumaFrame(
      bytes: bytes, width: width, height: size, rowStride: stride);
}

void main() {
  String problem(String text) {
    try {
      PairingCode.parse(text);
    } on PairingException catch (e) {
      return e.message;
    }
    return 'accepted';
  }

  String host(String value) =>
      PairingCode.parse('luna://pair?v=1&key=k&host=$value').host;

  test('reads a complete code', () {
    final code = PairingCode.parse('  $good\n');
    expect((code.host, code.port, code.tls, code.apiKey),
        ('luna.example.com', 8443, true, 's3cret+key/1'));
    expect(code.needsWarning, isFalse);
    expect(code.toConfig().problem, isNull);
    expect(code.toConfig().allowUnencrypted, isFalse);
  });

  test('port and encryption have defaults, the order is free', () {
    final code = PairingCode.parse('luna://pair?key=k&new=1&host=a.example&v=1');
    expect((code.port, code.tls), (443, true));
  });

  test('characters in the key', () {
    String key(String encoded) =>
        PairingCode.parse('luna://pair?v=1&host=a&key=$encoded').apiKey;
    expect(key('a+b'), 'a+b', reason: 'a plus sign is no space');
    expect(key('a%26b%3Dc%25%23%3F'), 'a&b=c%#?');
    expect(key('za%C5%BC%C3%B3%C5%82%C4%87'), 'zażółć');
    expect(key('a=b=='), 'a=b==');
    for (final bad in ['', 'a%20b', 'a%0Ab', 'a%00', 'k' * 513]) {
      expect(problem('luna://pair?v=1&host=a&key=$bad'), contains('API key'));
    }
  });

  test('without encryption a warning is needed, except on the device', () {
    PairingCode plain(String host) =>
        PairingCode.parse('luna://pair?v=1&host=$host&key=k&tls=0');
    expect(plain('192.168.1.5').needsWarning, isTrue);
    expect(plain('192.168.1.5').toConfig().allowUnencrypted, isTrue);
    expect(plain('127.0.0.1').needsWarning, isFalse);
    expect(plain('127.0.0.1').toConfig().allowUnencrypted, isFalse);
  });

  test('addresses', () {
    expect(host('Luna.Example'), 'luna.example');
    expect(host('192.168.1.5'), '192.168.1.5');
    expect(host('fe80%3A%3A1'), 'fe80::1');
    expect(host('::1'), '::1');
    expect(host('za%C5%BC%C3%B3%C5%82%C4%87.example'),
        'xn--za-6ja4f8n1l.example');
    expect(host('xn--mnchen-3ya.example'), 'xn--mnchen-3ya.example');
    for (final bad in [
      '',
      'https%3A%2F%2Fa.example',
      'user%40a.example',
      'a.example%2Fpath',
      'a.example%3A8080',
      '%5Bfe80%3A%3A1%5D',
      'a%20b',
      'a..b',
      '-a.example',
      '999.1.1.1',
      '1.2.3',
      'a%3Fb',
      'a%23b',
      'a%E2%80%8Bb.example', // zero width space
      '${'a' * 64}.example',
      '${'a.' * 130}example',
    ]) {
      expect(problem('luna://pair?v=1&key=k&host=$bad'), contains('address'),
          reason: bad);
    }
  });

  test('punycode', () {
    expect(hostToAscii('münchen'), 'xn--mnchen-3ya');
    expect(hostToAscii('例え'), 'xn--r8jz45g');
    expect(hostToAscii('łódź'), 'xn--d-uga0v4h');
  });

  test('codes that can not be used', () {
    for (final foreign in [
      'https://example.com',
      'WIFI:S:home;P:secret;;',
      'luna://oauth/callback?code=1',
      'luna://pairing?v=1',
      '',
    ]) {
      expect(problem(foreign), contains('not a pairing code'));
    }
    for (final damaged in [
      'luna://pair',
      'luna://pair?host=a&key=k',
      '$good&key=other',
      '$good&x',
      '$good&n=%ZZ',
      '$good&n=%FF',
      'luna://pair?v=1&host=a&key=k&tls=yes',
      '$good&n=${'x' * 2048}',
    ]) {
      expect(problem(damaged), contains('damaged'), reason: damaged);
    }
    for (final version in ['2', '10', '']) {
      expect(problem('luna://pair?v=$version&foo=bar'),
          contains('Please update the app'));
    }
    for (final port in ['0', '65536', '-1', 'abc', '999999', '']) {
      expect(problem('luna://pair?v=1&host=a&key=k&port=$port'),
          contains('port'));
    }
  });

  test('nothing that can reach a log holds the key', () {
    expect(PairingCode.parse(good).toString(), isNot(contains('s3cret')));
    expect(problem('$good&key=s3cret'), isNot(contains('s3cret')));
  });

  test('finds the code in a camera picture', () {
    expect(decodeQr(picture(good)), good);
    expect(decodeQr(picture(good, inverted: true)), good);
    expect(decodeQr(picture(good, scale: 3)), good);
    expect(
      decodeQr(LumaFrame(
          bytes: Uint8List(640 * 480), width: 640, height: 480, rowStride: 640)),
      isNull,
    );
  });
}

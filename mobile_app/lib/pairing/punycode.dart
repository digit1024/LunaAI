/// The ASCII form of a DNS name (`zażółć.pl` → `xn--za-6ja4f8n1l.pl`), or null
/// when it has none. Names must be composed (NFC), as they are when typed.
String? hostToAscii(String host) {
  final labels = <String>[];
  // The full stops that IDNA treats like a dot.
  for (final label
      in host.toLowerCase().split(RegExp('[.\u3002\uff0e\uff61]'))) {
    if (label.runes.every((c) => c < 0x80)) {
      labels.add(label);
      continue;
    }
    // Only letters, digits, marks and hyphens: no symbols or invisible signs.
    if (!RegExp(r'^[\p{L}\p{N}\p{M}-]+$', unicode: true).hasMatch(label)) {
      return null;
    }
    labels.add('xn--${_encode(label.runes.toList())}');
  }
  return labels.join('.');
}

/// RFC 3492.
String _encode(List<int> input) {
  const base = 36, tMin = 1, tMax = 26, skew = 38, damp = 700;
  String digit(int d) => String.fromCharCode(d < 26 ? 0x61 + d : 0x30 + d - 26);

  final out = StringBuffer();
  final basic = input.where((c) => c < 0x80).toList();
  out.write(String.fromCharCodes(basic));
  if (basic.isNotEmpty) out.write('-');

  var n = 0x80, delta = 0, bias = 72, handled = basic.length;
  while (handled < input.length) {
    final next = input.where((c) => c >= n).reduce((a, b) => a < b ? a : b);
    delta += (next - n) * (handled + 1);
    n = next;
    for (final c in input) {
      if (c < n) delta++;
      if (c != n) continue;
      var q = delta;
      for (var k = base;; k += base) {
        final t = (k - bias).clamp(tMin, tMax);
        if (q < t) break;
        out.write(digit(t + (q - t) % (base - t)));
        q = (q - t) ~/ (base - t);
      }
      out.write(digit(q));

      delta = handled == basic.length ? delta ~/ damp : delta ~/ 2;
      delta += delta ~/ (handled + 1);
      var k = 0;
      while (delta > ((base - tMin) * tMax) ~/ 2) {
        delta ~/= base - tMin;
        k += base;
      }
      bias = k + (base - tMin + 1) * delta ~/ (delta + skew);
      delta = 0;
      handled++;
    }
    delta++;
    n++;
  }
  return out.toString();
}

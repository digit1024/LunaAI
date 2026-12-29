import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/core/theme/splash_resources.dart';
import 'package:luna_mobile/ui/widgets/moon_shapes.dart';

const _res = 'android/app/src/main/res';

/// After changing a palette, write the Android copies with
/// `UPDATE_SPLASH=1 flutter test test/core/splash_resources_test.dart`.
void main() {
  test('the Android splash has the colours of the app', () {
    splashResources().forEach((path, expected) {
      final file = File('$_res/$path');
      if (Platform.environment['UPDATE_SPLASH'] == '1') {
        file.writeAsStringSync(expected);
      }
      expect(file.readAsStringSync(), expected, reason: path);
    });
  });

  test('the Android splash has the moon of the app, in the same size', () {
    final xml = File('$_res/drawable/splash_moon.xml').readAsStringSync();
    double number(String name) => double.parse(
        RegExp('android:$name="([\\d.-]+)(dp)?"').firstMatch(xml)!.group(1)!);
    final scale = number('scaleX');
    expect(number('width'), 288);
    expect(scale * moonWidth, closeTo(kSplashMoonSize, 0.01));
    expect(number('translateX') + moonCenter.dx * scale, closeTo(144, 0.01));
    expect(number('translateY') + moonCenter.dy * scale, closeTo(144, 0.01));
    for (final color in [moonDark, moonLight, moonCyan]) {
      final hex = color.toARGB32().toRadixString(16).substring(2);
      expect(xml.toLowerCase(), contains('#$hex'));
    }
    // Inside the circle that Android 12 leaves of the icon.
    for (final outline in moonBody.computeMetrics()) {
      for (var at = 0.0; at < outline.length; at += 20) {
        final point = outline.getTangentForOffset(at)!.position;
        expect((point - moonCenter).distance * scale, lessThan(96));
      }
    }
  });
}

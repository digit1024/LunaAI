import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/ui/widgets/full_screen_layer.dart';

void main() {
  const layerKey = Key('layer');
  const contentKey = Key('content');

  /// Mirrors the app: a SafeArea around a column with bars above and below.
  Widget app({required bool active, VoidCallback? onBarTap}) => MaterialApp(
        home: Scaffold(
          body: SafeArea(
            child: FullScreenLayer(
              layer: active
                  ? const ColoredBox(
                      key: layerKey,
                      color: Colors.black,
                      child: SafeArea(child: SizedBox.expand(key: contentKey)),
                    )
                  : null,
              child: Column(
                children: [
                  TextButton(onPressed: onBarTap, child: const Text('bar')),
                  const Expanded(child: SizedBox()),
                ],
              ),
            ),
          ),
        ),
      );

  testWidgets('covers the whole window but keeps real insets', (tester) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(400, 800);
    tester.view.padding = const FakeViewPadding(top: 40, bottom: 20);
    addTearDown(tester.view.reset);

    await tester.pumpWidget(app(active: true));
    expect(tester.getRect(find.byKey(layerKey)),
        const Rect.fromLTWH(0, 0, 400, 800));
    expect(tester.getRect(find.byKey(contentKey)),
        const Rect.fromLTRB(0, 40, 400, 780));
  });

  testWidgets('appears, disappears and does not block touches when absent',
      (tester) async {
    var taps = 0;
    await tester.pumpWidget(app(active: false, onBarTap: () => taps++));
    expect(find.byKey(layerKey), findsNothing);
    await tester.tap(find.text('bar'));
    expect(taps, 1);

    await tester.pumpWidget(app(active: true, onBarTap: () => taps++));
    expect(find.byKey(layerKey), findsOneWidget);

    await tester.pumpWidget(app(active: false, onBarTap: () => taps++));
    expect(find.byKey(layerKey), findsNothing);
    await tester.tap(find.text('bar'));
    expect(taps, 2);
  });
}

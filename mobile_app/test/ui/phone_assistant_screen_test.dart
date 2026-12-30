import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/assistant/assistant_platform.dart';
import 'package:luna_mobile/core/config/assistant_preferences.dart';
import 'package:luna_mobile/ui/screens/phone_assistant_screen.dart';
import 'package:shared_preferences/shared_preferences.dart';

class _Android extends AssistantPlatform {
  AssistantRole current = AssistantRole.no;
  bool hasSettings = true;
  int opened = 0;

  @override
  Future<AssistantRole> role() async => current;

  @override
  Future<bool> openSettings() async {
    opened++;
    return hasSettings;
  }
}

void main() {
  late _Android android;

  Future<void> pump(WidgetTester tester) async {
    await tester.pumpWidget(ProviderScope(
      overrides: [assistantPlatformProvider.overrideWithValue(android)],
      child: const MaterialApp(home: PhoneAssistantScreen()),
    ));
    await tester.pumpAndSettle();
  }

  setUp(() {
    android = _Android();
    SharedPreferences.setMockInitialValues({});
  });

  testWidgets('shows the state again after a visit to the settings',
      (tester) async {
    await pump(tester);
    expect(find.textContaining('Another app, or none'), findsOneWidget);
    expect(find.textContaining('Samsung'), findsOneWidget);
    await tester.tap(find.text('Choose in Android settings'));
    expect(android.opened, 1);

    android.current = AssistantRole.yes;
    for (final state in [
      AppLifecycleState.inactive,
      AppLifecycleState.hidden,
      AppLifecycleState.paused,
      AppLifecycleState.hidden,
      AppLifecycleState.inactive,
      AppLifecycleState.resumed,
    ]) {
      tester.binding.handleAppLifecycleStateChanged(state);
    }
    await tester.pumpAndSettle();
    expect(find.text('Luna is your phone assistant'), findsOneWidget);
    expect(find.text('Change in Android settings'), findsOneWidget);
  });

  testWidgets('which chat is opened can be chosen', (tester) async {
    SharedPreferences.setMockInitialValues({'assistant_last_chat': 'c'});
    await pump(tester);
    AssistantChat chosen() => tester
        .widget<RadioGroup<AssistantChat>>(
            find.byType(RadioGroup<AssistantChat>))
        .groupValue!;
    expect(chosen(), AssistantChat.fresh);
    await tester.tap(find.text('Continue the last chat'));
    await tester.pumpAndSettle();
    expect(chosen(), AssistantChat.last);
    final prefs = await SharedPreferences.getInstance();
    expect(prefs.getString('assistant_chat'), 'last');
    expect(prefs.getString('assistant_last_chat'), 'c');
  });

  testWidgets('says what to do when no settings screen opens',
      (tester) async {
    android
      ..current = AssistantRole.unknown
      ..hasSettings = false;
    await pump(tester);
    await tester.tap(find.text('Choose in Android settings'));
    await tester.pumpAndSettle();
    expect(find.textContaining('search for "assistant"'), findsOneWidget);
  });

  testWidgets('no button where there is no choice', (tester) async {
    android.current = AssistantRole.unavailable;
    await pump(tester);
    expect(
        tester.widget<FilledButton>(find.byType(FilledButton)).onPressed, isNull);
  });
}

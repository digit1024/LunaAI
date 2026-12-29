import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:luna_mobile/data/http/server_transport.dart';
import 'package:luna_mobile/data/ws/luna_ws_client.dart';
import 'package:luna_mobile/application/app_controller.dart';
import 'package:luna_mobile/pairing/qr_decoder.dart';
import 'package:luna_mobile/pairing/scan_camera.dart';
import 'package:luna_mobile/services/app_permissions.dart';
import 'package:luna_mobile/services/foreground_guard.dart';
import 'package:luna_mobile/services/notification_service.dart';
import 'package:luna_mobile/ui/screens/scan_code_screen.dart';
import 'package:luna_mobile/ui/screens/setup_screen.dart';
import 'package:shared_preferences/shared_preferences.dart';

class _Socket extends LunaWsClient {
  final attempts = <ServerConfig>[];

  @override
  Future<void> connect(ServerConfig config) async {
    attempts.add(config);
    throw const ServerUnreachableException('down');
  }
}

class _Notifications extends NotificationService {
  @override
  Future<void> init() async {}
}

class _Permissions extends AppPermissions {
  int opened = 0;

  @override
  Future<void> openSettings() async => opened++;
}

class _Camera implements ScanCamera {
  Object? failure;
  int starts = 0;
  bool open = false;
  void Function(LumaFrame frame)? onFrame;

  @override
  Future<void> start(void Function(LumaFrame frame) onFrame) async {
    starts++;
    if (failure case final Object failure) throw failure;
    open = true;
    this.onFrame = onFrame;
  }

  @override
  Widget buildPreview(BuildContext context) => const SizedBox.expand();

  @override
  Future<void> stop() async => open = false;
}

const code = 'luna://pair?v=1&host=new.example&key=very-secret-key';

void main() {
  late _Socket socket;
  late _Camera camera;
  late _Permissions permissions;
  late ProviderContainer container;
  String? seen;
  String clipboard = '';

  Future<void> pump(WidgetTester tester,
      {Map<String, Object> prefs = const {}}) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(400, 1300);
    addTearDown(tester.view.reset);
    SharedPreferences.setMockInitialValues(prefs);
    FlutterSecureStorage.setMockInitialValues({});
    socket = _Socket();
    camera = _Camera();
    permissions = _Permissions();
    seen = null;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.getData') return {'text': clipboard};
      if (call.method == 'Clipboard.setData') {
        clipboard = (call.arguments as Map)['text'] as String;
      }
      return null;
    });
    container = ProviderContainer(overrides: [
      notificationServiceProvider.overrideWithValue(_Notifications()),
      foregroundGuardProvider.overrideWithValue(ForegroundGuard()),
      wsClientProvider.overrideWithValue(socket),
      appPermissionsProvider.overrideWithValue(permissions),
      canScanProvider.overrideWithValue(true),
      scanCameraProvider.overrideWithValue(() => camera),
      qrDecoderProvider.overrideWithValue((_) async => seen),
    ]);
    addTearDown(container.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: const MaterialApp(home: Scaffold(body: SetupScreen())),
    ));
    await tester.pumpAndSettle();
  }

  Future<void> show(WidgetTester tester, String text) async {
    seen = text;
    camera.onFrame!(LumaFrame(
        bytes: Uint8List(1), width: 1, height: 1, rowStride: 1));
    await tester.pumpAndSettle();
  }

  Future<void> settleConnection(WidgetTester tester) async {
    await tester.pump(const Duration(seconds: 10));
    await tester.pumpAndSettle();
  }

  testWidgets('scan, check, connect', (tester) async {
    await pump(tester);
    expect(camera.starts, 0, reason: 'not before the user asks for it');
    await tester.tap(find.text('Scan QR code'));
    await tester.pumpAndSettle();
    expect(camera.open, isTrue);

    await show(tester, 'https://example.com');
    expect(find.textContaining('not a pairing code'), findsOneWidget);
    expect(camera.open, isTrue);

    await show(tester, code);
    expect(camera.open, isFalse);
    expect(find.text('new.example'), findsOneWidget);
    expect(find.text('443'), findsWidgets);
    expect(find.text('Encrypted'), findsOneWidget);
    expect(find.textContaining('very-secret'), findsNothing);
    expect(find.textContaining('replaces'), findsNothing);
    expect(socket.attempts, isEmpty);

    await tester.tap(find.widgetWithText(FilledButton, 'Connect').last);
    await settleConnection(tester);
    final config = socket.attempts.first;
    expect((config.host, config.port, config.apiKey, config.allowUnencrypted),
        ('new.example', 443, 'very-secret-key', false));
    final prefs = await SharedPreferences.getInstance();
    expect(prefs.getString('server_host'), 'new.example');
    expect(prefs.getString('server_api_key'), isNull);
  });

  testWidgets('cancelling changes nothing', (tester) async {
    await pump(tester, prefs: {'server_host': 'old.example'});
    clipboard = code;
    await tester.tap(find.text('Paste code'));
    await tester.pumpAndSettle();
    expect(clipboard, isEmpty, reason: 'it held the key');
    expect(find.textContaining('replaces the server that is set up now: '
        'old.example'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(container.read(serverConfigProvider).host, 'old.example');
    expect(socket.attempts, isEmpty);
  });

  testWidgets('no encryption only after the user allows it', (tester) async {
    await pump(tester);
    clipboard = '$code&tls=0&port=8080';
    await tester.tap(find.text('Paste code'));
    await tester.pumpAndSettle();
    expect(find.text('Not encrypted'), findsOneWidget);
    expect(find.textContaining('Warning:'), findsOneWidget);
    final connect = find.descendant(
        of: find.byType(AlertDialog), matching: find.byType(FilledButton));
    expect(tester.widget<FilledButton>(connect).onPressed, isNull);
    expect(container.read(serverConfigProvider).allowUnencrypted, isFalse);
    await tester.tap(find.text('Allow the unencrypted connection'));
    await tester.pumpAndSettle();
    await tester.tap(connect);
    await settleConnection(tester);
    expect(socket.attempts.first.allowUnencrypted, isTrue);

    // The next encrypted server switches it off again.
    clipboard = code;
    await tester.tap(find.text('Paste code'));
    await tester.pumpAndSettle();
    await tester.tap(connect);
    await settleConnection(tester);
    expect(socket.attempts.last.allowUnencrypted, isFalse);
  });

  testWidgets('other text on the clipboard is left alone', (tester) async {
    await pump(tester);
    clipboard = 'shopping list';
    await tester.tap(find.text('Paste code'));
    await tester.pumpAndSettle();
    expect(find.textContaining('not a pairing code'), findsOneWidget);
    expect(clipboard, 'shopping list');
    clipboard = '';
    await tester.tap(find.text('Paste code'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Copy the pairing code first'), findsOneWidget);
  });

  testWidgets('camera not allowed', (tester) async {
    await pump(tester);
    camera.failure = const CameraDeniedException();
    await tester.tap(find.text('Scan QR code'));
    await tester.pumpAndSettle();
    expect(find.text('The camera is not allowed'), findsOneWidget);

    // Closing the system's question must not bring up the next one.
    void lifecycle(List<AppLifecycleState> states) =>
        states.forEach(tester.binding.handleAppLifecycleStateChanged);
    const away = [
      AppLifecycleState.inactive,
      AppLifecycleState.hidden,
      AppLifecycleState.paused,
    ];
    const back = [
      AppLifecycleState.hidden,
      AppLifecycleState.inactive,
      AppLifecycleState.resumed,
    ];
    lifecycle([...away, ...back]);
    await tester.pumpAndSettle();
    expect(camera.starts, 1);

    await tester.tap(find.text('Open Android settings'));
    expect(permissions.opened, 1);
    camera.failure = null;
    lifecycle([...away, ...back]);
    await tester.pumpAndSettle();
    expect(camera.open, isTrue);

    // In the background the camera is off.
    lifecycle(away);
    await tester.pump();
    expect(camera.open, isFalse);
    lifecycle(back);
    await tester.pumpAndSettle();
    expect(camera.open, isTrue);

    await tester.pageBack();
    await tester.pumpAndSettle();
    expect(camera.open, isFalse);
    expect(find.text('Or enter it yourself'), findsOneWidget);
  });

  testWidgets('no usable camera', (tester) async {
    await pump(tester);
    camera.failure = StateError('busy');
    await tester.tap(find.text('Scan QR code'));
    await tester.pumpAndSettle();
    expect(find.text('The camera can\'t be used'), findsOneWidget);
    camera.failure = null;
    await tester.tap(find.text('Try again'));
    await tester.pumpAndSettle();
    expect(camera.open, isTrue);
  });
}

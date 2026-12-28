import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:image/image.dart' as img;
import 'package:luna_mobile/application/app_controller.dart';
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/core/config/build_config.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:luna_mobile/data/http/report_client.dart';
import 'package:luna_mobile/ui/widgets/chat_bubble.dart';
import 'package:luna_mobile/ui/widgets/report_dialog.dart';

const _server = ServerConfig(
  host: 'home.example',
  port: 8080,
  apiKey: 'sk-very-secret',
  profile: 'default',
);

class _Config extends ServerConfigNotifier {
  _Config(this.config);
  final ServerConfig config;
  @override
  ServerConfig build() => config;
}

class _Controller extends AppController {
  @override
  AppState build() => AppState.initial().copyWith(staticToken: 'tok-123');
}

ChatMessage reply(String content, {bool streaming = false}) => ChatMessage(
      id: 'server-side-id',
      role: 'assistant',
      content: content,
      timestamp: DateTime(2026),
      bubbleType: BubbleType.assistant,
      isStreaming: streaming,
    );

void main() {
  late List<http.Request> sent;
  late int status;

  setUp(() {
    sent = [];
    status = 204;
  });

  ReportClient client() => ReportClient(
        Uri.parse('https://reports.example/luna'),
        httpClient: MockClient((request) async {
          sent.add(request);
          return http.Response('', status);
        }),
      );

  Future<void> pumpBubble(
    WidgetTester tester,
    ChatMessage message, {
    bool reports = true,
    ServerConfig server = _server,
  }) =>
      tester.pumpWidget(ProviderScope(
        overrides: [
          appControllerProvider.overrideWith(_Controller.new),
          serverConfigProvider.overrideWith(() => _Config(server)),
          if (reports) reportClientProvider.overrideWithValue(client()),
        ],
        child: MaterialApp(
          home: Scaffold(
            body: ListView(
              children: [ChatBubble(message: message, animate: false)],
            ),
          ),
        ),
      ));

  Future<void> chooseReason(WidgetTester tester, String label) async {
    await tester.tap(find.byType(DropdownButtonFormField<ReportReason>));
    await tester.pumpAndSettle();
    await tester.tap(find.text(label).last);
    await tester.pumpAndSettle();
  }

  /// The JSON shown to the user.
  Map<String, dynamic> preview(WidgetTester tester) => jsonDecode(tester
      .widgetList<SelectableText>(find.descendant(
        of: find.byType(ReportDialog),
        matching: find.byType(SelectableText),
      ))
      .single
      .data!) as Map<String, dynamic>;

  testWidgets('sends what was previewed, after confirmation', (tester) async {
    await pumpBubble(
        tester,
        reply('Bad text. Key sk-very-secret at HOME.example:8080 '
            '![x](luna-static:chat-id/a.png) tok-123'));
    await tester.tap(find.byTooltip('Report message'));
    await tester.pumpAndSettle();
    final send = find.widgetWithText(FilledButton, 'Send report');
    expect(tester.widget<FilledButton>(send).onPressed, isNull);

    await chooseReason(tester, 'Harms or exploits children');
    await tester.enterText(find.byType(TextField).last, ' Please check ');
    await tester.pumpAndSettle();
    final shown = preview(tester);
    expect(shown, {
      'version': 1,
      'kind': 'message',
      'reason': 'child_safety',
      'comment': 'Please check',
      'content': 'Bad text. Key [removed] at [server]:8080 '
          '![x]([image]) [removed]',
    });
    expect(find.textContaining('reports.example'), findsOneWidget);
    expect(sent, isEmpty, reason: 'not confirmed yet');

    await tester.tap(send);
    await tester.pumpAndSettle();
    expect(jsonDecode(sent.single.body), shown);
    expect(sent.single.method, 'POST');
    expect(sent.single.url.toString(), 'https://reports.example/luna');
    expect(sent.single.headers.keys, isNot(contains('x-api-key')));
    expect(sent.single.headers.keys, isNot(contains('authorization')));
    expect(find.text('Report sent'), findsOneWidget);
  });

  testWidgets('cancelling sends nothing', (tester) async {
    await pumpBubble(tester, reply('Bad'));
    await tester.tap(find.byTooltip('Report message'));
    await tester.pumpAndSettle();
    await chooseReason(tester, 'Something else');
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(find.byType(ReportDialog), findsNothing);
    expect(sent, isEmpty);
  });

  testWidgets('a failure is shown and can be retried', (tester) async {
    status = 500;
    await pumpBubble(tester, reply('Bad'));
    await tester.tap(find.byTooltip('Report message'));
    await tester.pumpAndSettle();
    await chooseReason(tester, 'Sexual content');
    await tester.tap(find.text('Send report'));
    await tester.pumpAndSettle();
    expect(find.textContaining('could not be sent'), findsOneWidget);
    expect(find.text('Report sent'), findsNothing);

    status = 200;
    await tester.tap(find.text('Try again'));
    await tester.pumpAndSettle();
    expect(find.text('Report sent'), findsOneWidget);
    expect(sent, hasLength(2));
  });

  testWidgets('hidden without an address to send to', (tester) async {
    await pumpBubble(tester, reply('Hi'), reports: false);
    expect(const BuildConfig().reportUrl, isNull);
    expect(find.byTooltip('Copy message'), findsOneWidget);
    expect(find.byTooltip('Report message'), findsNothing);
  });

  testWidgets('a stopped, unfinished reply can be reported', (tester) async {
    await pumpBubble(tester, reply('Bad', streaming: true));
    expect(find.byTooltip('Report message'), findsOneWidget);
  });

  testWidgets('an image is previewed and sent as a small JPEG', (tester) async {
    final png = img.encodePng(img.Image(width: 2000, height: 1000));
    late BuildContext context;
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(body: Builder(builder: (c) {
        context = c;
        return const SizedBox();
      })),
    ));
    await tester.runAsync(() async {
      reportImage(context, client(), MemoryImage(png)).ignore();
      for (var i = 0; i < 100; i++) {
        await Future<void>.delayed(const Duration(milliseconds: 50));
        await tester.pump();
        if (find.byType(ReportDialog).evaluate().isNotEmpty) break;
      }
    });
    await tester.pumpAndSettle();
    await chooseReason(tester, 'Violent or graphic');
    expect(preview(tester)['kind'], 'image');
    await tester.tap(find.text('Send report'));
    await tester.pumpAndSettle();
    final body = jsonDecode(sent.single.body) as Map<String, dynamic>;
    expect(body.keys, unorderedEquals(['version', 'kind', 'reason', 'image']));
    final image = body['image'] as Map<String, dynamic>;
    expect(image['type'], 'image/jpeg');
    final decoded =
        img.decodeJpg(Uint8List.fromList(base64Decode(image['data'] as String)))!;
    expect((decoded.width, decoded.height), (1024, 512));
  });

  test('server names that are ordinary words stay readable', () {
    const lan = ServerConfig(
        host: 'luna', port: 8080, apiKey: '', profile: 'default');
    expect(
      redactForReport('Luna says: open http://luna:8080/x or luna:8080', lan),
      'Luna says: open http://[server]:8080/x or [server]:8080',
    );
  });

  test('long replies are cut', () {
    final content = ReportedContent.fromReply('a' * 50000, _server);
    expect(content.text, hasLength(kReportMaxContent));
  });

  // Images in replies: flutter_test answers every request with status 400,
  // so the widget walks through all addresses it is willing to use.
  group('image addresses', () {
    Future<Set<String>> tried(
        WidgetTester tester, String markdown, ServerConfig server) async {
      await pumpBubble(tester, reply(markdown), server: server);
      final urls = <String>{};
      for (var i = 0; i < 10; i++) {
        for (final image in tester.widgetList<Image>(find.byType(Image))) {
          urls.add((image.image as NetworkImage).url);
        }
        await tester.runAsync(
            () => Future<void>.delayed(const Duration(milliseconds: 10)));
        await tester.pump();
      }
      return urls;
    }

    const static = '![x](luna-static:c/a.png)';
    const path = 'home.example:8080/api/static/tok-123/c/a.png';

    testWidgets('generated images use https only', (tester) async {
      expect(await tried(tester, static, _server), {'https://$path'});
    });

    testWidgets('and http once allowed', (tester) async {
      expect(
        await tried(tester, static, _server.copyWith(allowUnencrypted: true)),
        {'https://$path', 'http://$path'},
      );
    });

    testWidgets('http links are not loaded', (tester) async {
      expect(
          await tried(tester, '![x](http://other.example/a.png)', _server),
          isEmpty);
    });
  });
}

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/application/mcp_oauth.dart';
import 'package:luna_mobile/data/ws/ws_dto.dart';
import 'package:luna_mobile/ui/widgets/mcp_auth_prompt_card.dart';

import 'mcp_fakes.dart';

void main() {
  test('parses mcp_auth_required', () {
    final e = ServerEvent.fromJson({
      'type': 'mcp_auth_required',
      'conversation_id': 'c1',
      'server': 'notion',
      'display_name': 'Notion',
      'tool': 'notion__search',
      'status': 'auth_expired',
    });
    expect(e, isA<McpAuthRequiredEvent>());
    final ev = e as McpAuthRequiredEvent;
    expect(ev.conversationId, 'c1');
    expect(ev.server, 'notion');
    expect(ev.label, 'Notion');
    expect(ev.tool, 'notion__search');
    expect(ev.expired, isTrue);

    final plain = ServerEvent.fromJson({
      'type': 'mcp_auth_required',
      'conversation_id': 'c1',
      'server': 'gh',
      'status': 'needs_auth',
    }) as McpAuthRequiredEvent;
    expect(plain.expired, isFalse);
    expect(plain.label, 'gh');

    expect(
      ServerEvent.fromJson({'type': 'mcp_auth_required', 'server': 'gh'}),
      isA<UnknownEvent>(),
    );
  });

  group('prompts', () {
    test('card only in the matching conversation; duplicate replaces', () {
      final h = Harness();
      h.mcp.showAuthPrompt(conversationId: 'c1', server: 'notion', label: 'Notion');
      h.mcp.showAuthPrompt(conversationId: 'c2', server: 'notion', label: 'Notion');
      h.mcp.showAuthPrompt(
        conversationId: 'c1',
        server: 'notion',
        label: 'Notion',
        tool: 'search',
        expired: true,
      );

      final c1 = mcpPromptsFor(h.last.prompts, 'c1');
      expect(c1, hasLength(1));
      expect(c1.single.expired, isTrue);
      expect(c1.single.tool, 'search');
      expect(mcpPromptsFor(h.last.prompts, 'c2'), hasLength(1));
      expect(mcpPromptsFor(h.last.prompts, 'c3'), isEmpty);
      expect(mcpPromptsFor(h.last.prompts, null), isEmpty);
    });

    test('connected flips the card to Continue; needs_auth flips back', () {
      final h = Harness();
      h.mcp.setServers([entry('needs_auth')]);
      h.mcp.showAuthPrompt(conversationId: 'c1', server: 'notion', label: 'Notion');
      h.mcp.showAuthPrompt(conversationId: 'c1', server: 'gh', label: 'GitHub');

      h.mcp.applyServerUpdate(entry('authorizing'));
      expect(h.last.prompts.first.connected, isFalse);
      h.mcp.applyServerUpdate(entry('connected', tools: 3));
      final notion = h.last.prompts.firstWhere((p) => p.server == 'notion');
      expect(notion.connected, isTrue);
      expect(h.last.prompts.firstWhere((p) => p.server == 'gh').connected,
          isFalse);

      h.mcp.applyServerUpdate(entry('auth_expired'));
      expect(h.last.prompts.firstWhere((p) => p.server == 'notion').connected,
          isFalse);
    });

    test('authorize from the card flips it to connected', () async {
      final h = Harness();
      h.mcp.setServers([entry('needs_auth')]);
      h.mcp.showAuthPrompt(conversationId: 'c1', server: 'notion', label: 'Notion');
      await h.mcp.authorize('notion');
      expect(h.last.prompts.single.connected, isTrue);
    });

    test('Continue closes the card and resumes the conversation', () async {
      final h = Harness();
      h.mcp.showAuthPrompt(conversationId: 'c1', server: 'notion', label: 'Notion');
      await h.mcp.continueAfterAuth('c1', 'notion');
      expect(h.last.prompts, isEmpty);
      expect(h.continued, ['c1']);
    });

    test('dismiss removes only that card; server removal drops its cards', () {
      final h = Harness();
      h.mcp.showAuthPrompt(conversationId: 'c1', server: 'notion', label: 'Notion');
      h.mcp.showAuthPrompt(conversationId: 'c1', server: 'gh', label: 'GitHub');
      h.mcp.dismissAuthPrompt('c1', 'gh');
      expect(h.last.prompts.map((p) => p.server), ['notion']);
      h.mcp.removeServer('notion');
      expect(h.last.prompts, isEmpty);
      expect(h.continued, isEmpty);
    });
  });

  group('card widget', () {
    Future<List<String>> pump(
      WidgetTester tester,
      McpAuthPrompt prompt, {
      bool waiting = false,
      McpCardError? error,
    }) async {
      final taps = <String>[];
      await tester.pumpWidget(MaterialApp(
        home: Scaffold(
          body: McpAuthPromptCard(
            prompt: prompt,
            waiting: waiting,
            error: error,
            onAuthorize: () => taps.add('authorize'),
            onCancel: () => taps.add('cancel'),
            onContinue: () => taps.add('continue'),
            onDismiss: () => taps.add('dismiss'),
          ),
        ),
      ));
      return taps;
    }

    const base = McpAuthPrompt(
      conversationId: 'c1',
      server: 'notion',
      label: 'Notion',
      tool: 'search',
    );

    testWidgets('needs auth → Authorize / Dismiss', (tester) async {
      final taps = await pump(tester, base);
      expect(find.text('Notion needs your permission to continue'), findsOneWidget);
      expect(find.text('Needed for search'), findsOneWidget);
      await tester.tap(find.text('Authorize'));
      await tester.tap(find.text('Dismiss'));
      expect(taps, ['authorize', 'dismiss']);
    });

    testWidgets('expired → Reconnect', (tester) async {
      final taps = await pump(
        tester,
        const McpAuthPrompt(
            conversationId: 'c1', server: 'n', label: 'Notion', expired: true),
      );
      expect(find.text('Your Notion session expired'), findsOneWidget);
      await tester.tap(find.text('Reconnect'));
      expect(taps, ['authorize']);
    });

    testWidgets('denied → Try again with the error copy', (tester) async {
      await pump(tester, base,
          error: const McpCardError('denied', 'Permission was declined.'));
      expect(find.text('Try again'), findsOneWidget);
      expect(find.text('Permission was declined.'), findsOneWidget);
    });

    testWidgets('waiting → Cancel', (tester) async {
      final taps = await pump(tester, base, waiting: true);
      expect(find.text('Waiting for browser…'), findsOneWidget);
      expect(find.text('Authorize'), findsNothing);
      await tester.tap(find.text('Cancel'));
      expect(taps, ['cancel']);
    });

    testWidgets('connected → Continue', (tester) async {
      final taps = await pump(tester, base.copyWith(connected: true));
      expect(find.text('Notion connected'), findsOneWidget);
      await tester.tap(find.text('Continue'));
      expect(taps, ['continue']);
    });
  });
}

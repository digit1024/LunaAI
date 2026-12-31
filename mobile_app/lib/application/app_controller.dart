import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:http/http.dart' as http;

import '../core/config/assistant_preferences.dart';
import '../core/config/server_config.dart';
import '../data/http/file_client.dart'
    show FileAttachment, FileClient, mimeTypeFromExtension;
import '../data/http/mcp_client.dart';
import '../data/http/mcp_dto.dart';
import '../data/http/scheduled_tasks_client.dart';
import '../data/http/server_transport.dart';
import '../data/ws/luna_ws_client.dart';
import '../data/ws/ws_dto.dart';
import '../phone/phone_access.dart';
import '../phone/phone_control.dart';
import '../services/foreground_guard.dart';
import '../services/notification_service.dart';
import '../utils/platform_utils.dart';
import 'app_state.dart';
import 'mcp_oauth.dart';

final notificationServiceProvider = Provider<NotificationService>((_) {
  throw UnimplementedError('notificationServiceProvider must be overridden');
});

final foregroundGuardProvider = Provider<ForegroundGuard>((_) {
  throw UnimplementedError('foregroundGuardProvider must be overridden');
});

/// In-app browser for MCP OAuth sign-in (overridable in tests).
final webAuthProvider =
    Provider<WebAuth>((_) => const FlutterWebAuth2WebAuth());

/// System browser for the MCP paste fallback (overridable in tests).
final externalBrowserProvider =
    Provider<ExternalBrowser>((_) => const UrlLauncherBrowser());

/// Singleton WebSocket client - does NOT recreate on config changes!
/// Config is read at connect time, not at provider creation.
final wsClientProvider = Provider<LunaWsClient>((ref) {
  final client = LunaWsClient();
  ref.onDispose(() => client.dispose());
  return client;
});

/// Singleton AppController - does NOT recreate on config/wsClient changes!
final appControllerProvider =
    NotifierProvider<AppController, AppState>(AppController.new);

/// What became of opening the last chat.
enum LastChat { opened, none, failed }

class AppController extends Notifier<AppState> {
  late final LunaWsClient _wsClient;
  late final NotificationService _notifications;
  late final ForegroundGuard _guard;
  late final McpOAuthCoordinator _mcp;

  /// Shared connection pool for MCP management requests.
  final http.Client _mcpHttp = http.Client();

  @override
  AppState build() {
    // Use ref.read to avoid recreation on changes
    _wsClient = ref.read(wsClientProvider);
    _notifications = ref.read(notificationServiceProvider);
    _guard = ref.read(foregroundGuardProvider);
    _mcp = McpOAuthCoordinator(
      api: mcpApi,
      webAuth: ref.read(webAuthProvider),
      browser: ref.read(externalBrowserProvider),
      onChanged: (mcp) => state = state.copyWith(
        mcpServers: mcp.servers,
        mcpFlows: mcp.flows,
        mcpErrors: mcp.errors,
        mcpAuthPrompts: mcp.prompts,
      ),
      onInfo: (message) => state = state.copyWith(infoMessage: message),
      isBackgrounded: () => state.backgrounded,
      onContinue: (conversationId) async {
        // Only the chat on screen can be resumed through the send path.
        if (state.activeConversation?.id != conversationId) return;
        await sendTextMessage('Continue');
      },
      onExpiredInBackground: (server) => unawaited(
        _notifications.showMcpReconnectNotification(server.label),
      ),
    );
    
    // Initialize and auto-connect
    Future.microtask(() async {
      await init();
    });
    
    // Setup disposal
    ref.onDispose(() {
      unawaited(_subscription?.cancel());
      _guard.onStopRequested = null;
      unawaited(_guard.update(reply: false, voice: false, visible: true));
      unawaited(_wsClient.dispose());
      _mcpHttp.close();
    });
    
    return AppState.initial();
  }

  LunaWsClient get wsClient => _wsClient;
  NotificationService get notifications => _notifications;
  ForegroundGuard get guard => _guard;

  StreamSubscription<ServerEvent>? _subscription;
  bool _initialized = false;

  /// A reply this app asked for is being produced.
  bool _replyActive = false;

  /// Its conversation; null while the server is still creating it. Kept after
  /// a lost connection, because the server goes on answering.
  String? _replyConversationId;

  /// Voice mode passed its checks and may use the microphone.
  bool _voiceSession = false;
  Future<void>? _connectionCheck;
  bool _hurry = false;
  bool _connecting = false;

  /// Grows when connecting is given up, so that an attempt still under way
  /// notices.
  int _connectRun = 0;
  bool _isUploading = false;
  
  /// Conversation whose reply is arriving over the present connection.
  String? _streamingConversationId;

  /// A new chat is open that the server does not know yet. Whatever still
  /// arrives about another one does not belong on the screen.
  bool _unsentChat = false;

  /// Chats that were left while their reply was arriving.
  final Set<String> _leftChats = {};

  /// Of these, the ones whose reply was not finished.
  final Set<String> _leftRunning = {};

  /// A chat was just loaded that may have a reply running at the server, which
  /// says so only with the next piece of it.
  String? _mayBeRunning;

  /// The chat being opened for a call of the assistant; no other one may come
  /// in between.
  ({String id, Completer<bool> loaded})? _opening;
  bool _choosingChat = false;

  /// A message without a conversation was sent; its id is not known yet.
  bool _awaitingCreated = false;
  int _leftBeforeCreated = 0;

  /// Tracks current assistant bubble ID for streaming
  /// Reset when tools interrupt or new turn starts
  String? _currentAssistantBubbleId;
  
  /// Pending retry input text - stored when user clicks retry on a message
  /// Will be populated into the input field after conversation reloads
  String? _pendingRetryInput;
  
  /// Stops the voice session itself. Called directly, because a chat screen
  /// covered by another screen gets no state updates.
  VoidCallback? onVoiceModeStopped;

  /// Callback to populate input field after retry truncation
  void Function(String)? onRetryInputReady;

  static const int maxConnectionAttempts = 3;
  static const Duration _connectionRetryDelay = Duration(seconds: 2);
  static const Duration _aliveCheckTimeout = Duration(seconds: 4);
  static const Duration _hurriedCheckTimeout = Duration(milliseconds: 1500);
  static const int _memoriesListLimit = 100;

  Future<void> init() async {
    if (_initialized) return;
    _initialized = true;
    guard.onStopRequested = _stopEverything;
    // Not needed to connect; the guard waits for this by itself.
    unawaited(notifications.init());
    unawaited(guard.init());
    // Wait for saved config to load before auto-connecting
    await ref.read(serverConfigProvider.notifier).ensureLoaded();
    await ref.read(phoneAccessProvider.notifier).ensureLoaded();
    // Auto-connect on startup
    unawaited(connect());
  }

  /// Attempts to connect up to [maxConnectionAttempts] times.
  /// Shows "connecting" screen with attempt count.
  /// Falls back to setup screen if all attempts fail.
  /// 
  /// [silent] - If true, preserves current pane and doesn't show connecting screen.
  ///            Used for background reconnections to avoid disrupting user experience.
  Future<void> connect({bool silent = false}) async {
    if (_connecting) return; // Prevent concurrent connect calls
    _connecting = true;
    final run = ++_connectRun;
    bool givenUp() => run != _connectRun;
    await ref.read(serverConfigProvider.notifier).ensureLoaded();
    if (givenUp()) return;

    // First run: ask for the server instead of trying to reach one.
    if (ref.read(serverConfigProvider).problem != null) {
      _connecting = false;
      state = state.copyWith(
        pane: ActivePane.setup,
        connection: ConnectionStatus.error,
        error: ref.read(serverConfigProvider.notifier).apiKeyLost
            ? 'The saved API key could not be read. Please enter it again.'
            : null,
        connectionAttempt: 0,
        startFailed: false,
      );
      return;
    }

    _onConnectionLost(); // the old one is given up

    // Cancel any existing subscription to prevent duplicates
    await _subscription?.cancel();
    _subscription = null;
    if (givenUp()) return;

    final config = ref.read(serverConfigProvider);
    final currentPane = state.pane; // Preserve current pane for silent mode
    // Trying again after a failed start is still the start.
    final atStart = currentPane == ActivePane.connecting || state.startFailed;
    Object? lastError;

    for (int attempt = 1; attempt <= maxConnectionAttempts; attempt++) {
      // Only change pane to connecting if not in silent mode and not already on a meaningful screen
      if (!silent && (currentPane == ActivePane.setup || currentPane == ActivePane.connecting)) {
        state = state.copyWith(
          pane: ActivePane.connecting,
          error: null,
          connectionAttempt: attempt,
          startFailed: false,
        );
      } else if (!silent) {
        // Show connection attempt but keep current pane
        state = state.copyWith(
          error: null,
          connectionAttempt: attempt,
        );
      } else {
        // Silent mode - only update connection attempt internally, don't change UI
        state = state.copyWith(
          error: state.startFailed ? state.error : null,
          connectionAttempt: attempt,
        );
      }

      try {
        await wsClient.connect(config);
        if (givenUp()) return;

        // Listen for events
        _subscription = wsClient.events.listen(_handleEvent);

        // Send initial handshake commands
        wsClient.send(ClientCommand.healthCheck());
        wsClient.send(ClientCommand.listConversations(
          includeInternal: state.showInternal,
        ));
        wsClient.send(ClientCommand.listProfiles());

        _connecting = false;
        return; // Success!
      } catch (e) {
        if (givenUp()) return;
        debugPrint('Connection attempt $attempt failed: $e');
        lastError = e;

        if (attempt < maxConnectionAttempts) {
          // Wait before retry
          await Future<void>.delayed(_connectionRetryDelay);
          if (givenUp()) return;
        }
      }
    }

    // All attempts failed
    _connecting = false;
    
    // Only change pane if not in silent mode or if we were on setup/connecting
    if (!silent || currentPane == ActivePane.setup || currentPane == ActivePane.connecting) {
      state = state.copyWith(
        pane: ActivePane.setup,
        connection: ConnectionStatus.error,
        error: lastError is ServerUnreachableException
            ? lastError.message
            : 'Could not connect after $maxConnectionAttempts attempts.\n'
                'Please check server settings and try again.',
        connectionAttempt: 0,
        startFailed: atStart,
      );
    } else {
      // Silent mode failure - preserve pane but show error
      state = state.copyWith(
        connection: ConnectionStatus.error,
        error: 'Connection lost. Please check your connection.',
        connectionAttempt: 0,
      );
    }
  }


  /// Tells the foreground service what is going on.
  void _syncGuard() => unawaited(guard.update(
        reply: _replyActive,
        voice: _voiceSession && state.voiceModeState != VoiceModeState.error,
        visible: !state.backgrounded,
      ));

  void _beginReply(String? conversationId) {
    // Without a connection nothing was sent and nothing will end the reply.
    if (!wsClient.isConnected) return;
    _replyActive = true;
    _replyConversationId = conversationId;
    _syncGuard();
  }

  void _endReply({bool keepConversation = false}) {
    if (!keepConversation) _replyConversationId = null;
    if (!_replyActive) return;
    _replyActive = false;
    _syncGuard();
  }

  /// Neither a reply nor voice mode can go on without the connection.
  void _onConnectionLost() {
    ref.read(phoneControlProvider).cancelAll();
    // No answer to anything sent before will come.
    _awaitingCreated = false;
    _leftBeforeCreated = 0;
    _leftChats.clear();
    _leftRunning.clear();
    _mayBeRunning = null;
    if (_opening case final opening? when !opening.loaded.isCompleted) {
      opening.loaded.complete(false);
    }
    _streamingConversationId = null;
    _endReply(keepConversation: true);
    if (!state.isVoiceModeActive) return;
    stopVoiceMode();
    state = state.copyWith(
      infoMessage: 'Voice mode ended: the connection was lost.',
    );
  }

  /// After a reconnect: the reply from before is still being produced.
  void _resumeReply() {
    final id = _replyConversationId;
    if (!_replyActive && id != null && id == state.activeConversation?.id) {
      _beginReply(id);
    }
  }

  /// Stop in the notification: ends voice mode and the reply.
  void _stopEverything() {
    if (_replyActive) stopStreaming(conversationId: _replyConversationId);
    stopVoiceMode();
  }

  /// The app is closing.
  void releaseGuard() {
    _voiceSession = false;
    _endReply();
    _syncGuard();
  }

  void refreshConversations() {
    wsClient.send(ClientCommand.listConversations(
      limit: 10,
      includeInternal: state.showInternal,
    ));
  }

  void loadMoreConversations(int offset) {
    wsClient.send(ClientCommand.listConversations(
      offset: offset,
      limit: 10,
      includeInternal: state.showInternal,
    ));
  }

  void toggleShowInternal() {
    state = state.copyWith(showInternal: !state.showInternal);
    if (state.searchQuery.trim().isEmpty) {
      refreshConversations();
    } else {
      wsClient.send(ClientCommand.search(
        state.searchQuery,
        includeInternal: state.showInternal,
      ));
    }
  }

  void toggleNewChatInternal() {
    state = state.copyWith(newChatInternal: !state.newChatInternal);
  }

  void setConversationInternal(String conversationId, bool internal) {
    wsClient.send(ClientCommand.setConversationInternal(conversationId, internal));
  }

  void deleteConversation(String conversationId) {
    wsClient.send(ClientCommand.deleteConversation(conversationId));
  }

  /// Request compact/summarization for the current chat (Current chat menu → Compact).
  void requestCompactConversation() {
    final convId = state.activeConversation?.id;
    if (convId == null) {
      state = state.copyWith(infoMessage: 'No active conversation.');
      return;
    }
    wsClient.send(ClientCommand.summarizeConversation(convId));
    state = state.copyWith(infoMessage: 'Compact requested.');
  }

  /// Resume the agentic loop without sending a new user message.
  void requestResumeAgent() {
    final convId = state.activeConversation?.id;
    if (convId == null) {
      state = state.copyWith(infoMessage: 'No active conversation.');
      return;
    }
    if (state.streaming) {
      state = state.copyWith(infoMessage: 'Stop streaming before resuming.');
      return;
    }
    _beginReply(convId);
    wsClient.send(ClientCommand.resumeAgent(convId));
    state = state.copyWith(infoMessage: 'Resume agent requested.');
  }

  void stopStreaming({String? conversationId}) {
    wsClient.send(ClientCommand.stopStreaming(conversationId: conversationId));
    _endReply();
  }

  void search(String query) {
    final trimmed = query.trim();
    if (trimmed.isEmpty) {
      state = state.copyWith(searchQuery: '', searchResults: []);
      refreshConversations();
    } else {
      state = state.copyWith(searchQuery: trimmed);
      wsClient.send(ClientCommand.search(
        trimmed,
        includeInternal: state.showInternal,
      ));
    }
  }

  void openConversations() {
    state = state.copyWith(pane: ActivePane.conversations);
    refreshConversations();
  }

  void renameConversation(String conversationId, String title) {
    final trimmed = title.trim();
    if (trimmed.isEmpty) return;
    wsClient.send(ClientCommand.renameConversation(conversationId, trimmed));
  }

  void openMemories() {
    state = state.copyWith(pane: ActivePane.memories);
    refreshMemories();
  }

  void openMcpServers() {
    state = state.copyWith(pane: ActivePane.mcp);
    unawaited(loadMcpServers());
  }

  Future<void> loadMcpServers() async {
    final config = ref.read(serverConfigProvider);
    final client = FileClient(config);
    try {
      final response = await client.listMcpServers();
      _mcp.setServers(response.servers);
    } catch (e) {
      debugPrint('Failed to load plugins: $e');
      state = state.copyWith(error: 'Failed to load plugins: $e');
    }
  }

  /// Authorize / Reconnect / Try again for an OAuth server.
  Future<void> authorizeMcp(String name) => _mcp.authorize(name);

  Future<void> cancelMcpAuth(String name) => _mcp.cancel(name);

  /// Forget the sign-in; the UI confirms first.
  Future<void> disconnectMcp(String name) => _mcp.disconnect(name);

  Future<void> restartMcp(String name) => _mcp.restart(name);

  void openMcpPaste(String name) => _mcp.openPaste(name);

  void closeMcpPaste(String name) => _mcp.closePaste(name);

  /// Returns a validation message, or null once the URL was sent.
  Future<String?> submitMcpPaste(String name, String url) =>
      _mcp.submitPaste(name, url);

  Future<void> openMcpSignInPage(String name) => _mcp.openSignInPage(name);

  void dismissMcpError(String name) => _mcp.dismissError(name);

  void dismissMcpAuthPrompt(String conversationId, String server) =>
      _mcp.dismissAuthPrompt(conversationId, server);

  /// [Continue] on a connected chat card: resume the turn with "Continue".
  Future<void> continueAfterMcpAuth(String conversationId, String server) =>
      _mcp.continueAfterAuth(conversationId, server);

  /// Client for the MCP management API (current server config).
  McpApi mcpApi() =>
      McpClient(ref.read(serverConfigProvider), httpClient: _mcpHttp);

  Future<List<McpGalleryEntry>> loadMcpGallery() => mcpApi().gallery();

  /// Adds a server; with [authorize], OAuth sign-in starts right away. API
  /// errors are rethrown (as [McpApiException]) for the add form.
  Future<McpAddResult> addMcpServer(
    McpAddRequest request, {
    bool authorize = false,
  }) async {
    final result = await _mcp.addServer(request, authorize: authorize);
    final missing = result.profilesWithoutAccess;
    if (missing.isNotEmpty) {
      state = state.copyWith(
        infoMessage: '${result.server.label} added. Not available to '
            '${missing.join(', ')} — their tools policy doesn\'t include it.',
      );
    } else if (!authorize) {
      state = state.copyWith(infoMessage: '${result.server.label} added');
    }
    return result;
  }

  /// Removes the server from the config; the UI confirms first.
  Future<void> removeMcp(String name) => _mcp.remove(name);

  Future<void> setMcpDisabled(String name, bool disabled) =>
      _mcp.setDisabled(name, disabled);

  void toggleMcpServerExpand(String serverName) {
    final expanded = Set<String>.from(state.expandedMcpServers);
    if (expanded.contains(serverName)) {
      expanded.remove(serverName);
    } else {
      expanded.add(serverName);
    }
    state = state.copyWith(expandedMcpServers: expanded);
  }

  void refreshMemories({String? query}) {
    final q = query ?? state.memoriesSearch;
    final trimmed = q.trim();
    wsClient.send(ClientCommand.listMemories(
      query: trimmed.isEmpty ? null : trimmed,
      limit: _memoriesListLimit,
    ));
  }

  void searchMemories(String query) {
    final trimmed = query.trim();
    state = state.copyWith(memoriesSearch: trimmed);
    refreshMemories(query: trimmed);
  }

  void updateMemory({
    required int id,
    String? content,
    String? category,
    int? importance,
  }) {
    wsClient.send(ClientCommand.updateMemory(
      id: id,
      content: content,
      category: category,
      importance: importance,
    ));
  }

  void deleteMemory(int id) {
    wsClient.send(ClientCommand.deleteMemory(id));
  }

  /// Connects to another server. Nothing of the previous one stays on screen.
  Future<void> switchServer(ServerConfig config) async {
    await ref.read(serverConfigProvider.notifier).ensureLoaded();
    openSetup(); // gives up an attempt to connect
    _onConnectionLost();
    _endReply();
    ref.read(serverConfigProvider.notifier).replaceWith(config);
    state = AppState.initial().copyWith(
      pane: ActivePane.setup,
      backgrounded: state.backgrounded,
    );
    await connect();
  }

  /// Opens the connection settings; an attempt to connect is given up.
  void openSetup() {
    if (_connecting) {
      _connectRun++;
      _connecting = false;
      wsClient.cancelConnect();
      state = state.copyWith(
        connection: ConnectionStatus.error,
        connectionAttempt: 0,
      );
    }
    state = state.copyWith(pane: ActivePane.setup, startFailed: false);
  }

  /// Clear the info toast message after it has been shown.
  void clearInfoMessage() {
    state = state.copyWith(infoMessage: null);
  }

  void openSettings() {
    state = state.copyWith(pane: ActivePane.setup);
  }

  /// For the assistant. A chat that the app opened by itself does not count.
  void _rememberChat(String id) => unawaited(
      ref.read(assistantPreferencesProvider.notifier).rememberChat(id));

  void selectConversation(String id) {
    _unsentChat = false;
    _rememberChat(id);
    wsClient.send(ClientCommand.loadConversation(id));
    state = state.copyWith(pane: ActivePane.chat);
  }

  void setBackgrounded(bool value) {
    state = state.copyWith(backgrounded: value);
    _syncGuard();
  }

  /// Called when the app becomes visible again. Android may have frozen it
  /// meanwhile, so the connection can be dead without looking so. Reconnects
  /// if needed, keeping the screen, and reloads the open conversation: a reply
  /// may have finished in the meantime.
  Future<void> checkAndReconnect() {
    if (_connecting && _connectionCheck == null) return Future.value();
    return _connectionCheck ??= _checkAndReconnect().whenComplete(() {
      _connectionCheck = null;
      _hurry = false;
    });
  }

  /// Someone waits for the connection check: a dead connection has to show
  /// sooner. Checking again costs little.
  void hurryConnectionCheck() => _hurry = true;

  /// The app is trying to reach the server, or is about to.
  bool get isReconnecting => _connecting || _connectionCheck != null;

  /// Whether messages can be sent right now, as far as is known.
  bool get isOnline =>
      wsClient.isConnected && state.connection == ConnectionStatus.online;

  Future<void> _checkAndReconnect() async {
    if (!await _connectionAnswers()) {
      debugPrint('Connection lost, attempting silent reconnect...');
      await connect(silent: true);
      if (!wsClient.isConnected) return;
    } else if (_replyActive || state.streaming || state.isVoiceModeActive) {
      // Everything arrives over the live connection.
      return;
    }
    final conversationId = state.activeConversation?.id;
    if (state.pane == ActivePane.chat && conversationId != null) {
      wsClient.send(ClientCommand.loadConversation(conversationId));
    }
  }

  Future<bool> _connectionAnswers() async {
    if (!wsClient.isConnected || state.connection != ConnectionStatus.online) {
      return false;
    }
    final answer = wsClient.events.first.timeout(
        _hurry ? _hurriedCheckTimeout : _aliveCheckTimeout);
    wsClient.send(ClientCommand.healthCheck());
    try {
      return await answer is! DisconnectedEvent;
    } on TimeoutException {
      return false;
    } on StateError {
      return false; // the client was closed
    }
  }

  /// Opens an empty chat on the phone only. A reply that is being written in
  /// another chat goes on at the server.
  void openUnsentChat() {
    final left = _streamingConversationId ??
        _replyConversationId ??
        state.activeConversation?.id;
    if (left != null) {
      _leftChats.add(left);
      if (state.streaming || _replyActive) _leftRunning.add(left);
    }
    if (_awaitingCreated) {
      _awaitingCreated = false;
      _leftBeforeCreated++;
    }
    _unsentChat = true;
    _streamingConversationId = null;
    _currentAssistantBubbleId = null;
    _endReply();
    wsClient.setStreaming(false);
    state = state.withNewChat();
  }

  /// Opens the chat that the user last had on this phone, [id], or else the
  /// one that was written in most recently. Tells whether it is on the screen
  /// now; otherwise nothing has changed.
  Future<LastChat> openLastChat(String? id) async {
    _choosingChat = true;
    try {
      id ??= await _mostRecentChat();
      if (id == null) return LastChat.none;
      if (state.activeConversation?.id == id && !_unsentChat) {
        // With a reply that may be arriving: loading it could cut that.
        state = state.copyWith(pane: ActivePane.chat);
        return LastChat.opened;
      }
      final left = _streamingConversationId ?? _replyConversationId;
      if (left != null && left != id && (state.streaming || _replyActive)) {
        _leftRunning.add(left);
      }
      final opening = (id: id, loaded: Completer<bool>());
      _opening = opening;
      wsClient.send(ClientCommand.loadConversation(id));
      final loaded = await opening.loaded.future
          .timeout(_openChatTimeout, onTimeout: () => false);
      _opening = null;
      return loaded ? LastChat.opened : LastChat.failed;
    } finally {
      _choosingChat = false;
    }
  }

  static const Duration _openChatTimeout = Duration(seconds: 6);
  static const Duration _chatListTimeout = Duration(seconds: 3);

  /// Neither internal nor made by a scheduled task. Null when there is none, or
  /// when it can't be told.
  Future<String?> _mostRecentChat() async {
    if (state.conversations.isEmpty) {
      try {
        await wsClient.events
            .firstWhere((e) => e is ConversationsListEvent)
            .timeout(_chatListTimeout);
        await Future<void>.delayed(Duration.zero); // into the state
      } catch (_) {
        return null;
      }
    }
    final chats = state.conversations.where((c) => !c.internal).toList();
    if (chats.isEmpty) return null;
    final List<ScheduledTask> tasks;
    try {
      tasks = (await ref
              .read(scheduledTasksClientProvider)
              .list()
              .timeout(_chatListTimeout))
          .tasks;
    } catch (e) {
      debugPrint('Scheduled tasks are not known: ${e.runtimeType}');
      return null;
    }
    // The server names only the last run; earlier ones have the same title.
    bool isRun(ConversationSummary chat) => tasks.any((task) =>
        task.conversationId == null &&
        (task.lastRun?.conversationId == chat.id ||
            chat.title == taskChatTitle(task)));
    for (final chat in chats) {
      if (!isRun(chat)) return chat.id;
    }
    return null;
  }

  /// True when [event] is about a chat that is no longer on the screen.
  bool _isAboutLeftChat(ServerEvent event) {
    if (_opening case final opening?) {
      if (event is ConversationLoadedEvent) {
        if (event.conversation.id != opening.id) return true;
        _unsentChat = false;
        if (!opening.loaded.isCompleted) opening.loaded.complete(true);
      } else if (event is ErrorEvent) {
        // It was deleted. That is said where the call is answered.
        if (!opening.loaded.isCompleted) opening.loaded.complete(false);
        return true;
      }
    }
    if (event is ConversationCreatedEvent) {
      if (_leftBeforeCreated == 0) {
        _awaitingCreated = false;
        _unsentChat = false;
        _rememberChat(event.conversationId);
        return false;
      }
      _leftBeforeCreated--;
      _leftChats.add(event.conversationId);
      return true;
    }
    // Asked for before the new chat was opened.
    if (event is ConversationLoadedEvent) {
      if (_unsentChat) return true;
      _leftChats.remove(event.conversation.id);
      return false;
    }
    final id = event.replyConversationId;
    return id != null && (_unsentChat || _leftChats.contains(id));
  }

  Future<void> startNewConversation() async {
    _unsentChat = false;
    // Ensure profile is set before starting a new conversation
    _ensureProfileIsSet(null);
    wsClient.send(ClientCommand.startConversation(
      'Generating title...',
      internal: state.newChatInternal ? true : null,
    ));
  }

  Future<void> changeProfile(String profile) async {
    wsClient.send(ClientCommand.changeProfile(profile));
  }

  /// Sends [text] to the active conversation without touching the
  /// composer: staged attachments stay staged (e.g. Continue after an MCP
  /// sign-in).
  Future<void> sendTextMessage(String text) async {
    final trimmed = text.trim();
    final conversationId = state.activeConversation?.id;
    if (trimmed.isEmpty || conversationId == null) return;
    _appendUserMessage(trimmed);
    _beginReply(conversationId);
    wsClient.send(ClientCommand.sendMessage(
      conversationId: conversationId,
      content: trimmed,
      phone: ref.read(phoneAccessProvider).offer,
    ));
  }

  /// Sends [text] as a user message. [voiceMode] marks a message spoken in
  /// voice mode, so the server asks the model for a reply suited to speech.
  ///
  /// [interruptedReply] is what the user heard of the previous spoken reply
  /// before cutting in, so the model knows they missed the rest.
  Future<void> sendPrompt(
    String text, {
    bool voiceMode = false,
    String? interruptedReply,
  }) async {
    final trimmed = text.trim();
    final stagedFiles = List<FileAttachment>.from(state.attachedFiles);
    final hasText = trimmed.isNotEmpty;
    final hasFiles = stagedFiles.isNotEmpty;

    if (!hasText && !hasFiles) return;

    // Build the display content for the optimistic user bubble.
    final String displayContent;
    if (hasText && hasFiles) {
      final names = stagedFiles.map((f) => '📎 ${f.fileName}').join('  ');
      displayContent = '$trimmed\n$names';
    } else if (hasText) {
      displayContent = trimmed;
    } else {
      displayContent = stagedFiles.map((f) => '📎 ${f.fileName}').join('\n');
    }

    _appendUserMessage(displayContent);

    // Clear staged files immediately so the chips disappear on send.
    state = state.copyWith(attachedFiles: []);

    // Text/document uploads also get a positional `@attach:` token so the server
    // inlines them where they sit; all uploads stay in attachmentIds for chips.
    final textFiles = stagedFiles.where((f) => _isTextAttachment(f.fileName)).toList();

    var content = hasText ? trimmed : stagedFiles.map((f) => f.fileName).join(', ');
    for (final f in textFiles) {
      content = content.isEmpty ? '@attach:${f.fileId}' : '$content @attach:${f.fileId}';
    }

    final conversationId = state.activeConversation?.id;
    if (conversationId == null) {
      _awaitingCreated = true;
    } else {
      _rememberChat(conversationId);
    }
    _beginReply(conversationId);
    wsClient.send(ClientCommand.sendMessage(
      conversationId: conversationId,
      content: content,
      attachmentIds: hasFiles ? stagedFiles.map((f) => f.fileId).toList() : null,
      internal: conversationId == null && state.newChatInternal ? true : null,
      voiceMode: voiceMode,
      interruptedReply: interruptedReply,
      phone: ref.read(phoneAccessProvider).offer,
    ));
  }

  /// True when an uploaded file should be inlined as text at its token position.
  static bool _isTextAttachment(String name) {
    final dot = name.lastIndexOf('.');
    final ext = dot >= 0 ? name.substring(dot + 1).toLowerCase() : '';
    const textExts = {
      'txt', 'md', 'json', 'xml', 'yaml', 'yml', 'toml', 'csv', 'log', 'html', 'htm',
      'css', 'js', 'ts', 'jsx', 'tsx', 'py', 'rs', 'sh', 'bash', 'zsh', 'c', 'cc',
      'cpp', 'h', 'hpp', 'java', 'go', 'php', 'rb', 'swift', 'kt', 'scala', 'r', 'm',
      'pl', 'lua', 'sql', 'ini', 'cfg', 'conf', 'pdf', 'doc', 'docx', 'xls', 'xlsx',
      'ppt', 'pptx', 'odt', 'ods', 'odp',
    };
    return textExts.contains(ext);
  }

  void startVoiceMode() {
    if (!isMobile) {
      debugPrint('Voice mode not available on desktop/web platform');
      state = state.copyWith(
        error: 'Voice mode is only available on mobile devices',
      );
      return;
    }

    if (state.isVoiceModeActive) return;
    state = state.copyWith(
      isVoiceModeActive: true,
      voiceModeState: VoiceModeState.idle,
      voiceModeError: null,
    );
  }

  /// Stage a file: upload it and add an attachment chip.
  /// The file is NOT sent until the user taps Send (via [sendPrompt]).
  Future<void> attachFile(File file) async {
    if (_isUploading) {
      state = state.copyWith(infoMessage: 'Upload already in progress, please wait.');
      return;
    }

    _isUploading = true;
    try {
      final config = ref.read(serverConfigProvider);
      final fileClient = FileClient(config);
      final result = await fileClient.uploadFile(
        file,
        conversationId: state.activeConversation?.id,
      );

      final ext = file.path.split('.').last.toLowerCase();
      final mimeType = mimeTypeFromExtension(ext);
      final fileSize = await file.length();

      final attachment = FileAttachment(
        fileId: result.uid,
        fileName: result.originalName,
        mimeType: mimeType,
        fileSize: fileSize,
        file: file,
        warning: result.warning,
      );

      state = state.copyWith(
        attachedFiles: [
          // Attaching the same file again returns the same id.
          ...state.attachedFiles.where((f) => f.fileId != attachment.fileId),
          attachment,
        ],
        infoMessage: result.warning,
      );
    } catch (e) {
      debugPrint('Error attaching file: $e');
      state = state.copyWith(
        infoMessage: 'Failed to attach file: ${e.toString()}',
      );
    } finally {
      _isUploading = false;
    }
  }

  /// Remove an attached file
  Future<void> removeAttachedFile(String fileId) async {
    try {
      final config = ref.read(serverConfigProvider);
      final fileClient = FileClient(config);
      await fileClient.removeFile(fileId);
      state = state.copyWith(
        attachedFiles: state.attachedFiles
            .where((f) => f.fileId != fileId)
            .toList(),
      );
    } catch (e) {
      debugPrint('Error removing file: $e');
      // Still remove from UI even if server removal fails
      state = state.copyWith(
        attachedFiles: state.attachedFiles
            .where((f) => f.fileId != fileId)
            .toList(),
      );
    }
  }

  /// The chat screen is about to use the microphone, with permission.
  void startVoiceSession() {
    if (!state.isVoiceModeActive) return;
    _voiceSession = true;
    _syncGuard();
  }

  void stopVoiceMode() {
    if (!ref.mounted || !state.isVoiceModeActive) return;
    state = state.copyWith(
      isVoiceModeActive: false,
      voiceModeState: VoiceModeState.idle,
      voiceModeError: null,
    );
    _voiceSession = false;
    _syncGuard();
    onVoiceModeStopped?.call();
  }

  void setVoiceModeState(VoiceModeState newState) {
    if (!state.isVoiceModeActive) return;
    state = state.copyWith(voiceModeState: newState, voiceModeError: null);
    _syncGuard();
  }

  void setVoiceModeError(String message) {
    if (!state.isVoiceModeActive) return;
    state = state.copyWith(
      voiceModeState: VoiceModeState.error,
      voiceModeError: message,
    );
    _syncGuard();
  }

  /// Retry a user message - truncates conversation at that message and puts content back in input
  void retryMessage(String messageId) {
    debugPrint('Retry message clicked: $messageId');
    
    // Find the message
    final message = state.chatMessages.cast<ChatMessage?>().firstWhere(
      (m) => m?.id == messageId,
      orElse: () => null,
    );
    
    if (message == null) {
      debugPrint('Message $messageId not found for retry');
      return;
    }
    
    // Store input text to restore after conversation reload
    _pendingRetryInput = message.content;
    debugPrint('Stored retry input text: ${message.content.length} chars');
    
    // Get conversation ID
    final conversationId = state.activeConversation?.id;
    if (conversationId == null) {
      debugPrint('No current conversation ID, cannot truncate');
      return;
    }
    
    debugPrint('Sending TruncateConversation command for conversation $conversationId at message $messageId');
    wsClient.send(ClientCommand.truncateConversation(
      conversationId: conversationId,
      messageId: messageId,
    ));
  }

  /// Ensures the saved profile from config is set on the server.
  /// Compares the saved profile with the server's current profile and sends
  /// changeProfile command if they differ.
  void _ensureProfileIsSet(String? serverCurrentProfile) {
    final config = ref.read(serverConfigProvider);
    final savedProfile = config.profile;
    
    // If server profile is provided and matches saved profile, no action needed
    if (serverCurrentProfile != null && serverCurrentProfile == savedProfile) {
      return;
    }
    
    // If we don't have the profiles list yet, don't send change_profile — we might
    // send a profile name (e.g. "default") that doesn't exist on the server and
    // trigger "Profile not found" and a setup loop. Wait for ProfilesList.
    if (state.availableProfiles.isEmpty) {
      return;
    }
    
    // If we have available profiles, check if saved profile is valid
    if (state.availableProfiles.isNotEmpty) {
      if (!state.availableProfiles.contains(savedProfile)) {
        // Saved profile is not available, use default or first available
        final profileToUse = state.defaultProfile.isNotEmpty 
            ? state.defaultProfile 
            : state.availableProfiles.first;
        if (profileToUse != savedProfile) {
          ref.read(serverConfigProvider.notifier).updateProfile(profileToUse);
        }
        wsClient.send(ClientCommand.changeProfile(profileToUse));
        return;
      }
    }
    
    // If server profile differs from saved profile, set it
    if (serverCurrentProfile == null || serverCurrentProfile != savedProfile) {
      wsClient.send(ClientCommand.changeProfile(savedProfile));
    }
  }

  /// A chat was opened in the middle of a reply; it is shown as such.
  void _noticeRunningReply(ServerEvent event) {
    final id = _mayBeRunning;
    if (id == null || event.replyConversationId != id) return;
    if (event is MessageAcceptedEvent) return;
    _mayBeRunning = null;
    if (event is AssistantDeltaEvent ||
        event is ReasoningContentDeltaEvent ||
        event is ToolPlannedEvent ||
        event is ToolStartedEvent) {
      _streamingConversationId = id;
      wsClient.setStreaming(true);
      state = state.copyWith(streaming: true);
    }
  }

  Future<void> _answerToolCall(ClientToolCallEvent call) async {
    final answer = await ref.read(phoneControlProvider).handle(call);
    if (answer != null && ref.mounted) wsClient.send(answer);
  }

  void _handleEvent(ServerEvent event) {
    if (_isAboutLeftChat(event)) return;
    _noticeRunningReply(event);
    if (event is HealthOkEvent) {
      // Only change pane if we're not already on a specific screen
      // This prevents keepalive health checks from kicking user out of chat
      final shouldChangePane = state.pane == ActivePane.connecting || 
                               state.pane == ActivePane.setup;
      
      // Ensure the saved profile is set when connection is established
      _ensureProfileIsSet(event.profile);
      
      state = state.copyWith(
        connection: ConnectionStatus.online,
        pane: shouldChangePane ? ActivePane.conversations : state.pane,
        error: null,
        currentProfile: event.profile, // Track server's current profile
        staticToken: event.staticToken,
        connectionAttempt: 0, // Clear connection attempt on success
        startFailed: false,
      );
      // Only send listConversations if we're changing to conversations pane
      // Don't auto-load conversation if user is already in a chat
      if (shouldChangePane) {
        wsClient.send(ClientCommand.listConversations(
          limit: 10,
          includeInternal: state.showInternal,
        ));
      }
    } else if (event is ErrorEvent) {
      // Not always about the reply; if it goes on, _resumeReply notices.
      _endReply(keepConversation: true);
      if (state.streaming) {
        wsClient.setStreaming(false);
      }
      // If the user is already in a conversation, treat this as a non-fatal
      // toast (info message) so we don't yank them to the setup screen.
      // Only navigate to setup when we're on the connecting/setup pane
      // (i.e. auth or connection bootstrap failed).
      final isChatActive = state.pane == ActivePane.chat &&
          state.activeConversation != null;
      if (isChatActive) {
        state = state.copyWith(
          streaming: false,
          infoMessage: event.message,
        );
      } else {
        state = state.copyWith(
          connection: ConnectionStatus.error,
          error: event.message,
          pane: ActivePane.setup,
          startFailed: false,
          streaming: false,
        );
      }
    } else if (event is ClientToolCallEvent) {
      unawaited(_answerToolCall(event));
    } else if (event is ClientToolCancelledEvent) {
      ref.read(phoneControlProvider).cancel(event.callId);
    } else if (event is McpServerUpdatedEvent) {
      _mcp.applyServerUpdate(event.server);
    } else if (event is McpServerRemovedEvent) {
      _mcp.removeServer(event.name);
    } else if (event is McpAuthRequiredEvent) {
      _mcp.showAuthPrompt(
        conversationId: event.conversationId,
        server: event.server,
        label: event.label,
        tool: event.tool,
        expired: event.expired,
      );
      if (state.backgrounded && (state.isVoiceModeActive || guard.isRunning)) {
        unawaited(notifications.showMcpAccessNotification(event.label));
      }
    } else if (event is InfoEvent) {
      // Informational (e.g. context truncation) – show as toast, stay on current screen
      state = state.copyWith(infoMessage: event.message);
    } else if (event is ConversationsListEvent) {
      final sorted = [...event.conversations]
        ..sort((a, b) => b.updatedAt.compareTo(a.updatedAt));
      // If we have existing conversations, check if these are new (pagination) or replacement
      final existingIds = state.conversations.map((c) => c.id).toSet();
      final newIds = sorted.map((c) => c.id).toSet();
      
      // If there's overlap, it's likely a refresh - replace
      // If no overlap and we have existing, it's pagination - append
      final List<ConversationSummary> updatedConversations;
      if (existingIds.intersection(newIds).isNotEmpty || state.conversations.isEmpty) {
        // Refresh or initial load - replace
        updatedConversations = sorted;
      } else {
        // Pagination - append new ones
        updatedConversations = [...state.conversations, ...sorted.where((c) => !existingIds.contains(c.id))];
      }
      
      state = state.copyWith(conversations: updatedConversations);
      
      // Only auto-load conversation if:
      // 1. We don't have an active conversation
      // 2. We're not currently in a chat (to avoid disrupting user)
      // 3. We have conversations available
      if (state.activeConversation == null && 
          !_choosingChat &&
          state.pane != ActivePane.chat && 
          updatedConversations.isNotEmpty) {
        wsClient.send(ClientCommand.loadConversation(updatedConversations.first.id));
      }
    } else if (event is SearchResultsEvent) {
      state = state.copyWith(searchResults: event.results);
    } else if (event is ConversationLoadedEvent) {
      // Update current profile from conversation or keep existing
      final profileToUse = event.conversation.profileName ?? state.currentProfile;
      if (_replyActive) {
        _replyConversationId ??= event.conversation.id;
        // The server reports only on the conversation that is open.
        if (_replyConversationId != event.conversation.id) _endReply();
      }
      // A new chat is loaded while its first reply already arrives.
      final midReply =
          state.streaming && _streamingConversationId == event.conversation.id;
      final loaded = _mapMessages(event.conversation.messages);
      // Left while Luna was answering, and the answer is not there yet.
      final stillRunning = _leftRunning.remove(event.conversation.id) &&
          !midReply &&
          loaded.isNotEmpty &&
          loaded.last.bubbleType != BubbleType.assistant;
      if (stillRunning) {
        _streamingConversationId = event.conversation.id;
        _currentAssistantBubbleId = null;
        wsClient.setStreaming(true);
      } else if (!midReply) {
        _streamingConversationId = null;
        _mayBeRunning = event.conversation.id;
      }
      state = state.copyWith(
        activeConversation: event.conversation,
        pane: ActivePane.chat,
        chatMessages: midReply ? _withReply(loaded) : loaded,
        streaming: midReply || stillRunning,
        error: null,
        currentProfile: profileToUse, // Track server's current profile
      );
      
      // Handle pending retry input - populate input field after truncation
      if (_pendingRetryInput != null) {
        final inputText = _pendingRetryInput!;
        _pendingRetryInput = null;
        debugPrint('Restoring retry input text: ${inputText.length} chars');
        // Notify UI to populate input field
        onRetryInputReady?.call(inputText);
      }
    } else if (event is ConversationCreatedEvent) {
      wsClient.send(ClientCommand.loadConversation(event.conversationId));
    } else if (event is MessageAcceptedEvent) {
      // Replace the last user message's temp id with the server-assigned message_id (fixes "retry from here")
      final messages = [...state.chatMessages];
      final lastUserIndex = messages.lastIndexWhere((m) => m.role == 'user');
      if (lastUserIndex >= 0) {
        messages[lastUserIndex] = messages[lastUserIndex].copyWith(id: event.messageId);
        state = state.copyWith(chatMessages: messages);
      }
    } else if (event is StreamingStartedEvent) {
      _resumeReply();
      _currentAssistantBubbleId = null; // Reset for new streaming session
      wsClient.setStreaming(true); // Extend timeout and disable health checks during streaming
      _streamingConversationId = event.conversationId;
      state = state.copyWith(streaming: true);
    } else if (event is AssistantDeltaEvent) {
      _resumeReply();
      _applyAssistantDelta(event.chunk);
    } else if (event is ReasoningContentDeltaEvent) {
      _applyReasoningContentDelta(event.chunk);
    } else if (event is AssistantCompleteEvent) {
      _completeAssistant(event.content, event.reasoningContent);
    } else if (event is ToolPlannedEvent) {
      // Tools interrupt assistant stream - reset so next delta creates new bubble
      _currentAssistantBubbleId = null;
      _addToolRequestBubbles(event.tools);
    } else if (event is ToolStartedEvent) {
      _resumeReply();
      _updateToolRequest(event.toolCallId, 'running', event.name, event.paramsJson);
    } else if (event is ToolResultEvent) {
      _addToolResultBubble(event.toolCallId, event.name, event.resultJson);
    } else if (event is ToolErrorEvent) {
      _addToolErrorBubble(event.toolCallId, event.name, event.error);
    } else if (event is ConversationCompleteEvent) {
      wsClient.setStreaming(false); // Resume normal health checks
      if (state.backgrounded) {
        unawaited(
          notifications.showResponseNotification(
            title: state.activeConversation?.title ?? 'Luna Chat',
            body: _latestAssistantText(),
          ),
        );
      }
      state = state.copyWith(streaming: false);
      _endReply();
      wsClient.send(ClientCommand.listConversations(
        includeInternal: state.showInternal,
      ));
    } else if (event is ProfileChangedEvent) {
      ref.read(serverConfigProvider.notifier).updateProfile(event.profile);
      // Ensure the new profile is in the available profiles list
      final profiles = state.availableProfiles.toSet();
      profiles.add(event.profile);
      state = state.copyWith(
        availableProfiles: profiles.toList(),
        currentProfile: event.profile, // Update current server profile
      );
    } else if (event is ProfilesListEvent) {
      final config = ref.read(serverConfigProvider);
      final currentProfile = config.profile;
      final profiles = event.profiles.toSet();
      profiles.add(currentProfile); // Ensure current profile is always included

      state = state.copyWith(
        availableProfiles: profiles.toList(),
        defaultProfile: event.defaultProfile,
      );
      
      // Ensure the saved profile is set after receiving profiles list
      // This handles the case where profiles list arrives before HealthOkEvent
      _ensureProfileIsSet(null);
    } else if (event is ConversationDeletedEvent) {
      // Remove deleted conversation from list
      final updated = state.conversations
          .where((c) => c.id != event.conversationId)
          .toList();
      // If deleted conversation was active, clear it
      final activeConv = state.activeConversation?.id == event.conversationId
          ? null
          : state.activeConversation;
      state = state.copyWith(
        conversations: updated,
        activeConversation: activeConv,
        chatMessages: activeConv == null ? [] : state.chatMessages,
      );
    } else if (event is ConversationRenamedEvent) {
      final updated = state.conversations.map((c) {
        if (c.id == event.conversationId) {
          return ConversationSummary(
            id: c.id,
            title: event.title,
            lastMessagePreview: c.lastMessagePreview,
            updatedAt: c.updatedAt,
            internal: c.internal,
          );
        }
        return c;
      }).toList();
      ConversationView? activeConv = state.activeConversation;
      if (activeConv != null && activeConv.id == event.conversationId) {
        activeConv = ConversationView(
          id: activeConv.id,
          title: event.title,
          createdAt: activeConv.createdAt,
          updatedAt: activeConv.updatedAt,
          messages: activeConv.messages,
          profileName: activeConv.profileName,
          internal: activeConv.internal,
        );
      }
      state = state.copyWith(
        conversations: updated,
        activeConversation: activeConv,
      );
    } else if (event is ConversationInternalChangedEvent) {
      final updated = state.conversations.map((c) {
        if (c.id == event.conversationId) {
          return ConversationSummary(
            id: c.id,
            title: c.title,
            lastMessagePreview: c.lastMessagePreview,
            updatedAt: c.updatedAt,
            internal: event.internal,
          );
        }
        return c;
      }).toList();
      var conversations = updated;
      if (event.internal && !state.showInternal) {
        conversations =
            updated.where((c) => c.id != event.conversationId).toList();
      }
      ConversationView? activeConv = state.activeConversation;
      if (activeConv != null && activeConv.id == event.conversationId) {
        activeConv = ConversationView(
          id: activeConv.id,
          title: activeConv.title,
          createdAt: activeConv.createdAt,
          updatedAt: activeConv.updatedAt,
          messages: activeConv.messages,
          profileName: activeConv.profileName,
          internal: event.internal,
        );
      }
      state = state.copyWith(
        conversations: conversations,
        activeConversation: activeConv,
      );
    } else if (event is MemoriesListEvent) {
      state = state.copyWith(memories: event.memories);
    } else if (event is MemoryUpdatedEvent) {
      final memories = [...state.memories];
      final index = memories.indexWhere((m) => m.id == event.memory.id);
      if (index >= 0) {
        memories[index] = event.memory;
      } else {
        memories.add(event.memory);
      }
      state = state.copyWith(
        memories: memories,
        editingMemoryId: null,
      );
    } else if (event is MemoryDeletedEvent) {
      state = state.copyWith(
        memories: state.memories.where((m) => m.id != event.id).toList(),
        editingMemoryId:
            state.editingMemoryId == event.id ? null : state.editingMemoryId,
      );
    } else if (event is StreamingStoppedEvent) {
      wsClient.setStreaming(false); // Resume normal health checks
      state = state.copyWith(streaming: false);
      _endReply();
    } else if (event is DisconnectedEvent) {
      wsClient.setStreaming(false);
      _onConnectionLost();
      // Connection lost - preserve current screen but show error
      state = state.copyWith(
        connection: ConnectionStatus.error,
        // Don't change pane - keep user on current screen
        error: 'Connection to server lost. Please reconnect.',
      );
    }
  }

  /// [loaded] with the present turn as received so far. The server's copy of
  /// a reply in progress is behind, and has other message ids.
  List<ChatMessage> _withReply(List<ChatMessage> loaded) {
    bool isUser(ChatMessage m) => m.bubbleType == BubbleType.user;
    final current = state.chatMessages;
    final sentAt = current.lastIndexWhere(isUser);
    final loadedAt = loaded.lastIndexWhere(isUser);
    if (sentAt < 0 || loadedAt < 0) return current;
    return [
      ...loaded.take(loadedAt + 1),
      ...current.skip(sentAt + 1),
    ];
  }

  List<ChatMessage> _mapMessages(List<MessageView> messages) {
    final result = <ChatMessage>[];
    
    for (final m in messages) {
      final timestamp = DateTime.fromMillisecondsSinceEpoch(m.timestamp * 1000);
      
      if (m.toolCallId != null) {
        // Tool message - split into request and result bubbles
        // Add tool request bubble (with params)
        result.add(ChatMessage(
          id: '${m.toolCallId}_request',
          role: 'tool',
          content: '🧰 ${m.toolName ?? 'tool'}',
          timestamp: timestamp,
          bubbleType: BubbleType.toolRequest,
          toolCallId: m.toolCallId,
          toolName: m.toolName ?? 'tool',
          toolStatus: m.toolStatus ?? 'done',
          toolParams: m.toolParams,
        ));
        
        // Add tool result bubble (if has result or error)
        if (m.toolResult != null || m.toolStatus == 'error') {
          result.add(ChatMessage(
            id: '${m.toolCallId}_result',
            role: 'tool',
            content: '🧰 ${m.toolName ?? 'tool'}',
            timestamp: timestamp,
            bubbleType: BubbleType.toolResult,
            toolCallId: m.toolCallId,
            toolName: m.toolName ?? 'tool',
            toolStatus: m.toolStatus ?? 'done',
            toolResult: m.toolResult,
            toolError: m.toolStatus == 'error'
                ? (m.toolResult ?? m.toolParams)?.toString()
                : null,
          ));
        }
      } else if (m.isSummary) {
        // Summary message
        result.add(ChatMessage(
          id: m.id,
          role: m.role,
          content: m.content,
          timestamp: timestamp,
          bubbleType: BubbleType.summary,
          isSummary: true,
          summarizedCount: m.summarizedCount,
        ));
      } else {
        // Regular user/assistant message
        result.add(ChatMessage(
          id: m.id,
          role: m.role,
          content: m.content,
          timestamp: timestamp,
          bubbleType: m.role == 'user' ? BubbleType.user : BubbleType.assistant,
          reasoningContent: m.reasoningContent,
          attachments: m.attachments,
        ));
      }
    }
    
    return result;
  }

  void _appendUserMessage(String content) {
    _currentAssistantBubbleId = null; // Reset for new conversation turn
    final entry = ChatMessage(
      id: DateTime.now().microsecondsSinceEpoch.toString(),
      role: 'user',
      content: content,
      timestamp: DateTime.now(),
      bubbleType: BubbleType.user,
    );
    state = state.copyWith(
      chatMessages: [...state.chatMessages, entry],
    );
  }

  void _applyAssistantDelta(String chunk) {
    final messages = [...state.chatMessages];
    
    // Find existing bubble by our tracked ID, or create new one
    if (_currentAssistantBubbleId != null) {
      final idx = messages.indexWhere((m) => m.id == _currentAssistantBubbleId);
      if (idx >= 0) {
        // Append to existing bubble
        final existing = messages[idx];
        messages[idx] = existing.copyWith(
          content: '${existing.content}$chunk',
          isStreaming: true,
        );
        state = state.copyWith(chatMessages: messages);
        return;
      }
    }
    
    // Create new assistant bubble
    final newId = DateTime.now().microsecondsSinceEpoch.toString();
    _currentAssistantBubbleId = newId;
    messages.add(ChatMessage(
      id: newId,
      role: 'assistant',
      content: chunk,
      timestamp: DateTime.now(),
      bubbleType: BubbleType.assistant,
      isStreaming: true,
    ));
    state = state.copyWith(chatMessages: messages);
  }

  void _applyReasoningContentDelta(String chunk) {
    final messages = [...state.chatMessages];
    
    // Find existing bubble by our tracked ID
    if (_currentAssistantBubbleId != null) {
      final idx = messages.indexWhere((m) => m.id == _currentAssistantBubbleId);
      if (idx >= 0) {
        // Append to existing reasoning content
        final existing = messages[idx];
        final currentReasoning = existing.reasoningContent ?? '';
        messages[idx] = existing.copyWith(
          reasoningContent: '$currentReasoning$chunk',
          isStreaming: true,
        );
        state = state.copyWith(chatMessages: messages);
        return;
      }
    }
    
    // If no assistant bubble exists yet, create one with reasoning content
    // This shouldn't normally happen, but handle it gracefully
    final newId = DateTime.now().microsecondsSinceEpoch.toString();
    _currentAssistantBubbleId = newId;
    messages.add(ChatMessage(
      id: newId,
      role: 'assistant',
      content: '',
      timestamp: DateTime.now(),
      bubbleType: BubbleType.assistant,
      isStreaming: true,
      reasoningContent: chunk,
    ));
    state = state.copyWith(chatMessages: messages);
  }

  void _completeAssistant(String content, String? reasoningContent) {
    final messages = [...state.chatMessages];
    
    // Find our tracked bubble or the last assistant bubble
    if (_currentAssistantBubbleId != null) {
      final idx = messages.indexWhere((m) => m.id == _currentAssistantBubbleId);
      if (idx >= 0) {
        messages[idx] = messages[idx].copyWith(
          content: content,
          isStreaming: false,
          reasoningContent: reasoningContent,
        );
        state = state.copyWith(chatMessages: messages);
        return;
      }
    }
    
    // Fallback: update last assistant or create new
    final lastAssistantIdx = messages.lastIndexWhere(
      (m) => m.bubbleType == BubbleType.assistant,
    );
    if (lastAssistantIdx >= 0) {
      messages[lastAssistantIdx] = messages[lastAssistantIdx].copyWith(
        content: content,
        isStreaming: false,
      );
    } else {
      messages.add(ChatMessage(
        id: DateTime.now().microsecondsSinceEpoch.toString(),
        role: 'assistant',
        content: content,
        timestamp: DateTime.now(),
        bubbleType: BubbleType.assistant,
        isStreaming: false,
      ));
    }
    state = state.copyWith(chatMessages: messages);
  }

  /// Add tool request bubbles when tools are planned
  void _addToolRequestBubbles(List<PlannedToolView> plans) {
    final messages = [...state.chatMessages];
    for (final plan in plans) {
      messages.add(ChatMessage(
        id: '${plan.id}_request',
        role: 'tool',
        content: '🧰 ${plan.name}',
        timestamp: DateTime.now(),
        bubbleType: BubbleType.toolRequest,
        toolCallId: plan.id,
        toolName: plan.name,
        toolStatus: 'planned',
        toolParams: plan.paramsJson,
      ));
    }
    state = state.copyWith(chatMessages: messages);
  }

  /// Update tool request bubble when tool starts running
  void _updateToolRequest(
    String toolCallId,
    String status,
    String name,
    dynamic params,
  ) {
    final messages = [...state.chatMessages];
    final idx = messages.lastIndexWhere(
      (m) => m.toolCallId == toolCallId && m.bubbleType == BubbleType.toolRequest,
    );
    
    if (idx >= 0) {
      messages[idx] = messages[idx].copyWith(
        toolStatus: status,
        toolParams: params,
      );
    } else {
      // Tool wasn't planned - create request bubble now
      messages.add(ChatMessage(
        id: '${toolCallId}_request',
        role: 'tool',
        content: '🧰 $name',
        timestamp: DateTime.now(),
        bubbleType: BubbleType.toolRequest,
        toolCallId: toolCallId,
        toolName: name,
        toolStatus: status,
        toolParams: params,
      ));
    }
    state = state.copyWith(chatMessages: messages);
  }

  /// Add separate tool result bubble when tool completes
  void _addToolResultBubble(String toolCallId, String name, dynamic result) {
    final messages = [...state.chatMessages];
    
    // Update request bubble status to done
    final requestIdx = messages.lastIndexWhere(
      (m) => m.toolCallId == toolCallId && m.bubbleType == BubbleType.toolRequest,
    );
    if (requestIdx >= 0) {
      messages[requestIdx] = messages[requestIdx].copyWith(toolStatus: 'done');
    }
    
    // Add result bubble
    messages.add(ChatMessage(
      id: '${toolCallId}_result',
      role: 'tool',
      content: '🧰 $name',
      timestamp: DateTime.now(),
      bubbleType: BubbleType.toolResult,
      toolCallId: toolCallId,
      toolName: name,
      toolStatus: 'done',
      toolResult: result,
    ));
    state = state.copyWith(chatMessages: messages);
  }

  /// Add tool error bubble
  void _addToolErrorBubble(String toolCallId, String name, String error) {
    final messages = [...state.chatMessages];
    
    // Update request bubble status to error
    final requestIdx = messages.lastIndexWhere(
      (m) => m.toolCallId == toolCallId && m.bubbleType == BubbleType.toolRequest,
    );
    if (requestIdx >= 0) {
      messages[requestIdx] = messages[requestIdx].copyWith(toolStatus: 'error');
    }
    
    // Add error result bubble
    messages.add(ChatMessage(
      id: '${toolCallId}_error',
      role: 'tool',
      content: '🧰 $name',
      timestamp: DateTime.now(),
      bubbleType: BubbleType.toolResult,
      toolCallId: toolCallId,
      toolName: name,
      toolStatus: 'error',
      toolError: error,
    ));
    state = state.copyWith(chatMessages: messages);
  }

  String _latestAssistantText() {
    final lastAssistant = state.chatMessages.lastWhere(
      (m) => m.bubbleType == BubbleType.assistant,
      orElse: () => ChatMessage(
        id: 'noop',
        role: 'assistant',
        content: 'Ready to help',
        timestamp: DateTime.fromMillisecondsSinceEpoch(0),
        bubbleType: BubbleType.assistant,
      ),
    );
    return lastAssistant.content;
  }
}

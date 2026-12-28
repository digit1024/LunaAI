import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:http/http.dart' as http;

import '../core/config/server_config.dart';
import '../data/http/file_client.dart'
    show FileAttachment, FileClient, mimeTypeFromExtension;
import '../data/http/mcp_client.dart';
import '../data/http/mcp_dto.dart';
import '../data/http/server_transport.dart';
import '../data/ws/luna_ws_client.dart';
import '../data/ws/ws_dto.dart';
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
      unawaited(_guard.stopConnectionGuard());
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
  bool _waitingForResponse = false;
  bool _connecting = false;
  bool _isUploading = false;
  
  /// Tracks current assistant bubble ID for streaming
  /// Reset when tools interrupt or new turn starts
  String? _currentAssistantBubbleId;
  
  /// Pending retry input text - stored when user clicks retry on a message
  /// Will be populated into the input field after conversation reloads
  String? _pendingRetryInput;
  
  /// Callback to populate input field after retry truncation
  void Function(String)? onRetryInputReady;

  static const int _maxConnectionAttempts = 3;
  static const Duration _connectionRetryDelay = Duration(seconds: 2);
  static const int _memoriesListLimit = 100;

  Future<void> init() async {
    if (_initialized) return;
    _initialized = true;
    await notifications.init();
    await guard.init();
    // Wait for saved config to load before auto-connecting
    await ref.read(serverConfigProvider.notifier).ensureLoaded();
    // Auto-connect on startup
    unawaited(connect());
  }

  /// Attempts to connect up to [_maxConnectionAttempts] times.
  /// Shows "connecting" screen with attempt count.
  /// Falls back to setup screen if all attempts fail.
  /// 
  /// [silent] - If true, preserves current pane and doesn't show connecting screen.
  ///            Used for background reconnections to avoid disrupting user experience.
  Future<void> connect({bool silent = false}) async {
    if (_connecting) return; // Prevent concurrent connect calls
    _connecting = true;
    await ref.read(serverConfigProvider.notifier).ensureLoaded();

    // First run: ask for the server instead of trying to reach one.
    if (ref.read(serverConfigProvider).problem != null) {
      _connecting = false;
      state = state.copyWith(
        pane: ActivePane.setup,
        connection: ConnectionStatus.error,
        error: null,
        connectionAttempt: 0,
      );
      return;
    }

    // Cancel any existing subscription to prevent duplicates
    await _subscription?.cancel();
    _subscription = null;

    final config = ref.read(serverConfigProvider);
    final currentPane = state.pane; // Preserve current pane for silent mode
    final wasInChat = state.pane == ActivePane.chat;
    final activeConversationId = state.activeConversation?.id; // Preserve active conversation
    Object? lastError;

    for (int attempt = 1; attempt <= _maxConnectionAttempts; attempt++) {
      // Only change pane to connecting if not in silent mode and not already on a meaningful screen
      if (!silent && (currentPane == ActivePane.setup || currentPane == ActivePane.connecting)) {
        state = state.copyWith(
          pane: ActivePane.connecting,
          error: null,
          connectionAttempt: attempt,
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
          error: null,
          connectionAttempt: attempt,
        );
      }

      try {
        await wsClient.connect(config);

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
        debugPrint('Connection attempt $attempt failed: $e');
        lastError = e;

        if (attempt < _maxConnectionAttempts) {
          // Wait before retry
          await Future<void>.delayed(_connectionRetryDelay);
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
            : 'Could not connect after $_maxConnectionAttempts attempts.\n'
                'Please check server settings and try again.',
        connectionAttempt: 0,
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
    wsClient.send(ClientCommand.resumeAgent(convId));
    state = state.copyWith(infoMessage: 'Resume agent requested.');
  }

  void stopStreaming({String? conversationId}) {
    wsClient.send(ClientCommand.stopStreaming(conversationId: conversationId));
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

  void openSetup() {
    state = state.copyWith(pane: ActivePane.setup);
  }

  /// Clear the info toast message after it has been shown.
  void clearInfoMessage() {
    state = state.copyWith(infoMessage: null);
  }

  void openSettings() {
    state = state.copyWith(pane: ActivePane.setup);
  }

  void selectConversation(String id) {
    wsClient.send(ClientCommand.loadConversation(id));
    state = state.copyWith(pane: ActivePane.chat);
  }

  void setBackgrounded(bool value) {
    state = state.copyWith(backgrounded: value);
  }

  /// Check connection health and reconnect if needed
  /// Called when app resumes from background
  /// Uses silent reconnection to preserve UI state
  Future<void> checkAndReconnect() async {
    // Check both WebSocket client state and app state
    // Connection might be dead even if channel exists (e.g., OS closed it)
    final isConnected = wsClient.isConnected && 
                       state.connection == ConnectionStatus.online;
    
    if (isConnected) {
      // Verify connection is actually alive with a health check
      wsClient.send(ClientCommand.healthCheck());
      // Ensure guard is running to keep connection alive
      unawaited(guard.startConnectionGuard());
      // Connection appears alive, no need to reconnect
      return;
    }
    
    // Connection appears dead - attempt silent reconnection
    // This preserves the current pane and doesn't disrupt the user experience
    debugPrint('Connection lost, attempting silent reconnect...');
    final wasInChat = state.pane == ActivePane.chat;
    final activeConversationId = state.activeConversation?.id;
    
    await connect(silent: true);
    
    // After reconnect, if we were in a chat, re-subscribe to that conversation
    // so we receive any in-flight stream (broadcast) and stay in sync
    if (wasInChat && activeConversationId != null) {
      debugPrint('Re-subscribing to conversation after reconnect: $activeConversationId');
      wsClient.send(ClientCommand.loadConversation(activeConversationId));
    }
  }

  Future<void> startNewConversation() async {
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
    await guard.ensureStarted('Streaming reply');
    _waitingForResponse = true;
    wsClient.send(ClientCommand.sendMessage(
      conversationId: conversationId,
      content: trimmed,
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
    await guard.ensureStarted('Streaming reply');
    _waitingForResponse = true;
    wsClient.send(ClientCommand.sendMessage(
      conversationId: conversationId,
      content: content,
      attachmentIds: hasFiles ? stagedFiles.map((f) => f.fileId).toList() : null,
      internal: conversationId == null && state.newChatInternal ? true : null,
      voiceMode: voiceMode,
      interruptedReply: interruptedReply,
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

  void stopVoiceMode() {
    if (!state.isVoiceModeActive) return;
    state = state.copyWith(
      isVoiceModeActive: false,
      voiceModeState: VoiceModeState.idle,
      voiceModeError: null,
    );
  }

  void setVoiceModeState(VoiceModeState newState) {
    if (!state.isVoiceModeActive) return;
    state = state.copyWith(voiceModeState: newState, voiceModeError: null);
  }

  void setVoiceModeError(String message) {
    if (!state.isVoiceModeActive) return;
    state = state.copyWith(
      voiceModeState: VoiceModeState.error,
      voiceModeError: message,
    );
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

  void _handleEvent(ServerEvent event) {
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
      );
      // Start connection guard to keep connection alive
      unawaited(guard.startConnectionGuard());
      // Only send listConversations if we're changing to conversations pane
      // Don't auto-load conversation if user is already in a chat
      if (shouldChangePane) {
        wsClient.send(ClientCommand.listConversations(
          limit: 10,
          includeInternal: state.showInternal,
        ));
      }
    } else if (event is ErrorEvent) {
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
          streaming: false,
        );
      }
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
          state.pane != ActivePane.chat && 
          updatedConversations.isNotEmpty) {
        wsClient.send(ClientCommand.loadConversation(updatedConversations.first.id));
      }
    } else if (event is SearchResultsEvent) {
      state = state.copyWith(searchResults: event.results);
    } else if (event is ConversationLoadedEvent) {
      // Update current profile from conversation or keep existing
      final profileToUse = event.conversation.profileName ?? state.currentProfile;
      state = state.copyWith(
        activeConversation: event.conversation,
        pane: ActivePane.chat,
        chatMessages: _mapMessages(event.conversation.messages),
        streaming: false,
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
      _currentAssistantBubbleId = null; // Reset for new streaming session
      wsClient.setStreaming(true); // Extend timeout and disable health checks during streaming
      state = state.copyWith(streaming: true);
    } else if (event is AssistantDeltaEvent) {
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
      _updateToolRequest(event.toolCallId, 'running', event.name, event.paramsJson);
    } else if (event is ToolResultEvent) {
      _addToolResultBubble(event.toolCallId, event.name, event.resultJson);
    } else if (event is ToolErrorEvent) {
      _addToolErrorBubble(event.toolCallId, event.name, event.error);
    } else if (event is ConversationCompleteEvent) {
      _waitingForResponse = false;
      wsClient.setStreaming(false); // Resume normal health checks
      // Don't stop guard here - keep connection guard running
      // The guard.ensureStarted() for streaming will be replaced by connection guard
      // Connection guard continues to keep connection alive
      if (state.backgrounded) {
        unawaited(
          notifications.showResponseNotification(
            title: state.activeConversation?.title ?? 'Luna Chat',
            body: _latestAssistantText(),
          ),
        );
      }
      state = state.copyWith(streaming: false);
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
    } else if (event is DisconnectedEvent) {
      // Stop connection guard when disconnected
      unawaited(guard.stopConnectionGuard());
      // Connection lost - preserve current screen but show error
      state = state.copyWith(
        connection: ConnectionStatus.error,
        // Don't change pane - keep user on current screen
        error: 'Connection to server lost. Please reconnect.',
      );
    }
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

import 'package:equatable/equatable.dart';

import '../data/http/file_client.dart';
import '../data/http/mcp_dto.dart';
import 'mcp_oauth.dart';
import '../data/ws/ws_dto.dart';

enum ConnectionStatus { connecting, online, error }

enum ActivePane { setup, connecting, conversations, chat, memories, settings, mcp }

enum VoiceModeState { idle, listening, transcribing, thinking, speaking, error }

/// Legacy enum kept for the Wear UI.
@Deprecated('Use VoiceModeState')
enum DialogModeState { listening, processing, speaking }

const Object _voiceErrorUnset = Object();

/// Bubble types for simplified display logic
enum BubbleType {
  user,        // User message
  assistant,   // Assistant text content
  toolRequest, // Tool call with parameters (when tool starts)
  toolResult,  // Tool result (when tool completes)
  summary,      // Summary of previous messages
}

class ChatMessage extends Equatable {
  final String id;
  final String role;
  final String content;
  final bool isStreaming;
  final DateTime timestamp;
  final BubbleType bubbleType;
  final String? toolCallId;   // For tool bubbles
  final String? toolName;     // For tool bubbles
  final String? toolStatus;   // planned, running, done, error
  final dynamic toolParams;   // For toolRequest bubbles
  final dynamic toolResult;   // For toolResult bubbles
  final String? toolError;    // For error state
  final String? reasoningContent; // For DeepSeek thinking/reasoning content
  final bool isSummary; // True if this message is a summary
  final int? summarizedCount; // Count of messages summarized
  final List<AttachmentView> attachments; // File attachments (user turns)

  const ChatMessage({
    required this.id,
    required this.role,
    required this.content,
    required this.timestamp,
    required this.bubbleType,
    this.isStreaming = false,
    this.toolCallId,
    this.toolName,
    this.toolStatus,
    this.toolParams,
    this.toolResult,
    this.toolError,
    this.reasoningContent,
    this.isSummary = false,
    this.summarizedCount,
    this.attachments = const [],
  });

  ChatMessage copyWith({
    String? id,
    String? role,
    String? content,
    bool? isStreaming,
    DateTime? timestamp,
    BubbleType? bubbleType,
    String? toolCallId,
    String? toolName,
    String? toolStatus,
    Object? toolParams = _unset,
    Object? toolResult = _unset,
    Object? toolError = _unset,
    String? reasoningContent,
    bool? isSummary,
    int? summarizedCount,
    List<AttachmentView>? attachments,
  }) {
    return ChatMessage(
      id: id ?? this.id,
      role: role ?? this.role,
      content: content ?? this.content,
      timestamp: timestamp ?? this.timestamp,
      bubbleType: bubbleType ?? this.bubbleType,
      isStreaming: isStreaming ?? this.isStreaming,
      toolCallId: toolCallId ?? this.toolCallId,
      toolName: toolName ?? this.toolName,
      toolStatus: toolStatus ?? this.toolStatus,
      toolParams: identical(toolParams, _unset) ? this.toolParams : toolParams,
      toolResult: identical(toolResult, _unset) ? this.toolResult : toolResult,
      toolError: identical(toolError, _unset) ? this.toolError : toolError as String?,
      reasoningContent: reasoningContent ?? this.reasoningContent,
      isSummary: isSummary ?? this.isSummary,
      summarizedCount: summarizedCount ?? this.summarizedCount,
      attachments: attachments ?? this.attachments,
    );
  }

  static const Object _unset = Object();

  @override
  List<Object?> get props => [
        id,
        role,
        content,
        isStreaming,
        timestamp,
        bubbleType,
        toolCallId,
        toolName,
        toolStatus,
        toolParams,
        toolResult,
        toolError,
        reasoningContent,
        isSummary,
        summarizedCount,
      ];
}

/// Legacy ToolCallChip - kept for backwards compatibility with loaded messages
/// New code should use ChatMessage with BubbleType.toolRequest/toolResult
class ToolCallChip extends Equatable {
  static const Object _unset = Object();

  final String id;
  final String name;
  final String status;
  final dynamic params;
  final dynamic result;
  final String? error;

  const ToolCallChip({
    required this.id,
    required this.name,
    required this.status,
    this.params,
    this.result,
    this.error,
  });

  ToolCallChip copyWith({
    String? status,
    Object? params = _unset,
    Object? result = _unset,
    Object? error = _unset,
  }) {
    return ToolCallChip(
      id: id,
      name: name,
      status: status ?? this.status,
      params: identical(params, _unset) ? this.params : params,
      result: identical(result, _unset) ? this.result : result,
      error: identical(error, _unset) ? this.error : error as String?,
    );
  }

  @override
  List<Object?> get props => [id, name, status, params, result, error];
}

class AppState extends Equatable {
  static const Object _infoMessageUnset = Object();

  final ConnectionStatus connection;
  final ActivePane pane;
  final List<ConversationSummary> conversations;
  final List<SearchResult> searchResults;
  final String searchQuery;
  final ConversationView? activeConversation;
  final List<ChatMessage> chatMessages;
  final bool streaming;
  final bool backgrounded;
  final String? error;
  /// Informational message to show as toast (e.g. context truncation). Cleared after display.
  final String? infoMessage;
  final List<String> availableProfiles;
  final String defaultProfile;
  final String currentProfile; // Current server profile (from server, not config)
  final String staticToken; // Ephemeral token for static file URLs (from HealthOk)
  final int
      connectionAttempt; // Current attempt (1, 2, 3) or 0 if not connecting
  /// Connecting at the start of the app failed. The pane is [ActivePane.setup];
  /// the phone offers another try before it shows the settings.
  final bool startFailed;
  final bool isVoiceModeActive;
  final VoiceModeState voiceModeState;
  final String? voiceModeError;
  final List<FileAttachment> attachedFiles;
  final List<MemoryView> memories;
  final String memoriesSearch;
  final int? editingMemoryId;
  final List<MCPServerInfo> mcpServers;
  final Set<String> expandedMcpServers;
  /// OAuth sign-ins this app is driving, by server name.
  final Map<String, McpFlow> mcpFlows;
  /// Per-server error shown on the MCP card, by server name.
  final Map<String, McpCardError> mcpErrors;
  /// Inline "authorize to continue" cards in chats.
  final List<McpAuthPrompt> mcpAuthPrompts;
  /// When true, conversation list/search includes internal (transient) chats.
  final bool showInternal;
  /// Next new chat is created as internal/transient.
  final bool newChatInternal;

  const AppState({
    required this.connection,
    required this.pane,
    required this.conversations,
    required this.searchResults,
    required this.searchQuery,
    required this.activeConversation,
    required this.chatMessages,
    required this.streaming,
    required this.backgrounded,
    required this.error,
    required this.infoMessage,
    required this.availableProfiles,
    required this.defaultProfile,
    required this.currentProfile,
    required this.staticToken,
    required this.connectionAttempt,
    this.startFailed = false,
    required this.isVoiceModeActive,
    required this.voiceModeState,
    this.voiceModeError,
    required this.attachedFiles,
    required this.memories,
    required this.memoriesSearch,
    required this.editingMemoryId,
    required this.mcpServers,
    required this.expandedMcpServers,
    this.mcpFlows = const {},
    this.mcpErrors = const {},
    this.mcpAuthPrompts = const [],
    required this.showInternal,
    required this.newChatInternal,
  });

  factory AppState.initial() => const AppState(
        connection: ConnectionStatus.connecting,
        pane: ActivePane.connecting, // Start with connecting screen
        conversations: [],
        searchResults: [],
        searchQuery: '',
        activeConversation: null,
        chatMessages: [],
        streaming: false,
        backgrounded: false,
        error: null,
        infoMessage: null,
        availableProfiles: [],
        defaultProfile: '',
        currentProfile: '',
        staticToken: '',
        connectionAttempt: 0,
        isVoiceModeActive: false,
        voiceModeState: VoiceModeState.idle,
        voiceModeError: null,
        attachedFiles: [],
        memories: [],
        memoriesSearch: '',
        editingMemoryId: null,
        mcpServers: [],
        expandedMcpServers: {},
        showInternal: false,
        newChatInternal: false,
      );

  /// An empty chat; the server hears of it with the first message.
  AppState withNewChat() => AppState(
        connection: connection,
        pane: ActivePane.chat,
        conversations: conversations,
        searchResults: searchResults,
        searchQuery: searchQuery,
        activeConversation: null,
        chatMessages: const [],
        streaming: false,
        backgrounded: backgrounded,
        error: null,
        infoMessage: infoMessage,
        availableProfiles: availableProfiles,
        defaultProfile: defaultProfile,
        currentProfile: currentProfile,
        staticToken: staticToken,
        connectionAttempt: connectionAttempt,
        startFailed: false,
        isVoiceModeActive: isVoiceModeActive,
        voiceModeState: voiceModeState,
        voiceModeError: voiceModeError,
        attachedFiles: const [],
        memories: memories,
        memoriesSearch: memoriesSearch,
        editingMemoryId: editingMemoryId,
        mcpServers: mcpServers,
        expandedMcpServers: expandedMcpServers,
        mcpFlows: mcpFlows,
        mcpErrors: mcpErrors,
        mcpAuthPrompts: mcpAuthPrompts,
        showInternal: showInternal,
        newChatInternal: newChatInternal,
      );

  AppState copyWith({
    ConnectionStatus? connection,
    ActivePane? pane,
    List<ConversationSummary>? conversations,
    List<SearchResult>? searchResults,
    String? searchQuery,
    ConversationView? activeConversation,
    List<ChatMessage>? chatMessages,
    bool? streaming,
    bool? backgrounded,
    String? error,
    Object? infoMessage = _infoMessageUnset,
    List<String>? availableProfiles,
    String? defaultProfile,
    String? currentProfile,
    String? staticToken,
    int? connectionAttempt,
    bool? startFailed,
    bool? isVoiceModeActive,
    VoiceModeState? voiceModeState,
    Object? voiceModeError = _voiceErrorUnset,
    List<FileAttachment>? attachedFiles,
    List<MemoryView>? memories,
    String? memoriesSearch,
    Object? editingMemoryId = _infoMessageUnset,
    List<MCPServerInfo>? mcpServers,
    Set<String>? expandedMcpServers,
    Map<String, McpFlow>? mcpFlows,
    Map<String, McpCardError>? mcpErrors,
    List<McpAuthPrompt>? mcpAuthPrompts,
    bool? showInternal,
    bool? newChatInternal,
  }) {
    return AppState(
      connection: connection ?? this.connection,
      pane: pane ?? this.pane,
      conversations: conversations ?? this.conversations,
      searchResults: searchResults ?? this.searchResults,
      searchQuery: searchQuery ?? this.searchQuery,
      activeConversation: activeConversation ?? this.activeConversation,
      chatMessages: chatMessages ?? this.chatMessages,
      streaming: streaming ?? this.streaming,
      backgrounded: backgrounded ?? this.backgrounded,
      error: error,
      infoMessage: identical(infoMessage, _infoMessageUnset)
          ? this.infoMessage
          : infoMessage as String?,
      availableProfiles: availableProfiles ?? this.availableProfiles,
      defaultProfile: defaultProfile ?? this.defaultProfile,
      currentProfile: currentProfile ?? this.currentProfile,
      staticToken: staticToken ?? this.staticToken,
      connectionAttempt: connectionAttempt ?? this.connectionAttempt,
      startFailed: startFailed ?? this.startFailed,
      isVoiceModeActive: isVoiceModeActive ?? this.isVoiceModeActive,
      voiceModeState: voiceModeState ?? this.voiceModeState,
      voiceModeError: identical(voiceModeError, _voiceErrorUnset)
          ? this.voiceModeError
          : voiceModeError as String?,
      attachedFiles: attachedFiles ?? this.attachedFiles,
      memories: memories ?? this.memories,
      memoriesSearch: memoriesSearch ?? this.memoriesSearch,
      editingMemoryId: identical(editingMemoryId, _infoMessageUnset)
          ? this.editingMemoryId
          : editingMemoryId as int?,
      mcpServers: mcpServers ?? this.mcpServers,
      expandedMcpServers: expandedMcpServers ?? this.expandedMcpServers,
      mcpFlows: mcpFlows ?? this.mcpFlows,
      mcpErrors: mcpErrors ?? this.mcpErrors,
      mcpAuthPrompts: mcpAuthPrompts ?? this.mcpAuthPrompts,
      showInternal: showInternal ?? this.showInternal,
      newChatInternal: newChatInternal ?? this.newChatInternal,
    );
  }

  @override
  List<Object?> get props => [
        connection,
        pane,
        conversations,
        searchResults,
        searchQuery,
        activeConversation,
        chatMessages,
        streaming,
        backgrounded,
        error,
        infoMessage,
        availableProfiles,
        defaultProfile,
        currentProfile,
        staticToken,
        connectionAttempt,
        startFailed,
        isVoiceModeActive,
        voiceModeState,
        voiceModeError,
        attachedFiles,
        memories,
        memoriesSearch,
        editingMemoryId,
        mcpServers,
        expandedMcpServers,
        mcpFlows,
        mcpErrors,
        mcpAuthPrompts,
        showInternal,
        newChatInternal,
      ];
}

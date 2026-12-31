import 'dart:convert';

import '../http/mcp_dto.dart';

sealed class ServerEvent {
  const ServerEvent();

  /// The conversation whose reply this event reports on, or null.
  String? get replyConversationId => switch (this) {
        StreamingStartedEvent(:final conversationId) ||
        AssistantDeltaEvent(:final conversationId) ||
        ReasoningContentDeltaEvent(:final conversationId) ||
        AssistantCompleteEvent(:final conversationId) ||
        ToolPlannedEvent(:final conversationId) ||
        ToolStartedEvent(:final conversationId) ||
        ToolResultEvent(:final conversationId) ||
        ToolErrorEvent(:final conversationId) ||
        ConversationCompleteEvent(:final conversationId) ||
        StreamingStoppedEvent(:final conversationId) ||
        MessageAcceptedEvent(:final conversationId) =>
          conversationId,
        _ => null,
      };

  factory ServerEvent.fromJson(Map<String, dynamic> json) {
    switch (json['type']) {
      case 'health_ok':
        return HealthOkEvent(
          timestamp: json['timestamp'] as int? ?? 0,
          profile: json['profile'] as String? ?? '',
          staticToken: json['static_token'] as String? ?? '',
        );
      case 'error':
        return ErrorEvent(json['message'] as String? ?? 'Unknown error');
      case 'info':
        return InfoEvent(json['message'] as String? ?? '');
      case 'conversation_created':
        return ConversationCreatedEvent(json['conversation_id'] as String);
      case 'conversation_loaded':
        return ConversationLoadedEvent(
          ConversationView.fromJson(json['conversation']),
        );
      case 'conversations_list':
        return ConversationsListEvent(
          (json['conversations'] as List<dynamic>)
              .map((e) => ConversationSummary.fromJson(e))
              .toList(),
        );
      case 'search_results':
        return SearchResultsEvent(
          (json['results'] as List<dynamic>)
              .map((e) => SearchResult.fromJson(e))
              .toList(),
        );
      case 'profile_changed':
        return ProfileChangedEvent(json['profile'] as String);
      case 'profiles_list':
        return ProfilesListEvent(
          (json['profiles'] as List<dynamic>).map((e) => e as String).toList(),
          json['default_profile'] as String,
        );
      case 'message_accepted':
        return MessageAcceptedEvent(
          json['conversation_id'] as String,
          json['message_id'] as String,
        );
      case 'streaming_started':
        return StreamingStartedEvent(json['conversation_id'] as String);
      case 'assistant_delta':
        return AssistantDeltaEvent(
          json['conversation_id'] as String,
          json['chunk'] as String? ?? '',
          json['seq'] as int? ?? 0,
        );
      case 'reasoning_content_delta':
        return ReasoningContentDeltaEvent(
          json['conversation_id'] as String,
          json['chunk'] as String? ?? '',
        );
      case 'assistant_complete':
        return AssistantCompleteEvent(
          json['conversation_id'] as String,
          json['content'] as String? ?? '',
          json['reasoning_content'] as String?,
        );
      case 'tool_planned':
        return ToolPlannedEvent(
          json['conversation_id'] as String,
          (json['tools'] as List<dynamic>)
              .map((e) => PlannedToolView.fromJson(e))
              .toList(),
        );
      case 'tool_started':
        return ToolStartedEvent(
          json['conversation_id'] as String,
          json['tool_call_id'] as String,
          json['name'] as String? ?? 'tool',
          json['params_json'],
        );
      case 'tool_result':
        return ToolResultEvent(
          json['conversation_id'] as String,
          json['tool_call_id'] as String,
          json['name'] as String? ?? 'tool',
          json['result_json'],
        );
      case 'tool_error':
        return ToolErrorEvent(
          json['conversation_id'] as String,
          json['tool_call_id'] as String,
          json['name'] as String? ?? 'tool',
          json['error'] as String? ?? 'Tool error',
        );
      case 'conversation_complete':
        return ConversationCompleteEvent(json['conversation_id'] as String);
      case 'conversation_deleted':
        return ConversationDeletedEvent(json['conversation_id'] as String);
      case 'conversation_renamed':
        return ConversationRenamedEvent(
          conversationId: json['conversation_id'] as String,
          title: json['title'] as String? ?? '',
        );
      case 'conversation_internal_changed':
        return ConversationInternalChangedEvent(
          conversationId: json['conversation_id'] as String,
          internal: json['internal'] as bool? ?? false,
        );
      case 'memories_list':
        return MemoriesListEvent(
          (json['memories'] as List<dynamic>? ?? [])
              .map((e) => MemoryView.fromJson(e as Map<String, dynamic>))
              .toList(),
        );
      case 'memory_updated':
        return MemoryUpdatedEvent(
          MemoryView.fromJson(json['memory'] as Map<String, dynamic>),
        );
      case 'memory_deleted':
        return MemoryDeletedEvent(json['id'] as int);
      case 'streaming_stopped':
        return StreamingStoppedEvent(json['conversation_id'] as String);
      case 'client_tool_call':
        return ClientToolCallEvent(
          callId: json['call_id'] as String,
          name: json['name'] as String? ?? '',
          params: json['params_json'],
        );
      case 'client_tool_cancelled':
        return ClientToolCancelledEvent(json['call_id'] as String);
      case 'mcp_server_updated':
        final server = json['server'];
        if (server is Map<String, dynamic>) {
          return McpServerUpdatedEvent(MCPServerInfo.fromJson(server));
        }
        return UnknownEvent(jsonEncode(json));
      case 'mcp_server_removed':
        return McpServerRemovedEvent(json['name'] as String? ?? '');
      case 'mcp_auth_required':
        final conversationId = json['conversation_id'] as String?;
        final server = json['server'] as String?;
        if (conversationId == null || server == null) {
          return UnknownEvent(jsonEncode(json));
        }
        return McpAuthRequiredEvent(
          conversationId: conversationId,
          server: server,
          displayName: json['display_name'] as String?,
          tool: json['tool'] as String?,
          expired: json['status'] == 'auth_expired',
        );
      default:
        return UnknownEvent(jsonEncode(json));
    }
  }
}

class HealthOkEvent extends ServerEvent {
  final int timestamp;
  final String profile;
  final String staticToken;

  const HealthOkEvent({
    required this.timestamp,
    required this.profile,
    required this.staticToken,
  });
}

class ErrorEvent extends ServerEvent {
  final String message;
  const ErrorEvent(this.message);
}

class InfoEvent extends ServerEvent {
  final String message;
  const InfoEvent(this.message);
}

class ConversationCreatedEvent extends ServerEvent {
  final String conversationId;
  const ConversationCreatedEvent(this.conversationId);
}

class ConversationLoadedEvent extends ServerEvent {
  final ConversationView conversation;
  const ConversationLoadedEvent(this.conversation);
}

class ConversationsListEvent extends ServerEvent {
  final List<ConversationSummary> conversations;
  const ConversationsListEvent(this.conversations);
}

class SearchResultsEvent extends ServerEvent {
  final List<SearchResult> results;
  const SearchResultsEvent(this.results);
}

class ProfileChangedEvent extends ServerEvent {
  final String profile;
  const ProfileChangedEvent(this.profile);
}

class ProfilesListEvent extends ServerEvent {
  final List<String> profiles;
  final String defaultProfile;
  const ProfilesListEvent(this.profiles, this.defaultProfile);
}

class MessageAcceptedEvent extends ServerEvent {
  final String conversationId;
  final String messageId;
  const MessageAcceptedEvent(this.conversationId, this.messageId);
}

class StreamingStartedEvent extends ServerEvent {
  final String conversationId;
  const StreamingStartedEvent(this.conversationId);
}

class AssistantDeltaEvent extends ServerEvent {
  final String conversationId;
  final String chunk;
  final int seq;

  const AssistantDeltaEvent(this.conversationId, this.chunk, this.seq);
}

class ReasoningContentDeltaEvent extends ServerEvent {
  final String conversationId;
  final String chunk;

  const ReasoningContentDeltaEvent(this.conversationId, this.chunk);
}

class AssistantCompleteEvent extends ServerEvent {
  final String conversationId;
  final String content;
  final String? reasoningContent; // For DeepSeek thinking/reasoning content

  const AssistantCompleteEvent(this.conversationId, this.content, [this.reasoningContent]);
}

class ToolPlannedEvent extends ServerEvent {
  final String conversationId;
  final List<PlannedToolView> tools;

  const ToolPlannedEvent(this.conversationId, this.tools);
}

class ToolStartedEvent extends ServerEvent {
  final String conversationId;
  final String toolCallId;
  final String name;
  final dynamic paramsJson;

  const ToolStartedEvent(
    this.conversationId,
    this.toolCallId,
    this.name,
    this.paramsJson,
  );
}

class ToolResultEvent extends ServerEvent {
  final String conversationId;
  final String toolCallId;
  final String name;
  final dynamic resultJson;

  const ToolResultEvent(
    this.conversationId,
    this.toolCallId,
    this.name,
    this.resultJson,
  );
}

class ToolErrorEvent extends ServerEvent {
  final String conversationId;
  final String toolCallId;
  final String name;
  final String error;

  const ToolErrorEvent(
    this.conversationId,
    this.toolCallId,
    this.name,
    this.error,
  );
}

class ConversationCompleteEvent extends ServerEvent {
  final String conversationId;
  const ConversationCompleteEvent(this.conversationId);
}

class UnknownEvent extends ServerEvent {
  final String payload;
  const UnknownEvent(this.payload);
}

class ConversationDeletedEvent extends ServerEvent {
  final String conversationId;
  const ConversationDeletedEvent(this.conversationId);
}

class StreamingStoppedEvent extends ServerEvent {
  final String conversationId;
  const StreamingStoppedEvent(this.conversationId);
}

class ConversationRenamedEvent extends ServerEvent {
  final String conversationId;
  final String title;

  const ConversationRenamedEvent({
    required this.conversationId,
    required this.title,
  });
}

class ConversationInternalChangedEvent extends ServerEvent {
  final String conversationId;
  final bool internal;

  const ConversationInternalChangedEvent({
    required this.conversationId,
    required this.internal,
  });
}

class MemoriesListEvent extends ServerEvent {
  final List<MemoryView> memories;

  const MemoriesListEvent(this.memories);
}

class MemoryUpdatedEvent extends ServerEvent {
  final MemoryView memory;

  const MemoryUpdatedEvent(this.memory);
}

class MemoryDeletedEvent extends ServerEvent {
  final int id;

  const MemoryDeletedEvent(this.id);
}

/// The server wants this phone to do something; see lib/phone/.
class ClientToolCallEvent extends ServerEvent {
  final String callId;
  final String name;
  final dynamic params;

  const ClientToolCallEvent({
    required this.callId,
    required this.name,
    required this.params,
  });
}

/// Nobody waits for the answer to that call any more.
class ClientToolCancelledEvent extends ServerEvent {
  final String callId;

  const ClientToolCancelledEvent(this.callId);
}

/// An MCP server entry changed (status, tools, sign-in).
class McpServerUpdatedEvent extends ServerEvent {
  final MCPServerInfo server;

  const McpServerUpdatedEvent(this.server);
}

/// An MCP server was removed from the config.
class McpServerRemovedEvent extends ServerEvent {
  final String name;

  const McpServerRemovedEvent(this.name);
}

/// A tool call in [conversationId] needs the user to sign in to [server].
class McpAuthRequiredEvent extends ServerEvent {
  final String conversationId;
  final String server;
  final String? displayName;
  final String? tool;

  /// `status: auth_expired` (otherwise `needs_auth`).
  final bool expired;

  const McpAuthRequiredEvent({
    required this.conversationId,
    required this.server,
    this.displayName,
    this.tool,
    this.expired = false,
  });

  String get label =>
      (displayName != null && displayName!.isNotEmpty) ? displayName! : server;
}

/// Emitted when the WebSocket connection is lost.
/// UI should handle this by showing reconnect option or trying to reconnect.
class DisconnectedEvent extends ServerEvent {
  const DisconnectedEvent();
}

class ConversationSummary {
  final String id;
  final String title;
  final String? lastMessagePreview;
  final int updatedAt;
  final bool internal;

  ConversationSummary({
    required this.id,
    required this.title,
    required this.lastMessagePreview,
    required this.updatedAt,
    this.internal = false,
  });

  factory ConversationSummary.fromJson(Map<String, dynamic> json) {
    return ConversationSummary(
      id: json['id'] as String,
      title: json['title'] as String? ?? 'Conversation',
      lastMessagePreview: json['last_message_preview'] as String?,
      updatedAt: json['updated_at'] as int? ?? 0,
      internal: json['internal'] as bool? ?? false,
    );
  }
}

class SearchResult {
  final String conversationId;
  final String conversationTitle;
  final String snippet;
  final int timestamp;
  final double rank;

  SearchResult({
    required this.conversationId,
    this.conversationTitle = '',
    required this.snippet,
    required this.timestamp,
    required this.rank,
  });

  factory SearchResult.fromJson(Map<String, dynamic> json) {
    return SearchResult(
      conversationId: json['conversation_id'] as String,
      conversationTitle: json['conversation_title'] as String? ?? '',
      snippet: json['snippet'] as String? ?? '',
      timestamp: json['timestamp'] as int? ?? 0,
      rank: (json['rank'] as num?)?.toDouble() ?? 0,
    );
  }
}

class MemoryView {
  final int id;
  final String content;
  final String? category;
  final int importance;
  final int createdAt;
  final int updatedAt;

  MemoryView({
    required this.id,
    required this.content,
    this.category,
    required this.importance,
    required this.createdAt,
    required this.updatedAt,
  });

  factory MemoryView.fromJson(Map<String, dynamic> json) {
    return MemoryView(
      id: json['id'] as int,
      content: json['content'] as String? ?? '',
      category: json['category'] as String?,
      importance: json['importance'] as int? ?? 5,
      createdAt: json['created_at'] as int? ?? 0,
      updatedAt: json['updated_at'] as int? ?? 0,
    );
  }
}

class ConversationView {
  final String id;
  final String title;
  final int createdAt;
  final int updatedAt;
  final List<MessageView> messages;
  final String? profileName;
  final bool internal;

  ConversationView({
    required this.id,
    required this.title,
    required this.createdAt,
    required this.updatedAt,
    required this.messages,
    this.profileName,
    this.internal = false,
  });

  factory ConversationView.fromJson(Map<String, dynamic> json) {
    return ConversationView(
      id: json['id'] as String,
      title: json['title'] as String? ?? 'Conversation',
      createdAt: json['created_at'] as int? ?? 0,
      updatedAt: json['updated_at'] as int? ?? 0,
      messages: (json['messages'] as List<dynamic>? ?? [])
          .map((entry) => MessageView.fromJson(entry))
          .toList(),
      profileName: json['profile_name'] as String?,
      internal: json['internal'] as bool? ?? false,
    );
  }
}

class MessageView {
  final String id;
  final String role;
  final String content;
  final int timestamp;
  final String? toolCallId;
  final String? toolName;
  final String? toolStatus;
  final dynamic toolParams;
  final dynamic toolResult;
  final String? reasoningContent; // For DeepSeek thinking/reasoning content
  final bool isSummary; // True if this message is a summary of previous messages
  final int? summarizedCount; // Count of messages summarized
  final List<AttachmentView> attachments;

  MessageView({
    required this.id,
    required this.role,
    required this.content,
    required this.timestamp,
    this.toolCallId,
    this.toolName,
    this.toolStatus,
    this.toolParams,
    this.toolResult,
    this.reasoningContent,
    this.isSummary = false,
    this.summarizedCount,
    this.attachments = const [],
  });

  factory MessageView.fromJson(Map<String, dynamic> json) {
    return MessageView(
      id: json['id'] as String,
      role: json['role'] as String? ?? 'assistant',
      content: json['content'] as String? ?? '',
      timestamp: json['timestamp'] as int? ?? 0,
      toolCallId: json['tool_call_id'] as String?,
      toolName: json['tool_name'] as String?,
      toolStatus: json['tool_status'] as String?,
      toolParams: json['tool_params_json'],
      toolResult: json['tool_result_json'],
      reasoningContent: json['reasoning_content'] as String?,
      isSummary: json['is_summary'] as bool? ?? false,
      summarizedCount: json['summarized_count'] as int?,
      attachments: (json['attachments'] as List<dynamic>?)
              ?.map((e) => AttachmentView.fromJson(e as Map<String, dynamic>))
              .toList() ??
          const [],
    );
  }
}

/// File attachment descriptor (matches server `AttachmentView`).
class AttachmentView {
  final String uid;
  final String fileName;
  final String mimeType;
  final int fileSize;

  const AttachmentView({
    required this.uid,
    required this.fileName,
    required this.mimeType,
    required this.fileSize,
  });

  bool get isImage => mimeType.startsWith('image/');

  factory AttachmentView.fromJson(Map<String, dynamic> json) => AttachmentView(
        uid: json['uid'] as String? ?? '',
        fileName: json['file_name'] as String? ?? 'file',
        mimeType: json['mime_type'] as String? ?? '',
        fileSize: json['file_size'] as int? ?? 0,
      );
}

class PlannedToolView {
  final String id;
  final String name;
  final dynamic paramsJson;

  PlannedToolView({
    required this.id,
    required this.name,
    required this.paramsJson,
  });

  factory PlannedToolView.fromJson(Map<String, dynamic> json) {
    return PlannedToolView(
      id: json['id'] as String,
      name: json['name'] as String? ?? 'tool',
      paramsJson: json['params_json'],
    );
  }
}

class ClientCommand {
  final String type;
  final Map<String, dynamic> payload;

  ClientCommand(this.type, [Map<String, dynamic>? payload])
      : payload = payload ?? {};

  Map<String, dynamic> toJson() => {'type': type, ...payload};

  static ClientCommand healthCheck() => ClientCommand('health_check');
  static ClientCommand listConversations({
    int? offset,
    int? limit,
    bool? includeInternal,
  }) =>
      ClientCommand('list_conversations', {
        if (offset != null) 'offset': offset,
        if (limit != null) 'limit': limit,
        if (includeInternal != null) 'include_internal': includeInternal,
      });
  static ClientCommand search(String query, {bool? includeInternal}) =>
      ClientCommand('list_conversations', {
        'query': query,
        if (includeInternal != null) 'include_internal': includeInternal,
      });
  static ClientCommand loadConversation(String id) =>
      ClientCommand('load_conversation', {'conversation_id': id});
  static ClientCommand startConversation(String title, {bool? internal}) =>
      ClientCommand('start_conversation', {
        'title': title,
        if (internal != null) 'internal': internal,
      });
  static ClientCommand sendMessage({
    String? conversationId,
    required String content,
    List<String>? attachmentIds,
    bool? internal,
    bool voiceMode = false,
    String? interruptedReply,
    Map<String, dynamic>? phone,
  }) =>
      ClientCommand('send_message', {
        if (conversationId != null) 'conversation_id': conversationId,
        'content': content,
        if (attachmentIds != null && attachmentIds.isNotEmpty)
          'attachment_ids': attachmentIds,
        if (internal != null) 'internal': internal,
        // Spoken in voice mode: the server asks for a speech-friendly reply.
        if (voiceMode) 'voice_mode': true,
        // The user cut into the previous spoken reply after hearing this.
        if (interruptedReply != null) 'interrupted_reply': interruptedReply,
        // What this phone can do for the answer.
        if (phone != null) 'phone': phone,
      });
  static ClientCommand clientToolResult(
    String callId,
    String content, {
    bool isError = false,
  }) =>
      ClientCommand('client_tool_result', {
        'call_id': callId,
        'content': content,
        if (isError) 'is_error': true,
      });
  static ClientCommand changeProfile(String profile) =>
      ClientCommand('change_profile', {'profile': profile});
  static ClientCommand listProfiles() => ClientCommand('list_profiles');
  static ClientCommand deleteConversation(String conversationId) =>
      ClientCommand('delete_conversation', {'conversation_id': conversationId});
  static ClientCommand stopStreaming({String? conversationId}) =>
      ClientCommand('stop_streaming', {
        if (conversationId != null) 'conversation_id': conversationId,
      });
  
  /// Truncate conversation - delete all messages up to and including the specified message
  /// Used for retry/revert functionality
  static ClientCommand truncateConversation({
    required String conversationId,
    required String messageId,
  }) =>
      ClientCommand('truncate_conversation', {
        'conversation_id': conversationId,
        'message_id': messageId,
      });

  /// Manually summarize/compact a conversation's history.
  static ClientCommand summarizeConversation(String conversationId) =>
      ClientCommand('summarize_conversation', {
        'conversation_id': conversationId,
      });

  /// Resume the agentic loop without a new user message.
  static ClientCommand resumeAgent(String conversationId) =>
      ClientCommand('resume_agent', {
        'conversation_id': conversationId,
      });

  static ClientCommand renameConversation(String conversationId, String title) =>
      ClientCommand('rename_conversation', {
        'conversation_id': conversationId,
        'title': title,
      });

  static ClientCommand setConversationInternal(
    String conversationId,
    bool internal,
  ) =>
      ClientCommand('set_conversation_internal', {
        'conversation_id': conversationId,
        'internal': internal,
      });

  static ClientCommand listMemories({String? query, int? limit, int? offset}) =>
      ClientCommand('list_memories', {
        if (query != null) 'query': query,
        if (limit != null) 'limit': limit,
        if (offset != null) 'offset': offset,
      });

  static ClientCommand updateMemory({
    required int id,
    String? content,
    String? category,
    int? importance,
  }) =>
      ClientCommand('update_memory', {
        'id': id,
        if (content != null) 'content': content,
        if (category != null) 'category': category,
        if (importance != null) 'importance': importance,
      });

  static ClientCommand deleteMemory(int id) =>
      ClientCommand('delete_memory', {'id': id});
}



import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_markdown_plus/flutter_markdown_plus.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../application/app_controller.dart';
import '../../application/app_state.dart';
import '../../core/config/server_config.dart';
import '../../core/theme/app_theme.dart';
import '../../data/ws/ws_dto.dart';
import '../../data/http/report_client.dart';
import '../../services/tts_provider_resolver.dart';
import '../../tts/message_speech.dart';
import 'bubble_colors.dart';
import 'report_dialog.dart';

/// Slide direction for bubble animations
enum SlideDirection { left, right, center }

/// Animated wrapper that slides bubbles in from left/right
class _SlideInWrapper extends StatefulWidget {
  const _SlideInWrapper({
    required this.child,
    required this.direction,
  });

  final Widget child;
  final SlideDirection direction;

  @override
  State<_SlideInWrapper> createState() => _SlideInWrapperState();
}

class _SlideInWrapperState extends State<_SlideInWrapper>
    with SingleTickerProviderStateMixin {
  late AnimationController _controller;
  late Animation<Offset> _slideAnimation;
  late Animation<double> _fadeAnimation;

  @override
  void initState() {
    super.initState();
    _controller = AnimationController(
      duration: const Duration(milliseconds: 300),
      vsync: this,
    );

    // Slide offset based on direction
    final beginOffset = switch (widget.direction) {
      SlideDirection.left => const Offset(-0.3, 0),
      SlideDirection.right => const Offset(0.3, 0),
      SlideDirection.center => Offset.zero,
    };

    _slideAnimation = Tween<Offset>(
      begin: beginOffset,
      end: Offset.zero,
    ).animate(CurvedAnimation(
      parent: _controller,
      curve: Curves.easeOutCubic,
    ));

    _fadeAnimation = Tween<double>(
      begin: 0.0,
      end: 1.0,
    ).animate(CurvedAnimation(
      parent: _controller,
      curve: Curves.easeOut,
    ));

    _controller.forward();
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return SlideTransition(
      position: _slideAnimation,
      child: FadeTransition(
        opacity: _fadeAnimation,
        child: widget.child,
      ),
    );
  }
}

/// Main chat bubble widget - routes to appropriate bubble type
class ChatBubble extends StatelessWidget {
  const ChatBubble({
    super.key,
    required this.message,
    this.prevMessage,
    this.nextMessage,
    this.onRetry,
    this.animate = true,
  });

  final ChatMessage message;
  final ChatMessage? prevMessage;
  final ChatMessage? nextMessage;
  final VoidCallback? onRetry;

  /// Whether to play the slide-in animation. False for messages that came in
  /// via a bulk conversation load — we don't want to animate dozens of
  /// historical bubbles into view, only genuinely new ones.
  final bool animate;

  bool _isAssistantType(BubbleType? type) {
    if (type == null) return false;
    return type == BubbleType.assistant ||
        type == BubbleType.toolRequest ||
        type == BubbleType.toolResult;
  }

  Widget _wrap(Widget child, SlideDirection direction) {
    if (!animate) return child;
    return _SlideInWrapper(direction: direction, child: child);
  }

  @override
  Widget build(BuildContext context) {
    final isPrevUser = prevMessage?.bubbleType == BubbleType.user;
    final isPrevAssistant = _isAssistantType(prevMessage?.bubbleType);
    final isNextAssistant = _isAssistantType(nextMessage?.bubbleType);

    switch (message.bubbleType) {
      case BubbleType.user:
        return _wrap(
          _UserBubble(message: message, onRetry: onRetry),
          SlideDirection.right,
        );
      case BubbleType.assistant:
        return _wrap(
          _AssistantBubble(
            message: message,
            isPrevUser: isPrevUser,
            isPrevAssistant: isPrevAssistant,
            isNextAssistant: isNextAssistant,
          ),
          SlideDirection.left,
        );
      case BubbleType.toolRequest:
        return _wrap(
          _ToolRequestBubble(
            message: message,
            isPrevUser: isPrevUser,
            isPrevAssistant: isPrevAssistant,
            isNextAssistant: isNextAssistant,
          ),
          SlideDirection.left,
        );
      case BubbleType.toolResult:
        return _wrap(
          _ToolResultBubble(
            message: message,
            isPrevUser: isPrevUser,
            isPrevAssistant: isPrevAssistant,
            isNextAssistant: isNextAssistant,
          ),
          SlideDirection.left,
        );
      case BubbleType.summary:
        return _wrap(
          _SummaryBubble(message: message),
          SlideDirection.center,
        );
    }
  }
}

/// User message bubble (right-aligned)
class _UserBubble extends StatelessWidget {
  const _UserBubble({
    required this.message,
    this.onRetry,
  });

  final ChatMessage message;
  final VoidCallback? onRetry;

  @override
  Widget build(BuildContext context) {
    final maxWidth = MediaQuery.of(context).size.width * 0.7;
    final colors = BubbleColors.user(Theme.of(context).colorScheme);

    return Align(
      alignment: Alignment.centerRight,
      child: ConstrainedBox(
        constraints: BoxConstraints(maxWidth: maxWidth),
        child: GestureDetector(
          onLongPress: () => _copyToClipboard(context, message.content),
          child: Container(
            margin: const EdgeInsets.symmetric(vertical: 6),
            decoration: BoxDecoration(
              color: colors.background,
              borderRadius: BorderRadius.only(
                topLeft: const Radius.circular(18),
                topRight: const Radius.circular(18),
                bottomLeft: const Radius.circular(18),
                bottomRight: const Radius.circular(4), // Smaller right bottom corner
              ),
            ),
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.end,
                children: [
                  SelectableText(
                    message.content,
                    style: Theme.of(context)
                        .textTheme
                        .bodyMedium
                        ?.copyWith(color: colors.text),
                  ),
                  if (message.attachments.isNotEmpty) ...[
                    const SizedBox(height: 6),
                    _AttachmentChips(attachments: message.attachments),
                  ],
                  const SizedBox(height: 6),
                  Row(
                    mainAxisSize: MainAxisSize.min,
                    mainAxisAlignment: MainAxisAlignment.end,
                    children: [
                      Text(
                        _formatTimestamp(message.timestamp),
                        style: Theme.of(context).textTheme.labelSmall?.copyWith(
                              color: colors.muted,
                            ),
                      ),
                      if (onRetry != null) ...[
                        const SizedBox(width: 8),
                        IconButton(
                          icon: const Icon(Icons.refresh, size: 16),
                          padding: EdgeInsets.zero,
                          constraints: const BoxConstraints(),
                          color: colors.muted,
                          tooltip: 'Retry from here',
                          onPressed: onRetry,
                        ),
                      ],
                    ],
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Assistant message bubble (left-aligned) with smart corners
class _AssistantBubble extends ConsumerWidget {
  const _AssistantBubble({
    required this.message,
    required this.isPrevUser,
    required this.isPrevAssistant,
    required this.isNextAssistant,
  });

  final ChatMessage message;
  final bool isPrevUser;
  final bool isPrevAssistant;
  final bool isNextAssistant;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final maxWidth = MediaQuery.of(context).size.width * 0.85;
    final colors = BubbleColors.assistant(Theme.of(context).colorScheme);
    final staticToken = ref.watch(appControllerProvider.select((s) => s.staticToken));
    final serverConfig = ref.watch(serverConfigProvider);
    final reportClient = ref.watch(reportClientProvider);

    // Smart corner rounding - 0 when adjacent to AI/tool messages
    final topLeftRadius = isPrevAssistant ? 0.0 : 18.0;
    final topRightRadius = isPrevAssistant ? 0.0 : 18.0;
    final bottomLeftRadius = isNextAssistant ? 0.0 : 18.0;
    final bottomRightRadius = isNextAssistant ? 0.0 : 18.0;

    return Align(
      alignment: Alignment.centerLeft,
      child: ConstrainedBox(
        constraints: BoxConstraints(maxWidth: maxWidth),
        child: GestureDetector(
          onLongPress: () => _copyToClipboard(context, message.content),
          child: Container(
            margin: EdgeInsets.only(
              top: isPrevAssistant ? 0 : 6,
              bottom: isNextAssistant ? 0 : 6,
            ),
            decoration: BoxDecoration(
              color: colors.background,
              borderRadius: BorderRadius.only(
                topLeft: Radius.circular(topLeftRadius),
                topRight: Radius.circular(topRightRadius),
                bottomLeft: Radius.circular(bottomLeftRadius),
                bottomRight: Radius.circular(bottomRightRadius),
              ),
            ),
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  // Reasoning content (collapsible, on top) - collapsed by default
                  if (message.reasoningContent != null &&
                      message.reasoningContent!.isNotEmpty) ...[
                    _CollapsiblePayload(
                      icon: Icons.psychology,
                      label: '💭 Thinking',
                      payload: message.reasoningContent!,
                      initiallyExpanded: false,
                      colors: colors,
                    ),
                    if (message.content.isNotEmpty) const SizedBox(height: 8),
                  ],
                  if (message.content.isNotEmpty)
                    if (message.isStreaming)
                      SelectableText(
                        message.content,
                        style: Theme.of(context)
                        .textTheme
                        .bodyMedium
                        ?.copyWith(color: colors.text),
                      )
                    else
                      MarkdownBody(
                        data: message.content,
                        shrinkWrap: true,
                        styleSheet: colors.markdownStyle(
                          Theme.of(context).textTheme,
                        ),
                        imageBuilder: (uri, title, alt) => _buildMarkdownImage(
                          context,
                          serverConfig,
                          staticToken,
                          uri,
                          alt,
                        ),
                      ),
                  // Only show timestamp and actions if message has content
                  if (message.content.isNotEmpty ||
                      (message.reasoningContent != null &&
                          message.reasoningContent!.isNotEmpty)) ...[
                    const SizedBox(height: 6),
                    Row(
                      mainAxisAlignment: MainAxisAlignment.end,
                      children: [
                        Text(
                          _formatTimestamp(message.timestamp),
                          style: Theme.of(context).textTheme.labelSmall?.copyWith(
                                color: colors.muted,
                              ),
                        ),
                        const SizedBox(width: 8),
                        IconButton(
                          icon: const Icon(Icons.copy, size: 16),
                          padding: EdgeInsets.zero,
                          constraints: const BoxConstraints(),
                          color: colors.muted,
                          tooltip: 'Copy message',
                          onPressed: () => _copyToClipboard(context, message.content),
                        ),
                        if (reportClient != null) ...[
                          const SizedBox(width: 8),
                          IconButton(
                            icon: const Icon(Icons.flag_outlined, size: 16),
                            padding: EdgeInsets.zero,
                            constraints: const BoxConstraints(),
                            color: colors.muted,
                            tooltip: 'Report message',
                            onPressed: () => showReportDialog(
                              context,
                              reportClient,
                              ReportedContent.fromReply(
                                message.content.isNotEmpty
                                    ? message.content
                                    : message.reasoningContent!,
                                serverConfig,
                                staticToken: staticToken,
                              ),
                            ),
                          ),
                        ],
                        if (!message.isStreaming && message.content.isNotEmpty) ...[
                          const SizedBox(width: 4),
                          _TtsPlayButton(
                            text: message.content,
                            color: colors.accent,
                            ref: ref,
                          ),
                        ],
                      ],
                    ),
                  ] else
                    // Minimal placeholder to maintain width when completely empty
                    const SizedBox(height: 1, width: double.infinity),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// TTS Play button widget
class _TtsPlayButton extends ConsumerStatefulWidget {
  const _TtsPlayButton({
    required this.text,
    required this.ref,
    required this.color,
  });

  final String text;
  final WidgetRef ref;
  final Color color;

  @override
  ConsumerState<_TtsPlayButton> createState() => _TtsPlayButtonState();
}

class _TtsPlayButtonState extends ConsumerState<_TtsPlayButton> {
  bool _isPlaying = false;

  Future<void> _toggleTts() async {
    final ttsProvider = ref.read(ttsProviderResolver);
    if (_isPlaying) {
      await ttsProvider.stop();
      setState(() => _isPlaying = false);
    } else {
      final cleanText = prepareMessageForTts(widget.text, paragraphs: true);

      if (cleanText.isNotEmpty) {
        setState(() => _isPlaying = true);
        await ttsProvider.speak(cleanText, onComplete: () {
          if (mounted) {
            setState(() => _isPlaying = false);
          }
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    return IconButton(
      icon: Icon(_isPlaying ? Icons.stop : Icons.play_arrow),
      iconSize: 18,
      padding: EdgeInsets.zero,
      constraints: const BoxConstraints(),
      color: widget.color,
      tooltip: _isPlaying ? 'Stop reading' : 'Read aloud',
      onPressed: _toggleTts,
    );
  }
}

/// Tool request bubble - shows tool name, status, and parameters
class _ToolRequestBubble extends StatefulWidget {
  const _ToolRequestBubble({
    required this.message,
    required this.isPrevUser,
    required this.isPrevAssistant,
    required this.isNextAssistant,
  });

  final ChatMessage message;
  final bool isPrevUser;
  final bool isPrevAssistant;
  final bool isNextAssistant;

  @override
  State<_ToolRequestBubble> createState() => _ToolRequestBubbleState();
}

class _ToolRequestBubbleState extends State<_ToolRequestBubble> {
  bool _isExpanded = false;

  @override
  Widget build(BuildContext context) {
    final colorScheme = Theme.of(context).colorScheme;
    final paramsText = _stringify(widget.message.toolParams);

    // Smart corner rounding - 0 when adjacent to AI/tool messages
    final topLeftRadius = widget.isPrevAssistant ? 0.0 : 18.0;
    final topRightRadius = widget.isPrevAssistant ? 0.0 : 18.0;
    final bottomLeftRadius = widget.isNextAssistant ? 0.0 : 18.0;
    final bottomRightRadius = widget.isNextAssistant ? 0.0 : 18.0;

    return Align(
      alignment: Alignment.centerLeft,
      child: ConstrainedBox(
        constraints: BoxConstraints(
          maxWidth: MediaQuery.of(context).size.width * 0.85,
        ),
        child: Container(
          margin: EdgeInsets.only(
            top: widget.isPrevAssistant ? 0 : 6,
            bottom: widget.isNextAssistant ? 0 : 6,
          ),
          decoration: BoxDecoration(
            color: colorScheme.surfaceContainerHighest,
            borderRadius: BorderRadius.only(
              topLeft: Radius.circular(topLeftRadius),
              topRight: Radius.circular(topRightRadius),
              bottomLeft: Radius.circular(bottomLeftRadius),
              bottomRight: Radius.circular(bottomRightRadius),
            ),
          ),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                // One-line header
                Row(
                  children: [
                    Icon(
                      Icons.build_circle,
                      size: 16,
                      color: colorScheme.tertiary,
                    ),
                    const SizedBox(width: 6),
                    Expanded(
                      child: Text(
                        widget.message.toolName ?? 'Tool',
                        style: Theme.of(context).textTheme.bodySmall?.copyWith(
                              fontWeight: FontWeight.w500,
                            ),
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                    if (paramsText != null && paramsText.isNotEmpty)
                      IconButton(
                        icon: Icon(
                          _isExpanded ? Icons.expand_less : Icons.expand_more,
                          size: 18,
                        ),
                        padding: EdgeInsets.zero,
                        constraints: const BoxConstraints(),
                        onPressed: () {
                          setState(() {
                            _isExpanded = !_isExpanded;
                          });
                        },
                        tooltip: _isExpanded ? 'Collapse' : 'Expand',
                      ),
                  ],
                ),

                // Parameters (expandable)
                if (_isExpanded && paramsText != null && paramsText.isNotEmpty) ...[
                  const SizedBox(height: 6),
                  Container(
                    width: double.infinity,
                    padding: const EdgeInsets.all(6),
                    decoration: BoxDecoration(
                      color: colorScheme.surfaceContainerLowest,
                      borderRadius: BorderRadius.circular(8),
                    ),
                    child: SelectableText(
                      paramsText,
                      style: Theme.of(context).textTheme.bodySmall?.copyWith(
                            fontFamily: 'monospace',
                          ),
                    ),
                  ),
                ],
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// Summary bubble - shows summary of previous messages (collapsed by default)
class _SummaryBubble extends StatelessWidget {
  const _SummaryBubble({required this.message});

  final ChatMessage message;

  @override
  Widget build(BuildContext context) {
    final colorScheme = Theme.of(context).colorScheme;
    final summaryCount = message.summarizedCount ?? 0;

    return Align(
      alignment: Alignment.center,
      child: ConstrainedBox(
        constraints: BoxConstraints(
          maxWidth: MediaQuery.of(context).size.width * 0.95,
        ),
        child: Container(
          margin: const EdgeInsets.symmetric(vertical: 6),
          child: Card(
            color: colorScheme.surfaceContainerHighest.withOpacity(0.7),
            shape: RoundedRectangleBorder(
              borderRadius: BorderRadius.circular(14),
              side: BorderSide(
                color: colorScheme.primary.withOpacity(0.3),
                width: 1,
              ),
            ),
          child: Padding(
            padding: const EdgeInsets.all(12),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                // Header row with toggle
                _CollapsiblePayload(
                  icon: Icons.summarize,
                  label: '📄 Summary ($summaryCount messages)',
                  payload: message.content,
                  initiallyExpanded: false,
                ),
                const SizedBox(height: 6),
                Text(
                  _formatTimestamp(message.timestamp),
                  style: Theme.of(context).textTheme.labelSmall?.copyWith(
                        color: colorScheme.onSurfaceVariant,
                      ),
                ),
              ],
            ),
          ),
        ),
        ),
      ),
    );
  }
}

/// Tool result bubble - shows tool result or error
class _ToolResultBubble extends StatefulWidget {
  const _ToolResultBubble({
    required this.message,
    required this.isPrevUser,
    required this.isPrevAssistant,
    required this.isNextAssistant,
  });

  final ChatMessage message;
  final bool isPrevUser;
  final bool isPrevAssistant;
  final bool isNextAssistant;

  @override
  State<_ToolResultBubble> createState() => _ToolResultBubbleState();
}

class _ToolResultBubbleState extends State<_ToolResultBubble> {
  bool _isExpanded = false;

  bool get isError => widget.message.toolStatus == 'error' || widget.message.toolError != null;

  @override
  Widget build(BuildContext context) {
    final colorScheme = Theme.of(context).colorScheme;
    final resultText = _stringify(widget.message.toolResult);
    final errorText = widget.message.toolError;

    // Smart corner rounding - 0 when adjacent to AI/tool messages
    final topLeftRadius = widget.isPrevAssistant ? 0.0 : 18.0;
    final topRightRadius = widget.isPrevAssistant ? 0.0 : 18.0;
    final bottomLeftRadius = widget.isNextAssistant ? 0.0 : 18.0;
    final bottomRightRadius = widget.isNextAssistant ? 0.0 : 18.0;

    final hasContent = (resultText != null && resultText.isNotEmpty) ||
        (errorText != null && errorText.isNotEmpty);

    return Align(
      alignment: Alignment.centerLeft,
      child: ConstrainedBox(
        constraints: BoxConstraints(
          maxWidth: MediaQuery.of(context).size.width * 0.85,
        ),
        child: Container(
          margin: EdgeInsets.only(
            top: widget.isPrevAssistant ? 0 : 6,
            bottom: widget.isNextAssistant ? 0 : 6,
          ),
          decoration: BoxDecoration(
            color: colorScheme.surfaceContainerHighest,
            borderRadius: BorderRadius.only(
              topLeft: Radius.circular(topLeftRadius),
              topRight: Radius.circular(topRightRadius),
              bottomLeft: Radius.circular(bottomLeftRadius),
              bottomRight: Radius.circular(bottomRightRadius),
            ),
          ),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                // One-line header
                Row(
                  children: [
                    Icon(
                      isError ? Icons.error : Icons.check_circle,
                      size: 16,
                      color: isError ? colorScheme.error : colorScheme.success,
                    ),
                    const SizedBox(width: 6),
                    Expanded(
                      child: Text(
                        '${widget.message.toolName ?? 'Tool'} Result',
                        style: Theme.of(context).textTheme.bodySmall?.copyWith(
                              fontWeight: FontWeight.w500,
                            ),
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                    if (hasContent)
                      IconButton(
                        icon: Icon(
                          _isExpanded ? Icons.expand_less : Icons.expand_more,
                          size: 18,
                        ),
                        padding: EdgeInsets.zero,
                        constraints: const BoxConstraints(),
                        onPressed: () {
                          setState(() {
                            _isExpanded = !_isExpanded;
                          });
                        },
                        tooltip: _isExpanded ? 'Collapse' : 'Expand',
                      ),
                  ],
                ),

                // Error message (always shown if exists)
                if (_isExpanded && errorText != null && errorText.isNotEmpty) ...[
                  const SizedBox(height: 6),
                  Container(
                    padding: const EdgeInsets.all(6),
                    decoration: BoxDecoration(
                      color: colorScheme.error.withOpacity(0.1),
                      borderRadius: BorderRadius.circular(8),
                    ),
                    child: Row(
                      children: [
                        Icon(Icons.warning, size: 14, color: colorScheme.error),
                        const SizedBox(width: 6),
                        Expanded(
                          child: Text(
                            errorText,
                            style: Theme.of(context).textTheme.bodySmall?.copyWith(
                                  color: colorScheme.error,
                                ),
                          ),
                        ),
                      ],
                    ),
                  ),
                ],

                // Result (expandable)
                if (_isExpanded && resultText != null && resultText.isNotEmpty) ...[
                  const SizedBox(height: 6),
                  Container(
                    width: double.infinity,
                    padding: const EdgeInsets.all(6),
                    decoration: BoxDecoration(
                      color: colorScheme.surfaceContainerLowest,
                      borderRadius: BorderRadius.circular(8),
                    ),
                    child: SelectableText(
                      resultText,
                      style: Theme.of(context).textTheme.bodySmall?.copyWith(
                            fontFamily: 'monospace',
                          ),
                    ),
                  ),
                ],
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// Collapsible payload section for params/results
class _CollapsiblePayload extends StatelessWidget {
  const _CollapsiblePayload({
    required this.icon,
    required this.label,
    required this.payload,
    this.initiallyExpanded = false,
    this.colors,
  });

  final IconData icon;
  final String label;
  final String payload;

  /// Set when shown inside a filled bubble; plain surface colours otherwise.
  final BubbleColors? colors;
  final bool initiallyExpanded;

  @override
  Widget build(BuildContext context) {
    final colorScheme = Theme.of(context).colorScheme;
    final tileTheme = Theme.of(context).copyWith(
      dividerColor: Colors.transparent,
      splashColor: Colors.transparent,
      hoverColor: Colors.transparent,
    );

    return Theme(
      data: tileTheme,
      // A Material of its own, so the tap ripple shows on top of the bubble.
      child: Material(
        type: MaterialType.transparency,
        clipBehavior: Clip.antiAlias,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(10),
          side: BorderSide(
            color: colors?.line ?? colorScheme.outlineVariant,
          ),
        ),
        child: ExpansionTile(
          dense: true,
          initiallyExpanded: initiallyExpanded,
          tilePadding: const EdgeInsets.symmetric(horizontal: 12),
          childrenPadding:
              const EdgeInsets.only(left: 16, right: 12, bottom: 12),
          visualDensity: VisualDensity.compact,
          leading: Icon(icon, size: 18, color: colors?.accent ?? colorScheme.primary),
          iconColor: colors?.muted,
          collapsedIconColor: colors?.muted,
          title: Text(
            label,
            style: Theme.of(context)
                .textTheme
                .bodyMedium
                ?.copyWith(color: colors?.text),
          ),
          children: [
            Container(
              width: double.infinity,
              padding: const EdgeInsets.all(8),
              decoration: BoxDecoration(
                color: colorScheme.surfaceContainerLowest,
                borderRadius: BorderRadius.circular(8),
              ),
              child: SelectableText(
                payload,
                style: Theme.of(context).textTheme.bodySmall?.copyWith(
                      fontFamily: 'monospace',
                      color: colorScheme.onSurface,
                    ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

Widget _buildMarkdownImage(
  BuildContext context,
  ServerConfig config,
  String staticToken,
  Uri uri,
  String? alt,
) {
  final src = uri.toString();
  if (src.startsWith('luna-static:')) {
    if (staticToken.isEmpty) return _staticImagePlaceholder(context);
    final rest = src.substring('luna-static:'.length);
    return _NetworkImage(
      urls: [
        for (final base in config.httpBaseUris())
          base.resolve('/api/static/$staticToken/$rest').toString(),
      ],
      label: alt,
      reportable: true,
    );
  }

  if (config.allowsUri(uri) || src.startsWith('data:')) {
    return _NetworkImage(urls: [src], label: alt, reportable: true);
  }

  return _staticImagePlaceholder(context);
}

/// Shows the first of [urls] that loads.
class _NetworkImage extends ConsumerStatefulWidget {
  const _NetworkImage({
    required this.urls,
    this.headers,
    this.label,
    this.fit,
    this.reportable = false,
  });

  /// Addresses of the same image, see [ServerConfig.httpBaseUris].
  final List<String> urls;
  final Map<String, String>? headers;
  final String? label;
  final BoxFit? fit;

  /// Part of an AI reply: can be reported once it is visible.
  final bool reportable;

  @override
  ConsumerState<_NetworkImage> createState() => _NetworkImageState();
}

class _NetworkImageState extends ConsumerState<_NetworkImage> {
  int _urlIndex = 0;
  bool _tryingNext = false;

  @override
  void didUpdateWidget(covariant _NetworkImage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!listEquals(oldWidget.urls, widget.urls)) {
      _urlIndex = 0;
      _tryingNext = false;
    }
  }

  void _scheduleNextUrl() {
    if (_tryingNext) return;
    _tryingNext = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_tryingNext) return;
      setState(() {
        _urlIndex++;
        _tryingNext = false;
      });
    });
  }

  @override
  Widget build(BuildContext context) {
    final reportClient =
        widget.reportable ? ref.watch(reportClientProvider) : null;
    final provider =
        NetworkImage(widget.urls[_urlIndex], headers: widget.headers);
    return Image(
      image: provider,
      key: ValueKey(widget.urls[_urlIndex]),
      semanticLabel: widget.label,
      fit: widget.fit,
      frameBuilder: (context, child, frame, _) {
        if (reportClient == null || frame == null) return child;
        return Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            child,
            TextButton.icon(
              icon: const Icon(Icons.flag_outlined, size: 16),
              label: const Text('Report image'),
              onPressed: () => reportImage(context, reportClient, provider),
            ),
          ],
        );
      },
      loadingBuilder: (context, child, progress) =>
          progress == null ? child : _imageSpinner(),
      errorBuilder: (context, error, stackTrace) {
        debugPrint('🖼️ Image load failed: $error');
        if (_urlIndex + 1 < widget.urls.length) {
          _scheduleNextUrl();
          return _imageSpinner();
        }
        return _staticImagePlaceholder(context);
      },
    );
  }
}

Widget _imageSpinner() => const SizedBox(
      width: 24,
      height: 24,
      child: Padding(
        padding: EdgeInsets.all(4),
        child: CircularProgressIndicator(strokeWidth: 2),
      ),
    );

Widget _staticImagePlaceholder(BuildContext context) {
  return Icon(
    Icons.image_not_supported_outlined,
    color: Theme.of(context).colorScheme.onSurfaceVariant,
  );
}

// Helper functions
String _formatTimestamp(DateTime timestamp) {
  final timeOfDay = TimeOfDay.fromDateTime(timestamp);
  final minutes = timeOfDay.minute.toString().padLeft(2, '0');
  final hours = timeOfDay.hour.toString().padLeft(2, '0');
  return '$hours:$minutes';
}

String? _stringify(dynamic data) {
  if (data == null) return null;
  if (data is String) return data;
  try {
    return const JsonEncoder.withIndent('  ').convert(data);
  } catch (_) {
    return data.toString();
  }
}

void _copyToClipboard(BuildContext context, String text) {
  Clipboard.setData(ClipboardData(text: text));
  ScaffoldMessenger.of(context).showSnackBar(
    const SnackBar(
      content: Text('Message copied to clipboard'),
      duration: Duration(seconds: 2),
    ),
  );
}

/// Attachment chips shown under a user message. Image attachments are tappable
/// and open an authenticated preview fetched from `GET /api/attachment/{uid}`.
class _AttachmentChips extends ConsumerWidget {
  const _AttachmentChips({required this.attachments});

  final List<AttachmentView> attachments;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final colors = BubbleColors.assistant(Theme.of(context).colorScheme);
    final config = ref.watch(serverConfigProvider);

    return Wrap(
      spacing: 6,
      runSpacing: 6,
      alignment: WrapAlignment.end,
      children: attachments.map((a) {
        final chip = Container(
          padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
          decoration: BoxDecoration(
            color: colors.background,
            borderRadius: BorderRadius.circular(8),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                a.isImage ? Icons.image : Icons.description,
                size: 14,
                color: colors.text,
              ),
              const SizedBox(width: 4),
              ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 180),
                child: Text(
                  '${a.fileName} (${_formatBytes(a.fileSize)})',
                  overflow: TextOverflow.ellipsis,
                  style: Theme.of(context)
                      .textTheme
                      .labelSmall
                      ?.copyWith(color: colors.text),
                ),
              ),
            ],
          ),
        );

        if (!a.isImage || a.uid.isEmpty) {
          return chip;
        }
        return InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: () => _showAttachmentImage(context, config, a),
          child: chip,
        );
      }).toList(),
    );
  }
}

/// Map of auth headers for the attachment endpoint.
Map<String, String> _attachmentHeaders(ServerConfig config) => {
      'x-api-key': config.apiKey,
      'authorization': 'Bearer ${config.apiKey}',
    };

/// Build the authenticated URL for a stored attachment, trying the configured
/// REST bases in order.
List<String> _attachmentUrls(ServerConfig config, String uid) => config
    .httpBaseUris()
    .map((base) => base.resolve('/api/attachment/$uid').toString())
    .toList();

void _showAttachmentImage(
  BuildContext context,
  ServerConfig config,
  AttachmentView attachment,
) {
  final urls = _attachmentUrls(config, attachment.uid);
  final headers = _attachmentHeaders(config);

  showDialog<void>(
    context: context,
    builder: (ctx) => Dialog(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 16, 16, 8),
            child: Text(
              attachment.fileName,
              style: Theme.of(ctx).textTheme.titleSmall,
              overflow: TextOverflow.ellipsis,
            ),
          ),
          Flexible(
            child: InteractiveViewer(
              maxScale: 5,
              child: _NetworkImage(
                urls: urls,
                headers: headers,
                fit: BoxFit.contain,
              ),
            ),
          ),
          TextButton(
            onPressed: () => Navigator.pop(ctx),
            child: const Text('Close'),
          ),
        ],
      ),
    ),
  );
}

String _formatBytes(int bytes) {
  if (bytes >= 1024 * 1024) {
    return '${(bytes / (1024 * 1024)).toStringAsFixed(1)} MB';
  }
  if (bytes >= 1024) {
    return '${(bytes / 1024).toStringAsFixed(0)} KB';
  }
  return '$bytes B';
}

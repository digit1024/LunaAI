import 'package:flutter/material.dart';

import '../../application/mcp_oauth.dart';
import '../../core/theme/app_theme.dart';
import '../../data/http/mcp_dto.dart';

/// Badge text, subtitle, colour and spinner for an MCP server card
/// (plan §2). A local sign-in flow overrides the server status so the card
/// reacts before the WebSocket event arrives.
class McpStatusView {
  final String label;
  final String subtitle;
  final Color color;
  final bool busy;

  const McpStatusView(this.label, this.subtitle, this.color, {this.busy = false});

  factory McpStatusView.of(
    MCPServerInfo server,
    McpFlow? flow,
    ColorScheme colors,
  ) {
    if (flow != null) {
      final subtitle = switch (flow.phase) {
        McpFlowPhase.starting => 'Opening your browser…',
        McpFlowPhase.waitingBrowser => 'Finish signing in, then come back',
        McpFlowPhase.completing => 'Finishing sign-in…',
      };
      return McpStatusView(
        'Waiting for browser…',
        subtitle,
        colors.primary,
        busy: flow.phase != McpFlowPhase.waitingBrowser,
      );
    }
    return switch (server.status) {
      MCPServerStatusEnum.connected => McpStatusView(
          'Connected',
          [
            '${server.toolCount} tools',
            if (server.accountLabel != null && server.accountLabel!.isNotEmpty)
              'signed in as ${server.accountLabel}',
          ].join(' · '),
          colors.success,
        ),
      MCPServerStatusEnum.failed => McpStatusView(
          'Failed',
          server.error ?? 'Connection failed',
          colors.error,
        ),
      MCPServerStatusEnum.connecting => McpStatusView(
          'Connecting…',
          'Reaching ${server.host}',
          colors.primary,
          busy: true,
        ),
      MCPServerStatusEnum.needsAuth => McpStatusView(
          'Sign-in required',
          '${server.label} needs your permission',
          colors.warning,
        ),
      MCPServerStatusEnum.authorizing => McpStatusView(
          'Waiting for browser…',
          'Finish signing in, then come back',
          colors.primary,
        ),
      MCPServerStatusEnum.authExpired => McpStatusView(
          'Reconnect',
          'Your session expired',
          colors.warning,
        ),
      MCPServerStatusEnum.disabled => McpStatusView(
          'Off',
          'Not used by Luna',
          colors.outline,
        ),
      MCPServerStatusEnum.unknown => McpStatusView(
          'Unavailable',
          'Status not supported by this app version',
          colors.outline,
        ),
    };
  }
}

/// Small pill with the status label.
class McpStatusBadge extends StatelessWidget {
  const McpStatusBadge({super.key, required this.view});

  final McpStatusView view;

  @override
  Widget build(BuildContext context) {
    return AnimatedContainer(
      duration: const Duration(milliseconds: 250),
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
      decoration: BoxDecoration(
        color: view.color.withValues(alpha: 0.15),
        borderRadius: BorderRadius.circular(12),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (view.busy) ...[
            SizedBox(
              width: 10,
              height: 10,
              child: CircularProgressIndicator(
                strokeWidth: 1.5,
                color: view.color,
              ),
            ),
            const SizedBox(width: 6),
          ],
          Text(
            view.label,
            style: TextStyle(
              color: view.color,
              fontSize: 12,
              fontWeight: FontWeight.w600,
            ),
          ),
        ],
      ),
    );
  }
}

import 'package:flutter/foundation.dart';

import '../data/http/mcp_client.dart';
import '../data/http/mcp_dto.dart';

enum McpProbePhase { idle, checking, done, failed }

/// State of the "Custom URL" check: probe, cancel, re-probe with headers.
///
/// A cancelled or superseded probe is ignored when it finally answers (the
/// HTTP request itself can't be aborted).
class McpProbeController extends ChangeNotifier {
  McpProbeController(this.api);

  final McpApi Function() api;

  McpProbePhase _phase = McpProbePhase.idle;
  McpProbeResult? _result;
  String? _error;
  String _url = '';
  Map<String, String> _headers = const {};
  int _generation = 0;

  McpProbePhase get phase => _phase;
  McpProbeResult? get result => _result;

  /// Friendly message for a failed check (API error or transport).
  String? get error => _error;

  /// URL and headers of the last check (sent again with the add request).
  String get url => _url;
  Map<String, String> get headers => _headers;

  bool get checking => _phase == McpProbePhase.checking;

  Future<void> probe(String url, {Map<String, String> headers = const {}}) async {
    final trimmed = url.trim();
    if (trimmed.isEmpty) return;
    final generation = ++_generation;
    _url = trimmed;
    _headers = Map.unmodifiable(headers);
    _phase = McpProbePhase.checking;
    _error = null;
    notifyListeners();
    try {
      final result = await api().probe(trimmed, headers: headers);
      if (generation != _generation) return;
      _result = result;
      _phase = McpProbePhase.done;
    } catch (e) {
      if (generation != _generation) return;
      _result = null;
      _phase = McpProbePhase.failed;
      _error = e is McpApiException
          ? mcpFriendlyError(
              e.code,
              label: trimmed,
              host: Uri.tryParse(trimmed)?.host ?? trimmed,
              message: e.message,
            )
          : e.toString();
    }
    notifyListeners();
  }

  /// Stops waiting for the current check.
  void cancel() {
    _generation++;
    _phase = _result == null ? McpProbePhase.idle : McpProbePhase.done;
    notifyListeners();
  }

  /// The URL was edited: the previous result no longer applies.
  void reset() {
    if (_phase == McpProbePhase.idle && _result == null) return;
    _generation++;
    _phase = McpProbePhase.idle;
    _result = null;
    _error = null;
    notifyListeners();
  }
}

/// Copy for a probe result that can't be added.
String? mcpProbeProblem(McpProbeResult r, String url) {
  final host = Uri.tryParse(url)?.host;
  return switch (r.result) {
    McpProbeKind.notMcp => "That URL doesn't look like an MCP server.",
    McpProbeKind.unreachable =>
      "Can't reach ${host == null || host.isEmpty ? url : host} — "
          'check the URL or your network.',
    _ => null,
  };
}

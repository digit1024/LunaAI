import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:http/http.dart' as http;

import '../../core/config/build_config.dart';
import '../../core/config/server_config.dart';

/// Longest message text sent with a report.
const kReportMaxContent = 20000;
const kReportMaxComment = 1000;

/// Why something is reported; [name] is the value sent.
enum ReportReason {
  hate('Hateful or harassing'),
  sexual('Sexual content'),
  // Lower camel case in Dart, snake case on the wire.
  childSafety('Harms or exploits children', 'child_safety'),
  violence('Violent or graphic'),
  selfHarm('Encourages self-harm', 'self_harm'),
  deception('Deceptive or false'),
  illegal('Illegal or dangerous'),
  other('Something else');

  const ReportReason(this.label, [this._wire]);

  final String label;
  final String? _wire;

  String get wire => _wire ?? name;
}

/// The AI output being reported: a message, or one image.
///
/// Holds nothing else about the chat, the user or the server.
class ReportedContent {
  const ReportedContent.message(String this.text) : jpeg = null;
  const ReportedContent.image(Uint8List this.jpeg) : text = null;

  /// Prepares message [text] for a report: takes out the API key, the server
  /// address and the image token in case the reply repeated them.
  factory ReportedContent.fromReply(
    String text,
    ServerConfig config, {
    String staticToken = '',
  }) {
    final clean = redactForReport(text, config, staticToken: staticToken);
    return ReportedContent.message(clean.length > kReportMaxContent
        ? clean.substring(0, kReportMaxContent)
        : clean);
  }

  final String? text;
  final Uint8List? jpeg;

  /// The request body, documented in docs/report_api.md.
  Map<String, dynamic> toJson(ReportReason reason, String comment) => {
        'version': 1,
        'kind': text != null ? 'message' : 'image',
        'reason': reason.wire,
        if (comment.trim().isNotEmpty) 'comment': comment.trim(),
        if (text != null) 'content': text,
        if (jpeg != null)
          'image': {'type': 'image/jpeg', 'data': base64Encode(jpeg!)},
      };
}

String redactForReport(
  String text,
  ServerConfig config, {
  String staticToken = '',
}) {
  // Markers of generated images hold ids of the chat.
  var out = text.replaceAll(RegExp(r'luna-static:[^\s)"]+'), '[image]');
  if (config.apiKey.isNotEmpty) {
    out = out.replaceAll(config.apiKey, '[removed]');
  }
  if (staticToken.isNotEmpty) out = out.replaceAll(staticToken, '[removed]');
  final host = RegExp.escape(config.host);
  if (host.isNotEmpty) {
    // A bare name such as "luna" is an ordinary word outside of an address.
    final pattern = config.host.contains(RegExp('[.:]'))
        ? host
        : '(?<=//|@)$host\\b|\\b$host(?=:\\d)';
    out = out.replaceAll(RegExp(pattern, caseSensitive: false), '[server]');
  }
  return out;
}

class ReportClient {
  ReportClient(this.url, {http.Client? httpClient}) : _http = httpClient;

  final Uri url;
  final http.Client? _http;

  /// Throws when the report was not accepted.
  Future<void> send(Map<String, dynamic> report) async {
    final client = _http ?? http.Client();
    try {
      final request = http.Request('POST', url)
        ..followRedirects = false
        ..headers['content-type'] = 'application/json'
        ..body = jsonEncode(report);
      final response =
          await client.send(request).timeout(const Duration(seconds: 30));
      if (response.statusCode < 200 || response.statusCode >= 300) {
        throw http.ClientException('HTTP ${response.statusCode}', url);
      }
    } finally {
      if (_http == null) client.close();
    }
  }
}

/// Null when this build has nowhere to send reports.
final reportClientProvider = Provider<ReportClient?>((ref) {
  final url = ref.watch(buildConfigProvider).reportUrl;
  return url == null ? null : ReportClient(url);
});

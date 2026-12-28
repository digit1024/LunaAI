import 'dart:convert';
import 'dart:io';

import 'package:http/http.dart' as http;

import '../../core/config/server_config.dart';
import 'mcp_dto.dart';
import 'server_transport.dart';

/// Max file size accepted client-side before upload (50 MB).
const int kMaxFileSizeBytes = 50 * 1024 * 1024;

/// Threshold above which image downscaling is offered (500 KB).
const int kImageDownscaleThresholdBytes = 500 * 1024;

/// Extensions treated as images for downscale dialog and MIME routing.
const Set<String> kImageExtensions = {'jpg', 'jpeg', 'png', 'webp', 'gif', 'bmp', 'tiff', 'tif'};

/// Returns a best-effort MIME type from a lowercase file extension.
String mimeTypeFromExtension(String ext) {
  switch (ext) {
    case 'jpg':
    case 'jpeg':
      return 'image/jpeg';
    case 'png':
      return 'image/png';
    case 'gif':
      return 'image/gif';
    case 'webp':
      return 'image/webp';
    case 'bmp':
      return 'image/bmp';
    case 'tiff':
    case 'tif':
      return 'image/tiff';
    case 'svg':
      return 'image/svg+xml';
    case 'pdf':
      return 'application/pdf';
    case 'doc':
      return 'application/msword';
    case 'docx':
      return 'application/vnd.openxmlformats-officedocument.wordprocessingml.document';
    case 'xls':
      return 'application/vnd.ms-excel';
    case 'xlsx':
      return 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet';
    case 'txt':
      return 'text/plain';
    case 'md':
      return 'text/markdown';
    case 'csv':
      return 'text/csv';
    case 'json':
      return 'application/json';
    case 'xml':
      return 'application/xml';
    case 'zip':
      return 'application/zip';
    default:
      return 'application/octet-stream';
  }
}

class FileAttachment {
  final String fileId;
  final String fileName;
  final String mimeType;
  final int fileSize;
  final File file;

  /// Why Luna can't read the file, if so.
  final String? warning;

  const FileAttachment({
    required this.fileId,
    required this.fileName,
    required this.mimeType,
    required this.fileSize,
    required this.file,
    this.warning,
  });
}

/// Response from POST /api/attach-file.
class UploadResult {
  final String uid;
  final String originalName;
  /// Full path on server (config_dir/uploads/{uid}.{ext})
  final String storedPath;

  /// Set when Luna can't read the file, e.g. a scanned PDF.
  final String? warning;

  UploadResult({
    required this.uid,
    required this.originalName,
    required this.storedPath,
    this.warning,
  });
}

class FileClient {
  final ServerConfig config;

  FileClient(this.config);

  Future<UploadResult> _multipartUpload(
    Uri apiBase,
    File file,
    String? conversationId,
  ) async {
    final uri = apiBase.resolve('/api/attach-file');
    final request = http.MultipartRequest('POST', uri);
    request.headers['x-api-key'] = config.apiKey;
    request.headers['authorization'] = 'Bearer ${config.apiKey}';

    if (conversationId != null && conversationId.isNotEmpty) {
      request.fields['conversation_id'] = conversationId;
    }

    final fileStream = http.ByteStream(file.openRead());
    final fileLength = await file.length();
    final multipartFile = http.MultipartFile(
      'file',
      fileStream,
      fileLength,
      filename: file.path.split(Platform.pathSeparator).last,
    );
    request.files.add(multipartFile);

    final response = await request.send();
    final responseBody = await response.stream.bytesToString();

    if (response.statusCode == 200) {
      final json = jsonDecode(responseBody) as Map<String, dynamic>;
      final uid = json['uid'] as String?;
      final originalName = json['original_name'] as String? ??
          file.path.split(Platform.pathSeparator).last;
      final storedPath = json['stored_path'] as String?;
      if (uid == null || storedPath == null) {
        throw Exception('Invalid response: missing uid or stored_path');
      }
      return UploadResult(
        uid: uid,
        originalName: originalName,
        storedPath: storedPath,
        warning: json['warning'] as String?,
      );
    }
    throw Exception(
      'File upload failed: ${response.statusCode} - $responseBody',
    );
  }

  Future<void> _deleteUpload(Uri apiBase, String uid) async {
    final uri = apiBase.resolve('/api/attach-file/$uid');
    final response = await http.delete(
      uri,
      headers: {
        'x-api-key': config.apiKey,
        'authorization': 'Bearer ${config.apiKey}',
      },
    );
    if (response.statusCode != 200) {
      throw Exception(
        'File removal failed: ${response.statusCode} - ${response.body}',
      );
    }
  }

  /// Upload a file; returns uid, original_name, stored_path for the upload-notification message.
  /// [conversationId] optional; uploads go under uploads/{conversationId}/{uid}.{ext}.
  ///
  /// Uses the addresses allowed by [ServerConfig.httpBaseUris].
  Future<UploadResult> uploadFile(
    File file, {
    String? conversationId,
  }) =>
      _send((base) => _multipartUpload(base, file, conversationId));

  Future<T> _send<T>(Future<T> Function(Uri apiBase) request) =>
      requestFirst(config, config.httpBaseUris(), request);

  /// Remove an uploaded file by uid
  Future<void> removeFile(String uid) =>
      _send((base) => _deleteUpload(base, uid));

  Future<MCPServersResponse> _fetchMcpServers(Uri apiBase) async {
    final uri = apiBase.resolve('/api/mcp-servers');
    final response = await http.get(
      uri,
      headers: {
        'x-api-key': config.apiKey,
        'authorization': 'Bearer ${config.apiKey}',
      },
    );

    if (response.statusCode == 200) {
      final json = jsonDecode(response.body) as Map<String, dynamic>;
      return MCPServersResponse.fromJson(json);
    }
    throw Exception(
      'MCP servers request failed: ${response.statusCode} - ${response.body}',
    );
  }

  /// List MCP servers and their tool names.
  Future<MCPServersResponse> listMcpServers() => _send(_fetchMcpServers);
}


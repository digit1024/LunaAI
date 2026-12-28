import 'dart:async';
import 'dart:convert';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:image/image.dart' as img;

import '../../data/http/report_client.dart';

Future<void> showReportDialog(
  BuildContext context,
  ReportClient client,
  ReportedContent content,
) =>
    showDialog<void>(
      context: context,
      builder: (_) => ReportDialog(client: client, content: content),
    );

/// Reports an image as it is shown: encoded again as a plain JPEG, so its
/// address and metadata stay out of the report.
Future<void> reportImage(
  BuildContext context,
  ReportClient client,
  ImageProvider provider,
) async {
  final Uint8List jpeg;
  try {
    jpeg = await _toJpeg(provider);
  } catch (e) {
    debugPrint('Preparing the image report failed: $e');
    if (!context.mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      const SnackBar(content: Text('Could not read the image to report')),
    );
    return;
  }
  if (!context.mounted) return;
  await showReportDialog(context, client, ReportedContent.image(jpeg));
}

Future<Uint8List> _toJpeg(ImageProvider provider) async {
  final loaded = Completer<ImageInfo>();
  final stream = provider.resolve(ImageConfiguration.empty);
  final listener = ImageStreamListener(
    (info, _) => loaded.isCompleted ? info.dispose() : loaded.complete(info),
    onError: (error, stack) {
      if (!loaded.isCompleted) loaded.completeError(error, stack);
    },
  );
  stream.addListener(listener);
  try {
    final info = await loaded.future;
    try {
      final image = info.image;
      final rgba =
          (await image.toByteData(format: ui.ImageByteFormat.rawRgba))!;
      return await compute(_encodeJpeg, (rgba, image.width, image.height));
    } finally {
      info.dispose();
    }
  } finally {
    stream.removeListener(listener);
  }
}

Uint8List _encodeJpeg((ByteData, int, int) source) {
  const maxSide = 1024;
  final (rgba, width, height) = source;
  var image = img.Image.fromBytes(
    width: width,
    height: height,
    bytes: rgba.buffer,
    numChannels: 4,
  );
  if (width > maxSide || height > maxSide) {
    image = width >= height
        ? img.copyResize(image, width: maxSide)
        : img.copyResize(image, height: maxSide);
  }
  return img.encodeJpg(image, quality: 80);
}

enum _Phase { editing, sending, sent }

/// Asks why, shows exactly what would be sent, and sends it on confirmation.
class ReportDialog extends StatefulWidget {
  const ReportDialog({super.key, required this.client, required this.content});

  final ReportClient client;
  final ReportedContent content;

  @override
  State<ReportDialog> createState() => _ReportDialogState();
}

class _ReportDialogState extends State<ReportDialog> {
  final _comment = TextEditingController();
  ReportReason? _reason;
  _Phase _phase = _Phase.editing;
  bool _failed = false;

  @override
  void initState() {
    super.initState();
    _comment.addListener(() => setState(() {}));
  }

  @override
  void dispose() {
    _comment.dispose();
    super.dispose();
  }

  Future<void> _send() async {
    setState(() {
      _phase = _Phase.sending;
      _failed = false;
    });
    try {
      await widget.client
          .send(widget.content.toJson(_reason!, _comment.text));
      if (mounted) setState(() => _phase = _Phase.sent);
    } catch (e) {
      debugPrint('Sending the report failed: $e');
      if (!mounted) return;
      setState(() {
        _phase = _Phase.editing;
        _failed = true;
      });
    }
  }

  /// The request body; only the image bytes are described instead of shown.
  String _preview() {
    final json = widget.content.toJson(_reason!, _comment.text);
    final jpeg = widget.content.jpeg;
    if (jpeg != null) {
      json['image'] = {
        'type': 'image/jpeg',
        'data': '(the image above, ${(jpeg.length / 1024).ceil()} KB)',
      };
    }
    return const JsonEncoder.withIndent('  ').convert(json);
  }

  @override
  Widget build(BuildContext context) {
    if (_phase == _Phase.sent) {
      return AlertDialog(
        title: const Text('Report sent'),
        content: const Text('Thank you. The app developer will review it.'),
        actions: [
          FilledButton(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('Close'),
          ),
        ],
      );
    }

    final theme = Theme.of(context);
    final sending = _phase == _Phase.sending;
    final jpeg = widget.content.jpeg;
    return AlertDialog(
      title: Text(jpeg == null ? 'Report message' : 'Report image'),
      scrollable: true,
      content: SizedBox(
        width: 480,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            const Text(
              'Tell the app developer about offensive or harmful AI content.',
            ),
            const SizedBox(height: 16),
            DropdownButtonFormField<ReportReason>(
              initialValue: _reason,
              isExpanded: true,
              decoration: const InputDecoration(
                labelText: 'Reason',
                border: OutlineInputBorder(),
              ),
              items: [
                for (final reason in ReportReason.values)
                  DropdownMenuItem(value: reason, child: Text(reason.label)),
              ],
              onChanged:
                  sending ? null : (value) => setState(() => _reason = value),
            ),
            const SizedBox(height: 12),
            TextField(
              controller: _comment,
              enabled: !sending,
              minLines: 1,
              maxLines: 4,
              maxLength: kReportMaxComment,
              decoration: const InputDecoration(
                labelText: 'Comment (optional)',
                border: OutlineInputBorder(),
              ),
            ),
            if (_reason != null) ...[
              const SizedBox(height: 8),
              Text(
                'This is everything that will be sent to '
                '${widget.client.url.host}:',
                style: theme.textTheme.labelLarge,
              ),
              const SizedBox(height: 8),
              if (jpeg != null) ...[
                ConstrainedBox(
                  constraints: const BoxConstraints(maxHeight: 200),
                  child: Image.memory(jpeg),
                ),
                const SizedBox(height: 8),
              ],
              Container(
                width: double.infinity,
                constraints: const BoxConstraints(maxHeight: 220),
                decoration: BoxDecoration(
                  color: theme.colorScheme.surfaceContainerHighest,
                  borderRadius: BorderRadius.circular(8),
                ),
                child: SingleChildScrollView(
                  padding: const EdgeInsets.all(8),
                  child: SelectableText(
                    _preview(),
                    style: theme.textTheme.bodySmall
                        ?.copyWith(fontFamily: 'monospace'),
                  ),
                ),
              ),
            ],
            if (_failed) ...[
              const SizedBox(height: 12),
              Text(
                'The report could not be sent. Check your internet connection '
                'and try again.',
                style: TextStyle(color: theme.colorScheme.error),
              ),
            ],
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        FilledButton(
          onPressed: sending || _reason == null ? null : _send,
          child: Text(sending
              ? 'Sending…'
              : _failed
                  ? 'Try again'
                  : 'Send report'),
        ),
      ],
    );
  }
}

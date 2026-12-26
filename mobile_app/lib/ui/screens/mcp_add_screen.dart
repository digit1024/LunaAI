import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../application/app_controller.dart';
import '../../application/mcp_add.dart';
import '../../data/http/mcp_dto.dart';

/// "Add connector": curated gallery or a custom URL with a live check.
class McpAddScreen extends ConsumerStatefulWidget {
  const McpAddScreen({super.key});

  @override
  ConsumerState<McpAddScreen> createState() => _McpAddScreenState();
}

class _McpAddScreenState extends ConsumerState<McpAddScreen> {
  /// Sends the add request. Returns friendly error copy, or null once the
  /// server was added.
  Future<String?> _add(McpAddRequest request, {required bool oauth}) async {
    final controller = ref.read(appControllerProvider.notifier);
    try {
      await controller.addMcpServer(request, authorize: oauth);
    } on McpApiException catch (e) {
      final label = request.displayName?.trim().isNotEmpty == true
          ? request.displayName!.trim()
          : request.name;
      return mcpFriendlyError(
        e.code,
        label: label,
        host: Uri.tryParse(request.url)?.host ?? request.url,
        message: e.message,
      );
    } catch (e) {
      return e.toString();
    }
    return null;
  }

  void _close() {
    if (mounted) Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    return DefaultTabController(
      length: 2,
      child: Scaffold(
        appBar: AppBar(
          title: const Text('Add connector'),
          bottom: const TabBar(
            tabs: [Tab(text: 'Gallery'), Tab(text: 'Custom URL')],
          ),
        ),
        body: TabBarView(
          children: [
            _GalleryTab(onAdd: _add, onAdded: _close),
            _CustomUrlTab(onAdd: _add, onAdded: _close),
          ],
        ),
      ),
    );
  }
}

typedef _AddCallback = Future<String?> Function(
  McpAddRequest request, {
  required bool oauth,
});

// ---------------------------------------------------------------------------
// Gallery

class _GalleryTab extends ConsumerStatefulWidget {
  const _GalleryTab({required this.onAdd, required this.onAdded});

  final _AddCallback onAdd;
  final VoidCallback onAdded;

  @override
  ConsumerState<_GalleryTab> createState() => _GalleryTabState();
}

class _GalleryTabState extends ConsumerState<_GalleryTab>
    with AutomaticKeepAliveClientMixin {
  late Future<List<McpGalleryEntry>> _gallery;

  @override
  bool get wantKeepAlive => true;

  @override
  void initState() {
    super.initState();
    _gallery = ref.read(appControllerProvider.notifier).loadMcpGallery();
  }

  void _reload() {
    setState(() {
      _gallery = ref.read(appControllerProvider.notifier).loadMcpGallery();
    });
  }

  Future<void> _openForm(McpGalleryEntry entry) async {
    final oauth = entry.auth == 'oauth';
    final added = await showModalBottomSheet<bool>(
      context: context,
      isScrollControlled: true,
      showDragHandle: true,
      builder: (sheetContext) => Padding(
        padding: EdgeInsets.fromLTRB(
          16,
          0,
          16,
          16 + MediaQuery.of(sheetContext).viewInsets.bottom,
        ),
        child: SingleChildScrollView(
          child: _AddForm(
            title: 'Add ${entry.displayName}',
            url: entry.url,
            initialName: _nameFromId(entry.id),
            initialDisplayName: entry.displayName,
            editableHeaders: entry.auth == 'headers',
            headerHint: entry.headerHint,
            needsClientId: entry.needsClientId,
            clientIdHint: entry.clientIdHint,
            submitLabel: oauth ? 'Add & sign in' : 'Add',
            onSubmit: (request) async {
              final error = await widget.onAdd(request, oauth: oauth);
              if (error == null && sheetContext.mounted) {
                Navigator.of(sheetContext).pop(true);
              }
              return error;
            },
          ),
        ),
      ),
    );
    if (added == true) widget.onAdded();
  }

  @override
  Widget build(BuildContext context) {
    super.build(context);
    return FutureBuilder<List<McpGalleryEntry>>(
      future: _gallery,
      builder: (context, snapshot) {
        if (snapshot.connectionState != ConnectionState.done) {
          return const Center(child: CircularProgressIndicator());
        }
        if (snapshot.hasError) {
          return Center(
            child: Padding(
              padding: const EdgeInsets.all(24),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  const Text("Couldn't load the gallery."),
                  const SizedBox(height: 8),
                  OutlinedButton(onPressed: _reload, child: const Text('Retry')),
                ],
              ),
            ),
          );
        }
        final entries = snapshot.data ?? const [];
        if (entries.isEmpty) {
          return const Center(child: Text('No presets available'));
        }
        return ListView.builder(
          padding: const EdgeInsets.symmetric(vertical: 8),
          itemCount: entries.length,
          itemBuilder: (context, i) => _GalleryCard(
            entry: entries[i],
            onAdd: () => _openForm(entries[i]),
          ),
        );
      },
    );
  }
}

/// Gallery ids are already valid names in practice; sanitize anyway.
String _nameFromId(String id) {
  final cleaned = id.toLowerCase().replaceAll(RegExp(r'[^a-z0-9_-]'), '_');
  return cleaned.length > 48 ? cleaned.substring(0, 48) : cleaned;
}

class _GalleryCard extends StatelessWidget {
  const _GalleryCard({required this.entry, required this.onAdd});

  final McpGalleryEntry entry;
  final VoidCallback onAdd;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final authLabel = switch (entry.auth) {
      'oauth' => 'Sign-in',
      'headers' => 'API key',
      _ => 'No sign-in',
    };
    return Card(
      margin: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
      child: Padding(
        padding: const EdgeInsets.fromLTRB(16, 12, 12, 12),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    entry.displayName,
                    style: const TextStyle(fontWeight: FontWeight.w600),
                  ),
                  const SizedBox(height: 4),
                  Text(entry.description),
                  const SizedBox(height: 8),
                  Wrap(
                    spacing: 6,
                    children: [
                      _Chip(label: authLabel, color: colors.secondary),
                      if (entry.needsClientId)
                        _Chip(label: 'Needs client ID', color: colors.outline),
                    ],
                  ),
                ],
              ),
            ),
            const SizedBox(width: 8),
            entry.installed
                ? _Chip(label: 'Installed', color: colors.outline)
                : FilledButton(onPressed: onAdd, child: const Text('Add')),
          ],
        ),
      ),
    );
  }
}

class _Chip extends StatelessWidget {
  const _Chip({required this.label, required this.color});

  final String label;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.15),
        borderRadius: BorderRadius.circular(10),
      ),
      child: Text(
        label,
        style: TextStyle(color: color, fontSize: 12, fontWeight: FontWeight.w600),
      ),
    );
  }
}

// ---------------------------------------------------------------------------
// Custom URL

class _CustomUrlTab extends ConsumerStatefulWidget {
  const _CustomUrlTab({required this.onAdd, required this.onAdded});

  final _AddCallback onAdd;
  final VoidCallback onAdded;

  @override
  ConsumerState<_CustomUrlTab> createState() => _CustomUrlTabState();
}

class _CustomUrlTabState extends ConsumerState<_CustomUrlTab>
    with AutomaticKeepAliveClientMixin {
  final TextEditingController _url = TextEditingController();
  final _HeaderRows _probeHeaders = _HeaderRows();
  late final McpProbeController _probe;

  @override
  bool get wantKeepAlive => true;

  @override
  void initState() {
    super.initState();
    _probe = McpProbeController(ref.read(appControllerProvider.notifier).mcpApi);
  }

  @override
  void dispose() {
    _url.dispose();
    _probeHeaders.dispose();
    _probe.dispose();
    super.dispose();
  }

  void _check() {
    FocusScope.of(context).unfocus();
    _probe.probe(_url.text);
  }

  void _recheckWithHeaders() {
    FocusScope.of(context).unfocus();
    _probe.probe(_probe.url, headers: _probeHeaders.values);
  }

  @override
  Widget build(BuildContext context) {
    super.build(context);
    return ListenableBuilder(
      listenable: _probe,
      builder: (context, _) => ListView(
        padding: const EdgeInsets.all(16),
        children: [
          TextField(
            controller: _url,
            keyboardType: TextInputType.url,
            autocorrect: false,
            decoration: const InputDecoration(
              labelText: 'Server URL',
              hintText: 'https://example.com/mcp',
              border: OutlineInputBorder(),
            ),
            onChanged: (_) => _probe.reset(),
            onSubmitted: (_) => _check(),
          ),
          const SizedBox(height: 12),
          if (_probe.checking)
            Row(
              children: [
                const SizedBox(
                  width: 18,
                  height: 18,
                  child: CircularProgressIndicator(strokeWidth: 2),
                ),
                const SizedBox(width: 12),
                const Expanded(child: Text('Checking the server…')),
                TextButton(onPressed: _probe.cancel, child: const Text('Cancel')),
              ],
            )
          else
            Align(
              alignment: Alignment.centerRight,
              child: FilledButton.tonal(
                onPressed: _check,
                child: const Text('Check'),
              ),
            ),
          const SizedBox(height: 16),
          if (!_probe.checking) ..._resultSection(context),
        ],
      ),
    );
  }

  List<Widget> _resultSection(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    if (_probe.phase == McpProbePhase.failed) {
      return [_Banner(text: _probe.error ?? 'Check failed', color: colors.error)];
    }
    final r = _probe.result;
    if (r == null) return const [];
    final problem = mcpProbeProblem(r, _probe.url);
    if (problem != null) {
      return [
        _Banner(
          text: r.error == null ? problem : '$problem\n${r.error}',
          color: colors.error,
        ),
      ];
    }
    if (r.result == McpProbeKind.needsHeaders) {
      return [
        _Banner(text: 'This server needs an API key', color: colors.tertiary),
        const SizedBox(height: 12),
        _HeaderRowsEditor(rows: _probeHeaders),
        const SizedBox(height: 8),
        Align(
          alignment: Alignment.centerRight,
          child: FilledButton.tonal(
            onPressed: _recheckWithHeaders,
            child: const Text('Check again'),
          ),
        ),
      ];
    }
    final oauth = r.result == McpProbeKind.oauth;
    final summary = oauth
        ? 'Sign in with ${r.issuerHost ?? Uri.tryParse(_probe.url)?.host ?? 'the provider'}'
        : 'No sign-in needed · ${r.toolCount ?? r.tools.length} tools';
    return [
      _Banner(text: summary, color: colors.primary),
      const SizedBox(height: 12),
      _AddForm(
        // A new check (other URL, headers) resets the form.
        key: ValueKey('${_probe.url}|${r.suggestedName}|${r.result}'),
        url: _probe.url,
        fixedHeaders: _probe.headers,
        initialName: r.suggestedName,
        initialDisplayName: r.suggestedDisplayName,
        needsClientId: oauth && r.needsClientId,
        clientIdHint: oauth && r.needsClientId
            ? "This provider doesn't support automatic sign-up. "
                'Enter the client ID of an OAuth app you registered with it.'
            : null,
        submitLabel: oauth ? 'Add & sign in' : 'Add',
        onSubmit: (request) async {
          final error = await widget.onAdd(request, oauth: oauth);
          if (error == null) widget.onAdded();
          return error;
        },
      ),
    ];
  }
}

class _Banner extends StatelessWidget {
  const _Banner({required this.text, required this.color});

  final String text;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.12),
        borderRadius: BorderRadius.circular(8),
      ),
      child: Text(text, style: TextStyle(color: color, fontWeight: FontWeight.w600)),
    );
  }
}

// ---------------------------------------------------------------------------
// Header rows

class _HeaderRow {
  _HeaderRow([String name = ''])
      : name = TextEditingController(text: name),
        value = TextEditingController();

  final TextEditingController name;
  final TextEditingController value;

  void dispose() {
    name.dispose();
    value.dispose();
  }
}

/// Editable `Name: value` header rows.
class _HeaderRows extends ChangeNotifier {
  _HeaderRows() : rows = [_HeaderRow('Authorization')];

  final List<_HeaderRow> rows;

  Map<String, String> get values => {
        for (final r in rows)
          if (r.name.text.trim().isNotEmpty) r.name.text.trim(): r.value.text,
      };

  void add() {
    rows.add(_HeaderRow());
    notifyListeners();
  }

  void removeAt(int i) {
    rows.removeAt(i).dispose();
    notifyListeners();
  }

  @override
  void dispose() {
    for (final r in rows) {
      r.dispose();
    }
    super.dispose();
  }
}

class _HeaderRowsEditor extends StatelessWidget {
  const _HeaderRowsEditor({required this.rows, this.hint});

  final _HeaderRows rows;
  final String? hint;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: rows,
      builder: (context, _) => Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (hint != null) ...[
            Text(hint!, style: Theme.of(context).textTheme.bodySmall),
            const SizedBox(height: 8),
          ],
          for (var i = 0; i < rows.rows.length; i++)
            Padding(
              padding: const EdgeInsets.only(bottom: 8),
              child: Row(
                children: [
                  Expanded(
                    flex: 2,
                    child: TextField(
                      controller: rows.rows[i].name,
                      autocorrect: false,
                      decoration: const InputDecoration(
                        labelText: 'Header',
                        border: OutlineInputBorder(),
                        isDense: true,
                      ),
                    ),
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    flex: 3,
                    child: TextField(
                      controller: rows.rows[i].value,
                      autocorrect: false,
                      obscureText: true,
                      decoration: const InputDecoration(
                        labelText: 'Value',
                        border: OutlineInputBorder(),
                        isDense: true,
                      ),
                    ),
                  ),
                  IconButton(
                    tooltip: 'Remove header',
                    icon: const Icon(Icons.remove_circle_outline),
                    onPressed: rows.rows.length > 1 ? () => rows.removeAt(i) : null,
                  ),
                ],
              ),
            ),
          Align(
            alignment: Alignment.centerLeft,
            child: TextButton.icon(
              onPressed: rows.add,
              icon: const Icon(Icons.add),
              label: const Text('Add header'),
            ),
          ),
        ],
      ),
    );
  }
}

// ---------------------------------------------------------------------------
// Add form

/// Name, display name, optional headers, profiles and Advanced (OAuth client).
class _AddForm extends ConsumerStatefulWidget {
  const _AddForm({
    super.key,
    this.title,
    required this.url,
    required this.initialName,
    required this.initialDisplayName,
    required this.submitLabel,
    required this.onSubmit,
    this.fixedHeaders = const {},
    this.editableHeaders = false,
    this.headerHint,
    this.needsClientId = false,
    this.clientIdHint,
  });

  final String? title;
  final String url;
  final String initialName;
  final String initialDisplayName;
  final String submitLabel;

  /// Returns error copy, or null on success.
  final Future<String?> Function(McpAddRequest request) onSubmit;

  /// Headers that already passed the check (custom URL flow).
  final Map<String, String> fixedHeaders;
  final bool editableHeaders;
  final String? headerHint;
  final bool needsClientId;
  final String? clientIdHint;

  @override
  ConsumerState<_AddForm> createState() => _AddFormState();
}

class _AddFormState extends ConsumerState<_AddForm> {
  late final TextEditingController _name =
      TextEditingController(text: widget.initialName);
  late final TextEditingController _displayName =
      TextEditingController(text: widget.initialDisplayName);
  final TextEditingController _clientId = TextEditingController();
  final TextEditingController _clientSecret = TextEditingController();
  final TextEditingController _scope = TextEditingController();
  final _HeaderRows _headers = _HeaderRows();
  Set<String>? _profiles;
  String? _nameError;
  String? _error;
  bool _busy = false;

  @override
  void dispose() {
    _name.dispose();
    _displayName.dispose();
    _clientId.dispose();
    _clientSecret.dispose();
    _scope.dispose();
    _headers.dispose();
    super.dispose();
  }

  Future<void> _submit() async {
    final name = _name.text.trim();
    if (!kMcpServerNamePattern.hasMatch(name)) {
      setState(() => _nameError = mcpFriendlyError('invalid_name',
          label: name, host: '', message: ''));
      return;
    }
    if (widget.needsClientId && _clientId.text.trim().isEmpty) {
      setState(() => _error = 'Enter a client ID to sign in to this server.');
      return;
    }
    setState(() {
      _busy = true;
      _error = null;
      _nameError = null;
    });
    final request = McpAddRequest(
      name: name,
      url: widget.url,
      displayName: _displayName.text,
      headers: {
        ...widget.fixedHeaders,
        if (widget.editableHeaders) ..._headers.values,
      },
      clientId: _clientId.text,
      clientSecret: _clientSecret.text,
      scope: _scope.text,
      enableForProfiles: (_profiles ?? const <String>{}).toList()..sort(),
    );
    final error = await widget.onSubmit(request);
    if (!mounted) return;
    setState(() {
      _busy = false;
      _error = error;
      if (error != null && error == mcpFriendlyError('name_taken',
          label: '', host: '', message: '')) {
        _nameError = error;
        _error = null;
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final available = ref.watch(
        appControllerProvider.select((s) => s.availableProfiles));
    final current =
        ref.watch(appControllerProvider.select((s) => s.currentProfile));
    _profiles ??= {if (current.isNotEmpty) current};
    final profiles = {...available, if (current.isNotEmpty) current}.toList()
      ..sort();
    final theme = Theme.of(context);

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (widget.title != null) ...[
          Text(widget.title!, style: theme.textTheme.titleMedium),
          const SizedBox(height: 4),
          Text(widget.url, style: theme.textTheme.bodySmall),
          const SizedBox(height: 12),
        ],
        TextField(
          controller: _displayName,
          decoration: const InputDecoration(
            labelText: 'Display name',
            border: OutlineInputBorder(),
          ),
        ),
        const SizedBox(height: 12),
        TextField(
          controller: _name,
          autocorrect: false,
          decoration: InputDecoration(
            labelText: 'Name',
            helperText: 'a–z, 0–9, _ or - (used in tool names)',
            errorText: _nameError,
            border: const OutlineInputBorder(),
          ),
          onChanged: (_) {
            if (_nameError != null) setState(() => _nameError = null);
          },
        ),
        if (widget.editableHeaders) ...[
          const SizedBox(height: 16),
          Text('API key', style: theme.textTheme.titleSmall),
          const SizedBox(height: 8),
          _HeaderRowsEditor(rows: _headers, hint: widget.headerHint),
        ],
        if (profiles.isNotEmpty) ...[
          const SizedBox(height: 12),
          Text('Enable for:', style: theme.textTheme.titleSmall),
          for (final p in profiles)
            CheckboxListTile(
              dense: true,
              contentPadding: EdgeInsets.zero,
              controlAffinity: ListTileControlAffinity.leading,
              title: Text(p),
              value: _profiles!.contains(p),
              onChanged: (v) => setState(() {
                if (v == true) {
                  _profiles!.add(p);
                } else {
                  _profiles!.remove(p);
                }
              }),
            ),
        ],
        if (widget.clientIdHint != null) ...[
          const SizedBox(height: 8),
          Text(widget.clientIdHint!, style: theme.textTheme.bodySmall),
        ],
        ExpansionTile(
          tilePadding: EdgeInsets.zero,
          initiallyExpanded: widget.needsClientId,
          shape: const Border(),
          collapsedShape: const Border(),
          title: const Text('Advanced'),
          children: [
            TextField(
              controller: _clientId,
              autocorrect: false,
              decoration: const InputDecoration(
                labelText: 'OAuth client ID',
                border: OutlineInputBorder(),
              ),
            ),
            const SizedBox(height: 8),
            TextField(
              controller: _clientSecret,
              autocorrect: false,
              obscureText: true,
              decoration: const InputDecoration(
                labelText: 'Client secret (optional)',
                border: OutlineInputBorder(),
              ),
            ),
            const SizedBox(height: 8),
            TextField(
              controller: _scope,
              autocorrect: false,
              decoration: const InputDecoration(
                labelText: 'Scope (optional, space-separated)',
                border: OutlineInputBorder(),
              ),
            ),
            const SizedBox(height: 8),
          ],
        ),
        if (_error != null) ...[
          const SizedBox(height: 8),
          Text(_error!, style: TextStyle(color: theme.colorScheme.error)),
        ],
        const SizedBox(height: 12),
        Align(
          alignment: Alignment.centerRight,
          child: FilledButton(
            onPressed: _busy ? null : _submit,
            child: _busy
                ? const SizedBox(
                    width: 18,
                    height: 18,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : Text(widget.submitLabel),
          ),
        ),
      ],
    );
  }
}

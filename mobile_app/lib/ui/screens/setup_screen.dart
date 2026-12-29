import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../application/app_controller.dart';
import '../../application/app_state.dart';
import '../../core/config/build_config.dart';
import '../../core/config/server_config.dart';
import '../../data/http/server_transport.dart';
import '../../pairing/pairing_code.dart';
import '../../pairing/scan_camera.dart';
import '../widgets/moon_logo.dart';
import '../widgets/pairing_dialog.dart';
import 'scan_code_screen.dart';

class SetupScreen extends ConsumerStatefulWidget {
  const SetupScreen({super.key});

  @override
  ConsumerState<SetupScreen> createState() => _SetupScreenState();
}

class _SetupScreenState extends ConsumerState<SetupScreen> {
  static const _wearSyncChannel = MethodChannel('com.luna.mobile/wear_sync');

  late final TextEditingController _hostController;
  late final TextEditingController _portController;
  late final TextEditingController _apiKeyController;
  bool _sendingToWatch = false;
  bool _obscureApiKey = true;
  String? _problem;

  @override
  void initState() {
    super.initState();
    final config = ref.read(serverConfigProvider);
    _hostController = TextEditingController(text: config.host);
    _portController = TextEditingController(text: config.port.toString());
    _apiKeyController = TextEditingController(text: config.apiKey);
  }

  void _connect() {
    // The port field can hold text that never made it into the config.
    final problem = int.tryParse(_portController.text) == null
        ? 'Enter the port number.'
        : ref.read(serverConfigProvider).problem;
    setState(() => _problem = problem);
    if (problem == null) {
      unawaited(ref.read(appControllerProvider.notifier).connect());
    }
  }

  Future<void> _scan() async {
    final code = await Navigator.of(context).push<PairingCode>(
      MaterialPageRoute(builder: (_) => const ScanCodeScreen()),
    );
    if (code != null) await _pair(code);
  }

  Future<void> _paste() async {
    final PairingCode code;
    try {
      final data = await Clipboard.getData(Clipboard.kTextPlain);
      final text = data?.text ?? '';
      if (text.trim().isEmpty) {
        throw const PairingException(
            'Copy the pairing code first. It begins with "luna://pair".');
      }
      code = PairingCode.parse(text);
    } on PairingException catch (e) {
      if (mounted) setState(() => _problem = e.message);
      return;
    } on PlatformException {
      if (mounted) setState(() => _problem = 'Nothing could be pasted.');
      return;
    }
    // It holds the API key, and other apps can read the clipboard.
    unawaited(Clipboard.setData(const ClipboardData(text: '')));
    await _pair(code);
  }

  Future<void> _pair(PairingCode code) async {
    if (!mounted) return;
    setState(() => _problem = null);
    final app = ref.read(appControllerProvider.notifier);
    final confirmed = await confirmPairing(
      context,
      code,
      currentHost: ref.read(serverConfigProvider).host,
    );
    if (confirmed) unawaited(app.switchServer(code.toConfig()));
  }

  Future<void> _sendConfigToWatch() async {
    if (_sendingToWatch) return;
    setState(() => _sendingToWatch = true);
    try {
      final config = ref.read(serverConfigProvider);
      final result = await _wearSyncChannel.invokeMethod<Map<dynamic, dynamic>>(
        'sendConfigToWatch',
        {
          'host': config.host,
          'port': config.port,
          'apiKey': config.apiKey,
        },
      );
      final success = result?['success'] as bool? ?? false;
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(
              success
                  ? 'Config sent to watch'
                  : 'Watch not reachable: ${result?['error'] ?? 'unknown error'}',
            ),
          ),
        );
      }
    } on PlatformException catch (e) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('Error: ${e.message}')),
        );
      }
    } catch (e) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          const SnackBar(content: Text('Could not reach watch')),
        );
      }
    } finally {
      if (mounted) setState(() => _sendingToWatch = false);
    }
  }

  @override
  void dispose() {
    _hostController.dispose();
    _portController.dispose();
    _apiKeyController.dispose();
    super.dispose();
  }

  void _updateControllersFromConfig(ServerConfig config) {
    if (_hostController.text != config.host) {
      _hostController.text = config.host;
    }
    if (_portController.text != config.port.toString()) {
      _portController.text = config.port.toString();
    }
    if (_apiKeyController.text != config.apiKey) {
      _apiKeyController.text = config.apiKey;
    }
  }

  @override
  Widget build(BuildContext context) {
    final appState = ref.watch(appControllerProvider);
    final config = ref.watch(serverConfigProvider);
    final error = _problem ?? appState.error;
    final colorScheme = Theme.of(context).colorScheme;
    final build = ref.watch(buildConfigProvider);

    // Update controllers when config changes (e.g., when loaded from prefs)
    _updateControllersFromConfig(config);

    final serverConfigNotifier = ref.read(serverConfigProvider.notifier);

    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.symmetric(vertical: 24),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const MoonLogo(size: 96),
            const SizedBox(height: 16),
            Text(
              'Welcome to Luna',
              style: Theme.of(context).textTheme.headlineMedium,
            ),
            const SizedBox(height: 8),
            ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 340),
              child: const Text(
                'This app needs your own Luna server: a free program that '
                'runs on your computer. The app does not work without it.',
                textAlign: TextAlign.center,
              ),
            ),
            TextButton.icon(
              onPressed: () => unawaited(
                ref.read(externalBrowserProvider).open(kServerSetupUrl),
              ),
              icon: const Icon(Icons.open_in_new, size: 16),
              label: const Text('How to set up a server'),
            ),
            // Settings also have this link, but open only once connected.
            if (build.privacyUrl case final privacyUrl?)
              TextButton(
                onPressed: () => unawaited(
                  ref.read(externalBrowserProvider).open(privacyUrl.toString()),
                ),
                child: const Text('Privacy policy'),
              ),
            const SizedBox(height: 8),
            if (error != null && appState.pane == ActivePane.setup) ...[
              Padding(
                padding: const EdgeInsets.symmetric(horizontal: 16.0),
                child: Text(
                  error,
                  style: TextStyle(color: Theme.of(context).colorScheme.error),
                  textAlign: TextAlign.center,
                ),
              ),
              const SizedBox(height: 16),
            ],
            ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 300),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  if (ref.watch(canScanProvider)) ...[
                    FilledButton.icon(
                      onPressed: _scan,
                      icon: const Icon(Icons.qr_code_scanner),
                      label: const Text('Scan QR code'),
                    ),
                    const SizedBox(height: 8),
                  ],
                  OutlinedButton.icon(
                    onPressed: _paste,
                    icon: const Icon(Icons.content_paste),
                    label: const Text('Paste code'),
                  ),
                  const SizedBox(height: 8),
                  Text(
                    'Your Luna server can show the pairing code.',
                    textAlign: TextAlign.center,
                    style: Theme.of(context).textTheme.bodySmall,
                  ),
                  const SizedBox(height: 16),
                  Text(
                    'Or enter it yourself',
                    textAlign: TextAlign.center,
                    style: Theme.of(context).textTheme.titleSmall,
                  ),
                  const SizedBox(height: 16),
                  TextField(
                    controller: _hostController,
                    keyboardType: TextInputType.url,
                    autocorrect: false,
                    decoration: const InputDecoration(
                      labelText: 'Host',
                      hintText: 'luna.example.com',
                      border: OutlineInputBorder(),
                    ),
                    onChanged: serverConfigNotifier.updateHost,
                  ),
                  const SizedBox(height: 16),
                  TextField(
                    controller: _portController,
                    keyboardType: TextInputType.number,
                    decoration: const InputDecoration(
                      labelText: 'Port',
                      hintText: '443',
                      border: OutlineInputBorder(),
                    ),
                    onChanged: (value) {
                      final port = int.tryParse(value);
                      if (port != null) {
                        serverConfigNotifier.updatePort(port);
                      }
                    },
                  ),
                  const SizedBox(height: 16),
                  TextField(
                    controller: _apiKeyController,
                    obscureText: _obscureApiKey,
                    autocorrect: false,
                    enableSuggestions: false,
                    decoration: InputDecoration(
                      labelText: 'API Key',
                      border: const OutlineInputBorder(),
                      suffixIcon: IconButton(
                        icon: Icon(
                          _obscureApiKey
                              ? Icons.visibility
                              : Icons.visibility_off,
                        ),
                        tooltip: _obscureApiKey ? 'Show key' : 'Hide key',
                        onPressed: () =>
                            setState(() => _obscureApiKey = !_obscureApiKey),
                      ),
                    ),
                    onChanged: serverConfigNotifier.updateApiKey,
                  ),
                  const SizedBox(height: 8),
                  SwitchListTile(
                    contentPadding: EdgeInsets.zero,
                    title: const Text(kAllowUnencryptedLabel),
                    subtitle: Text(
                      config.allowUnencrypted
                          ? 'Warning: if the server has no HTTPS, anyone on '
                              'the network can read your API key, chats and '
                              'files. Use it only on a network you trust.'
                          : 'Only for a server without HTTPS on a network '
                              'you trust.',
                      style: config.allowUnencrypted
                          ? TextStyle(color: colorScheme.error)
                          : null,
                    ),
                    value: config.allowUnencrypted,
                    onChanged: serverConfigNotifier.updateAllowUnencrypted,
                  ),
                  const Divider(),
                ],
              ),
            ),
            const SizedBox(height: 24),
            FilledButton.tonal(
              onPressed: appState.connection == ConnectionStatus.connecting
                  ? null
                  : _connect,
              child: Text(
                appState.connection == ConnectionStatus.connecting
                    ? 'Connecting...'
                    : 'Connect',
              ),
            ),
            if (build.watchSync) ...[
              const SizedBox(height: 12),
              OutlinedButton.icon(
                onPressed: _sendingToWatch ? null : _sendConfigToWatch,
                icon: _sendingToWatch
                    ? const SizedBox(
                        width: 16,
                        height: 16,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.watch_outlined, size: 18),
                label: Text(_sendingToWatch ? 'Sending…' : 'Send to Watch'),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

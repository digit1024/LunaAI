import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../application/app_controller.dart';
import '../../core/config/server_config.dart';
import '../../data/http/server_transport.dart';
import '../../services/tts_provider_resolver.dart';
import '../../voice/ambient_sound.dart';
import '../../voice/language_detector.dart';
import '../../voice/stt_service.dart';
import '../../voice/turn_detector.dart';
import '../../voice/voice_catalog.dart';
import '../../voice/voice_models.dart';
import '../../voice/voice_preferences.dart';
import '../../voice/voice_recorder.dart';
import '../widgets/audio_consent_dialog.dart';

const _languages = <String, String>{
  kAutoLanguage: 'Automatic',
  'en-US': 'English (US)',
  'en-GB': 'English (UK)',
  'pl-PL': 'Polish',
  'de-DE': 'German',
  'fr-FR': 'French',
  'es-ES': 'Spanish',
  'it-IT': 'Italian',
  'pt-BR': 'Portuguese (Brazil)',
  'pt-PT': 'Portuguese (Portugal)',
  'ru-RU': 'Russian',
  'uk-UA': 'Ukrainian',
  'cs-CZ': 'Czech',
  'sk-SK': 'Slovak',
  'nl-NL': 'Dutch',
  'sv-SE': 'Swedish',
  'da-DK': 'Danish',
  'fi-FI': 'Finnish',
  'nb-NO': 'Norwegian',
  'hu-HU': 'Hungarian',
  'ro-RO': 'Romanian',
  'tr-TR': 'Turkish',
  'el-GR': 'Greek',
  'he-IL': 'Hebrew',
  'ar-SA': 'Arabic',
  'hi-IN': 'Hindi',
  'ja-JP': 'Japanese',
  'ko-KR': 'Korean',
  'zh-CN': 'Chinese (Mandarin)',
  'th-TH': 'Thai',
  'vi-VN': 'Vietnamese',
  'id-ID': 'Indonesian',
};

class VoiceSettingsScreen extends ConsumerStatefulWidget {
  const VoiceSettingsScreen({super.key});

  @override
  ConsumerState<VoiceSettingsScreen> createState() =>
      _VoiceSettingsScreenState();
}

class _VoiceSettingsScreenState extends ConsumerState<VoiceSettingsScreen> {
  late final TextEditingController _sttKey;
  late final TextEditingController _ttsKey;
  late final TextEditingController _sttEndpoint;
  late final TextEditingController _sttModel;
  late final TextEditingController _sttExtra;
  late final TextEditingController _ttsEndpoint;
  late final TextEditingController _ttsModel;
  late final TextEditingController _ttsVoice;
  late final TextEditingController _ttsExtra;

  bool _loading = true;
  bool _obscureSttKey = true;
  bool _obscureTtsKey = true;
  bool _testingMic = false;
  bool _previewing = false;

  /// Plays while its loudness is being set.
  AmbientSound? _workingSound;
  Future<void>? _workingSoundReady;
  late final AppLifecycleListener _lifecycle =
      AppLifecycleListener(onInactive: () => _workingSound?.stop());

  @override
  void initState() {
    super.initState();
    _lifecycle;
    _sttKey = TextEditingController();
    _ttsKey = TextEditingController();
    _sttEndpoint = TextEditingController();
    _sttModel = TextEditingController();
    _sttExtra = TextEditingController();
    _ttsEndpoint = TextEditingController();
    _ttsModel = TextEditingController();
    _ttsVoice = TextEditingController();
    _ttsExtra = TextEditingController();
    unawaited(_reload());
  }

  Future<void> _reload() async {
    final notifier = ref.read(voicePreferencesProvider.notifier);
    await notifier.ensureLoaded();
    final prefs = ref.read(voicePreferencesProvider);
    final sttKey = await notifier.getApiKey(prefs.stt.providerId);
    final ttsKey = await notifier.getApiKey(prefs.tts.providerId);
    if (!mounted) return;
    setState(() {
      _sttKey.text = sttKey ?? '';
      _ttsKey.text = ttsKey ?? '';
      _sttEndpoint.text = prefs.stt.endpointOverride;
      _sttModel.text = prefs.stt.modelOverride;
      _sttExtra.text = prefs.stt.extraParamsJson;
      _ttsEndpoint.text = prefs.tts.endpointOverride;
      _ttsModel.text = prefs.tts.modelOverride;
      _ttsVoice.text = prefs.tts.voice;
      _ttsExtra.text = prefs.tts.extraParamsJson;
      _loading = false;
    });
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    unawaited(_workingSound?.dispose());
    _sttKey.dispose();
    _ttsKey.dispose();
    _sttEndpoint.dispose();
    _sttModel.dispose();
    _sttExtra.dispose();
    _ttsEndpoint.dispose();
    _ttsModel.dispose();
    _ttsVoice.dispose();
    _ttsExtra.dispose();
    super.dispose();
  }

  Future<void> _previewWorkingSound(double loudness) async {
    // A running voice mode has the new loudness already, and its microphone
    // would take the preview for somebody speaking.
    if (ref.read(appControllerProvider).isVoiceModeActive) return;
    final sound = _workingSound ??=
        AmbientSound(playerId: 'voice_ambient_preview');
    sound.loudness = loudness;
    await (_workingSoundReady ??= sound.init());
    if (!mounted || !ref.read(voicePreferencesProvider).ambientSound) return;
    sound.preview();
  }

  Future<void> _previewVoice() async {
    if (_previewing) return;
    setState(() => _previewing = true);
    try {
      final provider = ref.read(ttsProviderResolver);
      await provider.stop();
      await provider.speak('Hello, this is Luna. How can I help you today?');
    } catch (e) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('Voice preview failed: $e')),
        );
      }
    } finally {
      if (mounted) setState(() => _previewing = false);
    }
  }

  Future<void> _testMicrophone() async {
    if (_testingMic) return;
    if (!await ensureAudioConsent(context, ref) || !mounted) return;
    setState(() => _testingMic = true);
    final recorder = VoiceRecorderService();
    try {
      await recorder.start();
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          const SnackBar(content: Text('Recording for 3 seconds…')),
        );
      }
      await Future<void>.delayed(const Duration(seconds: 3));
      final path = await recorder.stop();
      if (path == null) throw SttException('Recording failed');
      final text = await ref.read(sttServiceProvider).transcribeFile(path);
      if (!mounted) return;
      await showDialog<void>(
        context: context,
        builder: (ctx) => AlertDialog(
          title: const Text('Transcription'),
          content: Text(text),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(ctx),
              child: const Text('Close'),
            ),
          ],
        ),
      );
    } catch (e) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('Microphone test failed: $e')),
        );
      }
    } finally {
      await recorder.dispose();
      if (mounted) setState(() => _testingMic = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final prefs = ref.watch(voicePreferencesProvider);
    final notifier = ref.read(voicePreferencesProvider.notifier);
    final sttProvider = VoiceCatalog.provider(prefs.stt.providerId);
    final sttModels = VoiceCatalog.sttModelsFor(prefs.stt.providerId);
    final sttPreset =
        VoiceCatalog.sttModel(prefs.stt.providerId, prefs.stt.modelId);
    final ttsProvider = VoiceCatalog.provider(prefs.tts.providerId);
    final ttsModels = VoiceCatalog.ttsModelsFor(prefs.tts.providerId);
    final ttsPreset =
        VoiceCatalog.ttsModel(prefs.tts.providerId, prefs.tts.modelId);

    final sttProviders = VoiceCatalog.providers
        .where((p) => p.sttProtocol != null)
        .toList();
    final ttsProviders =
        VoiceCatalog.providers.where((p) => p.ttsProtocol != null).toList();

    final currentLanguage = _languages.containsKey(prefs.language)
        ? prefs.language
        : (_languages.keys.first);

    if (_loading) {
      return const Scaffold(
        body: Center(child: CircularProgressIndicator()),
      );
    }

    return Scaffold(
      appBar: AppBar(title: const Text('Voice Mode')),
      body: ListView(
        padding: const EdgeInsets.all(16),
        children: [
          _sectionTitle('Input'),
          const SizedBox(height: 8),
          SegmentedButton<VoiceInputMode>(
            segments: const [
              ButtonSegment(
                value: VoiceInputMode.handsFree,
                label: Text('Hands-free'),
                icon: Icon(Icons.graphic_eq),
              ),
              ButtonSegment(
                value: VoiceInputMode.tap,
                label: Text('Tap'),
                icon: Icon(Icons.touch_app),
              ),
              ButtonSegment(
                value: VoiceInputMode.hold,
                label: Text('Hold'),
                icon: Icon(Icons.pan_tool_alt),
              ),
            ],
            selected: {prefs.inputMode},
            onSelectionChanged: (selected) {
              notifier.setInputMode(selected.first);
            },
          ),
          const SizedBox(height: 8),
          Text(
            switch (prefs.inputMode) {
              VoiceInputMode.handsFree =>
                'Just talk. Luna replies when you pause and listens again '
                    'after answering. Press and hold the orb to keep talking '
                    'through a long pause; tap it to send right away.',
              VoiceInputMode.tap =>
                'Tap the microphone to start, tap again to stop.',
              VoiceInputMode.hold =>
                'Press and hold the microphone; release to transcribe.',
            },
            style: Theme.of(context).textTheme.bodySmall,
          ),
          if (prefs.inputMode == VoiceInputMode.handsFree) ...[
            const SizedBox(height: 16),
            Text('Pause before replying',
                style: Theme.of(context).textTheme.labelLarge),
            const SizedBox(height: 8),
            SegmentedButton<VoiceTurnPatience>(
              segments: const [
                ButtonSegment(
                  value: VoiceTurnPatience.quick,
                  label: Text('Short'),
                ),
                ButtonSegment(
                  value: VoiceTurnPatience.balanced,
                  label: Text('Normal'),
                ),
                ButtonSegment(
                  value: VoiceTurnPatience.relaxed,
                  label: Text('Long'),
                ),
              ],
              selected: {prefs.turnPatience},
              onSelectionChanged: (selected) {
                notifier.setTurnPatience(selected.first);
              },
            ),
            const SizedBox(height: 8),
            Text(
              'Luna waits longer when your sentence sounds unfinished '
              '("…and", "so…"). Choose Long if it still cuts you off.',
              style: Theme.of(context).textTheme.bodySmall,
            ),
            const SizedBox(height: 8),
            SwitchListTile(
              contentPadding: EdgeInsets.zero,
              title: const Text('Interrupt by voice'),
              subtitle: const Text(
                'Just start talking while Luna speaks to cut in; a quick '
                '"mhm" won\'t stop her. Works best with headphones. On the '
                'speaker the phone switches to call audio so it does not hear '
                'Luna herself, and you may need to speak up.',
              ),
              value: prefs.bargeIn,
              onChanged: notifier.setBargeIn,
            ),
          ],
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            title: const Text('Sound while working'),
            subtitle: const Text(
              'A soft background sound while Luna thinks or uses tools.',
            ),
            value: prefs.ambientSound,
            onChanged: (value) {
              if (!value) _workingSound?.stop();
              notifier.setAmbientSound(value);
            },
          ),
          _LoudnessSlider(
            value: prefs.ambientLoudness,
            enabled: prefs.ambientSound,
            onChanged: (value) {
              notifier.setAmbientLoudness(value, save: false);
              unawaited(_previewWorkingSound(value));
            },
            onChangeEnd: notifier.setAmbientLoudness,
          ),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            title: const Text('Use Bluetooth microphone'),
            subtitle: const Text(
              'Talk through Bluetooth headphones or your car, like in a phone '
              'call. Luna\'s voice will sound more like a call too. When off, '
              'the phone listens, and in the car you interrupt Luna by tapping.',
            ),
            value: prefs.bluetoothMic,
            onChanged: notifier.setBluetoothMic,
          ),
          const SizedBox(height: 16),
          DropdownButtonFormField<String>(
            value: currentLanguage,
            decoration: InputDecoration(
              labelText: 'Language',
              helperText: currentLanguage == kAutoLanguage
                  ? 'Detected from what you say and what Luna answers'
                  : 'Used to understand you and to speak',
              border: const OutlineInputBorder(),
            ),
            isExpanded: true,
            items: _languages.entries
                .map(
                  (e) => DropdownMenuItem(
                    value: e.key,
                    child: Text(e.value),
                  ),
                )
                .toList(),
            onChanged: (value) {
              if (value != null) notifier.setLanguage(value);
            },
          ),
          const SizedBox(height: 24),
          const Divider(),
          _sectionTitle('Speech to text'),
          const SizedBox(height: 8),
          DropdownButtonFormField<String>(
            value: prefs.stt.providerId,
            decoration: const InputDecoration(
              labelText: 'Provider',
              border: OutlineInputBorder(),
            ),
            isExpanded: true,
            items: sttProviders
                .map(
                  (p) => DropdownMenuItem(
                    value: p.id,
                    child: Text(p.label),
                  ),
                )
                .toList(),
            onChanged: (value) async {
              if (value == null) return;
              await notifier.setSttProvider(value);
              await _reload();
            },
          ),
          const SizedBox(height: 12),
          DropdownButtonFormField<String>(
            value: sttModels.any((m) => m.id == prefs.stt.modelId)
                ? prefs.stt.modelId
                : sttModels.first.id,
            decoration: const InputDecoration(
              labelText: 'Model',
              border: OutlineInputBorder(),
            ),
            isExpanded: true,
            items: sttModels
                .map(
                  (m) => DropdownMenuItem(
                    value: m.id,
                    child: Text(m.label),
                  ),
                )
                .toList(),
            onChanged: (value) {
              if (value != null) notifier.setSttModel(value);
            },
          ),
          const SizedBox(height: 8),
          Text(
            'Max request: ${sttPreset.maxAudioSeconds}s · '
            'Vocabulary hints: ${sttPreset.supportsVocabularyHint ? 'supported' : 'not supported'}',
            style: Theme.of(context).textTheme.bodySmall,
          ),
          if (sttProvider.requiresApiKey) ...[
            const SizedBox(height: 12),
            TextField(
              controller: _sttKey,
              obscureText: _obscureSttKey,
              decoration: InputDecoration(
                labelText: '${sttProvider.label} API key',
                helperText: 'Stored in secure storage on this device',
                border: const OutlineInputBorder(),
                suffixIcon: IconButton(
                  icon: Icon(
                    _obscureSttKey ? Icons.visibility : Icons.visibility_off,
                  ),
                  onPressed: () =>
                      setState(() => _obscureSttKey = !_obscureSttKey),
                ),
              ),
              onChanged: (value) {
                unawaited(notifier.setApiKey(sttProvider.id, value));
              },
            ),
          ],
          ExpansionTile(
            title: const Text('Advanced'),
            tilePadding: EdgeInsets.zero,
            childrenPadding: const EdgeInsets.only(bottom: 8),
            children: [
              TextField(
                controller: _sttEndpoint,
                decoration: InputDecoration(
                  labelText: 'Endpoint override',
                  errorText: _endpointProblem(prefs.stt.endpointOverride),
                  errorMaxLines: 3,
                  border: const OutlineInputBorder(),
                ),
                onChanged: (value) =>
                    notifier.setSttEndpointOverride(value),
              ),
              const SizedBox(height: 8),
              TextField(
                controller: _sttModel,
                decoration: const InputDecoration(
                  labelText: 'Model override',
                  border: OutlineInputBorder(),
                ),
                onChanged: (value) => notifier.setSttModelOverride(value),
              ),
              const SizedBox(height: 8),
              TextField(
                controller: _sttExtra,
                maxLines: 2,
                decoration: const InputDecoration(
                  labelText: 'Extra params (JSON)',
                  helperText: 'Merged into the request body',
                  border: OutlineInputBorder(),
                ),
                onChanged: (value) => notifier.setSttExtraParams(value),
              ),
            ],
          ),
          const SizedBox(height: 8),
          OutlinedButton.icon(
            onPressed: _testingMic ? null : _testMicrophone,
            icon: _testingMic
                ? const SizedBox(
                    width: 16,
                    height: 16,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : const Icon(Icons.mic),
            label: const Text('Test microphone (3s)'),
          ),
          const SizedBox(height: 24),
          const Divider(),
          _sectionTitle('Text to speech'),
          const SizedBox(height: 8),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            title: const Text('Speak assistant replies'),
            value: prefs.ttsEnabled,
            onChanged: notifier.setTtsEnabled,
          ),
          DropdownButtonFormField<String>(
            value: prefs.tts.providerId,
            decoration: const InputDecoration(
              labelText: 'Provider',
              border: OutlineInputBorder(),
            ),
            isExpanded: true,
            items: ttsProviders
                .map(
                  (p) => DropdownMenuItem(
                    value: p.id,
                    child: Text(p.label),
                  ),
                )
                .toList(),
            onChanged: (value) async {
              if (value == null) return;
              await notifier.setTtsProvider(value);
              await _reload();
            },
          ),
          const SizedBox(height: 12),
          DropdownButtonFormField<String>(
            value: ttsModels.any((m) => m.id == prefs.tts.modelId)
                ? prefs.tts.modelId
                : ttsModels.first.id,
            decoration: const InputDecoration(
              labelText: 'Model',
              border: OutlineInputBorder(),
            ),
            isExpanded: true,
            items: ttsModels
                .map(
                  (m) => DropdownMenuItem(
                    value: m.id,
                    child: Text(m.label),
                  ),
                )
                .toList(),
            onChanged: (value) async {
              if (value == null) return;
              await notifier.setTtsModel(value);
              await _reload();
            },
          ),
          const SizedBox(height: 8),
          Text(
            'Max text per request: ${ttsPreset.maxChars} characters',
            style: Theme.of(context).textTheme.bodySmall,
          ),
          if (prefs.tts.providerId == 'qwen' &&
              prefs.language != kAutoLanguage &&
              VoicePreferencesNotifier.languageToQwenName(prefs.language) ==
                  'Auto') ...[
            const SizedBox(height: 6),
            Text(
              'Qwen TTS does not support this language. Choose another TTS provider for correct pronunciation.',
              style: TextStyle(color: Theme.of(context).colorScheme.error),
            ),
          ],
          if (!ttsProvider.isBuiltIn) ...[
            const SizedBox(height: 12),
            if (ttsPreset.voices.isNotEmpty) ...[
              DropdownButtonFormField<String>(
                value: ttsPreset.voices.contains(prefs.tts.voice)
                    ? prefs.tts.voice
                    : null,
                decoration: const InputDecoration(
                  labelText: 'Voice preset',
                  border: OutlineInputBorder(),
                ),
                isExpanded: true,
                items: ttsPreset.voices
                    .map(
                      (v) => DropdownMenuItem(
                        value: v,
                        child: Text(v),
                      ),
                    )
                    .toList(),
                onChanged: (value) {
                  if (value == null) return;
                  _ttsVoice.text = value;
                  notifier.setTtsVoice(value);
                },
              ),
              const SizedBox(height: 8),
            ],
            TextField(
              controller: _ttsVoice,
              decoration: const InputDecoration(
                labelText: 'Voice',
                helperText: 'Enter any voice ID supported by the provider',
                border: OutlineInputBorder(),
              ),
              onChanged: (value) => notifier.setTtsVoice(value),
            ),
            if (ttsProvider.requiresApiKey) ...[
              const SizedBox(height: 12),
              TextField(
                controller: _ttsKey,
                obscureText: _obscureTtsKey,
                decoration: InputDecoration(
                  labelText: '${ttsProvider.label} API key',
                  helperText: 'Stored in secure storage on this device',
                  border: const OutlineInputBorder(),
                  suffixIcon: IconButton(
                    icon: Icon(
                      _obscureTtsKey
                          ? Icons.visibility
                          : Icons.visibility_off,
                    ),
                    onPressed: () =>
                        setState(() => _obscureTtsKey = !_obscureTtsKey),
                  ),
                ),
                onChanged: (value) {
                  unawaited(notifier.setApiKey(ttsProvider.id, value));
                },
              ),
            ],
            ExpansionTile(
              title: const Text('Advanced'),
              tilePadding: EdgeInsets.zero,
              childrenPadding: const EdgeInsets.only(bottom: 8),
              children: [
                TextField(
                  controller: _ttsEndpoint,
                  decoration: InputDecoration(
                    labelText: 'Endpoint override',
                    errorText: _endpointProblem(prefs.tts.endpointOverride),
                    errorMaxLines: 3,
                    border: const OutlineInputBorder(),
                  ),
                  onChanged: (value) =>
                      notifier.setTtsEndpointOverride(value),
                ),
                const SizedBox(height: 8),
                TextField(
                  controller: _ttsModel,
                  decoration: const InputDecoration(
                    labelText: 'Model override',
                    border: OutlineInputBorder(),
                  ),
                  onChanged: (value) => notifier.setTtsModelOverride(value),
                ),
                const SizedBox(height: 8),
                TextField(
                  controller: _ttsExtra,
                  maxLines: 2,
                  decoration: const InputDecoration(
                    labelText: 'Extra params (JSON)',
                    helperText: 'Merged into the request body',
                    border: OutlineInputBorder(),
                  ),
                  onChanged: (value) => notifier.setTtsExtraParams(value),
                ),
              ],
            ),
          ],
          const SizedBox(height: 8),
          OutlinedButton.icon(
            onPressed: _previewing ? null : _previewVoice,
            icon: _previewing
                ? const SizedBox(
                    width: 16,
                    height: 16,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : const Icon(Icons.volume_up),
            label: const Text('Preview voice'),
          ),
          const SizedBox(height: 32),
        ],
      ),
    );
  }

  String? _endpointProblem(String endpoint) {
    final uri = Uri.tryParse(endpoint);
    if (endpoint.isEmpty ||
        (uri != null && ref.watch(serverConfigProvider).allowsUri(uri))) {
      return null;
    }
    return 'Use an https:// address, or turn on "$kAllowUnencryptedLabel" in '
        'Settings > Connection.';
  }

  Widget _sectionTitle(String text) {
    return Text(
      text,
      style: Theme.of(context)
          .textTheme
          .titleMedium
          ?.copyWith(fontWeight: FontWeight.w600),
    );
  }
}

class _LoudnessSlider extends StatelessWidget {
  const _LoudnessSlider({
    required this.value,
    required this.enabled,
    required this.onChanged,
    required this.onChangeEnd,
  });

  final double value;
  final bool enabled;
  final ValueChanged<double> onChanged;
  final ValueChanged<double> onChangeEnd;

  @override
  Widget build(BuildContext context) {
    final percent = '${(value * 100).round()}%';
    return Row(
      children: [
        ExcludeSemantics(
          child: Icon(
            Icons.volume_down,
            color: enabled ? null : Theme.of(context).disabledColor,
          ),
        ),
        Expanded(
          child: MergeSemantics(
            child: Semantics(
              label: 'Loudness of the working sound',
              child: Slider(
                value: value,
                divisions: 20,
                label: percent,
                semanticFormatterCallback: (v) => '${(v * 100).round()}%',
                onChanged: enabled ? onChanged : null,
                onChangeEnd: enabled ? onChangeEnd : null,
              ),
            ),
          ),
        ),
        SizedBox(
          width: 48,
          child: ExcludeSemantics(
            child: Text(percent, textAlign: TextAlign.end),
          ),
        ),
      ],
    );
  }
}

import 'dart:async';
import 'dart:convert';
import 'dart:io' show HttpDate;

import 'package:clock/clock.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:http/http.dart' as http;

import '../core/config/server_config.dart';
import '../services/tts_provider.dart';
import '../tts/speech_planner.dart';
import '../tts/speech_progress.dart';
import '../tts/speech_timing.dart';
import '../tts/tts_audio_sink.dart';
import '../tts/tts_playback_pipeline.dart';
import '../tts/tts_text_chunker.dart';
import 'voice_audio_route.dart';
import 'voice_catalog.dart';
import 'voice_models.dart';
import 'voice_preferences.dart';

/// Upper bound for a single synthesis request. Synthesis of chunk N+1 overlaps
/// playback of chunk N, so this only needs to cover a badly stalled provider.
const Duration kTtsRequestTimeout = Duration(seconds: 60);

/// The same for a short text such as the opener, which the listener waits for.
const Duration kTtsShortRequestTimeout = Duration(seconds: 25);

/// TTS adapter for OpenAI-compatible `/audio/speech` and DashScope TTS.
///
/// Long messages are split into chunks that are synthesised ahead of time and
/// handed to a [GaplessAudioSink], which keeps one clip prepared while the
/// previous one is still audible.
class RemoteTtsProvider implements StreamingTtsProvider, DuckableTts {
  RemoteTtsProvider(this._ref, {TtsFallbackVoice? fallback})
      : _fallback = fallback;

  final Ref _ref;

  /// The phone's own voice, for parts the service gave no audio for.
  final TtsFallbackVoice? _fallback;

  /// Remembered `response_format` per model, so a provider that rejects the
  /// preferred format is not probed again for every chunk.
  final Map<String, String> _formatCache = {};

  /// What was learned about the speed of each voice.
  final Map<String, SpeechTiming> _timings = {};

  /// A failed piece longer than this is tried again in smaller ones.
  static const int _splitFailedAbove = 220;

  http.Client? _client;
  TtsAudioSink? _sink;
  TtsPlaybackPipeline? _pipeline;
  _PieceTracker? _pieces;
  VoidCallback? _pendingOnComplete;
  int _generation = 0;

  @override
  Future<void> speak(String text, {VoidCallback? onComplete}) async {
    final trimmed = text.trim();
    if (trimmed.isEmpty) {
      onComplete?.call();
      return;
    }
    final stream = openStream(onComplete: onComplete);
    stream.add(trimmed);
    stream.close();
    await stream.done;
  }

  @override
  SpeechStream openStream({
    VoidCallback? onComplete,
    SpeechProgressCallback? onSpeaking,
    SpeechProgressCallback? onHeard,
    SpeechProblemCallback? onProblem,
  }) {
    final generation = ++_generation;
    // The speech this one replaces is over.
    _callComplete();
    _pendingOnComplete = onComplete;
    final stream = _RemoteSpeechStream();
    unawaited(_runStream(generation, stream, onSpeaking, onHeard, onProblem));
    return stream;
  }

  /// Volume while ducked: low enough that echo stays under the barge-in
  /// threshold, high enough that the user still hears where Luna was.
  static const double duckedVolume = 0.2;
  @override
  Future<void> setDucked(bool ducked) async {
    final sink = _sink;
    if (sink is GaplessAudioSink) {
      await sink.setVolume(ducked ? duckedVolume : 1.0);
    }
  }

  Future<void> _runStream(
    int generation,
    _RemoteSpeechStream stream,
    SpeechProgressCallback? onSpeaking,
    SpeechProgressCallback? onHeard,
    SpeechProblemCallback? onProblem,
  ) async {
    void problem(SpeechProblem value) {
      if (generation == _generation) onProblem?.call(value);
    }


    await _cancelCurrent();
    if (generation != _generation) {
      stream._finish();
      return;
    }

    final prefs = _ref.read(voicePreferencesProvider);
    final config = prefs.tts;
    final provider = VoiceCatalog.provider(config.providerId);
    final preset = VoiceCatalog.ttsModel(config.providerId, config.modelId);

    final endpoint = config.endpointOverride.isNotEmpty
        ? config.endpointOverride
        : (provider.ttsEndpoint ?? '');
    final model =
        config.modelOverride.isNotEmpty ? config.modelOverride : preset.model;
    final voice = config.voice.isNotEmpty ? config.voice : preset.defaultVoice;

    if (endpoint.isEmpty || model.isEmpty) {
      debugPrint('TTS: endpoint/model is not configured');
      problem(SpeechProblem.partSkipped);
      _callComplete();
      stream._finish();
      return;
    }
    final endpointUri = Uri.tryParse(endpoint);
    if (endpointUri == null ||
        !_ref.read(serverConfigProvider).allowsUri(endpointUri)) {
      debugPrint('TTS: unencrypted endpoint is not allowed');
      problem(SpeechProblem.partSkipped);
      _callComplete();
      stream._finish();
      return;
    }

    String? apiKey;
    if (provider.requiresApiKey) {
      apiKey = await _ref
          .read(voicePreferencesProvider.notifier)
          .getApiKey(config.providerId);
      if (apiKey == null || apiKey.trim().isEmpty) {
        debugPrint('TTS: API key is not configured');
        problem(SpeechProblem.partSkipped);
        if (generation == _generation) _callComplete();
        stream._finish();
        return;
      }
    }
    if (generation != _generation) {
      stream._finish();
      return;
    }

    void log(String message) => debugPrint('TTS[$generation]: $message');

    final timing = _timings['$endpoint|$model|$voice'] ??= SpeechTiming();
    final feed = TtsChunkFeed();
    final planner = SpeechPlanner(
      timing: timing,
      maxChars: preset.maxChars,
      release: feed.add,
      onDone: feed.close,
      log: log,
    );
    late final GaplessAudioSink sink;
    final pieces = _PieceTracker(
      planner: planner,
      timing: timing,
      position: () => sink.playingPosition(),
      onSentence: (text) {
        if (generation == _generation) onSpeaking?.call(text);
      },
      onHeard: (text) {
        if (generation == _generation) onHeard?.call(text);
      },
      log: log,
    );

    final client = http.Client();
    late final TtsPlaybackPipeline pipeline;
    sink = GaplessAudioSink(
      audioContext: VoiceAudioRoute.ttsContext,
      onClipStarted: (clip) =>
          pieces.clipStarted(clip, sink.playingLength),
      onClipFinished: (_) => pieces.speechFinished(),
      onUnplayable: (clip) => pipeline.replaceClip(clip),
    );
    final protocol = provider.ttsProtocol ?? VoiceApiProtocol.openAiSpeech;
    pipeline = TtsPlaybackPipeline(
      synthesize: (chunk, index) async {
        final watch = clock.stopwatch()..start();
        try {
          final clip = await _synthesize(
            text: chunk,
            protocol: protocol,
            endpoint: endpoint,
            model: model,
            voice: voice,
            language: prefs.language,
            apiKey: apiKey,
            extraParams: config.extraParamsJson,
            responseFormat: preset.responseFormat,
            client: client,
            label: '[$generation]: part $index',
          );
          if (clip == null) return null;
          timing.learnSynthesis(chunk.length, watch.elapsed);
          final spoken = clip.withText(chunk);
          pieces.clipReady(spoken);
          return spoken;
        } on TtsSynthesisFailure catch (failure) {
          if (failure.outOfCredit) problem(SpeechProblem.outOfCredit);
          rethrow;
        }
      },
      sink: sink,
      prefetchDepth: 1,
      protectFirst: true,
      maxConcurrent: 2,
      maxAttempts: 4,
      retryDelay: const Duration(milliseconds: 400),
      partTimeout: kTtsRequestTimeout,
      fallback: _fallback,
      splitFailedAbove: _splitFailedAbove,
      onAnswered: (_, ok) => planner.onAnswered(ok),
      onRepair: (busy) => planner.onRepair(busy: busy),
      onClipLost: pieces.clipLost,
      onFallback: (speaking) {
        if (!speaking) pieces.fallbackEnded();
        problem(speaking
            ? SpeechProblem.deviceVoiceStarted
            : SpeechProblem.deviceVoiceEnded);
      },
      onFallbackStarted: pieces.fallbackStarted,
      onChunkFailed: (_) {
        planner.onSkipped();
        problem(SpeechProblem.partSkipped);
      },
      log: log,
    );

    _client = client;
    _sink = sink;
    _pipeline = pipeline;
    _pieces = pieces;

    stream._attach(planner.add, planner.close);

    try {
      await pipeline.runFeed(feed);
    } catch (e, st) {
      debugPrint('TTS[$generation]: failed: ${e.runtimeType}\n$st');
    } finally {
      pieces.dispose();
      await _teardown(pipeline, sink, client);
      // A newer speak()/stop() already reported completion for this session.
      if (generation == _generation) _callComplete();
      stream._finish();
    }
  }

  @override
  Future<void> stop() async {
    _generation++;
    // Taken now: speech that starts during the teardown sets its own.
    final callback = _pendingOnComplete;
    _pendingOnComplete = null;
    await _cancelCurrent();
    callback?.call();
  }

  Future<void> dispose() async {
    _generation++;
    await _cancelCurrent();
    _pendingOnComplete = null;
    _formatCache.clear();
  }

  /// Aborts and releases the session currently held in the fields, if any.
  Future<void> _cancelCurrent() async {
    final pipeline = _pipeline;
    final sink = _sink;
    final client = _client;
    _pieces?.dispose();
    _pieces = null;
    _pipeline = null;
    _sink = null;
    _client = null;
    await _teardown(pipeline, sink, client);
  }

  Future<void> _teardown(
    TtsPlaybackPipeline? pipeline,
    TtsAudioSink? sink,
    http.Client? client,
  ) async {
    if (pipeline != null) {
      try {
        await pipeline.cancel();
      } catch (_) {}
    }
    if (sink != null) {
      try {
        await sink.dispose();
      } catch (_) {}
    }
    client?.close();
  }

  void _callComplete() {
    final callback = _pendingOnComplete;
    _pendingOnComplete = null;
    callback?.call();
  }

  Future<TtsAudioClip?> _synthesize({
    required String text,
    required VoiceApiProtocol protocol,
    required String endpoint,
    required String model,
    required String voice,
    required String language,
    required String? apiKey,
    required String extraParams,
    required String responseFormat,
    required http.Client client,
    required String label,
  }) async {
    final stopwatch = Stopwatch()..start();
    try {
      if (protocol == VoiceApiProtocol.dashScopeTts) {
        return await _synthesizeDashScope(
          text: text,
          endpoint: endpoint,
          model: model,
          voice: voice,
          language: language,
          apiKey: apiKey,
          extraParams: extraParams,
          client: client,
        );
      }
      return await _synthesizeOpenAi(
        text: text,
        endpoint: endpoint,
        model: model,
        voice: voice,
        apiKey: apiKey,
        extraParams: extraParams,
        responseFormat: responseFormat,
        client: client,
      );
    } finally {
      debugPrint('TTS$label, ${text.length} chars, '
          '${stopwatch.elapsedMilliseconds}ms');
    }
  }

  Future<TtsAudioClip?> _synthesizeOpenAi({
    required String text,
    required String endpoint,
    required String model,
    required String voice,
    required String? apiKey,
    required String extraParams,
    required String responseFormat,
    required http.Client client,
  }) async {
    final extra = _parseExtraParams(extraParams);
    final extraFormat = extra['response_format'];
    final cacheKey = '$endpoint|$model';
    final preferred = extraFormat is String
        ? extraFormat
        : (_formatCache[cacheKey] ?? responseFormat);

    final negotiated = await _postWithFormatFallback(
      client: client,
      endpoint: endpoint,
      apiKey: apiKey,
      text: text,
      model: model,
      voice: voice,
      extra: extra,
      preferredFormat: preferred,
    );
    final response = negotiated.response;
    _formatCache[cacheKey] = negotiated.format;

    final contentType = (response.headers['content-type'] ?? '').toLowerCase();
    if (contentType.contains('json')) {
      // Some gateways report an upstream error this way.
      throw const TtsSynthesisFailure('200 without audio (JSON)',
          retryable: true);
    }

    var format = negotiated.format;
    if (contentType.contains('mpeg') || contentType.contains('mp3')) {
      format = 'mp3';
    } else if (contentType.contains('wav')) {
      format = 'wav';
    } else if (contentType.contains('pcm')) {
      format = 'pcm';
    } else {
      final bytes = response.bodyBytes;
      if (bytes.length > 12 &&
          bytes[0] == 0x52 &&
          bytes[1] == 0x49 &&
          bytes[2] == 0x46 &&
          bytes[3] == 0x46) {
        format = 'wav';
      } else if (bytes.length > 3 &&
          bytes[0] == 0x49 &&
          bytes[1] == 0x44 &&
          bytes[2] == 0x33) {
        format = 'mp3';
      }
    }

    var bytes = response.bodyBytes;
    if (bytes.isEmpty) {
      throw const TtsSynthesisFailure('200 with empty audio', retryable: true);
    }
    if (format == 'pcm') {
      bytes = _wrapPcmAsWav(
        bytes,
        sampleRate: _pcmParameter(contentType, 'rate', 8000, 96000) ?? 24000,
        channels: _pcmParameter(contentType, 'channels', 1, 2) ?? 1,
      );
      format = 'wav';
    }
    debugPrint('TTS: ${bytes.length} bytes content-type="$contentType" '
        'format=$format');
    return TtsAudioClip(bytes, format);
  }

  /// Posts the synthesis request, falling back to `pcm` once when the provider
  /// rejects the preferred `response_format`.
  ///
  /// Without the remembered format this costs a second round-trip per chunk,
  /// which used to land in the audible gap between chunks.
  Future<({http.Response response, String format})> _postWithFormatFallback({
    required http.Client client,
    required String endpoint,
    required String? apiKey,
    required String text,
    required String model,
    required String voice,
    required Map<String, dynamic> extra,
    required String preferredFormat,
  }) async {
    final formats = <String>[
      preferredFormat,
      if (preferredFormat != 'pcm') 'pcm',
    ];

    var last = await _postSpeech(
      client: client,
      endpoint: endpoint,
      apiKey: apiKey,
      text: text,
      model: model,
      voice: voice,
      extra: extra,
      format: formats.first,
    );
    if (last.statusCode == 200) {
      return (response: last, format: formats.first);
    }

    final bodyText = last.body;
    final lowercase = bodyText.toLowerCase();
    final isFormatError = last.statusCode == 400 &&
        (lowercase.contains('response_format') ||
            lowercase.contains('format') ||
            lowercase.contains('pcm') ||
            lowercase.contains('mp3'));
    if (!isFormatError || formats.length < 2) {
      throw _statusFailure(last);
    }

    debugPrint('TTS: ${formats.first} not accepted, trying ${formats.last}');
    last = await _postSpeech(
      client: client,
      endpoint: endpoint,
      apiKey: apiKey,
      text: text,
      model: model,
      voice: voice,
      extra: extra,
      format: formats.last,
    );
    if (last.statusCode != 200) {
      throw _statusFailure(last);
    }
    return (response: last, format: formats.last);
  }

  Future<http.Response> _postSpeech({
    required http.Client client,
    required String endpoint,
    required String? apiKey,
    required String text,
    required String model,
    required String voice,
    required Map<String, dynamic> extra,
    required String format,
  }) {
    return _post(
      client: client,
      endpoint: endpoint,
      apiKey: apiKey,
      textLength: text.length,
      body: <String, dynamic>{
        'model': model,
        'input': text,
        'voice': voice,
        ...extra,
        'response_format': format,
      },
    );
  }

  Future<http.Response> _post({
    required http.Client client,
    required String endpoint,
    required String? apiKey,
    required Map<String, dynamic> body,
    required int textLength,
  }) async {
    final timeout = textLength <= kDefaultTtsFirstChunkLength
        ? kTtsShortRequestTimeout
        : kTtsRequestTimeout;
    final request = http.Request('POST', Uri.parse(endpoint))
      ..headers.addAll({
        if (apiKey != null && apiKey.isNotEmpty)
          'Authorization': 'Bearer $apiKey',
        'Content-Type': 'application/json',
      })
      ..body = jsonEncode(body);

    try {
      return await client
          .send(request)
          .then(http.Response.fromStream)
          .timeout(timeout);
    } on TimeoutException {
      throw TtsSynthesisFailure(
        'request timed out after ${timeout.inSeconds}s',
        retryable: true,
      );
    }
  }

  /// Reads e.g. `audio/pcm;rate=24000;channels=1`.
  static int? _pcmParameter(String type, String name, int min, int max) {
    final value = int.tryParse(
        RegExp('[; ]$name=(\\d+)').firstMatch(type)?.group(1) ?? '');
    return value != null && value >= min && value <= max ? value : null;
  }

  /// OpenRouter returns raw PCM for some providers. Wrap it so the player can
  /// consume it. PCM from these TTS providers is 24 kHz mono 16-bit.
  static Uint8List _wrapPcmAsWav(
    Uint8List pcm, {
    int sampleRate = 24000,
    int channels = 1,
    int bitsPerSample = 16,
  }) {
    final byteRate = sampleRate * channels * (bitsPerSample ~/ 8);
    final blockAlign = channels * (bitsPerSample ~/ 8);
    final header = ByteData(44);
    void ascii(int offset, String value) {
      for (var i = 0; i < value.length; i++) {
        header.setUint8(offset + i, value.codeUnitAt(i));
      }
    }

    ascii(0, 'RIFF');
    header.setUint32(4, 36 + pcm.length, Endian.little);
    ascii(8, 'WAVE');
    ascii(12, 'fmt ');
    header.setUint32(16, 16, Endian.little);
    header.setUint16(20, 1, Endian.little);
    header.setUint16(22, channels, Endian.little);
    header.setUint32(24, sampleRate, Endian.little);
    header.setUint32(28, byteRate, Endian.little);
    header.setUint16(32, blockAlign, Endian.little);
    header.setUint16(34, bitsPerSample, Endian.little);
    ascii(36, 'data');
    header.setUint32(40, pcm.length, Endian.little);

    final out = Uint8List(44 + pcm.length);
    out.setRange(0, 44, header.buffer.asUint8List());
    out.setRange(44, out.length, pcm);
    return out;
  }

  Future<TtsAudioClip?> _synthesizeDashScope({
    required String text,
    required String endpoint,
    required String model,
    required String voice,
    required String language,
    required String? apiKey,
    required String extraParams,
    required http.Client client,
  }) async {
    final response = await _post(
      client: client,
      endpoint: endpoint,
      apiKey: apiKey,
      textLength: text.length,
      body: <String, dynamic>{
        'model': model,
        'input': {
          'text': text,
          'voice': voice,
          'language_type':
              VoicePreferencesNotifier.languageToQwenName(language),
          'format': 'wav',
          'sample_rate': 24000,
        },
        ..._parseExtraParams(extraParams),
      },
    );
    if (response.statusCode != 200) {
      throw _statusFailure(response);
    }

    final json = jsonDecode(response.body) as Map<String, dynamic>;
    final output = json['output'];
    if (output is! Map) {
      throw const TtsSynthesisFailure('DashScope response has no output',
          retryable: true);
    }
    final audio = output['audio'];
    if (audio is! Map) {
      throw const TtsSynthesisFailure('DashScope output has no audio',
          retryable: true);
    }

    final data = audio['data'];
    if (data is String && data.isNotEmpty) {
      return TtsAudioClip(base64Decode(data), 'wav');
    }

    final url = audio['url'];
    if (url is String && url.isNotEmpty) {
      // DashScope hands out http:// links; the storage serves https too.
      final audioUri = Uri.parse(url);
      final secure = Uri.parse(endpoint).isScheme('https');
      final download = await client
          .get(secure ? audioUri.replace(scheme: 'https') : audioUri)
          .timeout(kTtsRequestTimeout);
      if (download.statusCode != 200) {
        throw _statusFailure(download);
      }
      if (download.bodyBytes.isEmpty) {
        throw const TtsSynthesisFailure('200 with empty audio',
            retryable: true);
      }
      return TtsAudioClip(download.bodyBytes, 'wav');
    }
    throw const TtsSynthesisFailure('DashScope answer without audio',
        retryable: true);
  }

  /// The body stays out of it: it goes to the log and can quote the text.
  static TtsSynthesisFailure _statusFailure(http.Response response) {
    final status = response.statusCode;
    // OpenRouter sets the highest possible cost of every running and recent
    // request against a small balance. That passes, unlike a lack of credit.
    final reserved =
        status == 402 && response.body.contains('openrouter_in_flight_budget');
    return TtsSynthesisFailure(
      reserved ? 'error 402, credit reserved' : 'error $status',
      retryable: reserved || _isRetryableStatus(status),
      retryAfter: parseRetryAfter(response.headers['retry-after']),
      oneAtATime: reserved,
      outOfCredit: status == 402 && !reserved,
    );
  }

  /// Reads a `Retry-After` header: seconds or an HTTP date.
  @visibleForTesting
  static Duration? parseRetryAfter(String? value, {DateTime? now}) {
    if (value == null) return null;
    final seconds = double.tryParse(value.trim());
    if (seconds != null) {
      if (!seconds.isFinite || seconds < 0 || seconds > 86400) return null;
      return Duration(milliseconds: (seconds * 1000).ceil());
    }
    try {
      final wait =
          HttpDate.parse(value.trim()).difference(now ?? DateTime.now());
      return wait.isNegative ? Duration.zero : wait;
    } catch (_) {
      return null;
    }
  }

  static bool _isRetryableStatus(int status) =>
      status == 408 || status == 425 || status == 429 || status >= 500;

  static Map<String, dynamic> _parseExtraParams(String raw) {
    if (raw.trim().isEmpty) return const {};
    try {
      final decoded = jsonDecode(raw);
      if (decoded is Map<String, dynamic>) return decoded;
      if (decoded is Map) return decoded.cast<String, dynamic>();
    } catch (e) {
      debugPrint('TTS: ignoring invalid extra params: ${e.runtimeType}');
    }
    return const {};
  }
}

/// Tells the planner and the listener what is audible.
class _PieceTracker {
  _PieceTracker({
    required this.planner,
    required this.timing,
    required this.position,
    required this.onSentence,
    required this.onHeard,
    required this.log,
  });

  final SpeechPlanner planner;
  final SpeechTiming timing;
  final Future<Duration?> Function() position;
  final void Function(String text) onSentence;
  final void Function(String text) onHeard;
  final void Function(String message) log;

  SpeechProgress? _progress;
  final Stopwatch _silence = clock.stopwatch();
  int _played = 0;
  bool _disposed = false;

  Duration _lengthOf(TtsAudioClip clip) =>
      clip.length ?? timing.speech(clip.text?.length ?? 0);

  void clipReady(TtsAudioClip clip) {
    if (!_disposed) planner.onAudioReady(clip, _lengthOf(clip));
  }

  void clipStarted(TtsAudioClip clip, Duration? reported) {
    if (_disposed) return;
    final text = clip.text ?? '';
    final known = reported != null && reported > Duration.zero
        ? reported
        : clip.length;
    if (known != null) timing.learnSpeech(text.length, known);
    final length = known ?? timing.speech(text.length);
    _started(text, length, position);
    planner.onClipStarted(clip, length);
  }

  /// It stays silent, or broke off.
  void clipLost(TtsAudioClip clip) {
    if (_disposed) return;
    _progress?.stop();
    _progress = null;
    planner
      ..onClipLost(clip)
      ..onSpeechEnded();
  }

  void fallbackStarted(String text) {
    if (_disposed) return;
    // The phone does not tell how long it will take.
    final length = Duration(milliseconds: text.length * 1000 ~/ 13);
    _started(text, length, null);
    planner.onSpeechStarted(length);
  }

  void fallbackEnded() {
    if (_progress != null) speechFinished();
  }

  void _started(
      String text, Duration length, Future<Duration?> Function()? position) {
    log('clip ${_played++} starts, ${text.length} chars, '
        '${length.inMilliseconds}ms, silence before it '
        '${_silence.elapsedMilliseconds}ms');
    _silence
      ..stop()
      ..reset();
    _progress?.stop();
    _progress = SpeechProgress(
      text: text,
      length: length,
      position: position,
      onSentence: onSentence,
      onHeard: onHeard,
    );
  }

  void speechFinished() {
    if (_disposed) return;
    _silence.start();
    _progress?.finish();
    _progress = null;
    planner.onSpeechEnded();
  }

  void dispose() {
    _disposed = true;
    _progress?.stop();
    planner.dispose();
  }
}

/// Buffers text until the provider has resolved its configuration, then
/// forwards it to the playback feed.
class _RemoteSpeechStream implements SpeechStream {
  final List<String> _buffered = [];
  final Completer<void> _done = Completer<void>();
  void Function(String text)? _onText;
  VoidCallback? _onClose;
  bool _closed = false;
  bool _finished = false;

  @override
  Future<void> get done => _done.future;

  @override
  void add(String text) {
    if (_closed || _finished || text.trim().isEmpty) return;
    final onText = _onText;
    if (onText != null) {
      onText(text);
    } else {
      _buffered.add(text);
    }
  }

  @override
  void close() {
    if (_closed) return;
    _closed = true;
    _onClose?.call();
  }

  void _attach(void Function(String text) onText, VoidCallback onClose) {
    if (_finished) return;
    _onText = onText;
    _onClose = onClose;
    for (final text in _buffered) {
      onText(text);
    }
    _buffered.clear();
    if (_closed) onClose();
  }

  void _finish() {
    if (_finished) return;
    _finished = true;
    _onText = null;
    _onClose = null;
    _buffered.clear();
    if (!_done.isCompleted) _done.complete();
  }
}

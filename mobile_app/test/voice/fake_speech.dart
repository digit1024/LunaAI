import 'dart:async';
import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:luna_mobile/services/tts_provider.dart';
import 'package:luna_mobile/services/tts_provider_resolver.dart';
import 'package:luna_mobile/tts/tts_playback_pipeline.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// Audio that carries its text, so a test can tell what is played.
Uint8List pcmOf(String text) =>
    Uint8List(9600)..setAll(0, utf8.encode(text));

String _textOf(Uint8List wav) {
  final data = wav.sublist(44);
  return utf8.decode(data.sublist(0, data.indexOf(0)));
}

/// The audio player plugin: plays every clip for [clipLength].
class FakePlayers {
  FakePlayers({this.clipLength = const Duration(milliseconds: 20)}) {
    _messenger.setMockMethodCallHandler(
        const MethodChannel('xyz.luan/audioplayers'), _call);
    for (final name in [
      'xyz.luan/audioplayers.global',
      'xyz.luan/audioplayers.global/events',
    ]) {
      _messenger.setMockMethodCallHandler(
          MethodChannel(name), (_) async => null);
    }
  }

  final Duration clipLength;

  /// Texts that became audible, in order, and when.
  final played = <String>[];
  final playedAt = <Duration>[];
  final clock = Stopwatch()..start();

  /// Return an error to fail a call.
  Object? Function(String method, String text)? failure;

  final _source = <String, String>{};
  final _playing = <String, Timer>{};

  TestDefaultBinaryMessenger get _messenger =>
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;

  void _event(String id, Map<String, Object?> event) =>
      _messenger.handlePlatformMessage(
        'xyz.luan/audioplayers/events/$id',
        const StandardMethodCodec().encodeSuccessEnvelope(event),
        (_) {},
      );

  void sendError(String id) => _messenger.handlePlatformMessage(
        'xyz.luan/audioplayers/events/$id',
        const StandardMethodCodec().encodeErrorEnvelope(code: 'AndroidAudioError'),
        (_) {},
      );

  Future<Object?> _call(MethodCall call) async {
    final args = call.arguments as Map;
    final id = args['playerId'] as String;
    switch (call.method) {
      case 'create':
        _messenger.setMockMethodCallHandler(
            MethodChannel('xyz.luan/audioplayers/events/$id'),
            (_) async => null);
      case 'setSourceBytes':
        final text = _textOf(args['bytes'] as Uint8List);
        final error = failure?.call('load', text);
        if (error != null) throw error;
        _source[id] = text;
        scheduleMicrotask(
            () => _event(id, {'event': 'audio.onPrepared', 'value': true}));
      case 'getDuration':
        return clipLength.inMilliseconds;
      case 'resume':
        final text = _source[id]!;
        final error = failure?.call('play', text);
        if (error == 'event') {
          scheduleMicrotask(() => sendError(id));
          return null;
        }
        if (error != null) throw error;
        played.add(text);
        playedAt.add(clock.elapsed);
        _playing[id] = Timer(
            clipLength, () => _event(id, {'event': 'audio.onComplete'}));
      case 'stop' || 'release' || 'dispose':
        _playing.remove(id)?.cancel();
    }
    return null;
  }
}

/// An `/audio/speech` endpoint like OpenRouter's for Gemini TTS: raw PCM or
/// WAV only, and a limit on requests that come close together.
class FakeSpeechServer {
  FakeSpeechServer({this.burst = 1000, this.latency = Duration.zero});

  /// Requests accepted within one second.
  final int burst;
  final Duration latency;

  /// Answers instead of the server, when not null.
  Future<http.Response?> Function(String text, int attempt)? answer;

  final requests = <(String text, String format, int status)>[];
  final startedAt = <Duration>[];
  final clock = Stopwatch()..start();
  final _attempts = <String, int>{};
  int _active = 0;
  int maxActive = 0;

  http.Client get client => MockClient((request) async {
        final body = jsonDecode(request.body) as Map<String, dynamic>;
        final text = body['input'] as String;
        final format = body['response_format'] as String;
        startedAt.add(clock.elapsed);
        _active++;
        if (_active > maxActive) maxActive = _active;
        try {
          final response = await _respond(text, format);
          requests.add((text, format, response.statusCode));
          return response;
        } finally {
          _active--;
        }
      });

  Future<http.Response> _respond(String text, String format) async {
    final now = clock.elapsed;
    final recent =
        startedAt.where((t) => now - t < const Duration(seconds: 1)).length;
    if (recent > burst) return error(429);
    if (format == 'mp3') {
      return http.Response(
          '{"error":{"code":400,"message":"response_format mp3 is not '
          'supported"}}',
          400,
          headers: {'content-type': 'application/json'});
    }
    await Future<void>.delayed(latency);
    final attempt = _attempts.update(text, (n) => n + 1, ifAbsent: () => 1);
    return await answer?.call(text, attempt) ?? audio(text);
  }

  static http.Response audio(String text) =>
      http.Response.bytes(pcmOf(text), 200,
          headers: {'content-type': 'audio/pcm;rate=24000;channels=1'});

  static http.Response error(int status, {String? retryAfter}) =>
      http.Response('{"error":{"code":$status,"message":"no"}}', status,
          headers: {
            'content-type': 'application/json',
            if (retryAfter != null) 'retry-after': retryAfter,
          });
}

/// The phone's own voice.
class FakeDeviceVoice implements TtsFallbackVoice {
  FakeDeviceVoice(this.players, {this.works = true});

  final FakePlayers players;
  final bool works;
  Completer<bool>? _stopped;

  @override
  Future<bool> speak(String text, {required void Function() onStart}) async {
    if (!works) return false;
    onStart();
    players.played.add('device: $text');
    final stopped = _stopped = Completer<bool>();
    return Future.any([
      stopped.future,
      Future.delayed(const Duration(milliseconds: 20), () => true),
    ]);
  }

  @override
  Future<void> stop() async => _stopped?.complete(true);
}

/// Runs [body] with the provider that the owner of the bug report uses.
Future<T> withGeminiVoice<T>(
  FakeSpeechServer server,
  Future<T> Function(StreamingTtsProvider tts, ProviderContainer container)
      body, {
  List<Object> overrides = const [],
}) {
  SharedPreferences.setMockInitialValues({});
  FlutterSecureStorage.setMockInitialValues({'voice_api_key_openrouter': 'k'});
  return http.runWithClient(() async {
    final container = ProviderContainer(overrides: overrides.cast());
    addTearDown(container.dispose);
    final prefs = container.read(voicePreferencesProvider.notifier);
    await prefs.ensureLoaded();
    await prefs.setTtsProvider('openrouter');
    await prefs.setTtsModel('openrouter-gemini-3.8-flash-tts');
    // Kept alive, as the chat screen does.
    container.listen(ttsProviderResolver, (_, __) {});
    return body(
        container.read(ttsProviderResolver) as StreamingTtsProvider, container);
  }, () => server.client);
}

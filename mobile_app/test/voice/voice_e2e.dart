import 'dart:async';
import 'dart:convert';
import 'dart:io' show Directory;
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:audioplayers/audioplayers.dart' show AudioPlayer;
import 'package:clock/clock.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_sound_platform_interface/flutter_sound_recorder_platform_interface.dart';
import 'package:flutter_sound_platform_interface/flutter_sound_platform_interface.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:luna_mobile/application/app_controller.dart';
import 'package:luna_mobile/application/app_state.dart';
import 'package:luna_mobile/core/config/server_config.dart';
import 'package:luna_mobile/data/ws/luna_ws_client.dart';
import 'package:luna_mobile/data/ws/ws_dto.dart';
import 'package:luna_mobile/services/app_permissions.dart';
import 'package:luna_mobile/services/foreground_guard.dart';
import 'package:luna_mobile/services/notification_service.dart';
import 'package:luna_mobile/ui/screens/chat_screen.dart';
import 'package:luna_mobile/ui/widgets/voice_mode_overlay.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../services/foreground_guard_test.dart' show FakeGuardService;

Future<void> wait(int ms) => Future<void>.delayed(Duration(milliseconds: ms));

/// What the model and its tools do in one agent run.
sealed class Step {}

class Say extends Step {
  Say(this.text, {this.tokenMs = 25, this.firstTokenMs = 600});
  final String text;
  final int tokenMs;
  final int firstTokenMs;
}

class UseTool extends Step {
  UseTool(this.name, this.ms);
  final String name;
  final int ms;
}

/// Sends the events of src/server in the order it sends them: commands of one
/// connection are handled one after the other, a run reports through
/// `process_agent_update`, and each model call within a run begins with
/// streaming_started and ends with assistant_complete.
class FakeLunaServer extends LunaWsClient {
  final _out = StreamController<ServerEvent>.broadcast();
  final commands = <Map<String, dynamic>>[];
  final stored = <String, List<Map<String, dynamic>>>{};

  /// What list_conversations answers, newest first.
  final listed = <Map<String, dynamic>>[];

  /// Time to load a chat.
  int loadMs = 0;

  /// One entry per user message.
  final replies = <List<Step>>[];
  bool online = false;
  void Function()? onFirstWord;
  String? _viewing;
  int _ids = 0;
  int _run = 0;
  Future<void> _queue = Future<void>.value();

  /// How long a stop takes to arrive and be answered.
  int stopMs = 60;

  @override
  Stream<ServerEvent> get events => _out.stream;
  @override
  bool get isConnected => online;
  @override
  Future<void> connect(ServerConfig config) async => online = true;

  void _send(Map<String, dynamic> json) => _out.add(
      ServerEvent.fromJson(jsonDecode(jsonEncode(json)) as Map<String, dynamic>));

  void _broadcast(String id, Map<String, dynamic> json) {
    if (_viewing == id) _send({...json, 'conversation_id': id});
  }

  @override
  void send(ClientCommand command) {
    final json = command.toJson();
    commands.add(json);
    _queue = _queue.then((_) => _handle(json));
  }

  Future<void> _handle(Map<String, dynamic> json) async {
    await wait(20);
    switch (json['type']) {
      case 'health_check':
        _send({
          'type': 'health_ok',
          'timestamp': 0,
          'profile': 'default',
          'static_token': 't',
        });
      case 'list_conversations':
        _send({'type': 'conversations_list', 'conversations': listed});
      case 'list_profiles':
        _send({
          'type': 'profiles_list',
          'profiles': ['default'],
          'default_profile': 'default',
        });
      case 'load_conversation':
        final id = json['conversation_id'] as String;
        await wait(loadMs);
        if (!stored.containsKey(id)) {
          _send({'type': 'error', 'message': 'Failed to load conversation'});
          return;
        }
        _viewing = id;
        _send({
          'type': 'conversation_loaded',
          'conversation': {
            'id': id,
            'title': 'Chat',
            'created_at': 0,
            'updated_at': 0,
            'messages': stored[id] ?? <Object>[],
          },
        });
      case 'stop_streaming':
        await wait(stopMs);
        final id = (json['conversation_id'] ?? _viewing) as String;
        _run++;
        _broadcast(id, {'type': 'streaming_stopped'});
      case 'send_message':
        var id = json['conversation_id'] as String?;
        if (id == null) {
          id = 'conv-${++_ids}';
          _send({'type': 'conversation_created', 'conversation_id': id});
        }
        final messageId = 'm${++_ids}';
        stored.putIfAbsent(id, () => []).add({
          'id': messageId,
          'role': 'user',
          'content': json['content'],
          'timestamp': 0,
        });
        _send({
          'type': 'message_accepted',
          'conversation_id': id,
          'message_id': messageId,
        });
        _viewing = id;
        await wait(80); // memory, context
        unawaited(_agent(id, replies.removeAt(0)));
    }
  }

  Future<void> _agent(String id, List<Step> steps) async {
    final run = ++_run;
    bool gone() => run != _run;
    var i = 0;
    while (i < steps.length) {
      final say = steps[i] is Say ? steps[i++] as Say : Say('');
      final tools = <UseTool>[];
      while (i < steps.length && steps[i] is UseTool) {
        tools.add(steps[i++] as UseTool);
      }
      await wait(say.firstTokenMs ~/ 2);
      if (gone()) return;
      _broadcast(id, {'type': 'streaming_started'});
      await wait(say.firstTokenMs ~/ 2);
      var seq = 0;
      for (final token in _tokens(say.text)) {
        if (gone()) return;
        if (seq == 0) onFirstWord?.call();
        _broadcast(id,
            {'type': 'assistant_delta', 'chunk': token, 'seq': ++seq});
        await wait(say.tokenMs);
      }
      if (gone()) return;
      final calls = [for (final t in tools) ('call${++_ids}', t)];
      for (final (callId, tool) in calls) {
        _broadcast(id, {
          'type': 'tool_planned',
          'tools': [
            {'id': callId, 'name': tool.name, 'params_json': <String, Object>{}}
          ],
        });
      }
      _broadcast(id, {
        'type': 'assistant_complete',
        'content': say.text,
        'reasoning_content': null,
      });
      stored[id]!.add({
        'id': 'm${++_ids}',
        'role': 'assistant',
        'content': say.text,
        'timestamp': 0,
      });
      for (final (callId, tool) in calls) {
        _broadcast(id, {
          'type': 'tool_started',
          'tool_call_id': callId,
          'name': tool.name,
          'params_json': <String, Object>{},
        });
        await wait(tool.ms);
        if (gone()) return;
        _broadcast(id, {
          'type': 'tool_result',
          'tool_call_id': callId,
          'name': tool.name,
          'result_json': {'ok': true},
        });
      }
    }
    if (!gone()) _broadcast(id, {'type': 'conversation_complete'});
  }

  /// Pieces of a few characters, not aligned with words.
  static Iterable<String> _tokens(String text) sync* {
    const sizes = [3, 5, 2, 7, 4, 6];
    var i = 0, n = 0;
    while (i < text.length) {
      final end = math.min(text.length, i + sizes[n++ % sizes.length]);
      yield text.substring(i, end);
      i = end;
    }
  }
}

/// One MediaPlayer behind WrappedPlayer.kt of audioplayers_android 5.2.1.
class _NativePlayer {
  String releaseMode = 'release';
  Uint8List? source;
  bool prepared = false, playing = false;
  double volume = 1;
  Timer? end;
  DateTime? startedAt;
  int get durationMs => (source!.length - 44) * 1000 ~/ 48000;
}

/// The phone: loudspeaker, microphone and speech recognition.
class FakePhone extends FlutterSoundRecorderPlatform {
  FakePhone({this.echoDb = -60, this.duckedEchoDrop = 1, this.charsPerSecond = 14.5});

  /// Level at which Luna's voice comes back through the microphone.
  final double echoDb;

  /// How much of lowering her voice reaches the microphone, 0..1. Gain control
  /// and the canceller of a phone can hide it.
  final double duckedEchoDrop;

  final double charsPerSecond;

  final log = <String>[];
  final spoken = <String>[];

  /// What the voice screen showed.
  final captions = <String>[];

  /// When each clip was audible.
  final clips = <({int from, int to})>[];
  int _clipFrom = 0;
  void _clipEnds() =>
      clips.add((from: _clipFrom, to: watch.elapsedMilliseconds));

  /// Longest silence between two clips.
  int get longestSilence {
    var longest = 0;
    for (var i = 1; i < clips.length; i++) {
      longest = math.max(longest, clips[i].from - clips[i - 1].to);
    }
    return longest;
  }

  int get silence {
    var sum = 0;
    for (var i = 1; i < clips.length; i++) {
      sum += clips[i].from - clips[i - 1].to;
    }
    return sum;
  }
  final watch = clock.stopwatch()..start();
  final _players = <String, _NativePlayer>{};
  double userDb = -90;
  String transcript = 'Opowiedz mi coś.';
  FlutterSoundRecorderCallback? _recorder;
  Timer? _micTimer;
  int _micMs = 0;
  final _random = math.Random(3);

  void note(String line) => log.add('${watch.elapsedMilliseconds} $line');

  static TestDefaultBinaryMessenger get _messenger =>
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;

  void install() {
    FlutterSoundRecorderPlatform.instance = this;
    _messenger.setMockMethodCallHandler(
        const MethodChannel('xyz.luan/audioplayers'), _call);
    for (final name in [
      'xyz.luan/audioplayers.global',
      'xyz.luan/audioplayers.global/events',
      'com.luna.mobile/voice_audio',
    ]) {
      _messenger.setMockMethodCallHandler(
          MethodChannel(name), (_) async => null);
    }
    _messenger.setMockMethodCallHandler(
        const MethodChannel('flutter.baseflow.com/permissions/methods'),
        (call) async => call.method == 'requestPermissions'
            ? {for (final p in call.arguments as List) p: 1}
            : 1);
  }

  /// [install] with all that the chat screen needs.
  Future<void> installFor(WidgetTester tester) async {
    install();
    final temporary = Directory.systemTemp.createTempSync('luna_voice_test');
    addTearDown(() => temporary.deleteSync(recursive: true));
    _messenger.setMockMethodCallHandler(
        const MethodChannel('plugins.flutter.io/path_provider'),
        (_) async => temporary.path);
    // Lives as long as the app, so it must not belong to one test's time.
    await tester.runAsync(AudioPlayer.global.ensureInitialized);
  }

  void _event(String id, Map<String, Object?> event) =>
      unawaited(_messenger.handlePlatformMessage(
        'xyz.luan/audioplayers/events/$id',
        const StandardMethodCodec().encodeSuccessEnvelope(event),
        (_) {},
      ));

  void _setPrepared(String id, _NativePlayer p, bool value) {
    if (p.prepared == value) return;
    p.prepared = value;
    _event(id, {'event': 'audio.onPrepared', 'value': value});
  }

  void _release(String id, _NativePlayer p) {
    p.end?.cancel();
    p.source = null;
    _setPrepared(id, p, false);
    p.playing = false;
  }

  void _stop(String id, _NativePlayer p) {
    if (p.releaseMode == 'release') {
      _release(id, p);
    } else {
      p.end?.cancel();
      p.playing = false;
    }
  }

  bool isPlaying(String id) => _players[id]?.playing ?? false;
  double volumeOf(String id) => _players[id]!.volume;

  static bool _isVoice(String id) => id.startsWith('luna_tts');

  void _start(String id, _NativePlayer p) {
    p.startedAt = clock.now();
    if (_isVoice(id)) {
      final text = _textOf(p.source!);
      spoken.add(text);
      _clipFrom = watch.elapsedMilliseconds;
      note('plays "$text"');
    }
    if (p.releaseMode == 'loop') return;
    p.end = Timer(Duration(milliseconds: p.durationMs), () {
      if (_isVoice(id)) {
        _clipEnds();
        note('ends');
      }
      _stop(id, p);
      _event(id, {'event': 'audio.onComplete'});
    });
  }

  Future<Object?> _call(MethodCall call) async {
    final args = call.arguments as Map;
    final id = args['playerId'] as String;
    if (call.method == 'create') {
      _players[id] = _NativePlayer();
      _messenger.setMockMethodCallHandler(
          MethodChannel('xyz.luan/audioplayers/events/$id'), (_) async => null);
      return 1;
    }
    final p = _players[id];
    if (p == null) {
      throw PlatformException(
          code: 'AndroidAudioError', message: 'Player has not yet been created');
    }
    switch (call.method) {
      case 'setSourceBytes' || 'setSourceUrl':
        p.end?.cancel();
        _setPrepared(id, p, false);
        p.source = args['bytes'] as Uint8List? ?? Uint8List(4844);
        // prepareAsync
        Timer(const Duration(milliseconds: 25), () {
          if (p.source == null) return;
          _setPrepared(id, p, true);
          _event(id, {'event': 'audio.onDuration', 'value': p.durationMs});
          if (p.playing) _start(id, p);
        });
      case 'getDuration':
        return p.prepared ? p.durationMs : null;
      case 'getCurrentPosition':
        return p.prepared && p.startedAt != null
            ? clock.now().difference(p.startedAt!).inMilliseconds
            : null;
      case 'resume':
        if (!p.playing && p.source != null) {
          p.playing = true;
          if (p.prepared) _start(id, p);
        }
      case 'stop':
        if (_isVoice(id) && p.playing) {
          _clipEnds();
          note('stopped');
        }
        _stop(id, p);
      case 'release':
        _release(id, p);
      case 'setVolume':
        p.volume = args['volume'] as double;
      case 'setReleaseMode':
        p.releaseMode = (args['releaseMode'] as String).split('.').last;
      case 'dispose':
        if (_isVoice(id) && p.playing) {
          _clipEnds();
          note('stopped');
        }
        _release(id, p);
        _players.remove(id);
    }
    return 1;
  }

  // Microphone.

  /// Loudness of speech, 0..1: syllables with pauses between words.
  static double _speech(int ms, int seed) {
    final t = ms + seed * 977;
    if (t % 530 > 460) return 0.05;
    return 0.45 +
        0.55 * math.pow(math.sin(math.pi * (t % 210) / 210), 2).toDouble();
  }

  static double _amplitude(double db) => math.pow(10, db / 20).toDouble();

  double _echo(int agoMs) {
    var sum = 0.0;
    for (final MapEntry(key: id, value: p) in _players.entries) {
      if (!_isVoice(id) || !p.playing || p.startedAt == null) continue;
      final at = clock.now().difference(p.startedAt!).inMilliseconds - agoMs;
      if (at < 0) continue;
      final gain = math.pow(p.volume, duckedEchoDrop).toDouble();
      sum += _amplitude(echoDb) * 1.4 * _speech(at, 0) * gain;
    }
    return sum;
  }

  void _micTick() {
    const ms = 40;
    final pcm = ByteData(ms * 16 * 2);
    for (var i = 0; i < ms * 16; i++) {
      final at = _micMs + i ~/ 16;
      final phase = 2 * math.pi * 200 * (_micMs * 16 + i) / 16000;
      final gain = i % 160 == 0 ? _echo(80 + ms - i ~/ 16) : null;
      if (gain != null) _gain = gain;
      final s = _amplitude(-65) * (_random.nextDouble() * 2 - 1) * 1.7 +
          _gain * math.sin(phase) +
          (userDb > -80
              ? _amplitude(userDb) * 1.4 * _speech(at, 3) * math.sin(phase * 1.31)
              : 0);
      pcm.setInt16(i * 2, (s.clamp(-1.0, 1.0) * 32767).round(), Endian.little);
    }
    _micMs += ms;
    _recorder?.interleavedRecording(data: pcm.buffer.asUint8List());
  }

  double _gain = 0;

  @override
  Future<bool> initPlugin() async => true;
  @override
  Future<void>? setLogLevel(callback, loglevel) async {}
  @override
  Future<void>? resetPlugin(callback) async {}
  @override
  Future<void> openRecorder(callback, {required logLevel}) async =>
      callback.openRecorderCompleted(0, true);
  @override
  Future<void> closeRecorder(callback) async {}
  @override
  Future<bool> isEncoderSupported(callback, {required Codec codec}) async =>
      true;
  @override
  int getSampleRate(callback) => 16000;
  @override
  void requestData(callback) {}
  @override
  Future<void> startRecorder(
    FlutterSoundRecorderCallback callback, {
    Codec? codec,
    String? path,
    int sampleRate = 44100,
    int numChannels = 1,
    int bitRate = 16000,
    int bufferSize = 8192,
    Duration timeSlice = Duration.zero,
    bool enableVoiceProcessing = false,
    bool interleaved = true,
    required bool toStream,
    AudioSource? audioSource,
    bool enableNoiseSuppression = false,
    bool enableEchoCancellation = true,
  }) async {
    await wait(120); // AudioRecord
    note('mic on');
    _recorder = callback;
    _micTimer = Timer.periodic(
        const Duration(milliseconds: 40), (_) => _micTick());
    callback.startRecorderCompleted(2, true);
  }

  @override
  Future<void> stopRecorder(FlutterSoundRecorderCallback callback) async {
    if (_micTimer != null) note('mic off');
    _micTimer?.cancel();
    _micTimer = null;
    callback.stopRecorderCompleted(0, true, '');
  }

  // Speech services.

  /// Time to synthesise the n-th request. Measured with Gemini Flash TTS
  /// through OpenRouter: 62 characters 1195 ms, 76 characters 1265 ms, 125
  /// characters 1655 and 2818 ms.
  int Function(int chars, int request) ttsMs =
      (chars, n) => ((520 + 11 * chars) * const [1.0, 1.35, 0.9][n % 3]).round();
  http.Response? Function(String text, int request)? ttsAnswer;
  final ttsRequests = <String>[];

  /// When the model wrote its first word.
  int firstWordAt = 0;

  http.Client get services => MockClient((request) async {
        if (request.url.path.endsWith('/transcriptions')) {
          await wait(200);
          return http.Response.bytes(
              utf8.encode(jsonEncode({'text': transcript})), 200,
              headers: {'content-type': 'application/json'});
        }
        final body = jsonDecode(request.body) as Map<String, dynamic>;
        final text = body['input'] as String;
        if (body['response_format'] == 'mp3') {
          await wait(120);
          return http.Response(
              '{"error":{"code":400,"message":"response_format mp3 is not '
              'supported"}}',
              400,
              headers: {'content-type': 'application/json'});
        }
        ttsRequests.add(text);
        note('tts request "${_short(text)}"');
        final n = ttsRequests.length - 1;
        if (ttsAnswer?.call(text, n) case final answer?) {
          await wait(300);
          return answer;
        }
        await wait(ttsMs(text.length, n));
        return http.Response.bytes(_pcm(text), 200,
            headers: {'content-type': 'audio/pcm;rate=24000;channels=1'});
      });

  static String _short(String s) => s.length > 24 ? s.substring(0, 24) : s;

  Uint8List _pcm(String text) {
    final bytes = utf8.encode(text);
    final length = math.max(
        bytes.length + 2, (text.length / charsPerSecond * 24000).round() * 2);
    return Uint8List(length)..setAll(0, bytes);
  }

  static String _textOf(Uint8List wav) {
    final data = Uint8List.sublistView(wav, 44);
    return utf8.decode(data.sublist(0, data.indexOf(0)));
  }
}

class _Permissions extends AppPermissions {
  @override
  Future<String?> microphoneProblem() async => null;
  @override
  Future<bool> askForNotifications() async => false;
}

class _Notifications extends NotificationService {
  @override
  Future<void> init() async {}
  @override
  Future<void> showResponseNotification(
      {required String title, required String body}) async {}
}

class _Controller extends AppController {
  /// startVoiceMode() works on phones only.
  void enterVoiceMode() => state = state.copyWith(
        isVoiceModeActive: true,
        voiceModeState: VoiceModeState.idle,
        voiceModeError: null,
      );
}

/// A voice conversation with everything real except the server, the phone and
/// the speech services.
class VoiceSession {
  VoiceSession(this.server, this.phone, this.container);

  final FakeLunaServer server;
  final FakePhone phone;
  final ProviderContainer container;

  AppState get state => container.read(appControllerProvider);
  VoiceModeState get mode => state.voiceModeState;

  Future<void> until(bool Function() done, String what,
      {int seconds = 400}) async {
    final watch = clock.stopwatch()..start();
    while (!done()) {
      if (watch.elapsed.inSeconds >= seconds) {
        fail('Waited too long for $what (mode $mode)\n${phone.log.join('\n')}');
      }
      await wait(20);
    }
  }

  /// The user says something and stops talking.
  Future<void> say({int ms = 900}) async {
    phone.note('user speaks');
    phone.userDb = -25;
    await wait(ms);
    phone.userDb = -90;
    phone.note('user is silent');
  }

  /// Asks and waits until Luna has answered and listens again.
  Future<void> ask(List<Step> reply) async {
    server.replies.add(reply);
    await until(() => mode == VoiceModeState.listening, 'listening');
    await wait(500);
    await say();
    await until(() => server.replies.isEmpty, 'the message');
    await finished();
  }

  Future<void> finished() async {
    await until(
        () => mode != VoiceModeState.listening, 'the turn to be taken');
    await until(
        () => !state.streaming && mode == VoiceModeState.listening,
        'the end of the answer');
  }
}

/// Runs [body] in the simulated time of the test.
Future<void> voiceSession(
  WidgetTester tester,
  FakePhone phone,
  Future<void> Function(VoiceSession session) body, {
  String? existingChat,
}) async {
  await phone.installFor(tester);
  // The body can't pump: that is done below, once for all.
  final screen = ValueNotifier<Widget>(const SizedBox());
  var shown = true;
  void show(Widget widget) {
    screen.value = widget;
    shown = false;
  }

  await tester.pumpWidget(ValueListenableBuilder<Widget>(
    valueListenable: screen,
    builder: (_, widget, __) => widget,
  ));
  final original = debugPrint;
  debugPrint = (message, {wrapWidth}) => phone.note('· $message');
  try {
    var over = false;
    var steps = 0;
    Object? problem;
    StackTrace? trace;
    unawaited(http.runWithClient(() async {
          SharedPreferences.setMockInitialValues({
            'server_host': 'a.example',
            'server_port': 443,
            'audio_consent_v1': ['groq'],
          });
          FlutterSecureStorage.setMockInitialValues({
            'server_api_key': 'k',
            'voice_api_key_openrouter': 'k',
            'voice_api_key_groq': 'k',
          });
          final server = FakeLunaServer();
          server.onFirstWord = () {
            if (phone.firstWordAt == 0) {
              phone.firstWordAt = phone.watch.elapsedMilliseconds;
            }
          };
          final container = ProviderContainer(overrides: [
            appControllerProvider.overrideWith(_Controller.new),
            wsClientProvider.overrideWithValue(server),
            notificationServiceProvider.overrideWithValue(_Notifications()),
            foregroundGuardProvider.overrideWithValue(
                ForegroundGuard(service: FakeGuardService())),
            appPermissionsProvider.overrideWithValue(_Permissions()),
          ]);
          final prefs = container.read(voicePreferencesProvider.notifier);
          await prefs.ensureLoaded();
          await prefs.setSttProvider('groq');
          await prefs.setTtsProvider('openrouter');
          await prefs.setTtsModel('openrouter-gemini-3.8-flash-tts');
          final app =
              container.read(appControllerProvider.notifier) as _Controller;
          final session = VoiceSession(server, phone, container);
          await session.until(
              () => session.state.connection == ConnectionStatus.online,
              'the connection');
          if (existingChat != null) {
            server.stored[existingChat] = [
              for (final (i, role) in ['user', 'assistant'].indexed)
                {
                  'id': 'old$i',
                  'role': role,
                  'content': 'Wcześniejsza wiadomość. Druga część.',
                  'timestamp': 0,
                },
            ];
            app.selectConversation(existingChat);
            await session.until(
                () => session.state.chatMessages.length == 2, 'the chat');
          }
          show(UncontrolledProviderScope(
            container: container,
            child: const MaterialApp(home: ChatScreen()),
          ));
          await wait(200);
          app.enterVoiceMode();
          shown = false;
          try {
            await body(session);
          } finally {
            app.stopVoiceMode();
            await wait(300);
            show(const SizedBox());
            await wait(300);
            container.dispose();
          }
        }, () => phone.services).catchError((Object e, StackTrace s) {
      problem = e;
      trace = s;
    }).whenComplete(() => over = true));
    while (!over) {
      if (!shown) {
        shown = true;
        await tester.pump();
      }
      if (++steps % 5 == 0) _readCaption(phone);
      await tester.binding.delayed(const Duration(milliseconds: 20));
      // Cancelling a subscription completes outside of the simulated time.
      await tester.runAsync(() => Future<void>.delayed(Duration.zero));
    }
    if (problem != null) Error.throwWithStackTrace(problem!, trace!);
  } finally {
    debugPrint = original;
  }
}

void _readCaption(FakePhone phone) {
  final overlay = find.byType(VoiceModeOverlay).evaluate();
  if (overlay.isEmpty) return;
  final caption =
      (overlay.first.widget as VoiceModeOverlay).conversation.caption.value;
  if (caption != null) phone.captions.add(caption);
}

import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:luna_mobile/voice/audio_chunker.dart';
import 'package:luna_mobile/voice/language_detector.dart';
import 'package:luna_mobile/voice/stt_service.dart';
import 'package:luna_mobile/voice/voice_catalog.dart';
import 'package:luna_mobile/voice/voice_models.dart';
import 'package:luna_mobile/voice/voice_preferences.dart';
import 'package:shared_preferences/shared_preferences.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  /// The request sent to the first catalog service speaking [protocol].
  Future<(String, ProviderContainer)> request(
      VoiceApiProtocol protocol, String language) async {
    final provider =
        VoiceCatalog.providers.firstWhere((p) => p.sttProtocol == protocol);
    SharedPreferences.setMockInitialValues({});
    FlutterSecureStorage.setMockInitialValues(
        {'voice_api_key_${provider.id}': 'k'});
    final container = ProviderContainer();
    addTearDown(container.dispose);
    final notifier = container.read(voicePreferencesProvider.notifier);
    await notifier.ensureLoaded();
    await notifier.setSttProvider(provider.id);
    await notifier.setLanguage(language);
    var body = '';
    final client = MockClient((r) async {
      body = latin1.decode(r.bodyBytes);
      const text = 'Jaka jest dziś pogoda?';
      final json = {
        'text': text,
        'choices': [
          {'message': {'content': text}},
        ],
      };
      return http.Response.bytes(utf8.encode(jsonEncode(json)), 200,
          headers: {'content-type': 'application/json'});
    });
    await container.read(sttServiceProvider).transcribeWav(
        AudioChunker.pcm16ToWav(Uint8List(3200)),
        client: client);
    return (body, container);
  }

  for (final (protocol, field) in [
    (VoiceApiProtocol.openAiTranscription, RegExp(r'name="language"\s+pl\s')),
    (VoiceApiProtocol.dashScopeAsr, RegExp('"language":"pl"')),
  ]) {
    test('${protocol.name}: automatic sends no language', () async {
      final (auto, container) = await request(protocol, kAutoLanguage);
      expect(auto, contains('model'));
      expect(auto, isNot(contains('"language"')));
      // What was said decides the voice of a short answer.
      expect(container.read(languageGuessProvider).localeFor('OK.'), 'pl-PL');

      final (fixed, _) = await request(protocol, 'pl-PL');
      expect(fixed, matches(field));
    });
  }
}

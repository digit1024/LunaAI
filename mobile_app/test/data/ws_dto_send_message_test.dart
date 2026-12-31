import 'package:flutter_test/flutter_test.dart';
import 'package:luna_mobile/data/ws/ws_dto.dart';

void main() {
  test('send_message carries voice_mode only for voice turns', () {
    final spoken =
        ClientCommand.sendMessage(content: 'hi', voiceMode: true).toJson();
    expect(spoken['type'], 'send_message');
    expect(spoken['voice_mode'], true);

    final typed = ClientCommand.sendMessage(content: 'hi').toJson();
    expect(typed.containsKey('voice_mode'), isFalse);
  });

  test('send_message carries the interrupted reply when given', () {
    final json = ClientCommand.sendMessage(
      content: 'wait',
      voiceMode: true,
      interruptedReply: 'Rust is a language.',
    ).toJson();
    expect(json['interrupted_reply'], 'Rust is a language.');
    expect(
      ClientCommand.sendMessage(content: 'hi').toJson().containsKey('interrupted_reply'),
      isFalse,
    );
  });

  test('send_message says what the phone can do, if anything', () {
    expect(ClientCommand.sendMessage(content: 'hi').toJson(),
        isNot(contains('phone')));
    final json = ClientCommand.sendMessage(content: 'hi', phone: {
      'actions': ['alarm'],
    }).toJson();
    expect(json['phone'], {
      'actions': ['alarm'],
    });
  });
}

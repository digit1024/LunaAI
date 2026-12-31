# Phone tools

Lets the model act on and read from the phone that a message was sent from. Two
tools, `phone` and `phone_read`, exist only for the run that answers such a
message. Desktop chats, scheduled tasks, resumed runs and `spawn_worker` never
have them.

## Protocol (WebSocket)

1. The app says what it can do right now, with every `send_message`:

   ```json
   {"type": "send_message", "content": "Wake me at 7",
    "phone": {"actions": ["alarm", "timer", "event", "open_app", "open_uri"],
              "read": ["calendar", "location"]}}
   ```

   `phone` is left out when the user allows nothing. The server ignores names it
   does not know; an older server ignores the whole field. The app sends names
   only, the explanations for the model are in `src/services/client_tools.rs`.

2. When the model calls a tool, the server asks **only the connection that sent
   the message**, not other viewers of the chat:

   ```json
   {"type": "client_tool_call", "conversation_id": "…", "call_id": "…",
    "name": "phone", "params_json": {"action": "alarm", "value": "07:00"}}
   ```

3. The app answers. `content` is text for the model:

   ```json
   {"type": "client_tool_result", "call_id": "…", "content": "…", "is_error": false}
   ```

After 60 seconds, or when the run is stopped, the server sends
`{"type": "client_tool_cancelled", "call_id": "…"}` and a question still on the
screen goes away. If the connection is lost, the model gets an error at once.

The usual `tool_started` and `tool_result` events still go to everyone who views
the chat, and results are stored in it like those of any tool.

## Tools policy

Both names go through `enabled_tools` and `disabled_tools` of the profile. With
`enabled_tools = ["*"]` they are allowed; a policy that lists its tools needs
`"phone"` and `"phone_read"` added.

## What the app makes sure of

The model may follow text it read somewhere, so the app does not rely on it:

- Everything is off until the user turns it on in Settings > Phone control, and
  off again after connecting to another server. The app checks this for every call.
- Calls, messages, mails and calendar entries are only prepared; the user starts,
  sends or saves them.
- Web pages open only after a question that shows the whole address, because an
  address can carry data away.
- Only `geo:`, `google.navigation:`, `tel:`, `sms:`, `mailto:` and `https:` links
  open. Phone numbers with `*` or `#`, and attachments, are refused.
- Actions need Luna on the screen of the unlocked phone; Android blocks the rest.
- Contacts can only be searched by name. In notifications, numbers of four or more
  digits are masked, because they may be sign-in codes; codes with letters are not
  recognised.
- The location is read once per call and only while Luna is on the screen, precise
  or approximate as the user chose in Android. An older position, up to 30 minutes,
  is used only if no new one can be found; its age is part of the result.

Data that was read can still reach other tools of the same run. A profile with
tools that send things out is a reason to leave reading off, or to disable
`phone_read` in its policy.

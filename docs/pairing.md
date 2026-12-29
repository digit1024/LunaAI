# Pairing the phone app by QR code

The server shows a QR code that holds the connection settings. In the app, tap
**Scan QR code** on the connection screen, check the address and confirm. The same
text can be pasted with **Paste code**.

## Contents of the code

```
luna://pair?v=1&host=<host>&port=<port>&tls=<1|0>&key=<api key>
```

| Parameter | Value |
|---|---|
| `v` | Version of this format, `1`. For another value the app says "Please update the app". |
| `host` | DNS name, IPv4 address, or IPv6 address without brackets. No scheme, user, port or path. International names may be written in Unicode or punycode. |
| `port` | 1 to 65535. `443` when left out. |
| `tls` | `1` for HTTPS/WSS, `0` for a server without encryption. `1` when left out. |
| `key` | The server's API key. |

- Values are percent-encoded UTF-8 (RFC 3986). A space is `%20` and a plus sign
  `%2B`; a bare `+` is read as a plus sign, not as a space.
- The order does not matter. Unknown parameters are ignored, repeated ones are an
  error.
- The app accepts up to 2048 characters in total, 253 in `host` and 512 in `key`.
  `key` must not contain spaces or control characters.

Example, with the key `s3cret+key/1`:

```
luna://pair?v=1&host=luna.example.com&port=443&tls=1&key=s3cret%2Bkey%2F1
```

## What the app does with it

- It shows host, port and whether the connection is encrypted, never the whole
  key, and connects only after the user confirms.
- With `tls=0` it warns that others on the network can read the key and chats, and
  the user has to accept that. Loopback addresses need no warning.
- If a server is set up already, it says that this one will be replaced.

## Security

- **The code contains the API key.** Whoever sees it can use the server. Show it
  only on request, on a trusted screen, and don't put it in logs, screenshots or
  documentation.
- The app does **not** register `luna://pair` as a link: opening it from a web page
  or another app does nothing. Otherwise any page could point the app at a foreign
  server. Only the app's own scanner and "Paste code" read it.
- The camera picture is processed on the phone and not stored.

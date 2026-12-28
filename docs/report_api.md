# Reporting AI content

Google Play wants apps with generative AI to let users report offensive output
without leaving the app. The Android app can do that, but only in builds made
with `REPORT_URL`; without it the report actions are hidden. Luna has no
receiver for the reports: this page describes what one has to accept.

```bash
PRIVACY_URL=https://... REPORT_URL=https://reports.example.com/luna scripts/build_play.sh
```

"Report" is offered on assistant messages and on images inside them. The user
picks a reason, sees the exact content of the report, and confirms.

## Request

`POST` to `REPORT_URL`, which must be `https://`, with
`Content-Type: application/json` and no authentication.

```json
{
  "version": 1,
  "kind": "message",
  "reason": "hate",
  "comment": "optional, up to 1000 characters",
  "content": "text of the reported message, up to 20000 characters"
}
```

An image has `image` instead of `content`, at most 1024 px on the longer side:

```json
{
  "version": 1,
  "kind": "image",
  "reason": "sexual",
  "image": { "type": "image/jpeg", "data": "<base64>" }
}
```

`reason` is one of `hate`, `sexual`, `child_safety`, `violence`, `self_harm`,
`deception`, `illegal`, `other`. `comment` is left out when empty.

The report never holds the API key, the server address, ids, or other messages
of the conversation. If a reply repeats the key or the address, they are
replaced with `[removed]` and `[server]`; image links become `[image]`. As with
any request, the receiver sees the sender's IP address.

## Response

Any `2xx` status means the report was accepted; the body is ignored. Anything
else, a redirect, or no answer within 30 seconds is shown as a failure, and the
user can try again.

Anyone can call the address, so a receiver should limit request size and rate.

## Privacy policy

`docs/privacy.html` describes builds without reporting. Before publishing a
build with `REPORT_URL`, say there what is sent, to whom and for how long it is
kept, and correct "The developer receives no data from the app". Update the
Data safety form too.

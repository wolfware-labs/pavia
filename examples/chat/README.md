# Chat in rooms and whisper to a user

Join a room to send a message to its members. Whisper to a user to reach every connected tab
for that account, even if the tabs joined different rooms.

## Run it

Install the workspace packages once with `pnpm install --frozen-lockfile` in `clients/typescript`
using the pnpm version pinned there. From the repository root, run

```sh
bash examples/run.sh chat
```

Open the loopback URL the server prints in several tabs. Press Ctrl-C to stop the server.

| User | Public example credential |
| --- | --- |
| ana | `demo-amber` |
| ben | `demo-blue` |
| cy | `demo-coral` |

These credentials are public. Anyone who can reach the example can use any of the three accounts.
Use it only on loopback. Replace the toy authenticator and configure TLS and access policies before
deploying a real service. With `AllowAll`, any signed-in user can whisper to any user ID.

This example has no per-user send limit. A real chat service needs one for both room messages
and whispers. [Roadmap C3.17](../../ROADMAP.md#m3-calls-and-notifications-unary) plans limits
on how often a session can open calls and send notifications. Apply a per-user limit across
sessions and cap any stored history. Keep the example's checks for control characters, line
and paragraph separators, and bidirectional formatting marks.

## What to try

1. Sign in as ana in one tab and ben in two others. Join `general` as ana and in just one ben tab.
   Send a room message as ana. Only the two tabs that joined see it. Leave the room and try sending
   again to see `PERMISSION_DENIED`.
2. As ana, enter `ben` under **Recipient** and click **Whisper** after typing a private message.
   Both ben tabs receive it. A tab signed in as cy sees nothing.
3. Sign out of both ben tabs and whisper to ben again. The page says **Whisper accepted** whether
   ben is online or offline. The call returns no delivery count. An unknown or offline user receives
   nothing, and signing in later does not replay the message.
4. Try signing in with `ben` as the credential. The server rejects the name with `UNAUTHENTICATED`.

## How it works

The `chat` Cargo example shares the unpublished `pavia-examples` host with upload. The launcher builds
the TypeScript page and starts the Rust server on a free port on `127.0.0.1`. The host accepts browser
upgrades only from `http://127.0.0.1` or `http://localhost` on that port. A client without an Origin
header can connect. The host can switch to the endpoint's Origin setting when
[#25](https://github.com/wolfware-labs/pavia/issues/25) lands.

The authenticator maps the bearer credential in HELLO to a principal. Both send methods read
`from` from `HandlerContext::principal()`. A client supplies only a destination and the text.
The server accepts up to 500 Unicode scalar values per message. The page keeps the latest
200 messages and uses `textContent` so markup appears as text.

- `chat/join` and `chat/leave` change the calling session's membership in `general` or `random`.
  `chat/say` checks that membership and sends `chat/message` to the group.
- `chat/whisper` targets a user ID and sends `chat/direct` to that user's sessions. Both send
  methods return unit. The generated client registers handlers for the two notifications.

## Check the contract and page

Run `cargo test --locked -p pavia-examples --example chat` from the repository root. The tests check
the credentials, rooms, message limits and fields, the committed manifest and the response from
`/rt/.well-known/pavia/contract`. After changing the registered methods, regenerate the manifest
and then the client.

```sh
PAVIA_UPDATE_MANIFEST=1 cargo test -p pavia-examples --example chat keeps_the_committed_manifest_current
PAVIA_UPDATE_GENERATED=1 cargo test -p pavia-codegen --test example keeps_the_committed_examples_modules_current
```

With Playwright's browsers installed, run `pnpm --filter @pavia/chat-app run e2e` in `clients/typescript`.
The same tests run in Chromium, Firefox and WebKit. Each user gets a separate browser
context. The two ben tabs share a context and open separate WebSocket sessions.

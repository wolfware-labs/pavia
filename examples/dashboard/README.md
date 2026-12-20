# Watch readings from a background task

The server sends every connected tab a reading twice a second. Each page plots the last
40 readings it received. The orange bar marks the latest value.

## Run it

Install the web dependencies once with `pnpm install --frozen-lockfile` in `clients/typescript`
using the pnpm version pinned there. From the repository root, run

```sh
bash examples/run.sh dashboard
```

Open the loopback URL the server prints. Use this example only on loopback. It accepts
anonymous connections. The shared host sets `Config::with_origins` to accept browser upgrades
only from `http://127.0.0.1` and `http://localhost` on the bound port. Clients without an
`Origin` field can connect.

## What to try

1. Watch the tick increase while the value rises from 10 to 90 and falls back to 10.
   Hover over a bar to read its tick and value.
2. Open the URL in another tab. Compare the latest tick in both tabs. The new tab starts
   with the next reading, and the server does not replay earlier readings.
3. Reload one tab. Its chart fills again while the other tab keeps its history.
4. Press Ctrl-C in the terminal. The pages show **Disconnected**. The background task ends
   with the process, which drops open sessions without sending a CLOSE frame.

## How it works

In [server.rs](server.rs), `main` gives `publish_readings` an `EndpointContext` and spawns
it once, outside any session. The task owns the tick counter, so it keeps counting even
when no tabs are open. Every 500 ms it sends a `Reading { tick, value }`.

With `Target::all()`, `notify` waits for the slowest recipient's queue for up to the slow-consumer
grace period (5 seconds by default), then requests a `SLOW_CONSUMER` close for that tab and lets
the others continue. A tab that frees a queue slot just before each deadline stays connected
and sets the pace for every tab. After a missed tick the publisher waits another 500 ms.

This publisher awaits one `notify` call per reading. Both `EndpointContext::notify` and
`Handle::send` wait for queue space. A fixed-rate publisher must handle clients that stop
reading. Any task dedicated to a recipient must stop when the session ends or the recipient
loses permission to receive readings.

Before running off loopback, use a real authenticator and authorizer, target an authorized
group instead of `Target::all()`, and cap the number of connections.

The endpoint exposes one client notification, `dashboard/reading`, and no server methods.
The [page](web/src/main.ts) registers the generated handler before connecting to `/rt`.
The handler appends a bar and removes the oldest one when the chart fills.

## Check the contract and page

Run `cargo test --locked -p pavia-examples --example dashboard` from the repository root.
The tests check the wave, timing after a stalled send, field names, the committed manifest
and the response from `/rt/.well-known/pavia/contract`. After changing the contract,
regenerate the manifest and then the TypeScript module.

```sh
PAVIA_UPDATE_MANIFEST=1 cargo test -p pavia-examples --example dashboard keeps_the_committed_manifest_current
PAVIA_UPDATE_GENERATED=1 cargo test -p pavia-codegen --test example keeps_the_committed_examples_modules_current
```

With Playwright's browsers installed, run `pnpm --filter @pavia/dashboard-app run e2e` in
`clients/typescript`. Chromium, Firefox and WebKit check six consecutive readings against the
wave, the bar heights and the latest value and tick. They also compare readings across tabs,
check that opening or reloading a tab starts with live data, and verify that the chart keeps
only the latest 40 readings.

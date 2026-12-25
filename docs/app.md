# Mobile operator app

When a named-route listener is already running, open its exact `http://127.0.0.1:<port>/app/` path. It is a standalone-manifest browser app for a small screen. It uses the same `GET /v1/routes` guard and planner snapshot as the full dashboard; there is no second route policy, new backend, or additional listener.

Enter the existing listener's **client** key, never a provider key. The form clears immediately, the page holds the key only in memory, and hiding, navigating away from, or locking the app clears the key and snapshot. Server responses and assets are marked no-store. The page makes only an explicit same-origin status GET when connecting or refreshing. Use a trusted local connection. The app refuses to send the key on any nonliteral-loopback origin. Prefer a browser installation on a supported secure origin (loopback is suitable for a local same-machine browser); do not expose the listener or its key to the public internet.

The three views show:

- **Overview:** source, observation time, recorded journal sequence, default-request selections, unique accounts and pending account count.
- **Routes:** the actual configured aliases and candidate ordering, access mode, default selected target, blocked reason, per-target features and remaining attempt windows. The route filter is local.
- **Accounts:** one row per account even when shared by multiple aliases. Counters are journal/usage reports, not invoices or price estimates.

A displayed selection is a snapshot of default-request eligibility, not a promise of upstream availability, price, or future selection. A connection error clears the snapshot rather than silently presenting stale values. No chat, cloud dispatch, provider catalog probing, account edits, route changes, or credential storage are available in the app. Use the dashboard for other supported read-only views.

## Installation scope

The manifest describes a standalone app and includes 192/512 PNG icons, including a maskable mark. Browsers may offer native installation or an add-to-home-screen action. Installation behavior varies by browser/platform. There is deliberately no service worker or offline data cache; the app requires a reachable listener and re-entry of the client key. This is not a packaged native desktop or mobile application.

This is the first app-oriented equivalent of the reference router's PWA operator surface. OmniRoute also has a Telegram-specific mini app with signed initData and an Electron packaging workflow; neither protocol or native lifecycle is implemented here. OmniRoute-RS's mobile-responsive dashboard is a separate frontend reference, not evidence of a native app bundle.

## Offline verification

Use a fresh local namespace containing only loopback, with a scrubbed environment and no operational journal mounted. Run the Rust asset check:

```sh
cargo test --offline --locked --bin rr app_assets_are_scoped_and_non_caching
cargo build --offline --locked --bin rr
```

With Node (global WebSocket support) and Chromium installed, run the actual browser smoke **from that isolated namespace**, supplying the freshly built binary:

```sh
node tests/app_browser.mjs "$PWD/target/debug/rr" /usr/bin/chromium
```

The script refuses a non-loopback-only namespace and creates only synthetic account aliases, request state, client keys, browser profiles and listener ports. It verifies real authenticated status, mobile viewport, PNG icons, no double-counted shared accounts, local route filtering, refresh, lock/reload, empty persistent storage and same-origin read-only requests. The browser's test-only sandbox override must stay in the isolated namespace; never use it for the operator's normal browser session.

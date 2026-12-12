# whatsup

A narrowly focused MCP server for calendar events.

It takes events in from upstream calendars, stores them durably in a local SQLite
database, and exposes them to agents and other systems: over the Model Context Protocol
(`whatsup mcp`) and through a read-only command line (`whatsupctl`).

whatsup only ever reads from upstream. It does not create, change or delete calendar
events, and it does not send notifications or run schedules: consumers build those on top
of the tools below.

## Layout

    crates/whatsup-core    pure functional core: parsing, sync reconciliation, change feed,
                           start paging, MCP dispatch. No I/O, no clock, no time zone database.
    crates/whatsup-store   SQLite store (events, calendars, accounts, sync state, change feed)
    apps/whatsup           the shell: accounts, sign-in, network, sync, MCP over stdio
    apps/whatsupctl        read-only query CLI: no network crate, read-only database handle

The upstream protocols are sans-IO state machines (`GoogleSync`, `CaldavSync`): they emit
HTTP requests and consume responses, and the shell performs the I/O. Property tests use
[tear](https://github.com/anomalyco/tear) (`crates/*/tests/props_*.rs`).

## Build and test

    cargo build --locked --release
    cargo fmt --all --check
    cargo clippy --locked --workspace --all-targets -- -D warnings
    cargo test --locked --workspace

The binaries are `target/release/whatsup` and `target/release/whatsupctl`.

## Accounts

There are two account kinds, named after the backend type.

### `google` (Google Calendar API)

1. In the Google Cloud console, create a project, enable the Google Calendar API, and
   create an OAuth client of type **Desktop app**. Download its JSON.
2. Run:

       whatsup account add google NAME --client-file client_secret.json

   It prints a URL. Open it in a browser on this machine and approve read-only calendar
   access (`calendar.readonly`). The browser is redirected to a loopback address that
   whatsup listens on for up to five minutes.

If the OAuth consent screen is left in "Testing", Google expires the refresh token after
seven days and `whatsup sync` will say to sign in again. Publishing the consent screen
(Google lists personal use as an exception to verification) avoids that.

### `caldav` (any CalDAV server)

    printf '%s\n' "$PASSWORD" | whatsup account add caldav NAME --url URL --user USER

`--url` is the server's CalDAV root and is required. The password is read from stdin.
For example, Fastmail's CalDAV root is `https://caldav.fastmail.com/`, the user is the
full email address, and the password must be an app password created in Fastmail's
settings.

whatsup asks the server to expand recurring events (`<C:expand>` in a `calendar-query`
REPORT). A recurring event that the server returns unexpanded is stored as its first
instance only, with a warning.

### Managing accounts

    whatsup account list
    whatsup account remove NAME

Secrets (the Google client and refresh token, the CalDAV password) are stored in
`<profile>/secrets/NAME.json`, mode 0600, in a directory of mode 0700. They are never
printed and never returned by a tool.

## Syncing

    whatsup sync [--days N] [--account NAME]

Fetches each account over the window `[now - 1 day, now + N days)` (N defaults to 30) and
reconciles it with the store in one transaction per account. The store is a cache of that
rolling window: events that end more than 30 days ago are dropped.

The profile directory defaults to `${XDG_DATA_HOME:-$HOME/.local/share}/whatsup`; pass
`--profile PATH` before the command to use another.

## MCP server

    whatsup [--profile PATH] mcp

Speaks MCP revision `2026-07-28` (the stateless one) over stdio, one JSON message per
line, and refuses any other revision. Register it with OpenCode:

    opencode mcp add whatsup --global -- /path/to/whatsup mcp

Tools:

| Tool | Purpose |
| --- | --- |
| `status` | accounts, counts, last sync per account, the feed id |
| `list_accounts` | accounts with their kind (`google` or `caldav`); never secrets |
| `list_calendars` | calendars per account |
| `list_events` | events overlapping a time window; filters: `query`, `account`, `calendar`, `include_cancelled`, `limit` |
| `upcoming` | events by start time, pageable: pass `next_after` back as `after` |
| `get_event` | one event in full by `account`, `calendar`, `id` |
| `list_changes` | the durable change feed; the client keeps the cursor |
| `sync` | refresh the cache from upstream (optionally one `account`) |

Every event carries `account`, `calendar`, `id` and `start`, which together identify it.

### The change feed

`list_changes` returns rows in sequence order, each with `seq`, `cursor`, `at`, `type`,
`account`, and for event rows `calendar`, `id`, `start` and the event itself.

| Type | Meaning |
| --- | --- |
| `event.added` | first seen by whatsup (a first sync, or the synced window reaching the event); carries the event |
| `event.changed` | the cached copy differs from upstream now; carries the new event |
| `event.removed` | the event disappeared upstream while inside the synced window; carries its last known form |
| `account.trouble` | a sync of this account started failing; `message` says why |
| `account.recovered` | a sync works again after a failure |
| `account.removed` | the account was removed from whatsup, with all its events |

- Without `after` the feed starts at the oldest retained row. Keep the returned `cursor`
  and pass it back as `after`, with the same `types` and `account` filters.
- The server keeps no per-consumer state. A sync that changes nothing appends nothing.
- An event that only ages out of the local cache is not reported as removed. Nothing is
  removed from a calendar whose fetch was incomplete.
- Rows older than 90 days are dropped. A cursor behind that, a cursor ahead of the feed,
  and a cursor from a database that has since been recreated are each refused with an
  explicit error that says to re-read the state with `list_events` and start again.

## whatsupctl

Read-only access to the same store for scripts and agents. It links no network code and
opens the database read-only.

    whatsupctl upcoming [--after T] [--hours N] [--limit N]
    whatsupctl list [--from T] [--to T] [--account A] [--calendar C]
    whatsupctl search TEXT [--from T] [--to T]
    whatsupctl show ACCOUNT CALENDAR ID
    whatsupctl changes [--after CURSOR] [--limit N] [--type T]... [--account A]
    whatsupctl calendars | accounts | status | help

Every command takes `--json`. Text output is tab separated.

## What has and has not been tested

Everything is tested against fixtures and fake servers: synthetic Google Calendar JSON,
and CalDAV responses shaped like those of a Cyrus server. Nothing has been run against a
live Google account or a live CalDAV server (Fastmail or any other).

## Project rule

There is no backwards compatibility at this stage (see `AGENTS.md`). A database written by
another build is deleted and recreated on the next `whatsup sync`.
# whatsup

There's like 40 of these but I thought it'd be fun to create another. Modeled on https://github.com/anomalyco/crypt/ conceptually.

A narrowly focused MCP server for calendar events.

It takes events in from upstream calendars, stores them durably in a local SQLite
database, and exposes them to agents and other systems: over the Model Context Protocol
(`whatsup mcp`) and through a read-only command line (`whatsupctl`).

whatsup reads from upstream, and writes exactly one thing: it can create an event, and
only where a person has allowed it twice over (the account is writable, and the asking
client has been granted the write tier). It never changes or deletes an event, and its
cache changes only through sync. It does not send notifications or run schedules:
consumers build those on top of the tools below.

Installing, registering with OpenCode, updating and removing are in
[docs/operations.md](docs/operations.md).
## Layout

    crates/whatsup-core    pure functional core: parsing, sync reconciliation, change feed,
                           start paging, MCP dispatch. No I/O, no clock, no time zone database.
    crates/whatsup-store   SQLite cache (events, calendars, sync state, change feed) and the accounts file
    apps/whatsup           the shell: accounts, sign-in, network, sync, grants, MCP over stdio
    apps/whatsupctl        read-only query CLI: no network crate, read-only database handle

The upstream protocols are sans-IO state machines (`GoogleSync`, `CaldavSync`, `GoogleCreate`, `CaldavCreate`): they emit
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

       whatsup account add google NAME --client-file client_secret.json [--access read-only|modify]

   It prints a URL. Open it in a browser on this machine and approve the access it asks
   for. The browser is redirected to a loopback address that whatsup listens on for up
   to five minutes.

The scope asked for follows the account's access right. A read-only account (the default)
asks for `calendar.readonly`. A writable one (`--access modify`) asks for
`calendar.calendarlist.readonly` and `calendar.events`: listing calendars, and reading and
writing events on every calendar the account can write to, shared ones included. If
Google grants less than was asked, nothing is stored.
If the OAuth consent screen is left in "Testing", Google expires the refresh token after
seven days and `whatsup sync` will say to sign in again. Publishing the consent screen
(Google lists personal use as an exception to verification) avoids that.

`--api-base URL` exists for testing against a local stand-in and is accepted only for this
machine (`localhost`, `127.0.0.0/8`, `[::1]`). The rule is checked again before every
request, so an account whose stored base names another host fails with a sentence instead
of sending its sign-in there.

### `caldav` (any CalDAV server)

    printf '%s\n' "$PASSWORD" | whatsup account add caldav NAME --url URL --user USER [--access read-only|modify]

`--url` is the server's CalDAV root and is required. The password is read from stdin.
The URL must be `https`; plain `http` is accepted only for this machine (`localhost`,
`127.0.0.0/8`, `[::1]`). A URL that carries a user name or password is refused: the user
goes in `--user` and the password on stdin, so neither ends up in the accounts file. The
same rule holds for every request whatsup sends, and the account's sign-in is only ever
sent to the scheme, host and port of `--url`: if the server answers with an address on
another server, the sync or the create fails and says so.
For example, Fastmail's CalDAV root is `https://caldav.fastmail.com/`, the user is the
full email address, and the password must be an app password created in Fastmail's
settings.

whatsup asks the server to expand recurring events (`<C:expand>` in a `calendar-query`
REPORT). A recurring event that the server returns unexpanded is stored as its first
instance only, with a warning.

### Access rights

Every account is read-only unless it was added with `--access modify`. Only a writable
account can have events created in it; a create on a read-only account is refused before
any request is sent. To change an account's right, add it again under the same name with
the other `--access`: that replaces it (for Google it costs one consent, by design, since
the scope changes).

### Managing accounts

    whatsup account list
    whatsup account remove NAME

Account definitions (name, kind, URL, user, access right, and a reference to the secret)
are in `<profile>/accounts.json`, mode 0600. It holds no secret values, and it is not in
the database: recreating the database loses no account.

Secrets (the Google client and refresh token, the CalDAV password) are 0600 files in
`<profile>/secrets`, a directory of mode 0700. Each account names its secret by the
reference in its definition (`file:NAME.json`). Secrets and references are never printed
and never returned by a tool.

Every change to `accounts.json`, `agent-clients.json` or a secret file is made while
holding an exclusive lock on the profile directory: an advisory lock on the directory
itself, with no lock file, so commands run at the same time do not lose each other's
changes. Readers take no lock: each file is replaced by an atomic rename.

## Syncing

    whatsup sync [--days N] [--account NAME]

Fetches each account over the window `[now - 1 day, now + N days)` (N defaults to 30) and
reconciles it with the store in one transaction per account. The store is a cache of that
rolling window: events that end more than 30 days ago are dropped.

One account's fetch is stopped after 5 minutes of wall-clock time. That account's sync
fails with this sentence, nothing is written or deleted for it, and the other accounts
still sync:

    limit: this account's sync was stopped after 5 minutes; nothing in the cache was changed

A failed sync stores the request's URL without its query string and the HTTP status, and
for the Google token endpoint only a fixed sentence or one of the standard OAuth error
codes; text written by the server is not stored. `status`, `whatsupctl status` and the
change feed's `account.trouble` show that sentence.

The profile directory defaults to `${XDG_DATA_HOME:-$HOME/.local/share}/whatsup`; pass
`--profile PATH` before the command to use another.

## MCP server

    whatsup [--profile PATH] mcp [--client CLIENT]

Speaks MCP revision `2026-07-28` (the stateless one) over stdio, one JSON message per
line, and refuses any other revision. Registering it with OpenCode is in
[docs/operations.md](docs/operations.md).
Tools:

| Tool | Purpose |
| --- | --- |
| `status` | accounts, counts, last sync per account, the feed id |
| `list_accounts` | accounts with their kind (`google` or `caldav`) and access right; never secrets |
| `list_calendars` | calendars per account |
| `list_events` | events overlapping a time window; filters: `query`, `account`, `calendar`, `include_cancelled`, `limit` |
| `upcoming` | events by start time, pageable: pass `next_after` back as `after` |
| `get_event` | one event in full by `account`, `calendar`, `id` |
| `list_changes` | the durable change feed; the client keeps the cursor |
| `sync` | refresh the cache from upstream (optionally one `account`) |
| `create_event` | create one event upstream; off until a person allows it (below) |

Every event carries `account`, `calendar`, `id` and `start`, which together identify it.
`list_accounts` shows each account's right as `rights.remote_writes`.

### Creating events

`create_event{account, calendar, title, start, end, location?, description?}` creates one
event in one calendar of one account. `calendar` is an id from `list_calendars`, and may
be a shared calendar the account can write to. `start` and `end` are either both RFC 3339
instants (a timed event) or both `YYYY-MM-DD` dates (an all-day event; `end` is the
exclusive end date). There are no attendees, no recurrence, no update and no delete.

Two things must both hold, and both are decided by a person:

- **The account is writable** (`--access modify`, above).
- **The client holds the write tier.** Tools are in two tiers: the eight tools above
  `create_event` are in the read tier, which is always open; `create_event`, and any tool
  not explicitly placed in the read tier, is in the write tier, which is off. A server
  acts for the client named by its launch command (`mcp --client NAME`, never by what the
  client says about itself), and a person grants that client the tier at a terminal:

      whatsup agents allow NAME      # asks you to type NAME; refuses without a terminal
      whatsup agents revoke NAME
      whatsup agents list

  Grants are in `<profile>/agent-clients.json` and are read on every call, so they take
  effect without a restart. A server started without `--client` can never create events.

  What this does and does not protect: no MCP tool can change a grant, an account's
  access or the accounts file, so an agent that only has the tools cannot give itself the
  write tier. It is not a barrier against a program running as you with a shell: such a
  program can attach a pseudo-terminal, edit `agent-clients.json`, start
  `whatsup mcp --client NAME` itself, or read `<profile>/secrets/` directly. File modes
  (0700/0600) keep other users out, not your own processes.

What happens on a call, in order: the tier is checked, then the arguments, then that the
account exists and is writable, then that the calendar is one the cache knows for that
account. Only then is one request sent (Google: `events.insert` with `sendUpdates=none`;
CalDAV: `PUT` of a new `.ics` with `If-None-Match: *`). whatsup never writes its cache
directly and keeps no outbox: after the create it syncs that account, and the event is
visible to `list_events` and `get_event` once the synced window (30 days ahead) covers
it. A failed create is an error to the caller; nothing is queued or retried.

The event's id is derived from the calendar, title, start and end, so asking again with
the same four creates nothing and answers `status: "exists"`. Events whatsup created are
marked upstream (Google: `extendedProperties.private.whatsup`; CalDAV: an
`X-WHATSUP-CREATED` property), not in a local table.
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

Read-only access to the same profile for scripts and agents. It links no network code,
opens the database read-only, and reads the accounts file without ever writing it.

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
live Google account or a live CalDAV server (Fastmail or any other). That includes event
creation on both backend types. In particular, not verified against the real services:

- that the two scopes a writable Google account asks for are enough to list calendars,
  read events and insert into a shared calendar (the first two are stated by Google's
  reference pages; the last is inferred from the scope's description);
- what Google answers when the id of a new event equals that of an event that was
  deleted (if it is 409, whatsup reports `exists` for an event that is gone);
- CalDAV creation against any real server. It will stay fixture-tested until a writable
  CalDAV account is available to test with.

## Project rule

There is no backwards compatibility at this stage (see `AGENTS.md`). A database written by
another build is deleted and recreated on the next `whatsup sync`; accounts, secrets and
grants are outside it and are kept.

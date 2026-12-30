# Architecture

WarriorSpy is one process with one SQLite file. Games ("titles") are entries in its configuration. The core knows
no game; a title chooses services, and only a game with rules of its own needs code, in one module.

```
                  ┌──────────────── services ────────────────┐
 TCP 29901 ──────▶│ account_channel  cloud (cross-save)      │
 TCP  6667 ──────▶│ chat ── hub (who is connected) ── friends│      titles
 TCP 28910 ──────▶│ directory: list answers                  │◀──── Title: name, key, services, limits, version gate
 UDP 27900 ──────▶│ directory: host reports                  │      TitleModule: a game's own rules
 UDP 27901 ──────▶│ negotiation: NAT and relay               │
                  └───────┬──────────────────────────────────┘
 TCP  8090 ──────▶ web    │     core: signin, store (SQLite), limits, versions, logging, metrics
 (proxy)                  └────▶
                         update (a separate run of the same program): feed, signature, release, run
```

| Crate or folder | What |
|---|---|
| `crates/proto` | the wire formats as pure functions: no sockets, no clock, no state. Clients in Rust can use it |
| `crates/client` | a small blocking client: the health check, the tests and the load test use it |
| `crates/content` | the content server, a program of its own ([CONTENT.md](CONTENT.md)). It shares configuration, log and self-update with the server |
| `clients/cpp` | the content server's client for games in C++ |
| `crates/server/src/core` | what every service uses: storage, sign-in, limits, versions, configuration, log, numbers |
| `crates/server/src/services` | one file per service |
| `crates/server/src/titles` | what a title is, the module trait, the modules |
| `crates/server/src/web` | the website (`games.rs` the games, `player.rs` players and friends, `account.rs`) and the administrator's panel |
| `crates/server/src/update` | the self-update and the release archives |
| `crates/server/src/cli` | the program's commands |
| `deploy` | systemd units, the installer, an example configuration |
| `fuzz`, `tools` | fuzz targets, the comparison with the first server, the install test |

## Titles

A title is a section `[title:NAME]`. NAME is the protocol name the game sends (1 to 31 lower-case letters, digits,
underscores).

| Key | Default | |
|---|---|---|
| `key` | (needed for chat and list) | the game's constant for the original chat and list ciphers. Public, not a secret |
| `label` | the name | the name people read, on the website and in the log |
| `services` | all | any of `accounts friends chat list nat relay cloud news`, or `all` |
| `accounts` | itself | another title whose accounts this one uses: one sign-in and one friends list for a series |
| `players` | 2 | players in a staging room |
| `listed_players` | any | show only games with this `maxplayers` |
| `region` | empty | directory and relay region for this title, up to 32 ASCII letters, digits, spaces or hyphens |
| `guests` | none | a prefix for temporary names without an account (`PREFIX` and digits) |
| `minimum` | 0 | the oldest version that may sign in |
| `small_letters` | 0 | the oldest version whose keyboard types small letters; older ones are told to update when an account's password has some |
| `latest` | from `releases` | the newest version, to tell players of an update |
| `releases` | none | the game's own release list (GitHub's API form); the updater reads it for `latest` |
| `latest_file` | next to `[update] latest_file` | where the updater leaves the newest version for the server |
| `release_file` | any | a file that a release must have to count, for lists that also hold other things |
| `newest_only` | 0 | 1: only the newest release may play, `update_minutes` after the updater first saw it. The two Full Spectrum Warrior titles have 1 |
| `update_minutes` | 60 | the time that players have for the update. A `minimum` counts all the same, and at once. With 0 there is no such time, and `newest_only` also counts for a `latest` set by hand |
| `outdated_news` | an English sentence | the news for builds that send no version while a `minimum` is set |
| `cloud_bytes` | `[limits] cloud_bytes` | the largest cross-save of this title |
| `cloud_ops`, `board_results` | shared `[limits]` | cross-save requests, and results and scores handed in, an hour for an account in this title alone. Without them the titles share the numbers of `[limits]` |
| `relay_sessions_per_ip` | shared `[limits]` allowance | an independent per-address limit for this title, counting both endpoints once. The global relay count and traffic limits still apply |
| `relay_rate`, `relay_packets` | shared `[limits]` | bytes and datagrams a second per player over the relay, for games that send more than others |
| `content` | 0 | who may offer packs on the [content server](CONTENT.md): `host` (of the staging room), `members` (everybody in it), 0: the title does not use it |
| `content_bytes` | `[content] pack_bytes` | the largest pack of this title |
| `boards` and `board_...` | none | [leaderboards](#leaderboards) |
| `score_boards` | the module's | [score boards](#score-boards); empty for none |
| `website` | 1, SafeHouse's titles 0 | 0: the website does not show the title |
| `about`, `platforms` | the module's | the website's text about the game, and its platforms (separated by commas) |
| `project`, `repo`, `download` | the module's | the open-source project that people play the game with, and its links. `label` is the game's name, which lists, cards and friends show; the game's page names the project and says that it is not the owners' |
| `icon` | the module's | a file with the picture beside the game's name: PNG, square, best 256 pixels, at most 512 KiB, read at the start. Without one the first letter of the name stands there |
| `coming_soon` | the module's | 1: the game is not out yet, so the website shows no links. ReRun's has 1: set it to 0 when it is out |
| `module` | chosen by name, else `generic` | the code behind the title |

`[games]` with `NAME=KEY` lines, the first server's form, is the short way to write a title with every service. A
title may have both: the line for its key, the section for the rest.

### A module

A game that needs more than settings gets a file in `crates/server/src/titles` with a type that implements
`TitleModule`, and one line in `MODULES` (`titles/mod.rs`). Nothing else in the server changes. The trait:

| Method | For |
|---|---|
| `defaults(name)` | what the configuration need not say: label, services, players, guest prefix, minimum, releases, `newest_only` |
| `about()` | what people read: the texts, platforms, picture, project and links of the website's game list, names for modes and places, the achievements with their pictures |
| `open_game(info)`, `star()` | what a host's report says, for the open games on the website |
| `lists(info)` | whether a host's report belongs on the list |
| `room(rest)` | which staging room names the game uses |
| `parties()` | whether its friends can wait in a room of their own ([PROTOCOL.md](PROTOCOL.md#rooms)) |
| `operations(op)`, `operation(call)` | requests of its own on the account channel, numbers 128 to 255, with or without a signed-in account |
| `tables()` | tables of its own, named `title_<module>_...` |

A guild list, for example, is a module with a table and a few operations, and gets the encryption, the sign-in, the
limits and the backups from the core. Modules never see passwords, sockets or
other titles. `titles/fsw.rs` is a complete one.

When a second title wants the same thing, the module's code becomes a service: a field in `services!`, a file in
`services/`, and operation numbers below 128.

### Leaderboards

For every title that describes boards in its section: `boards` alone turns them on, `services` has no word for them (a
release from before them would not start with it, and going back must need no change). No code is needed:

```ini
[title:mygame]
# the boards' numbers
boards = 0, 12-19
# NAME LEAST-MOST for one result; then, if wanted: best, cap N, award
board_columns = score 0-1000,
    stars 0-20 cap 999 award,
    fouls 0-20
board_counters = 32 cap 999
board_rating = score/games + 2*stars - fouls
board_seconds = 30
```

| Key | Default | |
|---|---|---|
| `boards` | none | numbers and ranges of numbers |
| `board_columns` | (needed) | 1 to 16 columns. A result's number must lie between LEAST and MOST. The total is the sum, with `best` the highest one; `cap N`: it shows N at most. `award`: something given for what a counter counts, too; a result with more awards than counts is refused |
| `board_counters` | 0 | how many numbered counters (achievements) a result has, 32 at most, and their cap |
| `board_rating` | the first column | what orders the players, highest first: `N*NAME/N` or `NAME/games` and plain numbers, joined by `+` and `-`. Whole numbers; each division is rounded toward zero by itself. The totals are taken with their caps |
| `board_seconds` | 0 | results of shorter games are refused |
| `board_contents` | any | the only contents whose results count. Those of others are not refused for good: the games keep them for a time, and the panel lists the contents that came, so that a forgotten one is noticed |

Results keep their columns by name, so columns may be added (at the end: older games send fewer), and the rule may
change: the server rates everybody anew when it starts. A server cannot tell whether a game's score is honest. It
refuses what cannot be, counts each result once, and compares what the machines of one game say about each other.
`core/boards.rs` has the rules, `core/store/boards.rs` the tables, `services/boards.rs` the two operations.

### Score boards

Boards with a name that keep one number for each player, the best. Nothing is added up.

```
score_boards = Level[A-T] most 1-99999999, any% least 2400000-360000000
```

Each has its name, `most` or `least` for what is the best, and the numbers that a game can have. `[A-T]` at the end of a
name (capitals, small letters or digits) stands for that many boards. Turning the order round is possible at any time: the
server orders the scores anew when it starts. The panel shows an account's scores and takes them away.
`core/scores.rs` has the rules, `core/store/scores.rs` the table (`title_board_scores`), `services/scores.rs` the two
operations.

### SafeHouse's titles

`titles/safehouse.rs` has the modules `sly1`, `sly2`, `sly3`, `hackpack` and `sly4`: accounts, cross-save (4 MiB, 120
requests an hour each), news, their trophies as achievements (those of the first three games with names, grades and
pictures in `titles/collection.rs`), and a score board for each of the 60 stages of Bentley's Hackpack. They need no key. In a configuration that shares the accounts of another title:

```
[title:sly1]
accounts=fswps2pal
services=accounts, cloud, news
```

and the same for the others (the third line is for 1.3.0, which would otherwise not start with them). Without `accounts=` in the first and with `accounts=sly1` in the others they have accounts of
their own. **Decide before the first player comes:** nothing here joins or parts accounts later.

## Connection quality

Every title with `list` has it, and there is nothing to set. The server times the challenges that hosts answer anyway
and gives the shortest of the last five round trips as the list's column `ws_ping`. After a report it asks by itself
until it has three, six times at most, a second or more apart, and once with every keep-alive; an answer after more
than two seconds tells of a busy host, not of a long way, and does not count. The player's program measures its own way
to the server and adds the two (PROTOCOL.md, "How good a connection will be"). No player learns anything of another by
this but a number about a host that is on the list anyway, and hosts can switch it off.

The panel says how many of the listed games are measured, the metrics have `warriorspy_listings_measured` and the
number of answered challenges. If many are not measured, their games do not answer challenges after `0a`.

## Threads and data

- **The database thread** owns SQLite. Services send it closures and wait. Everything the friends list does,
  including sending the lists out, runs there, so lists never cross or arrive out of order. A change is on the disk
  (`synchronous=EXTRA`) before anyone is told that it happened.
- **The hub** is who is connected: names, rooms, presence. One mutex; no method waits for anything.
- **TCP connections** are tasks of a small Tokio pool. A chat connection has a bounded queue of its own for what is
  sent to it; a client that stops reading loses its connection, not the others' time.
- **The two UDP services** have a thread each with a blocking socket. A password check or a slow disk never delays a
  relayed game.
- **Password checks** (scrypt, 64 MiB each) run on worker threads, `password_checks` at a time. A client that leaves
  while it waits gives up its place; a check that was started always counts against the limits.
- A **panic** in one connection ends that connection. The systemd watchdog restarts a process that hangs, the health
  check one that does not answer.

## The database

`accounts.sqlite3`, schema 5: exactly the first server's (`accounts`, `sessions`, `friends`, `invites`, `cloud`,
`settings`, `admin_log`). What this server adds are tables of its own named `title_...`, which the first server never
looks at, so the schema number stays 5 and either server can open the file at any time. An index and two triggers with
such names are on `accounts`; they work for the first server, too.

- **An account's number is never given again.** Saves, scores and other servers refer to it, and SQLite would give the
  last account's number to the next one. A deleted account therefore keeps its row: empty its verifier and salt, set
  `disabled`, give it a name that no game can send (`#` and the number), and delete its rows in the other tables.
  `core/store/own.rs` does that for the player, in every table that refers to `accounts(id)`, so a module's table needs
  nothing but that reference. Packs on the content server go with `warriorspy-content admin`; the trigger `title_accounts_stay` refuses to delete a row, and `title_accounts_number` to
  change a number.

- `warriorspy db migrate` tries the move on a copy, compares a digest of every row that existed before, and only then
  touches the file. `--dry-run` stops after the copy. Starting the server on an old file does the same upgrade.
- `warriorspy db downgrade` removes all of that but the leaderboards, the achievements, the avatars and the players' privacy. It
  refuses while the other tables hold something,
  unless `--force`; on a server that people play on they always do. Leaderboards with rows (`title_board_...`),
  `title_achievements`, `title_avatars`, `title_privacy`, `title_rerun_profiles` and `title_saves` stay in the file: no older server looks at them, and they
  are there again after the next move.
- A schema 6 can come when going back to the first server is no longer wanted.

Password verifiers carry their own cost (`scrypt$16$8$2`). Accounts from before the encrypted channel
(`md5-scrypt$14$8$1`) are replaced at their next sign-in.

The first server knew passwords in capitals only, and so do the games of its time. `title_passwords` has a row for each
password that was stored as typed since; without one, small letters count as capitals. The row names the verifier by
its salt, so a password that the first server stores after going back is one in capitals again. That server checks
passwords with small letters correctly, too: it tries them as typed first.

`title_names` holds former names until their time is over. `title_played` has a row for each account and title it was
signed in to: first and last time and seconds, by the server's clock, at most `played_seconds` for one connection (a game
that nobody turned off is not played). Connections to the chat count, and so do the reports of games (operation 13), also
from games that are played without the network's players. `title_achievements` has a row for each achievement of an account
in a title: when it was earned, the progress, and its single parts where a game counts some. `title_avatars` has the number
of the picture chosen in a title, for the friends there and never for the website. All go with the account, and a new name
changes none.

Whatever shows this must ask `services/activity.rs`, which decides who may see it: the account itself, and whom the player
chose (`title_privacy`: friends, everybody or nobody; without a row the friends). Blocked players see nothing. What an
account does now is only in memory (`services/hub.rs`).

`title_devices` holds the device keys: the key's hash, the account, and what the owner sees on the website (device,
platform, since, last used). A row also names the time of the password it was made with and counts only while the
account still has that time, so keys end as well when the first server changes a password.

`title_saves` has what a game says about its save, with the save's SHA-256: when an older game replaces the save, the old
words do not count any more.

`title_board_totals` has a row for each account on each board: games, the sums without their caps, the rating, and
since when. `title_board_results` keeps the newest results one by one (`board_kept` for each account and title), to
look at and to take back; the totals do not need them. `replay` is an empty place for a proof that a game may send one
day. `title_board_ids` has the id of every result that ever counted, about 40 bytes each, also of those that were taken
back: none counts twice. `title_board_games` has the sessions the same way: one result of each for an account.
`title_board_disputes` has whose machine contradicts a kept result. `title_board_missing` counts what came of boards
and contents that the configuration does not list, 200 of them at most; what it lists later is forgotten at the start.
Disabled accounts are left out when boards are read and are there again when they are enabled.

The order of a board is also in memory (`core/store/order.rs`, 24 bytes a player), because the thread that asks the
database signs people in as well: a rank is a search there, a page a slice and a few rows. The database stays the truth;
another program's change in the file, a disabled account or a result taken back let the order be read again.

## Trust

- The account channel is encrypted with keys of each connection and proves the server's own key, which clients pin.
  Passwords travel nowhere else. The chat service gets a one-time ticket.
- Games keep no password but a random key for each device, of which the server has only the hash. Ending a key also
  ends the tickets and connections that rest on it.
- The original chat, report and list ciphers hide nothing: their keys are in every game. Nothing depends on them.
- The relay forwards what the two players sealed for each other. It checks every frame (HMAC, no repeats) and cannot
  read it.
- Updates need a signature by a key that is built into the program.
- The website has no scripts except the panel's news preview, no foreign content, sessions as hashes, CSRF tokens,
  and Origin checks. `services/activity.rs` alone decides who may see what an account plays, for the website and the
  games; a page that is not for the visitor looks like one that does not exist. Whatever a host reports is text of a
  stranger: a title's module picks known words out of it, and the page shows nothing else but the host's name, which
  must be that of a player who is signed in. The panel answers 404 to everyone who is not an administrator.
- The service runs without privileges, without write access outside its two folders, with a system call filter
  (`deploy/warriorspy.service`; `systemd-analyze security` gives it 1.4, "OK").
- There is no `unsafe` in this repository (`unsafe_code = "forbid"`). The log never holds passwords, tickets or keys.

## What differs from the first server

Everything a game can see is the same. These things are different on purpose:

| | First server | This one |
|---|---|---|
| Full table of unfinished host reports or negotiations | refuses new ones | drops the oldest unfinished one, so a flood of made-up ones cannot lock players out |
| Idle relays and negotiations | end when the next packet comes | end within half a second of their time |
| Malformed web requests | the connection closes | 400 and a page |
| Slow list requests | no time limit | 60 seconds |
| A client that leaves while its password check waits | is checked anyway | gives up its place |
| New limits | | `web_connections`, `cloud_transfers`, `dead_seconds`, `friend_lists`, `activity_ops`, `played_seconds`, `devices`, `device_days`, `board_results`, `board_reads`, `board_kept` |
| Leaving several rooms at once | announced in any order | in the order they were joined (the lobby counts too) |
| Log times | local | UTC |
| The panel's "Release" line | release and a hash of the sources | the same, with a hash of the program and this server's version |
| New passwords | in capitals | as typed, on the website, in the commands and from games that can type small letters |
| A game that types only capitals, and a password with small letters | "wrong password" | "update the game" (`small_letters`) |
| A new name in the game | anything a chat name may be | the website's rule: 3 to 16 letters and digits, starting with a letter; no reserved prefix |
| A new name like another player's (l, I, 1; O, 0) | allowed | "taken" |
| A new account while the disk is full or the database locked | the connection closes | status 5, "not taking new accounts right now" |
| A restart for an update | announced 15 minutes ahead | waits up to six hours for games over the relay first |
| Relay requests with flags, and packets that are longer than they need be | thrown away | the unknown part is ignored |
| Where the services are | cannot be asked | operation 10 |
| Older versions of a game | play until somebody raises `minimum` | can be refused an hour after a release (`newest_only`); the news and the chat's line 465 tell them |
| A former name | free at once | its owner's for 90 days (`name_reserved_days`), also to sign in with |
| Another spelling of the own name (capitals, small letters) | waits 30 days like a new name | at any time |
| Staying signed in | not possible | device keys (operations 8 and 9), listed on the website |
| A new password | signs other browsers out | signs out other browsers, devices and games |
| A connection that a device left behind | holds the name for ten minutes | makes room for the same device's new one |
| How far away a host is | not known | the list's column `ws_ping`; for it, a host gets up to six more challenges after a report and one after a keep-alive |
| A lost packet while a player joins | the joining player's cookie and CONNECT are sent once; when one is lost, the join fails | both come again: the cookie until the host has it (at most four times, for at most eight players at a time), CONNECT whenever the player repeats the INIT of the control socket, which therefore has no acknowledgement of its own for twelve seconds. A challenge comes again as long as the host has not been sent more bytes than came from it. This helps games of 0.1.3, too |
| Columns that begin with `ws_` | what the host reports | the server's own; empty when it does not know them |
| Games played | not known | first and last time and time signed in, per account and title |
| The website | one game, the account | every game that shares the accounts, open games, players' pages, friends |
| Leaderboards | none | operations 11 and 12, for titles that describe some |
| Score boards | none | operations 21 and 22, for titles that name some |
| Deleting an account, a copy of the data | not possible | on the website, the first in games too (operation 23) |
| Uploading a save | replaces whatever is there | can say which one it replaces, and describe itself |
| Staging rooms of one connection | any number | four |
| Leaving a staging room | ends all invites that the player sent | ends those into that room |
| A player whom the host removed | comes back with its old invite | needs a new invite |
| A friends list that did not change, or changes without a pause | is sent again each time | is sent once; what friends do is told ten times at once at most, then twice a second |
| Cross-save transfers | end after 15 minutes | end also when they are slower than 4 KB/s, and one address gets half of the places |
| Refused clients in the log | a line each | a line each minute for an address, with their number |
| `password_cost` | any | 4 to 20 |

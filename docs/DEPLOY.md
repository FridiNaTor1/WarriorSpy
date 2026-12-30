# Running a server

WarriorSpy is one program without dependencies: a static file for x86_64 or aarch64 Linux. It needs no game data and
runs no game code.

- [What the machine needs](#what-the-machine-needs), [Install](#install), [Website](#the-website)
- [Configuration](#configuration), [Administrators](#administrators)
- [Updates](#updates), [Going back](#going-back), [Backups](#backups)
- [Health and logs](#health-and-logs), [Limits](#limits), [Security](#security)

## What the machine needs

- Linux with systemd, x86_64 or aarch64.
- A **public IPv4 address of its own**, not behind another NAT: the NAT negotiation reports the addresses it sees, and
  the relay must be reachable from anywhere.
- A DNS name. Games usually have it built in, with the account key.
- For the website: an HTTPS proxy on the same machine (Caddy, or nginx with certbot).

| Port | | Service |
|---:|---|---|
| 29901 | TCP | accounts, cross-save, news |
| 6667 | TCP | chat, friends |
| 28910 | TCP | game list |
| 27900 | UDP | host reports |
| 27901 | UDP | NAT negotiation and relay |
| 80, 443 | TCP | the website, through the proxy |

The website itself listens on 127.0.0.1:8090. Do not open that port. Outgoing HTTPS to `api.github.com` and GitHub's
download hosts is for the updates.

Memory: about 20 MB with 400 players. Each password check takes 64 MiB for about a sixth of a second; four run at a time
(`password_checks`; no more than there are cores) and the rest waits in line, so 2000 players who sign in at the same
moment need no more than 200. Measured with those 2000 and eight saves of 16 MiB at once: 362 MB at most. By its limits
the server cannot need more than about 1200 MB (four checks, eight saves on their way, 6000 connections that all stop
reading), and the unit allows 1280. **Keep 1280 MB free for it**, or set `clients=2000` on a smaller machine: then it is
about 700. One processor core checks about six passwords a second, an old or rented one two or three; a device key needs
no such check. More checks at a time than four help only with more than four cores and many hundreds of new players in
one minute. A relayed pair of players costs about 25 to 40 KB/s for each player; players who reach each other cost
nothing after the first seconds.

Over months the number in `ps` rises slowly, by about 10 MB for each 90,000 requests (sign-ins, leaderboard results and
pages), while what the server really uses stays the same: 15 MB after 540,000 of them, when `ps` showed 180 MB. That is
free memory in small pieces, which the C library of the released programs does not give back. A restart, so every
update, clears it.

## Install

Download the newest `warriorspy-server-X.Y.Z.tar.gz` with its `.sha256` and `.sig` from the releases, then on the
server:

```sh
sha256sum -c warriorspy-server-X.Y.Z.tar.gz.sha256
tar xzf warriorspy-server-X.Y.Z.tar.gz
cd warriorspy-server-X.Y.Z
sudo ./install.sh          # --ufw also opens the ports in ufw
```

(The first download is checked by its checksum only. `warriorspy release verify ARCHIVE` also checks the signature,
with a program you already trust. Every later update checks it by itself.)

| | |
|---|---|
| `/opt/warriorspy/releases/<date>` | the program, one folder for each release; three are kept |
| `/opt/warriorspy/current` | the one that runs |
| `/etc/warriorspy/server.ini` | the configuration, readable by root only; the service gets a copy from systemd |
| `/var/lib/warriorspy` | `accounts.sqlite3`, `account.key`, and small status files |
| `/var/lib/warriorspy-update` | the updater's notes and the database backups |
| `/var/log/warriorspy/server.log` | the log, 10 MiB, five old ones kept |

The script ends with a health check and prints the **account key**. Games carry it and refuse a server that shows
another one. Keep a copy of `account.key` in a safe place: without it, every game needs an update. To see the key again:

```sh
sudo /opt/warriorspy/current/bin/warriorspy public-key /etc/warriorspy/server.ini
```

Then open the ports, in the machine's firewall and the provider's.

A server for a LAN or a test needs no installation:

```sh
warriorspy configure server.ini --bind 192.168.1.10
warriorspy run server.ini
```

Without `allow=any` it accepts loopback and private addresses only, and also takes the original games' clear-text
sign-in.

## The website

The proxy must set `X-Forwarded-For` to the address that connected, not add to what the client sent: the limits for
each address depend on it.

Caddy, `/etc/caddy/Caddyfile` (gets its certificate by itself):

```
warriorspy.example.org {
    reverse_proxy 127.0.0.1:8090 {
        header_up X-Forwarded-For {remote_host}
    }
}
```

nginx, then `sudo certbot --nginx -d warriorspy.example.org`:

```
server {
    listen 80;
    listen [::]:80;
    server_name warriorspy.example.org;
    location / {
        proxy_pass http://127.0.0.1:8090;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $remote_addr;
    }
}
```

| Page | Who sees it |
|---|---|
| `/`, `/games` | everybody: each game with its platforms, links, players online and open games |
| `/games/NAME` | everybody: the open games and running matches, made again at most every 5 seconds; the achievements; who plays, of those who show it to everybody and, signed in, of the friends |
| `/player/NAME` | whom the player chose (friends at first): what is played now, play time, achievements. Everyone else gets the same answer as for a name that nobody has |
| `/friends`, `/account` | the player: requests, friends and blocked players; privacy, name, password, devices |
| `/admin` | administrators |

The name, picture, texts and links of a game come with the server; `label`, `icon`, `about`, `platforms`, `project`, `repo`,
`download` and `coming_soon` of its title replace them. Private games are only counted, and nothing shows an address, a
room or a password. Hosts write what they like into their reports, so a name is shown only while the player of that name
is in a staging room of the game, and only once.

If the proxy does not pass `Host`, set `origin=https://warriorspy.example.org` in `[web]`. The games do not use this
certificate; they check the account key.

## Configuration

`/etc/warriorspy/server.ini`. Restart the service after a change: `sudo systemctl restart warriorspy`. A mistake in the
file stops the start with a sentence that names the line's section and key; `warriorspy check
/etc/warriorspy/server.ini` says it without a start, and names lines the first server left that do harm here. `server.example.ini` in the release shows
every section with its defaults.

| `[server]` | Default | |
|---|---|---|
| `bind` | 127.0.0.1 | the IPv4 address of the game services; 0.0.0.0 for all |
| `allow` | local | `any`: players from everywhere |
| `database` | (needed) | the SQLite file |
| `key` | account.key | the account key, made at the first start |
| `log`, `log_bytes`, `log_files`, `log_level` | none, 10485760, 5, INFO | the log file; the journal gets the same lines |
| `password_cost` | 16 | log2 of scrypt's cost; each step doubles memory and time |
| `status_seconds` | 600 | time between two `status:` lines |

**Titles**: `[games]` with `NAME=KEY` lines, and `[title:NAME]` sections with the settings in
[ARCHITECTURE.md](https://github.com/FridiNaTor1/WarriorSpy/blob/main/docs/ARCHITECTURE.md#titles). To add a game,
add its section and restart. `[versions]` (`minimum`, `latest`) is the first server's form for the version check;
`[title:NAME] minimum=` goes before it.

| `[web]` | Default | |
|---|---|---|
| `bind`, `port` | 127.0.0.1, 8090 | without a `[web]` section there is no website |
| `secure` | 1 with `allow=any` | the site is reached by HTTPS: secure cookies and HSTS |
| `proxy` | 0 | 1: take the client's address from `X-Forwarded-For` |
| `origin` | from `Host` | the public address |
| `game` | the first title | whose accounts the site shows |
| `nick_cooldown_days` | 30 | time between two changes of a name; one of capitals and small letters only never waits |
| `name_reserved_days` | 90 | how long a former name stays its owner's: they can sign in with it, nobody else can take it |
| `session_days`, `idle_hours` | 7, 24 | how long a sign-in lasts, in all and unused |
| `admin_hours` | 12 | how long after a sign-in the panel opens |

`[metrics]` (`bind`, default 127.0.0.1, and `port`, default 9105) turns on numbers for Prometheus: connections, players,
rooms, games on the list and how many of them are measured, sign-ins, refusals, relay traffic, and how long the
database's work waited for its thread (`database_waited_microseconds` by `database_jobs`: a slow disk shows there
first). Only loopback and private addresses are allowed.

| `[content]` | Default | for titles with `content=` ([CONTENT.md](https://github.com/FridiNaTor1/WarriorSpy/blob/main/docs/CONTENT.md)) |
|---|---|---|
| `server`, `key` | none | the content server's `HOST:PORT` and its public key (`warriorspy-content public-key`) |
| `ticket_seconds` | 900 | how long a ticket counts; games fetch the next one by themselves |
| `pack_bytes`, `day_up`, `day_down` | 2 GiB, 8 GiB, 32 GiB | the most bytes of a pack, and of an account in a day in each direction |

The content server needs this server's key for tickets: `warriorspy public-key /etc/warriorspy/server.ini --tickets`.

`[ports]` (`master`, `natneg`, `account`, `chat`, `list`) moves the game services. Released games expect the defaults.

`[where]` tells the games that a service is on another computer or port, once it is: `chat=chat.play.example.org:6667`,
also `account`, `list`, `reports`, `nat`, `website` and `content`; behind `account` its account key may follow, if it is
another one (`key=` and 64 hexadecimal digits). Games go only to names under the server's own
([PROTOCOL.md](https://github.com/FridiNaTor1/WarriorSpy/blob/main/docs/PROTOCOL.md#where-the-services-are)), and those
released before 0.5.0 do not ask: keep the old place open for them.

`chat`, `list`, `reports` and `nat` bring players together: friends, lobbies and a game's own connection only work when
both players use the same program. As long as games are played that do not ask, a new place for one of these four may
only be another way to the same server, for example a name of its own. `website` and `content` may move any time.

## Administrators

```sh
W="sudo /opt/warriorspy/current/bin/warriorspy admin /etc/warriorspy/server.ini"
$W create NAME      # a new account; asks for the password
$W grant NAME       # makes an account an administrator
$W revoke NAME
$W list
$W password NAME    # a new password; signs the account out of the website
$W news             # prints the news line
$W news --set       # reads a new one; an empty line hides it
```

`--title NAME` is for the accounts or the news of another title than the website's. The running server sees each change
at once. Administrators find the **panel** on the website, at `/admin`: the news with a preview, the server's numbers
and the newest log lines, the games' [versions](#game-versions), and the accounts (search, sign out everywhere, disable, rename, make administrator).
`/admin/boards` has the leaderboards: how much room they take, results that two machines report differently and whose (each can be
removed or marked as fine, also all that only one account's machine contradicts), and
contents that games play and `board_contents` does not list. Look there after each release of a game: results of a
forgotten content wait on the players' devices for a time, and count once it is listed and the server started anew. An
account's page has its newest results; one of them or all can be taken away. Nobody can disable or demote themselves.
Every action, there and here, is in the panel's admin log. Everyone else gets "404
Not Found" for that address.

## Updates

`warriorspy-update.timer` runs `warriorspy update` as root every ten minutes:

1. It looks at the titles' release lists (asking only whether they changed) and writes down each title's releases and
   when it first saw them. The server notices by itself. [Game versions](#game-versions) says what it does with them.
2. At most once an hour it reads the server's own list. If this repository has a newer server release, it downloads the archive and checks the SHA-256 and the Ed25519
   signature with the keys built into the installed program. Anything else is refused and logged.
3. If nobody is online, it goes on at once. If games run over the relay, it waits for them,
   because the restart ends them: new ones may begin for two more hours, then none, and after six hours it waits no
   longer. A release that is marked as urgent does not wait for them. Then the games show a countdown in their menus
   (`restart_minutes`; one minute when it has waited already), and it waits a moment for running missions
   (`grace_minutes`). Missions with a direct connection go on without the server.
4. It backs up the database, installs the release and restarts. If the health check fails, the previous release runs
   again, and the failed one is not tried again.

| `[update]` | Default | |
|---|---|---|
| `self_update` | 1 | 0: install nothing (the lists are still read) |
| `check` | 1 | 0: do not read the lists either: no notice of new games, and `newest_only` refuses nobody new |
| `restart_minutes`, `grace_minutes` | 15, 5 | the countdown, and the longest wait for missions after it |
| `relay_wait_hours` | 6 | the longest wait for games over the relay; 0: none |
| `relay_new_hours` | 2 | how long new ones may begin during that wait |
| `interval` | 60 | minutes between two looks at the server's list, also while a restart waits: a newer release goes first |
| `feed` | this repository's releases | another list in the form of GitHub's API |
| `release_keys` | the built-in ones | public keys to trust *instead* |
| `status_file`, `latest_file`, `restart_file` | in `/var/lib/warriorspy` | how the server and the updater talk |
| `status_age` | 120 | seconds after which the status file counts as old: the server does not run |
| `state_dir`, `prefix` | `/var/lib/warriorspy-update`, `/opt/warriorspy` | |

By hand:

```sh
W=/opt/warriorspy/current/bin/warriorspy
sudo $W update /etc/warriorspy/server.ini --check-only    # what is there?
sudo $W update /etc/warriorspy/server.ini --now           # install it without waiting for anyone
sudo systemctl disable --now warriorspy-update.timer      # no more updates
```

`--now` also reaches an update that waits already; so does "Restart now" in the admin panel, which is there while one
waits. Or unpack an archive and run its `install.sh`, as the first time: that waits for nobody.

A **planned restart**, for example after a change of the configuration, can wait for the games in the same way:

```sh
sudo systemd-run --unit=warriorspy-planned $W update /etc/warriorspy/server.ini --restart
journalctl -fu warriorspy-planned
```

`systemctl restart warriorspy` does it at once.

### Game versions

With `newest_only=1` (the default for the two Full Spectrum Warrior titles) only the newest release of a game plays
here. When the updater sees a new one, older games read in their menus that it is out and how long they may still go on
without it: `update_minutes`, 60. After that they cannot sign in, and those who are signed in can open or join no other
game. Nobody is thrown out: games that run, or were already being prepared, go on to their end.

- A release counts when it is in the title's list, is no draft and no prerelease, and has the file the title names
  (`FSWLauncher-update.json`): one whose files are still being uploaded does not.
- The hour begins when this server first sees the release, and is remembered over restarts.
- A release that is taken back (deleted, or made a draft or prerelease) is demanded no more after ten minutes at most.
- When GitHub cannot be reached or answers nonsense, everything stays as it was.
- **When a release turns out bad**, press "Let older versions play" at the title under "Game versions" in the admin
  panel. It counts at once and until you change it back, also after a restart. `[title:NAME] minimum=` still counts.
- `latest=` set by hand is only announced; nobody is refused because of it, unless `update_minutes=0` stands there, too.

### Making a release

The version in `Cargo.toml` is the release's. A tag `vX.Y.Z` that matches it starts `.github/workflows/release.yml`: it
tests, builds both programs, signs the archive and publishes it. It needs the repository secret
`WARRIORSPY_SIGNING_KEY`. If the message of the tagged commit has a line `Urgent`, servers install the release without
waiting for games over the relay (`release build --urgent`): for security holes. By hand, the same is

```sh
warriorspy release build X.Y.Z dist --bin x86_64=FILE --bin aarch64=FILE \
    --bin content-x86_64=FILE --bin content-aarch64=FILE
WARRIORSPY_SIGNING_KEY_FILE=KEYFILE warriorspy release sign dist/warriorspy-server-X.Y.Z.tar.gz
warriorspy release verify dist/warriorspy-server-X.Y.Z.tar.gz
```

`warriorspy release keygen FILE` makes a key and prints the public half, which goes into `RELEASE_KEYS`
(`crates/server/src/update/signature.rs`). To replace a key: add the new one there, publish that release signed with the
**old** key, wait until every server has it, then sign with the new one and remove the old one. Keep the file offline.

## Going back

```sh
sudo /opt/warriorspy/current/install.sh --rollback
```

runs the previous release, and the updater will not install the one you left again. Accounts and configuration stay as
they are. The database schema is the same in every release so far. A release from before the leaderboards leaves theirs
alone and starts with their lines in the configuration: they are there again after the next update.

## Backups

The updater keeps the three newest copies it made before updates, in `/var/lib/warriorspy-update/backups`. For your
own, also while the server runs:

```sh
sudo /opt/warriorspy/current/bin/warriorspy db backup /etc/warriorspy/server.ini /root/accounts.sqlite3
sudo cp -p /var/lib/warriorspy/account.key /etc/warriorspy/server.ini /root/
```

To restore: stop the service, delete `accounts.sqlite3-journal` if it is there (it belongs to the database that you
replace), copy the file over `accounts.sqlite3`, start the service. `warriorspy db check FILE` reads a whole database
and reports what is wrong with it.

## Health and logs

```sh
systemctl status warriorspy
journalctl -u warriorspy -u warriorspy-update -n 100
sudo tail -f /var/log/warriorspy/server.log
sudo /opt/warriorspy/current/bin/warriorspy healthcheck --config /etc/warriorspy/server.ini
```

The health check asks every service that some title uses, with a full handshake on the account channel. A timer runs it every five minutes
and restarts the service when something does not answer; systemd does the same when the process ends or hangs. From
another machine, `warriorspy healthcheck warriorspy.example.org` also tests the firewall.

Times in the log are UTC. Accounts appear by number. What the lines mean:

| Line | |
|---|---|
| `account key ...`, `listening on ...`, `stopped` | start and stop |
| `game versions: minimum ..., newest release ..., older ones refused from ...` | the version check, for each title: at the start and when something changes |
| `status: N connections, N online, ...` | every ten minutes |
| `account N created from ADDRESS` | a new account |
| `account N signed in on the website ...`, `... renamed ...`, `... password changed ...` | on the website |
| `account N password verifier upgraded to ...` | stored in a newer form at a sign-in |
| `sign-in`, `guest`, `room refused for game version ...` | the version check |
| `account N cross-save uploaded`, `downloaded`, `deleted`, `refused` | cross-save |
| `account N result on board ...`, `account N result of ... refused: ...` | leaderboards, with what cannot be |
| `account N result of ... not counted: board B, content C` | the configuration does not list that board or content |
| `...: another machine reports it differently` | two players' games disagree about a result: the panel shows both |
| `friends: N add M` | the friends list |
| `relay TOKEN opened ...`, `relay TOKEN closed (idle\|lifetime\|shutdown): ...` | a relayed game and its traffic |
| `admin N: ...` | an action in the panel |
| `clear-text ... refused` | an original game, or something that acts like one |
| `... refused: connection limit`, `rate limit`, `session limit`, `line rate` | a limit was hit |
| `... refused: ... (N times)` | the same address again: named once a minute at most, with how often it was meanwhile |
| `account N cross-save refused: too slow` | a transfer that did not move gave its place to others |

Many refusals from one address are abuse, or many players behind one address: see below.

## Limits

`[limits]`. Rates are per second unless the text says otherwise.

| Key | Default | |
|---|---:|---|
| `clients` | 6000 | Simultaneous TCP connections, all services |
| `clients_per_ip` | 160 | Simultaneous TCP connections from one address |
| `dead_seconds` | 120 | Seconds until a connection ends whose computer does not answer any more; the player can then sign in again |
| `chat_lines` | 20 | Peer lines per connection (burst 2x) |
| `login_failures` | 15 | Failed logins per address per 10 minutes |
| `account_failures` | 20 | Failed logins per account per 10 minutes |
| `devices` | 10 | Device keys per account; the one unused for the longest time makes room |
| `device_days` | 180 | Days a device key lasts when it is not used |
| `accounts_per_hour` | 30 | New accounts per address |
| `accounts_per_day` | 60 | New accounts per address |
| `accounts_total` | 100000 | Database size cap |
| `password_checks` | 4 | Concurrent password checks (64 MiB each), no more than there are processor cores |
| `handshakes_per_ip` | 60 | Encrypted account channel handshakes per address (burst 5x) |
| `web_requests` | 10 | Website requests per address (burst 6x); pictures and other files count a tenth |
| `web_connections` | 256 | Simultaneous website connections (behind the proxy they all come from one address); one visitor gets a quarter |
| `rooms` | 2048 | Staging rooms, parties too |
| `hosts` | 4096 | Game listings |
| `hosts_per_ip` | 32 | Game listings from one address |
| `udp_packets_per_ip` | 200 | QR2 / NAT packets from one address |
| `nat_sessions` | 4096 | NAT negotiations in progress |
| `relay_sessions` | 4096 | Relay sessions |
| `relay_sessions_per_ip` | 32 | Relay sessions of one address |
| `relay_rate` | 131072 | Bytes per second per player (burst 2 s) |
| `relay_packets` | 400 | Datagrams per second per player |
| `relay_total` | 33554432 | Bytes per second for all relay sessions |
| `relay_idle` | 60 | Seconds without traffic before a session closes |
| `relay_lifetime` | 43200 | Seconds a session may last |
| `friend_ops` | 1 | Friend / invite commands per account (burst 10x) |
| `friend_lists` | 2 | Friends lists per second that a player is sent because of what friends do (burst 5x) |
| `activity_ops` | 2 | What players do, achievements and friends' activity: requests per account (burst 10x) |
| `played_seconds` | 43200 | Play time counted per connection at most, in seconds |
| `invite_seconds` | 600 | A game invite's lifetime |
| `cloud_bytes` | 16777216 | Cross-save: uncompressed profile bundle per account |
| `cloud_total` | 8589934592 | Cross-save: compressed bytes for all accounts together |
| `cloud_ops` | 20 | Cross-save requests per account per hour |
| `cloud_transfers` | 8 | Cross-save transfers at the same time |
| `board_results` | 60 | Leaderboards: results an account hands in per hour |
| `board_reads` | 2 | Leaderboards: requests to read them per account (burst 10x) |
| `board_kept` | 200 | Leaderboards: single results kept per account and title; the totals do not need them |
| `admin_ops` | 2 | Admin panel actions per admin (burst 10x) |

Mobile carriers put many customers behind one public address. If the log refuses an address that is clearly a
carrier's, raise `clients_per_ip`, `accounts_per_hour`, `hosts_per_ip` and `relay_sessions_per_ip`. Before an evening
with hundreds of players see `docs/LOAD.md`: what a server takes, what gives way first, and settings for it.

## Security

- Passwords travel only on the encrypted account channel and the website's HTTPS, and are stored as salted scrypt
  verifiers (64 MiB). The chat gets a one-time ticket.
- A game that stays signed in keeps a random key, not the password, and the database has only the key's hash. Players
  see their devices on the website and can sign each one out.
- The service has an unprivileged user of its own, no capabilities, a read-only system, and a system call filter. Only
  the updater runs as root; it installs nothing without a valid signature.
- What an account plays is for its friends only, unless the player chooses everybody or nobody.
- The log and the panel never show passwords, tickets or keys.
- Relayed games are sealed between the players. The server's owner cannot read them, short of changing the program.
- **The account key** is what the games know the server by. A game may know a second one, whose secret half is kept
  offline (`warriorspy release keygen` is not for this: a server makes its account key itself when the file of `key=` is
  not there; `warriorspy public-key CONFIG` prints the public half). If the first one is lost or stolen, put the second
  one's file in its place and restart. Games that know only the first can then not sign in any more, and that is meant.
- Keep the machine's own software up to date and SSH on keys only.

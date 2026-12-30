# The content server

Passes custom maps, mods and player models between the players of a room. It is a program of its own,
`warriorspy-content`, that can run on the main server's machine or on another. It knows no accounts, lists nothing in
public, and keeps files only as long as rooms use them and some days more.

## How it works

```
 main server ◀── "I am in room R" ── game          the account channel, operation 19
      └────────── signed ticket ──────▶ │
                                        ▼
 host ── offers a pack ──▶ content server ◀── needs it ── guest
      ◀─ send me pieces ─┘ (TCP 29911)   └── pieces ────▶
 host ──────────── pack's id ─────────────────────▶ guest     the game's own connection
```

1. **A ticket.** The game asks the main server for one ([PROTOCOL.md](PROTOCOL.md#a-ticket-for-the-content-server)). It
   says who, which room, whether the player may offer, how much, and until when (15 minutes), and is signed with
   Ed25519. The content server checks it with the main server's public key and asks nobody. No password or secret is
   shared between the two; whoever breaks into the content server can make no tickets and sees no accounts, only their
   numbers.
2. **A pack** is a list of files (name, size, SHA-256) and the SHA-256 of each piece of 256 KiB. Its **id** is the
   SHA-256 of that description. The host's game tells the guests the id over the game's own connection. With it a guest
   can check the description, and with that every piece: neither the server nor anybody else can slip in other bytes.
3. **The host offers** the pack. The server asks it for the pieces that it does not have, those first that somebody waits
   for. A piece that it has from any room is never sent again, and one that two players could send is asked of one; of
   another one, too, when it has not come after half a minute.
4. **Guests** of the same room get the description and ask for pieces, also while the host still sends them. A piece is
   passed on once it is here as a whole and its hash is right.
5. A **broken line** or a restart costs nothing but the piece that was on its way: the client comes back by itself and
   both sides know what they have.

Direct between players, over the game's own connection, is the first way where a game offers it; the server is the one
that always works. The client mixes both (`wanted`, `piece`, `give`): each piece comes from one of them. For a host with
several guests the server is the kinder way: it sends everything once, not once to each.

### Why not HTTPS

The connection is WarriorSpy's encrypted account channel (X25519, HKDF, ChaCha20-Poly1305; PROTOCOL.md) with a key of the
content server's own, which comes with the ticket. Every game that uses WarriorSpy speaks it already, on every
platform; HTTPS would add a TLS library, a list of authorities and a second program in front. A pinned key also says
more than a certificate, and there are **no certificates to renew**. The price: no browser and no cache of others can
fetch from it. Both are not wanted here.

### Speed, and who goes first

- Players share the server's speed (`total_up`, `total_down`) in turns, so everybody who fetches gets the same; an account
  has a limit of its own.
- **The game comes first on the player's own line.** Downloads fill the queue in front of the slowest part of a line,
  and the game's packets wait in it. The client measures that wait 20 to 40 times a second and holds back when it gets longer,
  for up- and downloads; the server then sends at the speed that the client names. This is on by default (`gentle`);
  fixed limits can be set as well.
- A real line gets longer and shorter by tens of ms with no load at all, and others fill it, too. So a long wait alone does
  not count: the client lowers its speed for about a second. If the wait gets shorter, the queue was its own, and it stays
  slower; if not, that is how the line is now, and it goes back up. Beside a download that takes all it can (a browser's)
  it so keeps a part of the line instead of giving up all of it.
- **While nobody plays, a game should turn `gentle` off**: guests who wait for the map before the level, a host in the
  lobby. `source.limit({0, 0, false})`, and `source.limit({})` when the level begins; both count at once, also in
  the middle of a pack; the queue that is there then is gone after 0.6 s at 5 Mbit/s, 2.5 s at 1 Mbit/s. When some
  already play and others still load, each player's own game decides for its own line; the host's line carries the game of
  all, so a host with players in the level stays gentle.
- On a line that loses packets TCP itself is slow. The installer loads Linux's BBR (the module `tcp_bbr`) if the machine
  has it, which bears lost packets much better than the usual method. The program asks for it on its own connections
  only; the machine's settings and its other services stay as they are.

## Limits, honestly

- **A hash is enough.** Whoever knows a pack's description and has a ticket can offer it although they do not have the
  files, if the server has them already, and their room then gets them. Only somebody who was in a room with the pack
  knows it.
- **Blocking a hash blocks these bytes only.** One changed byte is another file. Block the account as well.
- The server cannot know whether a map is allowed to be shared, or good. It never opens, unpacks or runs anything; the
  game must treat every file as hostile, however right its hash is.
- **If the host leaves in the middle**, guests wait until somebody who has the rest offers it. What is here stays.
- A ticket is not taken back: who is thrown out of a room, or whose account is disabled, can fetch until it ends, 15
  minutes at most (`ticket_seconds` on the main server; not below 60). A game that is thrown out stops by itself.
- **Both servers need the right time**, as Linux servers have it by themselves (systemd-timesyncd, chrony). Ten minutes
  of difference do not matter. If the content server's clock is ahead by more than a ticket lasts, or behind by more
  than an hour, it refuses every ticket; its log says so. The players' clocks do not matter.
- Players without an account, on a LAN or by address, get no ticket. They have the direct way only.
- The operator can read what passes. The names of files are in the descriptions on the disk.
- **The limits are for each account and address.** Who makes many accounts gets many shares: fifteen of them that stay
  connected can fill the list of packs, and some that really send gigabytes can fill the disk, until an administrator
  deletes what they offered or their rooms are over. Games go on without the content server.
- Counters of the day are written once a minute: a crash can lose a minute of them.

## Install

On Linux with systemd (x86_64 or aarch64), from the same archive as the main server
([DEPLOY.md](DEPLOY.md#install)). 1 core, 512 MB of memory and as much disk as `disk_bytes` say are enough.

On the main server, print its key for tickets (it is public):

```sh
sudo /opt/warriorspy/current/bin/warriorspy public-key /etc/warriorspy/server.ini --tickets
```

On the content server's machine:

```sh
sudo ./install-content.sh --tickets HEX     # --ufw also opens TCP 29911 in ufw
```

It prints what goes into the main server's `/etc/warriorspy/server.ini`:

```ini
[content]
server=content.example.org:29911
key=...

[title:mygame]
content=host          # or members: everybody in the room may offer
content_bytes=536870912
```

Then restart the main server. Until then nothing changes for any game, and taking `[content]` out again switches it off.

| | |
|---|---|
| `/opt/warriorspy-content/releases/<date>`, `current` | the program; three releases are kept |
| `/etc/warriorspy-content/content.ini` | the configuration, readable by root only; `content.example.ini` shows every section |
| `/var/lib/warriorspy-content` | `content.key`, the pieces, small status files |
| `/var/log/warriorspy-content/server.log` | the log |
| `/etc/modules-load.d/warriorspy-content.conf` | loads `tcp_bbr` at every boot |

**Going back**: `sudo /opt/warriorspy-content/current/install-content.sh --rollback`. An install that does not pass its
health check goes back by itself. **Removing it**: take `[content]` out of the main server's configuration and restart
that, then

```sh
sudo systemctl disable --now warriorspy-content.service warriorspy-content-health.timer warriorspy-content-update.timer
sudo rm /etc/systemd/system/warriorspy-content* /etc/modules-load.d/warriorspy-content.conf && sudo systemctl daemon-reload
sudo rm -r /opt/warriorspy-content /etc/warriorspy-content /var/lib/private/warriorspy-content /var/lib/warriorspy-content*
```

**Updates** come from the same signed releases as the main server's, once an hour (`[update]`, as in
[DEPLOY.md](DEPLOY.md#updates); `self_update=0` turns them off). A restart is not announced: clients come back within
seconds and go on.

**Back up** `content.key` if you like. If it is lost, a new one is made; put its public half into the main server's
`[content]`, and nobody notices. The pieces need no backup.

## Limits in the configuration

`[limits]` in `content.ini`. Speeds are bytes a second, 0 means none.

| Key | Default | |
|---|---:|---|
| `disk_bytes` | 21474836480 | bytes of pieces on the disk; then the ones unused for the longest go |
| `disk_free` | 3221225472 | bytes of the disk that stay free, whatever else uses it |
| `keep_days` | 14 | days a piece stays that no room uses |
| `room_hours` | 12 | hours a room's packs stay for it after the last connection of its players |
| `file_bytes` | 1073741824 | bytes of a file |
| `pack_bytes` | 2147483648 | bytes of a pack |
| `pack_files` | 4096 | files of a pack |
| `room_packs` | 64 | packs of a room at the same time |
| `room_bytes` | 4294967296 | bytes of a room's packs together |
| `account_bytes` | 8589934592 | bytes of the packs that an account has offered, in all rooms together |
| `day_up` | 8589934592 | bytes an account sends in a day (UTC) |
| `day_down` | 34359738368 | bytes an account gets in a day (UTC) |
| `connections` | 2000 | connections in all |
| `connections_per_ip` | 40 | connections from one address |
| `connections_per_account` | 4 | connections of one account |
| `handshakes_per_ip` | 10 | handshakes a second from one address (burst 5x) |
| `account_up` | 25000000 | speed of one account to the server |
| `account_down` | 25000000 | speed of one account from it |
| `total_up` | 60000000 | speed of everybody together to the server |
| `total_down` | 100000000 | speed of everybody together from it; keep it below the machine's line when games run there too |

A ticket can only lower `pack_bytes`, `day_up` and `day_down`. What a room uses is never deleted for space: when only that is
left, new packs are refused ("full") and what is here goes on. A pack takes its place when its pieces come, not when it is
offered, so it may be refused in the middle.

A piece counts for at least 32 KiB on the disk, in `account_bytes` and in what an account sends in a day: a tiny file is a file,
too. Descriptions count for the day and the speed as pieces do. Fixed are 500 short messages a second from an account, 256
packs of an account in all rooms, and 32768 files and pieces of its packs together, 500000 of all accounts' (about 200 MB of
memory). When one of these or `account_bytes` is reached, packs of rooms that everybody has left go first; whoever comes back
offers them again.

## Administration

```sh
W="sudo /opt/warriorspy-content/current/bin/warriorspy-content admin /etc/warriorspy-content/content.ini"
$W list                        # rooms, their packs with the account's number, files with their hashes
$W block HASH|ACCOUNT [WHY]    # a pack, file or piece that nobody may pass on, or an account: what it offers goes, and it may offer nothing more
$W unblock HASH|ACCOUNT
$W blocked
$W delete HASH|ACCOUNT         # remove it now; ACCOUNT: everything that account offered
```

They reach the running server within seconds. A player can take everything back too (`forgetMine` in the client).
Account numbers are those of the main server's admin panel. The log has account numbers, pack ids and sizes; addresses
only where something was refused, names of files never.

`warriorspy-content healthcheck --config FILE` makes a whole handshake; a timer does so every five minutes and restarts
the service when it fails. `[metrics]` (default `127.0.0.1:9106`) has the numbers for Prometheus: connections, rooms,
pieces, bytes in, out and on the disk, refusals.

## The client

`clients/cpp`: C++20, OpenSSL's libcrypto and threads, nothing else. `content.h` explains each call.

```cpp
using namespace warriorspy::content;
Options options;
options.tickets = [] { return askTheMainServer(); };   // operation 19; empty on a LAN
options.accept = [](const Hash& id, const std::vector<File>& files) { return fitsTheManifest(id, files); };
options.index = userFolder / "content.index";          // the same file is never fetched twice
ContentSource source(options);

auto pack = Pack::make(folder, {"map.json", "level.mesh"});   // host; hashes everything, so on a thread of its own
source.offer(pack, folder);                                    // then tell the guests pack.id()

source.need(id, into);                                         // guest
Progress now = source.progress(id);                            // each frame if you like
```

Files appear in `into` one by one, whole and checked, mostly in the pack's order; until then they are called `.part`. Names
that mean something else on another system, lead out of the folder, or differ only in capitals (Latin, Greek, Cyrillic) are
refused, and so is a folder in `into` that is a link. A file that is there already under a pack's name is replaced: give each
pack a folder of its own. Packs of more than `Options::bytes` (2 GiB) are not fetched.

## The protocol

After the handshake (PROTOCOL.md, "Handshake"; the static key is the content server's) each record is one message of at
most 32768 bytes: a kind (1 byte) and its body. Numbers are big endian. Skip kinds you do not know.

| From | Kind | Body |
|---|---|---|
| client | `01` hello | version (1) = 1, ticket |
| client | `02` ticket | a newer one for the same account and room |
| client | `03` offer | number (4), id (32), bytes of the description (4); `10` follows, also when it is refused meanwhile |
| client | `04` withdraw | number (4), id (32) |
| client | `05` need | number (4), id (32) |
| client | `06` ask | number (4), pieces (4 each); at most 64 may be on the way |
| client | `07` done | number (4): needs no more of it |
| client | `08` speed | the most bytes a second to send me (8); 0: no limit |
| client | `09` ping | up to 16 bytes; at least once a minute |
| client | `0a` forget | everything this account ever offered |
| both | `10` text | number (4), the next bytes of a description, at most 16384 |
| both | `11` piece | number (4), piece (4), place in it (4), at most 16384 bytes; one piece after the other, from its beginning |
| server | `81` welcome | seconds the ticket counts (4), bytes the account may still send and get today (8, 8) |
| server | `82` want | number (4), pieces (4 each): send these |
| server | `83` stored | number (4), pieces here (4), of how many (4) |
| server | `84` pack | number (4), bytes of the description (4); `10` follows |
| server | `85` refused | number (4; 0: the connection, which ends), why (1), seconds until another try can help (4; 0: none) |
| server | `86` pong | the bytes of the ping |

The client chooses the numbers, from 1, one for each offer or need of this connection; one that is in use ends it. A `need` for a pack that the room does
not have yet is no error: `84` comes when somebody offers it.

| Why | |
|---:|---|
| 1 | bad request |
| 2 | the ticket does not count, or no longer |
| 3 | the ticket does not allow it |
| 4 | too large |
| 5 | full |
| 6 | today's allowance is used up |
| 7 | blocked |
| 8 | the pack was taken back |
| 9 | what came does not have its hash |

```
description  "WSP1" | files (2) | each file: size (8), SHA-256 (32), length of the name (1), name | each piece: SHA-256 (32)
ticket       "WST1" | server (8) | issued (8) | expires (8) | account (8) | room (16) | flags (1): 1 offers, 2 hosts
             | bytes of a pack (8) | up today (8) | down today (8) | length (1), title | Ed25519 signature (64)
```

`server` is the beginning of the SHA-256 of the content server's key: a ticket for one server is nothing to another. The
signing key is made from the main server's account key (HKDF-SHA256, info `WarriorSpy content tickets v1`).

## Measured

Server and players on one machine that was busy with other work, a line made by the kernel (netem) between them, Linux's
usual TCP (Cubic; BBR was not there to try). The game is 60 packets of 200 bytes a second, answered at once; the numbers
are its time there and back in ms.

**32 guests fetch 300 MB while the host still sends it**, over a line of 1 Gbit/s that the game shares: all of them were
ready after 96 s, 99.9 MB/s together (the default of `total_down`). The server took a quarter of a processor core and 22
MB of memory.

| | half | 95 % | 99 % | most |
|---|---:|---:|---:|---:|
| the game alone | 10.0 | 10.1 | 10.1 | 10.3 |
| beside the 32 downloads | 10.4 | 11.2 | 11.6 | 24.8 |

**A player's own line**, with a queue of 0.2 s as routers have it:

| Line | | Used | half | 95 % |
|---|---|---:|---:|---:|
| 50 Mbit/s down, 10 up, 30 ms | the game alone | | 30 | 33 |
| | download, `gentle` | 81 % | 38 | 72 |
| | download, not gentle | 93 % | 199 | 233 |
| | upload, `gentle` | 88 % | 50 | 99 |
| | upload, not gentle | 94 % | 213 | 240 |
| 2 Mbit/s down, 1 up, 80 ms, 1 % lost | the game alone | | 83 | 83 |
| | download, `gentle` | 63 % | 85 | 93 |
| | download, not gentle | 71 % | 88 | 156 |
| | upload, `gentle` | 75 % | 102 | 144 |
| | upload, not gentle | 82 % | 251 | 316 |
| 30 Mbit/s, 40 ms, 2 % lost | download, `gentle` | 5 % | 40 | 40 |
| | download, not gentle | 6 % | 40 | 40 |

The last line shows what loss does to TCP: 8 MB took 39 s, 34 s when not gentle. Most Wi-Fi repairs its losses itself,
but on a line that really loses 2 % of all packets a map of 300 MB takes half an hour with Cubic.

**A line that is uneven by itself** (`tools/contentload.py TOOLS FOLDER uneven`): about 104 ms there and back, and on top of
it what a real line in Europe did without any load, 0 to 82 ms, played back; 20 MB, or 25 s of it. "Both" is a host and a
guest in one home at the same time, one up, one down. The middle of five runs or more; "not gentle" is one or two runs.

| Line | | not gentle, KB/s | half | 95 % | `gentle`, KB/s | half | 95 % |
|---|---|---:|---:|---:|---:|---:|---:|
| 20 Mbit/s (alone: 133, 184) | download | 1500 to 2100 | 160 | 322 | 1610 | 139 | 188 |
| | upload | 1800 | 146 | 328 | 1690 | 144 | 229 |
| | both | 1240 | 266 | 318 | 1210 | 150 | 258 |
| 5 Mbit/s (alone: 135, 183) | download | 545 | 301 | 356 | 493 | 146 | 193 |
| | upload | 540 | 300 | 356 | 499 | 156 | 228 |
| | both | 472 | 249 | 301 | 346 | 163 | 255 |
| 1 Mbit/s (alone: 135, 196) | download | 94 | 328 | 390 | 84 | 158 | 250 |
| | upload | 94 | 335 | 383 | 83 | 193 | 294 |
| | both | 73 | 290 | 340 | 73 | 188 | 283 |

So the game still notices a download on a slow line: at 1 Mbit/s a single packet of the download takes 12 ms. Where that
matters, a fixed limit (`Limits`) below the line's speed helps more than `gentle` can.

The server killed twice in the middle of 100 MB: 21 s instead of 19, and the file is the same. A disk that something else
fills meanwhile: the offer is refused as "full", what is here stays, and it goes on when there is room.

# The WarriorSpy protocol

Version 1. This is everything a client needs to use a WarriorSpy server: accounts, news, cross-save, leaderboards,
chat, friends, the game list, NAT negotiation and the relay. `crates/proto` implements the formats, `crates/client` is a small
client in Rust, and the last section has examples to test your own code with.

A client needs three things: the server's **address**, its **account key** (32 bytes, printed by
`warriorspy public-key`), and its title's **name** and **key** from the server's configuration. If the server's owner
has a second account key in reserve, the client accepts either one, so a lost or stolen key does not lock released
games out.

| Port | | Service |
|---|---|---|
| 29901 | TCP | [the account channel](#the-account-channel): accounts, news, cross-save, leaderboards, a title's own operations |
| 6667 | TCP | [chat](#chat): the lobby, staging rooms, [friends](#friends) |
| 28910 | TCP | [the game list](#the-game-list) |
| 27900 | UDP | [host reports](#host-reports) |
| 27901 | UDP | [NAT negotiation](#nat-negotiation) and [the relay](#the-relay) |

A title uses the parts it wants; no part needs all the others. Friends need chat, chat (for accounts) needs a ticket
from the account channel, the relay needs a finished negotiation.

Conventions: numbers in packets are big endian. "Text" is printable ASCII (0x20 to 0x7e) unless a section says
otherwise. `|` joins bytes. The game services are IPv4 only, because the original packets have room for nothing else.

The ports above are where a client starts. [Operation 10](#where-the-services-are) says if a service is somewhere else.

## What stays the same

Released games cannot be changed, so version 1 stays as it is:

- An operation, a field, a status or a line in this document never changes its meaning.
- A request has exactly the fields listed, in one of the listed forms. A new field comes with a new form (another
  number of fields) or a new operation; the old form keeps working.
- Replies may grow: **ignore fields after the ones you know, status numbers you do not know (treat them as a
  refusal), and chat lines you do not know.**
- UDP packets may grow, in both directions: **take a packet that is longer than this document says for the one you
  know and ignore what follows.** In a client's packets, more may follow the zero byte after the title, up to 256
  bytes in all, and the server ignores flags it does not know. Only [relay frames](#frames) are exact: their length is
  the content's.
- Another handshake would start with other bytes than `WSA1`.

A server says no to old *games* with the [version check](#versions), not by changing the protocol.

## The account channel

TCP 29901. An encrypted connection that carries **one request**. Passwords and tickets travel nowhere else.

### Handshake

```
client:  "WSA1" | e                       36 bytes; e: a new X25519 public key for each connection
server:  S | E | tag                      80 bytes; S: the account key, E: a new X25519 key, tag: 16 bytes
```

Both sides compute

```
th   = SHA-256("WSA1" | e | S | E)
ikm  = X25519(E, e) | X25519(S, e)        the client: X25519(secret of e, E) | X25519(secret of e, S)
keys = HKDF-SHA256(ikm, salt = th, info = "WarriorSpy account v1", 64 bytes)
```

The first 32 bytes of `keys` seal what the client sends, the last 32 what the server sends.

The client then **must** check, before it sends anything:

1. `S` is the account key it knows. If not, it is another server: stop.
2. `tag` opens as an empty ChaCha20-Poly1305 message with the server's key, nonce 0 and `th` as associated data. If
   not, the server does not own `S`: stop.

### Records

```
length (2) | ChaCha20-Poly1305 ciphertext with its 16-byte tag, no associated data
```

`length` counts the ciphertext and the tag. The nonce is four zero bytes and a 64-bit counter. The client's records
count from **0**, the server's from **1** (0 was the tag).

A request has at most 496 bytes of plaintext. The server waits 30 seconds for it, and the connection may last 15
minutes in all.

### Requests and replies

```
request:  operation (1) | fields
reply:    status (1)    | fields
field:    length (1)    | that many bytes
```

The first field of every request is the title's name. After the reply the server closes the connection.

| Status | | |
|---|---|---|
| 0 | OK | |
| 1 | bad request | also names and passwords that are none, and damaged uploads |
| 2 | denied | unknown name, wrong password, or a device key that ended |
| 3 | taken | the name exists, looks like an existing one, or is none that a player may choose |
| 4 | limited | too many attempts; try again later |
| 5 | full | no room for more accounts or saves, or the server cannot store anything now |
| 6 | disabled | the server does not know the title, or the title does not use the service |
| 7 | too large | the save is over the limit |
| 8 | empty | there is no save, or no such player to see |
| 9 | suspended | an administrator disabled the account |
| 10 | update required | fields: newest version (may be empty), oldest version allowed |
| 11 | implausible | a leaderboard result that no game can have: do not send it again |
| 12 | not counted | a leaderboard result that does not count at present: keep it and try again days later |
| 13 | changed | another save is there than the one that was to be replaced; its fields follow |

If a limit on connections or handshakes was hit, the server closes the connection without an answer.

| Operation | Fields after the title | Fields of an OK reply |
|---|---|---|
| 1 create | name, password | account number |
| | name, password, version, platform | account number, newest version |
| 2 sign in | name, password | account number, name, ticket (32 bytes) |
| | name, password, version, platform | account number, name, ticket, newest version |
| 3 to 6 | | [cross-save](#cross-save) |
| 7 news | | see [News](#news) |
| | version | |
| | version, platform | |
| 8 sign in and get a key | name, password, version, platform, device | account number, name, ticket, device key (32 bytes), newest version |
| 9 give a key back | device key | |
| 10 where | version | see [Where the services are](#where-the-services-are) |
| 11 and 12 | | [leaderboards](#leaderboards) |
| 13 to 18 | | [what players do](#what-players-do) |
| 19 | | [a ticket for the content server](#a-ticket-for-the-content-server) |
| 20 | | [cross-save](#several-titles-descriptions-and-no-blind-overwriting) |
| 21 and 22 | | [score boards](#score-boards) |
| 23 | | [changing the account](#changing-the-account) |
| 128 to 255 | the title's own | the title's own |

- A **name** has 1 to 30 characters: letters, digits and ``_[]`^{}|-``. It is shown as it was typed when it was chosen;
  case does not matter when names are compared, so no two accounts differ in case only.
- A **new name** (operation 1, and a change on the website) has 3 to 16 letters and digits and starts with a letter,
  and not with a title's guest prefix. It must also not look like another player's: l, I and 1 count as one letter
  here, and O and 0. Anything else gets status 3. Tell the player the rule before you send the name. Names from before
  the rule keep working.
- A **password** has 1 to 30 characters, and capitals and small letters are different. Send it as the player typed it.
  Older accounts have passwords in capitals only, which are right in any case until the player changes the password.
- A game whose keyboard has no small letters cannot sign in to an account with some in its password. The server's
  configuration says from which version on a title can type them; an older version gets status 10 for such an account,
  with that version as the oldest allowed (status 6 if it sends no version).
- Account numbers are decimal text.
- The name in the reply is spelled as the account has it. Use that one from then on.
- A player can change the name on the website. For some time (90 days, unless the server is set up differently) nobody
  else can take the former name, and signing in with it works: the reply has the new one. A chat connection that is open
  during the change keeps its name until it ends; friends lists and invites use the name a friend is connected with.
  Ids never change.
- The **ticket** signs in to [chat](#chat) once, within 60 seconds.
- **Never store the password.** To stay signed in, send operation 8 and store the [device key](#device-keys).
- `newest version` is empty unless a newer release of the game exists.

### Device keys

A device key is 32 random bytes that stand for the password on one device. `device` is a name for the player's list on
the website, text of at most 32 characters, for example `Linux PC`; do not send names of people or machines.

**Signing in with it:** wherever a request has a name and a password (operations 2 to 6, 11 to 22 and those of a title's module),
send an **empty name** and the **32 bytes of the key** as the password. The reply to 2 has the account's present name.

- The server keeps only the key's hash. Store the key like a password: readable for the player only, not in logs, not
  in backups or files that people share.
- Status 2 means that the key ended: ask for the password again. Keys end when the player gives them back (operation
  9), signs the device out on the website, or changes the password; when an administrator signs the account out or
  disables it; after 180 days without use; and when the account has more than 10. Each use renews a key. A new name
  does not touch it.
- Any other status, or no answer, says nothing about the key: keep it and try again later, with growing pauses.
- Operation 9 answers OK whether or not the key was still good. The chat connections that rest on the key end.
- One key serves all titles that share their accounts.
- A server without device keys answers status 1 to operation 8, one that cannot store the key now status 5: use operation
  2 with the password then, and go on without a key.

### Changing the account

Operation 23, fields after the title: name, password, what, value. The password must be there; a device key is not
enough here.

| what | value | |
|---|---|---|
| `password` | the new one | OK: every device key and website session has ended, so sign in again with the new password |
| `name` | the new one | OK and the name; status 3: taken, or no name that a player may choose; status 4 with one field: the Unix time from which on the name may change again (30 days after the last change; capitals and small letters of the own name may change at any time) |
| `signout` | empty | OK: every device key and website session has ended |
| `delete` | empty | OK: the account and all that the server had of it are gone, for every title that shares it. Status 1 for an administrator's account |

Ask the player twice before `delete`. Nobody else can take the name for 90 days. Players find all of this, and a copy of
what the server stores about them, on the website, too.

### Versions

A game that sends its version (`1.4.2`, up to four numbers, at most 32 characters; a suffix such as `-dev` or
`+1a2b3c4d` is ignored, but the log shows it) and platform (text for the server's log, at most 32 characters) takes part in the version check:

- older than the server's minimum for the title: status 10 with the versions, so the game can say so;
- older than the newest release: OK, with that release in the last field, so the game can mention it.

A title may want its newest release only. Then a new release becomes the minimum some time after it came out (usually an
hour); the [news](#news) say how long that is. Whoever is signed in by then stays so: the chat connection, the rooms
and games it is in and everything between their players go on. It comes into no other staging room
([465](#rooms)), and its games leave the list. An administrator may let older versions play again, or the release may
be taken back: always go by the last answer.

A game that sends none counts as version 0 and, when there is a minimum, gets status 6. New clients should always
send it.

### News

A short line for the menus: at most 200 characters, UTF-8, on one line. The reply is not made of fields to its end:

```
without a version:  0 | the text
with a version:     0 | field: seconds until the server restarts, or empty | the text
with a platform:    0 | field: WORD=VALUE, separated by spaces, or empty | the text
```

| Word | |
|---|---|
| `restart` | seconds until the server restarts |
| `newest` | a newer release than the game's |
| `update` | seconds until the game is refused for its version; 0: it is. Without this word the game may go on as it is |

Skip words you do not know. A server from before this form answers status 1: ask again without the platform. For a game
that asks in the second form, the sentence about the newer release stands at the start of the text, in English.

An empty text means that there is nothing to show. While players are online, the server announces its own updates
this way; 0 seconds means any moment now. Asking once a minute while a menu is open is enough.

### Where the services are

Operation 10 asks where the services are, so that one of them can move without a new release of the games. The OK
reply has one field for each service that is not where the title's games know it to be; mostly there is none.

```
SERVICE HOST PORT                          words separated by single spaces; ignore words after the ones you know
account HOST PORT key=HEX                  the account channel, if it has another account key there
```

SERVICE is `account`, `chat`, `list`, `reports`, `nat` (negotiation and relay), `website` or `content`; ignore others.

- Ask once in each run of the game, before the first use of another service. **No answer, or any status but 0, means
  the address and the ports you know.** Then ask again some minutes later, not at each step.
- The answer comes over the account channel, so it is from the holder of the account key. All the same, **go only to
  the server's own host or to names under it** (for `play.example.org`: itself and `*.play.example.org`), and treat a
  field with another host as if it were not there. An intruder on the server can then not send players elsewhere. A
  move to a wholly different domain therefore needs an update of the games.
- Keep the answer in memory only.

### A title's own operations

A title's module on the server may define operations from 128. The fields after the title, or after title, name and
password where the operation needs a sign-in, are described with the module.

## Cross-save

On the account channel: each account has one save for each title. The save is one block of bytes. The server does not
look inside; it checks the size and the SHA-256.

| Operation | Fields after title, name, password | |
|---|---|---|
| 3 info | | reply: OK, `1`, and the save's fields; or OK, `0` |
| 4 upload | size, sha256, platform, version, profile, saved | see below |
| 5 download | | reply: OK and the save's fields, then the bytes; or status 8 |
| 6 delete | | reply: OK, or status 8 |

The save's fields, in this order:

| | |
|---|---|
| size | bytes, decimal |
| sha256 | of all the bytes, 32 bytes binary |
| uploaded | the server's time of the upload, Unix seconds, decimal (only in replies) |
| platform | text, at most 32 characters |
| version | the game's, text, at most 32 characters |
| profile | the player's name for it, 1 to 15 bytes, Latin-1 |
| saved | the time the game gives the save, Unix seconds, decimal |

**Upload.** The server answers the request with a status. After OK the client sends the bytes in records of at most
60000 bytes each. When all have arrived and the SHA-256 is right, the server stores the save, replacing the old one,
and answers OK with the save's fields; otherwise it answers 1 and keeps the old save. A broken connection also leaves
the old save as it was. To avoid replacing a newer save from another device, ask for the info first.

**Download.** After the reply come records of at most 60000 bytes until `size` bytes are complete. Check the SHA-256
before you use them.

Defaults: 16 MiB for a save (status 7 above it), 20 requests an hour for an account (status 4), two transfers of one
account at the same time. A title can have other numbers.

### Several titles, descriptions, and no blind overwriting

| Operation | Fields after title, name, password | |
|---|---|---|
| 4 upload | size, sha256, platform, version, profile, saved, described, replaces | see below |
| 20 saves | titles | reply: OK, then of each save there is: title, the save's fields, number of description fields, those fields |

A game may **describe** its save in up to 5120 bytes of its own, for example for a list of saves: `described` is their
number, decimal. After the OK they come first, in one record of their own (none for 0), then the save as above. The
server does not look inside. Reading, put the description's fields together: each has up to 255 bytes.

`replaces` says which save the player saw: its SHA-256, 32 bytes; empty for "there was none"; `*` for any. If another
one is there, the server answers **status 13** and stores nothing: at once, or at the end when it came during the upload.
Its fields: `1`, the save's fields, the number of description fields, those fields; or only `0` when there is none (any
more). Let the player choose, and send the upload again with the new SHA-256.

`titles` of operation 20 are names with single spaces between them, at most ten; empty for every title that shares the
accounts. The reply has at most ten saves. Titles without a save, or that the server does not know, are left out. It does
not count as one of the requests an hour.

A server from before these forms answers status 1.

## Leaderboards

On the account channel, for titles whose configuration describes boards. A game hands in what **one game** brought; the
server adds up, rates and ranks. Boards are numbered. How many **columns** and **counters** a result has, what they
mean and the rule of the rating are between the title's games and its configuration; the server's code knows neither.

| Operation | Fields after title, name, password | Fields of an OK reply |
|---|---|---|
| 11 hand in a result | version, platform, id, board, columns, counters, seconds, content, session, witness | counted, rank, players |
| 12 read a board | version, board, view, at, count | players, fields in a line, then the lines |

**Numbers** are decimal text without a sign, except the rating, which may be negative. `columns` and `counters` are lists
of such numbers with single spaces between them, in the order of the configuration. Missing ones at the end are 0.

**Handing in**

| | |
|---|---|
| version, platform | text, at most 32 characters, as at the sign-in |
| id | 16 bytes, made once for each result. A second result of this account with the same id does not count |
| seconds | how long the game lasted |
| content | which maps or data were played, as the title names them; text, at most 32 characters, may be empty |
| session | 16 bytes, the same on every machine that played this game and another one for every game, also for the next one with the same players; or empty |
| witness | what this machine saw of the *other* players of the session: 16 bytes for each, the account number (8) and the digest of that player's result (8); or empty |

- **Keep a result until the server answers 0 or 11**, then forget it. Every other status, and no answer, means: try again
  later, with growing pauses. The id sees to it that a result counts once, however often it arrives and also when only the
  answer got lost: `counted` is `1` the first time and `0` afterwards.
- **Status 12** means that the server's configuration does not list this board or content, perhaps because the game is
  newer. Keep the result for 30 days, and offer it again only now and then, for example once after each sign-in; other
  results of the same board and content would be answered the same.
- A server without leaderboards answers status 1 to these operations, one whose title has none status 6. Keep the results.
- An id can also be made from something that shall count once, for example from a saved game: whoever loads it twice hands
  in the same id.
- An account has one result of a `session`: another one with the same session does not count either (`counted` 0),
  whatever its id. So a rematch or the next mission needs a new session. Whoever makes it from something that all machines
  share must include what changes with every start, not only the room.
- The digest is the first 8 bytes of SHA-256 over session, board, columns and counters, each with its length (1 byte)
  in front and exactly as that player hands them in. The server compares it with what the player did hand in. When two
  machines disagree, an administrator sees it; the results count all the same.
- `rank` is the account's place on the board, from 1.

**Reading**

| view | at | Lines |
|---|---|---|
| `rank` | a rank, or empty for 1 | from that rank on |
| `bottom` | empty | the last ones |
| `around` | an account number, or empty for the own | with that player in the middle, as far as there are others; none without a rank |
| `friends` | the first one to send, or empty for 1 | the account and its friends who are on the board |
| `player` | an account number, or empty for the own | that one |

`count` is 1 to 100. The lines come best first. `players` is how many the board has, with `friends` how many of them.
`fields in a line` is 7 today: rank, account number, name, games, rating, columns, counters. **Skip fields of a line after
the ones you know**; another number of them says how far. Ranks are among all players, in every view. Of two with the same
rating the one who had it first is ahead, so no two share a rank. The names are the accounts' present ones.

Defaults: 60 results an hour for an account, two requests to read a second and twenty at once (status 4).

## Score boards

For titles whose configuration names some. A board has a **name** (letters, digits and `_-.%`, at most 32) and keeps one
number for each player, the best: the greatest, or for times the least. What the number means is the game's business.

| Operation | Fields after title, name, password | Fields of an OK reply |
|---|---|---|
| 21 hand in a score | version, platform, board, value | better (`1`, or `0`: the old one stays), best, rank, players |
| 22 read scores | version, board, view, at, count | players, fields in a line, then the lines |

- `value` is decimal text without a sign. **Keep the best score that is not handed in yet, and offer it again until the
  server answers 0 or 11.** Handing in the same one twice changes nothing. Status 11: no game can have this number; 12:
  the server has no such board, perhaps not yet.
- `rank` is from 1. It is empty when the account is not shown.
- `view`, `at` and `count` are those of the [leaderboards](#leaderboards). Of two with the same number the one who had it
  first is ahead.
- `fields in a line` is 7 today: rank, account number, name, value, version, platform, time (Unix seconds). Skip fields
  after the ones you know.
- **Without an account:** with an empty name and an empty password operation 22 shows `rank`, `bottom`, and `around` and
  `player` of a given account; the others get status 1.

The limits are those of the leaderboards: 60 an hour handed in, two requests to read a second. A title can have another
number for the first.

## What players do

Presence, play time, achievements, and what friends play. The fields after title, name and password (or no name and a
device key):

| Operation | Fields | Reply after OK |
|---|---|---|
| 13 playing | state, mode, place | seconds until the next report |
| 14 achievements | none to read; or records, and if wanted their parts | records |
| 15 player | account number, or empty for the own | a card, then records |
| 16 friends | the first one to send, from 0 | how many friends there are, then up to 16 cards |
| 17 privacy | none to ask; or `friends`, `everybody`, `nobody` | what counts now |
| 18 avatar | none to ask; or a number from 1 to 255 | the own number, then those of the friends list |

Two requests a second and twenty at once for an account (status 4). `crates/client/c/warriorspy.h` makes these requests
and reads the answers in C and C++, `crates/client/src/activity.rs` in Rust.

**Playing.** Only with a device key. The state is 0 when the game ends, 1 in its menus, 2 in a lobby, 3 in a match, also in
one without the network. Mode and place are words of the game, at most 32 letters, digits, `_` and `-`, or empty; the
title's module knows their names for people. A game sends one at every change and otherwise as often as the reply says (60
seconds). After 150 seconds without one the player is gone.

- Between two reports the player has played: the server measures that time by its own clock and never takes one from
  the game. A longer silence does not count. Several machines of one account, or a chat connection beside the reports,
  are one time.
- A game that sends nothing is there as long as its chat connection is, with the state and mission of `PRESENCE`.
- Who appears offline there (`PRESENCE`, the last number 0) does so in everything here.
- After status 2 the key does not count any more: ask no more until the player signs in again.

**Achievements.** A record has 13 bytes in network order: the number, the time it was earned (8 bytes, Unix seconds, 0
until then), the progress (4 bytes). A field holds up to 19. Merging loses nothing: the earliest time and the greatest
progress count. One wrong record, and nothing is changed. A time from more than a day ahead becomes the present one. The
parts are the sets of bits of all achievements that have some, one after the other; they are united. The server believes
the game: whoever changes theirs can claim what they like, so nothing but show may depend on it.

**A card** has 11 fields: account number, name, state (`offline`, `menus`, `lobby`, `match`, or `hidden`: the player shows
nothing, and the other fields are empty), title that is played now, its label, mode, place, seconds since it began, and of
the asking title the seconds played, when last (Unix time) and how many achievements are earned. Friends who play come
first, then by name.

Status 8 is the answer for a number that nobody has and for a player who does not show it.

**Avatars.** A title whose module says so (`avatars`; the others answer status 6) keeps one number for each account: which
of the game's pictures the player chose. The server has no pictures and does not know which numbers do: a game shows its
picture 1 for a number it does not know. A field that is no number from 1 to 255 sets 1 and is no error. After the own
number come fields of up to 28 records of 9 bytes: account (8 bytes, network order) and number, for the friends and for
who asks to become one, but only where it is not 1. The same number stands in the [friends list](#friends). Only games of
the same title get it; the website never shows it.

## A ticket for the content server

The content server passes maps, mods and models between the players of a room ([CONTENT.md](CONTENT.md)). It knows no
accounts: whoever comes there shows a ticket from this one.

| Operation | Fields after the title | Reply after OK |
|---|---|---|
| 19 ticket | name and password, or no name and a device key; room | host, port, key (32 bytes), ticket (up to 255 bytes), seconds it counts |

- ROOM is a staging room, `#GSP!TITLE!NAME` or only `NAME`, that the account is in **now** with its chat connection.
- Status 6: the title has no content server; do not ask again. Status 8: the account is not in that room, or not any
  more. A server before 1.3.0 answers with status 1, as to every operation it does not know: that is no error either.
- The ticket is for this account and this room only. What it allows (offering packs, or only getting them) is up to
  the title: `content` in ARCHITECTURE.md. Ask for a new one after half of
  the seconds that the content server's welcome names: its clock decides.
- The host's name comes from the holder of the account key and its key comes with it, so it may be under another domain
  than this server. A game that wants to be strict names the domains it goes to.

## Chat

TCP 6667. GameSpy's Peer protocol: an IRC dialect behind a cipher. The cipher hides nothing (its key is in every
game), which is why passwords never cross this connection. Lines end with CR LF, are UTF-8 and have at most 4096
bytes. The server's lines start with `:s NUMBER`, a player's with `:NAME!u@local COMMAND`.

### Signing in

```
> CRYPT des 1 TITLE
< :s 705 * A B
```

These two lines are plain. From here on both directions are encrypted with [the chat cipher](#the-chat-cipher), the
client's with `A` as the challenge, the server's with `B`.

```
> USRIP                                    optional
< :s 302 * :u@ADDRESS                      the client's public address
> LOGIN 1 * TICKET :NAME@TITLE             the ticket from the account channel, 64 lower-case hexadecimal digits;
                                           NAME as its reply spelled it
< :s 707 * ID ID                           signed in as account ID
< :s 464 * :Login failed                   and the connection closes
> NICK NAME
< :s 001 NAME :Welcome
< :s 005 NAME PARTY=PLACES :Supported      after it, to a signed-in player of a title with parties
< :s 433 * :Nickname in use                and the connection closes
< :s 465 * NEWEST OLDEST :Update required  to a guest: the newest version and the oldest allowed; the connection closes
< :s 434 * :Signed in again on this device sent to an older connection with the same device key when a new one takes its
                                           name; then it closes. Do not sign in again by yourself after this line
```

Where a title allows guests, a client may skip `LOGIN` and take a name made of the title's guest prefix and 1 to 10
digits. It sends its version before `NICK`, for the [version check](#versions): `VERSION 1.4.2`, a line without an
answer. A guest that sends none counts as version 0. The character before the name in `:NAME@TITLE` is skipped, whatever it is.

Before `NICK` is answered the connection may be silent for 60 seconds, afterwards for 600. Any line counts: a client
that only listens can send `PING`, which has no answer. A connection whose computer does not answer at all, not even
its TCP, ends after two minutes.

### Rooms

A title has a lobby, `#GSP!TITLE`, and staging rooms, `#GSP!TITLE!ROOM`. ROOM is 1 to 32 letters, digits or
underscores unless the title's module has a rule of its own. A room begins with its first member and ends with the
last. In a staging room the member who has been there longest is the **host**; when the host leaves, the next one is.

```
> JOIN ROOM [PASSWORD]
< :NAME!u@local JOIN :ROOM                 to everyone in the room, the new member too; then, to the new member:
< :s 353 NAME = ROOM :@FIRST SECOND ...    the members, the host first (the lobby: the 64 newest at most)
< :s 702 NAME ROOM MEMBER BCAST :\b_flags\FLAGS        for each member with flags
< :s 366 NAME ROOM :End
< :s 471 NAME ROOM :Room full              instead: no place, or too many rooms
< :s 475 NAME ROOM :Incorrect room password
< :s 465 NAME NEWEST OLDEST :Update required           the game's version is too old by now; the connection stays
```

The password of the member who opens a staging room becomes the room's. It has at most 30 characters and no spaces.

| Line | Who | |
|---|---|---|
| `PRIVMSG ROOM :TEXT` | members | the others get `:NAME!u@local PRIVMSG ROOM :TEXT`; at most 400 characters |
| `SETCKEY ROOM NAME :\b_flags\FLAGS` | about oneself | everyone in the staging room gets the 702 line; FLAGS is `s`, then `r` when ready, then `v` in VR; the server adds the host's `h` |
| `MODE ROOM +k PASSWORD`, `MODE ROOM -k PASSWORD` | the host | sets or removes the password |
| `KICK ROOM NAME` | the host | everyone gets `:HOST!u@local KICK ROOM NAME :Removed`, the removed player too |
| `PART ROOM` | members | everyone gets `:NAME!u@local PART ROOM`, the leaving player too |
| `QUIT` | | the server closes the connection |

Lines the server does not know, and requests one may not make, have no answer. Malformed ones end the connection, and
so do more than 20 lines a second for long, or not reading what the server sends.

**Parties.** A title whose module says so (`parties`) has rooms where friends wait together before, during and after a
game: the staging rooms whose ROOM begins with `party_`. A client stays in its party while it is in a game's room; every
line names the room that it is about. `005` says that the server knows parties: an older one makes an ordinary room of such
a name, so a client opens none without that line. A party is a staging room like the others, but

- it has 16 places at most, a player is in one party at a time (`471` for a second one), and guests are in none;
- the one who opens it comes in, then only who has an [invite](#friends), and who was in it before and was not removed:
  after a lost connection a plain `JOIN` is enough. Everyone else gets `:s 475 NAME ROOM :By invitation only`. There is
  no password;
- it is no game: it makes nobody a host, and friends see ACTIVITY 4, not that one can be joined.

What the members say to each other is the game's own matter. The server writes the sender's name in front of every line
and tells all members of comings and goings in the same order, so everyone knows whether a word came from the host.

## Friends

On the chat connection, for signed-in players of titles that use the service. Titles that share their accounts share
the friends list.

```
> FRIENDS                                  send me the list
< :s 820 NAME ID FRIEND FLAGS ACTIVITY CRC for each entry
< :s 821 NAME :End
```

The server sends the whole list again whenever something in it changes; there is no need to ask again. When friends
come and go in quick succession it waits up to half a second and sends one list for all of it.

| Flag | |
|---|---|
| 0x00000001 | online |
| 0x00000002 | in a mission |
| 0x00000008 | has voice chat |
| 0x00000010 | can be joined: in a public staging room with a free place, or one invited you |
| 0x04000000 | you invited this friend |
| 0x08000000 | this friend invited you |
| 0x10000000, 0x20000000 | the friend accepted, declined your invite |
| 0x40000000 | your request, not answered yet |
| 0x80000000 | a request to you |

FLAGS and CRC are decimal, unsigned 32 bits. ACTIVITY: 0 the menus, 1 the lobby, 2 a staging room, 3 a mission, 4 a party and no
other staging room. CRC is
what the friend's game told with `PRESENCE`, for example to name the mission. A friend who plays another title is
online and no more.

In a title with [avatars](#what-players-do) one more word follows the CRC, the friend's number from 1 to 255; it is 1 for
somebody who has not answered your request. Other titles get the line as above.

| Line | |
|---|---|
| `FRIEND ADD NAME` | a request; when the other one has already asked, you are friends at once |
| `FRIEND ACCEPT ID`, `FRIEND REJECT ID` | a received request |
| `FRIEND BLOCK ID` | ends the friendship or rejects the request, and refuses this player's requests and invites from now on |
| `FRIEND REMOVE ID` | ends the friendship or withdraws a request |
| `INVITE ID [ROOM]`, `UNINVITE ID` | a friend into a staging room you are in; without ROOM the game's, or else the party. A new invite takes the place of the one before |
| `ANSWER ID 1`, `ANSWER ID 0` | accepts or declines a friend's invite |
| `PRESENCE MISSION CRC VOICE VISIBLE` | what friends see of you; 0 or 1 except the CRC. VISIBLE 0: you look offline |

Each of them but `PRESENCE` is answered after the list has changed:

```
< :s 822 NAME COMMAND STATUS ID            COMMAND: ADD, ACCEPT, ..., INVITE, UNINVITE, ANSWER
```

STATUS: 0 done, 1 not possible (no such player, request or invite), 2 refused, 3 a list is full, 4 too fast (one a
second, ten at once). ID is the other player's account, or 0.

An accepted invite also gives the way into the room:

```
< :s 823 NAME ID HOST ~TOKEN
> JOIN ROOM ~TOKEN
```

ROOM is the room where HOST is, as the title's game list or its own rules name it. The token also opens a private
room. `:s 475 NAME ROOM :Invite expired` answers one that is too old (10 minutes) or whose room is gone. An invite also
ends when the one who sent it leaves that room, and when the host removes the invited player from it.

In a title with parties, ROOM follows as one more word, `:s 823 NAME ID HOST ~TOKEN ROOM`: no list has a party's name.

## Host reports

UDP 27900, GameSpy's QR2. A player who hosts a game reports it and keeps it alive from the socket that the game will
use. `I` is the host's instance key: four random bytes, the same for as long as the game is listed.

```
> 09 | 0 0 0 0 | TITLE | 0                is the service there?
< fe fd 09 0 0 0 | 0                      yes (1: it does not know the title)

> 03 | I | KEY 0 VALUE 0 KEY 0 VALUE 0 ... | 0
< fe fd 01 | I | CHALLENGE | 0
> 01 | I | RESPONSE | 0                   see "The report's response"
< fe fd 0a | I                            listed

> 08 | I                                  keep alive: no answer
< fe fd 06 | I | NUMBER (4) | MESSAGE     a player wants to join, see "The game list"
> 07 | I | NUMBER                         always the answer to it
```

- Keys and values are text of at most 255 bytes; at most 39 pairs. The whole packet has at most 2048 bytes.
- `gamename` must be the title. `localip0` and `localport` are the host's own address, for players behind the same
  router. `maxplayers` may decide whether the game is listed. Everything else is up to the title.
- `statechanged` = `2` takes the game off the list at once, with no challenge.
- A listing ends 90 seconds after the last report or keep-alive. A report again, with the same instance key, replaces
  the values after another challenge. If the host's router gives it another port, the new report replaces the old
  listing.
- **Answer every challenge at once, whenever it comes**, also after `0a`: with a few more of them, which bring no other
  `0a`, the server measures how far away the host is. A host that is busy for a while (loading a level) may answer late;
  the server asks again.
- **Any of these packets can be lost.** Repeat a report after about two seconds, then with growing pauses, until `0a`
  comes; a later report, for example with another number of players, just the same. The server repeats a challenge (as
  long as it has not sent more than it got) and a `06` (four times in ten seconds, until `07`). A repetition is the same
  packet, byte for byte: answer it again, and do nothing else about a MESSAGE that you know. There is no answer to
  `statechanged` = `2`: send it twice.
- `hidden` = `1`: a game that is joined by a code or an invitation. It is in the list's answer as every other, and the
  game decides what it shows; the website only counts it as a private game.
- Keys that begin with `ws_` are the server's own. What a host reports there is not shown. One has a meaning:
  `ws_ping` = `off` keeps the host's distance out of the list.

## The game list

TCP 28910. The answer to a request is encrypted; the request is not.

```
> length (2) | 0 1 3 | 0 0 0 0 | TITLE 0 TITLE 0 | SEED (8) | FILTER 0 | \KEY\KEY... 0 | OPTIONS (4)
```

`length` counts itself, 19 to 1024. SEED is eight random bytes. The server ignores FILTER and OPTIONS. At most 32
keys.

```
< ec | fe | SALT (20) | the list, encrypted with SEED, the title's key and SALT
```

(The second byte is 0xea XOR the salt's length.) The list, once decrypted with
[the list cipher](#the-list-cipher):

```
the client's public address (4) | port (2, no meaning)
number of keys (1) | for each: 0 | KEY 0 | 0
for each game:
    50 | address (4) | port (2)                                  or, behind a router with a known own address:
    72 | address (4) | port (2) | own address (4) | own port (2)
    for each key: ff | VALUE 0
0 | ff ff ff ff
```

A key that the host did not report has an empty value. The server fills these keys itself:

| Key | Value |
|---|---|
| `ws_ping` | the round trip between the host and this server in milliseconds, a decimal number, rounded up. Empty: not measured (yet), or the host does not want it known. Take the text up to the first space; more may follow |
| `ws_region` | the region that the server's configuration names for the title's directory and relay; may be empty |

A server that does not know a `ws_` key leaves it empty, like any key it does not know.

**Joining.** The connection stays open for 300 seconds after the answer or the last message. To join a game, the
player makes up a cookie (four random bytes) and sends, on the same connection:

```
> 00 13 02 | the game's address (4) | port (2) | fd fc 1e 66 6a b2 | COOKIE (4)
```

The server passes the last ten bytes to the host as MESSAGE of a `06` packet. Now both know the cookie and start the
negotiation. At most two such messages a second. If the negotiation gives no partner after some seconds, send the same
message once more, later perhaps twice: the host knows it by its cookie.

### How good a connection will be

A list can say this before anybody joins, and without a packet between the two players:

- **H**, the host's way to the server: `ws_ping`.
- **P**, the player's own: the time from a `09` to its answer on UDP 27900 ([host reports](#host-reports)). Ask about
  five times, one after the other, and take the shortest. The answer does not say which question it belongs to: after a
  question without an answer, go on with a new socket. Once in a few minutes is enough, not once for each list.

The round trip between the two players then is

```
at most    P + H                      over the relay, which is where the server is, exactly this
at least   |P - H| - 20, or 0         20 ms: hosts that look for packets only now and then seem farther away
```

A direct way is almost always shorter than the way by the server, but nobody knows by how much. So give the title's
words limits (for example up to 80 ms, up to 200, up to 300, beyond) and show no more than both numbers allow:

| Both numbers | Show |
|---|---|
| have the same word | that word |
| have different words, and the longer way still has a limit | the longer way's word, marked as "or better" |
| have different words, and the longer way is beyond the last limit | "unknown" |
| one of them is missing | "unknown" |

`warriorspy_proto::way` does this. Two players with the same public address are in one house: no calculation is needed.
Once they are connected, measure the real way, and judge it by the same limits.

**With a ping of the host's router.** The list has the host's public address, and many routers answer an ordinary ping
(ICMP echo). That is the direct way but for the last meters in the host's home, so it narrows the two numbers down. It
is not certain: many routers stay silent, and the game itself may need the relay. Therefore: show its word plainly only
if the longer way has the same one, otherwise as "probably"; ignore it if it lies outside the two numbers by more than
20 ms; and keep the calculation above for hosts that do not answer. It has a price that the server's numbers do not
have: the host's router sees the address of everybody who looks at the list, not only of those who join. Ping only
addresses from the list, only the games on the screen, a few at a time, each a few times, and keep the result for some
minutes.

## NAT negotiation

UDP 27901, GameSpy's NAT negotiation. Every packet begins with `fd fc 1e 66 6a b2 | 02 | KIND`. SIDE is 0 for the
player who joins (the guest) and 1 for the host.

Each player uses two sockets: the **game** socket, which the game will play on, and a second one, for the **control**
packets. It sends three INITs and repeats them, for example every half second and after some seconds less often: N = 0
and 2 until they are acknowledged, **N = 1 until CONNECT comes**.

```
> 00 | COOKIE | N | SIDE | 1 | own address (4) | own port (2) | TITLE 0
```

N = 0 from the game socket, N = 1 and 2 from the control socket. The own address and port are those of the *game*
socket in the player's network, and count for N = 2; the others send port 0.

```
< 01 | COOKIE | N | SIDE | 1 | own address (4) | own port (2)              as the INIT said them
```

N = 1 has CONNECT for an answer. It is acknowledged only when the partner is not there after twelve seconds.

When the server has all six INITs it sends each player, to the control socket, where the other one can be reached, and
again to whoever repeats N = 1:

```
< 05 | COOKIE | address (4) | port (2) | 0 0
```

Then both send small packets from the game socket to that address until they hear each other. Accept the partner from
another port than announced if its packet carries the cookie: some routers change it. What these packets look like is
between the two games; the server never sees them.

- Two players with the same public address get each other's own (private) address, if known.
- A host whose router opened a port for it (UPnP, NAT-PMP) can say so before its first INIT; the partner is then sent
  to that port:

  ```
  > 43 | COOKIE | SIDE | 0 | public port (2) | TITLE 0
  ```

A negotiation is forgotten after 120 seconds.

## The relay

When the players do not hear each other within some seconds, the server passes their packets on. What it passes on is
sealed between the players: the server cannot read or change it.

### Asking for it

From the game socket, every half second until READY comes:

```
> 40 | COOKIE | SIDE | FLAGS | X25519 public key (32) | TITLE 0
< 42 | COOKIE | SIDE                       to the player who has not asked: the partner wants the relay, ask too
< 41 | COOKIE | SIDE | TOKEN (8) | MACKEY (32) | the partner's X25519 key (32)
```

FLAGS is 0: no flag has a meaning yet. READY (41) has 85 bytes today and may get more. The key is new for each
negotiation, and the same in each repetition. The negotiation must be finished (all six INITs
have arrived) and the request must come from the public address that sent that side's INITs. The game should give up
after about ten seconds: when the server has no place for another session there is no answer.

### Frames

```
44 | TOKEN (8) | SIDE of the sender | COUNTER (8) | ciphertext | tag (16) | MAC (16)
```

With the eight bytes in front that is a header of 25 bytes. The ciphertext has 0 to 1400 bytes: **games must keep
their packets at 1400 bytes or less.**

- The players' keys: `HKDF-SHA256(X25519(mine, the partner's), salt = TOKEN, info = "WarriorSpy relay " | TITLE |
  COOKIE, 64 bytes)`. The first 32 bytes seal what the host sends, the last 32 what the guest sends.
- The ciphertext and tag are ChaCha20-Poly1305 with the 25 bytes of the header as associated data. The nonce is SIDE,
  three zero bytes, and COUNTER.
- COUNTER starts at 1 and grows by one with each frame.
- MAC is the first 16 bytes of HMAC-SHA256(MACKEY, everything before it). The server checks it, passes the frame on
  unchanged and follows the sender when its address changes. The receiver cannot check the MAC; the tag is what
  counts for it.
- The server drops frames whose counter it has seen or that is 64 or more behind the newest. Receivers should do the
  same.

A frame without content is a sign of life. Send one after some seconds of silence: a session ends after 60 seconds
without a frame, and after twelve hours in any case. A player may send 128 KiB and 400 frames a second, twice that for
a moment. What is over that is dropped, as on any network.

The players' keys pass through the server. A server that cheats could therefore put itself between the two, as with
every service that introduces players to each other.

## The ciphers of the original protocols

They hide nothing and exist so that the original games' code works. `KEY` is the title's key from the server's
configuration. `crates/proto/src/gamespy.rs` has all three.

### The chat cipher

One stream for each direction. `C` is the direction's challenge from the 705 line (16 characters), `S` a table of 256
bytes. All arithmetic is modulo 256.

```
for i in 0..255:  S[i] = 255 - i
j = 0
for i in 0..255:  c = i mod len(C);  j = j + S[i] + (C[c] XOR KEY[c mod len(KEY)]);  swap S[i], S[j]
x = y = 0
for each byte b:  x = x + 1;  y = y + S[x];  swap S[x], S[y];  b = b XOR S[S[x] + S[y]]
```

### The report's response

```
for i in 0..255:  S[i] = i
j = 0
for i in 0..255:  j = j + S[i] + KEY[i mod len(KEY)];  swap S[i], S[j]
x = y = 0
for each byte b of CHALLENGE:  x = x + 1 + b;  y = y + S[x];  swap S[x], S[y];  b = b XOR S[S[x] + S[y]]
```

Fill the result with zero bytes to a multiple of three and write it as base64. There is never a `=`.

### The list cipher

This one mixes the seed, the key and the salt and feeds the text back into its table. It is short, but not in words:
take `ListCipher` from `crates/proto/src/gamespy.rs`.

## Examples

A test (`crates/server/tests/docs.rs`) keeps these right.

The account channel, with the X25519 secrets 32 times 0x07 for the server's account key, 32 times 0x08 for its
ephemeral key and 32 times 0x09 for the client's:

```
client  5753413157db4b359f23ae5e146e4e2512056704722506348c150c14753d0c933d04d421
server  13be4feaeaf204c7fd3358fc9c00721881d174278128227ec674f37f7fe97b6d31d4ab6aceec961137917037936e6071
        6fac573afe94d9da84a8020448dfc112a3ea776fce9ad5d58a12ea324e001bb1
```

The client's first record, a sign-in to `mygame` as `Ada` with the password `SECRET99`, version `1.4.2` on `Linux`:

```
plain   02066d7967616d650341646108534543524554393905312e342e32054c696e7578
record  0031e8686053212f9be0ac1c68dab5e984f0c87fb7cc15dc0c02d3afb54ebb291c79c4ac47b23fa67adaef92edbd64a1
        ccbb75
```

The server's first record, status 2:

```
record  00116ea2cb295fc1e61b526ae6c4bdf701502c
```

Chat cipher, challenge `0123456789abcdef`, key `MYGAME1`:

```
plain      USRIP<CR><LF>
encrypted  bbf54d5d9330ec
```

The response to the challenge `1a2b3cC0A80102D903` with the key `MYGAME1`:

```
IvNmrRkXiXspq50gwWGj2Pjc
```

List cipher, seed 01 02 03 04 05 06 07 08, key `MYGAME1`, salt 20 times 0x55:

```
plain      WarriorSpy
encrypted  e062b7820464c4aa2757
```

A relay frame of the guest, title `mygame`, cookie 01 02 03 04, token 11 12 13 14 15 16 17 18, MACKEY 32 times 0x22,
counter 1, with the X25519 secrets 32 times 0x09 for the guest and 32 times 0x0a for the host, and the content
`hello`:

```
fdfc1e666ab202441112131415161718000000000000000001510a283929495e611d7adbe33a78821f07563b833dd6e3
ce1c0825debafb9798ee2b8067d9
```

The digest of a leaderboard result, session 16 times 0x07, board `12`, columns `850 1 0`, counters `1 0 3`:

```
605dcb04db7ccdba
```

## ReRun achievements

On the account channel for title `rerun`, operation 128 reads and 129 merges the same records as
[operation 14](#what-players-do). Both require title, name and password
(or title, empty name and device key). Merge takes one more binary field containing up to 16 distinct records.
Both return OK and one binary field with the resulting records in ID order. Each record is 13 bytes in network order.
The first byte is the achievement ID (0 through 15), then eight bytes of Unix seconds (nonnegative, zero until earned),
then four bytes of unsigned progress. The earliest nonzero date and greatest progress win independently.
A malformed batch changes nothing. Omitting an achievement leaves it in place.

An optional second binary field of 70 bytes preserves the distinct wins counted by the profile. Each included ID merges
its own bits by union. The reply omits this field when all bits are zero. IDs 0, 2, 3, 4 and 6 use five bytes apiece
at offsets 0, 5, 10, 15 and 65. ID 5 uses 45 bytes at offset 20. In each range bit zero is the low bit of the first byte.
Index = driver × 36 + mode × 12 + world × 3 + arena, all zero-based. Driver is zero except for ID 5. Modes in order
are flags, race and smacks. The client settles newly completed sets and sends the resulting date and count.

Operation 130 merges ReRun profile progress. After the same authentication fields it takes one 148-byte field.
Success returns one field of the same size. Each set bit is a win or unlocked item, merged by union per account.
The 37 unsigned 32-bit words in network order are arena unlocks for flags, race and smacks, weapon, character and
look unlocks, films, then wins for ten drivers in order, three modes per driver in the same order. A zero field
reads progress without adding to it. Names, preferences, difficulty and rules stay local.

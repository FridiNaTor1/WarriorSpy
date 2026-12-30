# Changes, for people who run a server

Installed servers update themselves (`docs/DEPLOY.md`, Updates). Every release so far can go back to the one before it
with the same accounts and the same configuration.

## 1.4.1

Nothing changes for the games.

- **Logos on the website**: a wide picture (`icon=` or a title's own) stands above the game's name. ThiefRush, the Sly
  Cooper games and Bentley's Hackpack have theirs.
- **ThiefRush** has words of its own on the website. Its section in a configuration stays as it is.
- SafeHouse's games no longer say "Coming soon", except the fourth. They still need `website=1` to be shown.
- Games without matches are not said to have nobody online.

## 1.4.0

Nothing changes for the games that are out: every request they send gets the same answer as from 1.3.0.

- **SafeHouse's games** as titles: `sly1`, `sly2`, `sly3`, `hackpack` and `sly4` (`docs/ARCHITECTURE.md`). They are off
  until a configuration has their sections.
- **The trophies of the first three games** as achievements, 36 each, with the names, grades, texts and pictures of The Sly
  Collection. An achievement can have a grade now, which the website shows.
- **Score boards** (operations 21 and 22, `score_boards=`): boards with a name that keep each player's best score. Whoever
  has no account can read them, too.
- **Saves describe themselves** and say which save they replace, so that no device overwrites what another one uploaded
  meanwhile (operation 4 with two more fields, status 13). One request tells of the saves of all titles (operation 20).
- **`cloud_ops` and `board_results` of a title**, for games that need another number than the rest.
- **Players can delete their account** and get a copy of what the server stores about them, on the website. Changing the
  password and the name, signing out everywhere, and deleting also work from a game (operation 23). An administrator's
  account cannot be deleted.
- `website=0` keeps a title off the website. SafeHouse's titles have it until `website=1` stands in their sections.

**Going back** to 1.3.0: it opens the same database and leaves the new tables alone. Accounts that were deleted stay so. It
does not know SafeHouse's games and does not start with their sections, unless each of them says
`services=accounts, cloud, news`; then it serves their accounts and saves.

## 1.3.0

Nothing changes for a server that does not use it: every game that plays with 1.2.1 plays with this one, both ways.

- **A content server**, `warriorspy-content`: a program of its own, on this machine or another, that passes maps, mods and
  models between the players of a room. `docs/CONTENT.md` says what it does and how to install it. The archive has it
  too; `install.sh` does not touch it, `install-content.sh` does.
- **Tickets for it** (operation 19, `[content]`, and `content=` of a title).
- **`relay_rate` and `relay_packets` of a title**, for games that send more than others.
- A host that reports `hidden=1` stays on the game's own list, and the website counts its game as private.

## 1.2.1

For evenings with many players. The protocol is the same, and every game that plays with 1.2.0 plays with this one.

**Repaired**

- **Large matches over the relay lost packets.** One address could send at most 4000 relayed packets a second for all
  its games together. Whoever hosts more than about 30 guests over the relay sends more: in a match of 64 a quarter of
  all packets was lost. Now an address may send what its games may send together.
- **Many new players at once waited too long.** The password of a new account was hashed twice, once to make it and once
  for the sign-in right after that. On one processor core 300 new players in a minute waited up to 71 seconds, some got
  no answer in time and then read that their own name was taken. Now it is 3 seconds.
- **Small machines** check no more passwords at a time than they have processor cores (`password_checks`, 4, is the
  most). On one core that takes 80 MB instead of 270, and new players wait no longer for it.
- **The database writes faster.** It keeps its journal file (`accounts.sqlite3-journal`, 1 MiB at most) instead of
  making and deleting it for each change. Changes are on the disk before they are confirmed, as before.

**New defaults of `[limits]`**, so that players behind one address (a family, a hall of residence, a mobile carrier) and
a few thousand players in all get in:

| | up to 1.2.0 | 1.2.1 |
|---|---:|---:|
| `clients` | 4096 | 6000 |
| `clients_per_ip` | 64 | 160 |
| `accounts_per_hour`, `accounts_per_day` | 10, 30 | 30, 60 |
| `handshakes_per_ip` | 20 | 60 |
| `relay_sessions` | 1024 | 4096 |

The limits against guessing passwords stay as they were.

**Look at your configuration**, `/etc/warriorspy/server.ini`:

- A number that stands there still counts. To get the new default, delete the line and restart. `warriorspy check` does
  not name such lines: they may be meant.
- A title for matches of up to 64 needs `relay_sessions_per_ip=128` in its `[title:...]` section, not 64: a player who
  leaves counts for another minute.
- The unit now allows 1280 MB (`MemoryMax`) instead of 1 GB, for the case that somebody uses up every limit at once. An
  evening of 2000 players needs about 50 MB, and 270 MB while passwords are checked. On a machine with less memory set
  `clients=2000`.

**New numbers** in `[metrics]`: `database_jobs`, `database_waited_microseconds`, `database_worked_microseconds`. How
many players a server takes, as measured, is in `docs/LOAD.md`.

**Going back** to 1.2.0 needs nothing: it opens the same database and clears the journal file away by itself.

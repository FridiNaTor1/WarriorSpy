# Changes, for people who run a server

Installed servers update themselves (`docs/DEPLOY.md`, Updates). Every release so far can go back to the one before it
with the same accounts and the same configuration.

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

# WarriorSpy

An online service for open-source game ports: the lobbies, game lists and player accounts that the original games
lost when their servers were switched off. One program and one SQLite file serve any number of games.

What a game can use, each part by itself:

- **Accounts** on an encrypted channel, with one website for every game that shares them
- **Friends**: requests, who is online, game invites
- **Chat**: a lobby and staging rooms (the protocol the original games speak, so ports keep their own menus)
- **Game list** with host reports (QR2 and the original master list)
- **NAT negotiation**, UPnP ports, and an **encrypted relay** for players whose routers cannot be punched
- **Cross-save**: one profile per account, the same on every platform
- **Leaderboards**: a game hands in results, the server adds up and ranks; a few lines of configuration describe them
- **What players do**: playing now, play time and achievements, shown to friends, to everybody or to nobody, as each
  player chooses
- **News** in the menus, restart warnings, and a **version gate**

Around it: a website (the games with their open matches, a page for each player, friends, the account), an
administrator's panel, limits against abuse, a health check, numbers for
Prometheus, and signed self-updates that go back by themselves when something is wrong.

The first game is *Full Spectrum Warrior*, whose port has used this service since its first (Python) version. This
server speaks the same protocols, reads the same configuration and opens the same database.

## Try it

```sh
cargo build --release
./target/release/warriorspy configure server.ini      # this machine only
./target/release/warriorspy run server.ini
./target/release/warriorspy healthcheck               # in another terminal
```

For a public server, see [docs/DEPLOY.md](docs/DEPLOY.md).

## Add a game

Most games need no code, only a few lines in `server.ini`:

```ini
[title:mygame]
label=My Game
key=MYGAME1
players=4
services=accounts, friends, chat, list, nat, relay, news
```

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) shows what else a title can set, and how a game with rules of its own
gets a module. [docs/PROTOCOL.md](docs/PROTOCOL.md) is what a client must speak; `crates/client` is a small client
to start from.

## The documents

| | |
|---|---|
| [ARCHITECTURE.md](docs/ARCHITECTURE.md) | the parts, how a title plugs in, the database, what differs from the first server |
| [PROTOCOL.md](docs/PROTOCOL.md) | every message, for people who write clients |
| [DEPLOY.md](docs/DEPLOY.md) | installing, the website, updates, limits, logs |
| [LOAD.md](docs/LOAD.md) | how many players a server takes, as measured, and settings for a big evening |
| [CHANGELOG.md](CHANGELOG.md) | what is new, for people who run a server |
| [THIRD-PARTY.md](docs/THIRD-PARTY.md) | the libraries inside a release |

## Tests

```sh
cargo test --workspace                                # unit and integration tests
cargo clippy --workspace --all-targets -- -D warnings
cargo deny check
cargo +nightly fuzz run packets                       # also: text, services, boards, content
```

`crates/client/examples/demo.rs` fills a private server with made-up players for a look at the website. `load.rs` there
is the load test, `browse.rs` the one of the game list with its measured hosts. Each says at its top how to run it.

## Licence

MIT, see [LICENSE](LICENSE). The pictures of achievements in `crates/server/static/achievements` and the names and
texts in `crates/server/src/titles/collection.rs` are not under it: they belong to the owners of the games.

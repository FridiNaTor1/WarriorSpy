// SPDX-License-Identifier: MIT
//! Leaderboards from a game's side: results that arrive in any order, twice, late, from many at once and across a
//! killed server, and what an administrator can do about them.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Browser, Server, TITLE, text};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use warriorspy::services::boards::digest;
use warriorspy_client::{Channel, Reply};
use warriorspy_proto::channel::{Status, op};

const BOARDS: &str = "accounts_per_hour=100000\naccounts_per_day=100000\nhandshakes_per_ip=1000000\n\
    board_results=1000000\nboard_reads=1000000\n[title:testgame]\nplayers=4\nboards=0, 12-13\n\
    board_columns=score 0-1000, gold 0-5 cap 999 award, fouls 0-5\nboard_counters=4\n\
    board_rating=score/games + 2*gold - fouls\nboard_seconds=20\n[title:plain]\nkey=PLAIN\naccounts=testgame\n";

struct Player {
    nick: String,
    id: i64,
    key: Vec<u8>,
}

fn player(server: &Server, nick: &str) -> Player {
    let made = server.register(nick, "SECRET12");
    assert_eq!(made.status, 0, "{nick}");
    Player { nick: nick.into(), id: made.text(0).parse().unwrap(), key: server.key(nick, "SECRET12", "Test") }
}

/// A result as a game keeps it until the server has it.
#[derive(Clone)]
struct Handed {
    id: [u8; 16],
    board: &'static str,
    columns: String,
    counters: String,
    session: Vec<u8>,
    witness: Vec<u8>,
}

impl Handed {
    fn new(id: u64, columns: &str) -> Self {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&id.to_be_bytes());
        let (columns, counters) = (columns.to_owned(), "1 1 0 9".to_owned());
        Self { id: bytes, board: "12", columns, counters, session: vec![], witness: vec![] }
    }

    fn digest(&self) -> [u8; 8] {
        digest(&self.session, self.board.as_bytes(), self.columns.as_bytes(), self.counters.as_bytes())
    }

    fn sees(&mut self, player: &Player, other: &Handed) {
        self.witness.extend(player.id.to_be_bytes());
        self.witness.extend(other.digest());
    }

    fn give(&self, server: &Server, player: &Player) -> std::io::Result<Reply> {
        let mut channel = Channel::connect(&server.endpoints, None)?;
        channel.request(
            op::BOARD_RESULT,
            &[
                TITLE.as_bytes(),
                b"",
                &player.key,
                b"0.5.0",
                b"linux",
                &self.id,
                self.board.as_bytes(),
                self.columns.as_bytes(),
                self.counters.as_bytes(),
                b"95",
                b"1a2b3c4d",
                &self.session,
                &self.witness,
            ],
        )
    }
}

fn ask(server: &Server, title: &str, key: &[u8], view: [&str; 4]) -> std::io::Result<Reply> {
    let mut channel = Channel::connect(&server.endpoints, None)?;
    let [board, view, at, count] = view.map(str::as_bytes);
    channel.request(op::BOARD_READ, &[title.as_bytes(), b"", key, b"0.5.0", board, view, at, count])
}

/// How many there are, and the lines: rank, account, name, games, rating, columns, counters.
fn read(server: &Server, player: &Player, view: [&str; 4]) -> (i64, Vec<Vec<String>>) {
    let reply = ask(server, TITLE, &player.key, view).unwrap();
    assert_eq!((reply.status, reply.text(1).as_str()), (0, "7"));
    assert_eq!((reply.fields.len() - 2) % 7, 0);
    let fields: Vec<String> = (2..reply.fields.len()).map(|at| reply.text(at)).collect();
    (reply.text(0).parse().unwrap(), fields.chunks(7).map(<[String]>::to_vec).collect())
}

#[test]
fn two_games_hand_in_in_any_order_and_again() {
    let server = Server::start(BOARDS);
    for turned in [false, true] {
        let names = if turned { ["Carol", "Dave"] } else { ["Alice", "Bob"] };
        let board = if turned { "13" } else { "12" };
        let [a, b] = names.map(|nick| player(&server, nick));
        let of = |id, columns: &str| {
            let session = vec![u8::from(turned); 16];
            Handed { session, board, ..Handed::new(id, columns) }
        };
        let (mut one, mut two) = (of(1, "900 2 0"), of(1, "400 0 1"));
        let (first, second) = (one.clone(), two.clone());
        one.sees(&b, &second);
        two.sees(&a, &first);
        let mut order = [(&one, &a, "1"), (&two, &b, "2")];
        if turned {
            order.reverse();
        }
        for (at, (result, player, _)) in order.iter().enumerate() {
            let reply = result.give(&server, player).unwrap();
            assert_eq!((reply.status, reply.text(0).as_str()), (0, "1"));
            assert_eq!(reply.text(2), (at + 1).to_string());
        }
        // The answer got lost: the games ask again. Nothing is counted twice.
        for (result, player, rank) in order {
            let reply = result.give(&server, player).unwrap();
            assert_eq!([reply.text(0), reply.text(1), reply.text(2)], ["0", rank, "2"]);
        }
        let (players, lines) = read(&server, &a, [board, "rank", "", "16"]);
        assert_eq!(players, 2);
        assert_eq!(lines[0], ["1", &a.id.to_string(), names[0], "1", "904", "900 2 0", "1 1 0 9"]);
        assert_eq!(lines[1], ["2", &b.id.to_string(), names[1], "1", "399", "400 0 1", "1 1 0 9"]);
        assert_eq!(read(&server, &b, [board, "player", "", "1"]).1, [lines[1].clone()]);
        assert_eq!(read(&server, &b, [board, "player", &a.id.to_string(), "1"]).1, [lines[0].clone()]);
    }
    assert!(!server.log().contains("differently"));
    // Late results of one evening, handed in one after the other.
    let late = player(&server, "Late");
    for id in 0..5 {
        assert_eq!(Handed { board: "0", ..Handed::new(id, "100") }.give(&server, &late).unwrap().text(0), "1");
    }
    assert_eq!(read(&server, &late, ["0", "around", "", "16"]).1[0][3..6], ["5", "100", "500 0 0"]);
}

#[test]
fn what_is_refused_and_how() {
    let mut server = Server::start(BOARDS);
    let ada = player(&server, "Ada");
    server.stop();
    let ini = std::fs::read_to_string(server.path("server.ini")).unwrap();
    std::fs::write(server.path("server.ini"), ini.replace("players=4", "players=4\nminimum=0.5.0")).unwrap();
    server.run();
    let good = Handed::new(1, "10");
    let status = |result: Handed| result.give(&server, &ada).unwrap().status;
    assert_eq!(status(Handed { columns: "1001".into(), ..good.clone() }), Status::Implausible as u8);
    assert_eq!(status(Handed { columns: "ten".into(), ..good.clone() }), Status::BadRequest as u8);
    assert_eq!(status(Handed { session: vec![1], ..good.clone() }), Status::BadRequest as u8);
    let stranger = Player { nick: "x".into(), id: 0, key: vec![5; 32] };
    assert_eq!(good.give(&server, &stranger).unwrap().status, Status::Denied as u8);
    assert_eq!(ask(&server, TITLE, &stranger.key, ["12", "rank", "", "16"]).unwrap().status, Status::Denied as u8);
    assert_eq!(ask(&server, TITLE, &ada.key, ["1", "rank", "", "16"]).unwrap().status, Status::BadRequest as u8);
    assert_eq!(ask(&server, TITLE, &ada.key, ["12", "all", "", "16"]).unwrap().status, Status::BadRequest as u8);
    // A title without boards, and one that is not there.
    assert_eq!(ask(&server, "plain", &ada.key, ["12", "rank", "", "16"]).unwrap().status, Status::Disabled as u8);
    assert_eq!(ask(&server, "nothing", &ada.key, ["12", "rank", "", "16"]).unwrap().status, Status::Disabled as u8);
    // An old game is told so.
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    let fields: [&[u8]; 8] = [TITLE.as_bytes(), b"", &ada.key, b"0.4.0", b"12", b"rank", b"", b"16"];
    let reply = channel.request(op::BOARD_READ, &fields).unwrap();
    assert_eq!((reply.status, reply.text(1).as_str()), (Status::UpdateRequired as u8, "0.5.0"));
    // None of it left anything behind.
    assert_eq!(read(&server, &ada, ["12", "rank", "", "16"]), (0, vec![]));
    assert_eq!(status(good), 0);
}

#[test]
fn limits_of_one_account() {
    let limits = BOARDS.replace("board_results=1000000\nboard_reads=1000000", "board_results=3\nboard_reads=1");
    let server = Server::start(&limits);
    let [ada, bob] = ["Ada", "Bob"].map(|nick| player(&server, nick));
    let given: Vec<u8> = (0..5).map(|id| Handed::new(id, "10").give(&server, &ada).unwrap().status).collect();
    assert_eq!(given, [0, 0, 0, 4, 4]);
    assert_eq!(Handed::new(1, "10").give(&server, &bob).unwrap().status, 0);
    let refused = (0..20).filter(|_| ask(&server, TITLE, &ada.key, ["12", "rank", "", "1"]).unwrap().status == 4);
    assert!(refused.count() >= 5);
    assert_eq!(read(&server, &bob, ["12", "rank", "", "16"]).0, 2);
}

/// Every game repeats a result until the server says that it has it. Whatever happens to the server meanwhile, each
/// counts exactly once.
#[test]
fn a_killed_server_loses_and_doubles_nothing() {
    let mut server = Server::prepare(BOARDS);
    server.run();
    let players: Vec<Player> = (0..4).map(|n| player(&server, &format!("Crash{n}"))).collect();
    let mut queues: Vec<Vec<Handed>> = vec![Vec::new(); 4];
    let (mut made, mut unanswered, mut known) = ([0_u64; 4], 0, 0);
    for round in 0..14 {
        if round > 0 {
            server.run();
        }
        let (stop, answered) = (AtomicBool::new(false), AtomicU64::new(0));
        let shared = &server;
        let results: Vec<(u64, u64, u64)> = std::thread::scope(|scope| {
            let workers: Vec<_> = queues
                .iter_mut()
                .enumerate()
                .map(|(n, queue)| {
                    let (stop, answered, player, first) = (&stop, &answered, &players[n], made[n]);
                    scope.spawn(move || {
                        let (mut next, mut lost, mut known) = (first, 0, 0);
                        while !stop.load(Ordering::Relaxed) {
                            if queue.is_empty() {
                                queue.push(Handed::new(next, "10 1 0"));
                                next += 1;
                            }
                            match queue[0].give(shared, player) {
                                Ok(reply) => {
                                    assert_eq!(reply.status, 0);
                                    known += u64::from(reply.text(0) == "0");
                                    queue.remove(0);
                                    answered.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(_) => {
                                    lost += 1;
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                            }
                        }
                        (next, lost, known)
                    })
                })
                .collect();
            // However slow the machine is: some of each round count before the end comes.
            let end = Instant::now() + Duration::from_secs(60);
            while answered.load(Ordering::Relaxed) < 10 && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(2));
            }
            std::thread::sleep(Duration::from_millis(41 * round));
            shared.signal("-KILL");
            std::thread::sleep(Duration::from_millis(30));
            stop.store(true, Ordering::Relaxed);
            workers.into_iter().map(|worker| worker.join().unwrap()).collect()
        });
        server.kill();
        for (n, (next, lost, again)) in results.into_iter().enumerate() {
            made[n] = next;
            unanswered += lost;
            known += again;
        }
    }
    server.run();
    for (n, queue) in queues.iter().enumerate() {
        for result in queue {
            assert_eq!(result.give(&server, &players[n]).unwrap().status, 0);
        }
        let games = read(&server, &players[n], ["12", "player", "", "1"]).1[0].clone();
        assert_eq!(games[3], made[n].to_string(), "{}", players[n].nick);
        assert_eq!(games[5], format!("{} {} 0", made[n] * 10, made[n].min(999)));
    }
    eprintln!("{made:?} results, {unanswered} attempts without an answer, {known} counted before the answer got lost");
    assert!(made.iter().sum::<u64>() > 100 && unanswered > 0, "{made:?} {unanswered}");
    let check = server.command(&["db", "check", "server.ini"]);
    assert!(check.status.success(), "{}", text(&check));
}

#[test]
fn many_readers_and_writers_at_once() {
    let server = Server::start(BOARDS);
    let players: Vec<Player> = (0..12).map(|n| player(&server, &format!("Storm{n}"))).collect();
    let (server, all) = (&server, &players);
    let (stop, reads, longest) = (&AtomicBool::new(false), &AtomicU64::new(0), &AtomicU64::new(0));
    std::thread::scope(|scope| {
        let writers: Vec<_> = all
            .iter()
            .map(|player| {
                scope.spawn(move || {
                    for id in 0..40 {
                        let result = Handed::new(id, &format!("{}", (id * 37 + player.id.unsigned_abs() * 11) % 1000));
                        assert_eq!(result.give(server, player).unwrap().text(0), "1");
                    }
                })
            })
            .collect();
        for (n, player) in all.iter().enumerate() {
            scope.spawn(move || {
                let views = ["rank", "bottom", "around", "friends", "player"];
                while !stop.load(Ordering::Relaxed) {
                    let start = Instant::now();
                    let (size, lines) = read(server, player, ["12", views[n % 5], "", "16"]);
                    longest.fetch_max(start.elapsed().as_millis() as u64, Ordering::Relaxed);
                    reads.fetch_add(1, Ordering::Relaxed);
                    assert!(size <= 12);
                    let number = |line: &Vec<String>, at: usize| line[at].parse::<i64>().unwrap();
                    for pair in lines.windows(2) {
                        assert!(number(&pair[0], 4) >= number(&pair[1], 4), "{pair:?}");
                        assert!(number(&pair[0], 0) < number(&pair[1], 0), "{pair:?}");
                    }
                }
            });
        }
        writers.into_iter().for_each(|writer| writer.join().unwrap());
        stop.store(true, Ordering::Relaxed);
    });
    let lines = read(server, &all[0], ["12", "rank", "", "16"]).1;
    assert!(lines.len() == 12 && lines.iter().all(|line| line[3] == "40"), "{lines:?}");
    eprintln!(
        "{} reads beside 480 results, the slowest took {} ms",
        reads.load(Ordering::Relaxed),
        longest.load(Ordering::Relaxed)
    );
}

#[test]
fn an_administrator_sees_what_is_disputed_and_removes_it() {
    let server = Server::start(BOARDS);
    let [a, b, boss] = ["Alice", "Bob", "Boss"].map(|nick| player(&server, nick));
    let grant = server.command(&["admin", "server.ini", "grant", "Boss"]);
    assert!(grant.status.success(), "{}", text(&grant));
    let of = |id, columns: &str| Handed { session: vec![3; 16], ..Handed::new(id, columns) };
    let (honest, mut two) = (of(1, "300"), of(1, "400"));
    two.sees(&a, &honest);
    let mut one = of(1, "999 2");
    one.sees(&b, &two);
    assert_eq!(one.give(&server, &a).unwrap().text(0), "1");
    assert_eq!(two.give(&server, &b).unwrap().text(0), "1");
    assert_eq!(Handed::new(2, "100").give(&server, &a).unwrap().text(0), "1");
    assert!(server.log().contains("another machine reports it differently"));

    let mut stranger = Browser::sign_in(&server, "Alice", "SECRET12");
    assert!(stranger.get(&server, "/admin/boards").starts_with("HTTP/1.1 404"));
    let mut browser = Browser::sign_in(&server, "Boss", "SECRET12");
    let page = browser.get(&server, "/admin/boards");
    assert_eq!(page.matches("<button>Remove</button>").count(), 2, "{page}");
    assert!(page.contains("score 999") && page.contains("Size in the database") && page.contains("disputed"));
    assert!(page.contains("disputed</span> by <a") && page.matches("<button>These are fine</button>").count() == 1);
    let (id, result) = (a.id.to_string(), "00000000000000010000000000000000");
    // Bob's is found to be fine: off the list, still on the board, and in the log.
    let other = b.id.to_string();
    let form = [("id", other.as_str()), ("title", TITLE), ("result", result), ("what", "fine")];
    let page = browser.post(&server, "/admin/boards", &form);
    assert!(page.contains("Marked as fine") && page.matches("<button>Remove</button>").count() == 1, "{page}");
    assert!(browser.post(&server, "/admin/boards", &form).starts_with("HTTP/1.1 404"));
    assert_eq!(read(&server, &b, ["12", "player", "", "1"]).1[0][3..6], ["1", "400", "400 0 0"]);
    // A second result of the same game does not count, whatever its id.
    assert_eq!(of(7, "900").give(&server, &b).unwrap().text(0), "0");
    let form = [("id", id.as_str()), ("title", TITLE), ("result", result)];
    let page = browser.post(&server, "/admin/boards", &form);
    assert!(page.contains("The result was removed.") && page.contains("score 100"), "{page}");
    assert_eq!(read(&server, &a, ["12", "player", "", "1"]).1[0][3..6], ["1", "100", "100 0 0"]);
    assert_eq!(one.give(&server, &a).unwrap().text(0), "0", "it cannot come again");
    let gone = browser.post(&server, "/admin/boards", &form);
    assert!(gone.starts_with("HTTP/1.1 404"), "{gone}");
    browser.get(&server, "/admin/boards");
    let page = browser.post(&server, "/admin/boards", &[("id", &id), ("title", TITLE), ("result", "all")]);
    assert!(page.contains("removed from the leaderboards"), "{page}");
    assert_eq!(read(&server, &boss, ["12", "rank", "", "16"]).0, 1);
    let log = browser.get(&server, "/admin/log");
    assert!(log.contains("remove from boards") && log.contains("result is fine"));
    let form = [("id", other.as_str()), ("title", TITLE), ("result", "against")];
    browser.get(&server, "/admin/boards");
    assert!(browser.post(&server, "/admin/boards", &form).contains("Marked as fine"));
}

/// The configuration forgot a new version's content: nothing is lost, the panel tells, and it counts once it is listed.
#[test]
fn a_content_that_is_not_listed_yet() {
    let mut server = Server::start(&BOARDS.replace("board_seconds=20", "board_seconds=20\nboard_contents=beef"));
    let [ada, _] = ["Ada", "Boss"].map(|nick| player(&server, nick));
    assert!(server.command(&["admin", "server.ini", "grant", "Boss"]).status.success());
    let mut browser = Browser::sign_in(&server, "Boss", "SECRET12");
    assert!(!browser.get(&server, "/admin").contains("not counted at present"));
    let result = Handed::new(1, "10");
    for _ in 0..3 {
        assert_eq!(result.give(&server, &ada).unwrap().status, Status::NotCounted as u8);
    }
    let elsewhere = Handed { board: "1", ..result.clone() };
    assert_eq!(elsewhere.give(&server, &ada).unwrap().status, Status::NotCounted as u8);
    // What no game can have is refused for good, whatever its content.
    assert_eq!(Handed::new(1, "1001").give(&server, &ada).unwrap().status, Status::Implausible as u8);
    assert_eq!(read(&server, &ada, ["12", "rank", "", "16"]), (0, vec![]));
    assert!(browser.get(&server, "/admin").contains("2 not counted at present"));
    let page = browser.get(&server, "/admin/boards");
    assert!(page.contains("board 12</td><td><code>1a2b3c4d</code></td><td>3</td>"), "{page}");
    assert!(page.contains("board 1</td><td><code>1a2b3c4d</code></td><td>1</td>"), "{page}");

    server.stop();
    let ini = std::fs::read_to_string(server.path("server.ini")).unwrap();
    std::fs::write(server.path("server.ini"), ini.replace("contents=beef", "contents=beef, 1a2b3c4d")).unwrap();
    server.run();
    let page = browser.get(&server, "/admin/boards");
    assert!(!page.contains("board 12</td>") && page.contains("board 1</td>"), "{page}");
    assert_eq!(result.give(&server, &ada).unwrap().text(0), "1");
    assert_eq!(result.give(&server, &ada).unwrap().text(0), "0");
    assert_eq!(read(&server, &ada, ["12", "rank", "", "16"]).0, 1);
}

/// New names show at once, a disabled account is away.
#[test]
fn names_and_accounts_change() {
    let server = Server::start(BOARDS);
    let [a, b] = ["Alice", "Bob"].map(|nick| player(&server, nick));
    Handed::new(1, "300").give(&server, &a).unwrap();
    Handed::new(1, "200").give(&server, &b).unwrap();
    let mut browser = Browser::sign_in(&server, "Alice", "SECRET12");
    browser.get(&server, "/account");
    browser.post(&server, "/account/name", &[("nick", "Alicia"), ("password", "SECRET12")]);
    assert_eq!(read(&server, &b, ["12", "rank", "", "1"]).1[0][2], "Alicia");
    let db = rusqlite::Connection::open(server.path("accounts.sqlite3")).unwrap();
    db.execute("UPDATE accounts SET disabled=1 WHERE id=?", [a.id]).unwrap();
    let (size, lines) = read(&server, &b, ["12", "rank", "", "16"]);
    assert_eq!((size, lines[0][2].as_str(), lines[0][0].as_str()), (1, "Bob", "1"));
}

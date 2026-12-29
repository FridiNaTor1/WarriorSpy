// SPDX-License-Identifier: MIT
//! Parties: rooms of friends, kept before, during and after a game. Who gets in, who leads, and what somebody may try
//! who was not asked.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Browser, Server, TITLE};
use warriorspy_client::{Channel, Chat};
use warriorspy_proto::channel::op;

const PASSWORD: &str = "SECRET12";
const PARTY: &str = "#GSP!rerun!party_k3Jx0Q";
const GAME: &str = "#GSP!rerun!0123456789abcdef01234567";

struct Player {
    chat: Chat,
    nick: String,
    id: String,
}

impl Player {
    fn enter(server: &Server, nick: &str) -> Self {
        let mut channel = Channel::connect(&server.endpoints, None).unwrap();
        let reply = channel.request(op::LOGIN, &[b"rerun", nick.as_bytes(), PASSWORD.as_bytes()]).unwrap();
        assert_eq!(reply.status, 0);
        let mut chat = Chat::connect(&server.endpoints, "rerun", b"RERUN1").unwrap();
        chat.sign_in(&reply.text(1), &reply.fields[2]).unwrap();
        Self { chat, nick: nick.into(), id: reply.text(0) }
    }

    fn send(&mut self, line: &str) {
        self.chat.send(line).unwrap();
    }

    fn until(&mut self, what: &str) -> String {
        self.chat.until(what).unwrap().pop().unwrap()
    }

    /// What came up to now: joining the lobby has an answer.
    fn so_far(&mut self) -> Vec<String> {
        self.send("JOIN #GSP!rerun ");
        let lines = self.chat.until(" 366 ").unwrap();
        self.send("PART #GSP!rerun");
        self.until("PART #GSP!rerun");
        lines
    }

    /// The answer to a JOIN: the members, or the number of the refusal.
    fn join(&mut self, room: &str, password: &str) -> String {
        self.send(&format!("JOIN {room} {password}"));
        let end = format!(" {room} :");
        loop {
            let line = self.until(&end);
            let words: Vec<&str> = line.split(' ').collect();
            match words[1] {
                "353" => {
                    let members = line.split(" :").last().unwrap().to_owned();
                    self.until(" 366 ");
                    return members;
                }
                "471" | "475" => return words[1].into(),
                _ => {}
            }
        }
    }

    /// Invites into a room; the status.
    fn invite(&mut self, other: &Self, room: &str) -> String {
        self.send(&format!("INVITE {} {room}", other.id));
        self.until(" INVITE ").split(' ').nth(4).unwrap().into()
    }

    /// Accepts; the token and what follows it.
    fn accept(&mut self, from: &Self) -> (String, String) {
        self.send(&format!("ANSWER {} 1", from.id));
        let line = self.until(" 823 ");
        let mut words = line.split(' ').skip(5);
        (words.next().unwrap().into(), words.collect::<Vec<_>>().join(" "))
    }
}

fn server(limits: &str) -> Server {
    Server::start(&format!("friend_ops=1000\n{limits}\n[title:rerun]\nkey=RERUN1\naccounts={TITLE}"))
}

/// Players of whom the first is everybody's friend.
fn friends<const N: usize>(server: &Server, nicks: [&str; N]) -> [Player; N] {
    let mut players = nicks.map(|nick| {
        server.register(nick, PASSWORD);
        Player::enter(server, nick)
    });
    let (first, others) = players.split_first_mut().unwrap();
    for other in others {
        first.send(&format!("FRIEND ADD {}", other.nick));
        first.until(" ADD ");
        other.send(&format!("FRIEND ACCEPT {}", first.id));
        assert!(other.until(" ACCEPT ").contains(" ACCEPT 0 "));
    }
    players
}

#[test]
fn friends_wait_together_and_go_into_a_game_and_back() {
    let server = server("");
    let [mut alpha, mut bravo, mut carol] = friends(&server, ["Alpha", "Bravo", "Carol"]);
    assert_eq!(alpha.join(PARTY, ""), "@Alpha");
    assert_eq!(alpha.invite(&bravo, PARTY), "0");
    assert_eq!(alpha.invite(&carol, ""), "0", "without a game's room it is the party");
    let (token, room) = bravo.accept(&alpha);
    assert_eq!(room, PARTY, "the invited player hears which room it is");
    assert_eq!(bravo.join(&room, &token), "@Alpha Bravo");
    let (token, room) = carol.accept(&alpha);
    assert_eq!(carol.join(&room, &token), "@Alpha Bravo Carol");
    alpha.until("Carol!u@local JOIN");

    // The leader goes first, the others follow its word. The party is still there.
    assert_eq!(alpha.join(GAME, "swordfish"), "@Alpha");
    alpha.send(&format!("PRIVMSG {PARTY} :go {GAME} swordfish"));
    for player in [&mut bravo, &mut carol] {
        let word = player.until(" PRIVMSG ");
        assert_eq!(word, format!(":Alpha!u@local PRIVMSG {PARTY} :go {GAME} swordfish"));
        assert!(player.join(GAME, "swordfish").starts_with("@Alpha Bravo"));
    }
    // In a game an invite is into the game, unless it names the party.
    alpha.send(&format!("PART {GAME}"));
    alpha.until("Alpha!u@local PART");
    carol.send(&format!("PRIVMSG {PARTY} :well played"));
    assert!(alpha.until(" PRIVMSG ").ends_with(" :well played"));

    // The leader leaves: the one who has been there longest leads, and only that one removes players.
    alpha.send(&format!("PART {PARTY}"));
    bravo.until(&format!("Alpha!u@local PART {PARTY}"));
    assert_eq!(alpha.join(PARTY, ""), "@Bravo Carol Alpha", "who was there comes back without an invite");
    alpha.send(&format!("KICK {PARTY} Carol"));
    bravo.send(&format!("KICK {PARTY} Alpha"));
    assert_eq!(carol.until(" KICK "), format!(":Bravo!u@local KICK {PARTY} Alpha :Removed"));
}

#[test]
fn a_party_survives_the_end_of_a_connection_and_ends_with_its_last_member() {
    let server = server("");
    let [mut alpha, mut bravo] = friends(&server, ["Alpha", "Bravo"]);
    alpha.join(PARTY, "");
    alpha.invite(&bravo, PARTY);
    let (token, _) = bravo.accept(&alpha);
    bravo.join(PARTY, &token);
    drop(alpha);
    bravo.until(&format!("Alpha!u@local PART {PARTY}"));
    let mut alpha = Player::enter(&server, "Alpha");
    assert_eq!(alpha.join(PARTY, ""), "@Bravo Alpha");
    for player in [&mut alpha, &mut bravo] {
        player.send(&format!("PART {PARTY}"));
        player.until(&format!("{}!u@local PART {PARTY}", player.nick.clone()));
    }
    // The room is new: nobody of the old one has a right to it.
    server.register("Mallory", PASSWORD);
    let mut mallory = Player::enter(&server, "Mallory");
    assert_eq!(mallory.join(PARTY, ""), "@Mallory");
    assert_eq!(alpha.join(PARTY, ""), "475");
    assert_eq!(bravo.join(PARTY, &token), "475");
}

#[test]
fn nobody_comes_into_a_party_uninvited() {
    let server = server("");
    let [mut alpha, mut bravo, mut carol] = friends(&server, ["Alpha", "Bravo", "Carol"]);
    server.register("Mallory", PASSWORD);
    let mut mallory = Player::enter(&server, "Mallory");
    alpha.join(PARTY, "");
    // Knowing the room's name is not enough, and a password makes no difference.
    for word in ["", "swordfish", "~", "~000000000000000000000000"] {
        assert_eq!(mallory.join(PARTY, word), "475", "{word}");
        assert_eq!(bravo.join(PARTY, word), "475", "a friend without an invite: {word}");
    }
    alpha.send(&format!("MODE {PARTY} +k swordfish"));
    alpha.so_far();
    assert_eq!(mallory.join(PARTY, "swordfish"), "475");
    // An invite is for one account and one room, and strangers get none.
    assert_eq!(alpha.invite(&mallory, PARTY), "2");
    assert_eq!(alpha.invite(&bravo, PARTY), "0");
    let (token, _) = bravo.accept(&alpha);
    assert_eq!(mallory.join(PARTY, &token), "475");
    assert_eq!(carol.join(PARTY, &token), "475");
    // Nobody invites into a room it is not in, or into the lobby.
    assert_eq!(bravo.invite(&alpha, PARTY), "1");
    assert_eq!(alpha.invite(&bravo, "#GSP!rerun"), "1");
    assert_eq!(alpha.invite(&carol, GAME), "1");
    // Nothing was said to those outside, and nothing that they said came in.
    mallory.send(&format!("PRIVMSG {PARTY} :go {GAME}"));
    mallory.send(&format!("KICK {PARTY} Alpha"));
    mallory.send(&format!("SETCKEY {PARTY} Mallory :\\b_flags\\sr"));
    mallory.so_far();
    let heard = alpha.so_far();
    assert!(!heard.iter().any(|line| line.contains("Mallory") && line.contains(PARTY)), "{heard:?}");
}

#[test]
fn who_was_removed_needs_a_new_invite() {
    let server = server("");
    let [mut alpha, mut bravo] = friends(&server, ["Alpha", "Bravo"]);
    for (room, password) in [(PARTY, ""), (GAME, "swordfish")] {
        alpha.join(room, password);
        alpha.invite(&bravo, room);
        let (token, _) = bravo.accept(&alpha);
        assert_eq!(bravo.join(room, &token), "@Alpha Bravo");
        alpha.send(&format!("KICK {room} Bravo"));
        bravo.until(" KICK ");
        alpha.so_far(); // the invites have ended, too
        assert_eq!(bravo.join(room, &token), "475", "the old invite: {room}");
        assert_eq!(bravo.join(room, ""), "475");
        assert_eq!(alpha.invite(&bravo, room), "0");
        let (token, _) = bravo.accept(&alpha);
        assert_eq!(bravo.join(room, &token), "@Alpha Bravo", "{room}");
    }
}

#[test]
fn invites_end_with_the_room_that_they_are_for() {
    let server = server("");
    let [mut alpha, mut bravo, mut carol] = friends(&server, ["Alpha", "Bravo", "Carol"]);
    alpha.join(PARTY, "");
    alpha.join(GAME, "swordfish");
    assert_eq!(alpha.invite(&bravo, PARTY), "0");
    assert_eq!(alpha.invite(&carol, ""), "0", "in a game's room it is that one");
    let (for_the_party, room) = bravo.accept(&alpha);
    assert_eq!(room, PARTY);
    let (for_the_game, room) = carol.accept(&alpha);
    assert_eq!(room, GAME);
    assert_eq!(carol.join(PARTY, &for_the_game), "475");
    alpha.send(&format!("PART {GAME}"));
    alpha.until("Alpha!u@local PART");
    alpha.so_far();
    assert_eq!(bravo.join(PARTY, &for_the_party), "@Alpha Bravo");
    assert_eq!(carol.join(GAME, &for_the_game), "475");
}

#[test]
fn a_party_has_16_places_and_a_player_one_party() {
    let server = server("accounts_per_hour=100");
    let nicks: [String; 17] = std::array::from_fn(|i| format!("Player{i}"));
    let mut players = friends(&server, nicks.each_ref().map(String::as_str));
    let (alpha, others) = players.split_first_mut().unwrap();
    alpha.join(PARTY, "");
    let mut tokens = Vec::new();
    for other in others.iter_mut() {
        assert_eq!(alpha.invite(other, PARTY), "0");
        tokens.push(other.accept(alpha).0);
    }
    for (other, token) in others.iter_mut().zip(&tokens).take(15) {
        assert!(other.join(PARTY, token).starts_with("@Player0 "));
    }
    assert_eq!(others[15].join(PARTY, &tokens[15]), "471");
    assert_eq!(alpha.invite(&others[15], PARTY), "1", "no place to invite into");
    assert_eq!(alpha.join("#GSP!rerun!party_second", ""), "471");
    assert_eq!(alpha.join(GAME, ""), "@Player0", "a game's room is no second party");
    assert_eq!(others[15].join("#GSP!rerun!party_second", ""), "@Player16");
}

#[test]
fn a_party_is_no_game_and_other_titles_have_none() {
    let server = server("web_requests=1000");
    let [mut alpha, mut bravo] = friends(&server, ["Alpha", "Bravo"]);
    server.register("Erin", PASSWORD);
    let supported = Player::enter(&server, "Erin").until(" 005 ");
    assert!(supported.ends_with(" 005 Erin PARTY=16 :Supported"), "{supported}");
    // The flags and the activity in the friends list.
    let mut seen = |alpha: &mut Player, line: &str, wanted: &str| {
        alpha.send(line);
        let (id, end) = (format!(" {} Alpha ", alpha.id), format!(" {wanted} 0 1"));
        loop {
            let line = bravo.until(" 820 ");
            if line.contains(&id) && line.ends_with(&end) {
                break;
            }
        }
    };
    seen(&mut alpha, &format!("JOIN {PARTY}"), "1 4");
    seen(&mut alpha, &format!("JOIN {GAME}"), "17 2");
    seen(&mut alpha, "PRESENCE 1 0 0 1", "3 3");
    seen(&mut alpha, &format!("PART {GAME}"), "1 4");
    // Its leader is no host: the website shows no name for a game that a report claims.
    let web = Browser::sign_in(&server, "Alpha", PASSWORD).get(&server, "/player/Alpha");
    assert!(web.contains("Playing <b>Cel Damage</b>") && !web.contains("party_"), "{web}");

    // A game without parties: the same name is an ordinary room, and the way into it is told as ever.
    let [mut carol, mut dave] = ["Carol", "Dave"].map(|nick| {
        server.register(nick, PASSWORD);
        server.player(nick, PASSWORD)
    });
    let id = |nick| server.ask(op::LOGIN, nick, PASSWORD).text(0);
    carol.send("FRIEND ADD Dave").unwrap();
    let lines = carol.until(" ADD 0 ").unwrap();
    assert!(!lines.iter().any(|line| line.contains(" 005 ")), "{lines:?}");
    dave.send(&format!("FRIEND ACCEPT {}", id("Carol"))).unwrap();
    dave.until(" ACCEPT 0 ").unwrap();
    let room = format!("#GSP!{TITLE}!MqJ1h4N9cM");
    carol.send(&format!("JOIN {room} ")).unwrap();
    carol.until(" 366 ").unwrap();
    carol.send(&format!("INVITE {}", id("Dave"))).unwrap();
    carol.until(" INVITE 0 ").unwrap();
    dave.send(&format!("ANSWER {} 1", id("Carol"))).unwrap();
    let way = dave.until(" 823 ").unwrap().pop().unwrap();
    assert_eq!(way.split(' ').count(), 6, "released games take exactly these words: {way}");
    let room = format!("#GSP!{TITLE}!party_k3Jx0Q");
    carol.send(&format!("JOIN {room} swordfish")).unwrap();
    carol.until(" 366 ").unwrap();
    for (word, answer) in [("", " 475 "), ("swordfish", " 366 ")] {
        dave.send(&format!("JOIN {room} {word}")).unwrap();
        dave.until(answer).unwrap();
    }
}

/// A guest has no friends, so there is nobody to wait for.
#[test]
fn guests_have_no_party() {
    let server = Server::start(&format!("[title:rerun]\nkey=RERUN1\nguests=Guest\naccounts={TITLE}"));
    let mut guest = Chat::connect(&server.endpoints, "rerun", b"RERUN1").unwrap();
    guest.take_name("Guest7").unwrap();
    guest.send(&format!("JOIN {PARTY} ")).unwrap();
    assert!(guest.until(PARTY).unwrap().pop().unwrap().contains(" 475 "));
    guest.send(&format!("JOIN {GAME} ")).unwrap();
    guest.until(" 366 ").unwrap();
}

/// The others obey the leader, so nobody may speak in its name; and nobody can talk a party to death.
#[test]
fn nobody_speaks_as_the_leader_or_without_end() {
    let server = server("");
    let [mut alpha, mut bravo, mut carol] = friends(&server, ["Alpha", "Bravo", "Carol"]);
    alpha.join(PARTY, "");
    for player in [&mut bravo, &mut carol] {
        alpha.invite(player, PARTY);
        let (token, _) = player.accept(&alpha);
        player.join(PARTY, &token);
    }
    bravo.send(&format!("PRIVMSG {PARTY} ::Alpha!u@local PRIVMSG {PARTY} :go {GAME}"));
    assert!(carol.until(" PRIVMSG ").starts_with(":Bravo!u@local PRIVMSG "));
    bravo.send(&format!("PRIVMSG {PARTY} :{}", "x".repeat(401)));
    bravo.send(&format!("PRIVMSG {PARTY} :{}", "x".repeat(400)));
    assert!(carol.until(" PRIVMSG ").ends_with(&format!(":{}", "x".repeat(400))), "a longer one is dropped");
    // A line within a line ends the connection.
    let line = format!("PRIVMSG {PARTY} :x\n:Alpha!u@local PRIVMSG {PARTY} :go {GAME}\r\n");
    bravo.chat.send_raw(line.as_bytes()).unwrap();
    let heard = carol.chat.until(&format!("Bravo!u@local PART {PARTY}")).unwrap();
    assert!(!heard.iter().any(|line| line.contains(" PRIVMSG ")), "{heard:?}");
    let mut bravo = Player::enter(&server, "Bravo");
    assert_eq!(bravo.join(PARTY, ""), "@Alpha Carol Bravo");
    for _ in 0..200 {
        if bravo.chat.send(&format!("PRIVMSG {PARTY} :{}", "x".repeat(400))).is_err() {
            break;
        }
    }
    let heard = carol.chat.until(&format!("Bravo!u@local PART {PARTY}")).unwrap();
    assert!(heard.len() < 60, "{}", heard.len());
    alpha.send(&format!("PRIVMSG {PARTY} :quiet now"));
    assert!(carol.until(" PRIVMSG ").ends_with(" :quiet now"));
}

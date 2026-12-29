// SPDX-License-Identifier: MIT
//! What a player does with an account over time, from the outside: another name, another password, other devices.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Browser, KEY, LOBBY, Server, TITLE, run, text};
use sha2::{Digest, Sha256};
use warriorspy_client::{Channel, Chat};
use warriorspy_proto::channel::{Status, op};

/// For tests with more sign-ins than a player has.
const OFTEN: &str = "handshakes_per_ip=1000\naccounts_per_hour=1000";
const PASSWORD: &str = "Secret12";

fn number(server: &Server, nick: &str) -> String {
    server.ask(op::LOGIN, nick, PASSWORD).text(0)
}

/// The friends list a player is sent next, one line per entry.
fn list(player: &mut Chat) -> Vec<String> {
    let mut lines = player.until(" 821 ").unwrap();
    lines.retain(|line| line.contains(" 820 "));
    lines
}

/// Stores `data` as the account's save.
fn save(server: &Server, nick: &str, data: &[u8]) {
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    let (size, sha) = (data.len().to_string(), Sha256::digest(data));
    let text = [TITLE, nick, PASSWORD, &size].map(str::as_bytes);
    let mut fields: Vec<&[u8]> = text.to_vec();
    fields.extend([&sha[..], b"linux", b"0.3.0", b"ALPHA", b"1"]);
    assert_eq!(channel.request(op::CLOUD_UPLOAD, &fields).unwrap().status, 0);
    channel.send(data).unwrap();
    assert_eq!(channel.reply().unwrap().status, 0);
}

#[test]
fn after_a_change_of_name_everything_goes_on() {
    let server = Server::start(OFTEN);
    for nick in ["Alpha", "Bravo", "Charlie"] {
        assert_eq!(server.register(nick, PASSWORD).status, 0);
    }
    let id = number(&server, "Alpha");
    let mut bravo = server.player("Bravo", PASSWORD);
    list(&mut bravo);
    let mut alpha = server.player("Alpha", PASSWORD);
    list(&mut alpha);
    alpha.send("FRIEND ADD Bravo").unwrap();
    list(&mut bravo);
    bravo.send(&format!("FRIEND ACCEPT {id}")).unwrap();
    assert!(list(&mut bravo)[0].contains(" Alpha 1 "), "friends, and online");
    list(&mut alpha);
    list(&mut alpha);
    let room = format!("{LOBBY}!Mabcdefgh0M");
    alpha.send(&format!("JOIN {room} ")).unwrap();
    alpha.until(" 366 ").unwrap();
    list(&mut bravo);
    let mut web = Browser::sign_in(&server, "alpha", PASSWORD);
    save(&server, "Alpha", b"a profile");

    // Another name.
    let page = web.post(&server, "/account/name", &[("nick", "Delta"), ("password", "wrong")]);
    assert!(page.contains("The current password is wrong"));
    let page = web.post(&server, "/account/name", &[("nick", "bravo"), ("password", PASSWORD)]);
    assert!(page.contains("That username is taken"));
    let page = web.post(&server, "/account/name", &[("nick", "Delta"), ("password", PASSWORD)]);
    assert!(page.contains("nobody else can take the old one, Alpha"), "{page}");
    assert!(page.contains(r#"<dd class="nick">Delta</dd>"#), "the browser stays signed in");

    // The open game connection goes on under the old name, and so do its room and invites.
    bravo.send("FRIENDS").unwrap(); // no new list by itself: nothing in it changed
    assert!(list(&mut bravo)[0].contains(" Alpha "), "as the room's host is listed");
    let other = number(&server, "Bravo");
    alpha.send(&format!("INVITE {other}")).unwrap();
    list(&mut bravo);
    bravo.send(&format!("ANSWER {id} 1")).unwrap();
    let token = bravo.until(" 823 ").unwrap().pop().unwrap();
    let words: Vec<&str> = token.split(' ').collect();
    assert_eq!(words[4], "Alpha");
    bravo.send(&format!("JOIN {room} {}", words[5])).unwrap();
    assert!(!bravo.until(" 366 ").unwrap().iter().any(|line| line.contains(" 475 ")));

    // The next sign-in has the new name, with either one.
    drop(alpha);
    loop {
        if list(&mut bravo)[0].contains(" Delta 0 ") {
            break;
        }
    }
    for nick in ["alpha", "DELTA"] {
        let reply = server.ask(op::LOGIN, nick, PASSWORD);
        assert_eq!((reply.status, reply.text(0), reply.text(1)), (0, id.clone(), "Delta".into()), "{nick}");
    }
    // The cross-save is the account's, whatever it is called.
    for nick in ["Alpha", "Delta"] {
        let info = server.ask(op::CLOUD_INFO, nick, PASSWORD);
        assert_eq!((info.status, info.text(0), info.text(1)), (0, "1".into(), "9".into()), "{nick}");
    }
    let _delta = server.player("alpha", PASSWORD);
    assert!(list(&mut bravo)[0].contains(" Delta 1 "));

    // Nobody else gets the old one: not in the game, on the website or as a guest.
    assert_eq!(server.register("ALPHA", PASSWORD).status, Status::Taken as u8);
    let mut charlie = Browser::sign_in(&server, "Charlie", PASSWORD);
    let page = charlie.post(&server, "/account/name", &[("nick", "Alpha"), ("password", PASSWORD)]);
    assert!(page.contains("That username is taken"));
    let made = run(server.folder.path(), &["admin", "server.ini", "create", "Alpha"], "Another12\n");
    assert!(!made.status.success() && text(&made).contains("taken"));

    // The next change waits, but not one of the case only.
    let page = web.post(&server, "/account/name", &[("nick", "Echo"), ("password", PASSWORD)]);
    assert!(page.contains("You changed your username recently"));
    let page = web.post(&server, "/account/name", &[("nick", "dElTa"), ("password", "wrong")]);
    assert!(page.contains("The current password is wrong"));
    let page = web.post(&server, "/account/name", &[("nick", "dElTa"), ("password", PASSWORD)]);
    assert!(page.contains("The spelling of your username was changed") && page.contains(">dElTa</dd>"));
    let page = web.post(&server, "/account/name", &[("nick", "dElTa"), ("password", PASSWORD)]);
    assert!(page.contains("That is your username already"));
    assert_eq!(server.ask(op::LOGIN, "delta", PASSWORD).text(1), "dElTa");
}

#[test]
fn an_administrator_changes_a_name() {
    let server = Server::start(OFTEN);
    for nick in ["Alpha", "Boss"] {
        server.register(nick, PASSWORD);
    }
    let id = number(&server, "Alpha");
    assert!(server.command(&["admin", "server.ini", "grant", "Boss"]).status.success());
    let mut boss = Browser::sign_in(&server, "Boss", PASSWORD);
    boss.get(&server, "/admin");
    let page = boss.post(&server, "/admin/account", &[("id", &id), ("do", "rename"), ("nick", "Zulu")]);
    assert!(page.contains("The account was renamed") && page.contains("Alpha (until "), "{page}");
    assert_eq!(server.register("Alpha", PASSWORD).status, Status::Taken as u8);
    // The player may still choose a name of their own, also the old one.
    let mut web = Browser::sign_in(&server, "Zulu", PASSWORD);
    let page = web.post(&server, "/account/name", &[("nick", "Alpha"), ("password", PASSWORD)]);
    assert!(page.contains("the old one, Zulu"), "{page}");
}

#[test]
fn play_time_counts_while_signed_in() {
    let mut server = Server::start(OFTEN);
    server.register("Alpha", PASSWORD);
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs().cast_signed();
    let mut alpha = server.player("Alpha", PASSWORD);
    list(&mut alpha);
    std::thread::sleep(std::time::Duration::from_millis(2300));
    drop(alpha);
    // A guest has no account to count for.
    let mut guest = Chat::connect(&server.endpoints, TITLE, KEY).unwrap();
    guest.send("NICK guest1").unwrap();
    let alpha = server.player("Alpha", PASSWORD);
    std::thread::sleep(std::time::Duration::from_millis(1200));
    assert!(server.stop(), "what is not written down yet is on the way out");
    drop(alpha);
    let store = warriorspy::core::store::Store::connect_read_only(&server.path("accounts.sqlite3")).unwrap();
    let records = store.played(1).unwrap();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.title, TITLE);
    assert!((3..=6).contains(&record.seconds), "{record:?}");
    assert!((started..=started + 3).contains(&record.first) && record.last >= record.first + 3, "{record:?}");
}

/// The devices on the account page: name and the value of its button.
fn devices(page: &str) -> Vec<(String, String)> {
    let rows = page.split("<tr><td data-name=\"Device\">").skip(1);
    rows.map(|row| {
        let value = row.split_once("name=\"device\" value=\"").unwrap().1.split('"').next().unwrap();
        (row.split('<').next().unwrap().to_owned(), value.to_owned())
    })
    .collect()
}

#[test]
fn a_device_stays_signed_in_until_it_is_signed_out() {
    let server = Server::start(OFTEN);
    let denied = |key: &[u8]| server.with_key(op::LOGIN, key).status == Status::Denied as u8;
    for nick in ["Alpha", "Bravo"] {
        server.register(nick, PASSWORD);
    }
    let id = number(&server, "Alpha");
    let (pc, vita) = (server.key("ALPHA", PASSWORD, "Linux PC"), server.key("Alpha", PASSWORD, "PS Vita"));
    let other = server.key("Bravo", PASSWORD, "Linux PC");
    for key in [&pc, &vita] {
        let reply = server.with_key(op::LOGIN, key);
        assert_eq!((reply.status, reply.text(0), reply.text(1)), (0, id.clone(), "Alpha".into()));
        assert_eq!(server.with_key(op::CLOUD_INFO, key).status, 0, "cross-save too");
    }
    assert_eq!(server.with_key(op::LOGIN, &[7; 31]).status, Status::BadRequest as u8);
    assert_eq!(server.with_key(op::CREATE, &pc).status, Status::BadRequest as u8);
    assert_eq!(server.with_key(op::KEY, &pc).status, Status::BadRequest as u8);

    // Another name is nothing to a key.
    let mut web = Browser::sign_in(&server, "alpha", PASSWORD);
    let page = web.post(&server, "/account/name", &[("nick", "Delta"), ("password", PASSWORD)]);
    let shown = devices(&page);
    assert_eq!(shown.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["PS Vita", "Linux PC"]);
    assert_eq!(server.with_key(op::LOGIN, &pc).text(1), "Delta");

    // Signed out on the website: the connection ends, and the key; the other device's stay.
    let (mut on_pc, mut on_bravo) = (server.device(&pc), server.device(&other));
    let page = web.post(&server, "/account/devices", &[("device", &shown[1].1)]);
    assert!(page.contains("The device was signed out") && devices(&page).len() == 1);
    assert!(on_pc.until(" 999 ").is_err() && denied(&pc));
    let mut on_vita = server.device(&vita);
    list(&mut on_vita);
    // Nobody signs out what is not theirs.
    let mut stranger = Browser::sign_in(&server, "Bravo", PASSWORD);
    stranger.post(&server, "/account/devices", &[("device", &shown[0].1)]);
    assert!(!denied(&vita));

    // Given back.
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    assert_eq!(channel.request(op::END_KEY, &[TITLE.as_bytes(), &vita]).unwrap().status, 0);
    assert!(on_vita.until(" 999 ").is_err() && denied(&vita));
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    assert_eq!(channel.request(op::END_KEY, &[TITLE.as_bytes(), &vita]).unwrap().status, 0, "it tells nothing");

    // Everywhere, but not this browser.
    let pc = server.key("Delta", PASSWORD, "Linux PC");
    let mut second = Browser::sign_in(&server, "delta", PASSWORD);
    let page = web.post(&server, "/account/devices", &[("device", "all")]);
    assert!(page.contains("They need the password to sign in again") && page.contains("No device remembers"));
    assert!(denied(&pc) && !second.get(&server, "/account").contains("Your account"));

    // A new password.
    let pc = server.key("Delta", PASSWORD, "Linux PC");
    let mut on_pc = server.device(&pc);
    list(&mut on_pc);
    let new = [("current", PASSWORD), ("new", "Another12"), ("confirm", "Another12")];
    let page = web.post(&server, "/account/password", &new);
    assert!(page.contains("Your password was changed"), "{page}");
    assert!(on_pc.until(" 999 ").is_err() && denied(&pc));

    // All the while the other account stayed.
    on_bravo.send("FRIENDS").unwrap();
    list(&mut on_bravo);
    let log = server.log();
    for key in [&pc, &vita, &other] {
        let hex: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
        assert!(!log.contains(&hex[..16]));
    }
}

#[test]
fn an_administrator_ends_the_keys_too() {
    let server = Server::start(OFTEN);
    for nick in ["Alpha", "Boss"] {
        server.register(nick, PASSWORD);
    }
    let id = number(&server, "Alpha");
    assert!(server.command(&["admin", "server.ini", "grant", "Boss"]).status.success());
    let mut boss = Browser::sign_in(&server, "Boss", PASSWORD);
    boss.get(&server, "/admin");
    for action in ["signout", "disable"] {
        let key = server.key("Alpha", PASSWORD, "Linux PC");
        let mut alpha = server.device(&key);
        boss.post(&server, "/admin/account", &[("id", &id), ("do", action)]);
        assert!(alpha.until(" 999 ").is_err());
        assert_eq!(server.with_key(op::LOGIN, &key).status, Status::Denied as u8, "{action}");
    }
    assert_eq!(server.ask(op::LOGIN, "Alpha", PASSWORD).status, Status::Suspended as u8);
    boss.post(&server, "/admin/account", &[("id", &id), ("do", "enable")]);
    let key = server.key("Alpha", PASSWORD, "Linux PC");
    let changed = run(server.folder.path(), &["admin", "server.ini", "password", "Alpha"], "Another12\n");
    assert!(changed.status.success());
    assert_eq!(server.with_key(op::LOGIN, &key).status, Status::Denied as u8);
}

#[test]
fn a_device_takes_its_own_place_again() {
    let server = Server::start(OFTEN);
    server.register("Alpha", PASSWORD);
    let (pc, vita) = (server.key("Alpha", PASSWORD, "Linux PC"), server.key("Alpha", PASSWORD, "PS Vita"));
    let mut asleep = server.device(&pc);
    list(&mut asleep);
    let mut awake = server.device(&pc);
    assert!(asleep.until(" 434 ").is_ok() && asleep.line().is_err(), "it hears why, if it still listens");
    awake.send("FRIENDS").unwrap();
    list(&mut awake);
    // Another device has to wait.
    let reply = server.with_key(op::LOGIN, &vita);
    let mut second = Chat::connect(&server.endpoints, TITLE, KEY).unwrap();
    assert!(second.sign_in(&reply.text(1), &reply.fields[2]).is_err());
    awake.send("FRIENDS").unwrap();
    list(&mut awake);
}

#[test]
fn new_names_follow_the_websites_rule_everywhere_and_old_ones_stay() {
    let mut server = Server::prepare(OFTEN);
    server.run();
    assert_eq!(server.register("Bill01", PASSWORD).status, 0);
    let id = number(&server, "Bill01");
    // A name from before the rule.
    server.stop();
    let db = rusqlite::Connection::open(server.path("accounts.sqlite3")).unwrap();
    db.execute("UPDATE accounts SET nick='old_[Bill]' WHERE id=?", [&id]).unwrap();
    server.run();
    assert_eq!(number(&server, "OLD_[bill]"), id);
    assert_eq!(server.register("Bill01", PASSWORD).status, 0);

    let refused = ["bad_name", "ab", "9lives", "abcdefghijklmnopq", "x", "BiII01", "bilIOl", "old_[BILL]"];
    for nick in refused {
        assert_eq!(server.register(nick, PASSWORD).status, Status::Taken as u8, "{nick}");
    }
    let mut web = Browser::sign_in(&server, "old_[bill]", PASSWORD);
    for nick in ["new_name", "ab", "9lives"] {
        let page = web.post(&server, "/account/name", &[("nick", nick), ("password", PASSWORD)]);
        assert!(page.contains("Use 3 to 16 letters and digits, starting with a letter"), "{nick}: {page}");
    }
    let page = web.post(&server, "/account/name", &[("nick", "BillOl"), ("password", PASSWORD)]);
    assert!(page.contains("That username is taken"), "{page}");
    let made = run(server.folder.path(), &["admin", "server.ini", "create", "BiIlOI"], "Another12\n");
    assert!(!made.status.success() && text(&made).contains("taken"));
    // The spelling of an old name may change, and a new one may be found.
    let page = web.post(&server, "/account/name", &[("nick", "Old_[Bill]"), ("password", PASSWORD)]);
    assert!(page.contains("The spelling of your username was changed"), "{page}");
    let page = web.post(&server, "/account/name", &[("nick", "OldBill"), ("password", PASSWORD)]);
    assert!(page.contains("Your username was changed"), "{page}");
    assert_eq!((number(&server, "oldbill"), number(&server, "old_[bill]")), (id.clone(), id));
}

// SPDX-License-Identifier: MIT
//! The website: the games with their open matches, players' pages, friends and privacy.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Browser, Server, TITLE};
use std::net::{SocketAddrV4, UdpSocket};
use std::time::Duration;
use warriorspy_client::activity::{Doing, Record, Secret};
use warriorspy_client::{Channel, Chat, host};
use warriorspy_proto::channel::op;

const PASSWORD: &str = "SECRET12";
/// Longer than the list of open games is kept.
const KEPT: Duration = Duration::from_millis(5200);

fn status(page: &str) -> &str {
    page.split(' ').nth(1).unwrap()
}

/// The part of an answer that says something: without the token of its forms.
fn body(page: &str) -> String {
    page.split_once("\r\n\r\n").unwrap().1.lines().filter(|line| !line.contains("csrf")).collect()
}

fn reports(server: &Server, title: &str, key: &[u8], values: &[(&str, &str)]) -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    socket.connect(SocketAddrV4::new(server.endpoints.ip, server.endpoints.master)).unwrap();
    // Of two hosts at one address with one instance the server takes the first for gone.
    let [high, low] = socket.local_addr().unwrap().port().to_be_bytes();
    host(&socket, key, [1, 2, high, low], &[&[("gamename", title)], values].concat()).unwrap();
    socket
}

/// A signed-in player of a title that uses the test game's accounts.
fn plays(server: &Server, title: &str, key: &[u8], nick: &str) -> Chat {
    let (nick, password) = (nick.as_bytes(), PASSWORD.as_bytes());
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    let reply = channel.request(op::LOGIN, &[title.as_bytes(), nick, password]).unwrap();
    assert_eq!(reply.status, 0, "{}", reply.text(0));
    let mut chat = Chat::connect(&server.endpoints, title, key).unwrap();
    chat.sign_in(&reply.text(1), &reply.fields[2]).unwrap();
    chat
}

/// The same with a room of its own.
fn hosts(server: &Server, title: &str, key: &[u8], nick: &str, room: &str) -> Chat {
    let mut chat = plays(server, title, key, nick);
    chat.send(&format!("JOIN #GSP!{title}!{room} ")).unwrap();
    chat.until(" 366 ").unwrap();
    chat
}

fn with_games(limits: &str) -> Server {
    Server::start(&format!(
        "web_requests=1000\n{limits}\n[title:rerun]\nkey=RERUN1\naccounts={TITLE}\nregion=Faroe Islands\n\
         [title:fswps2pal]\nkey=FSW1\naccounts={TITLE}\nnewest_only=0\n\
         [title:fswth]\nkey=FSW2\naccounts={TITLE}\nnewest_only=0\n\
         [title:other]\nkey=OTHER1\nlabel=Somebody else's"
    ))
}

#[test]
fn the_games() {
    let server = with_games("");
    let mut web = Browser::default();
    for path in ["/", "/games"] {
        let page = web.get(&server, path);
        assert_eq!(status(&page), "200");
        for link in ["/games/rerun", "/games/full-spectrum-warrior", "/games/ten-hammers"] {
            assert!(page.contains(&format!("href=\"{link}\"")), "{path}: {link}");
        }
        assert!(
            page.contains("https://github.com/FridiNaTor1/FSWLauncher") && page.contains("Nobody online right now")
        );
        assert!(!page.contains(">0 ") && !page.contains(" 0 "), "what there is none of is not said");
        assert!(page.contains("Cel Damage") && !page.contains("ReRun"), "the game's name, not the project's");
        assert!(page.contains("/games/rerun/icon.png?v=") && page.contains("/games/ten-hammers/icon.png?v="));
        assert!(page.contains("Coming soon") && !page.contains("github.com/FridiNaTor1/ReRun"), "no dead link");
        assert!(!page.contains("Somebody else"), "other accounts");
        assert!(!page.to_lowercase().contains("gamespy") && !page.contains("<script") && !page.contains("style="));
        assert!(page.contains("Content-Security-Policy: default-src 'none'"));
    }
    let page = web.get(&server, "/games/rerun");
    assert!(page.contains("16 achievements") && page.contains("Nobody has a game open right now."));
    assert!(page.contains("/games/rerun/toon_star.png") && page.contains("Region: Faroe Islands."));
    assert!(page.contains("http-equiv=\"refresh\"") && page.contains("?refresh=off#open"));
    assert!(!web.get(&server, "/games/rerun?refresh=off").contains("http-equiv=\"refresh\""));
    for text in ["with <b>ReRun</b>, an open-source project", "not affiliated with the game's owners"] {
        assert!(page.contains(text), "{text}: {page}");
    }
    let page = web.get(&server, "/games/full-spectrum-warrior");
    assert!(
        page.contains("with <a href=\"https://github.com/FridiNaTor1/FSWLauncher\" rel=\"noopener\">FSWLauncher</a>")
    );
    assert!(!page.contains("achievement") && page.contains("Source code") && page.contains("Download"));
    for path in ["/games/rerun/toon_star.png", "/games/rerun/icon.png?v=1", "/games/ten-hammers/icon.png"] {
        let picture = web.get(&server, path);
        assert!(picture.contains("Content-Type: image/png") && picture.contains("max-age=86400"), "{path}");
    }
    for missing in
        ["/games/", "/games/other", "/games/x", "/games/rerun/x.png", "/games/rerun/toon_star", "/player/", "/x"]
    {
        assert_eq!(status(&web.get(&server, missing)), "404", "{missing}");
    }
    for path in ["/games", "/games/rerun", "/player/Alpha"] {
        assert_eq!(status(&web.post(&server, path, &[])), "405", "{path}");
    }
}

#[test]
fn open_games() {
    let server = with_games("");
    for nick in ["Alpha", "Bravo", "Charlie", "Delta"] {
        server.register(nick, PASSWORD);
    }
    let _players = [
        hosts(&server, "rerun", b"RERUN1", "Alpha", "room1"),
        hosts(&server, "rerun", b"RERUN1", "Bravo", "room2"),
        hosts(&server, "fswps2pal", b"FSW1", "Charlie", "M12345678M"),
        hosts(&server, "fswth", b"FSW2", "Delta", "M12345678M"),
    ];
    let rerun = |name: &'static str, more: &[(&'static str, &'static str)]| {
        let usual = [("hostname", name), ("version", "0.1.0+ab12"), ("gametype", "race"), ("maxplayers", "10")];
        reports(&server, "rerun", b"RERUN1", &[&usual[..], more].concat())
    };
    let _games = [
        rerun("Alpha", &[("numplayers", "3"), ("bots", "4"), ("running", "1"), ("rules", "overdrive")]),
        rerun("Bravo", &[("numplayers", "2"), ("password", "1"), ("content", "xbox"), ("room", "SECRETROOM")]),
        // Nobody of that name plays.
        rerun("<b>Admin</b>", &[("numplayers", "4000000000"), ("mapname", "<script>"), ("version", "<i>")]),
        rerun("Zulu", &[("numplayers", "1"), ("private", "1")]),
        reports(
            &server,
            "fswps2pal",
            b"FSW1",
            &[
                ("hostname", "Charlie"),
                ("numplayers", "1"),
                ("maxplayers", "2"),
                ("mapname", "-1275377685,0,1,1,Charlie"),
            ],
        ),
        reports(&server, "fswth", b"FSW2", &[("hostname", "Delta"), ("mapname", "5,0,0,0,1f;ab12;3;8;21;<u>")]),
    ];
    let mut web = Browser::default();
    let page = web.get(&server, "/games/rerun");
    let has = |text: &str| assert!(page.contains(text), "{text}: {page}");
    has("<b>2</b> players online");
    has("<b>3</b> open games");
    has("<b>1</b> match running");
    has("And 1 private game, only for invited players. * original Xbox content.");
    has(">3 / 10 + 4 computers<");
    has(">Overdrive<");
    has(">0.1.0<");
    has("Bravo <span class=\"tag\">Password</span>");
    has(">10 / 10<");
    for hidden in ["Admin", "Zulu", "SECRETROOM", "127.0.0.1", "<script", "<i>", "4000000000"] {
        assert!(!page.contains(hidden), "{hidden}: {page}");
    }
    let (locked, playing) = (page.find("Bravo").unwrap(), page.find("Alpha").unwrap());
    assert!(locked < playing, "whom one can join comes first");
    let page = web.get(&server, "/games/full-spectrum-warrior");
    for text in [">Charlie <span class=\"tag\">Password", ">1 / 2<", ">Chapter 1<", ">Co-op<", "<b>1</b> open game<"] {
        assert!(page.contains(text), "{text}: {page}");
    }
    assert!(!page.contains("data-name=\"Version\""), "no column that says nothing");
    let page = web.get(&server, "/games/ten-hammers");
    assert!(page.contains(">3 / 8<") && page.contains(">Versus<") && !page.contains("<u>"), "{page}");
    assert!(web.get(&server, "/games").contains("2 players online, 3 open games"));
}

#[test]
fn hundreds_of_open_games() {
    let server = with_games("hosts_per_ip=500\nudp_packets_per_ip=100000");
    server.register("Alpha", PASSWORD);
    let _alpha = plays(&server, "rerun", b"RERUN1", "Alpha");
    let mut web = Browser::default();
    assert!(web.get(&server, "/games/rerun").contains("Nobody has a game open"));
    let _games: Vec<_> = (0..120)
        .map(|_| {
            reports(&server, "rerun", b"RERUN1", &[("hostname", "Alpha"), ("numplayers", "1"), ("maxplayers", "8")])
        })
        .collect();
    std::thread::sleep(KEPT);
    let rows = |page: &str| page.matches("data-name=\"Players\"").count();
    let page = web.get(&server, "/games/rerun");
    assert!(rows(&page) == 50 && page.contains("Page 1 of 3") && page.contains("?page=1#open"), "{page}");
    let page = web.get(&server, "/games/rerun?page=99&refresh=off");
    assert!(
        rows(&page) == 20 && page.contains("Page 3 of 3") && page.contains("?page=1&amp;refresh=off#open"),
        "{page}"
    );
    assert_eq!(rows(&web.get(&server, "/games/rerun?page=x")), 50);
    // What came after is on the page only when the list is made again.
    let _late =
        reports(&server, "rerun", b"RERUN1", &[("hostname", "Alpha"), ("numplayers", "1"), ("maxplayers", "8")]);
    assert!(web.get(&server, "/games/rerun").contains("<b>120</b> open games"));
    std::thread::sleep(KEPT);
    assert!(web.get(&server, "/games/rerun").contains("<b>121</b> open games"));
}

#[test]
fn friends_and_what_they_play() {
    let server = with_games("friend_ops=100");
    for nick in ["Alpha", "Bravo", "Charlie"] {
        server.register(nick, PASSWORD);
    }
    let [mut alpha, mut bravo, mut charlie] =
        ["Alpha", "Bravo", "Charlie"].map(|nick| Browser::sign_in(&server, nick, PASSWORD));
    let mut guest = Browser::default();
    assert!(guest.get(&server, "/friends").contains("Location: /login"));

    // A page that is not for one looks like one that does not exist.
    let (hidden, missing) = (bravo.get(&server, "/player/Alpha"), bravo.get(&server, "/player/Nobody"));
    assert_eq!((status(&hidden), body(&hidden)), ("404", body(&missing)));
    assert_eq!(body(&guest.get(&server, "/player/Alpha")), body(&guest.get(&server, "/player/%3Cb%3E")));

    // Only with the form's token.
    let page = alpha.send(&server, "POST", "/friends", "nick=Bravo&what=add");
    assert_eq!(status(&page), "403");
    alpha.get(&server, "/friends");
    let unknown = alpha.post(&server, "/friends", &[("nick", "Nobody"), ("what", "add")]);
    assert!(status(&unknown) == "400" && unknown.contains("no such player"));
    assert!(alpha.post(&server, "/friends", &[("nick", "alpha"), ("what", "add")]).contains("That is you."));
    let page = alpha.post(&server, "/friends", &[("nick", "%22%3E%3Cb%3E"), ("what", "add")]);
    assert!(page.contains("&quot;&gt;&lt;b&gt;") && !page.contains("<b>"));
    let page = alpha.post(&server, "/friends", &[("nick", "bravo"), ("what", "add")]);
    assert!(page.contains("Your request was sent.") && page.contains("Take back"), "{page}");
    let id_of = |page: &str| {
        let id = page.split_once("name=\"id\" value=\"").unwrap().1;
        id.split('"').next().unwrap().to_owned()
    };
    let page = bravo.get(&server, "/friends");
    assert!(page.contains("Requests to you") && page.contains("Alpha"));
    let alphas = id_of(&page);
    let page = bravo.post(&server, "/friends", &[("id", &alphas), ("what", "accept")]);
    assert!(page.contains("You are friends now.") && page.contains("href=\"/player/Alpha\""));
    assert!(bravo.post(&server, "/friends", &[("id", &alphas), ("what", "accept")]).contains("changed meanwhile"));

    let key: [u8; 32] = server.key("Alpha", PASSWORD, "a device").try_into().unwrap();
    let channel = || Channel::connect(&server.endpoints, None).unwrap();
    channel().playing("rerun", &key, Doing::Match, "race", "dw_DS2_Arena").unwrap();
    let records = [Record { number: 1, earned: 1_700_000_000, progress: 1 }];
    channel().achievements("rerun", Secret::Key(&key), &records).unwrap();
    let page = bravo.get(&server, "/player/alpha");
    for text in ["Playing <b>Cel Damage</b>", "less than a minute", "Achievements: 1 of 16", "Earned 14 November 2023"]
    {
        assert!(page.contains(text), "{text}: {page}");
    }
    assert!(!page.contains("Add or manage friends") && !page.contains("SECRET"));
    let page = bravo.get(&server, "/player/Bravo");
    assert!(page.contains("Add or manage friends") && page.contains("Playing <b>Cel Damage</b>"), "{page}");
    assert!(bravo.get(&server, "/games/rerun").contains("href=\"/player/Alpha\""));
    assert!(!charlie.get(&server, "/games/rerun").contains("Alpha"));
    assert_eq!(status(&charlie.get(&server, "/player/Alpha")), "404");

    // Everybody, then nobody.
    let audience = |web: &mut Browser, who: &str| web.post(&server, "/account/privacy", &[("audience", who)]);
    assert!(audience(&mut alpha, "everybody").contains("Your choice was saved."));
    assert!(alpha.get(&server, "/account").contains("value=\"everybody\" checked"));
    assert_eq!(status(&audience(&mut alpha, "all")), "400");
    alpha.get(&server, "/account");
    assert!(guest.get(&server, "/player/Alpha").contains("Achievements: 1 of 16"));
    std::thread::sleep(KEPT);
    assert!(guest.get(&server, "/games/rerun").contains("href=\"/player/Alpha\""));
    audience(&mut alpha, "nobody");
    assert_eq!(status(&bravo.get(&server, "/player/Alpha")), "404");
    let page = bravo.get(&server, "/player/Bravo");
    assert!(page.contains("Shows nothing") && !page.contains("href=\"/player/Alpha\""));
    std::thread::sleep(KEPT);
    assert!(!guest.get(&server, "/games/rerun").contains("Alpha"));

    // Whoever is blocked gets the answer for a name that nobody has; a number alone tells nothing either.
    alpha.get(&server, "/account");
    audience(&mut alpha, "everybody");
    bravo.get(&server, "/friends");
    let page = bravo.post(&server, "/friends", &[("id", &alphas), ("what", "block")]);
    assert!(page.contains("The player was blocked") && page.contains("Unblock"), "{page}");
    assert_eq!(status(&alpha.get(&server, "/player/Bravo")), "404");
    assert_eq!(status(&bravo.get(&server, "/player/Alpha")), "404");
    alpha.get(&server, "/friends");
    let refused = alpha.post(&server, "/friends", &[("nick", "Bravo"), ("what", "add")]);
    assert_eq!(body(&refused).replace("Bravo", "Nobody"), body(&unknown).replace("bravo", "Nobody"));
    bravo.get(&server, "/friends");
    assert!(bravo.post(&server, "/friends", &[("id", &alphas), ("what", "unblock")]).contains("not blocked any more"));
    charlie.get(&server, "/friends");
    let (some, none) = (
        charlie.post(&server, "/friends", &[("id", &alphas), ("what", "block")]),
        charlie.post(&server, "/friends", &[("id", "987654"), ("what", "block")]),
    );
    assert_eq!((status(&some), body(&some)), ("400", body(&none)));
}

#[test]
fn too_many_friend_requests() {
    let server = with_games("friend_ops=1");
    server.register("Alpha", PASSWORD);
    let mut web = Browser::sign_in(&server, "Alpha", PASSWORD);
    let answers: Vec<String> = (0..12)
        .map(|_| status(&web.post(&server, "/friends", &[("nick", "Nobody"), ("what", "add")])).to_owned())
        .collect();
    assert_eq!((answers[0].as_str(), answers[11].as_str()), ("400", "429"));
}

/// A page brings its files along: they count less than pages.
#[test]
fn too_many_pages() {
    let server = Server::start("web_requests=1\n[title:rerun]\nkey=RERUN1\naccounts=testgame");
    let ask = |path: &str, times: usize| {
        let answer = |_| server.http(&format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n"));
        (0..times).map(answer).filter(|page| status(page) == "429").count()
    };
    assert_eq!(ask("/static/site.css", 30), 0);
    assert!(ask("/games/rerun", 12) >= 4);
}

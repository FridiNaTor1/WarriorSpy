// SPDX-License-Identifier: MIT
//! ReRun, the native port of Cel Damage: its achievements, and the progress that its profile keeps. A merge never
//! loses progress from another machine.

use super::about::{self, About, Achievement, OpenGame};
use super::{Access, Call, Defaults, TitleModule, generic::Generic};
use crate::Result;
use crate::core::clock;
use crate::core::store::achievements;
use rusqlite::{Connection, OptionalExtension, params};
use warriorspy_proto::channel::{Status, message};
use warriorspy_proto::qr2::Info;

pub struct ReRun;
const PROFILE: u8 = 130;
const PROFILE_BYTES: usize = (7 + 10 * 3) * 4;
const GET: u8 = 128;
const MERGE: u8 = 129;

macro_rules! achievement {
    ($number:literal, $id:literal, $title:literal, $text:literal, $goal:literal, $parts:literal) => {
        Achievement {
            number: $number,
            id: $id,
            title: $title,
            text: $text,
            grade: None,
            hidden: false,
            goal: $goal,
            parts: $parts,
            picture: include_bytes!(concat!("../../static/achievements/rerun/", $id, ".png")),
        }
    };
}

/// An arena by its level's name. Each edition of the game has its own two letters in front of the same names.
fn same_arena(word: &str, place: &str) -> bool {
    match (word.split_at_checked(3), place.split_at_checked(3)) {
        (Some((edition, word)), Some((_, place))) => {
            matches!(edition.as_bytes(), [a, b, b'_'] if a.is_ascii_alphabetic() && b.is_ascii_alphabetic())
                && word.eq_ignore_ascii_case(place)
        }
        _ => false,
    }
}

static ABOUT: About = About {
    slug: "rerun",
    text: "Cartoon cars with too many weapons: smash the others, race through gates or grab the flags, with up to 64 \
           players.",
    platforms: "Linux, Windows, macOS, Android",
    project: "ReRun",
    icon: include_bytes!("../../static/games/rerun.png"),
    coming_soon: true,
    repo: "https://github.com/FridiNaTor1/ReRun",
    download: "https://github.com/FridiNaTor1/ReRun/releases",
    modes: &[
        ("smacks", "Smack Attack"),
        ("race", "Gate Relay"),
        ("flags", "Flag Rally"),
        ("team-smacks", "Team Smack Attack"),
        ("team-race", "Team Gate Relay"),
        ("pickup", "52 Pickup"),
    ],
    places: &[
        ("dw_DS1_Arena", "Death Valley"),
        ("dw_DS2_Arena", "Wild Wooly West"),
        ("cf_DS4_Arena", "Mesa Madness"),
        ("cf_JG1_arena", "Swamp Stomp"),
        ("cf_JG2_Arena", "Temple of Boom"),
        ("cf_JG3_Arena", "Shmoe vs. the Volcano"),
        ("dw_TR1_Arena", "Bohemian Raspberry"),
        ("dw_TR2_Arena", "Monster Mosh"),
        ("cf_TR3_Arena", "Count's Castle"),
        ("dw_SP1_Arena", "Shooting Stars"),
        ("dw_SP2_arena", "Lunarcy"),
        ("dw_SP3_Arena", "Babbling 5"),
        ("rh_sp4_arena", "Boss Bash"),
    ],
    same_place: same_arena,
    achievements: &[
        achievement!(0, "toon_star", "Toon Star", "Win all levels in all modes", 36, 5),
        achievement!(1, "new_talent", "New Talent", "Win any level", 1, 0),
        achievement!(2, "smacker", "Smacker", "Win all levels in Smack Attack mode", 12, 5),
        achievement!(3, "speedster", "Speedster", "Win all levels in Gate Relay mode", 12, 5),
        achievement!(4, "collector", "Collector", "Win all levels in Flag Rally mode", 12, 5),
        achievement!(5, "finale", "Finale", "Win 12 different matches with a single character", 12, 45),
        achievement!(
            6,
            "be_the_boss",
            "Be The Boss",
            "Earn a first place finish in each Desert level in Smack Attack, Gate Relay and Flag Rally modes",
            9,
            5
        ),
        achievement!(
            7,
            "drifter",
            "Drifter",
            "Earn double smacks by damaging an opponent in Smack Attack while powersliding with the brake",
            1,
            0
        ),
        achievement!(8, "flipping_out", "Flipping Out", "Earn 10 boosts in one match by doing forward flips", 10, 0),
        achievement!(9, "dodgy", "Dodgy", "Dodge sideways 10 times in one match", 10, 0),
        achievement!(
            10,
            "steamroller",
            "Steamroller",
            "Flatten 3 different opponents in one Gate Relay race by dodging into them",
            3,
            0
        ),
        achievement!(
            11,
            "no_favorites",
            "No Favorites",
            "Win Smack Attack while getting points from at least 10 different weapons",
            10,
            0
        ),
        achievement!(
            12,
            "purist",
            "Purist",
            "Win Smack Attack while using only your character's favorite weapon",
            1,
            0
        ),
        achievement!(13, "nitro", "Nitro", "Win Gate Relay having used turbo boost 20 times", 20, 0),
        achievement!(
            14,
            "hoarder",
            "Hoarder",
            "Win Flag Rally with at least two captures of 3 or more flags at a time",
            2,
            0
        ),
        achievement!(
            15,
            "smart_coyote",
            "Smart Coyote",
            "In Death Valley, drop the 100 tonne weight on an opponent by shooting the nearby target with your Basic Attack",
            1,
            0
        ),
    ],
    avatars: true,
    notice: "The pictures are the trophies of Cel Damage HD. They belong to its owners, who have nothing to do with \
             this project.",
};

impl TitleModule for ReRun {
    fn defaults(&self, name: &str) -> Defaults {
        Defaults { label: "Cel Damage".into(), players: 64, newest_only: true, ..Generic.defaults(name) }
    }

    fn about(&self) -> &'static About {
        &ABOUT
    }

    fn open_game(&self, info: &Info) -> OpenGame {
        let is = |name: &str| about::value(info, name) == "1";
        let rules = match about::value(info, "rules") {
            "overdrive" => Some("Overdrive"),
            "xbox" => Some("Original Xbox"),
            _ => None,
        };
        OpenGame {
            mode: ABOUT.mode(about::value(info, "gametype")).into(),
            place: ABOUT.place(about::value(info, "mapname")).into(),
            notes: rules.into_iter().collect(),
            starred: about::value(info, "content") == "xbox",
            computers: info.contains_key(b"bots".as_slice()).then(|| about::number(info, "bots")),
            with_computers: is("computers"),
            running: Some(is("running")),
            version: about::version(about::value(info, "version")),
            locked: is("password"),
            private: is("private"),
            ..about::open_game(info)
        }
    }

    fn star(&self) -> &'static str {
        "original Xbox content"
    }

    fn tables(&self) -> &'static str {
        "CREATE TABLE IF NOT EXISTS title_rerun_profiles (
            account INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
            unlocked BLOB NOT NULL
        );"
    }

    fn parties(&self) -> bool {
        true
    }

    fn operations(&self, op: u8) -> Option<Access> {
        matches!(op, GET | MERGE | PROFILE).then_some(Access::Account)
    }

    fn operation(&self, call: Call<'_>) -> Result<Vec<u8>> {
        let Some(account) = call.account else { return Ok(vec![Status::Denied as u8]) };
        if !call.title.services.accounts {
            return Ok(vec![Status::Disabled as u8]);
        }
        apply(call.store.connection(), account.id, call.op, call.fields)
    }
}

fn apply(db: &Connection, account: i64, op: u8, fields: &[Vec<u8>]) -> Result<Vec<u8>> {
    let invalid = || Ok(vec![Status::BadRequest as u8]);
    match (op, fields) {
        (PROFILE, [progress]) if progress.len() == PROFILE_BYTES => {
            // All bits are positive: an unlocked item or a win. Read and
            // write in one transaction so another device cannot lose a win.
            let tx = db.unchecked_transaction()?;
            let old: Option<Vec<u8>> = tx
                .query_row("SELECT unlocked FROM title_rerun_profiles WHERE account=?", [account], |row| row.get(0))
                .optional()?;
            let mut merged = progress.clone();
            if let Some(existing) = &old {
                if existing.len() != PROFILE_BYTES {
                    return invalid();
                }
                for (byte, prior) in merged.iter_mut().zip(existing) {
                    *byte |= prior;
                }
            }
            // What is known already costs no write to the disk.
            if old.as_ref() != Some(&merged) {
                tx.execute(
                    "INSERT INTO title_rerun_profiles(account, unlocked) VALUES(?, ?)
                     ON CONFLICT(account) DO UPDATE SET unlocked=excluded.unlocked",
                    params![account, merged],
                )?;
            }
            tx.commit()?;
            return Ok(message(Status::Ok as u8, &[&merged]));
        }
        (GET, []) => {}
        (MERGE, [records, parts @ ..]) if parts.len() <= 1 => {
            let parts = parts.first().map(Vec::as_slice);
            if !achievements::merge(db, "rerun", &ABOUT, account, records, parts, clock::unix())? {
                return invalid();
            }
        }
        _ => return invalid(),
    }
    let (records, parts) = achievements::records(db, "rerun", &ABOUT, account)?;
    if parts.iter().any(|&byte| byte != 0) {
        Ok(message(Status::Ok as u8, &[&records, &parts]))
    } else {
        Ok(message(Status::Ok as u8, &[&records]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::test_store;

    fn row(id: u8, date: i64, progress: u32) -> Vec<u8> {
        [&[id][..], &date.to_be_bytes(), &progress.to_be_bytes()].concat()
    }

    #[test]
    fn an_open_lobby() {
        let info = |more: &[(&str, &str)]| -> Info {
            let all = [("hostname", "Fowl"), ("numplayers", "3"), ("maxplayers", "7"), ("content", "ps2")];
            all.iter().chain(more).map(|(name, value)| (name.as_bytes().to_vec(), value.as_bytes().to_vec())).collect()
        };
        let game = ReRun.open_game(&info(&[
            ("gametype", "race"),
            ("mapname", "DW_ds2_arena"),
            ("rules", "overdrive"),
            ("computers", "1"),
            ("version", "0.1.0+12ab"),
            ("running", "0"),
        ]));
        assert_eq!((game.host.as_str(), game.players, game.places), ("Fowl", 3, 7));
        assert_eq!(
            (game.mode.as_str(), game.place.as_str(), &game.notes[..]),
            ("Gate Relay", "Wild Wooly West", &["Overdrive"][..])
        );
        assert_eq!(
            (game.state(), game.version.as_str(), game.with_computers, game.computers),
            ("Waiting", "0.1.0", true, None)
        );
        assert!(!game.starred && !game.locked && !game.private && game.joinable());
        let game = ReRun.open_game(&info(&[
            ("content", "xbox"),
            ("password", "1"),
            ("running", "1"),
            ("bots", "4"),
            ("private", "1"),
        ]));
        assert!(game.starred && game.locked && game.private && !game.joinable());
        assert_eq!((game.state(), game.computers), ("Playing", Some(4)));
        for (word, name) in
            [("team-smacks", "Team Smack Attack"), ("team-race", "Team Gate Relay"), ("pickup", "52 Pickup")]
        {
            assert_eq!(ReRun.open_game(&info(&[("gametype", word)])).mode, name);
        }
        // Nonsense has no name.
        let game = ReRun.open_game(&info(&[
            ("mapname", "<script>"),
            ("gametype", "\u{1}"),
            ("version", "<b>"),
            ("numplayers", "-1"),
        ]));
        assert_eq!((game.mode.as_str(), game.place.as_str(), game.version.as_str(), game.players), ("", "", "", 0));
    }

    #[test]
    fn arenas_of_every_edition() {
        for (word, name) in [
            ("dw_DS1_Arena", "Death Valley"),
            ("rh_ds1_arena", "Death Valley"),
            ("rh_jg1_arena", "Swamp Stomp"),
            ("CF_DS4_ARENA", "Mesa Madness"),
            ("RH_SP4_arena", "Boss Bash"),
            ("dw_DS3_Arena", ""),
            ("ds1_arena", ""),
            ("12_ds1_arena", ""),
            ("dw_", ""),
            ("\u{e9}\u{e9}\u{e9}ds1_arena", ""),
            ("", ""),
        ] {
            assert_eq!(ABOUT.place(word), name, "{word}");
        }
        assert_eq!(ABOUT.places.len(), 13);
    }

    #[test]
    fn achievements_are_complete() {
        for (at, one) in ABOUT.achievements.iter().enumerate() {
            assert_eq!(usize::from(one.number), at);
            assert!(one.picture.starts_with(b"\x89PNG") && one.goal > 0 && !one.text.is_empty(), "{}", one.id);
        }
        assert_eq!((ABOUT.achievements.len(), ABOUT.parts()), (16, 70));
    }

    #[test]
    fn profile_union_is_separate_per_account() {
        let mut store = test_store();
        store.add_tables(ReRun.tables()).unwrap();
        let verifier = Verifier::new(b"LocalTestOnly", scheme(4)).unwrap();
        let id = store.create("rerun", "LocalOne", &verifier, Letters::AnyCase).unwrap().unwrap();
        let other = store.create("rerun", "LocalTwo", &verifier, Letters::AnyCase).unwrap().unwrap();
        let db = store.connection();
        let put = |who, bytes| apply(db, who, PROFILE, &[bytes]).unwrap();
        let ok = |value| message(Status::Ok as u8, &[&[value; PROFILE_BYTES]]);
        assert_eq!(put(id, vec![1; PROFILE_BYTES]), ok(1));
        assert_eq!(put(id, vec![2; PROFILE_BYTES]), ok(3));
        assert_eq!(put(id, vec![255; PROFILE_BYTES - 1]), vec![Status::BadRequest as u8]);
        assert_eq!(put(id, vec![0; PROFILE_BYTES]), ok(3));
        assert_eq!(put(other, vec![0; PROFILE_BYTES]), ok(0));
    }

    #[test]
    fn merge_is_atomic_per_account_and_never_loses_an_earlier_date() {
        let mut store = test_store();
        store.add_tables(ReRun.tables()).unwrap();
        let verifier = Verifier::new(b"LocalTestOnly", scheme(4)).unwrap();
        let id = store.create("rerun", "LocalOne", &verifier, Letters::AnyCase).unwrap().unwrap();
        let other = store.create("rerun", "LocalTwo", &verifier, Letters::AnyCase).unwrap().unwrap();
        let db = store.connection();
        let put = |bytes| apply(db, id, MERGE, &[bytes]).unwrap();
        let get = |who| apply(db, who, GET, &[]).unwrap();
        let ok = |bytes: Vec<u8>| message(Status::Ok as u8, &[&bytes]);
        assert_eq!(put(row(15, 0, 3)), ok(row(15, 0, 3)));
        assert_eq!(put(row(15, 400, 1)), ok(row(15, 400, 3)));
        assert_eq!(put(row(15, 300, 2)), ok(row(15, 300, 3)));
        assert_eq!(put(row(15, 0, 9)), ok(row(15, 300, 9)));
        assert_eq!(put(row(15, 500, 9)), ok(row(15, 300, 9)));
        for bad in [vec![1], row(16, 1, 0), row(1, -1, 0), [row(0, 1, 1), row(0, 1, 2)].concat()] {
            assert_eq!(put(bad), vec![Status::BadRequest as u8]);
        }
        assert_eq!(get(id), ok(row(15, 300, 9)));
        assert_eq!(get(other), ok(vec![]));
        let wins = row(5, 0, 1);
        let mut masks = vec![0; 70];
        masks[64] = 1;
        apply(db, other, MERGE, &[wins.clone(), masks.clone()]).unwrap();
        masks[64] = 2;
        apply(db, other, MERGE, &[wins.clone(), masks.clone()]).unwrap();
        masks[64] = 3;
        let merged = message(Status::Ok as u8, &[&wins, &masks]);
        assert_eq!(get(other), merged);
        assert_eq!(apply(db, other, MERGE, &[wins]).unwrap(), merged);
    }
}

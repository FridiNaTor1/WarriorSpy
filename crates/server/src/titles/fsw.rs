// SPDX-License-Identifier: MIT
//! Full Spectrum Warrior (the native port): two-player co-op, the PS2 PAL version's protocol name; and Ten Hammers,
//! which the same releases bring.

use super::about::{self, About, OpenGame};
use super::{Defaults, Services, TitleModule, generic::Generic};
use crate::core::versions::Version;
use warriorspy_proto::qr2::Info;

/// The title's protocol name. Every install of the port uses it, whatever disc the data came from.
pub const PAL: &str = "fswps2pal";

/// The second game's.
pub const TEN_HAMMERS: &str = "fswth";

/// Both games' releases.
const RELEASES: &str = "https://api.github.com/repos/FridiNaTor1/FSWLauncher/releases?per_page=30";
/// The launcher finds an update by this file: a release without it cannot be asked for.
const MANIFEST: &str = "FSWLauncher-update.json";

/// Plays both games.
const PROJECT: &str = "FSWLauncher";
const REPO: &str = "https://github.com/FridiNaTor1/FSWLauncher";
const DOWNLOAD: &str = "https://github.com/FridiNaTor1/FSWLauncher/releases";

static WARRIOR: About = About {
    slug: "full-spectrum-warrior",
    text: "Lead two fire teams through the streets of Zekistan, alone or with a friend: one team each.",
    platforms: "Linux, Windows, macOS, Android, PlayStation Vita, Meta Quest",
    project: PROJECT,
    repo: REPO,
    download: DOWNLOAD,
    icon: include_bytes!("../../static/games/full-spectrum-warrior.png"),
    places: &[
        ("Chapter1_1", "Chapter 1"),
        ("Chapter1_2", "Chapter 2"),
        ("Chapter2_1", "Chapter 3"),
        ("Chapter2_2", "Chapter 4"),
        ("Chapter3_1", "Chapter 5"),
        ("Chapter3_2", "Chapter 6"),
        ("Chapter4_1", "Chapter 7"),
        ("Chapter4_2", "Chapter 8"),
        ("Chapter5_1", "Chapter 9"),
        ("Chapter6_1", "Chapter 10"),
        ("Chapter6_2", "Chapter 11"),
        ("Epilogue1", "Epilogue 1"),
        ("Epilogue2", "Epilogue 2"),
        ("Epilogue3", "Epilogue 3"),
    ],
    ..About::NOTHING
};

static HAMMERS: About = About {
    slug: "ten-hammers",
    text: "The second game: more teams, vehicles and a bigger war, in co-op or against each other with up to eight \
           players.",
    platforms: "Linux, Windows, macOS, Android, PlayStation Vita",
    project: PROJECT,
    repo: REPO,
    download: DOWNLOAD,
    icon: include_bytes!("../../static/games/ten-hammers.png"),
    places: &[
        ("AC_artscenter", "Arts Center"),
        ("AC_MPartscenter", "Arts Center"),
        ("BD_startbusdepot", "Bus Depot, start"),
        ("BD_endbusdepot", "Bus Depot, end"),
        ("BD_MPbusdepot", "Bus Depot"),
        ("BD_MPendbusdepot", "Bus Depot, end"),
        ("BH_oldtownbathhouse", "Bathhouse"),
        ("BH_MPOldtownbathhouse", "Bathhouse"),
        ("BR_bridge", "Bridge"),
        ("HB_houseboats", "House Boats"),
        ("MO_startmonastery", "Monastery, start"),
        ("MO_endmonastery", "Monastery, end"),
        ("MO_MPStartmonastery", "Monastery, start"),
        ("MO_MPmonastery", "Monastery"),
        ("OT_oldtownridealong", "Old Town"),
        ("PA_parliament", "Parliament"),
        ("PA_MPparliament", "Parliament"),
        ("PR_projectsridealong", "Projects"),
        ("PR_MPprojectsridealong", "Projects"),
        ("SR_suburbanridealong", "Suburbs"),
    ],
    ..About::NOTHING
};

/// What both games put into `mapname`: the level's checksum as a signed number, a number, the difficulty, whether it
/// is private, and a text.
struct Map<'a> {
    level: u32,
    private: bool,
    text: &'a str,
}

fn map(info: &Info) -> Option<Map<'_>> {
    let mut parts = about::value(info, "mapname").splitn(5, ',');
    let level: i32 = parts.next()?.parse().ok()?;
    let private = parts.nth(2)? == "1";
    Some(Map { level: level.cast_unsigned(), private, text: parts.next()? })
}

pub struct FullSpectrumWarrior;

impl TitleModule for FullSpectrumWarrior {
    fn defaults(&self, name: &str) -> Defaults {
        Defaults {
            label: "Full Spectrum Warrior".into(),
            services: Services::ALL,
            players: 2,
            listed_players: Some(2),
            guests: Some("fswps2".into()),
            // Raise it to the release that changes what older builds can no longer play with: the co-op protocol
            // version (fsw/network/compat.h), the content tag or the account channel. `[title:fswps2pal] minimum=`
            // does the same without a server release.
            minimum: Version([0, 0, 0, 0]),
            small_letters: Version([0, 1, 4, 0]),
            releases: Some(RELEASES.into()),
            release_file: MANIFEST.into(),
            newest_only: true,
            outdated_news: "This version of Full Spectrum Warrior is too old for WarriorSpy. \
                            Update the game to play online."
                .into(),
            ..Generic.defaults(name)
        }
    }

    fn about(&self) -> &'static About {
        &WARRIOR
    }

    fn open_game(&self, info: &Info) -> OpenGame {
        let map = map(info);
        OpenGame {
            mode: "Co-op".into(),
            place: map.as_ref().map_or("", |map| WARRIOR.place_by_crc(map.level)).into(),
            locked: map.is_some_and(|map| map.private),
            ..about::open_game(info)
        }
    }

    /// `M`, the host's mangled addresses (8 characters), `M`.
    fn room(&self, rest: &str) -> bool {
        rest.strip_prefix("!M")
            .and_then(|rest| rest.strip_suffix('M'))
            .is_some_and(|name| name.len() == 8 && name.bytes().all(super::is_word))
    }
}

pub struct TenHammers;

impl TitleModule for TenHammers {
    fn defaults(&self, name: &str) -> Defaults {
        Defaults {
            label: "Full Spectrum Warrior: Ten Hammers".into(),
            services: Services::ALL,
            players: 8,
            listed_players: None,
            guests: None,
            minimum: Version::default(),
            small_letters: Version::default(),
            releases: Some(RELEASES.into()),
            release_file: MANIFEST.into(),
            newest_only: true,
            outdated_news: "This version of Ten Hammers is too old for WarriorSpy. Update the game to play online."
                .into(),
            ..Generic.defaults(name)
        }
    }

    fn about(&self) -> &'static About {
        &HAMMERS
    }

    /// Its text begins with five hexadecimal numbers, a semicolon after each: version, machine, players, places and
    /// what kind of game it is. A private game has a password that nobody knows: only an invitation leads there.
    fn open_game(&self, info: &Info) -> OpenGame {
        const VERSUS: u32 = 1;
        const OPEN: u32 = 32;
        let mut game = about::open_game(info);
        let Some(map) = map(info) else { return game };
        game.place = HAMMERS.place_by_crc(map.level).into();
        game.private = map.private;
        let mut numbers = map.text.split(';').take(5).map(|text| u32::from_str_radix(text, 16).ok());
        let (_, _) = (numbers.next(), numbers.next());
        if let (Some(Some(players)), Some(Some(places)), Some(Some(kind))) =
            (numbers.next(), numbers.next(), numbers.next())
        {
            (game.players, game.places) = (players, places);
            game.mode = if kind & VERSUS == 0 { "Co-op" } else { "Versus" }.into();
            game.closed = kind & OPEN == 0;
        }
        game
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(map: &str) -> Info {
        let all = [("hostname", "Alpha"), ("numplayers", "1"), ("maxplayers", "2"), ("mapname", map)];
        all.iter().map(|(name, value)| (name.as_bytes().to_vec(), value.as_bytes().to_vec())).collect()
    }

    #[test]
    fn what_the_released_games_report() {
        // 0xb3fb47eb, Chapter1_1, as a signed number.
        let game = FullSpectrumWarrior.open_game(&info("-1275377685,0,1,0,Alpha,pv=2,go=6,cv=9"));
        assert_eq!((game.host.as_str(), game.players, game.places), ("Alpha", 1, 2));
        assert_eq!((game.mode.as_str(), game.place.as_str(), game.state()), ("Co-op", "Chapter 1", "Open"));
        assert!(FullSpectrumWarrior.open_game(&info("-1275377685,0,1,1,Alpha")).locked);
        for nonsense in ["", "x", "1,2", "99999999999,0,0,0,a", "5,0,0,0,"] {
            let game = FullSpectrumWarrior.open_game(&info(nonsense));
            assert_eq!((game.place.as_str(), game.locked, game.private), ("", false, false), "{nonsense}");
        }
    }

    #[test]
    fn what_ten_hammers_reports() {
        let bridge = HAMMERS.places.iter().position(|(word, _)| *word == "BR_bridge").unwrap();
        assert_eq!(HAMMERS.places[bridge].1, "Bridge");
        let game = TenHammers.open_game(&info("5,0,0,0,1f;ab12;3;8;21;The Bridge"));
        assert_eq!((game.players, game.places, game.mode.as_str(), game.state()), (3, 8, "Versus", "Open"));
        let game = TenHammers.open_game(&info("5,0,0,1,1f;ab12;3;8;0;"));
        assert_eq!((game.mode.as_str(), game.state(), game.private, game.locked), ("Co-op", "Closed", true, false));
        // What is not in this form keeps the ordinary columns.
        let game = TenHammers.open_game(&info("5,0,0,0,1f;ab12;x;8;0;"));
        assert_eq!((game.players, game.places, game.mode.as_str()), (1, 2, ""));
    }
}

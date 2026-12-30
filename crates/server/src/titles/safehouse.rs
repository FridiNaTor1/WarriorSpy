// SPDX-License-Identifier: MIT
//! The games that SafeHouse plays: accounts, cross-save, trophies, and the score boards of Bentley's Hackpack. SafeHouse
//! calls the service ShadowNet.
//!
//! The trophies of the first three games are in [`super::collection`]. The names and pictures of the others' stay with
//! the players' copies of the games; what stands here is what one has to do, in our words.

use super::about::{About, Achievement};
use super::{Defaults, Services, TitleModule, collection, generic::Generic};

/// One of the games.
pub struct SafeHouse {
    label: &'static str,
    about: &'static About,
    /// Its boards with names.
    boards: &'static str,
}

/// Every stage of the three arcades has a board, as the original game's network had: 20 each. The order, the best
/// first, is by points. The limit is far above what a stage can give and stops nonsense only.
const STAGES: &str = "SparkRunner[A-T] most 1-99999999, SystemCracker[A-T] most 1-99999999, \
                      AlterEgo[A-T] most 1-99999999";

const CUP: &[u8] = include_bytes!("../../static/achievements/safehouse/cup.png");
const PROJECT: &str = "https://github.com/FridiNaTor1/SafeHouse";

macro_rules! trophies {
    ($($number:literal $title:tt $text:literal,)*) => {
        &[$(Achievement {
            number: $number,
            id: concat!("trophy_", $number),
            title: $title,
            text: $text,
            grade: None,
            hidden: false,
            goal: 1,
            parts: 0,
            picture: CUP,
        },)*]
    };
}

/// Trophies without words of their own yet.
macro_rules! numbered {
    ($($number:literal)*) => { trophies!($($number (concat!("Trophy ", $number)) "",)*) };
}

const GAME: About = About {
    platforms: "Linux, Windows, macOS, Android, Meta Quest, iOS, Nintendo Switch",
    project: "SafeHouse",
    repo: PROJECT,
    download: concat!("https://github.com/FridiNaTor1/SafeHouse", "/releases"),
    notice: "The names and pictures of the trophies are in the players' own copies of the games.",
    ..About::NOTHING
};

/// The first three, which players install from discs without trophies.
const COLLECTION: About = About {
    notice: "The names, texts and pictures are the trophies of The Sly Collection. They belong to its owners, who have \
             nothing to do with this project.",
    ..GAME
};

static ONE: About = About {
    icon: include_bytes!("../../static/games/sly1.png"),
    text: "The first adventure of the raccoon and his gang, native on today's machines, with saves that come along.",
    achievements: collection::SLY1,
    ..COLLECTION
};
static TWO: About = About {
    icon: include_bytes!("../../static/games/sly2.png"),
    text: "The gang goes after the Clockwerk parts, native on today's machines, with saves that come along.",
    achievements: collection::SLY2,
    ..COLLECTION
};
static THREE: About = About {
    icon: include_bytes!("../../static/games/sly3.png"),
    text: "A bigger gang and the Cooper vault, native on today's machines, with saves that come along.",
    achievements: collection::SLY3,
    ..COLLECTION
};
static FOUR: About = About {
    icon: include_bytes!("../../static/games/sly4.png"),
    coming_soon: true,
    text: "Through the ages of the Cooper clan, native on today's machines, with saves that come along.",
    achievements: numbered!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32
        33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49),
    ..GAME
};
static HACKPACK: About = About {
    icon: include_bytes!("../../static/games/hackpack.png"),
    text: "Three arcades with 60 stages: hack, run and roll for the best score of each.",
    achievements: trophies!(
        0 "Three stages" "Open 3 stages of the arcades",
        1 "Twenty stages" "Open 20 stages of the arcades",
        2 "What is in there?" "Open a block with a question mark",
        3 "First prize" "Unwrap a prize at the counter",
        4 "Fifteen prizes" "Unwrap 15 prizes",
        5 "Thirty prizes" "Unwrap 30 prizes",
        6 "One arcade, done" "Earn every token of one arcade",
        7 "Ten good scores" "Complete 10 score challenges",
        8 "Forty good scores" "Complete 40 score challenges",
        9 "Masks" "Complete 30 mask challenges",
        10 "A hundred tokens" "Earn 100 tokens",
        11 "Nothing left to ask" "Open all 12 blocks with a question mark",
        12 "Every token" "Earn 300 tokens",
        13 "Every prize" "Unwrap 50 prizes",
        14 "The band downstairs" "Find the band in the basement",
    ),
    ..GAME
};

pub const SLY1: SafeHouse = SafeHouse { label: "Sly Cooper and the Thievius Raccoonus", about: &ONE, boards: "" };
pub const SLY2: SafeHouse = SafeHouse { label: "Sly 2: Band of Thieves", about: &TWO, boards: "" };
pub const SLY3: SafeHouse = SafeHouse { label: "Sly 3: Honor Among Thieves", about: &THREE, boards: "" };
pub const PACK: SafeHouse = SafeHouse { label: "Bentley's Hackpack", about: &HACKPACK, boards: STAGES };
pub const SLY4: SafeHouse = SafeHouse { label: "Sly Cooper: Thieves in Time", about: &FOUR, boards: "" };

impl TitleModule for SafeHouse {
    fn defaults(&self, name: &str) -> Defaults {
        Defaults {
            label: self.label.into(),
            services: Services { accounts: true, cloud: true, news: true, ..Services::NONE },
            players: 1,
            cloud_bytes: Some(4 << 20),
            // Every save of a game may go there.
            cloud_ops: Some(120),
            board_results: Some(120),
            score_boards: self.boards,
            // Until the SafeHouse release that uses this is out.
            website: false,
            ..Generic.defaults(name)
        }
    }

    fn about(&self) -> &'static About {
        self.about
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::scores::Scores;
    use crate::titles::about::Grade;

    #[test]
    fn boards_and_trophies() {
        let boards = Scores::parse(PACK.boards).unwrap();
        assert_eq!(boards.len(), 60);
        assert!(["SparkRunnerA", "SystemCrackerT", "AlterEgoM"].iter().all(|name| boards.get(name).is_some()));
        for (game, trophies) in [(&PACK, 15), (&SLY4, 50), (&SLY1, 36), (&SLY2, 36), (&SLY3, 36)] {
            let numbers: Vec<_> = game.about.achievements.iter().map(|one| usize::from(one.number)).collect();
            assert_eq!(numbers, (0..trophies).collect::<Vec<_>>());
        }
        for game in [&SLY1, &SLY2, &SLY3] {
            let all = game.about.achievements;
            for one in all {
                assert_eq!(one.grade == Some(Grade::Platinum), one.number == 0, "{one:?}");
                assert!(one.picture.starts_with(b"\x89PNG") && !one.title.is_empty() && !one.text.is_empty());
                assert_eq!((one.title.trim(), one.text.trim()), (one.title, one.text));
            }
            let pictures: std::collections::HashSet<_> = all.iter().map(|one| one.picture).collect();
            assert_eq!(pictures.len(), all.len());
            assert!(game.about.notice.contains("Collection"));
        }
        let texts =
            |game: &SafeHouse, number| game.about.achievement(number).map(|one| (one.title, one.grade.unwrap()));
        assert_eq!(texts(&SLY1, 9), Some(("Sucker Punched!", Grade::Bronze)));
        assert_eq!(texts(&SLY2, 23), Some(("Watch Out It’s Spicy", Grade::Silver)));
        assert_eq!(texts(&SLY3, 30), Some(("Whirlwind Of Awsome!", Grade::Bronze)));
    }
}

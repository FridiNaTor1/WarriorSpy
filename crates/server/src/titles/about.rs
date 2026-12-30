// SPDX-License-Identifier: MIT
//! What people read about a game: the website's game list, its achievements, and names for what the game reports in
//! words.

use warriorspy_proto::qr2::Info;

/// A game for people. The configuration can replace the texts, the links and the picture (`[title:NAME] about=,
/// platforms=, project=, repo=, download=, icon=, coming_soon=`). The game's own name is the title's label.
#[derive(Clone, Copy, Debug)]
pub struct About {
    /// The game's name in addresses; empty: the title's.
    pub slug: &'static str,
    /// What it is, in a sentence or two.
    pub text: &'static str,
    /// Separated by commas.
    pub platforms: &'static str,
    /// The open-source project that people play it with, when that has a name of its own.
    pub project: &'static str,
    /// The project's links, or empty.
    pub repo: &'static str,
    pub download: &'static str,
    /// Not out yet: the site shows no links.
    pub coming_soon: bool,
    /// The picture beside the name, a square PNG of at least 216 pixels (72 on a screen with three for one). Without one
    /// the first letter of the name stands there. A wide one (400 pixels) is a logo, which stands above the name.
    pub icon: &'static [u8],
    /// The words that the game reports ([`crate::services::hub::Playing`]), and what people call them.
    pub modes: &'static [(&'static str, &'static str)],
    pub places: &'static [(&'static str, &'static str)],
    /// Whether a host's word is that place's. Usually the same word in any case.
    pub same_place: fn(word: &str, place: &str) -> bool,
    pub achievements: &'static [Achievement],
    /// Its players choose a picture among the game's own, which has a number (`core/store/avatars.rs`).
    pub avatars: bool,
    /// A sentence under the achievements, for example whose the pictures are.
    pub notice: &'static str,
}

impl About {
    pub const NOTHING: Self = Self {
        slug: "",
        text: "",
        platforms: "",
        project: "",
        repo: "",
        download: "",
        coming_soon: false,
        icon: b"",
        modes: &[],
        places: &[],
        same_place: str::eq_ignore_ascii_case,
        achievements: &[],
        avatars: false,
        notice: "",
    };

    pub fn mode(&self, word: &str) -> &'static str {
        name(self.modes, |known| known.eq_ignore_ascii_case(word))
    }

    pub fn place(&self, word: &str) -> &'static str {
        name(self.places, |known| (self.same_place)(word, known))
    }

    /// The place whose word has this checksum: the engine of Full Spectrum Warrior names its levels so.
    pub fn place_by_crc(&self, crc: u32) -> &'static str {
        name(self.places, |known| word_crc(known) == crc)
    }

    pub fn achievement(&self, number: u8) -> Option<&'static Achievement> {
        self.achievements.iter().find(|achievement| achievement.number == number)
    }

    /// The bytes that the parts of all achievements take.
    pub fn parts(&self) -> usize {
        self.achievements.iter().map(|achievement| achievement.parts).sum()
    }
}

/// The name of a word; what nobody described has none.
fn name(names: &[(&str, &'static str)], is: impl Fn(&str) -> bool) -> &'static str {
    names.iter().find(|(known, _)| is(known)).map_or("", |(_, name)| name)
}

/// CRC-32 with the polynomial 0x04C11DB7, most significant bit first, of the word in small letters.
fn word_crc(word: &str) -> u32 {
    let step = |crc: u32, _| if crc & 0x8000_0000 == 0 { crc << 1 } else { crc << 1 ^ 0x04C1_1DB7 };
    let add = |crc: u32, byte: u8| (0..8).fold(crc ^ u32::from(byte.to_ascii_lowercase()) << 24, step);
    !word.bytes().fold(!0, add)
}

/// The grades of trophies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grade {
    Bronze,
    Silver,
    Gold,
    /// For all the others.
    Platinum,
}

impl Grade {
    /// It on a page, beside the name.
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Bronze => r#" <span class="grade bronze">Bronze</span>"#,
            Self::Silver => r#" <span class="grade silver">Silver</span>"#,
            Self::Gold => r#" <span class="grade gold">Gold</span>"#,
            Self::Platinum => r#" <span class="grade platinum">Platinum</span>"#,
        }
    }
}

#[derive(Debug)]
pub struct Achievement {
    /// The number in the game's records.
    pub number: u8,
    /// Its name in the picture's address. `icon` is the game's own.
    pub id: &'static str,
    pub title: &'static str,
    pub text: &'static str,
    /// What it is worth, in games that say so.
    pub grade: Option<Grade>,
    /// Nobody who has not earned it reads what it is.
    pub hidden: bool,
    /// The progress that completes it.
    pub goal: u32,
    /// The bytes of its single parts, which a game counts by itself (docs/PROTOCOL.md); mostly 0.
    pub parts: usize,
    /// A PNG picture.
    pub picture: &'static [u8],
}

/// An open game as the website shows it. A title says only what its hosts really report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenGame {
    /// The host's name as the report has it.
    pub host: String,
    pub players: u32,
    pub places: u32,
    /// Computer players: how many, when the game counts them.
    pub computers: Option<u32>,
    /// Computers fill empty places, or play too, without a number.
    pub with_computers: bool,
    pub mode: String,
    pub place: String,
    /// For example the rules.
    pub notes: Vec<&'static str>,
    /// Marked with a star; the title says what that means ([`super::TitleModule::star`]).
    pub starred: bool,
    /// The match has begun. `None`: the game does not say.
    pub running: Option<bool>,
    /// The host lets nobody in now.
    pub closed: bool,
    pub version: String,
    /// It asks for a password.
    pub locked: bool,
    /// Only for invited players: counted, not shown.
    pub private: bool,
}

impl OpenGame {
    pub fn state(&self) -> &'static str {
        match self.running {
            Some(true) => "Playing",
            _ if self.places > 0 && self.players >= self.places => "Full",
            _ if self.closed => "Closed",
            Some(false) => "Waiting",
            None => "Open",
        }
    }

    /// Whether somebody could come in, with the password if there is one.
    pub fn joinable(&self) -> bool {
        matches!(self.state(), "Waiting" | "Open")
    }
}

/// A value of a host's report as text.
pub fn value<'a>(info: &'a Info, name: &str) -> &'a str {
    info.get(name.as_bytes()).and_then(|value| std::str::from_utf8(value).ok()).unwrap_or("")
}

/// A number of a host's report, 0 when there is none.
pub fn number(info: &Info, name: &str) -> u32 {
    value(info, name).parse().unwrap_or(0)
}

/// What every host reports in the same words.
pub fn open_game(info: &Info) -> OpenGame {
    OpenGame {
        host: value(info, "hostname").into(),
        players: number(info, "numplayers"),
        places: number(info, "maxplayers"),
        // Games may show their own list something that the website does not: a game that is joined by a code.
        private: value(info, "hidden") == "1",
        ..OpenGame::default()
    }
}

/// A version for people: the numbers alone, or nothing when it is none.
pub fn version(text: &str) -> String {
    let short = text.split(['+', '-']).next().unwrap_or("");
    crate::core::versions::Version::parse(short).map(|version| version.to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_game_is_private() {
        let info = |hidden: &[u8]| Info::from([(b"hidden".to_vec(), hidden.to_vec())]);
        assert!(open_game(&info(b"1")).private);
        assert!(!open_game(&info(b"0")).private && !open_game(&Info::new()).private);
    }

    #[test]
    fn words_have_names() {
        let about = About { places: &[("Chapter1_1", "Chapter 1"), ("Epilogue1", "Epilogue 1")], ..About::NOTHING };
        assert_eq!((about.place("chapter1_1"), about.place("<b>")), ("Chapter 1", ""));
        // The numbers that the game's own function gives.
        assert_eq!((about.place_by_crc(0xb3fb_47eb), about.place_by_crc(0xdaa2_cb83)), ("Chapter 1", "Epilogue 1"));
        assert_eq!(about.place_by_crc(0), "");
        assert_eq!((version("0.5.1+1a2b"), version("x")), ("0.5.1".into(), String::new()));
    }
}

// SPDX-License-Identifier: MIT
//! Full Spectrum Warrior (the native port): two-player co-op, the PS2 PAL version's protocol name.

use super::{Defaults, Services, TitleModule};
use crate::core::versions::Version;

/// The title's protocol name. Every install of the port uses it, whatever disc the data came from.
pub const PAL: &str = "fswps2pal";

pub struct FullSpectrumWarrior;

impl TitleModule for FullSpectrumWarrior {
    fn defaults(&self, _name: &str) -> Defaults {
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
            releases: Some("https://api.github.com/repos/FridiNaTor1/FSWLauncher/releases?per_page=30".into()),
            outdated_news: "This version of Full Spectrum Warrior is too old for WarriorSpy. \
                            Update the game to play online."
                .into(),
        }
    }

    /// `M`, the host's mangled addresses (8 characters), `M`.
    fn room(&self, rest: &str) -> bool {
        rest.strip_prefix("!M")
            .and_then(|rest| rest.strip_suffix('M'))
            .is_some_and(|name| name.len() == 8 && name.bytes().all(super::is_word))
    }
}

// SPDX-License-Identifier: MIT
//! The module for titles without rules of their own: configuration only.

use super::{Defaults, Services, TitleModule};
use crate::core::versions::Version;

pub struct Generic;

impl TitleModule for Generic {
    fn defaults(&self, name: &str) -> Defaults {
        Defaults {
            label: name.into(),
            services: Services::ALL,
            players: 2,
            listed_players: None,
            guests: None,
            minimum: Version::default(),
            small_letters: Version::default(),
            releases: None,
            release_file: String::new(),
            newest_only: false,
            outdated_news: "This version of the game is too old for WarriorSpy. Update the game to play online.".into(),
            cloud_bytes: None,
            cloud_ops: None,
            board_results: None,
            score_boards: "",
            website: true,
        }
    }
}

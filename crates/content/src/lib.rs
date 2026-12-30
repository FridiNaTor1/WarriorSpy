// SPDX-License-Identifier: MIT
//! WarriorSpy's content server: it passes maps, mods and models between the players of a room, so that downloads
//! never share a line with games, chat and relay. It knows no accounts; the main server's signed tickets say who may
//! do what in which room. `docs/CONTENT.md` describes it.

pub mod blocks;
pub mod cli;
pub mod depot;
pub mod disk;
pub mod link;
pub mod metrics;
pub mod server;
pub mod settings;
pub mod speed;

// SPDX-License-Identifier: MIT
//! ThiefRush, the first Sly Cooper game for many players at once: a title as every other, with words for the website.

use super::about::About;
use super::generic::Generic;
use super::{Defaults, TitleModule};

static ABOUT: About = About {
    text: "The first adventure of Sly Cooper with your friends: the whole gang, up to 32 at once, in the levels of the \
           game and in maps that players share.",
    platforms: "Linux, Windows",
    project: "ThiefRush",
    icon: include_bytes!("../../static/games/thiefrush.png"),
    coming_soon: true,
    ..About::NOTHING
};

pub struct ThiefRush;

impl TitleModule for ThiefRush {
    fn defaults(&self, name: &str) -> Defaults {
        Defaults { label: "ThiefRush".into(), ..Generic.defaults(name) }
    }

    fn about(&self) -> &'static About {
        &ABOUT
    }
}

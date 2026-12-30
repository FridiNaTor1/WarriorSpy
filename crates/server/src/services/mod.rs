// SPDX-License-Identifier: MIT
//! The game services. Each one listens on its own port and serves the titles that opted into it.

pub mod account_channel;
pub mod activity;
pub mod boards;
pub mod chat;
mod cloud;
pub mod content;
pub mod directory;
pub mod friends;
pub mod hub;
pub mod negotiation;
pub mod udp;

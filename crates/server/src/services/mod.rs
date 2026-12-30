// SPDX-License-Identifier: MIT
//! The game services. Each one listens on its own port and serves the titles that opted into it.

pub mod account;
pub mod account_channel;
pub mod activity;
pub mod boards;
pub mod chat;
pub mod cloud;
pub mod content;
pub mod directory;
pub mod friends;
pub mod hub;
pub mod negotiation;
pub mod scores;
pub mod udp;

// SPDX-License-Identifier: MIT
//! Speeds: everybody who sends waits at a gate for each small part, in the order of coming. So those who share a gate
//! get equal shares of it, and what one of them does not use the others get.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// The time for which a gate that was not used saves up.
const SAVED: f64 = 0.02;
/// The slowest limit that counts: a slower one would hold a part for minutes.
const SLOWEST: u64 = 2048;

/// What a message counts for at the gate of an account's messages, which so lets [`MESSAGES`] of them pass a second.
pub const MESSAGE: usize = 4096;
/// Messages without a piece or a description that an account may send in a second. A client of ours sends 50 or so.
pub const MESSAGES: u64 = 500;

pub struct Gate {
    /// Bytes per second; 0: no limit.
    rate: AtomicU64,
    /// Bytes that may pass at once, and when that was true.
    level: Mutex<(f64, Instant)>,
}

impl Gate {
    pub fn new(rate: u64) -> Self {
        Self { rate: rate.into(), level: Mutex::new((0.0, Instant::now())) }
    }

    pub fn set(&self, rate: u64) {
        self.rate.store(rate, Ordering::Relaxed);
    }

    pub fn rate(&self) -> u64 {
        match self.rate.load(Ordering::Relaxed) {
            0 => 0,
            rate => rate.max(SLOWEST),
        }
    }

    /// Returns when `bytes` may be sent. The mutex is fair: first come, first served.
    pub async fn pass(&self, bytes: usize) {
        if self.rate() == 0 {
            return;
        }
        let mut level = self.level.lock().await;
        loop {
            let (rate, now) = (self.rate() as f64, Instant::now());
            if rate == 0.0 {
                return;
            }
            // Timers are late by a millisecond or so; what that cost is made up for.
            let most = (rate * SAVED).max(bytes as f64);
            level.0 = most.min(level.0 + rate * now.duration_since(level.1).as_secs_f64());
            level.1 = now;
            let missing = bytes as f64 - level.0;
            if missing <= 0.0 {
                level.0 -= bytes as f64;
                return;
            }
            // In steps, because the limit may change meanwhile.
            tokio::time::sleep(Duration::from_secs_f64((missing / rate).min(0.25))).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// Bytes that each of `senders` got through a gate within `millis`.
    async fn run(rate: u64, parts: &[usize], millis: u64) -> Vec<usize> {
        let gate = Arc::new(Gate::new(rate));
        let until = Instant::now() + Duration::from_millis(millis);
        let senders = parts.iter().map(|&part| {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move {
                let mut sent = 0;
                while Instant::now() < until {
                    gate.pass(part).await;
                    sent += part;
                }
                sent
            })
        });
        let mut out = Vec::new();
        for sender in senders.collect::<Vec<_>>() {
            out.push(sender.await.unwrap());
        }
        out
    }

    #[tokio::test]
    async fn a_gate_keeps_its_speed_and_is_fair() {
        let sent = run(10_000_000, &[16_384; 4], 600).await;
        let all: usize = sent.iter().sum();
        assert!((4_800_000..7_500_000).contains(&all), "{all} bytes in 0.6 s");
        let (least, most) = (sent.iter().min().unwrap(), sent.iter().max().unwrap());
        assert!(most - least <= 3 * 16_384, "{sent:?}");
    }

    #[tokio::test]
    async fn a_limit_may_change_while_somebody_waits() {
        let gate = Arc::new(Gate::new(1));
        let waiting = tokio::spawn({
            let gate = Arc::clone(&gate);
            async move { gate.pass(1_000_000).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        gate.set(0);
        tokio::time::timeout(Duration::from_secs(2), waiting).await.unwrap().unwrap();
    }
}

// SPDX-License-Identifier: MIT
//! Counters since the start, for `[metrics]` (Prometheus text on a loopback port) and the tests.

use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering};

macro_rules! metrics {
    ($($name:ident: $help:literal,)*) => {
        #[derive(Default)]
        pub struct Metrics { $(#[doc = $help] pub $name: Counter,)* }

        impl Metrics {
            fn each(&self, mut see: impl FnMut(&str, &str, u64)) {
                $(see(stringify!($name), $help, self.$name.get());)*
            }
        }
    };
}

#[derive(Default)]
pub struct Counter(AtomicU64);

impl Counter {
    pub fn add(&self, amount: u64) {
        self.0.fetch_add(amount, Ordering::Relaxed);
    }

    pub fn one(&self) {
        self.add(1);
    }

    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

metrics! {
    connections: "TCP connections accepted.",
    connections_refused: "TCP connections refused by a limit.",
    sign_ins: "Successful sign-ins, games and website.",
    sign_ins_failed: "Refused sign-ins, games and website.",
    accounts_created: "Accounts created.",
    chat_lines: "Lines received on the chat service.",
    chat_overflows: "Chat connections closed because they stopped reading.",
    web_requests: "Website requests.",
    udp_packets: "UDP packets received, without relay frames.",
    udp_refused: "UDP packets refused by an address's budget.",
    host_pings: "Round trips to hosts of listed games measured.",
    relay_sessions: "Relay sessions opened.",
    relay_frames: "Relay frames forwarded.",
    relay_bytes: "Relay bytes forwarded.",
    relay_dropped: "Relay frames dropped: damaged, repeated or over a budget.",
    cloud_uploads: "Cross-save profiles stored.",
    cloud_downloads: "Cross-save profiles sent.",
    board_results: "Leaderboard results counted.",
    board_reads: "Leaderboard requests answered.",
    content_tickets: "Tickets for the content server given.",
}

/// The Prometheus text: the counters and `gauges` (name and current value).
pub fn render(metrics: &Metrics, gauges: &[(&str, u64)]) -> String {
    let mut out = String::new();
    metrics.each(|name, help, value| {
        let _ = write!(
            out,
            "# HELP warriorspy_{name}_total {help}\n# TYPE warriorspy_{name}_total counter\nwarriorspy_{name}_total {value}\n"
        );
    });
    for (name, value) in gauges {
        let _ = write!(out, "# TYPE warriorspy_{name} gauge\nwarriorspy_{name} {value}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text() {
        let metrics = Metrics::default();
        metrics.relay_bytes.add(1400);
        let text = render(&metrics, &[("online", 3)]);
        assert!(text.contains("\nwarriorspy_relay_bytes_total 1400\n"));
        assert!(text.ends_with("# TYPE warriorspy_online gauge\nwarriorspy_online 3\n"));
    }
}

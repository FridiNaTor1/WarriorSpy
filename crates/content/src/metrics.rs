// SPDX-License-Identifier: MIT
//! Counters since the start and the text for Prometheus.

use std::fmt::Write;
use warriorspy::core::metrics::Counter;

macro_rules! metrics {
    ($($name:ident: $help:literal,)*) => {
        #[derive(Default)]
        pub struct Metrics { $(#[doc = $help] pub $name: Counter,)* }

        impl Metrics {
            /// The counters and `gauges` (name and current value).
            pub fn render(&self, gauges: &[(&str, u64)]) -> String {
                let mut out = String::new();
                $(
                    let name = concat!("warriorspy_content_", stringify!($name), "_total");
                    let _ = write!(out, "# HELP {name} {}\n# TYPE {name} counter\n{name} {}\n", $help, self.$name.get());
                )*
                for (name, value) in gauges {
                    let _ = write!(out, "# TYPE warriorspy_content_{name} gauge\nwarriorspy_content_{name} {value}\n");
                }
                out
            }
        }
    };
}

metrics! {
    connections: "TCP connections accepted.",
    refused: "Connections, packs and requests refused.",
    bytes_in: "Bytes of pieces received.",
    bytes_out: "Bytes of pieces sent.",
    pieces_in: "Pieces stored.",
    pieces_out: "Pieces sent.",
}

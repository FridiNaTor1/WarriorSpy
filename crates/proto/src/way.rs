// SPDX-License-Identifier: MIT
//! How good the connection between two players will be, before either knows the other's address: what follows from
//! the round trip of each to the server.

/// The bounds of the round trip between two players, in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Way {
    pub floor: u32,
    /// Exactly this over the relay, which stands where the server is.
    pub ceiling: u32,
}

/// What a list can say of a [`Way`]. The number is a place in the title's limits: 0 for the best, up to as many as
/// there are limits for the ways beyond the last one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    /// This one, on the relay and directly.
    Sure(usize),
    /// This one or better.
    AtLeast(usize),
    /// Perhaps beyond the last limit, perhaps not.
    Unknown,
}

impl Way {
    /// How much longer a host's round trip may seem than it is: games that look for packets now and then only.
    pub const SLOW_ANSWER: u32 = 20;

    /// `player` and `host`: their round trips to the server.
    pub fn new(player: u32, host: u32) -> Self {
        Self { floor: player.abs_diff(host).saturating_sub(Self::SLOW_ANSWER), ceiling: player.saturating_add(host) }
    }

    /// `limits`: the longest round trip of each quality, the best first.
    pub fn quality(self, limits: &[u32]) -> Quality {
        let place = |ms| limits.iter().take_while(|&&limit| ms > limit).count();
        let (best, worst) = (place(self.floor), place(self.ceiling));
        match worst {
            _ if best == worst => Quality::Sure(worst),
            _ if worst == limits.len() => Quality::Unknown,
            _ => Quality::AtLeast(worst),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_certain() {
        let quality = |player, host| Way::new(player, host).quality(&[80, 200, 300]);
        assert_eq!(Way::new(100, 40), Way { floor: 40, ceiling: 140 });
        assert_eq!(Way::new(40, 50), Way { floor: 0, ceiling: 90 });
        for (player, host, expected) in [
            (5, 40, Quality::Sure(0)),
            (40, 40, Quality::Sure(0)),
            (40, 41, Quality::AtLeast(1)),
            (10, 120, Quality::Sure(1)),
            (120, 130, Quality::AtLeast(2)),
            (5, 295, Quality::Sure(2)),
            (150, 151, Quality::Unknown),
            (20, 350, Quality::Sure(3)),
            (20, 340, Quality::Unknown),
        ] {
            assert_eq!(quality(player, host), expected, "{player} {host}");
        }
        assert_eq!(Way::new(1, 1).quality(&[]), Quality::Sure(0));
    }
}

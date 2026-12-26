// SPDX-License-Identifier: MIT
//! `warriorspy check`: whether a configuration can be used, and what the first server left in it that hurts here.

use crate::Result;
use crate::core::ini::Ini;

/// The limits that the first server's installer wrote. With another value somebody chose them.
const LEFT_OVER: [(&str, &str); 3] = [("clients_per_ip", "16"), ("accounts_per_hour", "3"), ("accounts_per_day", "10")];

/// What is wrong with a configuration that can be read, one line each.
pub fn problems(ini: &Ini) -> Vec<String> {
    let mut found = Vec::new();
    let limits = ini.section_or_empty("limits");
    for (key, value) in LEFT_OVER {
        if limits.get(key) == Some(value) {
            found.push(format!(
                "[limits] {key}={value}: the first server's limit turns away players who share an address. Delete \
                 this line."
            ));
        }
    }
    let update = ini.section_or_empty("update");
    if let Some(feed) = update.get("feed").filter(|feed| feed.contains("/FSWLauncher/")) {
        found.push(format!("[update] feed={feed}: these are not this server's releases any more. Delete this line."));
    }
    found
}

/// Reads everything a start would read; an error where the start would stop.
pub fn usable(ini: &Ini) -> Result<()> {
    crate::server::read(ini)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_first_server_left() {
        let ini = "[limits]\nclients_per_ip=16\naccounts_per_hour=3\naccounts_per_day=10\n[update]\nfeed=https://api.github.com/repos/a/FSWLauncher/releases\n";
        let found = problems(&Ini::parse(ini).unwrap());
        assert_eq!(found.len(), 4, "{found:?}");
        assert!(found[1].starts_with("[limits] accounts_per_hour=3: the first server's limit"), "{found:?}");
        let chosen = "[limits]\nclients_per_ip=160\naccounts_per_hour=4\n[update]\nfeed=https://example.org/mine\n";
        assert!(problems(&Ini::parse(chosen).unwrap()).is_empty());
    }
}

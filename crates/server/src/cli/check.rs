// SPDX-License-Identifier: MIT
//! `warriorspy check`: whether a configuration can be used, and what the first server left in it that hurts here.

use crate::Result;
use crate::core::ini::Ini;
use crate::titles::Titles;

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
    let titles = Titles::read(ini).map(|titles| titles.iter().cloned().collect::<Vec<_>>()).unwrap_or_default();
    for title in titles {
        let section = ini.section_or_empty(&format!("title:{}", title.name));
        // The games' modules ask for it by themselves; a server at home without an updater need not care.
        let asked = section.boolean("newest_only", false).unwrap_or(false);
        let missing = match &title.gate {
            gate if gate.newest_only.is_none() => continue,
            gate if gate.is_fixed() => "latest= is set by hand",
            _ if asked && title.latest_file.is_empty() => "there is no latest_file",
            _ if asked && title.releases.is_none() => "there is no release list (releases=)",
            _ => continue,
        };
        found.push(format!("[title:{}] newest_only: {missing}, so older versions are never refused.", title.name));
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

    #[test]
    fn a_demand_that_never_comes() {
        let found = |ini: &str| problems(&Ini::parse(ini).unwrap()).join("|");
        let whole = "[games]\nfswps2pal=WSFSW1\n[title:a]\nkey=x\nnewest_only=1\nreleases=http://x\n\
                     [update]\nlatest_file=x\n";
        assert_eq!(found(whole), "");
        assert!(found(&whole.replace("latest_file=x", "")).contains("[title:a] newest_only: there is no latest_file"));
        assert!(found(&whole.replace("releases=http://x", "")).contains("there is no release list"));
        assert!(found(&format!("{whole}[versions]\nlatest=1\n")).contains("[title:fswps2pal] newest_only: latest= is"));
        assert_eq!(found("[games]\nfswps2pal=WSFSW1\n"), "", "a server at home");
    }
}

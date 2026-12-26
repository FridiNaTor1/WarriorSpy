// SPDX-License-Identifier: MIT
//! Reads a project's release list (the GitHub API's form).

use crate::core::versions::Version;
use crate::update::release::archive_version;
use crate::{Error, Result};
use serde_json::{Value, json};
use std::io::Read;
use std::time::Duration;

/// Downloads at most `limit` bytes.
pub fn fetch(url: &str, limit: usize, seconds: u64) -> Result<Vec<u8>> {
    let failed = |why: String| Error::Io(std::io::Error::other(format!("{url}: {why}")));
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(seconds)))
            .user_agent("WarriorSpy-updater")
            .build(),
    );
    let reply = agent.get(url).header("Accept", "application/vnd.github+json").call();
    let mut data = Vec::new();
    let body = reply.map_err(|error| failed(error.to_string()))?.into_body().into_reader();
    body.take(limit as u64 + 1).read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(failed(format!("larger than {limit} bytes")));
    }
    Ok(data)
}

/// A release with a server archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerRelease {
    pub version: String,
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub signature: String,
}

impl ServerRelease {
    pub fn to_json(&self) -> Value {
        json!({ "version": self.version, "name": self.name, "url": self.url, "sha256": self.sha256,
                "sig": self.signature })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let field = |name: &str| Some(value.get(name)?.as_str()?.to_owned());
        let (version, name) = (field("version")?, field("name")?);
        Some(Self { version, name, url: field("url")?, sha256: field("sha256")?, signature: field("sig")? })
    }
}

/// The newest release and the newest one with a server archive.
#[derive(Debug, Default)]
pub struct Newest {
    pub release: Option<Version>,
    pub server: Option<ServerRelease>,
}

pub fn parse(data: &[u8]) -> Result<Newest> {
    let value: Value = serde_json::from_slice(data).map_err(|_| Error::Damaged("the release list is not JSON"))?;
    let entries = match value {
        Value::Array(entries) => entries,
        one @ Value::Object(_) => vec![one], // .../releases/latest
        _ => return Err(Error::Damaged("the release list is not a list")),
    };
    let mut newest = Newest::default();
    let mut best = None;
    for entry in &entries {
        let is = |name: &str| entry.get(name).and_then(Value::as_bool).unwrap_or(false);
        let tag = entry.get("tag_name").and_then(Value::as_str).unwrap_or_default();
        let Some(version) = Version::parse(tag).filter(|_| !is("draft") && !is("prerelease")) else { continue };
        newest.release = newest.release.max(Some(version));
        let assets: Vec<(&str, &str)> = entry
            .get("assets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|asset| Some((asset.get("name")?.as_str()?, asset.get("browser_download_url")?.as_str()?)))
            .collect();
        let link = |name: &str| assets.iter().find(|(known, _)| *known == name).map(|(_, url)| (*url).to_owned());
        for (name, url) in &assets {
            let Some(text) = archive_version(name).filter(|text| Version::parse(text) == Some(version)) else {
                continue;
            };
            let (Some(sha256), Some(signature)) = (link(&format!("{name}.sha256")), link(&format!("{name}.sig")))
            else {
                continue;
            };
            if best.is_none_or(|best| version > best) {
                best = Some(version);
                let (version, name, url) = (text.to_owned(), (*name).to_owned(), (*url).to_owned());
                newest.server = Some(ServerRelease { version, name, url, sha256, signature });
            }
        }
    }
    Ok(newest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(tag: &str, assets: &[&str], extra: Value) -> Value {
        let assets: Vec<Value> = assets
            .iter()
            .map(|name| json!({"name": name, "browser_download_url": format!("http://x/{name}")}))
            .collect();
        let mut out = json!({"tag_name": tag, "assets": assets});
        out.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        out
    }

    #[test]
    fn picks_the_newest() {
        let all = |version: &str| {
            let name = format!("warriorspy-server-{version}.tar.gz");
            [name.clone(), format!("{name}.sha256"), format!("{name}.sig")]
        };
        let (old, new) = (all("1.1.0"), all("1.2.0"));
        fn refs(names: &[String]) -> Vec<&str> {
            names.iter().map(String::as_str).collect()
        }
        let feed = json!([
            entry("v1.1.0", &refs(&old), json!({})),
            entry("v1.4.0", &refs(&all("1.4.0")), json!({"draft": true})),
            entry("v1.5.0", &refs(&all("1.5.0")), json!({"prerelease": true})),
            entry("v1.3.0", &refs(&all("1.3.0")[..2]), json!({})), // not signed
            entry("v1.2.0", &refs(&new), json!({})),
            entry("nightly", &refs(&all("9.0.0")), json!({})),
            entry("v1.3.1", &refs(&all("9.0.0")), json!({})), // another version's archive
        ]);
        let newest = parse(feed.to_string().as_bytes()).unwrap();
        assert_eq!(newest.release, Version::parse("1.3.1"));
        let server = newest.server.unwrap();
        assert_eq!(
            (server.version.as_str(), server.url.as_str()),
            ("1.2.0", "http://x/warriorspy-server-1.2.0.tar.gz")
        );
        assert_eq!(ServerRelease::from_json(&server.to_json()), Some(server));
        assert!(parse(b"[]").unwrap().release.is_none());
        assert!(parse(b"nonsense").is_err());
        let one = entry("0.9", &[], json!({}));
        assert_eq!(parse(one.to_string().as_bytes()).unwrap().release, Version::parse("0.9"));
    }
}

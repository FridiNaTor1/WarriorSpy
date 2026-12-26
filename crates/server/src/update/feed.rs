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
    let changed = fetch_changed(url, limit, seconds, "")?;
    Ok(changed.map(|(data, _)| data).unwrap_or_default())
}

/// The same with the answer's ETag; `None` while the server says that `etag` still counts.
pub fn fetch_changed(url: &str, limit: usize, seconds: u64, etag: &str) -> Result<Option<(Vec<u8>, String)>> {
    let failed = |why: String| Error::Io(std::io::Error::other(format!("{url}: {why}")));
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(seconds)))
            .user_agent("WarriorSpy-updater")
            .build(),
    );
    let mut request = agent.get(url).header("Accept", "application/vnd.github+json");
    if !etag.is_empty() {
        request = request.header("If-None-Match", etag);
    }
    let reply = request.call().map_err(|error| failed(error.to_string()))?;
    if !etag.is_empty() && reply.status().as_u16() == 304 {
        return Ok(None);
    }
    let etag = reply.headers().get("ETag").and_then(|etag| etag.to_str().ok()).unwrap_or_default().to_owned();
    let mut data = Vec::new();
    reply.into_body().into_reader().take(limit as u64 + 1).read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(failed(format!("larger than {limit} bytes")));
    }
    Ok(Some((data, etag)))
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

/// A release that is out: no draft and no prerelease.
#[derive(Debug)]
pub struct Entry {
    pub version: Version,
    /// Names and addresses of the files that are there completely.
    pub files: Vec<(String, String)>,
}

pub fn releases(data: &[u8]) -> Result<Vec<Entry>> {
    let value: Value = serde_json::from_slice(data).map_err(|_| Error::Damaged("the release list is not JSON"))?;
    let entries = match value {
        Value::Array(entries) => entries,
        one @ Value::Object(_) => vec![one], // .../releases/latest
        _ => return Err(Error::Damaged("the release list is not a list")),
    };
    let tag = |entry: &Value| entry.get("tag_name").and_then(Value::as_str).map(str::to_owned);
    if !entries.iter().all(|entry| tag(entry).is_some()) {
        return Err(Error::Damaged("the release list holds something else"));
    }
    let out = |entry: &Value| {
        let is = |name: &str| entry.get(name).and_then(Value::as_bool).unwrap_or(false);
        let version = Version::parse(&tag(entry)?).filter(|_| !is("draft") && !is("prerelease"))?;
        let assets = entry.get("assets").and_then(Value::as_array).into_iter().flatten();
        let file = |asset: &Value| {
            let text = |name: &str| asset.get(name).and_then(Value::as_str).map(str::to_owned);
            let complete = text("state").is_none_or(|state| state == "uploaded");
            complete.then_some((text("name")?, text("browser_download_url")?))
        };
        Some(Entry { version, files: assets.filter_map(file).collect() })
    };
    Ok(entries.iter().filter_map(out).collect())
}

/// The newest release with a signed server archive.
pub fn server_release(data: &[u8]) -> Result<Option<ServerRelease>> {
    let mut newest: Option<(Version, ServerRelease)> = None;
    for Entry { version, files } in releases(data)? {
        let link = |name: &str| files.iter().find(|(known, _)| known == name).map(|(_, url)| url.clone());
        for (name, url) in &files {
            let Some(text) = archive_version(name).filter(|text| Version::parse(text) == Some(version)) else {
                continue;
            };
            let (Some(sha256), Some(signature)) = (link(&format!("{name}.sha256")), link(&format!("{name}.sig")))
            else {
                continue;
            };
            if newest.as_ref().is_none_or(|(best, _)| version > *best) {
                let (name, url) = (name.clone(), url.clone());
                newest = Some((version, ServerRelease { version: text.to_owned(), name, url, sha256, signature }));
            }
        }
    }
    Ok(newest.map(|(_, release)| release))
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
        let feed = feed.to_string();
        let versions: Vec<String> =
            releases(feed.as_bytes()).unwrap().iter().map(|entry| entry.version.to_string()).collect();
        assert_eq!(versions, ["1.1.0", "1.3.0", "1.2.0", "1.3.1"]);
        let server = server_release(feed.as_bytes()).unwrap().unwrap();
        assert_eq!(
            (server.version.as_str(), server.url.as_str()),
            ("1.2.0", "http://x/warriorspy-server-1.2.0.tar.gz")
        );
        assert_eq!(ServerRelease::from_json(&server.to_json()), Some(server));
        assert!(releases(b"[]").unwrap().is_empty());
        for nonsense in ["nonsense", "7", r#"{"message": "Not Found"}"#, "[1]"] {
            assert!(releases(nonsense.as_bytes()).is_err(), "{nonsense}");
        }
        let mut one = entry("0.9", &["whole", "half"], json!({}));
        one["assets"][0]["state"] = "uploaded".into();
        one["assets"][1]["state"] = "starter".into();
        let one = releases(one.to_string().as_bytes()).unwrap();
        assert_eq!((one.len(), one[0].version), (1, Version::parse("0.9").unwrap()));
        assert_eq!(one[0].files, [("whole".to_owned(), "http://x/whole".to_owned())]);
    }
}

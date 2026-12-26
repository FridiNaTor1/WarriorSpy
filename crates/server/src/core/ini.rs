// SPDX-License-Identifier: MIT
//! The configuration file's format: INI as Python's `configparser` reads it, so a configuration written for the
//! first server keeps working (sections, `key=value` or `key: value`, keys in any case, full-line `#` and `;`
//! comments, indented continuation lines, a `[DEFAULT]` section).

use crate::{Error, Result};
use std::path::Path;

#[derive(Debug, Default, Clone)]
pub struct Section {
    pub name: String,
    values: Vec<(String, String)>,
}

impl Section {
    /// The value of `key`, if set.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str())
    }

    /// The value of `key`, or `default`.
    pub fn text<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.get(key).unwrap_or(default)
    }

    pub fn number(&self, key: &str, default: i64) -> Result<i64> {
        self.get(key)
            .map_or(Ok(default), |value| value.trim().parse().map_err(|_| self.wrong(key, value, "a whole number")))
    }

    pub fn decimal(&self, key: &str, default: f64) -> Result<f64> {
        self.get(key).map_or(Ok(default), |value| {
            value
                .trim()
                .parse()
                .ok()
                .filter(|number: &f64| number.is_finite())
                .ok_or_else(|| self.wrong(key, value, "a number"))
        })
    }

    pub fn boolean(&self, key: &str, default: bool) -> Result<bool> {
        self.get(key).map_or(Ok(default), |value| match value.to_ascii_lowercase().as_str() {
            "1" | "yes" | "true" | "on" => Ok(true),
            "0" | "no" | "false" | "off" => Ok(false),
            _ => Err(self.wrong(key, value, "0 or 1")),
        })
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.values.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }

    fn wrong(&self, key: &str, value: &str, wanted: &str) -> Error {
        Error::Config(format!("[{}] {key}={value}: expected {wanted}", self.name))
    }
}

#[derive(Debug, Default, Clone)]
pub struct Ini {
    sections: Vec<Section>,
}

impl Ini {
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| Error::Config(format!("Cannot read {}: {error}", path.display())))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut sections: Vec<Section> = Vec::new();
        let mut defaults = Section { name: "DEFAULT".into(), values: Vec::new() };
        // None: before the first section; Some(None): [DEFAULT]; Some(Some(i)): a section
        let mut current: Option<Option<usize>> = None;
        let mut option_indent: Option<usize> = None;
        for (number, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with(['#', ';']) {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            let section = match current {
                Some(Some(at)) => Some(&mut sections[at]),
                Some(None) => Some(&mut defaults),
                None => None,
            };
            if let (Some(base), Some(section)) = (option_indent, section)
                && indent > base
                && let Some((_, value)) = section.values.last_mut()
            {
                value.push('\n');
                value.push_str(trimmed);
                continue;
            }
            let wrong = |why: &str| Error::Config(format!("line {}: {why}", number + 1));
            if let Some(name) = trimmed.strip_prefix('[').and_then(|rest| rest.rsplit_once(']')).map(|(name, _)| name) {
                option_indent = None;
                if name == "DEFAULT" {
                    current = Some(None);
                } else if name.is_empty() || sections.iter().any(|section| section.name == name) {
                    return Err(wrong("empty or repeated section name"));
                } else {
                    sections.push(Section { name: name.into(), values: Vec::new() });
                    current = Some(Some(sections.len() - 1));
                }
                continue;
            }
            let section = match current {
                Some(Some(at)) => &mut sections[at],
                Some(None) => &mut defaults,
                None => return Err(wrong("a value before the first [section]")),
            };
            let (key, value) = trimmed.split_once(['=', ':']).ok_or_else(|| wrong("expected key=value"))?;
            let key = key.trim().to_lowercase();
            if key.is_empty() || section.get(&key).is_some() {
                return Err(wrong("empty or repeated key"));
            }
            section.values.push((key, value.trim().into()));
            option_indent = Some(indent);
        }
        for section in &mut sections {
            for (key, value) in &defaults.values {
                if section.get(key).is_none() {
                    section.values.push((key.clone(), value.clone()));
                }
            }
        }
        Ok(Self { sections })
    }

    pub fn section(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|section| section.name == name)
    }

    /// The section, or an empty one.
    pub fn section_or_empty(&self, name: &str) -> Section {
        self.section(name).cloned().unwrap_or_else(|| Section { name: name.into(), values: Vec::new() })
    }

    pub fn sections(&self) -> impl Iterator<Item = &Section> {
        self.sections.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_configparser_reads() {
        let ini = Ini::parse(
            "# comment\n[server]\nbind=0.0.0.0\nDatabase: /var/lib/a.sqlite3\n; another\nlog = a=b\n\n[games]\n\
             fswps2pal=WSFSW1\n[web]\nsecure=yes\nport= 8090 \norigin=https://a\n  b\n",
        )
        .unwrap();
        let server = ini.section("server").unwrap();
        assert_eq!(server.get("bind"), Some("0.0.0.0"));
        assert_eq!(server.get("database"), Some("/var/lib/a.sqlite3"));
        assert_eq!(server.get("log"), Some("a=b"));
        let web = ini.section("web").unwrap();
        assert!(web.boolean("secure", false).unwrap() && !web.boolean("proxy", false).unwrap());
        assert_eq!(web.number("port", 1).unwrap(), 8090);
        assert_eq!(web.get("origin"), Some("https://a\nb"));
        assert!(web.number("origin", 1).is_err());
        assert!(ini.section("limits").is_none());
    }

    #[test]
    fn refuses_what_configparser_refuses() {
        for text in ["a=b\n", "[a]\nno delimiter\n", "[a]\nx=1\nx=2\n", "[a]\n[a]\n"] {
            assert!(Ini::parse(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn default_section() {
        let ini = Ini::parse("[DEFAULT]\na=1\nb=2\n[x]\nb=3\n").unwrap();
        let x = ini.section("x").unwrap();
        assert_eq!((x.get("a"), x.get("b")), (Some("1"), Some("3")));
    }
}

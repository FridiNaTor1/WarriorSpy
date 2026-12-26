// SPDX-License-Identifier: MIT
//! `warriorspy db`: looks at a database, moves it between the first server and this one, and copies it.

use super::Arguments;
use crate::core::ini::Ini;
use crate::core::store::Store;
use crate::core::store::schema::{self, Report};
use crate::{Error, Result};
use std::path::{Path, PathBuf};

/// The database a configuration names, or the file itself.
fn database(path: &str) -> Result<PathBuf> {
    let path = Path::new(path);
    let mut head = [0; 16];
    let read = std::fs::File::open(path).and_then(|mut file| std::io::Read::read(&mut file, &mut head));
    let size = read.map_err(|error| Error::Config(format!("Cannot read {}: {error}", path.display())))?;
    if head[..size].starts_with(b"SQLite format 3") {
        return Ok(path.into());
    }
    let ini = Ini::read(path)?;
    let named = ini.section_or_empty("server").text("database", "accounts.sqlite3").to_owned();
    let folder = std::fs::canonicalize(path)?;
    let found = folder.parent().unwrap_or(Path::new("/")).join(named);
    if !found.exists() {
        return Err(Error::Config(format!("There is no database {}", found.display())));
    }
    Ok(found)
}

fn print(report: &Report) {
    println!("schema {}", report.schema);
    for (table, rows) in &report.tables {
        println!("  {table}: {rows} rows");
    }
    for (scheme, accounts) in &report.schemes {
        println!("  passwords {scheme}: {accounts} accounts");
    }
    println!("  {} admins, {} disabled accounts", report.admins, report.disabled);
    for problem in &report.problems {
        println!("PROBLEM {problem}");
    }
}

/// A change to a database: tried on a copy first, whose rows must stay the same.
fn change(path: &Path, dry_run: bool, what: impl Fn(&Path) -> Result<()>) -> Result<bool> {
    let mut trial = path.as_os_str().to_owned();
    trial.push(format!(".trial-{}", std::process::id()));
    let trial = Trial(trial.into());
    schema::backup(path, &trial.0)?;
    let before = schema::fingerprints(Store::connect(&trial.0)?.connection())?;
    what(&trial.0)?;
    let changed = Store::connect(&trial.0)?;
    let (after, report) = (schema::fingerprints_like(changed.connection(), &before)?, changed.report()?);
    drop(changed);
    print(&report);
    let mut good = report.problems.is_empty();
    for (old, new) in before.iter().zip(&after) {
        let same = old == new;
        println!("  {}: {}", old.table, if same { "every row unchanged" } else { "ROWS CHANGED" });
        good &= same;
    }
    if !good {
        println!("Nothing was changed: the trial on a copy went wrong.");
    } else if dry_run {
        println!("Dry run: the trial on a copy went well; nothing was changed.");
    } else {
        what(path)?;
        println!("Done.");
    }
    Ok(good)
}

/// A copy to try something on, removed at the end.
struct Trial(PathBuf);

impl Drop for Trial {
    fn drop(&mut self) {
        for end in ["", "-journal"] {
            let mut path = self.0.as_os_str().to_owned();
            path.push(end);
            let _ = std::fs::remove_file(path);
        }
    }
}

pub fn run(arguments: &Arguments) -> Result<bool> {
    let words: Vec<&str> = arguments.words.iter().map(String::as_str).collect();
    let dry_run = arguments.has("dry-run");
    match words[..] {
        ["check", path] => {
            let file = database(path)?;
            let good = file == Path::new(path) || super::check_configuration(&Ini::read(Path::new(path))?)?;
            let report = Store::connect_read_only(&file)?.report()?;
            print(&report);
            Ok(good && report.problems.is_empty())
        }
        ["migrate", path] => change(&database(path)?, dry_run, |path| Store::open(path).map(|_| ())),
        ["downgrade", path] => {
            let force = arguments.has("force");
            change(&database(path)?, dry_run, |path| Store::downgrade(path, force))
        }
        ["backup", path, copy] => {
            let copy = Path::new(copy);
            if copy.exists() {
                return Err(Error::Config(format!("{} exists already", copy.display())));
            }
            schema::backup(&database(path)?, copy)?;
            Ok(true)
        }
        _ => Err(Error::Config("db check, migrate, downgrade or backup; see warriorspy help".into())),
    }
}

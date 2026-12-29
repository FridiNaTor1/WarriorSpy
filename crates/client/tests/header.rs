// SPDX-License-Identifier: MIT
//! `c/warriorspy.h` against the protocol of the Rust crates. Without a C compiler there is nothing to check.
#![allow(clippy::unwrap_used)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use warriorspy_client::activity::Record;
use warriorspy_proto::channel::{message, op};

fn build(folder: &Path, compiler: &str, options: &[&str]) -> Option<PathBuf> {
    let program = folder.join(compiler);
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("c/check.c");
    let mut command = Command::new(compiler);
    command.args(options).args(["-Wall", "-Wextra", "-Wconversion", "-Werror", "-o"]).arg(&program).arg(source);
    match command.output() {
        Ok(done) => {
            assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
            Some(program)
        }
        Err(_) => None,
    }
}

fn run(program: &Path, words: [&str; 2], input: &[u8]) -> Vec<u8> {
    let mut child = Command::new(program).args(words).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let done = child.wait_with_output().unwrap();
    assert!(done.status.success());
    done.stdout
}

#[test]
fn the_c_header_speaks_the_protocol() {
    let folder = tempfile::tempdir().unwrap();
    let c = build(folder.path(), "cc", &["-std=c99", "-pedantic"]);
    let both = [c, build(folder.path(), "c++", &["-x", "c++", "-std=c++17"])];
    for program in both.into_iter().flatten() {
        let key = [7; 32];
        let records = [
            Record { number: 1, earned: 1_700_000_000, progress: 1 },
            Record { number: 9, earned: 0, progress: 4_000_000_000 },
        ];
        let records = records.map(Record::encode).concat();
        let request = |name| run(&program, ["request", name], b"");
        let own = |op, own: &[&[u8]]| message(op, &[&[b"rerun".as_slice(), b"", &key], own].concat());
        assert_eq!(request("playing"), own(op::PLAYING, &[b"3", b"race", b"dw_DS2_Arena"]));
        assert_eq!(request("achievements"), own(op::ACHIEVEMENTS, &[&records]));
        assert_eq!(request("read"), own(op::ACHIEVEMENTS, &[]));
        assert_eq!(request("player"), own(op::PLAYER, &[b"12"]));
        assert_eq!(request("friends"), own(op::FRIENDS, &[b"160"]));
        assert_eq!(request("privacy"), own(op::PRIVACY, &[b"nobody"]));
        assert_eq!(request("avatar"), own(op::AVATAR, &[b"207"]));
        assert_eq!(request("avatar?"), own(op::AVATAR, &[]));
        assert_eq!(request("avatar!"), own(op::AVATAR, &[b"1"]));
        assert!(request("long").is_empty());

        let read = |name, bytes: &[u8]| String::from_utf8(run(&program, ["answer", name], bytes)).unwrap();
        let card: [&[u8]; 11] =
            [b"12", b"Fowl", b"match", b"rerun", b"Cel Damage", b"race", b"arena", b"60", b"7200", b"1700000000", b"3"];
        let hidden: [&[u8]; 11] = [b"13", b"Violet", b"hidden", b"", b"", b"", b"", b"", b"", b"", b""];
        let shown = "12|Fowl|match|Cel Damage|arena|60 7200 1700000000 3 ";
        assert_eq!(read("report", &message(0, &[b"60"])), "0 60");
        assert_eq!(read("report", &message(2, &[])), "2 -1");
        assert_eq!(
            read("player", &message(0, &[&card[..], &[&records]].concat())),
            format!("0 {shown}1:1700000000:1 9:0:4000000000 ")
        );
        let two = message(0, &[&[b"2".as_slice()], &card[..], &hidden[..]].concat());
        assert_eq!(read("friends", &two), format!("0 of 2 {shown}13|Violet|hidden|||0 0 0 0 "));
        let avatar = |account: i64, number: u8| [&account.to_be_bytes()[..], &[number]].concat();
        let some = [avatar(2, 9), avatar(3, 0)].concat();
        let all = message(0, &[b"7", &some, &avatar(4, 255)]);
        assert_eq!(read("avatar", &all), "0 7 1 9 1 255 ");
        assert_eq!(read("avatar", &message(0, &[b"999"])), "0 1 1 1 1 1 ");
        assert_eq!(read("avatar", &message(6, &[])), "6 1 1 1 1 1 ");
        assert_eq!(read("avatar", &all[..all.len() - 1]), "0 7 1 9 1 1 ");
        // An answer that is cut off anywhere ends early and nothing else.
        for size in 0..two.len() {
            let cut = read("friends", &two[..size]);
            assert!(format!("0 of 2 {shown}").starts_with(&cut) || cut == "-1 ", "{size}: {cut}");
        }
    }
}

// SPDX-License-Identifier: MIT
//! What names, passwords and messages may look like.

/// The longest news message, in characters (at most twice as many bytes).
pub const NEWS_LIMIT: usize = 200;

const COMMON: [&str; 20] = [
    "PASSWORD",
    "12345678",
    "123456789",
    "1234567890",
    "87654321",
    "QWERTYUI",
    "QWERTYUIOP",
    "ABCDEFGH",
    "11111111",
    "00000000",
    "PASSWORD1",
    "ABC12345",
    "12341234",
    "WARRIORSPY",
    "FULLSPECTRUM",
    "FSWPASSWORD",
    "IDKFA",
    "LETMEIN1",
    "ILOVEYOU",
    "ZAQ12WSX",
];

/// A nickname as a game may send it (Peer's NICK syntax): 1 to 30 characters.
pub fn is_game_nick(nick: &str) -> bool {
    (1..=30).contains(&nick.len()) && nick.bytes().all(|c| c.is_ascii_alphanumeric() || b"_[]`^{}|-".contains(&c))
}

/// A password as a game may send it: 1 to 30 printable ASCII characters.
pub fn is_game_password(password: &[u8]) -> bool {
    (1..=30).contains(&password.len()) && password.iter().all(|c| (32..=126).contains(c))
}

/// A temporary name: a title's guest prefix and 1 to 10 digits.
pub fn is_guest(nick: &str, prefix: &str) -> bool {
    nick.strip_prefix(prefix)
        .is_some_and(|digits| (1..=10).contains(&digits.len()) && digits.bytes().all(|c| c.is_ascii_digit()))
}

/// Why `password` cannot be a new password, if so. Its letters are kept as typed.
pub fn password_problem(password: &str, nick: &str) -> Option<&'static str> {
    let valid = (8..=16).contains(&password.len()) && password.bytes().all(|c| c.is_ascii_alphanumeric());
    if !valid {
        return Some("Use 8 to 16 letters and digits (the game's keyboard has no other characters).");
    }
    // Another case makes a common word no better.
    let password = password.to_ascii_uppercase();
    let mut different: Vec<u8> = password.bytes().collect();
    different.sort_unstable();
    different.dedup();
    if password.contains(&nick.to_uppercase()) || COMMON.contains(&password.as_str()) || different.len() < 4 {
        return Some("Choose a less predictable password.");
    }
    None
}

/// Why `nick` cannot be a new name, if so. Older names may look different: [`is_game_nick`]. `guests`: the reserved
/// prefixes.
pub fn nick_problem<'a>(nick: &str, guests: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let valid = (3..=16).contains(&nick.len())
        && nick.bytes().all(|c| c.is_ascii_alphanumeric())
        && nick.as_bytes()[0].is_ascii_alphabetic();
    if !valid {
        return Some("Use 3 to 16 letters and digits, starting with a letter.".into());
    }
    let reserved = guests.into_iter().find(|prefix| {
        nick.get(..prefix.len()).is_some_and(|start| !prefix.is_empty() && start.eq_ignore_ascii_case(prefix))
    });
    reserved.map(|prefix| format!("Names starting with {} are reserved for guests.", prefix.to_ascii_uppercase()))
}

/// Why `text` (already stripped) cannot be the news message, if so.
pub fn news_problem(text: &str) -> Option<String> {
    if text.chars().count() > NEWS_LIMIT || text.len() > 2 * NEWS_LIMIT {
        return Some(format!("Use at most {NEWS_LIMIT} characters."));
    }
    if text.chars().any(is_control_or_separator) {
        return Some("Use one line of text without control characters.".into());
    }
    None
}

/// Control, format, private and separator characters other than the space.
fn is_control_or_separator(c: char) -> bool {
    c.is_control()
        || (c != ' ' && c.is_whitespace())
        || matches!(c, '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{8e2}' | '\u{180e}'
            | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{e000}'..='\u{f8ff}'
            | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{10ffff}')
}

/// Words separated by single spaces, as Python's `' '.join(text.split())`.
pub fn tidy(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(is_game_nick("a[b]`^{}|-_9") && !is_game_nick("a b") && !is_game_nick("") && !is_game_nick("é"));
        assert!(is_game_nick(&"x".repeat(30)) && !is_game_nick(&"x".repeat(31)));
        assert!(is_guest("fswps21", "fswps2") && !is_guest("fswps2", "fswps2") && !is_guest("fswps2a", "fswps2"));
        assert!(!is_guest("fswps212345678901", "fswps2"));
        assert_eq!(nick_problem("Sergeant", ["fswps2"]), None);
        for nick in ["9lives", "bad_name", "ab", "abcdefghijklmnopq", ""] {
            assert!(nick_problem(nick, ["fswps2"]).unwrap().contains("starting with a letter"));
        }
        assert!(nick_problem("FswPS2123", ["fswps2"]).unwrap().contains("FSWPS2 are reserved"));
    }

    #[test]
    fn passwords() {
        assert_eq!(password_problem("NEWPASS77", "KILO"), None);
        assert!(password_problem("SHORT1", "KILO").unwrap().contains("8 to 16"));
        assert!(password_problem("PASS-WORD9", "KILO").unwrap().contains("letters and digits"));
        assert_eq!(password_problem("newPass77", "KILO"), None);
        for password in ["PASSWORD", "KILO12345", "AAAABBBB", "PassWord", "kilo12345", "aAaAbBbB"] {
            assert!(password_problem(password, "kilo").unwrap().contains("less predictable"));
        }
    }

    #[test]
    fn news() {
        assert_eq!(news_problem("Tórshavn ÆØÅ ok"), None);
        assert_eq!(news_problem(""), None);
        assert!(news_problem(&"x".repeat(201)).is_some() && news_problem(&"\u{1f600}".repeat(150)).is_some());
        assert!(news_problem("a\x01b").is_some() && news_problem("a\u{202e}b").is_some());
        assert_eq!(tidy("  a\t b\u{a0} c "), "a b c");
    }
}

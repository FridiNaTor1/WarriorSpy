// SPDX-License-Identifier: MIT
//! Password verifiers: salted scrypt, with the scheme and its cost stored per account so the cost can be raised.
//!
//! `scrypt$16$8$2` is scrypt with N = 2^16, r = 8, p = 2 over the password; `md5-scrypt$14$8$1` runs over the MD5
//! digest's hexadecimal text, for accounts from before the encrypted channel. Both make 64 bytes.

use crate::core::random;
use crate::{Error, Result};
use md5::{Digest, Md5};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// Accounts from before the encrypted channel.
pub const LEGACY: &str = "md5-scrypt$14$8$1";

/// The scheme of new verifiers for a cost (log2 of scrypt's N).
pub fn scheme(cost: u8) -> String {
    format!("scrypt${cost}$8$2")
}

/// What an account stores instead of its password.
#[derive(Clone, PartialEq, Eq)]
pub struct Verifier {
    pub salt: Vec<u8>,
    pub scheme: String,
    pub hash: Vec<u8>,
}

/// How a password reaches [`derive`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Plain,
    /// Already the original protocol's MD5 digest.
    Digest,
}

fn derive(password: &[u8], salt: &[u8], scheme: &str, form: Form) -> Result<Vec<u8>> {
    let unknown = || Error::Damaged("unknown password scheme");
    let mut parts = scheme.split('$');
    let name = parts.next().unwrap_or_default();
    let mut number = || parts.next().and_then(|text| text.parse::<u32>().ok()).ok_or_else(unknown);
    let (cost, r, p) = (number()?, number()?, number()?);
    if parts.next().is_some() || !matches!(name, "scrypt" | "md5-scrypt") {
        return Err(unknown());
    }
    // The database decides the memory: 1 GiB at most.
    if !(1..=20).contains(&cost) || !(1..=8).contains(&r) || !(1..=16).contains(&p) {
        return Err(unknown());
    }
    let digest;
    let password = if name == "md5-scrypt" && form == Form::Plain {
        digest = Zeroizing::new(random::hex(&Md5::digest(password)).into_bytes());
        &digest
    } else {
        password
    };
    let params = scrypt::Params::new(cost as u8, r, p).map_err(|_| unknown())?;
    let mut hash = vec![0; 64];
    scrypt::scrypt(password, salt, &params, &mut hash).map_err(|_| unknown())?;
    Ok(hash)
}

impl Verifier {
    /// A new verifier with a fresh salt.
    pub fn new(password: &[u8], scheme: String) -> Result<Self> {
        let salt = random::bytes::<16>().to_vec();
        let hash = derive(password, &salt, &scheme, Form::Plain)?;
        Ok(Self { salt, scheme, hash })
    }

    /// Whether `password` is the right one. Slow on purpose.
    pub fn matches(&self, password: &[u8], form: Form) -> Result<bool> {
        Ok(derive(password, &self.salt, &self.scheme, form)?.ct_eq(&self.hash).into())
    }

    /// Whether this server can check the verifier at all (the adoption check of an existing database).
    pub fn is_known(&self) -> bool {
        let mut parts = self.scheme.split('$');
        let known = matches!(parts.next(), Some("scrypt" | "md5-scrypt"));
        let numbers: Vec<Option<u32>> = parts.map(|text| text.parse().ok()).collect();
        known
            && matches!(numbers[..], [Some(1..=20), Some(1..=8), Some(1..=16)])
            && self.salt.len() == 16
            && self.hash.len() == 64
    }
}

/// How the letters of an account's password count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Letters {
    /// The first server and the games of its time turned every password into capitals: small letters count as
    /// capitals, until the owner changes the password.
    #[default]
    AnyCase,
    /// As typed, and there are no small ones.
    Capitals,
    /// As typed, with small ones: a game whose keyboard has only capitals cannot sign in.
    Small,
}

impl Letters {
    /// Of a new password that is stored as it was typed.
    pub fn of(password: &[u8]) -> Self {
        if password.iter().any(u8::is_ascii_lowercase) { Self::Small } else { Self::Capitals }
    }
}

/// What to try for a typed password: as it is and, where the case does not count, in capitals.
pub fn candidates(password: &[u8], letters: Letters) -> Vec<Zeroizing<Vec<u8>>> {
    let upper = password.to_ascii_uppercase();
    let mut out = vec![Zeroizing::new(password.to_vec())];
    if letters == Letters::AnyCase && upper != password {
        out.push(Zeroizing::new(upper));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made with the first server's accounts.derive().
    const SALT: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

    #[test]
    fn verifiers_match_the_first_server() {
        for (scheme, start) in include!("password_vectors.rs") {
            let hash = derive(b"OLDPASS1", &SALT, scheme, Form::Plain).unwrap();
            assert_eq!(random::hex(&hash), start, "{scheme}");
        }
    }

    #[test]
    fn matching() {
        let verifier = Verifier::new(b"CAPS1234", scheme(4)).unwrap();
        assert!(verifier.is_known());
        assert!(verifier.matches(b"CAPS1234", Form::Plain).unwrap());
        assert!(!verifier.matches(b"CAPS1235", Form::Plain).unwrap());
        let legacy = Verifier::new(b"secret-1", LEGACY.into()).unwrap();
        let digest = random::hex(&Md5::digest(b"secret-1"));
        assert!(legacy.matches(digest.as_bytes(), Form::Digest).unwrap());
        for scheme in ["", "scrypt$16$8", "scrypt$40$8$2", "bcrypt$1$1$1", "scrypt$4$8$2$1"] {
            let other = Verifier { scheme: scheme.into(), ..verifier.clone() };
            assert!(!other.is_known() && other.matches(b"CAPS1234", Form::Plain).is_err(), "{scheme}");
        }
    }

    #[test]
    fn capitals_are_a_second_candidate_for_old_passwords() {
        let list = |text: &[u8], letters| candidates(text, letters).iter().map(|c| c.to_vec()).collect::<Vec<_>>();
        assert_eq!(list(b"abc1", Letters::AnyCase), [b"abc1".to_vec(), b"ABC1".to_vec()]);
        assert_eq!(list(b"ABC1", Letters::AnyCase), [b"ABC1".to_vec()]);
        assert_eq!(list(b"abc1", Letters::Capitals), [b"abc1".to_vec()]);
        assert_eq!((Letters::of(b"ABC1"), Letters::of(b"ABc1")), (Letters::Capitals, Letters::Small));
    }
}

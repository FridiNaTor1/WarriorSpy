// SPDX-License-Identifier: MIT
//! Ed25519 signatures over a server release: its name, version and SHA-256, so a valid signature cannot be moved to
//! another version.

use crate::core::random::{hex, unhex};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

/// The keys whose signatures count. The private half lives only in the release workflow's secret and with the owner.
/// To change it: ship a release, signed with the old key, that lists both; then sign with the new one.
pub const RELEASE_KEYS: &[&str] = &[
    "b1287dab3498dc331726c9369b50c94ea05e1b34e7a85f4c004d8aff4ab5c61e", // 2026-12-17, the first release key
];

fn statement(name: &str, version: &str, sha256: &str) -> Vec<u8> {
    format!("WarriorSpy server release\n{name}\n{version}\n{sha256}\n").into_bytes()
}

pub fn digest(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// The signature's text for release `name` / `version`.
pub fn sign(key: &SigningKey, name: &str, version: &str, data: &[u8]) -> String {
    hex(&key.sign(&statement(name, version, &digest(data))).to_bytes())
}

/// Why `data` is not release `name` / `version` with a matching `.sha256` file and a signature by one of `keys`.
pub fn verify(
    name: &str,
    version: &str,
    data: &[u8],
    sha256: &str,
    signature: &str,
    keys: &[String],
) -> Result<(), &'static str> {
    let digest = digest(data);
    if sha256.split_whitespace().next().is_none_or(|listed| !listed.eq_ignore_ascii_case(&digest)) {
        return Err("checksum mismatch");
    }
    if keys.is_empty() {
        return Err("no release key is known");
    }
    let bytes = unhex(signature.trim()).and_then(|bytes| bytes.try_into().ok()).ok_or("bad signature")?;
    let (signature, message) = (Signature::from_bytes(&bytes), statement(name, version, &digest));
    let good = keys.iter().any(|key| {
        let key = unhex(key).and_then(|key| key.try_into().ok()).and_then(|key| VerifyingKey::from_bytes(&key).ok());
        key.is_some_and(|key| key.verify_strict(&message, &signature).is_ok())
    });
    if good { Ok(()) } else { Err("bad signature") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_signed_release_verifies() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let keys = [hex(&key.verifying_key().to_bytes())];
        let (data, name) = (b"archive".as_slice(), "warriorspy-server-1.0.0.tar.gz");
        let (sha, signature) = (format!("{}  {name}\n", digest(data)), sign(&key, name, "1.0.0", data));
        let check = |name: &str, version: &str, data: &[u8], signature: &str, keys: &[String]| {
            verify(name, version, data, &sha, signature, keys)
        };
        assert_eq!(check(name, "1.0.0", data, &signature, &keys), Ok(()));
        assert_eq!(check(name, "1.0.1", data, &signature, &keys), Err("bad signature"));
        assert_eq!(check("other", "1.0.0", data, &signature, &keys), Err("bad signature"));
        assert_eq!(check(name, "1.0.0", b"other", &signature, &keys), Err("checksum mismatch"));
        assert_eq!(check(name, "1.0.0", data, "zz", &keys), Err("bad signature"));
        assert_eq!(check(name, "1.0.0", data, &signature, &[]), Err("no release key is known"));
        let builtin: Vec<String> = RELEASE_KEYS.iter().map(|&key| key.into()).collect();
        assert_eq!(check(name, "1.0.0", data, &signature, &builtin), Err("bad signature"));
    }
}

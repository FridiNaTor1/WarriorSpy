// SPDX-License-Identifier: MIT
//! The primitives of the encrypted account channel: X25519 (RFC 7748), ChaCha20-Poly1305 (RFC 8439) and HKDF-SHA256
//! (RFC 5869), from the RustCrypto and dalek crates.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

/// The length of the tag [`seal`] appends.
pub const TAG: usize = 16;

/// The public half of an X25519 secret.
pub fn public_key(secret: &[u8; 32]) -> [u8; 32] {
    PublicKey::from(&StaticSecret::from(*secret)).to_bytes()
}

/// The shared secret, or `None` when the peer's key gives the all-zero value.
pub fn x25519(secret: &[u8; 32], point: &[u8; 32]) -> Option<[u8; 32]> {
    let shared = StaticSecret::from(*secret).diffie_hellman(&PublicKey::from(*point));
    shared.was_contributory().then(|| shared.to_bytes())
}

/// The nonce of record number `counter`: four zero bytes and the counter, big endian.
pub fn record_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(&counter.to_be_bytes());
    nonce
}

/// The ciphertext of `plain` followed by its tag.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], plain: &[u8], aad: &[u8]) -> Vec<u8> {
    ChaCha20Poly1305::new(&Key::from(*key))
        .encrypt(&Nonce::from(*nonce), Payload { msg: plain, aad })
        .expect("a record is far below the cipher's length limit")
}

/// The plaintext, or `None` when the tag does not match.
pub fn open(key: &[u8; 32], nonce: &[u8; 12], sealed: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    ChaCha20Poly1305::new(&Key::from(*key)).decrypt(&Nonce::from(*nonce), Payload { msg: sealed, aad }).ok()
}

/// HKDF-SHA256 with 64 bytes of output.
pub fn hkdf64(ikm: &[u8], salt: &[u8], info: &[u8]) -> [u8; 64] {
    let mut out = [0; 64];
    Hkdf::<Sha256>::new(Some(salt), ikm).expand(info, &mut out).expect("64 bytes are within HKDF-SHA256's limit");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn x25519_rfc7748() {
        let secret: [u8; 32] =
            hex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb").try_into().unwrap();
        let other: [u8; 32] =
            hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a").try_into().unwrap();
        assert_eq!(
            public_key(&secret).to_vec(),
            hex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")
        );
        let shared = x25519(&secret, &other).unwrap();
        assert_eq!(shared.to_vec(), hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742"));
        assert_eq!(x25519(&secret, &[0; 32]), None);
    }

    #[test]
    fn chacha20poly1305_rfc8439() {
        let key: [u8; 32] = (0x80..0xa0).collect::<Vec<u8>>().try_into().unwrap();
        let nonce: [u8; 12] = hex("070000004041424344454647").try_into().unwrap();
        let aad = hex("50515253c0c1c2c3c4c5c6c7");
        let plain = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, \
                      sunscreen would be it.";
        let sealed = seal(&key, &nonce, plain, &aad);
        assert_eq!(sealed[..16].to_vec(), hex("d31a8d34648e60db7b86afbc53ef7ec2"));
        assert_eq!(sealed[plain.len()..].to_vec(), hex("1ae10b594f09e26a7e902ecbd0600691"));
        assert_eq!(open(&key, &nonce, &sealed, &aad).unwrap(), plain);
        let mut damaged = sealed.clone();
        damaged[3] ^= 1;
        assert_eq!(open(&key, &nonce, &damaged, &aad), None);
        assert_eq!(open(&key, &nonce, &sealed[..10], &aad), None);
    }

    #[test]
    fn hkdf_rfc5869() {
        let okm = hkdf64(&[0x0b; 22], &hex("000102030405060708090a0b0c"), &hex("f0f1f2f3f4f5f6f7f8f9"));
        assert_eq!(
            okm[..42].to_vec(),
            hex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865")
        );
    }

    #[test]
    fn nonces_count_big_endian() {
        assert_eq!(record_nonce(0x0102), [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2]);
    }
}

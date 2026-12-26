// SPDX-License-Identifier: MIT
//! The transforms of the original Peer, QR2 and master list protocols. They only obscure traffic: nothing secret may
//! depend on them (sign-in uses one-time tickets from the encrypted account channel).

fn permutation(key: impl Fn(usize) -> u8, descending: bool) -> [u8; 256] {
    let mut table: [u8; 256] = std::array::from_fn(|i| if descending { 255 - i as u8 } else { i as u8 });
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(table[i]).wrapping_add(key(i));
        table.swap(i, usize::from(j));
    }
    table
}

/// One direction of a Peer chat connection after `CRYPT`.
pub struct ChatStream {
    table: [u8; 256],
    x: u8,
    y: u8,
}

impl ChatStream {
    /// `challenge`: the direction's string from the 705 reply; `key`: the title's protocol constant. Neither may be
    /// empty.
    pub fn new(challenge: &[u8], key: &[u8]) -> Self {
        let table = permutation(
            |i| {
                let at = i % challenge.len();
                challenge[at] ^ key[at % key.len()]
            },
            true,
        );
        Self { table, x: 0, y: 0 }
    }

    /// Encrypts or decrypts the next bytes of the stream in place.
    pub fn apply(&mut self, data: &mut [u8]) {
        for value in data {
            self.x = self.x.wrapping_add(1);
            self.y = self.y.wrapping_add(self.table[usize::from(self.x)]);
            self.table.swap(usize::from(self.x), usize::from(self.y));
            let sum = self.table[usize::from(self.x)].wrapping_add(self.table[usize::from(self.y)]);
            *value ^= self.table[usize::from(sum)];
        }
    }
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The answer a host gives to a QR2 challenge (base64 of zero-filled groups, never `=`).
pub fn qr2_response(challenge: &[u8], key: &[u8]) -> Vec<u8> {
    let mut table = permutation(|i| key[i % key.len()], false);
    let (mut x, mut y) = (0u8, 0u8);
    let mut data: Vec<u8> = challenge
        .iter()
        .map(|&value| {
            x = x.wrapping_add(1).wrapping_add(value);
            y = y.wrapping_add(table[usize::from(x)]);
            table.swap(usize::from(x), usize::from(y));
            value ^ table[usize::from(table[usize::from(x)].wrapping_add(table[usize::from(y)]))]
        })
        .collect();
    data.resize(data.len().next_multiple_of(3), 0);
    data.as_chunks::<3>()
        .0
        .iter()
        .flat_map(|group| {
            let bits = u32::from(group[0]) << 16 | u32::from(group[1]) << 8 | u32::from(group[2]);
            [18, 12, 6, 0].map(|shift| BASE64[(bits >> shift) as usize & 63])
        })
        .collect()
}

/// The master list's cipher: the last plaintext and ciphertext bytes feed back into the permutation.
pub struct ListCipher {
    table: [u8; 256],
    a: u8,
    b: u8,
    c: u8,
    plain: u8,
    cipher: u8,
}

impl ListCipher {
    /// `seed`: the client's eight bytes; `key`: the title's protocol constant; `salt`: the server's random bytes.
    pub fn new(seed: &[u8; 8], key: &[u8], salt: &[u8]) -> Self {
        let mut seed = *seed;
        for (i, &octet) in salt.iter().enumerate() {
            seed[(i * usize::from(key[i % key.len()])) % 8] ^= seed[i % 8] ^ octet;
        }
        let mut table: [u8; 256] = std::array::from_fn(|i| i as u8);
        let (mut pos, mut index) = (0usize, 0u8);
        for end in (1..=255u8).rev() {
            let mask = u8::MAX >> end.leading_zeros();
            let mut pick = 0;
            for attempt in 0..12 {
                index = table[usize::from(index)].wrapping_add(seed[pos]);
                pos = (pos + 1) % 8;
                if pos == 0 {
                    index = index.wrapping_add(8);
                }
                pick = index & mask;
                if attempt == 11 {
                    pick %= end;
                }
                if pick <= end {
                    break;
                }
            }
            table.swap(usize::from(end), usize::from(pick));
        }
        Self { a: table[1], b: table[3], c: table[5], plain: table[7], cipher: table[usize::from(index)], table }
    }

    fn step(&mut self) -> u8 {
        let t = &mut self.table;
        self.b = self.b.wrapping_add(t[usize::from(self.a)]);
        self.a = self.a.wrapping_add(1);
        let saved = t[usize::from(self.cipher)];
        t[usize::from(self.cipher)] = t[usize::from(self.b)];
        t[usize::from(self.b)] = t[usize::from(self.plain)];
        t[usize::from(self.plain)] = t[usize::from(self.a)];
        t[usize::from(self.a)] = saved;
        self.c = self.c.wrapping_add(t[usize::from(saved)]);
        let inner =
            t[usize::from(self.plain)].wrapping_add(t[usize::from(self.cipher)]).wrapping_add(t[usize::from(self.b)]);
        let last = t[usize::from(self.c)].wrapping_add(t[usize::from(self.a)]);
        t[usize::from(t[usize::from(inner)])] ^ t[usize::from(last)]
    }

    pub fn encrypt(&mut self, data: &mut [u8]) {
        for value in data {
            self.cipher = {
                let mask = self.step();
                *value ^ mask
            };
            self.plain = *value;
            *value = self.cipher;
        }
    }

    pub fn decrypt(&mut self, data: &mut [u8]) {
        for value in data {
            let mask = self.step();
            self.cipher = *value;
            *value ^= mask;
            self.plain = *value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    // The expected values come from the first server's implementation, which was checked against the original
    // client's own code.
    include!("gamespy_vectors.rs");

    #[test]
    fn chat_stream_matches_the_first_server() {
        for (challenge, key, plain, expected) in CHAT {
            let mut stream = ChatStream::new(challenge, key);
            let mut data = plain.to_vec();
            let half = data.len() / 2;
            stream.apply(&mut data[..half]);
            stream.apply(&mut data[half..]);
            assert_eq!(hex(&data), *expected);
            ChatStream::new(challenge, key).apply(&mut data);
            assert_eq!(data, *plain);
        }
    }

    #[test]
    fn qr2_response_matches_the_first_server() {
        for (challenge, key, expected) in RESPONSE {
            assert_eq!(qr2_response(challenge, key), *expected);
        }
    }

    #[test]
    fn list_cipher_matches_the_first_server() {
        for (seed, key, salt, plain, expected) in LIST {
            let mut data = plain.to_vec();
            ListCipher::new(seed, key, salt).encrypt(&mut data);
            assert_eq!(hex(&data), *expected);
            ListCipher::new(seed, key, salt).decrypt(&mut data);
            assert_eq!(data, *plain);
        }
    }
}

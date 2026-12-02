//! Reads which primary keys an ASCII-armored OpenPGP public key file
//! holds.
//!
//! A repository's signing key is trusted for every package the repository
//! serves, so a plan can hold the key file to the fingerprints of the
//! primary keys it should carry. This module answers the one question
//! that takes: which primary keys are in this file? It reads the armor
//! and the packet framing, and hashes each primary key packet
//! (RFC 9580, sections 4.2, 5.5.4 and 6). It verifies no signature:
//! whether a subkey or a user ID belongs to its primary key is the
//! consumer's to check, as apt does when it verifies a repository.
//!
//! The file is armor alone. The one caller installs the key as
//! `<name>.asc`, which apt reads as armor and never as bare packets
//! (apt-secure(8)), so a key served without armor is refused by name.
//!
//! The reader is strict, so that nothing it skips can be a key another
//! reader finds: a file is refused where it holds text outside a public
//! key block, a length that does not say where a packet ends, or a
//! packet that is no part of a certificate (RFC 9580, section 10.1).
//! That is stricter than the RFC in one place, on purpose: the RFC has
//! a reader ignore an unknown packet of a non-critical type (40 to 63),
//! and here such a packet is refused.
//!
//! Note(cc): written by hand where a crate could parse the file (`pgp`,
//! `sequoia-openpgp`). A fingerprint is one hash over one packet, and
//! either crate brings every cipher and signature scheme of OpenPGP into
//! `lusid-apply` to compute it. Revisit if lusid comes to verify a
//! signature itself.

use std::collections::BTreeSet;
use std::fmt::Display;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use thiserror::Error;

const ARMOR_BEGIN: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----";
const ARMOR_END: &str = "-----END PGP PUBLIC KEY BLOCK-----";

// Packet type IDs (RFC 9580, section 5).
const SIGNATURE: u8 = 2;
const PUBLIC_KEY: u8 = 6;
const MARKER: u8 = 10;
const USER_ID: u8 = 13;
const PUBLIC_SUBKEY: u8 = 14;
const USER_ATTRIBUTE: u8 = 17;
const PADDING: u8 = 21;

/// The fingerprint of a primary key, as uppercase hex: 40 digits for a
/// version 4 key, 64 for a version 6 key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Fingerprint(String);

impl Fingerprint {
    /// Read a fingerprint as a publisher prints it: hex digits in either
    /// case, with spaces between groups. `None` where the text is not 40
    /// or 64 hex digits.
    pub fn parse(text: &str) -> Option<Self> {
        let digits: String = text.chars().filter(|c| *c != ' ').collect();
        let is_fingerprint =
            matches!(digits.len(), 40 | 64) && digits.chars().all(|c| c.is_ascii_hexdigit());
        is_fingerprint.then(|| Fingerprint(digits.to_ascii_uppercase()))
    }

    /// A list of fingerprints as one line, for a message.
    pub fn join(fingerprints: &[Fingerprint]) -> String {
        fingerprints
            .iter()
            .map(|fingerprint| fingerprint.0.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn of_digest(digest: &[u8]) -> Self {
        Fingerprint(digest.iter().map(|byte| format!("{byte:02X}")).collect())
    }
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error("{0:?} is not a key fingerprint")]
pub struct NotAFingerprint(String);

/// A fingerprint read back from its serialized form is held to the same
/// rule as one a plan writes.
impl TryFrom<String> for Fingerprint {
    type Error = NotAFingerprint;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Fingerprint::parse(&text).ok_or(NotAFingerprint(text))
    }
}

impl Display for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Why a file cannot be read as a public key file.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum KeyFileError {
    #[error("the file holds no key")]
    NoKey,

    #[error("the file is not an ASCII-armored OpenPGP public key: {0}")]
    NotAKeyFile(&'static str),

    #[error("a packet runs past the end of the file")]
    Truncated,

    #[error(
        "a packet's length is one this reader does not take: partial, indeterminate, or a version 4 key over 65535 octets"
    )]
    UnsupportedLength,

    #[error("a packet of type {type_id} where a public key file holds none")]
    UnexpectedPacket { type_id: u8 },

    #[error("a version {version} key, where this reader takes version 4 and version 6")]
    UnsupportedKeyVersion { version: u8 },
}

/// Why a key file is not the keys it is held to.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum KeyNotHeld {
    #[error(transparent)]
    Unreadable(#[from] KeyFileError),

    #[error(
        "the file holds the keys [{}], where [{}] are held",
        Fingerprint::join(.found),
        Fingerprint::join(.held)
    )]
    OtherKeys {
        held: Vec<Fingerprint>,
        found: Vec<Fingerprint>,
    },
}

/// The fingerprint of every primary key in a public key file, in the
/// file's order. The file is ASCII armor: one `PGP PUBLIC KEY BLOCK` or
/// several, with only blank lines around them.
pub fn primary_key_fingerprints(file: &[u8]) -> Result<Vec<Fingerprint>, KeyFileError> {
    let packets = dearmor(file)?;
    let mut rest = packets.as_slice();

    let mut fingerprints = Vec::new();
    while !rest.is_empty() {
        let (type_id, body, after) = read_packet(rest)?;
        match type_id {
            PUBLIC_KEY => fingerprints.push(fingerprint(body)?),
            // What a primary key carries: read past, and only after one.
            SIGNATURE | USER_ID | PUBLIC_SUBKEY | USER_ATTRIBUTE | PADDING
                if !fingerprints.is_empty() => {}
            // A marker may stand anywhere, and every reader ignores it.
            MARKER => {}
            _ => return Err(KeyFileError::UnexpectedPacket { type_id }),
        }
        rest = after;
    }

    if fingerprints.is_empty() {
        return Err(KeyFileError::NoKey);
    }
    Ok(fingerprints)
}

/// Check that `file` holds every primary key `held` names and no other.
pub fn check_holds_exactly(file: &[u8], held: &[Fingerprint]) -> Result<(), KeyNotHeld> {
    let found = primary_key_fingerprints(file)?;
    if found.iter().collect::<BTreeSet<_>>() == held.iter().collect::<BTreeSet<_>>() {
        Ok(())
    } else {
        Err(KeyNotHeld::OtherKeys {
            held: held.to_vec(),
            found,
        })
    }
}

/// The packets inside every armored block of `file`, joined (RFC 9580,
/// section 6.2).
fn dearmor(file: &[u8]) -> Result<Vec<u8>, KeyFileError> {
    // Every packet opens with bit 7 set (RFC 9580, section 4.2), which no
    // octet of armor has.
    if file.first().is_some_and(|first| first & 0x80 != 0) {
        return Err(KeyFileError::NotAKeyFile("it is packets with no armor"));
    }
    let text =
        std::str::from_utf8(file).map_err(|_| KeyFileError::NotAKeyFile("it is not text"))?;
    let mut lines = text.lines().map(str::trim_end);
    let mut packets = Vec::new();

    while let Some(line) = lines.by_ref().find(|line| !line.is_empty()) {
        if line != ARMOR_BEGIN {
            return Err(KeyFileError::NotAKeyFile("a line stands outside a block"));
        }

        // Armor headers, up to the blank line that ends them.
        loop {
            match lines.next() {
                None => return Err(KeyFileError::NotAKeyFile("a block does not end")),
                Some("") => break,
                Some(header) if header.contains(':') => {}
                Some(_) => return Err(KeyFileError::NotAKeyFile("an armor header has no colon")),
            }
        }

        let mut base64 = String::new();
        let mut checksum_seen = false;
        loop {
            match lines.next() {
                None => return Err(KeyFileError::NotAKeyFile("a block does not end")),
                Some(ARMOR_END) => break,
                Some("") => {}
                // The optional CRC, which a reader must not judge a block
                // by (RFC 9580, section 6.1). It ends the data.
                Some(line) if line.starts_with('=') => checksum_seen = true,
                Some(_) if checksum_seen => {
                    return Err(KeyFileError::NotAKeyFile("data follows a checksum"));
                }
                Some(line) => base64.extend(line.chars().filter(|c| !c.is_ascii_whitespace())),
            }
        }
        let block = STANDARD
            .decode(base64)
            .map_err(|_| KeyFileError::NotAKeyFile("a block is not base64"))?;
        packets.extend(block);
    }

    Ok(packets)
}

/// Split the first packet off `input`: its type, its body and what
/// follows it (RFC 9580, section 4.2).
fn read_packet(input: &[u8]) -> Result<(u8, &[u8], &[u8]), KeyFileError> {
    let (first, rest) = take(input, 1)?;
    let first = first[0];
    if first & 0x80 == 0 {
        return Err(KeyFileError::NotAKeyFile("a block holds what is no packet"));
    }

    let (type_id, length, rest) = if first & 0x40 != 0 {
        // The OpenPGP format: the first length octet says how many follow.
        let type_id = first & 0x3F;
        let (octet, rest) = take(rest, 1)?;
        match octet[0] {
            short @ 0..=191 => (type_id, usize::from(short), rest),
            high @ 192..=223 => {
                let (low, rest) = take(rest, 1)?;
                let length = ((usize::from(high) - 192) << 8) + usize::from(low[0]) + 192;
                (type_id, length, rest)
            }
            255 => {
                let (octets, rest) = take(rest, 4)?;
                (type_id, scalar(octets), rest)
            }
            // A partial body length: the packet is a stream.
            _ => return Err(KeyFileError::UnsupportedLength),
        }
    } else {
        // The legacy format: the first octet's low bits say how many
        // length octets follow.
        let type_id = (first >> 2) & 0x0F;
        let octets = match first & 0x03 {
            0 => 1,
            1 => 2,
            2 => 4,
            // Indeterminate: the packet runs to the end of the file.
            _ => return Err(KeyFileError::UnsupportedLength),
        };
        let (octets, rest) = take(rest, octets)?;
        (type_id, scalar(octets), rest)
    };

    let (body, rest) = take(rest, length)?;
    Ok((type_id, body, rest))
}

fn take(input: &[u8], count: usize) -> Result<(&[u8], &[u8]), KeyFileError> {
    input.split_at_checked(count).ok_or(KeyFileError::Truncated)
}

/// A big-endian number of up to four octets.
fn scalar(octets: &[u8]) -> usize {
    octets
        .iter()
        .fold(0, |number, octet| (number << 8) | usize::from(*octet))
}

/// The fingerprint of a Public-Key packet's body (RFC 9580, section
/// 5.5.4): a hash over a marker octet, the body's length and the body.
fn fingerprint(key: &[u8]) -> Result<Fingerprint, KeyFileError> {
    match key.first() {
        Some(4) => {
            let length = u16::try_from(key.len()).map_err(|_| KeyFileError::UnsupportedLength)?;
            let mut hash = Sha1::new();
            hash.update([0x99]);
            hash.update(length.to_be_bytes());
            hash.update(key);
            Ok(Fingerprint::of_digest(&hash.finalize()))
        }
        Some(6) => {
            let length = u32::try_from(key.len()).map_err(|_| KeyFileError::UnsupportedLength)?;
            let mut hash = Sha256::new();
            hash.update([0x9B]);
            hash.update(length.to_be_bytes());
            hash.update(key);
            Ok(Fingerprint::of_digest(&hash.finalize()))
        }
        Some(version) => Err(KeyFileError::UnsupportedKeyVersion { version: *version }),
        None => Err(KeyFileError::Truncated),
    }
}

/// Two keys made for the crate's tests with GnuPG 2.2.40 (`gpg
/// --quick-gen-key "lusid test key one" ed25519 sign never`), each
/// fingerprint as `gpg --list-keys` printed it. Nothing trusts them.
#[cfg(test)]
pub(crate) mod test_keys {
    pub const KEY_ONE: &str = "\
-----BEGIN PGP PUBLIC KEY BLOCK-----

mDMEaw93PhYJKwYBBAHaRw8BAQdAyrtjFgJvOi2btfuO06TKoh2ZVd0Spyt0Px2e
2a6PrxK0Emx1c2lkIHRlc3Qga2V5IG9uZYiQBBMWCAA4FiEEmycqF/urjDNt9Bkt
gBtFa8ImCeoFAmsPdz4CGwMFCwkIBwIGFQoJCAsCBBYCAwECHgECF4AACgkQgBtF
a8ImCepfoAD/YpL9JVMeVbj4T8n76g6+dbZjVuHmPx3Mj8wU41AW2oIBAL6F3mRh
7SSj+40Nf7mLjjxyy/fiAlnbeabacum7r8MO
=Bvgw
-----END PGP PUBLIC KEY BLOCK-----
";
    pub const ONE: &str = "9B272A17FBAB8C336DF4192D801B456BC22609EA";

    pub const KEY_TWO: &str = "\
-----BEGIN PGP PUBLIC KEY BLOCK-----

mDMEaw93PhYJKwYBBAHaRw8BAQdAVvC18y8j0sTyp0wGPCYTFWtYr39eFaiEp2KR
8MWqrW20Emx1c2lkIHRlc3Qga2V5IHR3b4iQBBMWCAA4FiEE45106CtCS4Hoeabw
O+lxViBvqOgFAmsPdz4CGwMFCwkIBwIGFQoJCAsCBBYCAwECHgECF4AACgkQO+lx
ViBvqOhiHAEA7Rwk/fo3yuRzEsfHWS8acVda7G19/jYKki5++7B69QMA/0FPkPbE
lguY+3hpXzOKVlUwWIvAKJSRtZK1CC0in3gG
=8ycu
-----END PGP PUBLIC KEY BLOCK-----
";
    pub const TWO: &str = "E39D74E82B424B81E879A6F03BE97156206FA8E8";
}

#[cfg(test)]
mod tests {
    use super::test_keys::{KEY_ONE, KEY_TWO, ONE, TWO};
    use super::*;

    // RFC 9580, appendix A.3, "Sample Version 6 Certificate", with the
    // primary key's fingerprint as the RFC prints it.
    const KEY_V6: &str = "\
-----BEGIN PGP PUBLIC KEY BLOCK-----

xioGY4d/4xsAAAAg+U2nu0jWCmHlZ3BqZYfQMxmZu52JGggkLq2EVD34laPCsQYf
GwoAAABCBYJjh3/jAwsJBwUVCg4IDAIWAAKbAwIeCSIhBssYbE8GCaaX5NUt+mxy
KwwfHifBilZwj2Ul7Ce62azJBScJAgcCAAAAAK0oIBA+LX0ifsDm185Ecds2v8lw
gyU2kCcUmKfvBXbAf6rhRYWzuQOwEn7E/aLwIwRaLsdry0+VcallHhSu4RN6HWaE
QsiPlR4zxP/TP7mhfVEe7XWPxtnMUMtf15OyA51YBM4qBmOHf+MZAAAAIIaTJINn
+eUBXbki+PSAld2nhJh/LVmFsS+60WyvXkQ1wpsGGBsKAAAALAWCY4d/4wKbDCIh
BssYbE8GCaaX5NUt+mxyKwwfHifBilZwj2Ul7Ce62azJAAAAAAQBIKbpGG2dWTX8
j+VjFM21J0hqWlEg+bdiojWnKfA5AQpWUWtnNwDEM0g12vYxoWM8Y81W+bHBw805
I8kWVkXU6vFOi+HWvv/ira7ofJu16NnoUkhclkUrk0mXubZvyl4GBg==
-----END PGP PUBLIC KEY BLOCK-----
";
    const V6: &str = "CB186C4F0609A697E4D52DFA6C722B0C1F1E27C18A56708F6525EC27BAD9ACC9";

    fn fingerprint(text: &str) -> Fingerprint {
        Fingerprint::parse(text).expect("a fingerprint")
    }

    fn found(file: &str) -> Vec<String> {
        primary_key_fingerprints(file.as_bytes())
            .expect("a key file")
            .into_iter()
            .map(|fingerprint| fingerprint.to_string())
            .collect()
    }

    /// The packets of one armored block, as a `.gpg` file holds them.
    fn packets(armored: &str) -> Vec<u8> {
        let base64: String = armored
            .lines()
            .filter(|line| !line.starts_with('-') && !line.starts_with('='))
            .collect();
        STANDARD.decode(base64).expect("base64")
    }

    /// One armored block around `packets`.
    fn armor(packets: &[u8]) -> String {
        format!(
            "{ARMOR_BEGIN}\n\n{}\n{ARMOR_END}\n",
            STANDARD.encode(packets)
        )
    }

    fn read(packets: &[u8]) -> Result<Vec<Fingerprint>, KeyFileError> {
        primary_key_fingerprints(armor(packets).as_bytes())
    }

    #[test]
    fn a_version_4_key_has_the_fingerprint_gpg_prints() {
        assert_eq!(found(KEY_ONE), [ONE]);
        assert_eq!(found(KEY_TWO), [TWO]);
    }

    #[test]
    fn a_version_6_key_has_the_fingerprint_the_rfc_prints() {
        assert_eq!(found(KEY_V6), [V6]);
    }

    /// apt reads a `.asc` file as armor alone, so a key served as bare
    /// packets, as a `.gpg` file is, cannot be the file that is installed.
    #[test]
    fn packets_with_no_armor_are_refused() {
        let result = primary_key_fingerprints(&packets(KEY_ONE));
        assert!(
            matches!(result, Err(KeyFileError::NotAKeyFile(reason)) if reason.contains("no armor")),
            "{result:?}"
        );
    }

    #[test]
    fn every_primary_key_is_found_and_no_subkey() {
        // Two armored blocks in one file, as GitHub's CLI ships its keys.
        assert_eq!(found(&format!("{KEY_ONE}\n{KEY_TWO}")), [ONE, TWO]);

        // One block of three keys, the RFC's key with its subkey among
        // them.
        let keyring = [packets(KEY_TWO), packets(KEY_V6), packets(KEY_ONE)].concat();
        assert_eq!(found(&armor(&keyring)), [TWO, V6, ONE]);
    }

    #[test]
    fn armor_headers_and_windows_line_ends_are_read_past() {
        let with_headers = KEY_ONE
            .replacen("\n\n", "\nVersion: test\nComment: a key\n\n", 1)
            .replace('\n', "\r\n");
        assert_eq!(found(&with_headers), [ONE]);
    }

    #[test]
    fn a_file_holding_exactly_the_keys_held_passes_in_any_order() {
        let both = format!("{KEY_ONE}{KEY_TWO}");
        let held = [fingerprint(TWO), fingerprint(ONE)];
        assert_eq!(check_holds_exactly(both.as_bytes(), &held), Ok(()));
        assert_eq!(
            check_holds_exactly(KEY_ONE.as_bytes(), &[fingerprint(ONE)]),
            Ok(())
        );
    }

    #[test]
    fn another_key_is_refused_naming_both() {
        let held = vec![fingerprint(ONE)];
        assert_eq!(
            check_holds_exactly(KEY_TWO.as_bytes(), &held),
            Err(KeyNotHeld::OtherKeys {
                held,
                found: vec![fingerprint(TWO)],
            })
        );
    }

    /// The case the check is for: the right key with a second one beside
    /// it, which apt would trust as much as the first.
    #[test]
    fn a_key_beside_the_one_held_is_refused() {
        let both = format!("{KEY_ONE}{KEY_TWO}");
        let result = check_holds_exactly(both.as_bytes(), &[fingerprint(ONE)]);
        assert!(matches!(result, Err(KeyNotHeld::OtherKeys { .. })));
    }

    #[test]
    fn a_held_key_the_file_lacks_is_refused() {
        let held = [fingerprint(ONE), fingerprint(TWO)];
        let result = check_holds_exactly(KEY_ONE.as_bytes(), &held);
        assert!(matches!(result, Err(KeyNotHeld::OtherKeys { .. })));
    }

    #[test]
    fn a_file_that_is_no_key_is_refused() {
        for file in [
            "",
            "\n\n",
            "<html><body>404 Not Found</body></html>\n",
            "-----BEGIN PGP PRIVATE KEY BLOCK-----\n\nxioG\n-----END PGP PRIVATE KEY BLOCK-----\n",
        ] {
            let result = primary_key_fingerprints(file.as_bytes());
            assert!(
                matches!(
                    result,
                    Err(KeyFileError::NoKey | KeyFileError::NotAKeyFile(_))
                ),
                "{file:?} gave {result:?}"
            );
        }
    }

    #[test]
    fn text_around_a_block_is_refused() {
        for file in [
            format!("{KEY_ONE}trailing\n"),
            format!("leading\n{KEY_ONE}"),
            KEY_ONE.replace(ARMOR_END, ""),
            // A second run of data after the checksum line.
            KEY_ONE.replace("=Bvgw\n", "=Bvgw\nmDMEaw93\n"),
            KEY_ONE.replace("mDMEaw93", "mDME*w93"),
        ] {
            let result = primary_key_fingerprints(file.as_bytes());
            assert!(
                matches!(result, Err(KeyFileError::NotAKeyFile(_))),
                "{file:?} gave {result:?}"
            );
        }
    }

    #[test]
    fn a_packet_a_public_key_file_has_no_use_for_is_refused() {
        // A secret key packet (type 5) in the OpenPGP format, then one in
        // the legacy format, then a compressed packet (type 8), which
        // could wrap a key.
        for (packet, type_id) in [
            (vec![0xC5, 0x01, 0x04], 5),
            (vec![0x94, 0x01, 0x04], 5),
            (vec![0xC8, 0x01, 0x00], 8),
        ] {
            let file = [packets(KEY_ONE), packet].concat();
            assert_eq!(read(&file), Err(KeyFileError::UnexpectedPacket { type_id }));
        }
    }

    #[test]
    fn a_packet_before_the_first_key_is_refused() {
        let user_id = vec![0xCD, 0x01, b'x'];
        let file = [user_id, packets(KEY_ONE)].concat();
        assert_eq!(
            read(&file),
            Err(KeyFileError::UnexpectedPacket { type_id: 13 })
        );
    }

    #[test]
    fn a_length_that_does_not_end_a_packet_is_refused() {
        // A partial body length, then the legacy indeterminate length.
        for packet in [vec![0xC6, 0xE0, 0x04], vec![0x9B, 0x04]] {
            assert_eq!(read(&packet), Err(KeyFileError::UnsupportedLength));
        }
    }

    #[test]
    fn a_packet_cut_short_is_refused() {
        let whole = packets(KEY_ONE);
        for end in [1, 2, whole.len() - 1] {
            assert_eq!(
                read(&whole[..end]),
                Err(KeyFileError::Truncated),
                "cut at {end}"
            );
        }
    }

    #[test]
    fn a_key_of_another_version_is_refused() {
        // A LibrePGP version 5 key packet's first octets.
        assert_eq!(
            read(&[0xC6, 0x02, 0x05, 0x00]),
            Err(KeyFileError::UnsupportedKeyVersion { version: 5 })
        );
    }

    /// The two packets a certificate may hold that every reader ignores
    /// (RFC 9580, section 10.1): a marker anywhere, padding after a key.
    #[test]
    fn a_marker_and_padding_are_read_past() {
        let marker = vec![0xCA, 0x03, b'P', b'G', b'P'];
        let padding = vec![0xD5, 0x02, 0x00, 0x00];
        let file = [marker, packets(KEY_ONE), padding.clone()].concat();
        assert_eq!(found(&armor(&file)), [ONE]);

        assert_eq!(
            read(&[padding, packets(KEY_ONE)].concat()),
            Err(KeyFileError::UnexpectedPacket { type_id: 21 })
        );
    }

    #[test]
    fn a_fingerprint_read_back_is_held_to_the_same_rule() {
        let read_back = |json: &str| serde_json::from_str::<Fingerprint>(json);
        assert_eq!(read_back(&format!("\"{ONE}\"")).unwrap().to_string(), ONE);
        assert!(read_back("\"801B456BC22609EA\"").is_err());
    }

    #[test]
    fn two_and_five_octet_lengths_find_the_packet_after_them() {
        // A user attribute of 300 octets, in each long form of the
        // OpenPGP format and of the legacy format, between two keys: the
        // second key is found only where the length was read right.
        let body = vec![0u8; 300];
        for header in [
            vec![0xD1, 0xC0, 0x6C],
            vec![0xD1, 0xFF, 0x00, 0x00, 0x01, 0x2C],
        ] {
            let file = [packets(KEY_ONE), header, body.clone(), packets(KEY_TWO)].concat();
            assert_eq!(found(&armor(&file)), [ONE, TWO]);
        }
        // The legacy format reaches no type over 15, so a signature's
        // type stands in, with a two-octet and a four-octet length.
        for header in [vec![0x89, 0x01, 0x2C], vec![0x8A, 0x00, 0x00, 0x01, 0x2C]] {
            let file = [packets(KEY_ONE), header, body.clone(), packets(KEY_TWO)].concat();
            assert_eq!(found(&armor(&file)), [ONE, TWO]);
        }
    }

    #[test]
    fn a_fingerprint_is_read_as_a_publisher_prints_it() {
        assert_eq!(
            fingerprint("9b27 2a17 fbab 8c33 6df4  192d 801b 456b c226 09ea").to_string(),
            ONE
        );
        assert_eq!(fingerprint(V6).to_string(), V6);
        for text in [
            "",
            "801B456BC22609EA",
            &ONE[1..],
            &format!("{}G", &ONE[1..]),
        ] {
            assert_eq!(Fingerprint::parse(text), None, "{text:?}");
        }
    }
}

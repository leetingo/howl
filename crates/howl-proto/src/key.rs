use std::fs;
use std::io::{self, Write};
use std::path::Path;

use data_encoding::{Encoding, HEXLOWER, HEXLOWER_PERMISSIVE};
use x25519_dalek::StaticSecret;

pub type PublicKey = [u8; 32];

/// A server is its static public key, as a user is theirs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ServerKey(pub PublicKey);

#[derive(Clone)]
pub struct Keypair {
    private: [u8; 32],
    public: PublicKey,
}

impl Keypair {
    pub fn generate() -> Self {
        let mut private = [0u8; 32];
        getrandom::fill(&mut private).expect("the system random source works");
        Self::from_private(private)
    }

    pub fn from_private(private: [u8; 32]) -> Self {
        let public = x25519_dalek::PublicKey::from(&StaticSecret::from(private)).to_bytes();
        Self { private, public }
    }

    pub fn public(&self) -> &PublicKey {
        &self.public
    }

    pub(crate) fn private(&self) -> &[u8; 32] {
        &self.private
    }
}

/// Reads the private key at `path`, or writes a new one there.
///
/// The new key is written to a temporary file and moved into place only where
/// no file is, so a reader never sees half a key, and when several processes
/// start at once they all end up with the first one's key.
pub fn load_or_create_keypair(path: &Path) -> io::Result<Keypair> {
    match read_keypair(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        read => return read,
    }
    let pair = Keypair::generate();
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
    let mut file = tempfile::NamedTempFile::new_in(dir.unwrap_or(Path::new(".")))?;
    file.write_all(&pair.private)?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(pair),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => read_keypair(path),
        Err(e) => Err(e.error),
    }
}

fn read_keypair(path: &Path) -> io::Result<Keypair> {
    let private: [u8; 32] = fs::read(path)?
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a key file holds 32 bytes"))?;
    Ok(Keypair::from_private(private))
}

pub fn hex(bytes: &[u8]) -> String {
    HEXLOWER.encode(bytes)
}

/// 64 hex digits, either case, and nothing else.
pub fn parse_key(text: &str) -> Option<PublicKey> {
    parse_hex(text)
}

/// Two hex digits per byte, either case, and nothing else.
pub(crate) fn parse_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    decode_exact(&HEXLOWER_PERMISSIVE, text)
}

/// Exactly `N` bytes in `encoding`, and nothing else. Hex here takes
/// either case, and base64url only its canonical form. Text of any other
/// length is refused before it is decoded, so a long one costs no memory.
pub(crate) fn decode_exact<const N: usize>(encoding: &Encoding, text: &str) -> Option<[u8; N]> {
    if text.len() != encoding.encode_len(N) {
        return None;
    }
    encoding.decode(text.as_bytes()).ok()?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        let key = *Keypair::generate().public();
        assert_eq!(parse_key(&hex(&key)), Some(key));
        assert_eq!(parse_key("00"), None);
        assert_eq!(parse_key(&"zz".repeat(32)), None);
        assert_eq!(parse_key(&hex(&key).to_uppercase()), Some(key));
        // A sign is no digit, though `from_str_radix` would take it.
        assert_eq!(parse_key(&"+a".repeat(32)), None);
        assert_eq!(parse_key(&"-0".repeat(32)), None);
    }

    /// Only text of the encoded length decodes, even in an encoding that
    /// would skip some characters.
    #[test]
    fn only_text_of_the_encoded_length_decodes() {
        let mut spaced = HEXLOWER.specification();
        spaced.ignore.push(' ');
        let spaced = spaced.encoding().unwrap();
        assert_eq!(decode_exact(&spaced, "0a"), Some([10]));
        assert_eq!(decode_exact::<1>(&spaced, "0 a"), None);
    }

    #[test]
    fn key_file_is_created_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id.key");
        let first = load_or_create_keypair(&path).unwrap();
        let again = load_or_create_keypair(&path).unwrap();
        assert_eq!(first.public(), again.public());
        fs::write(&path, [1u8; 31]).unwrap();
        assert!(load_or_create_keypair(&path).is_err());
    }

    #[test]
    fn concurrent_first_starts_agree_on_one_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id.key");
        let keys: Vec<PublicKey> = std::thread::scope(|s| {
            let runs: Vec<_> = (0..8)
                .map(|_| s.spawn(|| *load_or_create_keypair(&path).unwrap().public()))
                .collect();
            runs.into_iter().map(|r| r.join().unwrap()).collect()
        });
        assert!(keys.iter().all(|k| *k == keys[0]));
    }
}

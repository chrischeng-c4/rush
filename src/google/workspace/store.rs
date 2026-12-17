//! gws 0.22.5's encrypted files: a 12-byte nonce, then AES-256-GCM with the
//! tag. The key is 32 bytes in base64, in the keychain or `.encryption_key`.
//!
//! Unlike the original, nothing here destroys a login it cannot read: an
//! existing key is never replaced, only `auth login` makes a keychain item, and
//! reading removes the key file only when it repeats the keychain's key.
use super::encoding::{base64, base64_decode};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub(super) trait Keyring {
    /// `Ok(None)`: there is no item. `Err`: it cannot be read now.
    fn get(&self) -> Result<Option<Vec<u8>>, ()>;
    /// Make the item. `Err` if it exists or cannot be written.
    fn add(&self, value: &[u8]) -> Result<(), ()>;
}

const NO_KEYRING: &str = "OS keyring failed: the gws-cli item cannot be read or written. Set GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND=file to use file storage.";

#[derive(Debug, PartialEq)]
pub(super) enum Error {
    TooShort,
    Decrypt,
    /// The keychain could not be asked. The original may still be able to.
    Unavailable,
}

impl Error {
    pub fn message(&self) -> &'static str {
        match self {
            Error::TooShort => "Encrypted data too short",
            _ => "Decryption failed. Credentials may have been created on a different machine. Run `gws auth logout` and `gws auth login` to re-authenticate.",
        }
    }
}

pub(super) struct Store<'a> {
    pub dir: &'a Path,
    /// `None` for the file backend.
    pub keyring: Option<Box<dyn Keyring>>,
    /// Set once a key was resolved, when the original prints its notice.
    pub used: std::cell::Cell<bool>,
    /// The original's complaint about a key file others can read.
    pub exposed: std::cell::RefCell<String>,
    /// The key that first decrypted something, which is the credentials'.
    pub opened: std::cell::Cell<Option<Key>>,
}

pub(super) type Key = [u8; 32];

fn decode_key(text: &[u8]) -> Option<Key> {
    base64_decode(std::str::from_utf8(text).ok()?.trim())?
        .try_into()
        .ok()
}

impl Store<'_> {
    pub fn notice(&self) -> String {
        if !self.used.get() {
            return String::new();
        }
        let backend = if self.keyring.is_some() {
            "keyring"
        } else {
            "file"
        };
        format!(
            "Using keyring backend: {backend}\n{}",
            self.exposed.borrow()
        )
    }

    fn key_file(&self) -> PathBuf {
        self.dir.join(".encryption_key")
    }

    fn file_key(&self) -> Option<Key> {
        let path = self.key_file();
        let data = std::fs::read(&path).ok()?;
        let mode = std::fs::metadata(&path).ok()?.permissions().mode();
        if mode & 0o077 != 0 {
            let path = path.display();
            *self.exposed.borrow_mut() = format!(
                "Warning: encryption key file {path} has overly permissive mode {:04o}. Expected 0600. Run: chmod 600 {path}\n",
                mode & 0o777
            );
        }
        decode_key(&data)
    }

    fn keyring_key(&self) -> Result<Option<Key>, ()> {
        match &self.keyring {
            Some(ring) => Ok(ring.get()?.and_then(|v| decode_key(&v))),
            None => Ok(None),
        }
    }

    pub fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>, Error> {
        if data.len() < 12 {
            return Err(Error::TooShort);
        }
        let ring = self.keyring_key();
        if let Ok(Some(key)) = &ring {
            self.used.set(true);
            if let Some(plain) = open(key, data) {
                self.opened.set(self.opened.get().or(Some(*key)));
                // A different key in the file may be what opens another file.
                let copy = std::fs::read(self.key_file()).ok();
                if copy.and_then(|text| decode_key(&text)) == Some(*key) {
                    let _ = std::fs::remove_file(self.key_file());
                }
                return Ok(plain);
            }
        }
        let file = self.file_key();
        if let Some((key, plain)) = file.and_then(|key| Some((key, open(&key, data)?))) {
            self.opened.set(self.opened.get().or(Some(key)));
            self.used.set(true);
            return Ok(plain);
        }
        if ring.is_err() {
            return Err(Error::Unavailable);
        }
        self.used.set(true);
        Err(Error::Decrypt)
    }

    /// The key to encrypt with: the one the credentials open with, else an
    /// existing one. Only the file backend starts a new key: a keychain item
    /// made by Rush could lock the original out of it.
    fn key_for_writing(&self) -> Option<Key> {
        if let Some(key) = self.opened.get() {
            return Some(key);
        }
        if let Some(key) = self.keyring_key().ok()? {
            return Some(key);
        }
        if let Some(key) = self.file_key() {
            return Some(key);
        }
        // Something unreadable is in the way; do not replace it.
        if self.keyring.is_some() || self.key_file().symlink_metadata().is_ok() {
            return None;
        }
        let key = new_key()?;
        self.directory()?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.key_file())
            .ok()?;
        file.write_all(base64(&key).as_bytes()).ok()?;
        file.sync_all().ok()?;
        Some(key)
    }

    pub fn encrypt(&self, plain: &[u8]) -> Option<Vec<u8>> {
        let key = self.key_for_writing()?;
        self.seal(&key, plain)
    }

    fn seal(&self, key: &Key, plain: &[u8]) -> Option<Vec<u8>> {
        self.used.set(true);
        let mut nonce = [0; 12];
        SystemRandom::new().fill(&mut nonce).ok()?;
        let mut data = plain.to_vec();
        cipher(key)?
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut data)
            .ok()?;
        Some([&nonce[..], &data].concat())
    }

    /// Whether a login could be saved, asked before the user is sent to Google.
    pub fn login_possible(&self) -> Result<(), String> {
        match &self.keyring {
            Some(ring) => match ring.get() {
                Ok(Some(value)) if decode_key(&value).is_none() => Err(NO_KEYRING.into()),
                Ok(_) => Ok(()),
                Err(()) => Err(NO_KEYRING.into()),
            },
            None => Ok(()),
        }
    }

    /// The key a new login is encrypted with, as the original chooses it: the
    /// keychain item, else one made from the key file or from nothing.
    fn login_key(&self) -> Result<Key, String> {
        let Some(ring) = &self.keyring else {
            return self
                .key_for_writing()
                .ok_or_else(|| "key file exists but is corrupt".into());
        };
        self.login_possible()?;
        if let Ok(Some(key)) = self.keyring_key() {
            return Ok(key);
        }
        let key = self.file_key().or_else(new_key).ok_or(NO_KEYRING)?;
        match ring.add(base64(&key).as_bytes()) {
            Ok(()) => Ok(key),
            // Someone else made the item meanwhile.
            Err(()) => self
                .keyring_key()
                .ok()
                .flatten()
                .ok_or_else(|| NO_KEYRING.into()),
        }
    }

    /// Write `credentials.enc` for a completed login.
    pub fn save_login(&self, plain: &[u8]) -> Result<(), String> {
        let key = self.login_key()?;
        self.seal(&key, plain)
            .and_then(|data| self.write("credentials.enc", &data))
            .ok_or("the file cannot be written")?;
        // With the key in the keychain, a key file has nothing left to open.
        if self.keyring.is_some() {
            let _ = std::fs::remove_file(self.key_file());
        }
        Ok(())
    }

    fn directory(&self) -> Option<()> {
        std::fs::create_dir_all(self.dir).ok()?;
        std::fs::set_permissions(self.dir, std::fs::Permissions::from_mode(0o700)).ok()
    }

    /// Replace a file in the configuration directory with a 0600 one.
    pub fn write(&self, name: &str, data: &[u8]) -> Option<()> {
        self.directory()?;
        let mut suffix = [0; 6];
        SystemRandom::new().fill(&mut suffix).ok()?;
        let temp = self.dir.join(format!(
            "{name}.tmp.{}",
            base64(&suffix).replace(['+', '/'], "-")
        ));
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all()))
            .and_then(|()| std::fs::rename(&temp, self.dir.join(name)));
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        written.ok()
    }
}

fn new_key() -> Option<Key> {
    let mut key = [0; 32];
    SystemRandom::new().fill(&mut key).ok()?;
    Some(key)
}

fn cipher(key: &Key) -> Option<LessSafeKey> {
    UnboundKey::new(&AES_256_GCM, key)
        .ok()
        .map(LessSafeKey::new)
}

fn open(key: &Key, data: &[u8]) -> Option<Vec<u8>> {
    let nonce = data.get(..12)?.try_into().ok()?;
    let mut body = data[12..].to_vec();
    let plain = cipher(key)?
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut body)
        .ok()?
        .len();
    body.truncate(plain);
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone)]
    struct Fake(Rc<RefCell<Result<Option<Vec<u8>>, ()>>>);

    impl Keyring for Fake {
        fn get(&self) -> Result<Option<Vec<u8>>, ()> {
            self.0.borrow().clone()
        }

        fn add(&self, value: &[u8]) -> Result<(), ()> {
            let mut item = self.0.borrow_mut();
            match *item {
                Ok(None) => {
                    *item = Ok(Some(value.to_vec()));
                    Ok(())
                }
                _ => Err(()),
            }
        }
    }

    fn store<'a>(dir: &'a Path, ring: Option<&Fake>) -> Store<'a> {
        Store {
            dir,
            keyring: ring.map(|r| Box::new(r.clone()) as Box<dyn Keyring>),
            used: Default::default(),
            exposed: Default::default(),
            opened: Default::default(),
        }
    }

    #[test]
    fn keys_are_created_once_and_never_replaced_or_lost() {
        let dir = std::env::temp_dir().join(format!("rush-gws38-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key_file = dir.join(".encryption_key");
        let ring = Fake(Rc::new(RefCell::new(Ok(None))));

        // Reading creates nothing, in either backend.
        for backend in [None, Some(&ring)] {
            let s = store(&dir, backend);
            assert_eq!(s.decrypt(&[0; 40]), Err(Error::Decrypt));
            assert_eq!(s.decrypt(b"short"), Err(Error::TooShort));
        }
        assert!(!dir.exists() && ring.get() == Ok(None));
        assert_eq!(store(&dir, None).notice(), "");

        // A keyring item made by Rush could lock the original out of it, so a
        // token cache alone never creates one.
        assert_eq!(store(&dir, Some(&ring)).encrypt(b"x"), None);
        assert!(!dir.exists() && ring.get() == Ok(None));

        // An existing keyring key is used.
        *ring.0.borrow_mut() = Ok(Some(base64(&[5; 32]).into_bytes()));
        let s = store(&dir, Some(&ring));
        let data = s.encrypt(b"secret").unwrap();
        assert!(!key_file.exists());
        assert_eq!(s.decrypt(&data).unwrap(), b"secret");
        assert_eq!(s.notice(), "Using keyring backend: keyring\n");

        // A key file that works is kept while the keyring has no item, and
        // while the keyring's key does not fit.
        let file = store(&dir, None);
        let other = file.encrypt(b"from the file").unwrap();
        assert_eq!(
            std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(file.notice(), "Using keyring backend: file\n");
        assert_eq!(s.decrypt(&other).unwrap(), b"from the file");
        assert!(key_file.exists());
        let empty = Fake(Rc::new(RefCell::new(Ok(None))));
        assert_eq!(
            store(&dir, Some(&empty)).decrypt(&other).unwrap(),
            b"from the file"
        );
        store(&dir, Some(&empty)).encrypt(b"x").unwrap();
        assert!(empty.get() == Ok(None) && key_file.exists());

        // A locked keyring is not a wrong key.
        let locked = Fake(Rc::new(RefCell::new(Err(()))));
        assert_eq!(
            store(&dir, Some(&locked)).decrypt(&data),
            Err(Error::Unavailable)
        );
        assert_eq!(store(&dir, Some(&locked)).encrypt(b"x"), None);
        assert_eq!(
            store(&dir, Some(&locked)).decrypt(&other).unwrap(),
            b"from the file"
        );

        // A different key file may be the only way into the credentials: it
        // stays, and what is written next uses the key that opened them.
        let s = store(&dir, Some(&ring));
        assert_eq!(s.decrypt(&other).unwrap(), b"from the file");
        let cache = s.encrypt(b"cache").unwrap();
        assert_eq!(s.decrypt(&cache).unwrap(), b"cache");
        assert_eq!(file.decrypt(&cache).unwrap(), b"cache");
        assert_eq!(store(&dir, Some(&ring)).decrypt(&data).unwrap(), b"secret");
        assert!(key_file.exists());

        // Only a redundant copy of the keyring's key is removed.
        std::fs::write(&key_file, base64(&[5; 32])).unwrap();
        assert_eq!(store(&dir, Some(&ring)).decrypt(&data).unwrap(), b"secret");
        assert!(!key_file.exists());

        std::fs::write(&key_file, "not a key").unwrap();
        assert_eq!(store(&dir, None).encrypt(b"x"), None);
        assert_eq!(std::fs::read_to_string(&key_file).unwrap(), "not a key");

        file.write("token_cache.json", b"one").unwrap();
        file.write("token_cache.json", b"two").unwrap();
        assert_eq!(std::fs::read(dir.join("token_cache.json")).unwrap(), b"two");
        assert_eq!(file.write("missing/name", b"x"), None);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_login_makes_the_keyring_item_the_original_reads() {
        let dir = std::env::temp_dir().join(format!("rush-gws39-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key_file = dir.join(".encryption_key");
        let item = |ring: &Fake| ring.get().unwrap().map(|v| decode_key(&v).unwrap());

        // An empty keyring and no key file: a new key becomes the item.
        let ring = Fake(Rc::new(RefCell::new(Ok(None))));
        let s = store(&dir, Some(&ring));
        s.save_login(b"login").unwrap();
        assert!(item(&ring).is_some() && !key_file.exists());
        let data = std::fs::read(dir.join("credentials.enc")).unwrap();
        assert_eq!(s.decrypt(&data).unwrap(), b"login");

        // An existing item is used and left as it is.
        let before = item(&ring);
        store(&dir, Some(&ring)).save_login(b"again").unwrap();
        assert_eq!(item(&ring), before);

        // A key file alone moves into the keyring and goes.
        std::fs::write(&key_file, base64(&[3; 32])).unwrap();
        let ring = Fake(Rc::new(RefCell::new(Ok(None))));
        store(&dir, Some(&ring)).save_login(b"moved").unwrap();
        assert_eq!(item(&ring), Some([3; 32]));
        assert!(!key_file.exists());

        // A locked keyring or an item that is no key stops the login, and
        // nothing is replaced.
        std::fs::write(&key_file, base64(&[4; 32])).unwrap();
        let saved = std::fs::read(dir.join("credentials.enc")).unwrap();
        for state in [Err(()), Ok(Some(b"junk".to_vec()))] {
            let ring = Fake(Rc::new(RefCell::new(state.clone())));
            assert!(store(&dir, Some(&ring)).save_login(b"x").is_err());
            assert!(*ring.0.borrow() == state);
        }
        assert!(key_file.exists());
        assert_eq!(std::fs::read(dir.join("credentials.enc")).unwrap(), saved);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

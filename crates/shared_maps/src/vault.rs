//! One atomically replaced file per map. Keep the outbox, its speculative
//! MLS state and the last acknowledged document in the same transaction.
//! The local wrapping key is derived from the existing installation file.
//! This protects isolated copies of a map file, not a full device backup.
use crate::{valid_hex, wire::random};
use anyhow::{Context, Result, ensure};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use hkdf::Hkdf;
use serde::{Serialize, de::DeserializeOwned};
use sha2::Sha256;
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const FORMAT: &[u8] = b"cardinal.place/maps/local/v1";
// Distinct from any valid (hex) map ID, both on disk and in authenticated data.
const PROFILE: &str = "profile";

pub struct Vault {
    path: PathBuf,
    cipher: XChaCha20Poly1305,
    // Only keep IDs here. Decrypted documents stay local to an operation.
    changed: BTreeSet<String>,
    deleted: BTreeSet<String>,
}

impl Vault {
    pub fn open(path: &Path, seed: &[u8; 64]) -> Result<Self> {
        fs::create_dir_all(path)?;
        let mut key = Zeroizing::new([0u8; 32]);
        Hkdf::<Sha256>::new(None, seed)
            .expand(FORMAT, key.as_mut())
            .map_err(|_| anyhow::anyhow!("map store key unavailable"))?;
        Ok(Self {
            path: path.into(),
            cipher: XChaCha20Poly1305::new((&*key).into()),
            changed: BTreeSet::new(),
            deleted: BTreeSet::new(),
        })
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        ensure!(valid_hex(id, 32));
        Ok(self.path.join(format!("{id}.map")))
    }

    pub fn ids(&self) -> Result<Vec<String>> {
        let mut ids = vec![];
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            let file = entry.file_name();
            if let Some(id) = file.to_str().and_then(|s| s.strip_suffix(".map"))
                && valid_hex(id, 32)
                && entry.file_type()?.is_file()
            {
                ids.push(id.to_string());
            }
        }
        ids.sort();
        Ok(ids)
    }

    pub fn read<T: DeserializeOwned>(&self, id: &str) -> Result<T> {
        self.open_file(id, &self.path(id)?)
    }

    pub fn profile(&self) -> Result<(String, bool)> {
        let path = self.path.join(PROFILE);
        if !path.try_exists()? {
            return Ok(Default::default());
        }
        self.open_file(PROFILE, &path)
    }

    pub fn save_profile(&self, name: &str, accepted: bool) -> Result<()> {
        self.seal_file(PROFILE, &self.path.join(PROFILE), &(name, accepted))
    }

    fn open_file<T: DeserializeOwned>(&self, id: &str, path: &Path) -> Result<T> {
        let bytes = fs::read(path)?;
        let (nonce, msg) = bytes
            .split_at_checked(24)
            .context("incomplete shared map")?;
        let plain = Zeroizing::new(
            self.cipher
                .decrypt(
                    XNonce::try_from(nonce).unwrap().as_ref(),
                    Payload {
                        msg,
                        aad: id.as_bytes(),
                    },
                )
                .map_err(|_| anyhow::anyhow!("cannot unlock shared map"))?,
        );
        let ((version, value), rest): ((u8, T), _) = postcard::take_from_bytes(&plain)?;
        ensure!(version == 1 && rest.is_empty());
        Ok(value)
    }

    pub fn write<T: Serialize>(&mut self, id: &str, value: &T) -> Result<()> {
        self.seal_file(id, &self.path(id)?, value)?;
        self.deleted.remove(id);
        self.changed.insert(id.to_owned());
        Ok(())
    }

    fn seal_file<T: Serialize>(&self, id: &str, path: &Path, value: &T) -> Result<()> {
        let nonce: XNonce = random::<24>()?.into();
        let bytes = Zeroizing::new(postcard::to_allocvec(&(1u8, value))?);
        let sealed = self
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: &bytes,
                    aad: id.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("cannot save shared map"))?;
        let temp = path.with_extension("part");
        let mut options = fs::OpenOptions::new();
        options.write(true).truncate(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(&nonce)?;
        file.write_all(&sealed)?;
        file.sync_all()?;
        drop(file);
        fs::rename(temp, path)?;
        self.sync_dir()
    }

    fn sync_dir(&self) -> Result<()> {
        #[cfg(unix)]
        fs::File::open(&self.path)?.sync_all()?;
        Ok(())
    }

    /// The app records its last approved delivery URL next to the map.
    pub fn clear_delivery(&self, id: &str) -> Result<()> {
        ensure!(valid_hex(id, 32));
        match fs::remove_file(self.path.join(format!("{id}.delivery"))) {
            Ok(()) => self.sync_dir(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn forget(&mut self, id: &str) -> Result<()> {
        fs::remove_file(self.path(id)?)?;
        self.changed.remove(id);
        self.deleted.insert(id.to_owned());
        self.sync_dir()
    }

    pub fn take_changes(&mut self, all: bool) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
        if all {
            self.changed.extend(self.ids()?);
        }
        Ok((
            std::mem::take(&mut self.changed),
            std::mem::take(&mut self.deleted),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_is_separate_from_maps_and_bound_to_this_installation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Vault::open(dir.path(), &[1; 64])?;
        assert_eq!(store.profile()?, (String::new(), false));
        store.save_profile("🐢 Gentle Turtle", true)?;
        assert!(store.ids()?.is_empty());
        assert!(store.take_changes(true)?.0.is_empty());
        let reopened = Vault::open(dir.path(), &[1; 64])?;
        assert_eq!(reopened.profile()?, ("🐢 Gentle Turtle".into(), true));
        let path = dir.path().join(PROFILE);
        assert!(!fs::read(&path)?.windows(6).any(|x| x == b"Gentle"));
        assert!(Vault::open(dir.path(), &[2; 64])?.profile().is_err());
        let id = "a".repeat(32);
        fs::copy(path, store.path(&id)?)?;
        assert!(store.read::<(String, bool)>(&id).is_err());
        Ok(())
    }

    #[test]
    fn only_this_installation_can_open_the_correct_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = "a".repeat(32);
        let other = "b".repeat(32);
        let mut store = Vault::open(dir.path(), &[1; 64])?;
        store.write(&file, &"coffee shop")?;
        assert_eq!(store.read::<String>(&file)?, "coffee shop");
        assert!(
            !fs::read(store.path(&file)?)?
                .windows(11)
                .any(|x| x == b"coffee shop")
        );
        assert!(
            Vault::open(dir.path(), &[2; 64])?
                .read::<String>(&file)
                .is_err()
        );
        fs::copy(store.path(&file)?, store.path(&other)?)?;
        assert!(store.read::<String>(&other).is_err());
        Ok(())
    }
}

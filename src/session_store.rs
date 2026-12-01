#![forbid(unsafe_code)]

#[cfg(windows)]
pub struct Store(std::path::PathBuf);
#[cfg(not(windows))]
pub struct Store(keyring::Entry);

impl Store {
    pub fn new(endpoint: &str) -> Result<Self, ()> {
        #[cfg(windows)]
        {
            use sha2::Digest;
            let dirs = directories::ProjectDirs::from_path("MSRP-Launcher".into()).ok_or(())?;
            let id = hex::encode(sha2::Sha256::digest(endpoint.as_bytes()));
            Ok(Self(dirs.config_dir().join(format!("sessions-{id}.dpapi"))))
        }
        #[cfg(not(windows))]
        {
            Ok(Self(
                keyring::Entry::new("MSRP-Launcher", &format!("sessions:{endpoint}"))
                    .map_err(|_| ())?,
            ))
        }
    }

    pub fn read(&self) -> Result<Option<zeroize::Zeroizing<String>>, ()> {
        #[cfg(windows)]
        {
            let bytes = match std::fs::read(&self.0) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err(()),
            };
            let plain = zeroize::Zeroizing::new(
                windows_dpapi::decrypt_data(&bytes, windows_dpapi::Scope::User, None)
                    .map_err(|_| ())?,
            );
            let text = std::str::from_utf8(&plain).map_err(|_| ())?;
            Ok(Some(zeroize::Zeroizing::new(text.to_owned())))
        }
        #[cfg(not(windows))]
        {
            match self.0.get_password() {
                Ok(value) => Ok(Some(zeroize::Zeroizing::new(value))),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(_) => Err(()),
            }
        }
    }

    pub fn write(&self, value: &str) -> Result<(), ()> {
        #[cfg(windows)]
        {
            use std::io::Write;
            let encrypted =
                windows_dpapi::encrypt_data(value.as_bytes(), windows_dpapi::Scope::User, None)
                    .map_err(|_| ())?;
            std::fs::create_dir_all(self.0.parent().ok_or(())?).map_err(|_| ())?;
            atomicwrites::AtomicFile::new(&self.0, atomicwrites::AllowOverwrite)
                .write(|file| file.write_all(&encrypted))
                .map_err(|_| ())?;
        }
        #[cfg(not(windows))]
        self.0.set_password(value).map_err(|_| ())?;
        let check = self.read()?.ok_or(())?;
        if check.as_str() != value {
            return Err(());
        }
        Ok(())
    }
}

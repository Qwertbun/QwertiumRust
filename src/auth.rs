#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Credentials {
    pub login: String,
    pub password: String,
    #[serde(default)]
    pub last_used: Option<i64>,
}

impl Credentials {
    pub fn new(login: &str, password: String) -> Option<Self> {
        let login = login.trim();
        let forbidden = [
            "Steve",
            "steve",
            "Alex",
            "alex",
            "Notch",
            "notch",
            "Herobrine",
            "herobrine",
            "admin",
            "Admin",
            "owner",
            "Owner",
        ];
        if !(3..=16).contains(&login.len())
            || !login
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || forbidden.contains(&login)
            || password.is_empty()
        {
            let _ = Zeroizing::new(password);
            return None;
        }
        let login = login
            .split('_')
            .map(|part| {
                let mut part = part.to_ascii_lowercase();
                if let Some(first) = part.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                part
            })
            .collect::<Vec<_>>()
            .join("_");
        Some(Self {
            login: login.strip_prefix('_').unwrap_or(&login).to_owned(),
            password,
            last_used: None,
        })
    }
}

#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub username: String,
    #[serde(rename = "userUUID")]
    pub user_uuid: String,
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub skin_url: Option<String>,
    #[serde(default, rename = "isAlex")]
    pub slim: bool,
}

impl Session {
    pub fn valid(&self) -> bool {
        !self.username.trim().is_empty()
            && !self.user_uuid.trim().is_empty()
            && !self.access_token.trim().is_empty()
    }
}

pub struct SavedLogins {
    entry: keyring::Entry,
    pub logins: Vec<Credentials>,
}

impl SavedLogins {
    pub fn load(endpoint: &str) -> Result<Self, ()> {
        let entry =
            keyring::Entry::new("QwertiumRust", &format!("sessions:{endpoint}")).map_err(|_| ())?;
        let logins: Vec<Credentials> = match entry.get_password() {
            Ok(value) => serde_json::from_str(&Zeroizing::new(value)).map_err(|_| ())?,
            Err(keyring::Error::NoEntry) => Vec::new(),
            Err(_) => return Err(()),
        };
        if logins.len() > 4 {
            return Err(());
        }
        Ok(Self { entry, logins })
    }

    pub fn remember(&mut self, credentials: &Credentials) -> Result<(), ()> {
        let mut logins = self.logins.clone();
        logins.retain(|c| !c.login.eq_ignore_ascii_case(&credentials.login));
        if logins.len() >= 4 {
            return Err(());
        }
        let mut credentials = credentials.clone();
        credentials.last_used = Some(time::OffsetDateTime::now_utc().unix_timestamp());
        logins.insert(0, credentials);
        self.write(logins)
    }

    pub fn touch(&mut self, login: &str) -> Result<(), ()> {
        let mut logins = self.logins.clone();
        if let Some(saved) = logins
            .iter_mut()
            .find(|c| c.login.eq_ignore_ascii_case(login))
        {
            saved.last_used = Some(time::OffsetDateTime::now_utc().unix_timestamp());
            self.write(logins)?;
        }
        Ok(())
    }

    pub fn forget(&mut self, index: usize) -> Result<(), ()> {
        if index >= self.logins.len() {
            return Err(());
        }
        let mut logins = self.logins.clone();
        logins.remove(index);
        self.write(logins)
    }

    fn write(&mut self, logins: Vec<Credentials>) -> Result<(), ()> {
        if logins.is_empty() {
            match self.entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => {}
                Err(_) => return Err(()),
            }
        } else {
            let value = Zeroizing::new(serde_json::to_string(&logins).map_err(|_| ())?);
            self.entry.set_password(&value).map_err(|_| ())?;
        }
        self.logins = logins;
        Ok(())
    }
}

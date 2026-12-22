//! Secrets read once at start-up, before the sandbox is applied. After this,
//! the files they came from need not remain readable.

use crate::config::Config;
use crate::jobs::Command;
use crate::oauth::Consumer;
use anyhow::{Context, Result};
use axum_extra::extract::cookie::Key;
use secrecy::{ExposeSecret, SecretString};
use std::path::Path;
use wikimisc::toolforge::Credentials;

/// Passwords and keys loaded from files or config.
pub struct Secrets {
    /// The database credentials, shared by every pool.
    pub database: Credentials,
    pub cookie_key: Key,
    pub tool_db_url: Option<SecretString>,
    pub oauth: Option<Consumer>,
    /// The Wikispecies bot's login, only for a real `specieswiki` run.
    pub bot: Option<BotLogin>,
}

impl Secrets {
    /// Reads the database credentials, cookie key, OAuth consumer and, for
    /// `specieswiki` without `--dry-run`, the bot login. A missing OAuth file
    /// only disables editing, as before.
    pub fn load(config: &Config, command: Option<&Command>) -> Result<Self> {
        let database = Credentials::from_my_cnf(&config.replica_credentials).with_context(|| {
            format!("cannot read the database credentials from {}", config.replica_credentials.display())
        })?;
        let cookie_key = match config.cookie_key.as_ref().map(ExposeSecret::expose_secret) {
            Some(hex) => Key::try_from(decode_hex(hex)?.as_slice()).context("cookie_key must be 64 bytes")?,
            None => {
                tracing::warn!("no cookie_key configured: logins last until the next restart");
                Key::generate()
            }
        };
        let oauth = match Consumer::from_ini(&config.oauth) {
            Ok(consumer) => Some(consumer),
            Err(e) => {
                tracing::warn!("OAuth unavailable: {e:#}");
                None
            }
        };
        let bot = match command {
            Some(Command::Specieswiki { dry_run: false, .. }) => Some(BotLogin::from_file(&config.bot_credentials)?),
            _ => None,
        };
        Ok(Self { database, cookie_key, tool_db_url: config.tool_db_url.clone(), oauth, bot })
    }
}

/// The Wikispecies bot's Wikidata login.
pub struct BotLogin {
    user: String,
    password: SecretString,
}

impl BotLogin {
    /// Reads `user` and (bot) `password` from `key=value` lines (`user` or
    /// `username`, `pass` or `password`, any case), ignoring stray direction marks.
    pub fn from_file(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        Self::parse(&text).context("no user and password in the credentials")
    }

    pub fn parse(text: &str) -> Option<Self> {
        let (mut user, mut password) = (None, None);
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{200e}' | '\u{200f}' | '"'));
            match key.trim().to_lowercase().as_str() {
                "user" | "username" => user = Some(value.to_string()),
                "pass" | "password" => password = Some(SecretString::from(value.to_string())),
                _ => {}
            }
        }
        Some(Self {
            user: user.filter(|u| !u.is_empty())?,
            password: password.filter(|p| !p.expose_secret().is_empty())?,
        })
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    pub fn password(&self) -> &str {
        self.password.expose_secret()
    }
}

impl std::fmt::Debug for BotLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotLogin").field("user", &"<redacted>").field("password", &"<redacted>").finish()
    }
}

fn decode_hex(hex: &str) -> Result<Vec<u8>> {
    let hex = hex.trim();
    (0..hex.len())
        .step_by(2)
        .map(|i| hex.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok()).context("cookie_key is not hex"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replicas::Replicas;
    use crate::tool_db::ToolDb;
    use secrecy::ExposeSecret;
    use wikimisc::toolforge::db::Cluster;

    #[test]
    fn cookie_keys_are_hex() {
        assert_eq!(decode_hex(&"ab".repeat(64)).unwrap(), vec![0xab; 64]);
        assert_eq!(decode_hex(" 00FF ").unwrap(), [0x00, 0xff]);
        assert!(decode_hex("").unwrap().is_empty());
        assert!(decode_hex("abc").is_err(), "odd length");
        assert!(decode_hex("zz").is_err(), "not hex");
    }

    #[test]
    fn bot_credentials() {
        let text = "[bot]\nUser=Bot@species\u{200e}\npassword = secret \n";
        let login = BotLogin::parse(text).unwrap();
        assert_eq!((login.user(), login.password()), ("Bot@species", "secret"));
        assert!(BotLogin::parse("user=x\n").is_none());
        assert_eq!(format!("{login:?}"), "BotLogin { user: \"<redacted>\", password: \"<redacted>\" }");
    }

    #[test]
    fn loads_everything_once_and_pools_build_without_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("replica.my.cnf"), "[client]\nuser='u12345'\npassword='s3cret'\n").unwrap();
        std::fs::write(
            root.join("oauth.ini"),
            "consumerKey=key\nconsumerSecret=secret\nagent=Agent/1.0 ground@example.org\n",
        )
        .unwrap();
        std::fs::write(root.join("reinheitsgebot.conf"), "user=Bot@species\npassword=bot-secret\n").unwrap();
        let config_path = root.join("config.json");
        std::fs::write(
            &config_path,
            r#"{
                "public_html": ".",
                "data_dir": ".",
                "cookie_key": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "tool_db_url": "mysql://dev@localhost/db"
            }"#,
        )
        .unwrap();
        let config = Config::load(&config_path).unwrap();
        let command = Command::Specieswiki { dry_run: false, titles: vec![] };
        let secrets = Secrets::load(&config, Some(&command)).unwrap();
        assert_eq!(secrets.database.user(), "u12345");
        assert_eq!(secrets.oauth.as_ref().unwrap().key(), "key");
        assert_eq!(secrets.tool_db_url.as_ref().unwrap().expose_secret(), "mysql://dev@localhost/db");
        let bot = secrets.bot.as_ref().unwrap();
        assert_eq!((bot.user(), bot.password()), ("Bot@species", "bot-secret"));
        assert!(Secrets::load(&config, Some(&Command::PasleimUpdate { dry_run: false })).unwrap().bot.is_none());
        assert!(
            Secrets::load(&config, Some(&Command::Specieswiki { dry_run: true, titles: vec![] }))
                .unwrap()
                .bot
                .is_none()
        );

        for file in ["replica.my.cnf", "oauth.ini", "reinheitsgebot.conf"] {
            std::fs::remove_file(root.join(file)).unwrap();
        }
        // Pools built from the loaded secrets touch neither the files nor the environment.
        Replicas::builder(Cluster::Analytics).credentials(secrets.database.clone()).build().unwrap();
        ToolDb::new(None, None, secrets.database.clone()).unwrap();
        ToolDb::new(Some("mysql://dev@localhost/db"), None, secrets.database.clone()).unwrap();
    }

    #[test]
    fn missing_credentials_are_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.json");
        std::fs::write(&config_path, r#"{"public_html": ".", "data_dir": "."}"#).unwrap();
        let config = Config::load(&config_path).unwrap();
        assert!(Secrets::load(&config, None).is_err());
    }
}

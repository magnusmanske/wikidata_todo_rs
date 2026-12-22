//! What every request handler can use. Shared via `Arc`.

use crate::config::Config;
use crate::oauth::OAuth;
use crate::replicas::Replicas;
use crate::secrets::{BotLogin, Secrets};
use crate::sparql::Sparql;
use crate::tool_db::ToolDb;
use anyhow::Result;
use axum::http::HeaderMap;
use axum_extra::extract::PrivateCookieJar;
use axum_extra::extract::cookie::Key;
use secrecy::ExposeSecret;
use wikimisc::toolforge::db::Cluster;

/// Sent with every outbound request, per the Wikimedia User-Agent policy.
pub const USER_AGENT: &str =
    wikimisc::user_agent!(name = "wikidata-todo", description = "https://wikidata-todo.toolforge.org/");

#[derive(Debug)]
pub struct AppState {
    pub config: Config,
    pub http: reqwest::Client,
    pub sparql: Sparql,
    pub replicas: Replicas,
    pub tool_db: ToolDb,
    pub cookie_key: Key,
    pub oauth: Option<OAuth>,
    /// The Wikispecies bot's login, only for a real `specieswiki` run.
    pub bot: Option<BotLogin>,
}

impl AppState {
    pub fn new(config: Config, secrets: Secrets) -> Result<Self> {
        let http = wikimisc::http::client(USER_AGENT)?;
        let Secrets { database, cookie_key, tool_db_url, oauth, bot } = secrets;
        let oauth = oauth.map(|consumer| OAuth::new(consumer, http.clone()));
        let replicas = Replicas::builder(Cluster::Analytics).credentials(database.clone()).build()?;
        let tool_db_url = tool_db_url.as_ref().map(ExposeSecret::expose_secret);
        let tool_db = ToolDb::new(tool_db_url, config.tool_db_owner.as_deref(), database)?;
        Ok(Self { sparql: Sparql::new(http.clone())?, replicas, tool_db, cookie_key, oauth, bot, http, config })
    }

    /// The request's encrypted cookies.
    pub fn cookies(&self, headers: &HeaderMap) -> PrivateCookieJar {
        PrivateCookieJar::from_headers(headers, self.cookie_key.clone())
    }
}

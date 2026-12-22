//! The Wikidata Query Service.
//!
//! Users write their queries for WDQS as it is (Blazegraph), so that is where
//! queries go. The tools' own queries avoid what its successor (QLever) lacks,
//! such as `SERVICE wikibase:label`: labels come from the term store instead
//! (see [`crate::terms`]).

use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::time::Duration;
use wikimisc::sparql_client::SparqlClient;
use wikimisc::sparql_endpoint::SparqlEndpoint;
use wikimisc::sparql_retry::RetryPolicy;

/// WDQS stops a query after 60 seconds; this leaves time for the answer.
const TIMEOUT: Duration = Duration::from_secs(90);
/// JSON results larger than this are refused: parsed, they take several
/// times their size in memory, and the service has 512 MiB.
const MAX_JSON_BYTES: usize = 32 * 1024 * 1024;
/// CSV results go to a temporary file and are read row by row.
const MAX_CSV_BYTES: usize = 2 * 1024 * 1024 * 1024;
/// QLever's public endpoint sees many tools through this tool's egress IP. When
/// all its query threads are busy, it rejects a query at once (HTTP 429)
/// instead of queueing it. Its shared query-time budget can also run out, and
/// it then says how long to wait (about nine minutes in one case). The daily
/// jobs can wait, so retry: honor a requested wait of up to ten minutes, and
/// otherwise back off from one second, doubling each time.
const QLEVER_RETRIES: u32 = 10;
const QLEVER_MAX_WAIT: Duration = Duration::from_secs(10 * 60);
/// QLever's web interface predeclares the Wikidata prefixes; its API does not,
/// and rejects a query that uses them without declaring them.
const QLEVER_PREFIXES: &str = "PREFIX wd: <http://www.wikidata.org/entity/>\n\
PREFIX wdt: <http://www.wikidata.org/prop/direct/>\n\
PREFIX wikibase: <http://wikiba.se/ontology#>\n";

#[derive(Debug, Clone)]
pub struct Sparql {
    /// For JSON results, which are parsed in memory.
    client: SparqlClient,
    /// For CSV results, which are buffered on disk.
    bulk: SparqlClient,
    /// For heavy queries of the jobs, which WDQS cannot finish in time.
    qlever: SparqlClient,
}

impl Sparql {
    pub fn new(http: reqwest::Client) -> Result<Self> {
        // The shared client's timeout is too short for slow queries.
        let http =
            reqwest::Client::builder().user_agent(crate::state::USER_AGENT).timeout(TIMEOUT).build().unwrap_or(http);
        let wdqs = SparqlClient::with_client(SparqlEndpoint::wdqs(), http.clone()).with_retries(2);
        let client = wdqs.clone().with_max_response_bytes(MAX_JSON_BYTES);
        let bulk = wdqs.with_max_response_bytes(MAX_CSV_BYTES);
        let qlever = SparqlClient::with_client(SparqlEndpoint::qlever_wikidata(), http)
            .with_retry_policy(qlever_retry_policy())
            .with_max_response_bytes(MAX_CSV_BYTES);
        Ok(Self { client, bulk, qlever })
    }

    /// The query's result, as WDQS's JSON.
    pub async fn json(&self, query: &str) -> Result<Value> {
        self.client.query_json(&tagged(query)).await.context("SPARQL query failed")
    }

    /// The result as CSV, buffered in a temporary file: for large results.
    pub async fn csv(&self, query: &str) -> Result<csv::Reader<File>> {
        self.bulk.query_csv(&tagged(query)).await.context("SPARQL query failed")
    }

    /// Runs `f` over a CSV result's reader on Tokio's blocking pool, so that
    /// reading the temporary file does not occupy an async worker.
    pub async fn csv_blocking<T, E, F>(&self, reader: csv::Reader<File>, f: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<anyhow::Error> + Send + 'static,
        F: FnOnce(csv::Reader<File>) -> Result<T, E> + Send + 'static,
    {
        match tokio::task::spawn_blocking(move || f(reader)).await {
            Ok(result) => result,
            Err(error) => Err(E::from(anyhow::Error::new(error).context("cannot read the SPARQL result"))),
        }
    }

    /// As [`Self::csv`], but if WDQS fails (mostly: times out), from QLever,
    /// whose data may be a little older. For jobs; the query must suit both.
    pub async fn heavy_csv(&self, query: &str) -> Result<csv::Reader<File>> {
        match self.bulk.query_csv(&tagged(query)).await {
            Ok(reader) => Ok(reader),
            Err(e) => {
                tracing::info!("WDQS failed ({e}), trying QLever");
                self.qlever_csv(query).await.context("SPARQL query failed on WDQS and QLever")
            }
        }
    }

    /// From QLever only: for job queries that WDQS cannot finish in time, where
    /// data a little older is no problem.
    pub async fn qlever_csv(&self, query: &str) -> Result<csv::Reader<File>> {
        let query = format!("{QLEVER_PREFIXES}{query}");
        self.qlever.query_csv(&query).await.context("SPARQL query failed on QLever")
    }

    /// The first `limit` entity IDs (`Q42`, `P31`, `L1`, …) in variable
    /// `var` of the result, or in its first variable; each once, in result
    /// order. Read row by row, so that a huge result costs no memory.
    pub async fn entities(&self, query: &str, var: Option<&str>, limit: usize) -> Result<Entities> {
        let reader = self.csv(query).await?;
        let var = var.map(str::to_string);
        self.csv_blocking(reader, move |csv| entities_from_csv(csv, var.as_deref(), limit)).await
    }
}

/// Retries a QLever query after a busy or exhausted budget; see
/// [`QLEVER_RETRIES`].
fn qlever_retry_policy() -> RetryPolicy {
    RetryPolicy::new(QLEVER_RETRIES)
        .with_max_wait(QLEVER_MAX_WAIT)
        .on_retry(|retry| tracing::info!("QLever failed ({}), retrying in {:?}", retry.error, retry.wait))
}

/// See [`Sparql::entities`].
fn entities_from_csv<R: std::io::Read>(mut csv: csv::Reader<R>, var: Option<&str>, limit: usize) -> Result<Entities> {
    let headers = csv.headers()?.clone();
    let column = match var {
        Some(var) => headers.iter().position(|h| h == var).context("no such variable in the result")?,
        None => 0,
    };
    let mut found = Entities { var: headers.get(column).unwrap_or_default().to_string(), ..Default::default() };
    let mut seen = HashSet::new();
    for record in csv.records() {
        let Some(id) = record?.get(column).and_then(entity_id).map(str::to_string) else { continue };
        found.total += 1;
        if found.ids.len() < limit && seen.insert(id.clone()) {
            found.ids.push(id);
        }
    }
    Ok(found)
}

/// See [`Sparql::entities`].
#[derive(Debug, Default)]
pub struct Entities {
    /// The variable they are from.
    pub var: String,
    pub ids: Vec<String>,
    /// Rows with an entity, including those beyond the limit.
    pub total: usize,
}

/// Lets the query service see where queries come from.
fn tagged(query: &str) -> String {
    format!("{query}\n#TOOL: wikidata-todo")
}

/// The result rows.
pub fn bindings(json: &Value) -> impl Iterator<Item = &Value> {
    json["results"]["bindings"].as_array().into_iter().flatten()
}

/// The entity ID at the end of an entity URI: `…/entity/Q42` is `Q42`;
/// lexeme forms and senses (`L7-F2`) included.
pub fn entity_id(uri: &str) -> Option<&str> {
    let id = uri.rsplit('/').next()?;
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let valid = match id.split_at_checked(1)? {
        ("Q" | "P" | "M", rest) => number(rest),
        ("L", rest) => match rest.split_once('-') {
            None => number(rest),
            Some((lexeme, sub)) => number(lexeme) && sub.strip_prefix(['F', 'S']).is_some_and(number),
        },
        _ => false,
    };
    valid.then_some(id)
}

/// Longitude and latitude of a WKT point, as WDQS (`Point(…)`) and QLever (`POINT(…)`) write it.
pub fn point(wkt: &str) -> Option<(f64, f64)> {
    let inner = wkt.trim().get(5..)?.strip_prefix('(')?.strip_suffix(')')?;
    wkt.get(..5).filter(|p| p.eq_ignore_ascii_case("point"))?;
    let (lon, lat) = inner.trim().split_once(char::is_whitespace)?;
    Some((lon.trim().parse().ok()?, lat.trim().parse().ok()?))
}

/// A string as a SPARQL literal, quotes and backslashes escaped.
pub fn literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_ids() {
        assert_eq!(entity_id("http://www.wikidata.org/entity/Q42"), Some("Q42"));
        assert_eq!(entity_id("http://www.wikidata.org/entity/P31"), Some("P31"));
        assert_eq!(entity_id("http://www.wikidata.org/entity/L7-F2"), Some("L7-F2"));
        assert_eq!(entity_id("http://www.wikidata.org/entity/statement/Q1-abc"), None);
        assert_eq!(entity_id("Q"), None);
        assert_eq!(entity_id("http://x.org/Qx1"), None);
    }

    #[test]
    fn entities_from_rows() {
        let csv = |text: &str| csv::Reader::from_reader(std::io::Cursor::new(text.to_string()));
        let e = "http://www.wikidata.org/entity/";
        let text = &format!("q,x\n{e}Q1,{e}Q9\n{e}Q2,\n{e}Q1,\nnot an entity,\n{e}Q3,\n");
        let found = entities_from_csv(csv(text), None, 2).unwrap();
        assert_eq!((found.var.as_str(), found.ids, found.total), ("q", vec!["Q1".to_string(), "Q2".to_string()], 4));
        assert_eq!(entities_from_csv(csv(text), Some("x"), 10).unwrap().ids, ["Q9"]);
        assert!(entities_from_csv(csv(text), Some("y"), 10).is_err());
    }

    #[test]
    fn qlever_budget_wait_is_honored() {
        let rate_limited = |seconds| wikimisc::sparql_client::SparqlError::RateLimited {
            retry_after: Some(Duration::from_secs(seconds)),
            message: String::new(),
        };
        assert_eq!(qlever_retry_policy().delay(&rate_limited(509), 0), Some(Duration::from_secs(509)));
    }

    #[test]
    fn points_and_literals() {
        assert_eq!(point("Point(13.38 52.51)"), Some((13.38, 52.51)));
        assert_eq!(point("POINT(-1 2.5)"), Some((-1.0, 2.5)));
        assert_eq!(point("Pt(1 2)"), None);
        assert_eq!(literal("a \"b\" \\ c"), r#""a \"b\" \\ c""#);
    }
}

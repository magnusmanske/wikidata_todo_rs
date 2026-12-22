//! `translate_items_with_property.php`: the labels and aliases, in all
//! languages, of the items with a string value for a property, with that
//! value; as tab-separated text, streamed. Without a property, a form.

use crate::sparql;
use crate::state::AppState;
use crate::terms::{self, TermType};
use crate::web::{AppError, Params, render};
use askama::Template;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use futures::{StreamExt, TryStreamExt, stream};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Items per term store query.
const CHUNK: usize = 5000;
const HEADER: &str = "Item\tID\tLanguage\tType\tText\n";

#[derive(Debug, Deserialize)]
pub struct Request {
    #[serde(default)]
    prop: String,
}

#[derive(Template)]
#[template(path = "tools/translate_items_with_property.html")]
struct Page {
    title: &'static str,
}

pub async fn handler(
    State(state): State<Arc<AppState>>,
    Params(request): Params<Request>,
) -> Result<Response, AppError> {
    let prop = request.prop.trim();
    if prop.is_empty() || prop == "0" {
        return Ok(render(&Page { title: "Translations of items with a property" })?.into_response());
    }
    let prop = crate::wikidata::parse_id(prop, 'P').ok_or_else(|| AppError::BadRequest("invalid property".into()))?;
    let query = format!("SELECT ?q ?pv {{ ?q wdt:{prop} ?pv FILTER(isLiteral(?pv)) }}");
    let reader = state.sparql.csv(&query).await?;
    let sparql = state.sparql.clone();
    let rows = stream::try_unfold((reader, HashSet::new(), state), move |(reader, seen, state)| {
        let sparql = sparql.clone();
        async move {
            let (chunk, reader, seen) = sparql
                .csv_blocking(reader, move |mut reader| {
                    let mut seen = seen;
                    let chunk = next_chunk(&mut reader, &mut seen)?;
                    Ok::<_, anyhow::Error>((chunk, reader, seen))
                })
                .await?;
            if chunk.is_empty() {
                return Ok(None);
            }
            let text = lines(&state, &chunk).await?;
            anyhow::Ok(Some((Bytes::from(text), (reader, seen, state))))
        }
    });
    // Fused: a body may be polled again after it ended.
    let body = stream::once(async { Ok(Bytes::from_static(HEADER.as_bytes())) }).chain(rows.into_stream()).fuse();
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], Body::from_stream(body)).into_response())
}

/// The next up to [`CHUNK`] items not `seen` before, with their value.
fn next_chunk<R: std::io::Read>(
    reader: &mut csv::Reader<R>,
    seen: &mut HashSet<String>,
) -> anyhow::Result<Vec<(String, String)>> {
    let mut chunk = vec![];
    let mut record = csv::StringRecord::new();
    while chunk.len() < CHUNK && reader.read_record(&mut record)? {
        let (Some(item), Some(value)) = (record.get(0).and_then(sparql::entity_id), record.get(1)) else { continue };
        if item.starts_with('Q') && seen.insert(item.to_string()) {
            chunk.push((item.to_string(), value.to_string()));
        }
    }
    Ok(chunk)
}

/// The output lines for `items`, as `(item, value)`.
async fn lines(state: &AppState, items: &[(String, String)]) -> anyhow::Result<String> {
    let ids: Vec<String> = items.iter().map(|(q, _)| q.clone()).collect();
    let mut terms = terms::terms(&state.replicas, &ids, &[TermType::Label, TermType::Alias], &[]).await?;
    terms.sort_by(|a, b| (&a.entity, a.term_type as u8, &a.language).cmp(&(&b.entity, b.term_type as u8, &b.language)));
    let values: HashMap<&str, &str> = items.iter().map(|(q, v)| (q.as_str(), v.as_str())).collect();
    Ok(terms
        .iter()
        .filter_map(|t| {
            let value = values.get(t.entity.as_str())?;
            let kind = if t.term_type == TermType::Label { "label" } else { "alias" };
            Some(format!("{}\t{value}\t{}\t{kind}\t{}\n", t.entity, t.language, t.text))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::test_support::get;

    #[test]
    fn chunks_hold_unique_items_with_their_value() {
        let entity = "http://www.wikidata.org/entity/";
        let text = format!("q,v\n{entity}Q1,a\n{entity}Q2,b\n{entity}Q1,c\n{entity}P1,d\nnope,e\n");
        let mut reader = csv::Reader::from_reader(std::io::Cursor::new(text));
        let mut seen = HashSet::new();
        assert_eq!(
            next_chunk(&mut reader, &mut seen).unwrap(),
            [("Q1".to_string(), "a".to_string()), ("Q2".to_string(), "b".to_string())]
        );
        assert!(seen.contains("Q1") && seen.contains("Q2") && !seen.contains("P1"));
        // The whole result has been read.
        assert!(next_chunk(&mut reader, &mut seen).unwrap().is_empty());
    }

    #[tokio::test]
    async fn form_and_bad_property() {
        let dir = tempfile::tempdir().unwrap();
        let form = get(dir.path(), "/translate_items_with_property/").await;
        assert_eq!(form.status.as_u16(), 200);
        assert!(form.body.contains("name=\"prop\""));
        assert_eq!(get(dir.path(), "/translate_items_with_property/?prop=x1").await.status.as_u16(), 400);
    }
}

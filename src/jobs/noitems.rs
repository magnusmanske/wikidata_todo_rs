//! The data of "Important blank items": items without any statement, most
//! sitelinks first, as `<state_dir>/no_items.50K.tab` (`item\tsitelinks`,
//! numeric item IDs).

use super::Writes;
use crate::sparql::entity_id;
use crate::state::AppState;
use anyhow::{Result, bail};
use std::fmt::Write;

const MAX: usize = 50_000;
pub const FILE: &str = "no_items.50K.tab";

pub async fn update(state: &AppState, writes: Writes) -> Result<()> {
    let query = format!(
        "SELECT ?item ?sitelinks {{ ?item wikibase:statements 0 ; wikibase:sitelinks ?sitelinks FILTER(?sitelinks > 1) }}
         ORDER BY DESC(?sitelinks) LIMIT {MAX}"
    );
    // WDQS needs over a minute for this and times out; QLever answers in
    // seconds, and a list of blank items does not need today's data.
    let csv = state.sparql.qlever_csv(&query).await?;
    let (out, rows) = parse(csv)?;
    // An empty answer means trouble, not "no such items": keep the old file.
    if rows == 0 {
        bail!("the query service returned no items");
    }
    writes.file(&state.config.state_dir.join(FILE), out.as_bytes()).await?;
    println!("{rows} items");
    Ok(())
}

/// The file's content, and the number of items in it.
fn parse<R: std::io::Read>(csv: csv::Reader<R>) -> Result<(String, usize)> {
    let mut out = String::from("item\tsitelinks\n");
    let mut rows = 0;
    for row in csv.into_records() {
        let row = row?;
        let item = row.get(0).and_then(entity_id).and_then(|id| id.strip_prefix('Q'));
        if let (Some(item), Some(sitelinks)) = (item, row.get(1)) {
            let _ = writeln!(out, "{item}\t{sitelinks}");
            rows += 1;
        }
    }
    Ok((out, rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_become_the_file() {
        let entity = "http://www.wikidata.org/entity/";
        let text = format!("item,sitelinks\n{entity}Q2,18\nbad,1\n");
        let (out, rows) = parse(csv::Reader::from_reader(std::io::Cursor::new(text))).unwrap();
        assert_eq!(out, "item\tsitelinks\n2\t18\n");
        assert_eq!(rows, 1);
    }
}

//! Lines appended to data files by anonymous requests (game decisions, …).

use anyhow::{Result, bail};
use std::path::Path;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Larger files take no more lines: requests must not fill the disk.
const MAX_BYTES: u64 = 20 * 1024 * 1024;

/// Appends `line` to the file at `path` (created if need be), unless it is there already.
pub async fn line_once(path: &Path, line: &str) -> Result<()> {
    // Scan line by line: the file can be many megabytes.
    match tokio::fs::File::open(path).await {
        Ok(file) => {
            let size = file.metadata().await?.len();
            let mut lines = BufReader::new(file).lines();
            while let Some(existing) = lines.next_line().await? {
                if existing == line {
                    return Ok(());
                }
            }
            if size >= MAX_BYTES {
                bail!("{} is full", path.display());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut file = tokio::fs::OpenOptions::new().create(true).append(true).open(path).await?;
    // One write per line, so that concurrent appends do not interleave;
    // flushed, as tokio only hands the write to a background thread.
    file.write_all(format!("{line}\n").as_bytes()).await?;
    file.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn appends_each_line_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.log");
        for line in ["a", "b", "a"] {
            line_once(&path, line).await.unwrap();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\nb\n");
    }

    #[tokio::test]
    async fn full_files_refuse_new_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.log");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_BYTES).unwrap();
        assert!(line_once(&path, "a").await.is_err());
    }
}

//! Bounded reads of (possibly huge, possibly still being written) transcript files.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

/// First `bytes` of a file, cut at the last complete line when the file is longer.
pub fn head(path: &Path, bytes: u64) -> io::Result<String> {
    let mut f = File::open(path)?;
    let size = f.metadata()?.len();
    let mut buf = Vec::with_capacity(bytes.min(size) as usize);
    (&mut f).take(bytes).read_to_end(&mut buf)?;
    if size > bytes {
        if let Some(i) = buf.iter().rposition(|&b| b == b'\n') {
            buf.truncate(i);
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Last `bytes` of a file, starting at the first complete line when the file is longer.
pub fn tail(path: &Path, bytes: u64) -> io::Result<String> {
    let mut f = File::open(path)?;
    let size = f.metadata()?.len();
    let start = size.saturating_sub(bytes);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity((size - start) as usize);
    f.read_to_end(&mut buf)?;
    let mut slice = &buf[..];
    if start > 0 {
        match slice.iter().position(|&b| b == b'\n') {
            Some(i) => slice = &slice[i + 1..],
            None => slice = &[],
        }
    }
    Ok(String::from_utf8_lossy(slice).into_owned())
}

/// Like [`json_lines`] but only parses lines containing one of `needles` (cheap prefilter).
pub fn json_lines_with<'a>(text: &'a str, needles: &'a [&'a str]) -> impl Iterator<Item = Value> + 'a {
    text.lines().filter(move |l| needles.iter().any(|n| l.contains(n))).filter_map(|l| serde_json::from_str(l).ok())
}

/// Parse each line as JSON; skip blank and broken lines (a live file may end mid-write).
pub fn json_lines(text: &str) -> impl Iterator<Item = Value> + '_ {
    text.lines().filter(|l| !l.trim().is_empty()).filter_map(|l| serde_json::from_str(l).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn head_and_tail_cut_at_line_boundaries() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        write!(f, "{{\"a\":1}}\n{{\"b\":2}}\n{{\"c\":3}}\n").unwrap();
        let p = f.path();
        assert_eq!(head(p, 12).unwrap(), "{\"a\":1}");
        let t = tail(p, 12).unwrap();
        assert_eq!(t, "{\"c\":3}\n");
        assert_eq!(json_lines(&head(p, 1000).unwrap()).count(), 3);
    }

    #[test]
    fn broken_last_line_is_skipped() {
        let rows: Vec<_> = json_lines("{\"a\":1}\n{\"b\":").collect();
        assert_eq!(rows.len(), 1);
    }
}

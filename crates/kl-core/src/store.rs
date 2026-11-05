//! Small JSON files written atomically with owner-only permissions.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use serde::{de::DeserializeOwned, Serialize};

use crate::paths::set_mode;

/// Read a JSON file; a missing file yields `T::default()`.
pub fn read_json<T: DeserializeOwned + Default>(path: &Path) -> anyhow::Result<T> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)
            .map_err(|e| anyhow::anyhow!("{} is not valid JSON: {e}", path.display()))?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e.into()),
    }
}

/// Write JSON via a temp file + rename so readers never see a half-written file. Mode 0600.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    write_atomic(path, &bytes)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow::anyhow!("no parent dir for {}", path.display()))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp{}", path.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        set_mode(&tmp, 0o600)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn round_trip_and_default() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("x.json");
        let empty: BTreeMap<String, u32> = read_json(&p).unwrap();
        assert!(empty.is_empty());
        let mut m = BTreeMap::new();
        m.insert("a".to_string(), 1u32);
        write_json(&p, &m).unwrap();
        let back: BTreeMap<String, u32> = read_json(&p).unwrap();
        assert_eq!(back, m);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn invalid_json_is_an_error_not_default() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("bad.json");
        fs::write(&p, b"{nope").unwrap();
        assert!(read_json::<BTreeMap<String, u32>>(&p).is_err());
    }
}

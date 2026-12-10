//! Files the person attaches to a message: stored under the data directory,
//! the agent reads them from there.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

/// Largest file attached to a message.
pub const MAX_UPLOAD: usize = 100 << 20;

pub fn uploads_dir(data_dir: &Path, terminal: &str) -> PathBuf {
    data_dir.join("uploads").join(terminal)
}

/// Writes an attached file under the data directory and returns its path.
pub fn save_upload(data_dir: &Path, terminal: &str, name: &str, bytes: &[u8]) -> Result<String> {
    if terminal.is_empty() || !terminal.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("bad terminal id");
    }
    if bytes.is_empty() {
        bail!("empty file");
    }
    let name: String = Path::new(name)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = match name.as_str() {
        "" | "." | ".." => "image.png".to_string(),
        _ => name,
    };
    let dir = uploads_dir(data_dir, terminal);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{:08x}-{name}", rand::random::<u32>()));
    std::fs::write(&path, bytes)?;
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uploads_get_a_safe_unique_name_in_the_terminals_folder() {
        let dir = std::env::temp_dir().join(format!("ce-up-{:x}", rand::random::<u32>()));
        let path = save_upload(&dir, "abc123", "../../etc/pa ss.png", b"x").unwrap();
        let path = Path::new(&path);
        assert!(path.starts_with(dir.join("uploads/abc123")));
        assert!(
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("-pa_ss.png")
        );
        assert!(save_upload(&dir, "../x", "a.png", b"x").is_err());
        assert!(save_upload(&dir, "abc", "a.png", b"").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}

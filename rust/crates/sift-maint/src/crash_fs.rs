//! Pure-Rust maintenance worker crash-tracker filesystem persistence helpers
//! (`#![forbid(unsafe_code)]`).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const CRASH_SUBDIR: &str = "pg_sift/maint_crash";

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CCrashReapEvent {
    pub db: u32,
    pub rel: u32,
    pub kind: u8,
    pub escalate: bool,
    pub crashes: u32,
    pub backoff_us: i64,
}

pub fn ensure_crash_dir(data_dir: &Path) -> Result<PathBuf, String> {
    let pg_sift = data_dir.join("pg_sift");
    fs::create_dir_all(&pg_sift).map_err(|e| {
        format!(
            "sift: could not create directory \"{}\": {e}",
            pg_sift.display()
        )
    })?;
    let dir = data_dir.join(CRASH_SUBDIR);
    fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "sift: could not create directory \"{}\": {e}",
            dir.display()
        )
    })?;
    Ok(dir)
}

pub fn write_atomic(path: &Path, content: &str, pid: i32, label: &str) -> Result<(), String> {
    let tmp = PathBuf::from(format!("{}.tmp.{pid}", path.display()));
    let mut f = fs::File::create(&tmp)
        .map_err(|e| format!("sift: could not create {label} \"{}\": {e}", tmp.display()))?;
    if let Err(e) = f.write_all(content.as_bytes()) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "sift: could not write {label} \"{}\": {e}",
            tmp.display()
        ));
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "sift: could not rename {label} \"{}\" to \"{}\": {e}",
            tmp.display(),
            path.display()
        ));
    }
    Ok(())
}

pub fn unlink_ignore_enoent(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "sift: could not remove file \"{}\": {e}",
            path.display()
        )),
    }
}

pub fn read_crash_count(dir: &Path, db: u32, rel: u32, kind: u8) -> Result<u32, (i32, String)> {
    let path = dir.join(format!("cnt_{db}_{rel}_{kind}"));
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            return Err((
                1,
                format!(
                    "sift: could not read crash counter \"{}\": {e}",
                    path.display()
                ),
            ));
        }
    };
    raw.split_whitespace()
        .next()
        .and_then(|tok| tok.parse::<u32>().ok())
        .ok_or_else(|| {
            (
                2,
                format!("sift: malformed crash counter \"{}\"", path.display()),
            )
        })
}

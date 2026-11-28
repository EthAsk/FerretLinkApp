//! `ferretlink-server backup <file>`: a consistent copy of the live database
//! (everything the server keeps is in it), safe to take while the server
//! runs. The copy holds authenticator secrets and VNC passwords, so it's
//! created readable by its owner only; encrypt it before it leaves the box.

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

pub fn run(db: &Path, out: &Path) -> Result<(), String> {
    // Read-only and no create: a wrong FERRETLINK_DB must fail, not produce
    // an empty "backup".
    let src = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("can't open {}: {e}", db.display()))?;
    // Claim the file first, with tight permissions; never overwrite one.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(out)
        .map_err(|e| format!("can't create {}: {e}", out.display()))?;
    let result = copy(&src, out);
    if result.is_err() {
        let _ = std::fs::remove_file(out);
    }
    result
}

fn copy(src: &Connection, out: &Path) -> Result<(), String> {
    let target = out.to_str().ok_or("the file name isn't valid UTF-8")?;
    src.execute("VACUUM INTO ?1", [target])
        .map_err(|e| e.to_string())?;
    let check: String = Connection::open_with_flags(out, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|c| c.query_row("PRAGMA integrity_check", [], |r| r.get(0)))
        .map_err(|e| e.to_string())?;
    if check != "ok" {
        return Err(format!("the copy failed its integrity check: {check}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_and_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("fl-backup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (db, out) = (dir.join("live.db"), dir.join("copy.db"));
        let live = Connection::open(&db).unwrap();
        live.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (42);")
            .unwrap();
        run(&db, &out).unwrap();
        let x: i64 = Connection::open(&out)
            .unwrap()
            .query_row("SELECT x FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(x, 42);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&out).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(run(&db, &out).is_err());
        assert!(run(&dir.join("missing.db"), &dir.join("other.db")).is_err());
        assert!(!dir.join("other.db").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

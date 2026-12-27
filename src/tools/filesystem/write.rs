//! Operations that change the file system.

use super::access::{io_error, ResolvedPath};
use super::edit::{self, Edit};
use super::read::open_regular;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};

/// Largest file `edit_file` loads.
const MAX_EDIT_BYTES: u64 = 10 * 1024 * 1024;

/// Create the file, or replace its content. An existing file is written in
/// place, which keeps its permissions, hard links and inode.
pub fn write_file(path: &ResolvedPath, content: &str) -> Result<(), String> {
    let path = path.as_path();
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => file.write_all(content.as_bytes()).map_err(|e| io_error(path, &e)),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let mut file = open_regular(path, OpenOptions::new().read(true).write(true))?;
            overwrite(&mut file, content).map_err(|e| io_error(path, &e))
        }
        Err(e) => Err(io_error(path, &e)),
    }
}

fn overwrite(file: &mut File, content: &str) -> std::io::Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(content.as_bytes())
}

/// Apply edits and return the diff. With `dry_run` nothing is written.
pub fn edit_file(path: &ResolvedPath, edits: &[Edit], dry_run: bool) -> Result<String, String> {
    let path = path.as_path();
    let mut file = open_regular(path, OpenOptions::new().read(true).write(!dry_run))?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_EDIT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_error(path, &e))?;
    if bytes.len() as u64 > MAX_EDIT_BYTES {
        return Err(format!("{}: too large to edit (limit {MAX_EDIT_BYTES} bytes)", path.display()));
    }
    // Lossy decoding would corrupt the rest of the file on write.
    let text = String::from_utf8(bytes).map_err(|_| format!("{}: not a UTF-8 text file", path.display()))?;
    let outcome = edit::apply(&text, edits, &path.display().to_string())?;
    if !dry_run {
        overwrite(&mut file, &outcome.content).map_err(|e| io_error(path, &e))?;
    }
    Ok(outcome.diff)
}

pub fn create_directory(path: &ResolvedPath) -> Result<(), String> {
    std::fs::create_dir_all(path.as_path()).map_err(|e| io_error(path.as_path(), &e))
}

/// Rename. Fails if anything, even a dangling symlink, is at the destination.
pub fn move_entry(source: &ResolvedPath, destination: &ResolvedPath) -> Result<(), String> {
    let (from, to) = (source.as_path(), destination.as_path());
    match to.symlink_metadata() {
        Ok(_) => Err(format!("Destination already exists: {}", to.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => std::fs::rename(from, to)
            .map_err(|e| format!("Cannot move {} to {}: {e}", from.display(), to.display())),
        Err(e) => Err(io_error(to, &e)),
    }
}

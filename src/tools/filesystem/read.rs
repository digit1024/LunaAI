//! Read-only operations. All of them are bounded: by bytes, by entries, or by
//! time for the recursive ones, because a blocking task can't be cancelled.

use super::access::{io_error, PathGuard, ResolvedPath};
use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

pub const MAX_LIST_ENTRIES: usize = 2000;
pub const MAX_TREE_ENTRIES: usize = 2000;
pub const MAX_SEARCH_RESULTS: usize = 1000;
/// Recursive operations stop here and return what they have.
pub const WALK_TIME_LIMIT: Duration = Duration::from_secs(15);

const TAIL_CHUNK: u64 = 64 * 1024;

/// Which part of a file to return.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Slice {
    All,
    Head(usize),
    Tail(usize),
}

/// Open a regular file. A symlink swapped in after the path was checked is not
/// followed, and a FIFO doesn't block.
pub fn open_regular(path: &Path, options: &mut OpenOptions) -> Result<File, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| io_error(path, &e))?;
    let meta = file.metadata().map_err(|e| io_error(path, &e))?;
    if meta.is_file() {
        Ok(file)
    } else {
        Err(format!("Not a regular file: {}", path.display()))
    }
}

/// Read a file as text (invalid UTF-8 is replaced), at most `limit` bytes.
pub fn read_text(path: &ResolvedPath, slice: Slice, limit: usize) -> Result<String, String> {
    let path = path.as_path();
    let mut file = open_regular(path, OpenOptions::new().read(true))?;
    let (bytes, truncated) = match slice {
        Slice::All => read_up_to(&mut file, limit),
        Slice::Head(lines) => read_head(file, lines, limit),
        Slice::Tail(lines) => read_tail(&mut file, lines, limit),
    }
    .map_err(|e| io_error(path, &e))?;

    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(match (truncated, slice) {
        (false, _) => text,
        (true, Slice::Tail(_)) => format!("[truncated: only the last {limit} bytes are shown]\n{text}"),
        (true, _) => format!(
            "{text}\n[truncated: only the first {limit} bytes are shown; use 'head' or 'tail' for a part of the file]"
        ),
    })
}

fn read_up_to(reader: &mut impl Read, limit: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    Ok((bytes, truncated))
}

fn read_head(file: File, lines: usize, limit: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut reader = BufReader::new(file.take(limit as u64 + 1));
    let mut bytes = Vec::new();
    for _ in 0..lines {
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
    }
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    Ok((bytes, truncated))
}

fn read_tail(file: &mut File, lines: usize, limit: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let end = file.metadata()?.len();
    let floor = end.saturating_sub(limit as u64);
    let mut start = end;
    let mut bytes: Vec<u8> = Vec::new();
    while start > floor {
        let from = start.saturating_sub(TAIL_CHUNK).max(floor);
        let mut chunk = vec![0; (start - from) as usize];
        file.seek(SeekFrom::Start(from))?;
        file.read_exact(&mut chunk)?;
        chunk.append(&mut bytes);
        bytes = chunk;
        start = from;
        if let Some(offset) = last_lines_offset(&bytes, lines) {
            bytes.drain(..offset);
            return Ok((bytes, false));
        }
    }
    // The whole file was read, or the byte limit was hit first.
    Ok((bytes, start > 0))
}

/// Where the last `lines` lines start, if that many are preceded by a newline.
fn last_lines_offset(bytes: &[u8], lines: usize) -> Option<usize> {
    if lines == 0 {
        return Some(bytes.len());
    }
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let newlines = body.iter().enumerate().rev().filter(|(_, b)| **b == b'\n');
    newlines.map(|(i, _)| i + 1).nth(lines - 1)
}

struct Entry {
    name: String,
    is_dir: bool,
}

/// Directory entries by name. A symlink counts as a file, so recursive
/// operations never leave the directory they started in.
fn entries(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut out: Vec<Entry> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| Entry {
            name: e.file_name().to_string_lossy().into_owned(),
            is_dir: e.file_type().is_ok_and(|t| t.is_dir()),
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn label(is_dir: bool) -> &'static str {
    if is_dir { "[DIR]" } else { "[FILE]" }
}

fn push_omitted(lines: &mut Vec<String>, total: usize) {
    if total > MAX_LIST_ENTRIES {
        lines.push(format!("[truncated: {} more entries]", total - MAX_LIST_ENTRIES));
    }
}

pub fn list(dir: &ResolvedPath) -> Result<String, String> {
    let all = entries(dir.as_path()).map_err(|e| io_error(dir.as_path(), &e))?;
    let mut lines: Vec<String> = all
        .iter()
        .take(MAX_LIST_ENTRIES)
        .map(|e| format!("{} {}", label(e.is_dir), e.name))
        .collect();
    push_omitted(&mut lines, all.len());
    Ok(lines.join("\n"))
}

pub fn list_with_sizes(dir: &ResolvedPath, by_size: bool) -> Result<String, String> {
    let all = entries(dir.as_path()).map_err(|e| io_error(dir.as_path(), &e))?;
    let mut sized: Vec<(Entry, u64)> = all
        .into_iter()
        .map(|e| {
            let meta = dir.as_path().join(&e.name).symlink_metadata();
            let size = if e.is_dir { 0 } else { meta.map_or(0, |m| m.len()) };
            (e, size)
        })
        .collect();
    if by_size {
        sized.sort_by_key(|(_, size)| std::cmp::Reverse(*size));
    }
    let mut lines: Vec<String> = sized
        .iter()
        .take(MAX_LIST_ENTRIES)
        .map(|(e, size)| {
            let size = if e.is_dir { String::new() } else { format_size(*size) };
            format!("{} {:<30} {:>10}", label(e.is_dir), e.name, size).trim_end().to_string()
        })
        .collect();
    push_omitted(&mut lines, sized.len());
    let dirs = sized.iter().filter(|(e, _)| e.is_dir).count();
    lines.push(String::new());
    lines.push(format!("Total: {} files, {dirs} directories", sized.len() - dirs));
    lines.push(format!("Combined size: {}", format_size(sized.iter().map(|(_, s)| s).sum())));
    Ok(lines.join("\n"))
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{value:.2} {}", UNITS[unit]) }
}

/// Glob where `*` stays within one path component and `**` crosses them.
fn glob(pattern: &str) -> Result<Glob, String> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map_err(|e| format!("Invalid pattern '{pattern}': {e}"))
}

fn glob_set(patterns: impl IntoIterator<Item = String>) -> Result<GlobSet, String> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(glob(&pattern)?);
    }
    builder.build().map_err(|e| e.to_string())
}

/// Shared budget of one recursive operation.
struct Budget {
    remaining: usize,
    deadline: Instant,
    exhausted: bool,
}

impl Budget {
    fn new(entries: usize, time: Duration) -> Self {
        Self { remaining: entries, deadline: Instant::now() + time, exhausted: false }
    }

    fn check_time(&mut self) -> bool {
        self.exhausted |= Instant::now() >= self.deadline;
        !self.exhausted
    }

    fn take_entry(&mut self) -> bool {
        self.exhausted |= self.remaining == 0;
        self.remaining = self.remaining.saturating_sub(1);
        !self.exhausted
    }
}

#[derive(Serialize)]
struct TreeNode {
    name: String,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    children: Option<Vec<TreeNode>>,
}

pub fn tree(root: &ResolvedPath, exclude: &[String], time: Duration) -> Result<String, String> {
    // A plain name excludes matching entries at any depth.
    let exclude = glob_set(exclude.iter().flat_map(|p| {
        if p.contains('*') { vec![p.clone()] } else { vec![p.clone(), format!("**/{p}"), format!("**/{p}/**")] }
    }))?;
    let mut budget = Budget::new(MAX_TREE_ENTRIES, time);
    let top = entries(root.as_path()).map_err(|e| io_error(root.as_path(), &e))?;
    let nodes = tree_nodes(root.as_path(), Path::new(""), top, &exclude, &mut budget);
    let mut json = serde_json::to_string_pretty(&nodes).map_err(|e| e.to_string())?;
    if budget.exhausted {
        json.push_str("\n[truncated: tree is too large; use excludePatterns or a subdirectory]");
    }
    Ok(json)
}

fn tree_nodes(dir: &Path, relative: &Path, list: Vec<Entry>, exclude: &GlobSet, budget: &mut Budget) -> Vec<TreeNode> {
    let mut nodes = Vec::new();
    for entry in list {
        let relative = relative.join(&entry.name);
        if exclude.is_match(&relative) {
            continue;
        }
        if !budget.check_time() || !budget.take_entry() {
            break;
        }
        let children = entry.is_dir.then(|| {
            let path = dir.join(&entry.name);
            // An unreadable directory is shown empty.
            tree_nodes(&path, &relative, entries(&path).unwrap_or_default(), exclude, budget)
        });
        let kind = if entry.is_dir { "directory" } else { "file" };
        nodes.push(TreeNode { name: entry.name, kind, children });
    }
    nodes
}

pub fn search(
    guard: &PathGuard,
    root: &ResolvedPath,
    pattern: &str,
    exclude: &[String],
    time: Duration,
) -> Result<String, String> {
    let wanted = glob(pattern)?.compile_matcher();
    let exclude = glob_set(exclude.iter().cloned())?;
    let root = root.as_path();
    if !root.is_dir() {
        return Err(format!("Not a directory: {}", root.display()));
    }
    let mut budget = Budget::new(MAX_SEARCH_RESULTS, time);
    let mut found = Vec::new();
    let relative = |p: &Path| p.strip_prefix(root).unwrap_or(p).to_path_buf();
    let walk = walkdir::WalkDir::new(root)
        .min_depth(1)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !exclude.is_match(relative(e.path())));
    for entry in walk {
        if !budget.check_time() {
            break;
        }
        let Ok(entry) = entry else { continue };
        if !wanted.is_match(relative(entry.path())) {
            continue;
        }
        if entry.path_is_symlink() && !guard.allows(entry.path()) {
            continue;
        }
        if !budget.take_entry() {
            break;
        }
        found.push(entry.path().display().to_string());
    }
    if budget.exhausted {
        found.push("[truncated: search stopped early; use a narrower path or pattern]".to_string());
    } else if found.is_empty() {
        return Ok("No matches found".to_string());
    }
    Ok(found.join("\n"))
}

pub fn info(path: &ResolvedPath) -> Result<String, String> {
    let meta = std::fs::metadata(path.as_path()).map_err(|e| io_error(path.as_path(), &e))?;
    let time = |t: std::io::Result<std::time::SystemTime>| {
        t.map_or_else(|_| "unknown".to_string(), |t| chrono::DateTime::<chrono::Local>::from(t).to_rfc3339())
    };
    let mut lines = vec![
        format!("size: {}", meta.len()),
        format!("created: {}", time(meta.created())),
        format!("modified: {}", time(meta.modified())),
        format!("accessed: {}", time(meta.accessed())),
        format!("isDirectory: {}", meta.is_dir()),
        format!("isFile: {}", meta.is_file()),
    ];
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        lines.push(format!("permissions: {:03o}", meta.permissions().mode() & 0o777));
    }
    Ok(lines.join("\n"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn setup() -> (tempfile::TempDir, PathBuf, PathGuard) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let guard = PathGuard::new(&[root.display().to_string()]);
        (dir, root, guard)
    }

    #[test]
    fn head_and_tail() {
        let (_d, root, guard) = setup();
        std::fs::write(root.join("f"), "1\n2\n3\n").unwrap();
        let f = guard.existing("f").unwrap();
        let read = |s| read_text(&f, s, 1000).unwrap();
        assert_eq!(read(Slice::All), "1\n2\n3\n");
        assert_eq!(read(Slice::Head(2)), "1\n2\n");
        assert_eq!(read(Slice::Tail(2)), "2\n3\n");
        assert_eq!(read(Slice::Tail(3)), "1\n2\n3\n");
        assert_eq!(read(Slice::Tail(9)), "1\n2\n3\n");
        assert_eq!(read(Slice::Tail(0)), "");
    }

    #[test]
    fn tail_spans_chunks() {
        let (_d, root, guard) = setup();
        let line = "x".repeat(TAIL_CHUNK as usize);
        std::fs::write(root.join("f"), format!("first\n{line}\n{line}\nlast")).unwrap();
        let f = guard.existing("f").unwrap();
        assert_eq!(read_text(&f, Slice::Tail(2), 1 << 20).unwrap(), format!("{line}\nlast"));
    }

    #[test]
    fn long_reads_are_truncated_with_a_note() {
        let (_d, root, guard) = setup();
        std::fs::write(root.join("f"), "0123456789").unwrap();
        let f = guard.existing("f").unwrap();
        assert!(read_text(&f, Slice::All, 4).unwrap().starts_with("0123\n[truncated"));
        assert!(read_text(&f, Slice::Head(1), 4).unwrap().starts_with("0123\n[truncated"));
        assert!(read_text(&f, Slice::Tail(1), 4).unwrap().ends_with("]\n6789"));
        assert_eq!(read_text(&f, Slice::All, 10).unwrap(), "0123456789");
    }

    #[test]
    fn only_regular_files_are_read() {
        let (_d, root, guard) = setup();
        std::fs::create_dir(root.join("d")).unwrap();
        assert!(read_text(&guard.existing("d").unwrap(), Slice::All, 10).is_err());
        let fifo = std::ffi::CString::new(root.join("p").display().to_string()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        // Must fail right away instead of waiting for a writer.
        assert!(read_text(&guard.existing("p").unwrap(), Slice::All, 10).is_err());
    }

    #[test]
    fn search_uses_path_globs_and_excludes() {
        let (_d, root, guard) = setup();
        std::fs::create_dir_all(root.join("sub/skip")).unwrap();
        for f in ["a.rs", "sub/b.rs", "sub/skip/c.rs", ".hidden.rs"] {
            std::fs::write(root.join(f), "").unwrap();
        }
        std::os::unix::fs::symlink("/etc/passwd", root.join("out.rs")).unwrap();
        let top = guard.existing(".").unwrap();
        let run = |p: &str, ex: &[&str]| {
            let ex: Vec<String> = ex.iter().map(|s| s.to_string()).collect();
            let out = search(&guard, &top, p, &ex, WALK_TIME_LIMIT).unwrap();
            out.replace(&format!("{}/", root.display()), "")
        };
        assert_eq!(run("*.rs", &[]), ".hidden.rs\na.rs");
        assert_eq!(run("**/*.rs", &["sub/skip"]), ".hidden.rs\na.rs\nsub/b.rs");
        assert_eq!(run("*.zip", &[]), "No matches found");
        assert!(search(&guard, &top, "[", &[], WALK_TIME_LIMIT).is_err());
        assert!(search(&guard, &top, "**", &[], Duration::ZERO).unwrap().contains("truncated"));
    }

    #[test]
    fn tree_excludes_names_at_any_depth_and_is_bounded() {
        let (_d, root, guard) = setup();
        std::fs::create_dir_all(root.join("a/node_modules/x")).unwrap();
        std::fs::write(root.join("a/f"), "").unwrap();
        std::os::unix::fs::symlink("/etc", root.join("link")).unwrap();
        let top = guard.existing(".").unwrap();
        let json = tree(&top, &["node_modules".into()], WALK_TIME_LIMIT).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value,
            serde_json::json!([
                {"name": "a", "type": "directory", "children": [{"name": "f", "type": "file"}]},
                {"name": "link", "type": "file"}
            ])
        );
        for i in 0..=MAX_TREE_ENTRIES {
            std::fs::write(root.join(format!("n{i}")), "").unwrap();
        }
        assert!(tree(&top, &[], WALK_TIME_LIMIT).unwrap().contains("[truncated"));
        assert!(list(&top).unwrap().contains("more entries]"));
    }

    #[test]
    fn sizes_are_sorted_and_summed() {
        let (_d, root, guard) = setup();
        std::fs::create_dir(root.join("d")).unwrap();
        std::fs::write(root.join("a"), "1").unwrap();
        std::fs::write(root.join("b"), "x".repeat(2048)).unwrap();
        let out = list_with_sizes(&guard.existing(".").unwrap(), true).unwrap();
        assert!(out.starts_with("[FILE] b"), "{out}");
        assert!(out.contains("2.00 KB"), "{out}");
        assert!(out.contains("Total: 2 files, 1 directories"), "{out}");
    }
}

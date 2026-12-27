//! Directory confinement for the filesystem tools.
//!
//! [`ResolvedPath`] can only be created by [`PathGuard`], and every file
//! operation takes one, so no operation can run on an unchecked path.

use crate::tools::expand_home;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// A path proven to be inside an allowed directory, with symlinks resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPath(PathBuf);

impl ResolvedPath {
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

struct Root {
    /// As configured (`~` expanded, normalized).
    configured: PathBuf,
    /// With symlinks resolved.
    canonical: PathBuf,
}

pub struct PathGuard {
    roots: Vec<Root>,
}

impl PathGuard {
    /// Unusable entries (relative, missing, not a directory) are logged and
    /// dropped.
    pub fn new(directories: &[String]) -> Self {
        let mut roots = Vec::new();
        for raw in directories {
            let configured = normalize(&expand_home(raw.trim()));
            if !configured.is_absolute() {
                tracing::warn!(directory = %raw, "filesystem: allowed directory is not an absolute path; skipped");
                continue;
            }
            match configured.canonicalize() {
                Ok(canonical) if canonical.is_dir() => roots.push(Root { configured, canonical }),
                Ok(_) => tracing::warn!(directory = %raw, "filesystem: allowed path is not a directory; skipped"),
                Err(e) => tracing::warn!(directory = %raw, error = %e, "filesystem: allowed directory is not accessible; skipped"),
            }
        }
        Self { roots }
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Allowed directories as configured, for display.
    pub fn directories(&self) -> Vec<String> {
        self.roots.iter().map(|r| r.configured.display().to_string()).collect()
    }

    /// Resolve a path that must exist.
    pub fn existing(&self, requested: &str) -> Result<ResolvedPath, String> {
        let path = self.lexical(requested)?;
        let canonical = path.canonicalize().map_err(|e| io_error(&path, &e))?;
        self.confined(canonical)
    }

    /// Resolve a path that may not exist yet. The deepest existing ancestor
    /// decides whether it is allowed; the missing rest is appended to it.
    pub fn maybe_new(&self, requested: &str) -> Result<ResolvedPath, String> {
        let path = self.lexical(requested)?;
        let mut missing: Vec<OsString> = Vec::new();
        let mut current = path.as_path();
        loop {
            match current.symlink_metadata() {
                // Canonicalizing fails on a dangling symlink, so nothing is
                // ever created through one.
                Ok(_) => {
                    let mut resolved = current.canonicalize().map_err(|e| io_error(current, &e))?;
                    resolved.extend(missing.iter().rev());
                    return self.confined(resolved);
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    let (Some(parent), Some(name)) = (current.parent(), current.file_name()) else {
                        return Err(io_error(&path, &e));
                    };
                    missing.push(name.to_os_string());
                    current = parent;
                }
                Err(e) => return Err(io_error(current, &e)),
            }
        }
    }

    /// Resolve a directory entry itself: the parent's symlinks are followed,
    /// but a symlink at the path is not. Used for renames. The parent must be
    /// allowed too, so an allowed directory can't be moved away.
    pub fn entry(&self, requested: &str) -> Result<ResolvedPath, String> {
        let path = self.lexical(requested)?;
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(self.denied(&path));
        };
        let parent = parent.canonicalize().map_err(|e| io_error(parent, &e))?;
        let ResolvedPath(parent) = self.confined(parent)?;
        Ok(ResolvedPath(parent.join(name)))
    }

    /// True when `path`, with symlinks resolved, is allowed.
    pub fn allows(&self, path: &Path) -> bool {
        path.canonicalize().is_ok_and(|p| self.confined(p).is_ok())
    }

    /// Absolute, normalized form of the request. Rejects paths outside the
    /// allowed directories before the file system is touched, so errors don't
    /// reveal what exists elsewhere.
    fn lexical(&self, requested: &str) -> Result<PathBuf, String> {
        if requested.trim().is_empty() {
            return Err("Path cannot be empty".to_string());
        }
        let expanded = expand_home(requested);
        let path = if expanded.is_absolute() {
            normalize(&expanded)
        } else {
            self.resolve_relative(&expanded)?
        };
        let inside = |r: &Root| path.starts_with(&r.configured) || path.starts_with(&r.canonical);
        if self.roots.iter().any(inside) { Ok(path) } else { Err(self.denied(&path)) }
    }

    /// Relative paths belong to the first allowed directory that has them,
    /// else to the first allowed directory.
    fn resolve_relative(&self, relative: &Path) -> Result<PathBuf, String> {
        let candidates: Vec<PathBuf> = self
            .roots
            .iter()
            .map(|r| (r, normalize(&r.configured.join(relative))))
            .filter(|(r, p)| p.starts_with(&r.configured))
            .map(|(_, p)| p)
            .collect();
        candidates
            .iter()
            .find(|p| p.symlink_metadata().is_ok())
            .or(candidates.first())
            .cloned()
            .ok_or_else(|| self.denied(relative))
    }

    fn confined(&self, canonical: PathBuf) -> Result<ResolvedPath, String> {
        if self.roots.iter().any(|r| canonical.starts_with(&r.canonical)) {
            Ok(ResolvedPath(canonical))
        } else {
            Err(self.denied(&canonical))
        }
    }

    fn denied(&self, path: &Path) -> String {
        format!(
            "Access denied - path outside allowed directories: {} not in {}",
            path.display(),
            self.directories().join(", ")
        )
    }
}

pub fn io_error(path: &Path, error: &std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

/// Remove `.` and resolve `..` without touching the file system.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            // `pop` keeps the root, so `/..` stays `/`.
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        outside: PathBuf,
        guard: PathGuard,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (root, outside) = (base.join("root"), base.join("root-other"));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::write(outside.join("secret"), "s").unwrap();
        let guard = PathGuard::new(&[root.display().to_string()]);
        Fixture { _dir: dir, root, outside, guard }
    }

    fn s(p: PathBuf) -> String {
        p.display().to_string()
    }

    #[test]
    fn rejects_paths_outside_roots() {
        let f = fixture();
        for p in [
            s(f.outside.join("secret")), // sibling sharing the name prefix
            s(f.root.join("../root-other/secret")),
            "../root-other/secret".to_string(),
            "/etc/passwd".to_string(),
        ] {
            for r in [f.guard.existing(&p), f.guard.maybe_new(&p), f.guard.entry(&p)] {
                assert!(r.unwrap_err().starts_with("Access denied"), "{p}");
            }
        }
        assert!(f.guard.existing("").is_err());
    }

    #[test]
    fn rejects_symlink_escapes() {
        let f = fixture();
        symlink(&f.outside, f.root.join("link")).unwrap();
        symlink(f.outside.join("new"), f.root.join("dangling")).unwrap();
        assert!(f.guard.existing(&s(f.root.join("link/secret"))).is_err());
        assert!(f.guard.maybe_new(&s(f.root.join("link/new/file"))).is_err());
        assert!(f.guard.maybe_new(&s(f.root.join("dangling"))).is_err());
        assert!(f.guard.entry(&s(f.root.join("link/secret"))).is_err());
        assert!(!f.guard.allows(&f.root.join("link")));
        // The link itself is an entry of an allowed directory.
        assert!(f.guard.entry(&s(f.root.join("link"))).is_ok());
    }

    #[test]
    fn resolves_allowed_paths() {
        let f = fixture();
        assert_eq!(f.guard.existing("a.txt").unwrap().as_path(), f.root.join("a.txt"));
        assert_eq!(f.guard.maybe_new("x/y/z").unwrap().as_path(), f.root.join("x/y/z"));
        assert_eq!(f.guard.existing(&s(f.root.clone())).unwrap().as_path(), f.root);
        assert!(f.guard.entry(&s(f.root.clone())).is_err(), "a root can't be renamed");
    }

    #[test]
    fn root_may_itself_be_a_symlink() {
        let f = fixture();
        let alias = f.outside.join("alias");
        symlink(&f.root, &alias).unwrap();
        let guard = PathGuard::new(&[s(alias.clone())]);
        let expected = f.root.join("a.txt");
        assert_eq!(guard.existing(&s(alias.join("a.txt"))).unwrap().as_path(), expected);
        assert_eq!(guard.existing(&s(expected.clone())).unwrap().as_path(), expected);
    }

    #[test]
    fn unusable_roots_are_dropped() {
        let f = fixture();
        let guard = PathGuard::new(&["relative".into(), "/nonexistent/x".into(), s(f.root.join("a.txt"))]);
        assert!(guard.is_empty());
        assert!(guard.existing("/etc").is_err());
    }
}

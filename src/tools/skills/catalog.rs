//! Discovery and parsing of `SKILL.md` files.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use yaml_rust2::{Yaml, YamlLoader};

const SKILL_FILE: &str = "SKILL.md";
const TOOL_PREFIX: &str = "get_skill_";
/// Longest tool name the LLM providers accept.
const MAX_TOOL_NAME_LEN: usize = 64;

/// One discovered skill. The body is read again on every call, so edits made
/// during a run are visible.
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    /// Provider-safe tool name, `get_skill_<name>`.
    pub tool_name: String,
    pub description: String,
    pub path: PathBuf,
}

/// Find every `SKILL.md` under `folder` (following symlinks), ordered by path.
/// Files that can't be read or parsed are logged and skipped.
pub fn scan(folder: &Path) -> Vec<Skill> {
    if !folder.is_dir() {
        tracing::debug!(folder = %folder.display(), "Skills folder does not exist; no skills loaded");
        return Vec::new();
    }
    let mut skills = Vec::new();
    let mut seen = HashSet::new();
    let files = walkdir::WalkDir::new(folder)
        .follow_links(true)
        .sort_by_file_name()
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file() && e.file_name() == SKILL_FILE);
    for entry in files {
        let path = entry.into_path();
        let skill = match load(&path) {
            Ok(skill) => skill,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "Skipping unreadable skill");
                continue;
            }
        };
        if !seen.insert(skill.tool_name.clone()) {
            tracing::warn!(path = %path.display(), tool = %skill.tool_name, "Skipping skill with a duplicate name");
            continue;
        }
        skills.push(skill);
    }
    skills
}

fn load(path: &Path) -> Result<Skill, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let (front, _) = split_front_matter(&text);
    let meta = parse_front_matter(front)?;
    let name = meta.name.unwrap_or_else(|| {
        path.parent()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    Ok(Skill {
        tool_name: tool_name(&name),
        description: meta.description.unwrap_or_default(),
        path: path.to_path_buf(),
    })
}

/// Skill body without its front matter.
pub fn read_body(path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("Cannot read skill {}: {e}", path.display()))?;
    Ok(split_front_matter(&text).1.trim().to_string())
}

fn tool_name(skill_name: &str) -> String {
    let safe = skill_name
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' });
    TOOL_PREFIX.chars().chain(safe).take(MAX_TOOL_NAME_LEN).collect()
}

#[derive(Default)]
struct FrontMatter {
    name: Option<String>,
    description: Option<String>,
}

/// Split `---`-delimited YAML front matter from the body.
fn split_front_matter(text: &str) -> (&str, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next().filter(|l| l.trim_end() == "---") else {
        return ("", text);
    };
    let start = first.len();
    let mut pos = start;
    for line in lines {
        if line.trim_end() == "---" {
            return (&text[start..pos], &text[pos + line.len()..]);
        }
        pos += line.len();
    }
    ("", text)
}

fn parse_front_matter(front: &str) -> Result<FrontMatter, String> {
    let docs = YamlLoader::load_from_str(front).map_err(|e| format!("invalid front matter: {e}"))?;
    let Some(doc) = docs.first() else {
        return Ok(FrontMatter::default());
    };
    Ok(FrontMatter {
        name: scalar(&doc["name"]).filter(|n| !n.trim().is_empty()),
        description: scalar(&doc["description"]),
    })
}

fn scalar(value: &Yaml) -> Option<String> {
    match value {
        Yaml::String(s) | Yaml::Real(s) => Some(s.clone()),
        Yaml::Integer(i) => Some(i.to_string()),
        Yaml::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(root: &Path, dir: &str, text: &str) {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join(SKILL_FILE), text).unwrap();
    }

    #[test]
    fn scans_nested_skills_and_skips_bad_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        add(root, "a", "---\nname: mail\ndescription: >\n  Read\n  mail\n---\n\n# Body\n");
        add(root, "b/deep", "---\nname: \"My skill: v2\"\n---\nx");
        add(root, "c", "---\nname: [unclosed\n---\nx");
        add(root, "d", "no front matter");
        add(root, "e", "---\nname: mail\n---\nduplicate");
        std::fs::write(root.join("README.md"), "ignored").unwrap();

        let skills = scan(root);
        let names: Vec<_> = skills.iter().map(|s| s.tool_name.as_str()).collect();
        assert_eq!(names, ["get_skill_mail", "get_skill_My_skill__v2", "get_skill_d"]);
        assert_eq!(skills[0].description.trim(), "Read mail");
        assert_eq!(read_body(&skills[0].path).unwrap(), "# Body");
        assert_eq!(read_body(&skills[2].path).unwrap(), "no front matter");
    }

    #[test]
    fn missing_folder_has_no_skills() {
        assert!(scan(Path::new("/nonexistent/luna-skills")).is_empty());
    }

    #[test]
    fn tool_names_fit_provider_limits() {
        assert_eq!(tool_name(&"x".repeat(200)).len(), MAX_TOOL_NAME_LEN);
        assert_eq!(tool_name("zażółć"), "get_skill_za____");
    }

    #[test]
    fn front_matter_edge_cases() {
        assert_eq!(split_front_matter("---\r\na: 1\r\n---\r\nb"), ("a: 1\r\n", "b"));
        assert_eq!(split_front_matter("---\nnever closed"), ("", "---\nnever closed"));
        assert_eq!(split_front_matter("---\n---"), ("", ""));
    }
}

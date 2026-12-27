//! Text edits for `edit_file`: matching, reindenting and the diff. No I/O.
//!
//! Follows the matching rules of `@modelcontextprotocol/server-filesystem`:
//! an exact match first, then a line match that ignores leading and trailing
//! whitespace and keeps the file's indentation.

use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct Edit {
    #[serde(rename = "oldText")]
    pub old_text: String,
    #[serde(rename = "newText")]
    pub new_text: String,
}

pub struct EditOutcome {
    /// New file content, with the file's own line endings.
    pub content: String,
    /// Fenced unified diff for the model.
    pub diff: String,
}

/// Apply `edits` in order. Fails without a result if any of them has no match.
pub fn apply(raw: &str, edits: &[Edit], display_path: &str) -> Result<EditOutcome, String> {
    let crlf = uses_crlf(raw);
    let original = to_lf(raw);
    let mut content = original.clone();
    for edit in edits {
        let (old, new) = (to_lf(&edit.old_text), to_lf(&edit.new_text));
        if old.is_empty() {
            return Err("oldText cannot be empty".to_string());
        }
        content = if content.contains(&old) {
            content.replacen(&old, &new, 1)
        } else {
            replace_lines(&content, &old, &new)
                .ok_or_else(|| format!("Could not find exact match for edit:\n{}", edit.old_text))?
        };
    }
    let diff = fenced_diff(&original, &content, display_path);
    if crlf {
        content = content.replace('\n', "\r\n");
    }
    Ok(EditOutcome { content, diff })
}

fn to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// True when most line breaks are CRLF.
fn uses_crlf(text: &str) -> bool {
    let crlf = text.matches("\r\n").count();
    crlf > text.matches('\n').count() - crlf
}

fn replace_lines(content: &str, old: &str, new: &str) -> Option<String> {
    let lines: Vec<&str> = content.split('\n').collect();
    let old_lines: Vec<&str> = old.split('\n').collect();
    let new_lines: Vec<&str> = new.split('\n').collect();
    let matches = |window: &[&str]| window.iter().zip(&old_lines).all(|(a, b)| a.trim() == b.trim());
    let start = lines.windows(old_lines.len()).position(matches)?;
    let end = start + old_lines.len();

    let edit_unit = indent_unit(old_lines.iter().chain(&new_lines));
    let file_unit = indent_unit(&lines);
    let replacement = new_lines.iter().enumerate().map(|(i, line)| {
        // Extra lines are placed relative to the last matched one.
        let k = i.min(old_lines.len() - 1);
        reindent(line, lines[start + k], old_lines[k], &edit_unit, &file_unit)
    });

    let mut out: Vec<String> = lines[..start].iter().map(|l| l.to_string()).collect();
    out.extend(replacement);
    out.extend(lines[end..].iter().map(|l| l.to_string()));
    Some(out.join("\n"))
}

fn indent(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// A tab if any line is tab-indented, else the narrowest indentation used.
fn indent_unit<'a>(lines: impl IntoIterator<Item = &'a &'a str>) -> String {
    let mut narrowest: Option<usize> = None;
    for line in lines {
        let width = indent(line).chars().count();
        if width == 0 || line.trim().is_empty() {
            continue;
        }
        if indent(line).contains('\t') {
            return "\t".to_string();
        }
        narrowest = Some(narrowest.map_or(width, |n| n.min(width)));
    }
    " ".repeat(narrowest.unwrap_or(0))
}

/// Give `line` the indentation of `file_line`, shifted by how much the edit
/// itself indents `line` relative to `old_line`. When edit and file indent
/// with different characters, the shift is converted level by level.
fn reindent(line: &str, file_line: &str, old_line: &str, edit_unit: &str, file_unit: &str) -> String {
    let body = line.trim_start();
    if body.is_empty() {
        return line.to_string();
    }
    let file_indent = indent(file_line);
    let line_indent: Vec<char> = indent(line).chars().collect();
    let old_width = indent(old_line).chars().count();
    let shrink = |by: usize| -> String {
        let keep = file_indent.chars().count().saturating_sub(by);
        file_indent.chars().take(keep).collect()
    };

    let mixed = !edit_unit.is_empty() && !file_unit.is_empty() && (edit_unit == "\t") != (file_unit == "\t");
    let indentation = if line_indent.len() >= old_width {
        let extra = line_indent.len() - old_width;
        let added = if mixed {
            file_unit.repeat(extra / edit_unit.len())
        } else {
            line_indent[old_width..].iter().collect()
        };
        format!("{file_indent}{added}")
    } else {
        let less = old_width - line_indent.len();
        shrink(if mixed { less / edit_unit.len() * file_unit.len() } else { less })
    };
    indentation + body
}

fn fenced_diff(old: &str, new: &str, path: &str) -> String {
    let diff = similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(4)
        .header(&format!("{path}\toriginal"), &format!("{path}\tmodified"))
        .to_string();
    let mut fence = "```".to_string();
    while diff.contains(&fence) {
        fence.push('`');
    }
    format!("{fence}diff\n{diff}{fence}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(content: &str, edits: &[(&str, &str)]) -> Result<String, String> {
        let edits: Vec<Edit> = edits
            .iter()
            .map(|(o, n)| Edit { old_text: o.to_string(), new_text: n.to_string() })
            .collect();
        apply(content, &edits, "f").map(|o| o.content)
    }

    #[test]
    fn exact_edits_apply_in_order_to_the_first_match() {
        assert_eq!(run("a b a", &[("a", "x"), ("x b", "y")]).unwrap(), "y a");
        // `$` has no special meaning in the replacement.
        assert_eq!(run("a", &[("a", "$&$1")]).unwrap(), "$&$1");
    }

    #[test]
    fn any_unmatched_edit_fails_the_whole_call() {
        assert!(run("a", &[("a", "b"), ("zzz", "c")]).unwrap_err().contains("zzz"));
        assert!(run("a", &[("", "b")]).is_err());
        assert!(run("a", &[("x\ny\nz", "b")]).is_err());
    }

    #[test]
    fn keeps_crlf() {
        assert_eq!(run("a\r\nb\r\nc\r\n", &[("a\nb", "a\nB")]).unwrap(), "a\r\nB\r\nc\r\n");
        assert_eq!(run("a\nb\r\nc\n", &[("a", "A")]).unwrap(), "A\nb\nc\n");
    }

    #[test]
    fn loose_match_keeps_file_indentation() {
        let file = "fn a() {\n        one();\n        two();\n}\n";
        let got = run(file, &[("one();\ntwo();", "if x {\n    one();\n}")]).unwrap();
        assert_eq!(got, "fn a() {\n        if x {\n            one();\n        }\n}\n");
    }

    #[test]
    fn loose_match_converts_spaces_to_tabs() {
        let got = run("\t\tone();\n", &[("    one();", "    if x {\n        one();\n    }")]).unwrap();
        assert_eq!(got, "\t\tif x {\n\t\t\tone();\n\t\t}\n");
    }

    #[test]
    fn dedent_stops_at_zero() {
        assert_eq!(run("  a\n", &[("      a ", "b")]).unwrap(), "b\n");
    }

    #[test]
    fn diff_fence_outgrows_backticks_in_content() {
        let edits = [Edit { old_text: "x".into(), new_text: "```".into() }];
        let diff = apply("x\n", &edits, "f").unwrap().diff;
        assert!(diff.starts_with("````diff\n"), "{diff}");
        assert!(diff.contains("-x\n+```\n"), "{diff}");
    }
}

//! # Utility and Path Sanitization Module
//!
//! This module contains helper functions and safety check routines for validating paths,
//! file extensions, project names, and verifying the existence of system commands.
//!
//! ## Security Boundaries
//!
//! A primary concern of this server is preventing directory traversal attacks.
//! This module implements robust checks (`safe_path` and `safe_project_file`) to ensure
//! all filesystem operations are strictly sandboxed within the configured project and root directories.

use std::path::{Path as FsPath, PathBuf};
use std::process::{Command, Stdio};

/// Maximum allowed length for a project name to prevent filesystem overflow issues.
pub const MAX_PROJECT_NAME_LEN: usize = 256;

/// Maximum allowed byte size for a project's `EasyTex.toml` file to avoid high memory usage.
pub const MAX_CONFIG_SIZE: usize = 10_000;

/// White-listed list of document extensions that can be opened and edited through the UI.
const EDITABLE_EXTENSIONS: &[&str] = &[
    "tex", "toml", "bib", "sty", "cls", "tikz", "txt", "md", "svg",
];

/// Validates whether a project name contains only alphanumeric characters, dashes, or underscores,
/// and satisfies size constraints.
///
/// # Examples
///
/// ```
/// use easytex::utils::is_valid_project_name;
///
/// assert!(is_valid_project_name("thesis_2026"));
/// assert!(!is_valid_project_name("../etc/passwd"));
/// ```
pub fn is_valid_project_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_PROJECT_NAME_LEN {
        return false;
    }
    name.chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

/// Validates that a LaTeX entrypoint file matches basic formatting requirements.
///
/// The file must end with `.tex`, contain no double dots (`..`), start with a valid character,
/// and consist only of alphanumeric symbols, dots, hyphens, or underscores.
///
/// # Examples
///
/// ```
/// use easytex::utils::is_valid_entrypoint;
///
/// assert!(is_valid_entrypoint("main.tex"));
/// assert!(!is_valid_entrypoint("main.txt"));
/// ```
pub fn is_valid_entrypoint(entrypoint: &str) -> bool {
    if entrypoint.is_empty() || entrypoint.len() > 256 {
        return false;
    }
    // First char must be alphanumeric or underscore — blocks `-main.tex` flag injection
    let mut chars = entrypoint.chars();
    let first = chars.next().unwrap();
    if !first.is_alphanumeric() && first != '_' {
        return false;
    }
    chars.all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.')
        && !entrypoint.contains("..")
        && entrypoint.ends_with(".tex") // clippy::case_sensitive_file_extension_comparison: intentional — uppercase rejected by design
}

/// Checks if a file path is safe to be edited inside the project workspace.
///
/// Prevents paths that start with `/`, `.` or contain backslashes or invalid extensions
/// to block parent directory traversal attacks.
pub fn is_editable_project_file(path: &str) -> bool {
    if path.is_empty()
        || path.starts_with('/')
        || path.starts_with('.')
        || path.contains(':')
        || path.contains('\\')
        || path.starts_with("//")
        || path
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == ".." || p == "build" || p.starts_with('.'))
    {
        return false;
    }

    let Some(ext) = FsPath::new(path).extension().and_then(|s| s.to_str()) else {
        return false;
    };
    EDITABLE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

/// Resolves and guarantees that a project file resides strictly within the project directory.
///
/// First checks `is_editable_project_file`, then canonicalizes parent paths and asserts that the
/// final absolute path starts with the project directory's root. Returns `None` on traversal attempts.
pub async fn safe_project_file(project_dir: &FsPath, relative_path: &str) -> Option<PathBuf> {
    if !is_editable_project_file(relative_path) {
        tracing::warn!("Rejected unsafe project file path: {}", relative_path);
        return None;
    }

    let root = tokio::fs::canonicalize(project_dir).await.ok()?;
    let candidate = root.join(relative_path);
    let mut ancestor: &FsPath = candidate.parent()?;
    loop {
        if tokio::fs::metadata(ancestor).await.is_ok() {
            break;
        }
        ancestor = ancestor.parent()?;
    }
    let ancestor = tokio::fs::canonicalize(ancestor).await.ok()?;
    if ancestor.starts_with(&root) {
        Some(candidate)
    } else {
        tracing::warn!("Rejected path outside project: {}", relative_path);
        None
    }
}

/// Sanity-checks a project name and returns its absolute path within the workspace root.
///
/// Prevents any traversal outside the system's root dir.
pub fn safe_path(root: &FsPath, name: &str) -> Option<PathBuf> {
    if !is_valid_project_name(name) {
        tracing::warn!("Rejected invalid project name: {}", name);
        return None;
    }
    let root_canon = match root.canonicalize() {
        Ok(r) => r,
        Err(_) => {
            tracing::error!("Failed to canonicalize root: {}", root.display());
            return None;
        }
    };
    let candidate = root_canon.join(name);
    match candidate.canonicalize() {
        Ok(path) => {
            if path.starts_with(&root_canon) {
                Some(path)
            } else {
                tracing::warn!(
                    "Path traversal attempt: {} outside {}",
                    path.display(),
                    root_canon.display()
                );
                None
            }
        }
        Err(_) => {
            if let Some(parent) = candidate.parent() {
                match parent.canonicalize() {
                    Ok(parent_canon) => {
                        if parent_canon == root_canon || parent_canon.starts_with(&root_canon) {
                            Some(candidate)
                        } else {
                            tracing::warn!(
                                "Parent path traversal: {} outside {}",
                                parent_canon.display(),
                                root_canon.display()
                            );
                            None
                        }
                    }
                    Err(_) => {
                        tracing::warn!("Failed to canonicalize parent of {}", candidate.display());
                        None
                    }
                }
            } else {
                None
            }
        }
    }
}

/// Generates a pseudo-random hex string of the requested length.
///
/// Mixes nanosecond timestamp, PID, and a stack address to reduce predictability
/// when used for temp-file naming where collisions would be annoying but not fatal.
pub fn rand_hex_string(len: usize) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = u128::from(std::process::id());
    let stack_addr = &nanos as *const u128 as usize as u128;
    let mixed = nanos ^ (pid.wrapping_shl(32)) ^ (stack_addr.wrapping_shr(4));
    let s = format!("{mixed:x}");
    if s.len() >= len {
        s[s.len() - len..].to_string()
    } else {
        format!("{s:0>len$}")
    }
}

/// Checks whether a specific system command exists in the operating system's PATH.
///
/// Uses the `which` command-line tool internally to verify process execution viability.
pub fn command_exists(command: &str) -> bool {
    Command::new("which")
        .arg(command)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Escapes text for safe insertion into server-rendered HTML.
pub fn html_escape(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::html_escape;

    #[test]
    fn html_escape_escapes_special_characters() {
        assert_eq!(
            html_escape(r#"<script a="b">&'</script>"#),
            "&lt;script a=&quot;b&quot;&gt;&amp;&#39;&lt;/script&gt;"
        );
    }
}

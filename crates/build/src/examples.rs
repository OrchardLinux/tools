//! orchard's examples by name: `orchard run hardware-check` builds and boots
//! `examples/hardware-check` of the recipes in use, the dev build's copy unless
//! `--data` names a checkout. Its build lands in that copy's
//! `examples/NAME/out/`, so it goes when the copy goes.
use orchard_cache::{Code, Error, Result};
use std::path::{Path, PathBuf};

const DIRECTORY: &str = "examples";

/// A word that can only name an example: no path separator, not `.` or
/// `..`. Anything else, such as `./hardware-check`, is a path.
pub fn is_name(text: &str) -> bool {
    !text.is_empty() && text != "." && text != ".." && !text.contains(['/', '\\'])
}

/// The example `name` in the recipes at `root`.
pub fn find(root: &Path, name: &str) -> Result<PathBuf> {
    let path = root.join(DIRECTORY).join(name);
    if is_name(name) && path.join("init").is_file() {
        return Ok(path);
    }
    let listed = list(root);
    let mut error = Error::new(
        Code::NotFound,
        format!("{name} is neither a directory here nor one of orchard's examples"),
    );
    if !listed.is_empty() {
        let width = listed.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
        let lines: Vec<String> = listed
            .iter()
            .map(|(name, about)| format!("  {name:width$}  {about}").trim_end().to_owned())
            .collect();
        error = error.hint(format!("orchard's examples:\n{}", lines.join("\n")));
    }
    Err(error)
}

/// Every example at `root`, by name, with the first sentence of its README.
pub fn list(root: &Path) -> Vec<(String, String)> {
    let Ok(items) = std::fs::read_dir(root.join(DIRECTORY)) else {
        return Vec::new();
    };
    let mut found: Vec<(String, String)> = items
        .flatten()
        .filter(|item| item.path().join("init").is_file())
        .filter_map(|item| {
            let name = item.file_name().to_str()?.to_owned();
            Some((name, about(&item.path().join("README.md"))))
        })
        .collect();
    found.sort();
    found
}

/// The README's first paragraph after its title, up to the first full stop.
fn about(readme: &Path) -> String {
    let text = std::fs::read_to_string(readme).unwrap_or_default();
    let paragraph: Vec<&str> = text
        .lines()
        .skip_while(|line| line.trim().is_empty() || line.starts_with('#'))
        .take_while(|line| !line.trim().is_empty())
        .map(str::trim)
        .collect();
    let paragraph = paragraph.join(" ");
    match paragraph.find(". ") {
        Some(end) => paragraph[..=end].to_owned(),
        None => paragraph,
    }
}

/// Deletes the example builds in a copy of the recipes that is no longer
/// the one in use: the next run builds the example in the new copy.
pub fn remove_builds(root: &Path) {
    for (name, _) in list(root) {
        let _ = std::fs::remove_dir_all(root.join(DIRECTORY).join(name).join("out"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example(root: &Path, name: &str, readme: &str) {
        let path = root.join(DIRECTORY).join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("init"), "#!/bin/sh\n").unwrap();
        std::fs::write(path.join("README.md"), readme).unwrap();
    }

    #[test]
    fn a_bare_word_is_a_name_and_anything_with_a_separator_a_path() {
        assert!(is_name("hardware-check"));
        for path in [
            "",
            ".",
            "..",
            "./hardware-check",
            "examples/hardware-check",
            "/tmp/x",
        ] {
            assert!(!is_name(path), "{path}");
        }
    }

    #[test]
    fn an_example_is_found_by_name() {
        let root = tempfile::tempdir().unwrap();
        example(
            root.path(),
            "hardware-check",
            "# Hardware check\n\nChecks things.\n",
        );
        assert_eq!(
            find(root.path(), "hardware-check").unwrap(),
            root.path().join("examples/hardware-check")
        );
    }

    #[test]
    fn an_unknown_name_lists_the_examples() {
        let root = tempfile::tempdir().unwrap();
        example(
            root.path(),
            "minimal-boot",
            "# Minimal boot\n\nThe smallest payload. It prints.\n",
        );
        example(
            root.path(),
            "hardware-check",
            "# Hardware check\n\nChecks the\nhardware. More.\n",
        );
        std::fs::create_dir_all(root.path().join("examples/no-init")).unwrap();
        let error = find(root.path(), "nope").unwrap_err().to_string();
        assert!(
            error.contains("nope is neither a directory here nor one of orchard's examples"),
            "{error}"
        );
        assert!(
            error.contains(
                "  hardware-check  Checks the hardware.\n  minimal-boot    The smallest payload."
            ),
            "{error}"
        );
        assert!(!error.contains("no-init"), "{error}");
        assert!(find(root.path(), "../examples/minimal-boot").is_err());
    }

    #[test]
    fn builds_are_removed_and_the_examples_kept() {
        let root = tempfile::tempdir().unwrap();
        example(root.path(), "hardware-check", "");
        let out = root.path().join("examples/hardware-check/out/apple-16k");
        std::fs::create_dir_all(&out).unwrap();
        remove_builds(root.path());
        assert!(!root.path().join("examples/hardware-check/out").exists());
        assert!(root.path().join("examples/hardware-check/init").is_file());
    }
}

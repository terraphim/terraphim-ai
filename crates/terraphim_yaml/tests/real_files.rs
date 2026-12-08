//! Every YAML file in the repository, plus the YAML front matter of the
//! symphony WORKFLOW examples, read by terraphim_yaml and by serde_yaml.

mod common;

use std::path::{Path, PathBuf};

use common::Diff;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate lives at crates/terraphim_yaml")
        .to_path_buf()
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            let skip = matches!(name.as_str(), "target" | "node_modules" | ".git")
                || (name.starts_with('.') && name != ".github" && name != ".gitea");
            if !skip {
                collect(&path, out);
            }
        } else if name.ends_with(".yml") || name.ends_with(".yaml") {
            out.push(path);
        }
    }
}

/// The YAML between the leading `---` lines of a Markdown file.
fn front_matter(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("---\n")?;
    let end = rest.find("\n---")?;
    Some(&rest[..=end])
}

#[test]
fn repository_yaml_files_read_the_same() {
    let root = repo_root();
    let mut files = Vec::new();
    collect(&root, &mut files);
    files.sort();

    let mut diff = Diff::default();
    let mut read = 0usize;
    for path in &files {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        // Multi-document streams (Kubernetes-style files) are outside the
        // single-document API of both libraries; compare them only for
        // agreeing to refuse.
        diff.value(&text);
        read += 1;
    }

    let examples = root.join("crates/terraphim_symphony/examples");
    let mut front = 0usize;
    for entry in std::fs::read_dir(&examples)
        .expect("symphony examples")
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("WORKFLOW-") && name.ends_with(".md") {
            let text = std::fs::read_to_string(entry.path()).unwrap();
            let yaml = front_matter(&text).expect("WORKFLOW example has front matter");
            diff.value(yaml);
            front += 1;
        }
    }

    assert!(
        diff.divergences.is_empty(),
        "{} of {} comparisons diverged:\n{}",
        diff.divergences.len(),
        diff.compared,
        diff.divergences
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
    // The workspace has 43 workflow files and 6 runner fixtures, among
    // others; a much smaller count means the walk went wrong.
    assert!(
        read >= 49,
        "only {read} YAML files found under {}",
        root.display()
    );
    assert!(front >= 4, "only {front} WORKFLOW front matters");
    eprintln!("compared {read} YAML files and {front} front matters");
}

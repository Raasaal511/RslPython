//! Finds source files of a project.

use std::fs;
use std::path::{Path, PathBuf};

/// Lists source files below a directory whose names fit, in alphabetical order.
///
/// Hidden directories and the ones that hold other people's code or build results are skipped.
pub fn find(directory: &Path, fits: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut found = Vec::new();
    collect(directory, fits, &mut found);
    found
}

fn collect(directory: &Path, fits: &dyn Fn(&str) -> bool, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        eprintln!("failed to read {}", directory.display());
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // A link to a directory is not followed, because it may lead back here.
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let skipped = name.starts_with('.') || matches!(&*name, "target" | "node_modules");
            if !skipped {
                collect(&path, fits, found);
            }
        } else if let Some(stem) = name.strip_suffix(".rspy")
            && fits(stem)
        {
            found.push(path);
        }
    }
}

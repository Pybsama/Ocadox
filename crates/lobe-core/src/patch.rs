//! Take part of a run: pick the hunks you want and merge only those.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct FileDiff {
    pub path: String,
    /// Lines before the first hunk (diff --git, index, ---, +++ ...).
    #[serde(skip)]
    pub header: String,
    pub hunks: Vec<String>,
    /// New, deleted, renamed or binary files go all or nothing.
    pub whole: bool,
}

/// Split `git diff` output into files and hunks.
pub fn parse(diff: &str) -> Vec<FileDiff> {
    let mut out: Vec<FileDiff> = vec![];
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            let path = line.trim_end().rsplit_once(" b/").map(|x| x.1.to_string()).unwrap_or_default();
            out.push(FileDiff { path, header: line.to_string(), hunks: vec![], whole: false });
            continue;
        }
        let Some(f) = out.last_mut() else { continue };
        if line.starts_with("@@") {
            f.hunks.push(line.to_string());
        } else if let Some(h) = f.hunks.last_mut() {
            h.push_str(line);
        } else {
            if line.starts_with("new file") || line.starts_with("deleted file") || line.starts_with("rename ") || line.starts_with("Binary files") || line.starts_with("GIT binary patch") {
                f.whole = true;
            }
            f.header.push_str(line);
        }
    }
    out
}

/// A patch holding only the chosen hunks: (path, hunk index). A file marked
/// `whole` is included in full when any of its hunks is chosen (or it has none).
pub fn select(files: &[FileDiff], chosen: &[(String, usize)]) -> String {
    let mut p = String::new();
    for f in files {
        let picks: Vec<usize> = chosen.iter().filter(|(path, _)| *path == f.path).map(|(_, i)| *i).collect();
        if picks.is_empty() {
            continue;
        }
        p.push_str(&f.header);
        if f.whole {
            for h in &f.hunks {
                p.push_str(h);
            }
            continue;
        }
        for (i, h) in f.hunks.iter().enumerate() {
            if picks.contains(&i) {
                p.push_str(h);
            }
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "diff --git a/a.txt b/a.txt\nindex 1..2 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@\n-one\n+ONE\n two\n three\n@@ -10,3 +10,3 @@\n ten\n-eleven\n+ELEVEN\n twelve\ndiff --git a/new.txt b/new.txt\nnew file mode 100644\nindex 0..3\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+hi\n";

    #[test]
    fn split_and_pick() {
        let f = parse(D);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].hunks.len(), 2);
        assert!(f[1].whole);
        let p = select(&f, &[("a.txt".into(), 1)]);
        assert!(p.contains("+ELEVEN") && !p.contains("+ONE") && !p.contains("new.txt"));
        assert!(p.starts_with("diff --git a/a.txt b/a.txt\nindex"));
    }
}

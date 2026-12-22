//! Only Vega decides which checkouts are registered. No filesystem discovery.
use super::{Route, optional::Reader, without_migration_consent};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Debug, Deserialize, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct Location {
    pub project: String,
    pub checkout: PathBuf,
}

#[derive(Debug, Deserialize)]
pub struct Entry {
    #[serde(flatten)]
    pub location: Location,
    pub common_dir: PathBuf,
    pub state: String,
}

#[derive(Deserialize)]
struct Report {
    schema: u32,
    projects: Vec<Entry>,
}

fn parse(bytes: &[u8]) -> Result<Vec<Entry>> {
    let report: Report = serde_json::from_slice(bytes).context("Invalid Vega registry response")?;
    ensure!(
        matches!(report.schema, 1 | 2),
        "Unknown Vega registry schema {}",
        report.schema
    );
    let mut rows = report.projects;
    for row in &rows {
        ensure!(
            !row.location.project.trim().is_empty()
                && row.location.checkout.is_absolute()
                && row.common_dir.is_absolute(),
            "Invalid project or checkout in Vega registry"
        );
    }
    rows.sort_by(|a, b| a.location.cmp(&b.location));
    rows.dedup_by(|a, b| a.location == b.location);
    Ok(rows)
}

pub(crate) struct Inventory {
    pub entries: Vec<Entry>,
    pub current: Option<usize>,
}

fn current(rows: &[Entry], cwd: &Path, common: Option<&Path>) -> Option<usize> {
    if let Some(dir) = common {
        // Match linked worktrees even when they are outside the registered checkout.
        return rows.iter().position(|row| row.common_dir == dir);
    }
    rows.iter()
        .enumerate()
        .filter(|(_, row)| cwd.starts_with(&row.location.checkout))
        .max_by_key(|(_, row)| row.location.checkout.components().count())
        .map(|(i, _)| i)
}

pub(crate) fn load(reader: Reader) -> Result<Inventory> {
    let mut cmd = without_migration_consent("vega");
    cmd.args(["bd", "status", "--json"]);
    let result = reader
        .execute(cmd, &[], Duration::from_secs(15))
        .context("Cannot read Vega registry")?;
    ensure!(
        result.success,
        "vega bd status failed. Check Vega access and press r"
    );
    let entries = parse(&result.stdout)?;
    let Route::Vega(cwd) = &reader.route else {
        unreachable!()
    };
    let mut git = without_migration_consent("git");
    git.current_dir(cwd)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"]);
    let common = reader
        .execute(git, &[], Duration::from_secs(3))
        .ok()
        .filter(|p| p.success)
        .and_then(|p| String::from_utf8(p.stdout).ok())
        .map(|s| PathBuf::from(s.trim_end_matches(['\r', '\n'])));
    let current = current(&entries, cwd, common.as_deref());
    Ok(Inventory { entries, current })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn both_schemas_keep_distinct_clones_and_unhealthy_projects() {
        let root = std::env::current_dir().unwrap();
        let other = root.join("other checkout");
        let entry = |checkout: &Path, state: &str| {
            json!({
                "project":"shared", "checkout":checkout, "common_dir":checkout.join(".git"),
                "state":state, "database":"example",
            })
        };
        for schema in [1, 2] {
            let input = json!({"schema":schema,"projects":[entry(&other,"central_credential"),
                entry(&root,"ok"),entry(&root,"ok")]});
            let rows = parse(&serde_json::to_vec(&input).unwrap()).unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[1].state, "central_credential");
            assert_eq!(current(&rows, &other.join("sub"), None), Some(1));
            assert_eq!(current(&rows, &other, Some(&root.join(".git"))), Some(0));
            assert_eq!(
                current(&rows, &other, Some(&root.join("unregistered/.git"))),
                None
            );
        }
    }

    #[test]
    fn unexpected_registries_cannot_select_an_implicit_checkout() {
        assert!(parse(br#"{"schema":2,"projects":[]}"#).unwrap().is_empty());
        for text in [
            r#"{"schema":3,"projects":[]}"#,
            r#"{"projects":[]}"#,
            r#"{"schema":1,"projects":[{"project":"a","checkout":".","common_dir":".git","state":"ok"}]}"#,
        ] {
            assert!(parse(text.as_bytes()).is_err());
        }
    }
}

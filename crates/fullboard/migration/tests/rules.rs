//! Proof for `fullboard-migration lint`: one test per rule over synthetic
//! migrations, plus the real `crates/fullboard/worker/migrations` set.
//!
//! Every scenario writes a throwaway migration directory under the system temp
//! root and runs the binary, so the assertions cover the CLI contract (exit
//! status, `--json` shape, text report) as well as the schema model.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::Value;

const BINARY: &str = env!("CARGO_BIN_EXE_fullboard-migration");

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "fullboard-lint-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { root: fs::canonicalize(root).unwrap() }
    }

    fn directory(&self, files: &[(&str, &str)]) -> PathBuf {
        let root = self.root.join("migrations");
        fs::create_dir_all(&root).unwrap();
        for (name, sql) in files {
            fs::write(root.join(name), sql).unwrap();
        }
        root
    }

    fn lint(&self, directory: &Path, arguments: &[&str]) -> Output {
        Command::new(BINARY).arg("lint").args(arguments).arg(directory).output().unwrap()
    }

    fn report(&self, directory: &Path) -> (Value, bool) {
        let output = self.lint(directory, &["--json"]);
        let report = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
            panic!("lint did not write a JSON report: {}", String::from_utf8_lossy(&output.stdout))
        });
        (report, output.status.success())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn messages(report: &Value, rule: &str) -> Vec<String> {
    report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["rule"] == rule)
        .map(|finding| finding["message"].as_str().unwrap().to_owned())
        .collect()
}

fn errors(report: &Value) -> usize {
    usize::try_from(report["errors"].as_u64().unwrap()).unwrap()
}

fn warnings(report: &Value) -> usize {
    usize::try_from(report["warnings"].as_u64().unwrap()).unwrap()
}

/// The tenant root. It is a documented `GLOBAL_TABLES` entry, so it needs no
/// `project_id` of its own.
const PROJECTS: &str = "CREATE TABLE platform_projects (\n    id TEXT NOT NULL,\n    PRIMARY KEY (id)\n) STRICT;\n";

/// A tenant table with the canonical key and cascade, plus extra columns.
fn table(name: &str, extra: &str) -> String {
    format!(
        "CREATE TABLE {name} (\n    project_id TEXT NOT NULL,\n    id TEXT NOT NULL,\n{extra}    PRIMARY KEY (project_id, id),\n    FOREIGN KEY (project_id) REFERENCES platform_projects (id) ON DELETE CASCADE\n) STRICT;\n"
    )
}

fn set(name: &str, files: &[(&str, String)]) -> (Scratch, PathBuf) {
    let scratch = Scratch::new(name);
    let owned: Vec<(&str, &str)> = files.iter().map(|(name, sql)| (*name, sql.as_str())).collect();
    let directory = scratch.directory(&owned);
    (scratch, directory)
}

#[test]
fn rules_clean_set_has_no_findings() {
    let (scratch, directory) = set(
        "clean",
        &[
            (
                "0001_platform.sql",
                format!(
                    "{PROJECTS}{}CREATE INDEX platform_users_email ON platform_users (project_id, email);\n",
                    table("platform_users", "    email TEXT NOT NULL,\n")
                ),
            ),
            ("0002_users.sql", "CREATE INDEX platform_users_id ON platform_users (project_id, id);\n".to_owned()),
        ],
    );
    let output = scratch.lint(&directory, &[]);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{text}");
    assert!(text.contains("2 migrations: 0 errors, 0 warnings"), "{text}");
}

#[test]
fn rules_numbering_rejects_duplicates_and_bad_names() {
    let (scratch, directory) = set(
        "numbering",
        &[
            ("0001_platform.sql", PROJECTS.to_owned()),
            ("0001_other.sql", String::new()),
            ("0003_UPPER.sql", String::new()),
            ("2_bad.sql", String::new()),
        ],
    );
    let (report, success) = scratch.report(&directory);
    assert!(!success, "numbering errors must fail the lint");
    assert_eq!(errors(&report), 3);
    let numbering = messages(&report, "numbering");
    assert!(numbering.iter().any(|message| message.contains("migration number 0001 is already used by")), "{numbering:?}");
    assert_eq!(numbering.iter().filter(|message| message.contains("NNNN_lower_snake_case.sql")).count(), 2, "{numbering:?}");
}

#[test]
fn rules_strict_requires_the_table_modifier() {
    let (scratch, directory) = set(
        "strict",
        &[(
            "0001_platform.sql",
            format!(
                "{PROJECTS}CREATE TABLE platform_users (\n    project_id TEXT NOT NULL,\n    id TEXT NOT NULL,\n    PRIMARY KEY (project_id, id),\n    FOREIGN KEY (project_id) REFERENCES platform_projects (id) ON DELETE CASCADE\n);\nCREATE VIRTUAL TABLE platform_users_search USING fts5(email);\n"
            ),
        )],
    );
    let (report, success) = scratch.report(&directory);
    assert!(!success);
    assert_eq!(errors(&report), 1, "{report}");
    let strict = messages(&report, "strict");
    assert_eq!(strict.len(), 1, "{strict:?}");
    assert!(strict[0].contains("platform_users is not STRICT"), "{strict:?}");
}

#[test]
fn rules_project_scope_checks_the_tenant_key() {
    let (scratch, directory) = set(
        "scope",
        &[(
            "0001_platform.sql",
            format!(
                "{PROJECTS}CREATE TABLE platform_orphan (\n    id TEXT NOT NULL,\n    PRIMARY KEY (id)\n) STRICT;\nCREATE TABLE platform_users_bad_key (\n    project_id TEXT NOT NULL,\n    id TEXT NOT NULL,\n    PRIMARY KEY (id),\n    FOREIGN KEY (project_id) REFERENCES platform_projects (id) ON DELETE CASCADE\n) STRICT;\nCREATE TABLE platform_users_no_fk (\n    project_id TEXT NOT NULL,\n    id TEXT NOT NULL,\n    PRIMARY KEY (project_id, id)\n) STRICT;\nCREATE TABLE platform_outbox (\n    project_id TEXT NOT NULL,\n    id INTEGER PRIMARY KEY\n) STRICT;\n"
            ),
        )],
    );
    let (report, success) = scratch.report(&directory);
    assert!(!success);
    let scope = messages(&report, "project-scope");
    assert_eq!(scope.len(), 3, "{scope:?}");
    assert!(scope.iter().any(|message| message.contains("platform_orphan has no project_id")), "{scope:?}");
    assert!(scope.iter().any(|message| message.contains("no index leads with it")), "{scope:?}");
    assert!(scope.iter().any(|message| message.contains("no foreign key that carries it")), "{scope:?}");
    assert!(!scope.iter().any(|message| message.contains("platform_outbox")), "{scope:?}");
}

#[test]
fn rules_foreign_keys_check_targets_keys_and_indexes() {
    let (scratch, directory) = set(
        "foreign-key",
        &[(
            "0001_platform.sql",
            format!(
                "{PROJECTS}{}CREATE TABLE platform_tokens (\n    project_id TEXT NOT NULL,\n    id TEXT NOT NULL,\n    user_id TEXT NOT NULL,\n    PRIMARY KEY (project_id, id),\n    FOREIGN KEY (project_id) REFERENCES platform_projects (id) ON DELETE CASCADE,\n    FOREIGN KEY (user_id) REFERENCES platform_users (id)\n) STRICT;\nCREATE TABLE platform_bad_target (\n    project_id TEXT NOT NULL,\n    id TEXT NOT NULL,\n    user_id TEXT NOT NULL,\n    PRIMARY KEY (project_id, id),\n    FOREIGN KEY (project_id) REFERENCES platform_projects (id) ON DELETE CASCADE,\n    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, missing) ON DELETE CASCADE\n) STRICT;\nCREATE TABLE platform_orphan_fk (\n    project_id TEXT NOT NULL,\n    id TEXT NOT NULL,\n    PRIMARY KEY (project_id, id),\n    FOREIGN KEY (project_id) REFERENCES platform_projects (id) ON DELETE CASCADE,\n    FOREIGN KEY (project_id) REFERENCES platform_missing (id) ON DELETE CASCADE\n) STRICT;\n",
                table("platform_users", "    email TEXT NOT NULL,\n")
            ),
        )],
    );
    let (report, success) = scratch.report(&directory);
    assert!(!success);
    let errors = messages(&report, "foreign-key");
    assert!(errors.iter().any(|message| message.contains("platform_missing, which no migration creates")), "{errors:?}");
    assert!(errors.iter().any(|message| message.contains("not a primary key or unique key")), "{errors:?}");
    let warnings = messages(&report, "index");
    assert!(warnings.iter().any(|message| message.contains("no leading index")), "{warnings:?}");
    let references = messages(&report, "foreign-key");
    assert!(references.iter().any(|message| message.contains("without project_id")), "{references:?}");
    assert!(references.iter().any(|message| message.contains("no ON DELETE action")), "{references:?}");
}

#[test]
fn rules_unique_requires_the_project_prefix() {
    let (scratch, directory) = set(
        "unique",
        &[
            (
                "0001_platform.sql",
                format!(
                    "{PROJECTS}{}CREATE UNIQUE INDEX platform_users_email ON platform_users (project_id, email);\nCREATE UNIQUE INDEX platform_users_email_global ON platform_users (email);\n",
                    table("platform_users", "    email TEXT NOT NULL,\n")
                ),
            ),
            (
                "0002_tokens.sql",
                format!(
                    "{}CREATE UNIQUE INDEX platform_file_tokens_legacy_ids ON platform_file_tokens (id);\n",
                    table("platform_file_tokens", "")
                ),
            ),
        ],
    );
    let (report, success) = scratch.report(&directory);
    assert!(!success);
    let unique = messages(&report, "unique");
    assert_eq!(unique.len(), 1, "{unique:?}");
    assert!(unique[0].contains("platform_users_email_global"), "{unique:?}");
    assert!(!unique.iter().any(|message| message.contains("legacy_ids")), "{unique:?}");
}

#[test]
fn rules_secret_rejects_literals_and_clear_columns() {
    let (scratch, directory) = set(
        "secret",
        &[(
            "0001_platform.sql",
            format!(
                "{PROJECTS}{}{}{}INSERT INTO platform_users (project_id, id) VALUES ('project', 'ghp_0123456789abcdefghij');\n",
                table("platform_webhooks", "    secret TEXT NOT NULL,\n    http_pass TEXT NOT NULL DEFAULT '',\n"),
                table("platform_transfers", "    secret TEXT NOT NULL,\n"),
                table("platform_users", "    secret TEXT NOT NULL DEFAULT 'hunter2',\n"),
            ),
        )],
    );
    let (report, success) = scratch.report(&directory);
    assert!(!success);
    let secret = messages(&report, "secret");
    assert!(secret.iter().any(|message| message.contains("platform_transfers.secret")), "{secret:?}");
    assert!(secret.iter().any(|message| message.contains("non-empty literal default")), "{secret:?}");
    assert!(secret.iter().any(|message| message.contains("a GitHub token")), "{secret:?}");
    assert!(!secret.iter().any(|message| message.contains("platform_webhooks")), "the sealed webhook columns are documented: {secret:?}");
}

#[test]
fn rules_destructive_warns_about_data_loss() {
    let (scratch, directory) = set(
        "destructive",
        &[
            (
                "0001_platform.sql",
                format!("{PROJECTS}{}", table("platform_users", "    email TEXT NOT NULL,\n")),
            ),
            (
                "0002_cleanup.sql",
                "ALTER TABLE platform_users DROP COLUMN email;\nDELETE FROM platform_users;\nINSERT OR REPLACE INTO platform_users (project_id, id) VALUES ('project', 'user');\nDROP TABLE platform_users;\n"
                    .to_owned(),
            ),
        ],
    );
    let output = scratch.lint(&directory, &[]);
    assert!(output.status.success(), "destructive DDL is a warning: {}", String::from_utf8_lossy(&output.stdout));
    let (report, _) = scratch.report(&directory);
    let destructive = messages(&report, "destructive");
    assert_eq!(destructive.len(), 4, "{destructive:?}");
    assert!(destructive.iter().any(|message| message.contains("DROP COLUMN email")), "{destructive:?}");
    assert!(destructive.iter().any(|message| message.contains("DELETE without WHERE")), "{destructive:?}");
    assert!(destructive.iter().any(|message| message.contains("INSERT OR REPLACE")), "{destructive:?}");
    assert!(destructive.iter().any(|message| message.contains("without recreating it")), "{destructive:?}");
}

#[test]
fn rules_replay_rejects_redefinitions_and_reports_rebuilds() {
    let rebuilt = format!(
        "{PROJECTS}{}",
        table("platform_users", "    email TEXT NOT NULL,\n")
    );
    let (scratch, directory) = set(
        "replay",
        &[
            (
                "0001_platform.sql",
                format!("{rebuilt}CREATE INDEX platform_users_email ON platform_users (project_id, email);\n"),
            ),
            (
                "0002_rebuild.sql",
                format!("DROP TABLE platform_users;\n{}", table("platform_users", "    email TEXT NOT NULL,\n")),
            ),
            ("0003_late.sql", "CREATE INDEX platform_users_id ON platform_users (project_id, id);\n".to_owned()),
        ],
    );
    let output = scratch.lint(&directory, &[]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    let (report, _) = scratch.report(&directory);
    let replay = messages(&report, "replay");
    assert!(
        replay.iter().any(|message| message.contains("does not recreate index platform_users_email created by 0001")),
        "{replay:?}"
    );
    assert!(
        replay.iter().any(|message| message.contains("predates index platform_users_id added by 0003_late.sql")),
        "{replay:?}"
    );
    assert!(messages(&report, "destructive").is_empty(), "a rebuild is not a destructive drop");

    let (scratch, directory) = set(
        "duplicate",
        &[
            (
                "0001_platform.sql",
                format!("{rebuilt}CREATE INDEX platform_users_email ON platform_users (project_id, email);\n"),
            ),
            ("0002_again.sql", "CREATE INDEX platform_users_email ON platform_users (project_id, email);\n".to_owned()),
        ],
    );
    let (report, success) = scratch.report(&directory);
    assert!(!success);
    let replay = messages(&report, "replay");
    assert!(replay.iter().any(|message| message.contains("creates index platform_users_email which already exists")), "{replay:?}");
}

#[test]
fn rules_index_covers_sweep_columns() {
    let (scratch, directory) = set(
        "sweep",
        &[(
            "0001_platform.sql",
            format!("{PROJECTS}{}", table("platform_sessions", "    expires_at_ms INTEGER NOT NULL,\n")),
        )],
    );
    let (report, _) = scratch.report(&directory);
    let index = messages(&report, "index");
    assert!(index.iter().any(|message| message.contains("no index led by expires_at_ms")), "{index:?}");

    let (scratch, directory) = set(
        "sweep-indexed",
        &[(
            "0001_platform.sql",
            format!(
                "{PROJECTS}{}CREATE INDEX platform_sessions_expiry ON platform_sessions (expires_at_ms);\n",
                table("platform_sessions", "    expires_at_ms INTEGER NOT NULL,\n")
            ),
        )],
    );
    let (report, success) = scratch.report(&directory);
    assert!(success, "{report}");
    assert!(messages(&report, "index").is_empty(), "{report}");
}

#[test]
fn rules_report_json_and_exit_status() {
    let (scratch, directory) = set("json", &[("0001_platform.sql", PROJECTS.to_owned())]);
    let output = scratch.lint(&directory, &[]);
    assert!(output.status.success());
    let (report, success) = scratch.report(&directory);
    assert!(success);
    assert_eq!(report["migrations"], 1);
    assert_eq!(report["errors"], 0);
    assert_eq!(report["warnings"], 0);
    assert!(report["findings"].as_array().unwrap().is_empty());

    let (scratch, directory) = set("json-error", &[("not_a_migration.sql", PROJECTS.to_owned())]);
    let output = scratch.lint(&directory, &["--json"]);
    assert!(!output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["errors"], 1);
    assert!(errors(&report) == 1 && warnings(&report) == 0);
}

#[test]
fn rules_honour_the_allow_directive() {
    let (scratch, directory) = set(
        "allow",
        &[
            (
                "0001_platform.sql",
                format!("{PROJECTS}{}", table("platform_users", "    email TEXT NOT NULL,\n")),
            ),
            (
                "0002_cleanup.sql",
                "-- fullboard-lint: allow destructive\nDELETE FROM platform_users;\n".to_owned(),
            ),
        ],
    );
    let (report, success) = scratch.report(&directory);
    assert!(success, "{report}");
    assert!(messages(&report, "destructive").is_empty(), "{report}");
}

#[test]
fn rules_reject_d1_unsupported_statements() {
    let (scratch, directory) = set(
        "d1",
        &[("0001_platform.sql", format!("{PROJECTS}PRAGMA foreign_keys = ON;\n"))],
    );
    let (report, success) = scratch.report(&directory);
    assert!(!success);
    let d1 = messages(&report, "d1");
    assert_eq!(d1.len(), 1, "{d1:?}");
    assert!(d1[0].contains("PRAGMA"), "{d1:?}");
}

#[test]
fn rules_enforce_the_d1_limits() {
    let mut wide = String::from("CREATE TABLE platform_wide (\n    project_id TEXT NOT NULL,\n");
    for column in 0..100 {
        wide.push_str(&format!("    column_{column} TEXT,\n"));
    }
    wide.push_str(
        "    PRIMARY KEY (project_id),\n    FOREIGN KEY (project_id) REFERENCES platform_projects (id) ON DELETE CASCADE\n) STRICT;\n",
    );
    let huge = format!(
        "INSERT INTO platform_users (project_id, id) VALUES ('project', '{}');\n",
        "a".repeat(101_000)
    );
    let (scratch, directory) = set(
        "limits",
        &[
            ("0001_platform.sql", format!("{PROJECTS}{}{wide}", table("platform_users", "    email TEXT NOT NULL,\n"))),
            ("0002_huge.sql", huge),
        ],
    );
    let (report, success) = scratch.report(&directory);
    assert!(!success);
    let limits = messages(&report, "limits");
    assert_eq!(limits.len(), 2, "{limits:?}");
    assert!(limits.iter().any(|message| message.contains("D1 limits a table to 100")), "{limits:?}");
    assert!(limits.iter().any(|message| message.contains("D1 rejects a statement over 100000 bytes")), "{limits:?}");
}

/// Lint the real, current migration set. Numbering is the one rule the set may
/// legitimately still fail on (the repository owns the file names); every other
/// rule must report warnings only. The duplicate count is recomputed here, so
/// the assertion follows the tree instead of pinning a snapshot.
#[test]
fn rules_real_migration_set_is_consistent() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../worker/migrations");
    let (scratch, _) = set("real", &[]);
    let output = scratch.lint(&directory, &["--json"]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!("lint did not write a JSON report: {}", String::from_utf8_lossy(&output.stdout))
    });

    let mut files = 0usize;
    let mut numbers: BTreeMap<u32, String> = BTreeMap::new();
    let mut duplicates = Vec::new();
    for entry in fs::read_dir(&directory).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if !name.ends_with(".sql") {
            continue;
        }
        files += 1;
        let number: u32 = name[..4].parse().unwrap();
        if let Some(first) = numbers.insert(number, name.clone()) {
            duplicates.push((first, name));
        }
    }
    assert_eq!(usize::try_from(report["migrations"].as_u64().unwrap()).unwrap(), files);
    let numbering = messages(&report, "numbering");
    assert_eq!(numbering.len(), duplicates.len(), "{numbering:?}");
    for (first, second) in &duplicates {
        assert!(
            numbering.iter().any(|message| message.contains(first) && message.contains(second)),
            "the duplicate {first}/{second} is not reported: {numbering:?}"
        );
    }
    for finding in report["findings"].as_array().unwrap() {
        if finding["severity"] == "error" {
            assert_eq!(finding["rule"], "numbering", "unexpected error in the real set: {finding}");
        }
    }
    assert!(
        warnings(&report) > 0,
        "the lint must keep reporting the known soft spots (FK indexes, sweeps, rebuilds): {report}"
    );
    assert_eq!(output.status.success(), errors(&report) == 0);
}
//! What a table's copy already holds, and what the stream must still apply
//! to it: schema changes and renames around a copy, renumbered logs, and
//! statements read twice. Every case compares the mirror with the source, or
//! accepts a table that is flagged for a recopy: a wrong table that reads as
//! healthy is what none of them may leave.

use std::{collections::BTreeSet, fmt::Write as _, path::PathBuf};

use pintail_cdc::{Own, ProbeStart, store_live_probe};
use pintail_poll::{CdcReconcileScope, PollTarget, run_cdc_reconciliation};
use pintail_snapshot::{
    SnapshotError, SnapshotPosition, SnapshotProgress, SnapshotResult, run_snapshot_with_progress,
};

use super::{
    BTreeMap, CdcError, CdcOptions, CdcResult, CdcTarget, Connection, DATABASE_ID, MetaStore,
    MysqlContainer, Opts, Pool, ProbeReport, Relay, SnapshotOptions, SnapshotTarget, StoreOptions,
    TableStore, Value, probe, run_cdc,
};

const NOW: &str = "2026-12-22T00:00:00Z";

/// A mirror kept the way the supervisor keeps one: each cycle opens the
/// tables the stored probe and the control plane name.
struct Mirror {
    mysql: MysqlContainer,
    pool: Pool,
    metadata_path: PathBuf,
    root: PathBuf,
    _workspace: tempfile::TempDir,
}

impl Mirror {
    async fn of(schema: &str) -> Self {
        let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
        Self::on(mysql, schema).await
    }

    async fn on(mysql: MysqlContainer, schema: &str) -> Self {
        mysql
            .query_batch(&format!(
                "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail';\
                 GRANT SELECT, RELOAD, LOCK TABLES, REPLICATION SLAVE, REPLICATION CLIENT \
                   ON *.* TO 'pintail'@'%';{schema}"
            ))
            .expect("source schema");
        let pool = super::source_pool(Opts::from_url(&mysql.dsn()).expect("DSN"));
        let workspace = tempfile::tempdir().expect("workspace");
        let mirror = Self {
            metadata_path: workspace.path().join("pintail-meta.db"),
            root: workspace.path().join("tables"),
            _workspace: workspace,
            mysql,
            pool,
        };
        mirror
            .metadata()
            .upsert_database(DATABASE_ID, "app", mirror.mysql.dsn().as_bytes(), NOW)
            .expect("register the source");
        let report = mirror.probe().await;
        mirror
            .metadata()
            .update_database_probe(
                DATABASE_ID,
                &serde_json::to_string(&report).expect("probe JSON"),
                "cdc",
                NOW,
            )
            .expect("the mode");
        mirror.copy_everything().await;
        mirror
    }

    fn metadata(&self) -> MetaStore {
        MetaStore::open(&self.metadata_path).expect("metadata")
    }

    fn source(&self, sql: &str) -> String {
        self.mysql.query_batch(sql).expect(sql)
    }

    async fn probe(&self) -> ProbeReport {
        probe(&self.pool, "app").await.expect("probe")
    }

    fn store_probe(&self, report: &ProbeReport) {
        self.metadata()
            .refresh_database_probe_json(
                DATABASE_ID,
                &serde_json::to_string(report).expect("probe JSON"),
                NOW,
            )
            .expect("store the probe");
    }

    /// Copies `tables` of `report` from nothing, as every copy starts.
    async fn copy(
        &self,
        report: &ProbeReport,
        tables: &[&str],
    ) -> Result<SnapshotResult, SnapshotError> {
        self.copy_watched(report, tables, |_| {}).await
    }

    /// [`Self::copy`], table after table in name order, with `watch` called
    /// after each chunk while the tables after it are still to be read.
    async fn copy_watched(
        &self,
        report: &ProbeReport,
        tables: &[&str],
        watch: impl Fn(SnapshotProgress) + Send + Sync + 'static,
    ) -> Result<SnapshotResult, SnapshotError> {
        for table in tables {
            let directory = pintail_store::table_directory(&self.root, table);
            let _absent = std::fs::remove_dir_all(directory);
        }
        self.copy_on(report, tables, SnapshotOptions::default(), watch)
            .await
    }

    /// A copy into the stores as they are: from nothing where there are none,
    /// and otherwise on from what an earlier attempt left.
    async fn copy_on(
        &self,
        report: &ProbeReport,
        tables: &[&str],
        options: SnapshotOptions,
        watch: impl Fn(SnapshotProgress) + Send + Sync + 'static,
    ) -> Result<SnapshotResult, SnapshotError> {
        self.copy_through(&self.pool, report, tables, options, watch)
            .await
    }

    /// [`Self::copy_on`], over the connections of `pool`.
    async fn copy_through(
        &self,
        pool: &Pool,
        report: &ProbeReport,
        tables: &[&str],
        options: SnapshotOptions,
        watch: impl Fn(SnapshotProgress) + Send + Sync + 'static,
    ) -> Result<SnapshotResult, SnapshotError> {
        let targets = report
            .tables
            .iter()
            .filter(|table| tables.contains(&table.name.as_str()))
            .map(|table| {
                let store = TableStore::open(
                    pintail_store::table_directory(&self.root, &table.name),
                    table.table_schema().expect("schema"),
                    StoreOptions::default(),
                )
                .expect("store");
                SnapshotTarget::new(table.clone(), store).expect("target")
            })
            .collect();
        run_snapshot_with_progress(
            pool,
            &self.metadata_path,
            DATABASE_ID,
            report,
            targets,
            SnapshotOptions {
                workers: 1,
                ..options
            },
            watch,
        )
        .await
    }

    async fn copy_everything(&self) {
        let report = self.probe().await;
        self.store_probe(&report);
        let names = report
            .tables
            .iter()
            .map(|table| table.name.as_str())
            .collect::<Vec<_>>();
        self.copy(&report, &names).await.expect("full copy");
    }

    /// Copies one table of a live database, as the repair of a flagged one
    /// does, from a probe taken when `report` was.
    async fn recopy(&self, report: &ProbeReport, table: &str) -> Result<(), SnapshotError> {
        self.metadata()
            .supersede_table_generation(DATABASE_ID, table, false)
            .expect("the old copy goes");
        self.store_probe(report);
        let copied = self.copy(report, &[table]).await?;
        let metadata = self.metadata();
        match &copied.captured_position {
            SnapshotPosition::Gtid {
                file: Some(file),
                position: Some(position),
                ..
            }
            | SnapshotPosition::FilePosition { file, position } => metadata
                .set_setting(
                    &pintail_cdc::snapshot_fence_key(DATABASE_ID, table),
                    &format!("{file}:{position}"),
                )
                .expect("fence"),
            // The copy recorded what the source did say.
            SnapshotPosition::Gtid { .. } => {}
            SnapshotPosition::Unavailable => panic!("the source named no position"),
        }
        metadata
            .finish_table_resnapshot(DATABASE_ID, table, "streaming")
            .expect("finish the copy");
        Ok(())
    }

    fn open(&self) -> (ProbeReport, Vec<CdcTarget>) {
        self.open_matching(|_| true)
    }

    /// [`Self::open`], of the tables `keep` names only: a table set aside
    /// for a copy may no longer open under the stored probe.
    fn open_matching(&self, keep: impl Fn(&str) -> bool) -> (ProbeReport, Vec<CdcTarget>) {
        let metadata = self.metadata();
        let stored = metadata
            .database(DATABASE_ID)
            .expect("database")
            .expect("database row")
            .probe_json
            .expect("stored probe");
        let report: ProbeReport = serde_json::from_str(&stored).expect("probe");
        let tracked = metadata
            .tables(DATABASE_ID)
            .expect("tables")
            .into_iter()
            .filter(|table| table.orphaned_at.is_none() && keep(&table.name))
            .map(|table| table.name)
            .collect::<Vec<_>>();
        let targets = report
            .tables
            .iter()
            .filter(|table| tracked.contains(&table.name))
            .map(|table| {
                CdcTarget::open_tracked(
                    &self.metadata_path,
                    DATABASE_ID,
                    table.clone(),
                    pintail_store::table_directory(&self.root, &table.name),
                    StoreOptions::default(),
                )
                .expect("tracked target")
            })
            .collect();
        (report, targets)
    }

    async fn try_cycle(&self) -> Result<Vec<CdcTarget>, CdcError> {
        self.try_cycle_with(true).await.map(|result| result.targets)
    }

    async fn try_cycle_with(&self, auto_include: bool) -> Result<CdcResult, CdcError> {
        let (report, targets) = self.open();
        Box::pin(run_cdc(
            &self.pool,
            &self.metadata_path,
            DATABASE_ID,
            &report,
            targets,
            CdcOptions {
                blocking: false,
                new_table_root: Some(self.root.clone()),
                auto_include_new_tables: auto_include,
                ..CdcOptions::default()
            },
        ))
        .await
    }

    /// The mirror has no place in the log of the server that answers, as after
    /// a failover to another one: that its log is another one is no news.
    fn stands_nowhere(&self) {
        self.metadata()
            .set_source_mark(pintail_meta::SourceMark::Place, DATABASE_ID, None)
            .expect("no place");
    }

    async fn cycle(&self) {
        self.try_cycle().await.expect("catch-up");
    }

    /// The states of the tables that are mirrored and not set aside.
    fn states(&self) -> BTreeMap<String, String> {
        self.metadata()
            .tables(DATABASE_ID)
            .expect("tables")
            .into_iter()
            .filter(|table| table.orphaned_at.is_none())
            .map(|table| (table.name, table.state))
            .collect()
    }

    fn flagged(&self, table: &str) -> bool {
        self.states()
            .get(table)
            .is_some_and(|state| state == "needs_resync")
    }

    fn mirrored(&self, table: &str) -> Vec<String> {
        let (_, targets) = self.open_matching(|name| name == table);
        let target = targets
            .iter()
            .find(|target| target.source().name == table)
            .unwrap_or_else(|| panic!("{table} is not mirrored: {:?}", self.states()));
        let mut rows = target
            .store()
            .snapshot()
            .scan()
            .expect("scan")
            .iter()
            .map(|row| {
                row.values()
                    .iter()
                    .map(|value| match value {
                        Value::Null => "NULL".to_owned(),
                        Value::Int64(value) => value.to_string(),
                        Value::UInt64(value) => value.to_string(),
                        Value::Utf8(value) => value.clone(),
                        other => format!("{other:?}"),
                    })
                    .collect::<Vec<_>>()
                    .join("\t")
            })
            .collect::<Vec<_>>();
        rows.sort();
        rows
    }

    /// `table` reads as the source's, and is not set aside.
    fn assert_exact(&self, table: &str) {
        assert!(
            !self.flagged(table),
            "{table} was set aside: {:?}",
            self.metadata()
                .tables(DATABASE_ID)
                .expect("tables")
                .into_iter()
                .find(|record| record.name == table)
                .and_then(|record| record.last_error)
        );
        let mut expected = self
            .source(&format!("SELECT * FROM {table};"))
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        expected.sort();
        assert_eq!(self.mirrored(table), expected, "{table}");
    }

    fn checkpoint(&self) -> pintail_meta::SnapshotCheckpointRecord {
        self.metadata()
            .snapshot_checkpoint(DATABASE_ID)
            .expect("read the checkpoint")
            .expect("a checkpoint")
    }

    /// Runs a cycle whose checkpoints cannot be stored, as one that dies
    /// before it could store them: everything it did before that stays.
    async fn cycle_dying_before_its_checkpoint(&self) {
        let control = Connection::open(&self.metadata_path).expect("control plane");
        control
            .execute_batch(
                "CREATE TRIGGER no_checkpoint BEFORE UPDATE ON checkpoints \
                 BEGIN SELECT RAISE(ABORT, 'the process died here'); END",
            )
            .expect("arm");
        let died = self.try_cycle().await.err().expect("the cycle ended");
        assert!(
            format!("{died:?}").contains("the process died here"),
            "{died:?}"
        );
        control
            .execute_batch("DROP TRIGGER no_checkpoint")
            .expect("disarm");
    }

    fn fence(&self, table: &str) -> Option<String> {
        self.metadata()
            .setting(&pintail_cdc::snapshot_fence_key(DATABASE_ID, table))
            .expect("fence")
    }

    /// The source starts its logs over at `number`, and keeps its history:
    /// what a restore, or a failover to a replica, looks like from here.
    fn renumber_logs(&self, number: u32) {
        let executed = self
            .source("SELECT REPLACE(@@GLOBAL.gtid_executed, '\\n', '');")
            .trim()
            .to_owned();
        self.source(&format!(
            "RESET BINARY LOGS AND GTIDS TO {number}; SET GLOBAL gtid_purged = '{executed}';"
        ));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_copy_of_a_table_that_changed_since_its_probe_is_refused() {
    let mirror = Mirror::of(
        "CREATE TABLE item (id INT PRIMARY KEY, grade ENUM('p','q'));\
         CREATE TABLE pair (id INT PRIMARY KEY, a INT, b INT);\
         INSERT INTO item VALUES (1,'p'),(2,'q'); INSERT INTO pair VALUES (1,10,20);",
    )
    .await;
    let before = mirror.probe().await;
    mirror.source(
        "ALTER TABLE item MODIFY grade ENUM('z','p','q');\
         ALTER TABLE pair MODIFY b INT AFTER id;",
    );
    for table in ["item", "pair"] {
        let refused = mirror.recopy(&before, table).await;
        // Whatever the copy said, no later row may land wrong unnoticed.
        mirror.source(
            "REPLACE INTO item VALUES (50,'p'); REPLACE INTO pair (id,a,b) VALUES (50,1,2);",
        );
        mirror.cycle().await;
        assert!(
            refused.is_err() && mirror.flagged(table),
            "{table} was copied in a shape it no longer had: {:?}",
            mirror.mirrored(table)
        );
        let now = mirror.probe().await;
        mirror
            .recopy(&now, table)
            .await
            .expect("copy from a fresh probe");
        mirror.source(
            "REPLACE INTO item VALUES (51,'q'); REPLACE INTO pair (id,a,b) VALUES (51,3,4);",
        );
        mirror.cycle().await;
        mirror.assert_exact(table);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_name_rotated_while_the_mirror_was_down_keeps_every_generation() {
    let mirror = Mirror::of("CREATE TABLE anchor (id INT PRIMARY KEY);").await;
    mirror.source(
        "CREATE TABLE trail (id INT PRIMARY KEY, line VARCHAR(20)); INSERT INTO trail VALUES (1,'first');\
         RENAME TABLE trail TO trail_1;\
         CREATE TABLE trail (id INT PRIMARY KEY, line VARCHAR(20)); INSERT INTO trail VALUES (1,'second');\
         INSERT INTO trail_1 VALUES (2,'late');\
         RENAME TABLE trail_1 TO trail_2, trail TO trail_1;\
         CREATE TABLE trail (id INT PRIMARY KEY, line VARCHAR(20)); INSERT INTO trail VALUES (1,'third');",
    );
    mirror.cycle().await;
    for table in ["trail", "trail_1", "trail_2"] {
        mirror.assert_exact(table);
    }
    mirror.source("INSERT INTO trail VALUES (9,'live'); INSERT INTO trail_1 VALUES (9,'live');");
    mirror.cycle().await;
    for table in ["trail", "trail_1", "trail_2"] {
        mirror.assert_exact(table);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_swap_read_after_one_side_was_copied_again_leaves_both_right() {
    let mirror = Mirror::of(
        "CREATE TABLE live (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO live VALUES (1,'was live');\
         CREATE TABLE spare (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO spare VALUES (1,'was spare');",
    )
    .await;
    for copied in ["live", "spare"] {
        mirror.source("RENAME TABLE live TO between_names, spare TO live, between_names TO spare;");
        let now = mirror.probe().await;
        mirror.recopy(&now, copied).await.expect("recopy");
        mirror.cycle().await;
        mirror.assert_exact("live");
        mirror.assert_exact("spare");
        assert_eq!(
            mirror.states().into_keys().collect::<Vec<_>>(),
            ["live", "spare"],
            "the name between is nobody's"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_drop_the_copy_was_made_after_does_not_set_the_copy_aside() {
    let mirror = Mirror::of(
        "CREATE TABLE anchor (id INT PRIMARY KEY);\
         CREATE TABLE remade (id INT PRIMARY KEY, v INT); INSERT INTO remade VALUES (1,1);",
    )
    .await;
    mirror.source(
        "DROP TABLE remade; CREATE TABLE remade (id INT PRIMARY KEY, v INT); INSERT INTO remade VALUES (2,2);",
    );
    let now = mirror.probe().await;
    mirror.recopy(&now, "remade").await.expect("recopy");
    let (report, targets) = mirror.open();
    run_cdc(
        &mirror.pool,
        &mirror.metadata_path,
        DATABASE_ID,
        &report,
        targets,
        CdcOptions {
            blocking: false,
            auto_include_new_tables: false,
            new_table_root: Some(mirror.root.clone()),
            ..CdcOptions::default()
        },
    )
    .await
    .expect("catch-up");
    mirror.assert_exact("remade");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_statement_read_twice_does_not_swap_two_tables_back() {
    let mirror = Mirror::of(
        "CREATE TABLE live (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO live VALUES (1,'was live');\
         CREATE TABLE spare (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO spare VALUES (1,'was spare');\
         CREATE TABLE lone (id INT PRIMARY KEY, v INT); INSERT INTO lone VALUES (1,1);",
    )
    .await;
    for statement in [
        "RENAME TABLE live TO between_names, spare TO live, between_names TO spare;",
        "RENAME TABLE lone TO alone;",
    ] {
        mirror.source(statement);
        mirror.cycle_dying_before_its_checkpoint().await;
        mirror.cycle().await;
    }
    for table in ["live", "spare", "alone"] {
        mirror.assert_exact(table);
    }
    assert_eq!(mirror.states().len(), 3, "{:?}", mirror.states());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_quiet_tables_fence_does_not_hide_its_changes_after_the_logs_are_renumbered() {
    let mirror = Mirror::of(
        "CREATE TABLE quiet (id INT PRIMARY KEY, v INT); INSERT INTO quiet VALUES (1,1);\
         CREATE TABLE busy (id INT PRIMARY KEY); FLUSH BINARY LOGS; FLUSH BINARY LOGS; FLUSH BINARY LOGS;",
    )
    .await;
    mirror.source("INSERT INTO busy VALUES (1);");
    let now = mirror.probe().await;
    mirror.recopy(&now, "quiet").await.expect("recopy");
    assert!(mirror.fence("quiet").is_some());
    // The stream has not reached the copy when the server is replaced. The
    // new one numbers its files from one, and has the same transactions.
    let applied = mirror.checkpoint().gtid_set.expect("a GTID set");
    let missing = mirror
        .source(&format!(
            "SELECT GTID_SUBTRACT(@@GLOBAL.gtid_executed, '{applied}');"
        ))
        .trim()
        .to_owned();
    let (server, numbers) = missing.split_once(':').expect("transactions to come");
    let (first, last) = numbers.split_once('-').unwrap_or((numbers, numbers));
    mirror.source(&format!(
        "RESET BINARY LOGS AND GTIDS TO 1; SET GLOBAL gtid_purged = '{applied}';"
    ));
    for number in first.parse::<u64>().expect("first")..=last.parse().expect("last") {
        mirror.source(&format!(
            "SET gtid_next = '{server}:{number}'; BEGIN; COMMIT; SET gtid_next = 'AUTOMATIC';"
        ));
    }
    mirror.source(
        "INSERT INTO quiet VALUES (2,2); TRUNCATE TABLE quiet; INSERT INTO quiet VALUES (3,3);",
    );
    mirror.cycle().await;
    mirror.assert_exact("quiet");
    assert_eq!(mirror.fence("quiet"), None, "passed, so gone");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_fence_goes_once_the_checkpoint_has_passed_it_without_a_row_of_its_table() {
    let mirror = Mirror::of(
        "CREATE TABLE quiet (id INT PRIMARY KEY, v INT); INSERT INTO quiet VALUES (1,1);\
         CREATE TABLE busy (id INT PRIMARY KEY);",
    )
    .await;
    mirror.source("INSERT INTO busy VALUES (1);");
    let now = mirror.probe().await;
    mirror.recopy(&now, "quiet").await.expect("recopy");
    mirror.source("INSERT INTO busy VALUES (2);");
    mirror.cycle().await;
    assert_eq!(mirror.fence("quiet"), None);
    mirror.assert_exact("busy");
    // One left behind the checkpoint - the process died before it could
    // remove it, or an earlier release never did - goes when a stream opens.
    mirror
        .metadata()
        .set_setting(
            &pintail_cdc::snapshot_fence_key(DATABASE_ID, "quiet"),
            "mysql-bin.000002:4",
        )
        .expect("an old fence");
    mirror.cycle().await;
    assert_eq!(mirror.fence("quiet"), None);
    assert!(!mirror.flagged("quiet"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn an_old_fence_is_passed_across_a_longer_log_name_and_never_guessed_at() {
    let mirror = Mirror::of(
        "CREATE TABLE quiet (v INT); INSERT INTO quiet VALUES (1); CREATE TABLE busy (id INT PRIMARY KEY);",
    )
    .await;
    mirror.renumber_logs(999_999);
    mirror.copy_everything_again().await;
    let old = |fence: &str| {
        let key = pintail_cdc::snapshot_fence_key(DATABASE_ID, "quiet");
        mirror
            .metadata()
            .set_setting(&key, fence)
            .expect("an old fence");
    };
    // As an earlier release left it, and the stream has long passed it.
    old("mysql-bin.999999:4");
    mirror.source("FLUSH BINARY LOGS; INSERT INTO busy VALUES (1);");
    mirror.cycle().await;
    assert_eq!(
        mirror.checkpoint().binlog_file.as_deref(),
        Some("mysql-bin.1000000")
    );
    old("mysql-bin.999999:900");
    mirror.source("INSERT INTO quiet VALUES (2);");
    mirror.cycle().await;
    mirror.assert_exact("quiet");
    assert_eq!(mirror.fence("quiet"), None);

    // One the stream has not passed names a place in some server's files,
    // and the stream goes by transactions: it may be on another server.
    old("mysql-bin.1000000:900000");
    mirror.source("INSERT INTO quiet VALUES (3);");
    mirror.cycle().await;
    assert!(mirror.flagged("quiet"), "{:?}", mirror.mirrored("quiet"));
    assert_eq!(mirror.fence("quiet"), None);
    assert!(!mirror.flagged("busy"));
}

/// The source fails over to a replica that never got the last transactions,
/// which a table was copied with.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_copy_of_transactions_the_source_lost_is_made_again() {
    let mirror = Mirror::of(
        "CREATE TABLE kept (id INT PRIMARY KEY, v INT); INSERT INTO kept VALUES (1,1);\
         CREATE TABLE busy (id INT PRIMARY KEY);",
    )
    .await;
    let applied = mirror.checkpoint().gtid_set.expect("a GTID set");
    mirror.source("INSERT INTO kept VALUES (2,2);");
    let now = mirror.probe().await;
    mirror.recopy(&now, "kept").await.expect("recopy");
    mirror.stands_nowhere();
    mirror.source(&format!(
        "SET sql_log_bin = 0; DELETE FROM kept WHERE id = 2; SET sql_log_bin = 1;\
         RESET BINARY LOGS AND GTIDS; SET GLOBAL gtid_purged = '{applied}';\
         SET gtid_next = 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:900'; INSERT INTO busy VALUES (1); SET gtid_next = 'AUTOMATIC';"
    ));
    mirror.cycle().await;
    assert!(mirror.flagged("kept"), "{:?}", mirror.mirrored("kept"));
    assert_eq!(mirror.fence("kept"), None);
    let now = mirror.probe().await;
    mirror.recopy(&now, "kept").await.expect("repair");
    mirror.cycle().await;
    mirror.assert_exact("kept");
    mirror.assert_exact("busy");
}

/// The same for the mark of where a copy read a table up to: after a
/// failover to a server that lacks those transactions, the copy may hold
/// another table's rows that a rename the new server never saw put there.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_copy_read_to_transactions_the_source_lost_is_made_again() {
    use pintail_meta::CopyMark;
    let mirror = Mirror::of(
        "CREATE TABLE kept (id INT PRIMARY KEY, v INT); INSERT INTO kept VALUES (1,1);\
         CREATE TABLE busy (id INT PRIMARY KEY);",
    )
    .await;
    let applied = mirror.checkpoint().gtid_set.expect("a GTID set");
    mirror.source("INSERT INTO kept VALUES (2,2);");
    let now = mirror.probe().await;
    mirror.recopy(&now, "kept").await.expect("recopy");
    // Only the mark of where the copy read the table up to.
    let metadata = mirror.metadata();
    let held = metadata
        .copy_mark(CopyMark::Holds, DATABASE_ID, "kept")
        .expect("read the fence")
        .expect("a fence");
    metadata
        .set_copy_mark(CopyMark::ReadTo, DATABASE_ID, "kept", &held)
        .expect("a read-to mark");
    metadata
        .clear_copy_mark(CopyMark::Holds, DATABASE_ID, "kept")
        .expect("no fence");
    drop(metadata);
    mirror.stands_nowhere();
    mirror.source(&format!(
        "SET sql_log_bin = 0; DELETE FROM kept WHERE id = 2; SET sql_log_bin = 1;\
         RESET BINARY LOGS AND GTIDS; SET GLOBAL gtid_purged = '{applied}';\
         SET gtid_next = 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:900'; INSERT INTO busy VALUES (1); SET gtid_next = 'AUTOMATIC';"
    ));
    mirror.cycle().await;
    assert!(mirror.flagged("kept"), "{:?}", mirror.mirrored("kept"));
    assert_eq!(
        mirror
            .metadata()
            .copy_mark(CopyMark::ReadTo, DATABASE_ID, "kept")
            .expect("read the mark"),
        None
    );
}

/// A name the server keeps in lower case is logged as it was typed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_name_typed_in_other_letters_finds_its_rows() {
    let mysql = MysqlContainer::start_variant(
        "mysql84-lower-case",
        "mysql:8.4",
        "mysql",
        &[
            "--server-id=186",
            "--log-bin=mysql-bin",
            "--gtid-mode=ON",
            "--enforce-gtid-consistency=ON",
            "--lower-case-table-names=1",
        ],
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let mirror = Mirror::on(
        mysql,
        "CREATE TABLE plain (id INT PRIMARY KEY, v INT); INSERT INTO plain VALUES (1,1);",
    )
    .await;
    mirror.source(
        "RENAME TABLE plain TO Renamed; CREATE TABLE Fresh (id INT PRIMARY KEY, v INT); INSERT INTO Fresh VALUES (5,5);",
    );
    mirror.cycle().await;
    mirror.source("INSERT INTO Renamed VALUES (2,2); INSERT INTO Fresh VALUES (6,6);");
    mirror.cycle().await;
    mirror.assert_exact("renamed");
    mirror.assert_exact("fresh");
}

/// The probe each schema statement waits for reads the shapes of all tables
/// at once, and the same ones as a probe that goes from table to table.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_probe_that_does_not_count_asks_as_much_of_many_tables_as_of_one() {
    use pintail_probe::{RowCounts, probe_shapes, probe_with};
    let mut many = String::new();
    for n in 0..60 {
        write!(
            many,
            "CREATE TABLE m{n} (id INT PRIMARY KEY, a VARCHAR(20) DEFAULT 'x', b INT, \
             UNIQUE KEY (b), KEY two (a, b));"
        )
        .expect("writing to a string cannot fail");
    }
    let mirror = Mirror::of(&format!(
        "{many}CREATE TABLE T1 (a INT, b INT NOT NULL, UNIQUE KEY (b)); CREATE TABLE t1 (z INT);\
         CREATE TABLE line (id INT, no INT, m0_id INT, m1_b INT, half INT AS (no / 2) VIRTUAL, \
          PRIMARY KEY (id, no), CONSTRAINT up FOREIGN KEY (m0_id) REFERENCES m0 (id) ON DELETE CASCADE,\
          CONSTRAINT aside FOREIGN KEY (m1_b) REFERENCES m1 (b) ON UPDATE SET NULL);\
         CREATE TABLE part (line_id INT, line_no INT, KEY (line_no, line_id), \
          FOREIGN KEY (line_id, line_no) REFERENCES line (id, no) ON DELETE CASCADE);"
    ))
    .await;
    let selects = || {
        mirror
            .source("SHOW GLOBAL STATUS LIKE 'Com_select';")
            .split_whitespace()
            .last()
            .and_then(|count| count.parse::<u64>().ok())
            .expect("a count")
    };
    let shapes = |report: ProbeReport| {
        report
            .tables
            .into_iter()
            .map(|mut table| {
                (table.estimated_rows, table.rows_are_exact) = (None, false);
                table
            })
            .collect::<Vec<_>>()
    };
    let one_by_one = shapes(mirror.probe().await);
    let before = selects();
    let at_once = probe_with(&mirror.pool, "app", RowCounts::Estimated)
        .await
        .expect("probe");
    let asked = selects() - before;
    assert_eq!(one_by_one.len(), 64);
    assert_eq!(shapes(at_once), one_by_one);
    assert!(asked < 20, "{asked} statements for 64 tables");

    // Beside tables that are known only the others are described, and the
    // foreign keys of all: a statement does not change another table's
    // columns, and it does what a cascade does to its rows.
    mirror.source(
        "ALTER TABLE m5 ADD COLUMN c INT; DROP TABLE m8; CREATE TABLE late (id INT PRIMARY KEY);\
         ALTER TABLE m9 ADD CONSTRAINT down FOREIGN KEY (b) REFERENCES m7 (b) ON DELETE CASCADE;\
         ALTER TABLE line DROP FOREIGN KEY up;",
    );
    let mut known = one_by_one;
    known.retain(|table| table.name != "m5");
    let as_given = |tables: &mut Vec<pintail_probe::SourceTable>| {
        let table = tables.iter_mut().find(|table| table.name == "m3");
        table.expect("m3").columns[1].name = "as given".to_owned();
    };
    as_given(&mut known);
    let beside = probe_shapes(&mirror.pool, DATABASE_ID, "app", known).await;
    let mut expected = shapes(mirror.probe().await);
    as_given(&mut expected);
    assert_eq!(shapes(beside.expect("probe")), expected);
}

/// A server that needs longer than it is given says so, and gets longer the
/// next time: whoever waits for it asks for the same again, and would never
/// come past it otherwise. Nothing is left running there meanwhile.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_source_that_is_slow_to_say_what_its_tables_are_gets_the_time() {
    use mysql_async::prelude::Queryable as _;
    let columns = (0..60).fold(String::new(), |mut list, n| {
        write!(list, "c{n} INT, ").expect("write to a string");
        list
    });
    let tables = (0..150).fold(String::new(), |mut sql, n| {
        write!(sql, "CREATE TABLE wide_{n} ({columns} id INT PRIMARY KEY);").expect("a string");
        sql
    });
    for (image, client) in [
        ("mysql:8.4", "mysql"),
        ("mysql:5.7", "mysql"),
        ("mariadb:11", "mariadb"),
    ] {
        let arguments = [
            "--server-id=313",
            "--log-bin=mysql-bin",
            "--binlog-format=ROW",
        ];
        let source = MysqlContainer::start_variant(
            &format!("slow-{}", image.replace(':', "-")),
            image,
            client,
            &arguments,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let line = "CREATE TABLE line (id INT PRIMARY KEY); INSERT INTO line VALUES (1);";
        let mirror = Mirror::on(source, line).await;
        mirror.source(&format!("SET sql_log_bin = 0; {tables}"));
        // One connection for all, which the pool hands on as it is.
        let alone = format!(
            "{}?reset_connection=false&pool_min=1&pool_max=1",
            mirror.mysql.dsn()
        );
        let pool = super::source_pool(Opts::from_url(&alone).expect("DSN"));
        let whose = format!("slow-{}", image.replace(':', "-"));
        pintail_probe::give_shapes(&whose, std::time::Duration::from_millis(1));
        let mut cut_off = 0;
        while let Err(error) = pintail_probe::probe_shapes(&pool, &whose, "app", Vec::new()).await {
            let said = error.to_string();
            assert!(said.contains("was still at it"), "{image}: {said}");
            cut_off += 1;
            assert!(cut_off < 12, "{image}: {said}");
        }
        assert!(cut_off > 0, "{image} was not slow");
        // The limit is over with the probe: a copy that takes the connection
        // next can need hours.
        let limit = if client == "mysql" {
            "max_execution_time"
        } else {
            "max_statement_time"
        };
        let mut connection = pool.get_conn().await.expect("the connection");
        let left: Option<f64> = connection
            .query_first(format!("SELECT @@SESSION.{limit} + 0e0"))
            .await
            .expect(limit);
        assert_eq!(left, Some(0.0), "{image}");
        drop(connection);
        let running = mirror.source(
            "SELECT COUNT(*) FROM information_schema.PROCESSLIST \
             WHERE USER = 'pintail' AND INFO LIKE '%information_schema%';",
        );
        assert_eq!(running.trim(), "0", "{image}");

        // Whether the server is at a statement of a probe goes by the name in
        // it. Another session that is busy, or one that sleeps, is no sign.
        let mut busy = mirror.pool.get_conn().await.expect("a connection");
        let (ours, others) = <(pintail_probe::Statements, pintail_probe::Statements)>::default();
        let at_work = async || {
            let (one, other) = tokio::join!(
                ours.are_at_work(&mirror.pool),
                others.are_at_work(&mirror.pool)
            );
            (one, other)
        };
        let flavor = if client == "mariadb" {
            pintail_probe::SourceFlavor::MariaDb
        } else {
            pintail_probe::SourceFlavor::Mysql
        };
        let long = "SELECT SLEEP(5) FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = ?";
        let named = ours.ended_after(std::time::Duration::from_secs(60), flavor, long);
        for (statement, expected) in [
            (named.as_str(), (Some(true), Some(false))),
            // A proxy took the name out, so it may be either.
            (long, (Some(true), Some(true))),
            ("SELECT SLEEP(5), ?", (Some(false), Some(false))),
        ] {
            assert_eq!(at_work().await, (Some(false), Some(false)), "{image}");
            let (ran, seen) = tokio::join!(busy.exec_drop(statement, ("app",)), async {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                at_work().await
            });
            ran.expect(statement);
            assert_eq!(seen, expected, "{image}: {statement}");
        }
    }
}

/// A source without a binary log has no position, and neither has one for an
/// account that may not ask. Both say so, and are copied.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires mysql:8.4, mysql:5.7 and mariadb:11 on the configured Docker host"]
async fn a_source_without_a_log_is_copied_all_the_same() {
    for (image, client, arguments) in [
        ("mysql:8.4", "mysql", &["--skip-log-bin"][..]),
        ("mysql:5.7", "mysql", &[]),
        ("mariadb:11", "mariadb", &[]),
        (
            "mysql:5.7",
            "mysql",
            &["--server-id=314", "--log-bin=mysql-bin"],
        ),
        ("mariadb:11", "mariadb", &["--log-bin=mysql-bin"]),
    ] {
        let source = MysqlContainer::start_variant("no-log", image, client, arguments)
            .unwrap_or_else(|error| panic!("{error}"));
        let line = "CREATE TABLE line (id INT PRIMARY KEY); INSERT INTO line VALUES (1),(2);";
        let mut mirror = Mirror::on(source, line).await;
        if arguments
            .iter()
            .any(|argument| argument.starts_with("--log-bin"))
        {
            let right = if client == "mariadb" {
                "BINLOG MONITOR"
            } else {
                "REPLICATION CLIENT"
            };
            mirror.revoke(right);
        }
        let metadata = mirror.metadata();
        metadata
            .begin_resnapshot(DATABASE_ID, None, NOW)
            .expect("begin");
        let _absent = std::fs::remove_dir_all(&mirror.root);
        let report = mirror.probe().await;
        let copied = mirror.copy(&report, &["line"]).await.expect(image);
        assert!(copied.failed.is_empty(), "{image}");
        let position = copied.captured_position;
        drop(copied.targets);
        assert!(
            matches!(position, SnapshotPosition::Unavailable)
                || matches!(&position, SnapshotPosition::Gtid { file: None, .. }),
            "{image} {arguments:?}: {position:?}"
        );
        assert_eq!(mirror.mirrored("line"), ["1", "2"], "{image}");
    }
}

/// Tables that a statement is not about are not read again for it, and are
/// stored as they are known. `MariaDB` keeps a virtual column from the log, so
/// one that was added shows in nothing but the count of columns, and the rows
/// cannot be placed by an old one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires MariaDB 11 on the configured Docker host"]
async fn a_statement_beside_a_table_leaves_its_count_of_columns_alone() {
    let mysql = MysqlContainer::start_variant(
        "count-beside",
        "mariadb:11",
        "mariadb",
        &[
            "--server-id=312",
            "--log-bin=mysql-bin",
            "--binlog-format=ROW",
            "--binlog-row-image=FULL",
        ],
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let mirror = Mirror::on(
        mysql,
        "CREATE TABLE counted (id INT PRIMARY KEY, a INT); INSERT INTO counted VALUES (1,1);\
         CREATE TABLE beside (id INT PRIMARY KEY, a INT); INSERT INTO beside VALUES (1,1);",
    )
    .await;
    for (count, then) in [
        (3, "ALTER TABLE beside ADD INDEX by_a (a)"),
        (4, "RENAME TABLE beside TO aside"),
    ] {
        mirror.source(&format!(
            "ALTER TABLE counted ADD COLUMN v{count} INT AS (a + 1) VIRTUAL; {then};"
        ));
        mirror.cycle().await;
        let (report, _) = mirror.open_matching(|_| false);
        let counted = report.tables.iter().find(|table| table.name == "counted");
        assert_eq!(
            counted.expect("listed").source_column_count,
            count,
            "{then}"
        );
        mirror.source(&format!("INSERT INTO counted (id, a) VALUES ({count},7);"));
        mirror.cycle().await;
        assert!(!mirror.flagged("counted"), "{:?}", mirror.states());
    }
    assert_eq!(mirror.mirrored("counted"), ["1\t1", "3\t7", "4\t7"]);
}

/// A probe can be stored while a cycle runs. What it read of a table is newer
/// than the report that cycle began with, and a statement the cycle then reads
/// about another table leaves it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_statement_beside_a_table_leaves_what_was_read_of_it_since() {
    let mirror = Mirror::of(
        "CREATE TABLE read_since (id INT PRIMARY KEY, a INT); INSERT INTO read_since VALUES (1,1);\
         CREATE TABLE beside (id INT PRIMARY KEY, a INT); INSERT INTO beside VALUES (1,1);",
    )
    .await;
    let (began_with, targets) = mirror.open();
    // Not in the log, so that nothing but a probe can say it.
    mirror.source("SET sql_log_bin = 0; ALTER TABLE read_since ADD INDEX by_a (a);");
    let metadata = mirror.metadata();
    let begun = ProbeStart::now(&metadata, DATABASE_ID).expect("begun");
    let read = begun.found(mirror.probe().await);
    store_live_probe(&metadata, DATABASE_ID, &read, Own::None).expect("store the probe");
    mirror.source("ALTER TABLE beside ADD INDEX by_a (a);");
    let options = CdcOptions {
        blocking: false,
        ..CdcOptions::default()
    };
    let cycle = run_cdc(
        &mirror.pool,
        &mirror.metadata_path,
        DATABASE_ID,
        &began_with,
        targets,
        options,
    );
    Box::pin(cycle).await.expect("catch-up");
    let (stored, _) = mirror.open_matching(|_| false);
    for table in &stored.tables {
        assert_eq!(table.secondary_indexes.len(), 1, "of {}", table.name);
    }
    assert_eq!(stored.tables.len(), 2);
}

/// A column that is dropped goes from the indexes it was in. The mirror says so
/// from the statement on, and not from the next one that has the source looked
/// at.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn an_index_loses_the_column_that_is_dropped() {
    let mirror = Mirror::of(
        "CREATE TABLE line (id INT PRIMARY KEY, a INT, b INT, c INT, KEY both_of (a, b), \
           UNIQUE KEY all_of (a, b, c)); INSERT INTO line VALUES (1,1,1,1);",
    )
    .await;
    // One cycle for each: read together, the first would not find the table
    // that it left.
    for clause in ["DROP COLUMN b", "DROP COLUMN c"] {
        mirror.source(&format!("ALTER TABLE line {clause};"));
        mirror.cycle().await;
        mirror.assert_exact("line");
        let line = |report: ProbeReport| {
            let mut tables = report.tables.into_iter();
            let table = tables.find(|table| table.name == "line").expect("line");
            (table.unique_keys, table.secondary_indexes)
        };
        let source = line(mirror.probe().await);
        assert_eq!(line(mirror.open().0), source, "{clause}");
    }
}

/// The stream waits while the source says what its tables look like. It asks
/// only at a statement that needs to know. Each look asks for the account's
/// rights once, and nothing else in a cycle does.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn only_a_statement_that_needs_it_has_the_tables_looked_at() {
    let mirror = Mirror::of(
        "CREATE TABLE kept (id INT PRIMARY KEY, v INT); INSERT INTO kept VALUES (1,1);\
         CREATE TABLE going (id INT PRIMARY KEY);",
    )
    .await;
    let looks = || {
        mirror
            .source("SHOW GLOBAL STATUS LIKE 'Com_show_grants';")
            .split_whitespace()
            .last()
            .and_then(|count| count.parse::<u64>().ok())
            .expect("a count")
    };
    for (sql, expected) in [
        ("INSERT INTO kept VALUES (2,2);", 0),
        ("TRUNCATE TABLE kept; INSERT INTO kept VALUES (3,3);", 0),
        (
            "CREATE TABLE IF NOT EXISTS kept (id INT PRIMARY KEY, v INT);",
            0,
        ),
        ("CREATE TABLE aside (id INT PRIMARY KEY);", 0),
        ("ALTER TABLE aside ADD COLUMN w INT;", 0),
        ("DROP TABLE going, aside;", 0),
        (
            "ALTER TABLE kept ADD COLUMN w INT; INSERT INTO kept VALUES (4,4,4);",
            1,
        ),
        ("ALTER TABLE kept ADD INDEX by_v (v);", 1),
    ] {
        mirror.source(sql);
        let before = looks();
        mirror.try_cycle_with(false).await.expect(sql);
        assert_eq!(looks() - before, expected, "{sql}");
        mirror.assert_exact("kept");
    }
    assert_eq!(mirror.states().into_keys().collect::<Vec<_>>(), ["kept"]);
}

/// A cycle with nothing to read takes one connection to the source, and one
/// that follows its stream for a while a second, which asks where the log
/// ends. Every connection is closed in due form, also after a statement that
/// the source was asked about: one that is just gone counts as aborted there.
/// Each cycle runs as the job it is, on a runtime that ends with it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_cycle_opens_few_connections_and_leaves_none_behind() {
    use mysql_async::prelude::Queryable as _;

    const CYCLES: u64 = 20;
    let tables = ["a", "b", "c"].map(|name| {
        format!("CREATE TABLE {name} (id INT PRIMARY KEY); INSERT INTO {name} VALUES (1);")
    });
    let mirror = Mirror::of(&tables.concat()).await;
    let cycles = |count, follow| {
        for _ in 0..count {
            let (report, targets) = mirror.open();
            let cycle = async |report: ProbeReport, targets| {
                let pool = super::source_pool(Opts::from_url(&mirror.mysql.dsn()).expect("DSN"));
                let options = CdcOptions {
                    blocking: false,
                    follow,
                    ..CdcOptions::default()
                };
                let path = &mirror.metadata_path;
                let cycle = run_cdc(&pool, path, DATABASE_ID, &report, targets, options);
                Box::pin(cycle).await.expect("cycle");
                pool.disconnect().await.expect("disconnect");
            };
            std::thread::scope(|threads| {
                threads.spawn(move || {
                    let mut runtime = tokio::runtime::Builder::new_current_thread();
                    let runtime = runtime.enable_all().build().expect("runtime");
                    runtime.block_on(cycle(report, targets));
                });
            });
        }
    };
    // The first marks what the later ones find marked.
    cycles(1, None);
    let mut asking = mirror.pool.get_conn().await.expect("connection");
    let mut threads = None;
    // Once the source has seen the end of every connection but those that
    // were there the first time: only then has it counted them.
    let mut counted = async || {
        for _ in 0..400 {
            let rows: BTreeMap<String, u64> = asking
                .query_iter(
                    "SHOW GLOBAL STATUS WHERE Variable_name IN \
                     ('Aborted_clients', 'Connections', 'Threads_connected')",
                )
                .await
                .expect("status")
                .collect_and_drop::<(String, u64)>()
                .await
                .expect("rows")
                .into_iter()
                .collect();
            if rows["Threads_connected"] <= *threads.get_or_insert(rows["Threads_connected"]) {
                return (rows["Connections"], rows["Aborted_clients"]);
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("the source still has connections open");
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let before = counted().await;
    cycles(CYCLES, None);
    let idle = counted().await;
    assert_eq!(
        (idle.0 - before.0, idle.1 - before.1),
        (CYCLES, 0),
        "connections of {CYCLES} cycles, and those aborted"
    );
    mirror.source("ALTER TABLE a ADD COLUMN note INT;");
    let (_, aborted) = counted().await;
    cycles(1, None);
    let (connections, after) = counted().await;
    assert_eq!(after, aborted, "aborted by one with a statement");
    // The source sees the end of a stream it holds open only when it next
    // writes to it, so what those cycles leave is not counted here.
    cycles(CYCLES, Some(std::time::Duration::from_millis(50)));
    let followed = mirror
        .source("SHOW GLOBAL STATUS LIKE 'Connections';")
        .split_whitespace()
        .last()
        .and_then(|count| count.parse::<u64>().ok())
        .expect("a count");
    // One of them asks for the count.
    assert_eq!(followed - connections, 2 * CYCLES + 1, "of followed ones");
    mirror.assert_exact("a");
}

/// `App` and `app` are two databases on a server that tells case apart.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_database_whose_name_differs_only_in_case_is_another_one() {
    let mirror = Mirror::of(
        "CREATE TABLE plain (id INT PRIMARY KEY, v INT); INSERT INTO plain VALUES (1,1),(2,2);\
         CREATE TABLE keyless (v INT); INSERT INTO keyless VALUES (1);\
         CREATE DATABASE App; CREATE TABLE App.plain LIKE plain; CREATE TABLE App.keyless LIKE keyless;",
    )
    .await;
    let exact = |when: &str| {
        println!("{when}");
        for table in ["plain", "keyless"] {
            mirror.assert_exact(table);
        }
    };
    mirror.source(
        "INSERT INTO App.plain VALUES (1,1),(9,9); DELETE FROM App.plain WHERE id = 1;\
         INSERT INTO App.keyless VALUES (9); INSERT INTO plain VALUES (3,3);",
    );
    mirror.cycle().await;
    exact("after rows there");
    mirror.source(
        "USE App; ALTER TABLE plain ADD COLUMN extra INT; TRUNCATE TABLE App.keyless;\
         RENAME TABLE plain TO moved; CREATE TABLE fresh (id INT PRIMARY KEY); USE app;\
         DROP DATABASE App; INSERT INTO plain VALUES (4,4); INSERT INTO keyless VALUES (4);",
    );
    mirror.cycle().await;
    exact("after statements there");
    assert_eq!(
        mirror.states().keys().collect::<Vec<_>>(),
        ["keyless", "plain"]
    );
}

/// `Report` and `report` are two tables on a server that tells case apart. A
/// statement, or a row, of the one is not of the other: not where the other
/// is open, not where it waits for a copy, and not where both have a row.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_whose_name_differs_only_in_case_is_another_one() {
    for open in [true, false] {
        let mirror = Mirror::of(
            "CREATE TABLE Report (id INT PRIMARY KEY, v INT); INSERT INTO Report VALUES (1,1);\
                 CREATE TABLE beside (id INT PRIMARY KEY); CREATE DATABASE staging;",
        )
        .await;
        for statement in [
            "INSERT INTO report VALUES (1,9),(7,7); DELETE FROM report",
            "DROP TABLE report",
            "RENAME TABLE report TO elsewhere",
            "TRUNCATE TABLE report",
            "ALTER TABLE report ADD COLUMN extra INT",
            "RENAME TABLE app.report TO staging.gone",
        ] {
            mirror.source(&format!(
                "DROP TABLE IF EXISTS report; CREATE TABLE report (id INT PRIMARY KEY, v INT); INSERT INTO report VALUES (2,2);\
                 {statement};"
            ));
            if !open {
                mirror
                    .metadata()
                    .mark_table_needs_resync(DATABASE_ID, "Report", "for a copy")
                    .expect("set aside");
                let mut unlisted = mirror.open().0;
                unlisted.tables.retain(|table| table.name != "Report");
                mirror.store_probe(&unlisted);
            }
            mirror.cycle_taking(Takes::None).await;
            let live = mirror.states();
            assert_eq!(
                live.keys().collect::<Vec<_>>(),
                ["Report", "beside"],
                "open: {open}, {statement}"
            );
            if open {
                assert!(!mirror.flagged("Report"), "{statement}: {live:?}");
                mirror.assert_exact("Report");
            }
        }
    }

    // Both have a row, as after a full copy, and neither is open.
    let mirror = Mirror::of(
        "CREATE TABLE Report (id INT PRIMARY KEY, v INT); INSERT INTO Report VALUES (1,1);\
         CREATE TABLE report (id INT PRIMARY KEY, v INT); INSERT INTO report VALUES (2,2);\
         CREATE TABLE beside (id INT PRIMARY KEY);",
    )
    .await;
    let mut unlisted = mirror.open().0;
    unlisted.tables.retain(|table| table.name == "beside");
    mirror.store_probe(&unlisted);
    mirror.source("DROP TABLE report;");
    mirror.cycle_taking(Takes::None).await;
    let live = mirror.states().into_keys().collect::<Vec<_>>();
    assert_eq!(live, ["Report", "beside"]);

    // One of them retired with its rows, and the other renamed.
    mirror.store_probe(&mirror.probe().await);
    mirror.source("RENAME TABLE Report TO moved;");
    mirror.cycle_taking(Takes::None).await;
    let rows = mirror.states_of_all().into_keys().collect::<Vec<_>>();
    assert_eq!(rows, ["beside", "moved", "report"]);
    mirror.assert_exact("moved");

    // Renamed to its own name in other letters, open and not.
    mirror.source("RENAME TABLE moved TO Moved;");
    mirror.cycle_taking(Takes::None).await;
    mirror.assert_exact("Moved");
    mirror
        .metadata()
        .mark_table_needs_resync(DATABASE_ID, "Moved", "for a copy")
        .expect("set aside");
    let mut unlisted = mirror.open().0;
    unlisted.tables.retain(|table| table.name != "Moved");
    mirror.store_probe(&unlisted);
    mirror.source("RENAME TABLE Moved TO MOVED;");
    mirror.cycle_taking(Takes::None).await;
    let rows = mirror.states_of_all().into_keys().collect::<Vec<_>>();
    assert_eq!(rows, ["MOVED", "beside", "report"]);
    mirror.assert_exact("MOVED");
}

/// `Report` and `report` both had a row, and `Report` was dropped: it is
/// retired with its rows. An online schema change then swaps another table in
/// under the name `report`. That takes the place of the retired one, whose
/// letters it does not share, and the stream goes on.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_swap_under_a_name_retired_in_other_letters_is_followed() {
    let mirror = Mirror::of(
        "CREATE TABLE Report (id INT PRIMARY KEY, v INT); INSERT INTO Report VALUES (1,1);\
         CREATE TABLE report (id INT PRIMARY KEY, v INT); INSERT INTO report VALUES (2,2);\
         CREATE TABLE stage (id INT PRIMARY KEY, v INT); INSERT INTO stage VALUES (3,3);\
         CREATE TABLE beside (id INT PRIMARY KEY);",
    )
    .await;
    // Neither is followed while the source has both.
    let mut unlisted = mirror.open_matching(|name| name == "beside").0;
    unlisted
        .tables
        .retain(|table| !table.name.eq_ignore_ascii_case("report"));
    mirror.store_probe(&unlisted);
    mirror.source("DROP TABLE Report;");
    mirror.cycle_taking(Takes::None).await;
    mirror.store_probe(&mirror.probe().await);
    let rows = mirror.states_of_all().into_keys().collect::<Vec<_>>();
    assert_eq!(rows, ["Report", "beside", "report", "stage"]);

    mirror.source(
        "RENAME TABLE report TO report_old, stage TO report; INSERT INTO report VALUES (4,4);\
         INSERT INTO report_old VALUES (5,5); INSERT INTO beside VALUES (6);",
    );
    mirror.cycle_taking(Takes::None).await;
    let rows = mirror.states_of_all().into_keys().collect::<Vec<_>>();
    assert_eq!(rows, ["beside", "report", "report_old"]);
    for table in ["beside", "report", "report_old"] {
        mirror.assert_exact(table);
    }
}

/// And one database on a server that does not, however the DSN spells it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_database_spelt_in_other_letters_is_followed_where_case_does_not_count() {
    let mysql = MysqlContainer::start_variant(
        "mysql84-one-case",
        "mysql:8.4",
        "mysql",
        &[
            "--server-id=187",
            "--log-bin=mysql-bin",
            "--gtid-mode=ON",
            "--enforce-gtid-consistency=ON",
            "--lower-case-table-names=1",
        ],
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let mirror = Mirror::on(
        mysql,
        "CREATE TABLE plain (id INT PRIMARY KEY, v INT); INSERT INTO plain VALUES (1,1);",
    )
    .await;
    mirror.store_probe(&probe(&mirror.pool, "APP").await.expect("probe"));
    mirror.source(
        "INSERT INTO plain VALUES (2,2); USE App; ALTER TABLE plain ADD COLUMN extra INT;\
         INSERT INTO plain VALUES (3,3,3); TRUNCATE TABLE APP.plain; INSERT INTO aPP.plain VALUES (4,4,4);",
    );
    mirror.cycle().await;
    mirror.assert_exact("plain");
}

/// The probe stored when a statement is read again, or before it is read at
/// all, can be from after it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_child_probed_after_its_parents_were_swapped_watches_the_right_one() {
    let mirror = Mirror::of(
        "CREATE TABLE live (id INT PRIMARY KEY); CREATE TABLE spare (id INT PRIMARY KEY);\
         CREATE TABLE line (id INT PRIMARY KEY, live_id INT NOT NULL, KEY (live_id),\
           CONSTRAINT line_live FOREIGN KEY (live_id) REFERENCES live (id) ON DELETE CASCADE);\
         INSERT INTO live VALUES (1),(2); INSERT INTO spare VALUES (7); INSERT INTO line VALUES (1,1),(2,2);",
    )
    .await;
    mirror.source("RENAME TABLE live TO between_names, spare TO live, between_names TO spare;");
    let after = mirror.probe().await;
    mirror.store_probe(&after);
    // The rename asks for a full compare of such a child, and a queue that
    // holds one takes no keys. Which parent is watched shows in the keys.
    Connection::open(&mirror.metadata_path)
        .expect("control plane")
        .execute_batch(
            "CREATE TRIGGER keys_only AFTER INSERT ON cascade_pending \
             WHEN NEW.key_json IS NULL \
             BEGIN DELETE FROM cascade_pending WHERE rowid = NEW.rowid; END",
        )
        .expect("keep the keys");
    mirror.source("DELETE FROM spare WHERE id = 1;");
    mirror.cycle().await;
    let queued = mirror
        .metadata()
        .cascade_pending(DATABASE_ID, "line")
        .expect("queue");
    assert!(
        queued
            .keys
            .iter()
            .any(|(parent, key)| parent == "spare" && key.contains('1')),
        "{queued:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_copy_of_a_table_whose_cascade_changed_since_its_probe_is_refused() {
    let mirror = Mirror::of(
        "CREATE TABLE basket (id INT PRIMARY KEY); CREATE TABLE crate (id INT PRIMARY KEY);\
         CREATE TABLE basket_line (id INT PRIMARY KEY, basket_id INT NOT NULL, KEY (basket_id));\
         INSERT INTO basket VALUES (1); INSERT INTO crate VALUES (1); INSERT INTO basket_line VALUES (1,1);",
    )
    .await;
    for change in [
        "ADD CONSTRAINT line_parent FOREIGN KEY (basket_id) REFERENCES basket (id) ON DELETE CASCADE",
        // The same but for the parent whose deletes are to be looked for.
        "DROP FOREIGN KEY line_parent, ADD CONSTRAINT line_parent_2 FOREIGN KEY (basket_id) REFERENCES crate (id) ON DELETE CASCADE",
    ] {
        let before = mirror.probe().await;
        mirror.source(&format!("ALTER TABLE basket_line {change};"));
        let refused = mirror.recopy(&before, "basket_line").await;
        assert!(
            refused.is_err() && mirror.flagged("basket_line"),
            "copied with the cascade it had before: {change}"
        );
    }
}

impl Mirror {
    /// A forced full copy into the database.
    async fn copy_everything_again(&self) {
        self.metadata()
            .begin_resnapshot(DATABASE_ID, None, NOW)
            .expect("begin the copy");
        self.copy_everything().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_full_copy_leaves_no_fence_of_an_earlier_one() {
    let mirror = Mirror::of(
        "CREATE TABLE quiet (id INT PRIMARY KEY, v INT); INSERT INTO quiet VALUES (1,1);\
         FLUSH BINARY LOGS; FLUSH BINARY LOGS; FLUSH BINARY LOGS; CREATE TABLE busy (id INT PRIMARY KEY);",
    )
    .await;
    mirror.source("INSERT INTO busy VALUES (1);");
    let now = mirror.probe().await;
    mirror.recopy(&now, "quiet").await.expect("recopy");
    mirror.renumber_logs(1);
    mirror.copy_everything_again().await;
    assert_eq!(mirror.fence("quiet"), None);
    mirror.source("INSERT INTO quiet VALUES (2,2);");
    mirror.cycle().await;
    mirror.assert_exact("quiet");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_new_tables_copy_does_not_go_on_from_an_earlier_attempt() {
    let mirror = Mirror::of("CREATE TABLE anchor (id INT PRIMARY KEY);").await;
    let tracked = mirror.probe().await;
    mirror.source(
        "CREATE TABLE fresh (id INT PRIMARY KEY, v INT); INSERT INTO fresh VALUES (1,1),(2,2),(3,3);\
         CREATE TABLE loose (v INT); INSERT INTO loose VALUES (1),(2),(3);",
    );
    // The attempt a cancelled cycle, or a killed process, left: the rows and
    // the journal are there, and the checkpoint still stands before the CREATE.
    let now = mirror.probe().await;
    mirror
        .copy(&now, &["fresh", "loose"])
        .await
        .expect("first attempt");
    mirror.store_probe(&tracked);
    for table in ["fresh", "loose"] {
        mirror
            .metadata()
            .delete_setting(&pintail_cdc::snapshot_fence_key(DATABASE_ID, table))
            .expect("no fence yet");
    }
    mirror.source(
        "UPDATE fresh SET v = 20 WHERE id = 2; DELETE FROM fresh WHERE id = 3; INSERT INTO fresh VALUES (4,4);\
         DELETE FROM loose WHERE v = 1; INSERT INTO loose VALUES (4),(5);",
    );
    mirror.cycle().await;
    mirror.assert_exact("fresh");
    mirror.assert_exact("loose");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_delete_on_a_renamed_parent_still_reaches_its_children() {
    let mirror = Mirror::of(
        "CREATE TABLE basket (id INT PRIMARY KEY);\
         CREATE TABLE basket_line (id INT PRIMARY KEY, basket_id INT NOT NULL, KEY (basket_id),\
           CONSTRAINT line_basket FOREIGN KEY (basket_id) REFERENCES basket (id) ON DELETE CASCADE);\
         INSERT INTO basket VALUES (1),(2),(3); INSERT INTO basket_line VALUES (1,1),(2,2),(3,3);",
    )
    .await;
    mirror.source("DELETE FROM basket WHERE id = 1; RENAME TABLE basket TO cart; DELETE FROM cart WHERE id = 2;");
    mirror.cycle().await;
    let queued = mirror
        .metadata()
        .cascade_pending(DATABASE_ID, "basket_line")
        .expect("queue");
    assert!(
        queued
            .keys
            .iter()
            .any(|(parent, key)| parent == "cart" && key.contains('2')),
        "{queued:?}"
    );
    // A probe taken after the rename names the new parent before the stream
    // gets there: the deletes until then are found by a sweep.
    assert!(queued.sweep, "{queued:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_full_recopy_inside_a_cycle_keeps_each_tables_rows_its_own() {
    let mirror = Mirror::of(
        "CREATE TABLE alpha (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO alpha VALUES (1,'alpha');\
         CREATE TABLE beta (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO beta VALUES (1,'beta');",
    )
    .await;
    // The rename leaves the names out of order; the transaction numbered from
    // one again makes the stream copy everything anew, and go on.
    mirror.source(
        "RENAME TABLE alpha TO omega; INSERT INTO beta VALUES (2,'beta');\
         SET gtid_next = 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1';\
         INSERT INTO beta VALUES (3,'beta'); SET gtid_next = 'AUTOMATIC';",
    );
    mirror
        .cycle_writing_after_a_full_copy(
            "INSERT INTO omega VALUES (9,'omega'); INSERT INTO beta VALUES (9,'beta');",
        )
        .await;
    mirror.assert_exact("omega");
    mirror.assert_exact("beta");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_truncate_the_copy_was_made_after_does_not_empty_it() {
    let mirror = Mirror::of(
        "CREATE TABLE keyed (id INT PRIMARY KEY, v INT); INSERT INTO keyed VALUES (1,1),(2,2);\
         CREATE TABLE keyless (v INT); INSERT INTO keyless VALUES (1),(2);\
         CREATE TABLE busy (id INT PRIMARY KEY); FLUSH BINARY LOGS; FLUSH BINARY LOGS;",
    )
    .await;
    let numbers = |from: u32| {
        (from..from + 100)
            .map(|number| number.to_string())
            .collect::<Vec<_>>()
    };
    for (round, (tables, renumbered)) in [
        (vec!["keyed"], false),
        (vec!["keyed", "keyless"], false),
        (vec!["keyed"], true),
        (vec!["keyed", "keyless"], true),
    ]
    .into_iter()
    .enumerate()
    {
        // The stream is caught up, and then falls behind.
        mirror.cycle().await;
        let applied = mirror.checkpoint().gtid_set.expect("a GTID set");
        let from = u32::try_from(round).expect("round") * 1000 + 10;
        let keyed = numbers(from)
            .iter()
            .map(|number| format!("({number},{number})"))
            .collect::<Vec<_>>()
            .join(",");
        let keyless = format!("({})", numbers(from).join("),("));
        let statements = [
            "TRUNCATE TABLE keyed".to_owned(),
            format!("INSERT INTO keyed VALUES {keyed}"),
            "TRUNCATE TABLE keyless".to_owned(),
            format!("INSERT INTO keyless VALUES {keyless}"),
        ];
        mirror.source(&format!("{};", statements.join("; ")));
        // One table, as a resync copies it, or several in one copy, as a
        // partial snapshot does.
        let now = mirror.probe().await;
        if let [table] = tables[..] {
            mirror.recopy(&now, table).await.expect("resync");
        } else {
            for table in &tables {
                mirror
                    .metadata()
                    .supersede_table_generation(DATABASE_ID, table, false)
                    .expect("the old copy goes");
            }
            mirror.copy(&now, &tables).await.expect("partial copy");
        }
        if renumbered {
            // Another server, with the same transactions in files of its own.
            let missing = mirror
                .source(&format!(
                    "SELECT GTID_SUBTRACT(@@GLOBAL.gtid_executed, '{applied}');"
                ))
                .trim()
                .to_owned();
            let (server, range) = missing.split_once(':').expect("transactions to come");
            let first = range
                .split('-')
                .next()
                .and_then(|first| first.parse::<usize>().ok())
                .expect("the first of them");
            assert_eq!(range, format!("{first}-{}", first + statements.len() - 1));
            mirror.source(&format!(
                "RESET BINARY LOGS AND GTIDS TO 1; SET GLOBAL gtid_purged = '{applied}';"
            ));
            for (offset, statement) in statements.iter().enumerate() {
                mirror.source(&format!(
                    "SET gtid_next = '{server}:{}'; {statement}; SET gtid_next = 'AUTOMATIC';",
                    first + offset
                ));
            }
        }
        mirror.source(&format!(
            "INSERT INTO keyed VALUES ({0},0); INSERT INTO keyless VALUES ({0}); \
             INSERT INTO busy VALUES ({0});",
            from + 500
        ));
        if round == 3 {
            // Both logs were started over by now, and a fast host does that
            // within one second.
            mirror.takes_the_file_for_its_own();
        }
        mirror.cycle().await;
        for table in ["keyed", "keyless", "busy"] {
            mirror.assert_exact(table);
        }
        assert_eq!(mirror.mirrored("keyed").len(), 101, "round {round}");
        assert_eq!(mirror.mirrored("keyless").len(), 101, "round {round}");
        assert_eq!(mirror.fence("keyed"), None);
    }
}

impl Mirror {
    /// Runs a cycle that copies everything anew, and writes at the source
    /// once it has, while the cycle goes on.
    async fn cycle_writing_after_a_full_copy(&self, writes: &str) {
        let (report, targets) = self.open();
        let run = run_cdc(
            &self.pool,
            &self.metadata_path,
            DATABASE_ID,
            &report,
            targets,
            CdcOptions {
                blocking: false,
                follow: Some(std::time::Duration::from_secs(12)),
                new_table_root: Some(self.root.clone()),
                ..CdcOptions::default()
            },
        );
        let write = async {
            for _ in 0..160 {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                let tables = self.metadata().tables(DATABASE_ID).expect("tables");
                if tables
                    .iter()
                    .all(|table| table.rows_synced > 0 && table.state == "streaming")
                {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            self.source(writes);
        };
        let (result, ()) = tokio::join!(run, write);
        drop(result.expect("catch-up"));
    }

    /// A full copy during which `sql` runs at the source, after the first
    /// table was read and before the others are.
    async fn copy_everything_while(&self, report: &ProbeReport, sql: String) {
        self.store_probe(report);
        self.metadata()
            .begin_resnapshot(DATABASE_ID, None, NOW)
            .expect("begin the copy");
        let once = std::sync::Mutex::new(Some(sql));
        let container = self.mysql.name.clone();
        let names = report
            .tables
            .iter()
            .map(|table| table.name.as_str())
            .collect::<Vec<_>>();
        self.copy_watched(report, &names, move |_| {
            if let Some(sql) = once.lock().expect("once").take() {
                super::query_container(&container, "mysql", &sql).expect("meanwhile");
            }
        })
        .await
        .expect("full copy");
    }
}

impl Mirror {
    /// Takes a right from the mirror's account. A connection keeps the ones it
    /// was opened with, so there are new ones from here on.
    fn revoke(&mut self, right: &str) {
        self.source(&format!("REVOKE {right} ON *.* FROM 'pintail'@'%';"));
        self.pool = super::source_pool(Opts::from_url(&self.mysql.dsn()).expect("DSN"));
    }

    /// The source behind a relay, and a pool that goes through it.
    fn relayed(&self) -> (Relay, Pool) {
        let relay = Relay::start(&self.mysql);
        let pool = super::source_pool(Opts::from_url(&relay.dsn()).expect("relay DSN"));
        (relay, pool)
    }

    /// Repairs `line` through `pool`: compares all of it, or looks for the
    /// rows a cascade removed.
    async fn repair(&self, pool: &Pool, line: &str, full: bool) -> Result<(), String> {
        let (report, targets) = self.open();
        let targets = targets
            .into_iter()
            .map(|target| {
                let source = target.source().clone();
                PollTarget::new(source, target.into_store()).expect("target")
            })
            .filter(|target| !full || target.source().name == line)
            .collect();
        let due = vec![line.to_owned()];
        let scope = if full {
            CdcReconcileScope::Full
        } else {
            CdcReconcileScope::Cascade(&due)
        };
        let repaired = run_cdc_reconciliation(
            pool,
            &self.metadata_path,
            DATABASE_ID,
            &report,
            targets,
            scope,
            100,
        )
        .await
        .map_err(|error| error.to_string())?;
        let mut failed = repaired.tables.into_iter().filter_map(|table| table.error);
        failed.next().map_or(Ok(()), Err)
    }
}

/// A table is read long after the copy's position is taken, by name, and a
/// name can be another table's by then: the source answers an old snapshot
/// with the rows of whatever has the name now.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_renamed_while_it_waits_to_be_copied_is_not_taken_for_another() {
    let mirror =
        Mirror::of("CREATE TABLE a_first (id INT PRIMARY KEY); INSERT INTO a_first VALUES (1);")
            .await;
    // Created in one second, or each in its own: only then can the copy tell
    // them apart by when they were made. The stream always can.
    for (prefix, clock, distinct) in [
        ("m", "SET TIMESTAMP = 1700000000;", "1"),
        ("n", "DO SLEEP(1.2);", "4"),
    ] {
        let table = |name: &str| format!("{prefix}_{name}");
        let mut sql = String::new();
        for (name, rows) in [
            ("left", "was left"),
            ("right", "was right"),
            ("stock", "was old"),
            ("stock_new", "was new"),
        ] {
            write!(
                sql,
                "{clock} CREATE TABLE {0} (id INT PRIMARY KEY, v VARCHAR(20)); \
                 INSERT INTO {0} VALUES (1,'{rows}');",
                table(name)
            )
            .expect("write to a string");
        }
        mirror.source(&sql);
        let times = mirror.source(&format!(
            "SELECT COUNT(DISTINCT CREATE_TIME) FROM information_schema.TABLES \
             WHERE TABLE_NAME LIKE '{prefix}\\_%';"
        ));
        assert_eq!(times.trim(), distinct, "creation times of {prefix}");
        let report = mirror.probe().await;
        mirror
            .copy_everything_while(
                &report,
                format!(
                    "INSERT INTO {prefix}_left VALUES (2,'was left'); \
                     RENAME TABLE {prefix}_left TO {prefix}_x, {prefix}_right TO {prefix}_left, {prefix}_x TO {prefix}_right; \
                     RENAME TABLE {prefix}_stock TO {prefix}_stock_old, {prefix}_stock_new TO {prefix}_stock;"
                ),
            )
            .await;
        if distinct == "4" {
            for name in ["left", "right", "stock", "stock_new"] {
                assert!(mirror.flagged(&table(name)), "{name} was taken for another");
            }
        }
        mirror.cycle().await;
        let names = ["left", "right", "stock", "stock_old"].map(table);
        for name in &names {
            if !mirror.flagged(name) {
                mirror.assert_exact(name);
            }
            // Another table's rows are not an old state of this one: any
            // policy repairs them, and until then nobody is answered.
            let repairable = mirror
                .metadata()
                .tables_needing_auto_resync_under(DATABASE_ID, false)
                .expect("repairs");
            assert_eq!(repairable.contains(name), mirror.flagged(name), "{name}");
        }
        mirror.assert_exact("a_first");
        let now = mirror.probe().await;
        for name in &names {
            if mirror.flagged(name) {
                mirror.recopy(&now, name).await.expect("repair");
            }
            mirror.source(&format!("INSERT INTO {name} VALUES (9,'live');"));
        }
        mirror.cycle().await;
        for name in &names {
            mirror.assert_exact(name);
        }
    }
}

/// A table that is made anew under the name of a paused one is copied as it is
/// then, and held still like the one before it: from its copy on, and not from
/// the next cycle. Without a key it would be set aside for a change of a row.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_paused_table_that_is_dropped_and_created_again_stays_paused() {
    let mirror = Mirror::of(
        "CREATE TABLE line (id INT PRIMARY KEY); INSERT INTO line VALUES (1); \
         CREATE TABLE loose (id INT); INSERT INTO loose VALUES (1);",
    )
    .await;
    mirror.cycle().await;
    let names = ["line", "loose"];
    let metadata = mirror.metadata();
    for name in names {
        metadata.pause_table(DATABASE_ID, name).expect("pause");
    }
    let paused = || metadata.paused_tables(DATABASE_ID).expect("read").len();
    mirror.source("DROP TABLE line; DROP TABLE loose;");
    mirror.cycle().await;
    assert_eq!(paused(), 2, "dropped");
    mirror.source(
        "CREATE TABLE line (id INT PRIMARY KEY); INSERT INTO line VALUES (7); \
         CREATE TABLE loose (id INT); INSERT INTO loose VALUES (7);",
    );
    let (report, targets) = mirror.open();
    let options = CdcOptions {
        blocking: false,
        follow: Some(std::time::Duration::from_secs(8)),
        new_table_root: Some(mirror.root.clone()),
        auto_include_new_tables: true,
        ..CdcOptions::default()
    };
    let cycle = Box::pin(run_cdc(
        &mirror.pool,
        &mirror.metadata_path,
        DATABASE_ID,
        &report,
        targets,
        options,
    ));
    let writes = async {
        while names.iter().any(|name| {
            let states = mirror.states();
            states.get(*name).is_none_or(|state| state != "streaming")
        }) {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        mirror.source(
            "INSERT INTO line VALUES (8); INSERT INTO loose VALUES (8); DELETE FROM loose WHERE id = 7;",
        );
    };
    let (followed, ()) = tokio::join!(cycle, writes);
    drop(followed.expect("a followed cycle"));
    assert_eq!(paused(), 2, "created again");
    for name in names {
        assert!(!mirror.flagged(name), "{:?}", mirror.states());
        assert_eq!(mirror.mirrored(name), ["7"], "{name}");
        let recopied = metadata.resume_table(DATABASE_ID, name).expect("resume");
        assert!(recopied, "{name} has missed a change");
    }
}

/// The rows a cascade removed are looked for at the source, by the table's
/// name. With a rename still to be read that name is another table's, and what
/// was found there moves along with the rename: the table is copied then.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_repair_that_read_the_table_that_took_the_name_costs_a_copy() {
    repairs_behind_a_swap(true).await;
}

/// The same for an account that may not ask where the log ends. The source
/// tells it which transactions it has, and a stream by their names needs no
/// more, for a repair as for the copy that follows.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn so_does_one_of_an_account_that_may_not_ask_for_the_log() {
    repairs_behind_a_swap(false).await;
}

async fn repairs_behind_a_swap(told: bool) {
    let mut mirror =
        Mirror::of("CREATE TABLE cart (id INT PRIMARY KEY); INSERT INTO cart VALUES (1),(2),(3);")
            .await;
    if !told {
        mirror.revoke("REPLICATION CLIENT");
    }
    for (prefix, full) in [("a", false), ("b", true)] {
        let (line, spare) = (format!("{prefix}_line"), format!("{prefix}_spare"));
        let table = |name: &str| {
            format!(
                "CREATE TABLE {name} (id INT PRIMARY KEY, cart_id INT, v VARCHAR(20), \
                   FOREIGN KEY (cart_id) REFERENCES cart (id) ON DELETE CASCADE);"
            )
        };
        mirror.source(&format!(
            "{}{} INSERT INTO cart VALUES (1),(2),(3) ON DUPLICATE KEY UPDATE id = cart.id; \
             INSERT INTO {line} VALUES (1,1,'of line'),(2,2,'of line'),(3,3,'of line'); \
             INSERT INTO {spare} VALUES (2,3,'of spare'),(4,3,'of spare');",
            table(&line),
            table(&spare),
        ));
        mirror.cycle().await;
        let repair = async || {
            mirror
                .repair(&mirror.pool, &line, full)
                .await
                .expect("repair");
        };
        // With nothing ahead a repair costs no copy, now or at a rename that
        // comes after it.
        mirror.source("DELETE FROM cart WHERE id = 1;");
        mirror.cycle().await;
        repair().await;
        mirror.assert_exact(&line);
        let aside = format!("{prefix}_aside");
        mirror.source(&format!(
            "RENAME TABLE {line} TO {aside}; RENAME TABLE {aside} TO {line};"
        ));
        mirror.cycle().await;
        mirror.assert_exact(&line);

        mirror.source("DELETE FROM cart WHERE id = 2;");
        mirror.cycle().await;
        mirror.source(&format!(
            "RENAME TABLE {line} TO {aside}, {spare} TO {line}, {aside} TO {spare};"
        ));
        repair().await;
        mirror.cycle().await;
        // `spare` is the table that was repaired as `line`.
        assert!(
            mirror.flagged(&spare),
            "{spare} holds {:?}",
            mirror.mirrored(&spare)
        );
        mirror.source("DELETE FROM cart WHERE id = 3;");
        let now = mirror.probe().await;
        mirror
            .recopy(&now, &spare)
            .await
            .expect("the copy it is owed");
        mirror.cycle().await;
        mirror.assert_exact(&spare);
    }
}

/// While a source is moved to or from names for its transactions it has some
/// without. No server sends its log by the names then, nor a transaction that
/// has none once all have them again, so a stream never meets one. A mark that
/// has nothing but the names would call it new, and there is none either: the
/// copy of one table is refused.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires mysql:8.4 and mysql:5.7 on the configured Docker host"]
async fn a_source_with_transactions_that_have_no_name_gets_no_mark_by_names() {
    for image in ["mysql:8.4", "mysql:5.7"] {
        let arguments = [
            "--server-id=315",
            "--log-bin=mysql-bin",
            "--binlog-format=ROW",
            "--gtid-mode=ON",
            "--enforce-gtid-consistency=ON",
        ];
        let source = MysqlContainer::start_variant("permissive", image, "mysql", &arguments)
            .unwrap_or_else(|error| panic!("{error}"));
        let line = "CREATE TABLE line (id INT PRIMARY KEY); INSERT INTO line VALUES (1);";
        let mut mirror = Mirror::on(source, line).await;
        mirror.cycle().await;
        mirror.revoke("REPLICATION CLIENT");
        mirror.source(
            "SET GLOBAL gtid_mode = ON_PERMISSIVE; INSERT INTO line VALUES (2); \
             SET gtid_next = 'ANONYMOUS'; INSERT INTO line VALUES (3);",
        );
        let refused = mirror.recopy(&mirror.probe().await, "line").await;
        let refused = refused.expect_err(image).to_string();
        assert!(refused.contains("cannot be fenced"), "{image}: {refused}");
        let mark = pintail_meta::CopyMark::Holds;
        let mark = mirror.metadata().copy_mark(mark, DATABASE_ID, "line");
        assert_eq!(mark.expect("read"), None, "{image}");

        mirror.source("SET GLOBAL gtid_mode = ON; INSERT INTO line VALUES (4);");
        // The server refuses to send the one without a name, so everything is
        // copied and followed from there.
        let caught_up = mirror.try_cycle_with(true).await.expect(image);
        assert!(
            caught_up.recopied,
            "{image} sent a transaction without a name"
        );
        drop(caught_up);
        mirror.assert_exact("line");
        mirror.source("SET GLOBAL gtid_mode = ON_PERMISSIVE;");
        let waits = mirror.try_cycle_with(true).await.expect(image);
        assert!(!waits.recopied && waits.stream.waits_for_source, "{image}");
    }
}

/// `gtid_mode` leaves ON while rows are read, and is ON again before the stream
/// looks: it goes on then and meets the rename. The rows are refused as long as
/// nothing can say how far the source had got when they were read.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn rows_read_while_some_transactions_get_no_name_are_not_stored() {
    let table = |name: &str| {
        format!(
            "SET TIMESTAMP = 1700000000; CREATE TABLE {name} (id INT PRIMARY KEY, v VARCHAR(20)); \
             INSERT INTO {name} VALUES (1,'of {name}');"
        )
    };
    let swap = |one: &str, other: &str| {
        format!("RENAME TABLE {one} TO aside, {other} TO {one}, aside TO {other};")
    };
    let away = "SET GLOBAL gtid_mode = ON_PERMISSIVE;";
    let mut mirror = Mirror::of(&["first", "line", "other", "spare"].map(table).concat()).await;
    mirror.revoke("REPLICATION CLIENT");
    mirror.cycle().await;
    // A repair.
    mirror.source(&format!("{}{away}", swap("line", "spare")));
    let repaired = mirror.repair(&mirror.pool, "line", true).await;
    let held = mirror.mirrored("line");
    assert!(
        repaired.is_err() && held == ["1\tof line"],
        "{repaired:?}, {held:?}"
    );
    mirror.source("SET GLOBAL gtid_mode = ON;");
    mirror
        .repair(&mirror.pool, "line", true)
        .await
        .expect("repair");
    mirror.cycle().await;
    assert!(mirror.flagged("spare"), "{:?}", mirror.states());
    let now = mirror.probe().await;
    mirror
        .recopy(&now, "spare")
        .await
        .expect("the copy it is owed");
    mirror.cycle().await;
    for name in ["line", "spare"] {
        mirror.assert_exact(name);
    }
    // A copy, that has read its first table by then: of a mirror that knew
    // the mode was ON, one that found it otherwise, and one that is polled. No
    // stream comes past the last one.
    for (begins, polled) in [
        ("ON", false),
        ("ON_PERMISSIVE", false),
        ("ON_PERMISSIVE", true),
    ] {
        mirror.source(&format!("SET GLOBAL gtid_mode = {begins};"));
        let metadata = mirror.metadata();
        if polled {
            metadata
                .set_database_mode(DATABASE_ID, "polling", NOW)
                .expect("polling");
        }
        let report = mirror.probe().await;
        metadata
            .begin_resnapshot(DATABASE_ID, None, NOW)
            .expect("begin the copy");
        let container = mirror.mysql.name.clone();
        let meanwhile = std::sync::Mutex::new(Some(format!("{}{away}", swap("other", "spare"))));
        let copied = mirror
            .copy_watched(&report, &["first", "other"], move |_| {
                if let Some(sql) = meanwhile.lock().expect("once").take() {
                    super::query_container(&container, "mysql", &sql).expect("meanwhile");
                }
            })
            .await;
        let refused = copied.err().map(|error| error.to_string());
        let refused = refused.unwrap_or_default();
        assert_eq!(
            refused.contains("gtid_mode"),
            !polled,
            "{begins}, polled {polled}: {refused}"
        );
        assert_eq!(refused.is_empty(), polled, "{refused}");
    }
}

/// Rows that were read are stored with how far the source had got. A source
/// that goes away before it says so has not said that it has no position: what
/// was read is dropped, and read again when it is back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_source_that_goes_before_it_says_how_far_it_had_got_leaves_nothing_behind() {
    let table = |name: &str| {
        format!(
            "CREATE TABLE {name} (id INT PRIMARY KEY, cart_id INT, v VARCHAR(20), \
               FOREIGN KEY (cart_id) REFERENCES cart (id) ON DELETE CASCADE);"
        )
    };
    let mut schema = "CREATE TABLE cart (id INT PRIMARY KEY); \
                      INSERT INTO cart VALUES (1),(2),(3);"
        .to_owned();
    for prefix in ["a", "b"] {
        write!(
            schema,
            "{}{} INSERT INTO {prefix}_line VALUES (1,1,'of line'),(2,2,'of line'); \
             INSERT INTO {prefix}_spare VALUES (2,3,'of spare'),(4,3,'of spare');",
            table(&format!("{prefix}_line")),
            table(&format!("{prefix}_spare")),
        )
        .expect("write to a string");
    }
    let mirror = Mirror::of(&schema).await;
    let (relay, pool) = mirror.relayed();
    mirror.source("DELETE FROM cart WHERE id = 2;");
    mirror.cycle().await;
    for (prefix, full) in [("a", false), ("b", true)] {
        let (line, spare) = (format!("{prefix}_line"), format!("{prefix}_spare"));
        mirror.source(&format!(
            "RENAME TABLE {line} TO {prefix}_aside, {spare} TO {line}, {prefix}_aside TO {spare};"
        ));
        relay.cut_at("LOG STATUS", 0);
        let repaired = mirror.repair(&pool, &line, full).await;
        assert!(
            relay.has_cut(),
            "{line}: nobody asked how far the source is"
        );
        let held = mirror.mirrored(&line);
        assert!(
            repaired.is_err() && held.iter().all(|row| row.ends_with("of line")),
            "{repaired:?}, and {line} holds {held:?}"
        );
        // The same again, with an answer.
        mirror.repair(&pool, &line, full).await.expect("repair");
        mirror.cycle().await;
        assert!(mirror.flagged(&spare), "{spare} is owed a copy");
    }

    // A copy asks before it reads, and again with each table in hand.
    let position = async || {
        let metadata = mirror.metadata();
        let checkpoint = metadata.snapshot_checkpoint(DATABASE_ID);
        checkpoint.expect("read").expect("a checkpoint")
    };
    let before = position().await;
    let report = mirror.probe().await;
    for before in [0, 1] {
        mirror
            .metadata()
            .supersede_table_generation(DATABASE_ID, "a_spare", false)
            .expect("the old copy goes");
        mirror.store_probe(&report);
        let _absent =
            std::fs::remove_dir_all(pintail_store::table_directory(&mirror.root, "a_spare"));
        relay.cut_at("LOG STATUS", before);
        let copied = mirror
            .copy_through(
                &pool,
                &report,
                &["a_spare"],
                SnapshotOptions::default(),
                |_| {},
            )
            .await;
        assert!(relay.has_cut(), "{before}: nobody asked");
        assert!(
            copied.is_err() || !copied.expect("a copy").failed.is_empty(),
            "{before}: a copy without its position"
        );
    }
    assert_eq!(position().await, before);
    mirror.recopy(&report, "a_spare").await.expect("the copy");
    mirror.cycle().await;
    mirror.assert_exact("a_spare");

    // The first copy. What it has recorded of its position is kept by the
    // attempts after it, and one that has none is that of a source to poll.
    mirror
        .metadata()
        .begin_resnapshot(DATABASE_ID, None, NOW)
        .expect("begin the copy");
    let _absent = std::fs::remove_dir_all(&mirror.root);
    relay.cut_at("LOG STATUS", 0);
    let copied = mirror
        .copy_through(
            &pool,
            &report,
            &["cart"],
            SnapshotOptions::default(),
            |_| {},
        )
        .await;
    assert!(relay.has_cut(), "nobody asked");
    let recorded = mirror.metadata().snapshot_checkpoint(DATABASE_ID);
    assert!(copied.is_err(), "copied");
    assert_eq!(recorded.expect("read"), None);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_name_in_other_letters_keeps_every_table_its_own_through_a_full_copy() {
    let mirror = Mirror::of(
        "CREATE TABLE alpha (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO alpha VALUES (1,'alpha');\
         CREATE TABLE beta (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO beta VALUES (1,'beta');\
         CREATE TABLE omega (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO omega VALUES (1,'omega');",
    )
    .await;
    // The stream never reads the rename: its log is gone.
    mirror.source("RENAME TABLE omega TO OMEGA; FLUSH BINARY LOGS;");
    let status = mirror.source("SHOW BINARY LOG STATUS;");
    let current = status.split('\t').next().expect("file");
    mirror.source(&format!("PURGE BINARY LOGS TO '{current}';"));
    mirror
        .cycle_writing_after_a_full_copy(
            "INSERT INTO alpha VALUES (9,'alpha'); INSERT INTO beta VALUES (9,'beta');",
        )
        .await;
    for table in ["alpha", "beta"] {
        mirror.assert_exact(table);
    }
}

/// A database whose name only begins like the mirrored one is not it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_dropped_neighbour_database_takes_nothing() {
    let mirror = Mirror::of(
        "CREATE TABLE Orders (id INT PRIMARY KEY, v INT); INSERT INTO Orders VALUES (1,1),(2,2);\
         CREATE TABLE plain (id INT PRIMARY KEY); INSERT INTO plain VALUES (1);",
    )
    .await;
    mirror.source(
        "CREATE DATABASE `app-staging`; DROP DATABASE `app-staging`;\
         CREATE DATABASE app_old; DROP DATABASE IF EXISTS `app_old`;\
         INSERT INTO plain VALUES (2); INSERT INTO Orders VALUES (3,3);",
    );
    mirror.cycle().await;
    for table in ["Orders", "plain"] {
        mirror.assert_exact(table);
    }
}

/// A DROP of the mirrored database sets aside each of its tables under the
/// name the table has, in whatever letters: made again under the same
/// names, what the mirror held is nobody's.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_dropped_database_takes_every_table_in_whatever_letters() {
    let mirror = Mirror::of(
        "CREATE TABLE Orders (id INT PRIMARY KEY, v INT); INSERT INTO Orders VALUES (1,1),(2,2);\
         CREATE TABLE plain (id INT PRIMARY KEY); INSERT INTO plain VALUES (1);",
    )
    .await;
    mirror.source(
        "DROP DATABASE app; CREATE DATABASE app; USE app;\
         CREATE TABLE Orders (id INT PRIMARY KEY, v INT); INSERT INTO Orders VALUES (9,9);",
    );
    mirror.cycle().await;
    let states = mirror.states();
    // Either set aside or followed anew, never the old rows as live.
    if states
        .get("Orders")
        .is_some_and(|state| state == "streaming")
    {
        mirror.assert_exact("Orders");
    }
    assert!(
        states.get("plain").is_none_or(|state| state != "streaming"),
        "{states:?}"
    );
}

/// A table copied after a DROP of the whole database holds the table made
/// again since: the DROP passes it over, as a DROP of the table alone does.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_dropped_database_the_copy_was_made_after_keeps_the_copy() {
    let mirror = Mirror::of(
        "CREATE TABLE remade (id INT PRIMARY KEY, v INT); INSERT INTO remade VALUES (1,1);",
    )
    .await;
    mirror.source(
        "DROP DATABASE app; CREATE DATABASE app; USE app;\
         CREATE TABLE remade (id INT PRIMARY KEY, v INT); INSERT INTO remade VALUES (2,2);",
    );
    let now = mirror.probe().await;
    mirror.recopy(&now, "remade").await.expect("recopy");
    let (report, targets) = mirror.open();
    run_cdc(
        &mirror.pool,
        &mirror.metadata_path,
        DATABASE_ID,
        &report,
        targets,
        CdcOptions {
            blocking: false,
            auto_include_new_tables: false,
            new_table_root: Some(mirror.root.clone()),
            ..CdcOptions::default()
        },
    )
    .await
    .expect("catch-up");
    assert_eq!(
        mirror.states().get("remade").map(String::as_str),
        Some("streaming")
    );
    mirror.assert_exact("remade");
}

/// Statements as MySQL 8.4 and MariaDB 11 log them, spelt every way they
/// accept: each changes what it says and nothing else.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires MySQL 8.4 and MariaDB 11 on the configured Docker host"]
async fn statements_are_read_however_the_servers_log_them() {
    for (label, image, client) in [
        ("spelt-mysql84", "mysql:8.4", "mysql"),
        ("spelt-mariadb11", "mariadb:11", "mariadb"),
    ] {
        let mysql = MysqlContainer::start_variant(
            label,
            image,
            client,
            &[
                "--server-id=187",
                "--log-bin=mysql-bin",
                "--binlog-format=ROW",
                "--binlog-row-image=FULL",
            ],
        )
        .unwrap_or_else(|error| panic!("{label}: {error}"));
        let mirror = Mirror::on(
            mysql,
            "CREATE TABLE quoted (id INT PRIMARY KEY); INSERT INTO quoted VALUES (1),(2);\
             CREATE TABLE broken (id INT PRIMARY KEY); INSERT INTO broken VALUES (1),(2);\
             CREATE TABLE set_for (id INT PRIMARY KEY); INSERT INTO set_for VALUES (1);\
             CREATE TABLE ukeyed (a INT NOT NULL, b INT, UNIQUE KEY ux (a)); INSERT INTO ukeyed VALUES (1,1),(2,2);\
             CREATE TABLE indexed (id INT PRIMARY KEY, v INT, KEY ix (v)); INSERT INTO indexed VALUES (1,1);\
             CREATE TABLE parted (id INT PRIMARY KEY) PARTITION BY HASH(id) PARTITIONS 2; INSERT INTO parted VALUES (1),(2);\
             CREATE TABLE emptied (id INT PRIMARY KEY) PARTITION BY HASH(id) PARTITIONS 2; INSERT INTO emptied VALUES (1),(2);\
             CREATE TABLE same_name (id INT PRIMARY KEY); INSERT INTO same_name VALUES (1);\
             CREATE TABLE swapped (id INT PRIMARY KEY); INSERT INTO swapped VALUES (1);\
             CREATE TABLE waited (id INT PRIMARY KEY); INSERT INTO waited VALUES (1);\
             CREATE DATABASE other; CREATE TABLE other.same_name (id INT PRIMARY KEY);\
             CREATE TABLE other.parted_x (id INT PRIMARY KEY) PARTITION BY RANGE (id) \
               (PARTITION p0 VALUES LESS THAN (10), PARTITION p1 VALUES LESS THAN MAXVALUE);",
        )
        .await;
        let mariadb = client == "mariadb";
        mirror.source(&format!(
            "TRUNCATE`quoted`; INSERT INTO quoted VALUES (3);\
             TRUNCATE\nbroken; INSERT INTO broken VALUES (4);\
             {}\
             DROP INDEX ux ON ukeyed;\
             DROP INDEX ix ON indexed;\
             ALTER TABLE parted ANALYZE PARTITION p0, p1;\
             ALTER TABLE emptied TRUNCATE PARTITION p0;\
             USE other; ALTER TABLE same_name PARTITION BY HASH(id) PARTITIONS 2; TRUNCATE same_name; USE app;\
             ALTER TABLE other.parted_x EXCHANGE PARTITION p0 WITH TABLE app.swapped;\
             CREATE VIEW vt AS SELECT TRUNCATE(v, 2) AS t FROM indexed;\
             CREATE TRIGGER tq BEFORE INSERT ON quoted FOR EACH ROW SET NEW.id = TRUNCATE(NEW.id, 0);\
             {}\
             INSERT INTO waited_b VALUES (2);\
             INSERT INTO same_name VALUES (2); INSERT INTO parted VALUES (3); INSERT INTO indexed VALUES (2,2);",
            if mariadb {
                "SET STATEMENT max_statement_time=60 FOR TRUNCATE TABLE set_for; INSERT INTO set_for VALUES (5);"
            } else {
                "TRUNCATE TABLE set_for; INSERT INTO set_for VALUES (5);"
            },
            if mariadb {
                "RENAME TABLE waited WAIT 5 TO waited_b;"
            } else {
                "RENAME TABLES waited TO waited_b;"
            }
        ));
        mirror.cycle().await;
        for table in [
            "quoted",
            "broken",
            "set_for",
            "indexed",
            "parted",
            "same_name",
            "waited_b",
        ] {
            mirror.assert_exact(table);
        }
        // The key a keyless table was read by is gone, a partition's rows
        // with it, and a table's rows exchanged with another database's
        // partition: each is copied again.
        for table in ["ukeyed", "emptied", "swapped"] {
            assert!(
                mirror.flagged(table),
                "{label}: {table} {:?}",
                mirror.states()
            );
        }
    }
}

/// While a large batch is stored the stream is read ahead. A statement with a
/// # comment before it is a statement there too: passed over as if it were
/// only the comment, it changed nothing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_statement_behind_a_comment_is_read_beside_a_large_batch() {
    use mysql_async::prelude::Queryable as _;

    let mirror = Mirror::of(
        "CREATE TABLE loaded (id INT PRIMARY KEY, v TEXT); INSERT INTO loaded VALUES (0,'');\
         CREATE TABLE emptied (id INT PRIMARY KEY); INSERT INTO emptied VALUES (1),(2);\
         GRANT ALL ON app.* TO 'pintail'@'%';",
    )
    .await;
    // Over a connection of its own: the client may drop comments.
    let mut writer = mirror.pool.get_conn().await.expect("writer");
    for statement in [
        "SET SESSION cte_max_recursion_depth = 100000",
        // 36 MB in one transaction: its batch is full as soon as it is read,
        // and the statement after it is next in the log.
        "INSERT INTO loaded WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL \
           SELECT n + 1 FROM seq WHERE n < 8000) SELECT n, REPEAT('x', 4500) FROM seq",
        "# note\nTRUNCATE TABLE emptied",
        "INSERT INTO emptied VALUES (3)",
    ] {
        writer.query_drop(statement).await.expect(statement);
    }
    let before = pintail_cdc::batches_read_ahead();
    mirror.cycle().await;
    assert!(
        pintail_cdc::batches_read_ahead() > before,
        "the large batch was stored off the stream"
    );
    mirror.assert_exact("emptied");
    mirror.assert_exact("loaded");
}

/// Which new tables a cycle takes in by themselves.
#[derive(Clone, Copy, Debug)]
enum Takes {
    Any,
    Only(&'static str),
    Except(&'static [&'static str]),
    None,
}

/// How often a copy asks for the tables in use before it goes on without the
/// global read lock.
const LOOKS_OF_A_COPY: u64 = 10;

/// How often the source was asked for the tables in use.
async fn looks_at_open_tables(connection: &mut mysql_async::Conn) -> u64 {
    use mysql_async::prelude::Queryable as _;

    let (_, looks): (String, u64) = connection
        .query_first("SHOW GLOBAL STATUS LIKE 'Com_show_open_tables'")
        .await
        .expect("status")
        .expect("a row");
    looks
}

impl Mirror {
    /// Runs a cycle, and one of `changes` at the source each time the copy of
    /// the new `table` has begun and has not read it yet: a held table makes
    /// a copy wait before it takes its position. Returns how many ran.
    ///
    /// The copies are told apart by what they ask the source, which counts it.
    /// Between one that is refused and the next there can be a millisecond:
    /// the table's state changes there and back unseen.
    async fn cycle_changing(&self, table: &str, changes: &[&str], takes: Takes) -> usize {
        use mysql_async::prelude::Queryable as _;

        let mut holder = self.pool.get_conn().await.expect("holder");
        holder
            .query_drop("LOCK TABLES held READ")
            .await
            .expect("hold");
        let mut writer = self.pool.get_conn().await.expect("writer");
        let ended = std::sync::atomic::AtomicBool::new(false);
        let run = async {
            self.cycle_taking(takes).await;
            ended.store(true, std::sync::atomic::Ordering::Release);
        };
        let before = looks_at_open_tables(&mut writer).await;
        let change = async {
            let (mut ran, mut last) = (0, 0);
            while ran < changes.len() && !ended.load(std::sync::atomic::Ordering::Acquire) {
                let looks = looks_at_open_tables(&mut writer).await - before;
                let copy = looks.div_ceil(LOOKS_OF_A_COPY);
                let state = self.states_of_all().get(table).cloned();
                if copy > last && state.as_deref() == Some("snapshotting") {
                    writer.query_drop(changes[ran]).await.expect(changes[ran]);
                    ran += 1;
                    last = copy;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            ran
        };
        let ((), ran) = tokio::join!(run, change);
        let looks = looks_at_open_tables(&mut writer).await - before;
        assert_eq!(looks % LOOKS_OF_A_COPY, 0, "a copy looks {looks} times");
        holder.query_drop("UNLOCK TABLES").await.expect("let go");
        ran
    }

    /// A cycle under the rules for new tables that `takes` says.
    async fn cycle_taking(&self, takes: Takes) {
        let (report, targets) = self.open();
        let named = |name: &str| BTreeSet::from([name.to_owned()]);
        let (only, except) = match takes {
            Takes::Only(name) => (named(name), BTreeSet::new()),
            Takes::Except(tables) => {
                let except = tables.iter().map(|name| (*name).to_owned()).collect();
                (BTreeSet::new(), except)
            }
            Takes::Any | Takes::None => (BTreeSet::new(), BTreeSet::new()),
        };
        let options = CdcOptions {
            blocking: false,
            new_table_root: Some(self.root.clone()),
            auto_include_new_tables: !matches!(takes, Takes::None),
            new_table_includes: only,
            new_table_excludes: except,
            ..CdcOptions::default()
        };
        let run = run_cdc(
            &self.pool,
            &self.metadata_path,
            DATABASE_ID,
            &report,
            targets,
            options,
        );
        Box::pin(run).await.expect("catch-up");
    }

    fn states_of_all(&self) -> BTreeMap<String, String> {
        let tables = self.metadata().tables(DATABASE_ID).expect("tables");
        tables
            .into_iter()
            .map(|table| (table.name, table.state))
            .collect()
    }
}

const HELD: &str = "CREATE TABLE held (id INT PRIMARY KEY);\
     CREATE TABLE beside (id INT PRIMARY KEY); INSERT INTO beside VALUES (1);\
     GRANT ALL ON app.* TO 'pintail'@'%';";

/// A migration makes a table and alters it at once. The copy of the new table
/// is refused, as it is not the one that was probed, and made again from what
/// it is by then: it does not leave service, and the statement behind that
/// copy is not applied to it a second time.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_new_table_changed_before_its_copy_is_copied_as_it_is_then() {
    let mirror = Mirror::of(HELD).await;
    // Under a list that names the table as it was made, too: followed once, it
    // is followed under any name.
    for (change, name, takes) in [
        (
            "ALTER TABLE made ADD COLUMN note VARCHAR(20) DEFAULT 'n' AFTER id",
            "made",
            Takes::Any,
        ),
        ("RENAME TABLE made TO moved", "moved", Takes::Any),
        ("RENAME TABLE made TO moved", "moved", Takes::Only("made")),
        ("DROP TABLE made", "", Takes::Any),
        ("DROP TABLE made", "", Takes::Only("made")),
    ] {
        mirror.source(
            "CREATE TABLE made (id INT PRIMARY KEY, v INT); INSERT INTO made VALUES (1,10);",
        );
        assert_eq!(
            mirror.cycle_changing("made", &[change], takes).await,
            1,
            "{change}"
        );
        let flagged = mirror.states_of_all();
        assert_ne!(
            flagged.get("made").map(String::as_str),
            Some("needs_resync"),
            "{change}"
        );
        // The source had sent the end of its log before the change ran.
        mirror.cycle_taking(takes).await;
        let states = mirror.states_of_all();
        assert_eq!(
            states.contains_key("made"),
            name == "made",
            "{change}: {states:?}"
        );
        let directory = pintail_store::table_directory(&mirror.root, "made");
        assert_eq!(directory.exists(), name == "made", "{change}: files");
        if name.is_empty() {
            continue;
        }
        assert!(!mirror.flagged(name), "{change}: {states:?}");
        mirror.assert_exact(name);
        mirror.source(&format!(
            "INSERT INTO {name} (id,v) VALUES (2,20); UPDATE {name} SET v = 11 WHERE id = 1;"
        ));
        mirror.cycle_taking(takes).await;
        assert!(
            !mirror.flagged(name),
            "{change}: {:?}",
            mirror.states_of_all()
        );
        mirror.assert_exact(name);
        mirror.source(&format!("DROP TABLE {name};"));
        mirror.cycle_taking(takes).await;
        mirror
            .metadata()
            .remove_table(DATABASE_ID, name)
            .expect("start over");
        let directory = pintail_store::table_directory(&mirror.root, name);
        std::fs::remove_dir_all(directory).expect("start over");
    }
}

/// One that is changed before every copy is set aside after the third, with
/// no row of any, and the stream goes on.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_new_table_changed_before_every_copy_does_not_hold_the_stream() {
    let mirror = Mirror::of(HELD).await;
    mirror.source(
        "CREATE TABLE made (id INT PRIMARY KEY, v INT); INSERT INTO made VALUES (1,10);\
         INSERT INTO beside VALUES (2);",
    );
    let changes = [
        "ALTER TABLE made ADD COLUMN a INT",
        "ALTER TABLE made ADD COLUMN b INT",
        "ALTER TABLE made ADD COLUMN c INT",
        "ALTER TABLE made ADD COLUMN d INT",
        "ALTER TABLE made ADD COLUMN e INT",
    ];
    assert_eq!(mirror.cycle_changing("made", &changes, Takes::Any).await, 3);
    assert!(mirror.flagged("made"), "{:?}", mirror.states_of_all());
    mirror.assert_exact("beside");
    let now = mirror.probe().await;
    let made = now.tables.iter().find(|table| table.name == "made");
    // The files are of the third probe's shape, before the last change.
    let mut third = made.expect("made").clone();
    third.columns.retain(|column| column.name != "c");
    let store = TableStore::open(
        pintail_store::table_directory(&mirror.root, "made"),
        third.table_schema().expect("schema"),
        StoreOptions::default(),
    )
    .expect("the third copy's store");
    assert!(store.snapshot().scan().expect("scan").is_empty());
    drop(store);
    mirror
        .recopy(&now, "made")
        .await
        .expect("the repair's copy");
    mirror.source("INSERT INTO made (id,v) VALUES (2,20);");
    mirror.cycle().await;
    mirror.assert_exact("made");
}

/// A followed name is given to another table, and that one is renamed before
/// it was copied. New tables are not taken in by themselves, and it is no new
/// one: the name was followed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_new_table_of_a_followed_name_stays_followed_when_renamed_before_its_copy() {
    let schema = format!(
        "{HELD} CREATE TABLE report (id INT PRIMARY KEY, v INT); INSERT INTO report VALUES (1,1);\
         CREATE DATABASE staging; CREATE TABLE staging.report (id INT PRIMARY KEY, v INT);\
         INSERT INTO staging.report VALUES (5,50);"
    );
    let mirror = Mirror::of(&schema).await;
    mirror.source("RENAME TABLE app.report TO app.report_old, staging.report TO app.report;");
    let change = "RENAME TABLE report TO report_v2";
    let ran = mirror
        .cycle_changing("report", &[change], Takes::None)
        .await;
    assert_eq!(ran, 1);
    mirror.source("INSERT INTO report_v2 VALUES (6,60); INSERT INTO report_old VALUES (2,2);");
    mirror.cycle_taking(Takes::None).await;
    let states = mirror.states_of_all();
    assert!(!states.contains_key("report"), "{states:?}");
    for table in ["report_v2", "report_old"] {
        assert!(!mirror.flagged(table), "{table}: {states:?}");
        mirror.assert_exact(table);
    }
}

/// The source is ahead of the stream by several statements that hand a
/// followed table on. Each is read when the name it gives is gone again, and
/// the table is followed to where it is, and to nothing else.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)] // one case after the other
async fn a_followed_table_is_followed_through_every_rename_read_late() {
    const SWAPPED_IN: &str = "RENAME TABLE app.report TO app.report_old, \
                              staging.report TO app.report";
    let cases: [(&str, Takes, &[&str], &[&str]); 7] = [
        (
            "renamed twice",
            Takes::None,
            &[
                SWAPPED_IN,
                "RENAME TABLE report TO v2",
                "RENAME TABLE v2 TO v3",
            ],
            &["report_old", "v3"],
        ),
        (
            "renamed and back",
            Takes::None,
            &[
                SWAPPED_IN,
                "RENAME TABLE report TO v2",
                "RENAME TABLE v2 TO report",
            ],
            &["report", "report_old"],
        ),
        (
            "replaced from elsewhere in between",
            Takes::None,
            &[
                SWAPPED_IN,
                "RENAME TABLE app.report TO staging.gone, staging.other TO app.report",
                "RENAME TABLE report TO v2",
            ],
            &["report_old", "v2"],
        ),
        (
            "replaced from here in between, both renamed on",
            Takes::None,
            &[
                SWAPPED_IN,
                "CREATE TABLE fresh (id INT PRIMARY KEY, v INT)",
                "RENAME TABLE report TO v2, fresh TO report",
                "RENAME TABLE report TO v3",
            ],
            &["report_old", "v2", "v3"],
        ),
        (
            "a new one the list names",
            Takes::Only("made"),
            &[
                "CREATE TABLE made (id INT PRIMARY KEY, v INT)",
                "RENAME TABLE made TO b",
                "RENAME TABLE b TO c",
            ],
            &["c", "report"],
        ),
        (
            "and dropped",
            Takes::Only("made"),
            &[
                "CREATE TABLE made (id INT PRIMARY KEY, v INT)",
                "RENAME TABLE made TO b",
                "DROP TABLE b",
            ],
            &["report"],
        ),
        (
            "nobody's",
            Takes::None,
            &[
                "CREATE TABLE made (id INT PRIMARY KEY, v INT)",
                "RENAME TABLE made TO b",
            ],
            &["report"],
        ),
    ];
    let schema = format!(
        "{HELD} CREATE TABLE report (id INT PRIMARY KEY, v INT); INSERT INTO report VALUES (1,1);\
         CREATE DATABASE staging; CREATE TABLE staging.report (id INT PRIMARY KEY, v INT);\
         INSERT INTO staging.report VALUES (5,50);\
         CREATE TABLE staging.other (id INT PRIMARY KEY, v INT);\
         INSERT INTO staging.other VALUES (6,60);"
    );
    for (case, takes, statements, followed) in cases {
        let mirror = Mirror::of(&schema).await;
        for statement in statements {
            mirror.source(&format!("{statement};"));
        }
        for round in 0..2 {
            mirror.cycle_taking(takes).await;
            let rows = mirror.states_of_all();
            let mut expected = vec!["beside", "held"];
            expected.extend(followed);
            expected.sort_unstable();
            assert_eq!(
                rows.keys().collect::<Vec<_>>(),
                expected,
                "{case}: {rows:?}"
            );
            for table in followed {
                mirror.assert_exact(table);
                if round == 0 {
                    mirror.source(&format!("INSERT INTO {table} VALUES (9,90);"));
                }
            }
        }
    }
}

/// An operator's probe reads the source, and is stored only once the stream
/// has read what the source did meanwhile. Every table stays as the stream
/// left it: renamed, made again with its key columns the other way round, or
/// new.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_probe_stored_late_undoes_nothing_the_stream_did_since() {
    let mirror = Mirror::of(
        "CREATE TABLE live (id INT PRIMARY KEY, v INT); INSERT INTO live VALUES (1,1);\
         CREATE TABLE turned (a INT, b INT, v INT, PRIMARY KEY (a, b));\
         INSERT INTO turned VALUES (1,2,0);",
    )
    .await;
    let begun = ProbeStart::now(&mirror.metadata(), DATABASE_ID).expect("begun");
    let late = begun.found(mirror.probe().await);
    mirror.source(
        "RENAME TABLE live TO moved; CREATE TABLE made (id INT PRIMARY KEY);\
         DROP TABLE turned; CREATE TABLE turned (a INT, b INT, v INT, PRIMARY KEY (b, a));\
         INSERT INTO turned VALUES (1,2,0),(2,1,0);",
    );
    mirror.cycle().await;
    store_live_probe(&mirror.metadata(), DATABASE_ID, &late, Own::None).expect("store");
    let listed = mirror.open().0.tables;
    let noted = listed.iter().map(|table| table.warnings.len());
    assert_eq!(noted.sum::<usize>(), 0, "none is missed: {listed:?}");
    let listed = listed.iter().map(|table| table.name.as_str());
    assert_eq!(
        listed.collect::<BTreeSet<_>>(),
        ["made", "moved", "turned"].into()
    );
    mirror.source(
        "UPDATE turned SET v = v + a; DELETE FROM turned WHERE a = 1;\
         INSERT INTO moved VALUES (2,2); INSERT INTO made VALUES (1);",
    );
    mirror.cycle().await;
    for table in ["made", "moved", "turned"] {
        mirror.assert_exact(table);
    }
}

/// A run dies between a rename and the copy of the table that the same
/// statement puts under the old name. Read again, the statement still knows
/// that the name was followed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_followed_name_stays_followed_after_a_death_before_its_new_table_is_copied() {
    for (case, statements) in [
        (
            "from elsewhere",
            "RENAME TABLE app.report TO app.report_old, staging.report TO app.report",
        ),
        (
            "from here",
            "CREATE TABLE fresh (id INT PRIMARY KEY, v INT);\
             RENAME TABLE report TO report_old, fresh TO report",
        ),
        (
            "and renamed on since",
            "RENAME TABLE app.report TO app.report_old, staging.report TO app.report;\
             RENAME TABLE report TO report_v2",
        ),
    ] {
        let mirror = Mirror::of(
            "CREATE TABLE report (id INT PRIMARY KEY, v INT); INSERT INTO report VALUES (1,1);\
             CREATE DATABASE staging; CREATE TABLE staging.report (id INT PRIMARY KEY, v INT);\
             INSERT INTO staging.report VALUES (5,50);",
        )
        .await;
        mirror.source(&format!("{statements};"));
        let control = Connection::open(&mirror.metadata_path).expect("control plane");
        // Dead once the first rename is stored: at the note that the name is
        // followed or at the copy, whichever is the next to write.
        control
            .execute_batch(
                "CREATE TRIGGER no_copy BEFORE INSERT ON tables WHEN NEW.state = 'snapshotting' \
                   BEGIN SELECT RAISE(ABORT, 'the process died here'); END;\
                 CREATE TRIGGER no_checkpoint BEFORE UPDATE ON checkpoints \
                   BEGIN SELECT RAISE(ABORT, 'the process died here'); END;",
            )
            .expect("arm");
        let died = mirror.try_cycle_with(false).await.err();
        let died = format!("{:?}", died.expect("the cycle ended"));
        assert!(died.contains("the process died here"), "{case}: {died}");
        control
            .execute_batch("DROP TRIGGER no_copy; DROP TRIGGER no_checkpoint")
            .expect("disarm");
        mirror.try_cycle_with(false).await.expect("catch-up");
        let new = if case == "and renamed on since" {
            "report_v2"
        } else {
            "report"
        };
        let states = mirror.states_of_all();
        assert_eq!(
            states.keys().collect::<Vec<_>>(),
            [new, "report_old"]
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>(),
            "{case}: {states:?}"
        );
        mirror.source(&format!("INSERT INTO {new} VALUES (9,90);"));
        mirror.try_cycle_with(false).await.expect("catch-up");
        mirror.assert_exact(new);
        mirror.assert_exact("report_old");
    }
}

/// The name of a table that is gone is given to another one in other letters.
/// It is one table here, and the source can rename it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_name_given_again_in_other_letters_is_one_table() {
    for statements in [
        "DROP TABLE Report; CREATE TABLE report (id INT PRIMARY KEY, v INT)",
        "RENAME TABLE app.Report TO app.old_report, staging.report TO app.report",
        "RENAME TABLE Report TO v2; RENAME TABLE v2 TO report",
    ] {
        let mirror = Mirror::of(
            "CREATE TABLE Report (id INT PRIMARY KEY, v INT); INSERT INTO Report VALUES (1,1);\
             CREATE DATABASE staging; CREATE TABLE staging.report (id INT PRIMARY KEY, v INT);",
        )
        .await;
        mirror.source(&format!("{statements}; INSERT INTO report VALUES (2,2);"));
        mirror.cycle().await;
        let rows = mirror.states_of_all();
        let named = rows
            .keys()
            .filter(|name| name.eq_ignore_ascii_case("report"));
        assert_eq!(named.collect::<Vec<_>>(), ["report"], "{statements}");
        mirror.assert_exact("report");
        mirror.source("RENAME TABLE report TO renamed; INSERT INTO renamed VALUES (3,3);");
        mirror.cycle().await;
        mirror.assert_exact("renamed");
    }
}

/// A table is set aside for a copy, and the source's next statement about it
/// is ahead when a probe is stored: no table is open for it when that is
/// read. The statement counts for it all the same.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_statement_about_a_table_that_is_not_open_counts() {
    for (statement, copied_ahead) in [
        ("DROP TABLE report", None),
        ("DROP DATABASE app; CREATE DATABASE app", None),
        ("RENAME TABLE report TO moved", Some("moved")),
        (
            "RENAME TABLE app.report TO staging.gone, staging.fresh TO app.report",
            None,
        ),
        // Its copy is of the second table: the DROP is of the first.
        (
            "DROP TABLE report; CREATE TABLE report (id INT PRIMARY KEY, v INT)",
            Some("report"),
        ),
    ] {
        let mirror = Mirror::of(
            "CREATE TABLE report (id INT PRIMARY KEY, v INT); INSERT INTO report VALUES (1,1);\
             CREATE DATABASE staging; CREATE TABLE staging.fresh (id INT PRIMARY KEY, v INT);\
             INSERT INTO staging.fresh VALUES (5,50);",
        )
        .await;
        mirror
            .metadata()
            .mark_table_needs_resync(DATABASE_ID, "report", "for a copy")
            .expect("set aside");
        mirror.source(&format!("{statement};"));
        let ahead = mirror.probe().await;
        if let Some(table) = copied_ahead {
            mirror.recopy(&ahead, table).await.expect("its copy");
        }
        let mut unlisted = ahead;
        unlisted.tables.retain(|table| table.name != "report");
        mirror.store_probe(&unlisted);
        assert!(
            mirror
                .open()
                .1
                .iter()
                .all(|table| table.source().name != "report")
        );
        mirror.cycle_taking(Takes::Only("nobody")).await;

        let live = mirror.states().into_keys().collect::<Vec<_>>();
        match statement.split(' ').next() {
            Some("DROP") if copied_ahead.is_none() => {
                assert!(live.is_empty(), "{statement}: {live:?}");
            }
            Some("RENAME") if copied_ahead.is_some() => {
                assert_eq!(live, ["moved"], "{statement}");
            }
            _ => {
                assert_eq!(live, ["report"], "{statement}");
                if copied_ahead.is_none() {
                    mirror.assert_exact("report");
                }
            }
        }
    }
}

/// A table was copied again after the source had put another one under its
/// name, and it is not open when that is read. The copy is of the table that
/// has the name: under every setting for new tables it stays as it is, is
/// opened where the statement is read, and is followed from there.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_copy_made_ahead_of_its_statement_stays_though_it_is_not_open() {
    for (statement, live) in [
        (
            "DROP TABLE report; CREATE TABLE report (id INT PRIMARY KEY, v INT)",
            &["fresh", "report"][..],
        ),
        (
            "RENAME TABLE report TO old, fresh TO report",
            &["old", "report"],
        ),
        (
            "RENAME TABLE app.report TO staging.gone, staging.other TO app.report",
            &["fresh", "report"],
        ),
    ] {
        for takes in [Takes::Any, Takes::None, Takes::Except(&["report"])] {
            for whole in [true, false] {
                let case = format!("{takes:?}, whole: {whole}, {statement}");
                let mirror = Mirror::of(
                    "CREATE TABLE report (id INT PRIMARY KEY, v INT);\
                     INSERT INTO report VALUES (1,1);\
                     CREATE TABLE fresh LIKE report; INSERT INTO fresh VALUES (5,50);\
                     CREATE DATABASE staging; CREATE TABLE staging.other LIKE report;",
                )
                .await;
                let mut unlisted = mirror.open().0;
                unlisted.tables.retain(|table| table.name != "report");
                mirror.source(&format!("{statement}; INSERT INTO report VALUES (7,70);"));
                let ahead = mirror.probe().await;
                mirror.recopy(&ahead, "report").await.expect("its copy");
                mirror.store_probe(&unlisted);
                mirror.source("INSERT INTO report VALUES (8,80); DELETE FROM report WHERE id = 7;");
                let control = Connection::open(&mirror.metadata_path).expect("control plane");
                if whole {
                    control
                        .execute_batch(
                            "CREATE TRIGGER once BEFORE UPDATE ON tables \
                               WHEN NEW.name = 'report' AND NEW.state = 'snapshotting' \
                               BEGIN SELECT RAISE(ABORT, 'it was copied already'); END;",
                        )
                        .expect("arm");
                } else {
                    mirror
                        .metadata()
                        .fail_table_copy(DATABASE_ID, "report", "cut short", true)
                        .expect("owed");
                }
                mirror.cycle_taking(takes).await;
                let states = mirror.states().into_keys().collect::<Vec<_>>();
                assert_eq!(states, live, "{case}");
                if whole {
                    mirror.assert_exact("report");
                    mirror.source("INSERT INTO report VALUES (9,90);");
                    mirror.cycle_taking(takes).await;
                    mirror.assert_exact("report");
                }
            }
        }
    }
}

/// A run dies inside the rename of a followed table that was never copied:
/// before the copy under the new name, before the old name goes, and before
/// the checkpoint. Alone, as the second of two renames in one statement, and
/// where another statement has renamed it on.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_followed_table_survives_a_death_inside_its_own_rename() {
    let cases = [
        ("RENAME TABLE report TO v2", "v2"),
        ("RENAME TABLE report TO v2, v2 TO v3", "v3"),
        (
            "RENAME TABLE report TO v2, v2 TO v3; RENAME TABLE v3 TO v4",
            "v4",
        ),
    ];
    let deaths = [
        "INSERT ON tables WHEN NEW.state = 'snapshotting' AND NEW.name = 'LAST'",
        "DELETE ON tables WHEN OLD.name = 'report' AND OLD.orphaned_at IS NOT NULL",
        "UPDATE ON checkpoints WHEN NOT EXISTS (SELECT 1 FROM tables WHERE name = 'report')",
    ];
    for ((rename, last), death) in cases
        .into_iter()
        .flat_map(|case| deaths.map(|death| (case, death)))
    {
        let mirror = Mirror::of(
            "CREATE TABLE report (id INT PRIMARY KEY, v INT); INSERT INTO report VALUES (1,1);\
             CREATE DATABASE staging; CREATE TABLE staging.report (id INT PRIMARY KEY, v INT);\
             INSERT INTO staging.report VALUES (5,50);",
        )
        .await;
        mirror.source(&format!(
            "RENAME TABLE app.report TO app.report_old, staging.report TO app.report; {rename};"
        ));
        // Only the copy under the last name is one the source can give.
        let control = Connection::open(&mirror.metadata_path).expect("control plane");
        control
            .execute_batch(&format!(
                "CREATE TRIGGER death BEFORE {} \
                   BEGIN SELECT RAISE(ABORT, 'the process died here'); END;",
                death.replace("LAST", last)
            ))
            .expect("arm");
        let died = mirror.try_cycle_with(false).await.err();
        let died = format!("{:?}", died.expect("the cycle ended"));
        assert!(
            died.contains("the process died here"),
            "{rename}, {death}: {died}"
        );
        control
            .execute_batch("DROP TRIGGER death;")
            .expect("disarm");
        mirror.try_cycle_with(false).await.expect("catch-up");
        mirror.source(&format!("INSERT INTO {last} VALUES (9,90);"));
        mirror.try_cycle_with(false).await.expect("catch-up");
        for table in [last, "report_old"] {
            let states = mirror.states();
            assert!(
                states.contains_key(table),
                "{table}: {rename}, {death}: {states:?}"
            );
            mirror.assert_exact(table);
        }
        let states = mirror.states_of_all();
        assert_eq!(states.len(), 2, "{rename}, {death}: {states:?}");
    }
}

/// A table was dropped, a copy found it missing, and no stream read its
/// `DROP`. Its row says what one whose rename is ahead says; but a `CREATE`
/// of the name proves that it is gone. The new table is mirrored if the
/// settings take it in, and what is kept of the old one goes only then.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_new_table_of_a_name_that_waits_is_mirrored_by_the_settings() {
    for made in [
        "CREATE TABLE report (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE staging.report LIKE beside; RENAME TABLE staging.report TO app.report",
        "CREATE TABLE unknown (id INT PRIMARY KEY); RENAME TABLE unknown TO report",
        "CREATE TABLE report (id INT PRIMARY KEY, v INT(6) UNSIGNED ZEROFILL) CHARSET utf8mb4",
    ] {
        for takes in [
            Takes::Except(&["report", "unknown", "moved"]),
            Takes::Only("beside"),
            Takes::None,
            Takes::Any,
        ] {
            let mirror = Mirror::of(
                "CREATE TABLE report (id INT PRIMARY KEY, v INT);\
                 INSERT INTO report VALUES (1,1),(2,2);\
                 CREATE TABLE beside (id INT PRIMARY KEY); CREATE DATABASE staging;",
            )
            .await;
            // The stream is past the DROP, and the row as a copy of the whole
            // database leaves it.
            mirror.source("DROP TABLE report;");
            mirror.cycle_taking(takes).await;
            mirror
                .metadata()
                .mark_table_orphaned(DATABASE_ID, "report", pintail_meta::SOURCE_LACKS_TABLE, NOW)
                .expect("found missing");
            let kept = pintail_store::table_directory(&mirror.root, "report");

            mirror.source(&format!("{made};"));
            mirror.cycle_taking(takes).await;
            let live = mirror.states();
            if matches!(takes, Takes::Any) {
                assert!(live.contains_key("report"), "{takes:?}, {made}: {live:?}");
                continue;
            }
            assert!(!live.contains_key("report"), "{takes:?}, {made}: {live:?}");
            assert!(kept.exists(), "{takes:?}, {made}: its rows are kept");
            let whole = mirror.metadata().tables(DATABASE_ID).expect("tables");
            let whole = whole.iter().find(|table| table.name == "report");
            assert!(whole.is_some_and(|table| table.copy_complete), "{made}");

            // Nor is it followed under another name.
            mirror.source("RENAME TABLE report TO moved;");
            mirror.cycle_taking(takes).await;
            let live = mirror.states();
            assert!(!live.contains_key("moved"), "{takes:?}, {made}: {live:?}");
            assert!(kept.exists(), "{takes:?}, {made}: its rows are kept");
        }
    }
}

/// A run ended after the refusal, and the table was dropped before the next
/// one read its CREATE. It is not left owed a copy nobody can make.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_new_table_refused_by_an_earlier_run_and_dropped_since_leaves_no_row() {
    let mirror = Mirror::of(HELD).await;
    mirror.source("CREATE TABLE made (id INT PRIMARY KEY); DROP TABLE made;");
    let metadata = mirror.metadata();
    metadata
        .upsert_snapshot_table(DATABASE_ID, "made", None, None)
        .expect("row");
    metadata
        .fail_table_copy(DATABASE_ID, "made", "changed", true)
        .expect("flag");
    drop(metadata);
    mirror.cycle().await;
    let states = mirror.states_of_all();
    assert!(!states.contains_key("made"), "{states:?}");
}

/// The source went away between the refusal and the next probe, or the process
/// ended there: the row of the new table is flagged, a refused copy's fence is
/// stored, there are no files, and the CREATE is read again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_new_table_whose_next_probe_failed_is_copied_by_the_next_cycle() {
    let mirror = Mirror::of(HELD).await;
    mirror.source(
        "CREATE TABLE made (id INT PRIMARY KEY, v INT); INSERT INTO made VALUES (1,10);\
         ALTER TABLE made ADD COLUMN note VARCHAR(20) DEFAULT 'n';\
         INSERT INTO made VALUES (2,20,'later');",
    );
    let metadata = mirror.metadata();
    metadata
        .upsert_snapshot_table(DATABASE_ID, "made", None, None)
        .expect("row");
    let refused = "the table changed after it was probed for this copy";
    metadata
        .fail_table_copy(DATABASE_ID, "made", refused, true)
        .expect("flag");
    let place = mirror.checkpoint();
    let fence = pintail_meta::SnapshotFence {
        file: place.binlog_file.expect("file"),
        position: place.binlog_pos.expect("position"),
        gtid_set: place.gtid_set,
    };
    metadata
        .set_copy_mark(pintail_meta::CopyMark::Holds, DATABASE_ID, "made", &fence)
        .expect("fence");
    drop(metadata);
    mirror.cycle().await;
    assert!(!mirror.flagged("made"), "{:?}", mirror.states_of_all());
    mirror.assert_exact("made");
    mirror.source("UPDATE made SET v = 11 WHERE id = 1;");
    mirror.cycle().await;
    mirror.assert_exact("made");
}

/// Statements that replace a table hide it from the catalogue for a moment.
/// This one holds the moment: `CREATE TABLE ... SELECT` has the name's lock
/// and no table yet, until `release` lets its row go.
struct Replaced {
    lock: mysql_async::Conn,
    running: tokio::task::JoinHandle<()>,
}

impl Mirror {
    async fn replace(&self, table: &str) -> Replaced {
        use mysql_async::prelude::Queryable as _;

        let mut lock = self.pool.get_conn().await.expect("lock");
        lock.query_drop("DO GET_LOCK('replacing', 0)")
            .await
            .expect("take the lock");
        let owner = self
            .mysql
            .dsn()
            .replacen("pintail:pintail@", "root:pintail-root@", 1);
        let mut owner = mysql_async::Conn::new(Opts::from_url(&owner).expect("owner DSN"))
            .await
            .expect("owner");
        let create = format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, v INT) \
             SELECT 1 AS id, 9 + GET_LOCK('replacing', 60) AS v"
        );
        // Not a statement the log has, as the middle of one is not.
        owner
            .query_drop("SET SESSION sql_log_bin = 0")
            .await
            .expect("no log");
        owner
            .query_drop(format!("DROP TABLE {table}"))
            .await
            .expect("drop");
        let running = tokio::spawn(async move {
            owner.query_drop(create).await.expect("replace");
            owner.disconnect().await.expect("done");
        });
        let replaced = Replaced { lock, running };
        self.wait_for("User lock").await;
        let shown = self.source(&format!(
            "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_NAME = '{table}'"
        ));
        assert_eq!(shown.trim(), "0", "the catalogue shows {table}");
        replaced
    }

    /// Whether a session of the source is in `state` at some time soon.
    async fn wait_for(&self, state: &str) -> bool {
        for _ in 0..300 {
            let waiting = self.source(&format!(
                "SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE STATE = '{state}'"
            ));
            if waiting.trim() != "0" {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }
}

impl Replaced {
    async fn release(mut self) {
        use mysql_async::prelude::Queryable as _;

        self.lock
            .query_drop("DO RELEASE_LOCK('replacing')")
            .await
            .expect("let go");
        self.running.await.expect("replaced");
    }
}

/// The `CREATE` of a table is read while a later statement is replacing it,
/// and the catalogue does not show it. It was taken for one whose `DROP` is
/// still to be read: none came, and nothing remembered the table. Its name is
/// kept now, for the next probe that shows it, unless the settings leave the
/// table out or the log says that it is gone.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_new_table_that_is_being_replaced_as_its_create_is_read_is_not_forgotten() {
    let none = Vec::<String>::new();
    for (takes, kept) in [
        (Takes::Any, vec!["made".to_owned()]),
        (Takes::Only("made"), vec!["made".to_owned()]),
        (Takes::Except(&["made"]), none.clone()),
        (Takes::None, none.clone()),
    ] {
        let mirror = Mirror::of(HELD).await;
        let waiting = || {
            let tables = mirror.metadata().tables(DATABASE_ID).expect("tables");
            let retired = tables.into_iter().filter(|row| row.orphaned_at.is_some());
            retired.map(|row| row.name).collect::<Vec<_>>()
        };
        mirror.source(
            "CREATE TABLE made (id INT PRIMARY KEY, v INT);\
             CREATE TABLE brief (id INT PRIMARY KEY); DROP TABLE brief;\
             INSERT INTO beside VALUES (2);",
        );
        let replaced = mirror.replace("made").await;
        mirror.cycle_taking(takes).await;
        replaced.release().await;
        assert_eq!(waiting(), kept);
        mirror.assert_exact("beside");
        let begun = ProbeStart::now(&mirror.metadata(), DATABASE_ID).expect("begun");
        let probe = begun.found(mirror.probe().await);
        let found = pintail_cdc::RetiredTables::found_by(&mirror.metadata(), DATABASE_ID, &probe);
        assert_eq!(found.expect("retired").here_again, kept);

        mirror.source("DROP TABLE made;");
        mirror.cycle_taking(takes).await;
        assert_eq!(waiting(), none);
    }
}

const TWO_TABLES: &str = "CREATE TABLE live (id INT PRIMARY KEY, body VARCHAR(20));\
     CREATE TABLE spare (id INT PRIMARY KEY, body VARCHAR(20));\
     INSERT INTO live VALUES (1,'live'),(2,'live'); INSERT INTO spare VALUES (1,'spare');";

/// The name a dropped table left is given up and taken in one step. In two, a
/// death between them left a row nothing removed, and every cycle after it
/// failed for the whole database.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_rename_onto_a_dropped_tables_name_survives_a_death_while_it_is_given_up() {
    let mirror = Mirror::of(TWO_TABLES).await;
    mirror.source("DROP TABLE spare;");
    mirror.cycle().await;
    mirror.source("RENAME TABLE live TO spare; INSERT INTO spare VALUES (3,'later');");
    let control = Connection::open(&mirror.metadata_path).expect("control plane");
    control
        .execute_batch(
            "CREATE TRIGGER no_removal BEFORE DELETE ON tables \
             BEGIN SELECT RAISE(ABORT, 'the process died here'); END",
        )
        .expect("arm");
    let died = mirror.try_cycle().await.err().expect("the cycle ended");
    assert!(
        format!("{died:?}").contains("the process died here"),
        "{died:?}"
    );
    control
        .execute_batch("DROP TRIGGER no_removal")
        .expect("disarm");
    mirror.cycle().await;
    mirror.assert_exact("spare");
    assert_eq!(mirror.states().into_keys().collect::<Vec<_>>(), ["spare"]);
}

/// A table whose repair looked for it after the source had renamed it was
/// retired for that. The rename says where it went: it is followed there,
/// whatever the settings say of new tables, and leaves nothing behind.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_retired_while_its_rename_was_ahead_is_found_again() {
    let mirror = Mirror::of(TWO_TABLES).await;
    mirror.source("RENAME TABLE live TO moved;");
    mirror
        .metadata()
        .mark_table_orphaned(DATABASE_ID, "live", pintail_meta::SOURCE_LACKS_TABLE, NOW)
        .expect("retire");
    let mut stored = mirror.open().0;
    stored.tables.retain(|table| table.name != "live");
    mirror.store_probe(&stored);
    mirror.try_cycle_with(false).await.expect("catch-up");
    mirror.assert_exact("moved");
    let rows = mirror.metadata().tables(DATABASE_ID).expect("tables");
    assert!(rows.iter().all(|row| row.name != "live"), "{rows:?}");
}

/// A followed table that one statement drops and makes again stays followed,
/// whatever the settings say of new tables. A rename into the database onto
/// a name the same statement dropped comes as the same two actions.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mariadb:11 image"]
async fn a_followed_table_replaced_in_one_statement_stays_followed() {
    let mariadb = MysqlContainer::start_variant(
        "replaced",
        "mariadb:11",
        "mariadb",
        &[
            "--server-id=311",
            "--log-bin=mysql-bin",
            "--binlog-format=ROW",
            "--binlog-row-image=FULL",
        ],
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let mirror = Mirror::on(mariadb, TWO_TABLES).await;
    mirror.source(
        "CREATE OR REPLACE TABLE live (id INT PRIMARY KEY, note VARCHAR(9)); \
         INSERT INTO live VALUES (7,'new'); CREATE TABLE other (id INT PRIMARY KEY);",
    );
    mirror.try_cycle_with(false).await.expect("catch-up");
    mirror.assert_exact("live");
    assert!(!mirror.states().contains_key("other"));
}

/// What a cycle did to the names of its tables, for whoever planned over them
/// before it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_cycle_says_whether_a_name_changed_hands() {
    let mirror = Mirror::of(TWO_TABLES).await;
    for (sql, changed) in [
        (
            "INSERT INTO live VALUES (8,'x'); TRUNCATE TABLE spare; ALTER TABLE spare ADD n INT;",
            false,
        ),
        (
            "RENAME TABLE live TO between_names, spare TO live, between_names TO spare;",
            true,
        ),
        ("DROP TABLE spare;", true),
        ("CREATE TABLE spare (id INT PRIMARY KEY);", true),
        ("RENAME TABLE spare TO last_one;", true),
        ("INSERT INTO last_one VALUES (1);", false),
        // Logged though the table is there: it goes on being the same one,
        // and its copy goes on waiting.
        (
            "CREATE TABLE IF NOT EXISTS last_one (id INT PRIMARY KEY);",
            false,
        ),
    ] {
        mirror.source(sql);
        let result = mirror.try_cycle_with(true).await.expect("catch-up");
        assert_eq!(result.names_changed, changed, "{sql}");
        assert_eq!(!result.names_given.is_empty(), changed, "{sql}");
    }
}

/// A probe from after a parent's rename names it as it is called now, so
/// until the rename is read no change of it queues a key for its children.
/// They are compared in full then: a child whose own key moved with its
/// parent's is no orphan a sweep would find. Read in order, every change was
/// seen, and a sweep is enough.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_parent_renamed_before_the_probe_has_its_children_compared_in_full() {
    for probed_after in [false, true] {
        let mirror = Mirror::of(
            "CREATE TABLE basket (id INT PRIMARY KEY); INSERT INTO basket VALUES (1),(5);\
             CREATE TABLE line (basket_id INT, seq INT, PRIMARY KEY (basket_id, seq),\
               CONSTRAINT line_basket FOREIGN KEY (basket_id) REFERENCES basket (id) \
                 ON UPDATE CASCADE ON DELETE CASCADE);\
             INSERT INTO line VALUES (1,10),(5,50);",
        )
        .await;
        mirror.source("UPDATE basket SET id = 2 WHERE id = 1; RENAME TABLE basket TO cart;");
        if probed_after {
            let (stored, _) = mirror.open();
            let mut after = mirror.probe().await;
            // As it is stored for a live database: the old name stays until
            // the stream has read what became of it.
            after.tables.extend(
                stored
                    .tables
                    .into_iter()
                    .filter(|table| table.name == "basket"),
            );
            mirror.store_probe(&after);
        }
        mirror.cycle().await;
        let queued = mirror
            .metadata()
            .cascade_pending(DATABASE_ID, "line")
            .expect("queue");
        assert_eq!(queued.full, probed_after, "{queued:?}");
        assert!(queued.full || !queued.keys.is_empty(), "{queued:?}");
    }
}

/// A table renamed in from another database is a table of this one: in the
/// statement that moves the table which had its name out, it is followed
/// in its place and copied, whatever the rules for new tables say.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_renamed_in_from_another_database_takes_the_name() {
    let mirror = Mirror::of(
        "CREATE TABLE report (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO report VALUES (1,'old');\
         CREATE DATABASE staging; CREATE DATABASE archive;",
    )
    .await;
    mirror.source(
        "CREATE TABLE staging.report (id INT PRIMARY KEY, v VARCHAR(20));\
         INSERT INTO staging.report VALUES (1,'new'),(2,'new');\
         RENAME TABLE app.report TO archive.report, staging.report TO app.report;\
         INSERT INTO report VALUES (3,'after');",
    );
    mirror.cycle().await;
    assert_eq!(
        mirror.states().get("report").map(String::as_str),
        Some("streaming"),
        "{:?}",
        mirror.states()
    );
    mirror.assert_exact("report");
}

/// The rename of a table set aside as one the source lacks, read while no
/// table is open, does not stop the stream: there is nothing of it to move.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn the_rename_of_a_retired_table_with_no_table_open_is_passed() {
    let mirror = Mirror::of("CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t VALUES (1);").await;
    mirror
        .metadata()
        .mark_table_orphaned(DATABASE_ID, "t", pintail_meta::SOURCE_LACKS_TABLE, NOW)
        .expect("retire");
    mirror.source("RENAME TABLE t TO t_v2; INSERT INTO t_v2 VALUES (2);");
    assert!(mirror.open().1.is_empty());
    for _ in 0..2 {
        let (report, targets) = mirror.open();
        run_cdc(
            &mirror.pool,
            &mirror.metadata_path,
            DATABASE_ID,
            &report,
            targets,
            CdcOptions {
                blocking: false,
                new_table_includes: ["t".to_owned()].into(),
                new_table_root: Some(mirror.root.clone()),
                ..CdcOptions::default()
            },
        )
        .await
        .expect("the stream goes past the rename");
    }
}

/// A name the mirror followed stays followed when a table is renamed in
/// under it, whatever the rules for new tables say: beside a rename of the
/// table that had it, after a run that died between setting that table
/// aside and copying the new one, and at an online schema change's swap.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_followed_name_stays_followed_when_a_table_is_renamed_in() {
    const PUBLISH: &str = "RENAME TABLE app.report TO archive.report, staging.report TO app.report";
    for (case, statement) in [
        (
            "beside a rename here",
            "RENAME TABLE app.report TO app.report_old, staging.report TO app.report",
        ),
        ("after a death", PUBLISH),
        // An online schema change's swap, its new table never followed.
        (
            "swapped in from here",
            "CREATE TABLE _report_new (id INT PRIMARY KEY, v VARCHAR(20));\
             INSERT INTO _report_new VALUES (5,'swap');\
             RENAME TABLE report TO _report_old, _report_new TO report",
        ),
    ] {
        let mirror = Mirror::of(
            "CREATE TABLE report (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO report VALUES (1,'old');\
             CREATE TABLE anchor (id INT PRIMARY KEY);\
             CREATE DATABASE staging; CREATE DATABASE archive;\
             CREATE TABLE staging.report (id INT PRIMARY KEY, v VARCHAR(20));\
             INSERT INTO staging.report VALUES (1,'new'),(2,'new');",
        )
        .await;
        if statement == PUBLISH {
            // What the run that died left: the table set aside by this
            // statement, the one renamed in not yet copied.
            mirror
                .metadata()
                .mark_table_orphaned(DATABASE_ID, "report", PUBLISH, NOW)
                .expect("set aside");
        }
        mirror.source(&format!(
            "{statement}; INSERT INTO report VALUES (3,'after');"
        ));
        let (report, targets) = mirror.open();
        run_cdc(
            &mirror.pool,
            &mirror.metadata_path,
            DATABASE_ID,
            &report,
            targets,
            CdcOptions {
                blocking: false,
                auto_include_new_tables: false,
                new_table_root: Some(mirror.root.clone()),
                ..CdcOptions::default()
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_eq!(
            mirror.states().get("report").map(String::as_str),
            Some("streaming"),
            "{case}: {:?}",
            mirror.states()
        );
        mirror.assert_exact("report");
    }
}

/// A switch to polling answers no question about the source: its tables
/// would replace the rows here as surely as a copy. The server an operator
/// names is the one from then on, and no other is.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_switch_to_polling_does_not_answer_for_the_source() {
    let mirror = Mirror::of("CREATE TABLE t (id INT PRIMARY KEY);").await;
    let metadata = mirror.metadata();
    let set = format!(
        "{},e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-9",
        mirror.source("SELECT @@GLOBAL.gtid_executed").trim()
    );
    metadata
        .upsert_snapshot_checkpoint(DATABASE_ID, "gtid", Some(&set), None, None, NOW)
        .expect("ahead of the source");
    let admit = async |confirmed: Option<&'static str>| {
        let (pool, path) = (&mirror.pool, &mirror.metadata_path);
        pintail_cdc::admit(pool, path, DATABASE_ID, "app", confirmed, (1, true)).await
    };
    for mode in ["cdc", "polling"] {
        metadata
            .set_database_mode(DATABASE_ID, mode, NOW)
            .expect("the mode");
        let Ok(pintail_cdc::Admission::Stands(wait)) = admit(None).await else {
            panic!("{mode}: it lacks nine transactions");
        };
        assert_eq!(wait.missing, 9, "{mode}: {wait}");
    }
    let refused = admit(Some("another")).await.expect_err("not that one");
    assert!(
        matches!(refused, CdcError::NotConfirmed { .. }),
        "{refused}"
    );
    let uuid = mirror.source("SELECT @@server_uuid").trim().to_owned();
    let uuid: &'static str = Box::leak(uuid.into_boxed_str());
    let Ok(pintail_cdc::Admission::Passes(source)) = admit(Some(uuid)).await else {
        panic!("the operator called it the right one");
    };
    assert_eq!(source.server(), Some(uuid));
    let again = source.pool().get_conn().await;
    drop(again.expect("it leads to that server"));
}

/// A table that is called `Report` here and `report` at a source with one
/// name for both: the source before wrote it so, or it was made again. The
/// copy of everything after a lost position gives it its new name.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_full_copy_calls_a_table_what_the_source_calls_it_now() {
    let mysql = MysqlContainer::start_variant(
        "mysql84-one-case",
        "mysql:8.4",
        "mysql",
        &[
            "--server-id=187",
            "--log-bin=mysql-bin",
            "--gtid-mode=ON",
            "--enforce-gtid-consistency=ON",
            "--lower-case-table-names=1",
        ],
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let mirror = Mirror::on(
        mysql,
        "CREATE TABLE report (id INT PRIMARY KEY, v INT); INSERT INTO report VALUES (1,1);\
         CREATE TABLE zebra (id INT PRIMARY KEY, v INT); INSERT INTO zebra VALUES (1,1);",
    )
    .await;
    let mut before = mirror.open().0;
    for table in &mut before.tables {
        if table.name == "report" {
            table.name = "Report".to_owned();
        }
    }
    let probe_json = || Ok(serde_json::to_string(&before)?);
    let metadata = mirror.metadata();
    let standing = metadata
        .rename_table(
            DATABASE_ID,
            "report",
            "Report",
            &pintail_meta::TableRename {
                step: "",
                probe_json: &probe_json,
                old_name_followed: false,
                tells_case_apart: true,
                now: NOW,
            },
        )
        .expect("as the source before wrote it");
    metadata
        .finish_table_rename(DATABASE_ID, "Report", &standing)
        .expect("renamed");
    let directory = |name| pintail_store::table_directory(&mirror.root, name);
    std::fs::rename(directory("report"), directory("Report")).expect("files");

    mirror.source(
        "INSERT INTO report VALUES (2,2); INSERT INTO zebra VALUES (2,2); FLUSH BINARY LOGS;",
    );
    let last = mirror.source("SHOW BINARY LOGS;");
    let last = last.lines().last().and_then(|line| line.split('\t').next());
    mirror.source(&format!("PURGE BINARY LOGS TO '{}';", last.expect("a log")));
    mirror.cycle().await;
    mirror.source("INSERT INTO report VALUES (3,3); INSERT INTO zebra VALUES (3,3);");
    mirror.cycle().await;
    let rows = mirror.states_of_all().into_keys().collect::<Vec<_>>();
    assert_eq!(rows, ["report", "zebra"]);
    mirror.assert_exact("report");
    mirror.assert_exact("zebra");
    assert!(!directory("Report").exists());
}

/// A transaction with a number no other here gets near. The versions of the
/// ones after it follow from how many there were, not from their numbers.
const FAR_ABOVE: &str = "SET gtid_next = 'e1d2c3b4-a5f6-4789-8abc-0000000009a2:1000000'; \
     UPDATE kept SET v = 2; SET gtid_next = 'AUTOMATIC';";

/// A replay reads the log as the killed run did, but for a table that has
/// been paused or excluded since. The transactions of another server, whose
/// low numbers do not order them, still get the versions they had: one of
/// them lower, and the next change of a row the killed run stored would lose
/// to it.
async fn assert_a_replay_passes_a_table_over() {
    const OTHER: &str = "e1d2c3b4-a5f6-4789-8abc-0000000009a1";
    for paused in [true, false] {
        let mirror = Mirror::of(
            "CREATE TABLE held (id INT PRIMARY KEY, v INT); INSERT INTO held VALUES (1,0);\
             CREATE TABLE beside (id INT PRIMARY KEY, v INT); INSERT INTO beside VALUES (1,0);\
             CREATE TABLE kept (id INT PRIMARY KEY, v VARCHAR(8)); INSERT INTO kept VALUES (1,'none');",
        )
        .await;
        mirror.source("INSERT INTO beside VALUES (2,0); INSERT INTO kept VALUES (2,'none');");
        mirror.source(FAR_ABOVE);
        mirror.cycle().await;
        let mut number = 0;
        let mut change = |sql: &str| {
            number += 1;
            // From a session in another database: the statement that opens the
            // transaction does not tell that it is of the mirrored one.
            format!("USE mysql; SET gtid_next = '{OTHER}:{number}'; {sql};")
        };
        let mut batch = String::new();
        for round in 1..=20 {
            batch += &change(&format!("UPDATE app.beside SET v = {round} WHERE id = 1"));
            batch += &change(&format!("UPDATE app.held SET v = {round} WHERE id = 1"));
        }
        batch += &change("UPDATE app.kept SET v = 'old'");
        mirror.source(&batch);
        mirror.cycle_dying_before_its_checkpoint().await;
        if paused {
            let paused = mirror.metadata().pause_table(DATABASE_ID, "held");
            paused.expect("held still");
        } else {
            let removed = mirror.metadata().remove_table(DATABASE_ID, "held");
            removed.expect("excluded");
        }
        mirror.cycle().await;
        mirror.source(&change("UPDATE app.kept SET v = 'new'"));
        mirror.cycle().await;
        mirror.assert_exact("kept");
        mirror.assert_exact("beside");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_replay_that_passes_a_table_over_keeps_the_versions_of_the_others() {
    assert_a_replay_passes_a_table_over().await;
}

/// A transaction has one version, whether or not the ones before it, read
/// ahead of a large batch that is being stored, are of a table that is
/// followed.
async fn assert_reading_ahead_counts_what_it_passes_over() {
    const OTHER: &str = "e1d2c3b4-a5f6-4789-8abc-0000000009a1";
    let mut versions = Vec::new();
    for followed in [true, false] {
        let mirror = Mirror::of(
            "CREATE TABLE held (id INT PRIMARY KEY, v INT); INSERT INTO held VALUES (1,0);\
             CREATE TABLE wide (id INT PRIMARY KEY, v LONGTEXT);\
             CREATE TABLE kept (id INT PRIMARY KEY, v INT); INSERT INTO kept VALUES (1,0);",
        )
        .await;
        mirror.source(FAR_ABOVE);
        mirror.cycle().await;
        if !followed {
            let removed = mirror.metadata().remove_table(DATABASE_ID, "held");
            removed.expect("excluded");
        }
        let mut number = 0;
        let mut change = |sql: &str| {
            number += 1;
            // From a session in another database: the statement that opens the
            // transaction does not tell that it is of the mirrored one.
            format!("USE mysql; SET gtid_next = '{OTHER}:{number}'; {sql};")
        };
        // More than a batch carries.
        let rows = (0..40).map(|id| format!("({id},REPEAT('x',1000000))"));
        let rows = rows.collect::<Vec<_>>().join(",");
        let mut log = change(&format!("INSERT INTO app.wide VALUES {rows}"));
        for round in 1..=50 {
            log += &change(&format!("UPDATE app.held SET v = {round}"));
        }
        log += &change("UPDATE app.kept SET v = 1");
        mirror.source(&log);
        mirror.cycle().await;
        let (_, targets) = mirror.open_matching(|name| name == "kept" || name == "wide");
        let highest = |name: &str| {
            let target = targets.iter().find(|target| target.source().name == name);
            let rows = target.expect("open").store().snapshot().scan();
            let rows = rows.expect("scan");
            rows.iter()
                .map(pintail_types::StoredRow::version)
                .max()
                .expect("a row")
        };
        versions.push(highest("kept") - highest("wide"));
    }
    assert_eq!(versions[0], versions[1]);
}

/// In a process of its own, which has the variable that stores a batch off
/// the stream whatever its rows.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_passed_over_while_reading_ahead_moves_no_version() {
    const ASKED: &str = "PINTAIL_CDC_READ_AHEAD_ROWS";
    if std::env::var_os(ASKED).is_some() {
        assert_reading_ahead_counts_what_it_passes_over().await;
        assert!(pintail_cdc::batches_read_ahead() > 0);
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().expect("this test"))
        .args([
            "--exact",
            "fences::a_table_passed_over_while_reading_ahead_moves_no_version",
            "--ignored",
            "--nocapture",
        ])
        .env(ASKED, "1")
        .output()
        .expect("run it again");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    let ran = String::from_utf8_lossy(&output.stdout);
    assert!(ran.contains("1 passed"), "{ran}");
}

impl Mirror {
    /// Everything that can be merged is, as it is at the end of the cycles
    /// after a write.
    fn merge_everything(&self) {
        for target in self.open().1 {
            let mut store = target.into_store();
            store.flush().expect("flush");
            while store.compact().expect("merge").input_segments() > 0 {}
        }
    }
}

/// The newest change of the tables is a delete, and a merge drops it: no row
/// is left that says how far the versions went. The first transactions of a
/// promoted replica, whose numbers begin at one, still go above it, and none
/// of their rows is taken for one the tables have applied.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_promoted_servers_rows_go_above_a_delete_that_was_merged_away() {
    let mirror = Mirror::of(
        "CREATE TABLE line (id INT PRIMARY KEY, v INT); INSERT INTO line VALUES (1,1);\
         CREATE TABLE kept (id INT PRIMARY KEY, v INT); INSERT INTO kept VALUES (1,1);",
    )
    .await;
    mirror.source("INSERT INTO line VALUES (2,2),(3,3); UPDATE kept SET v = 2;");
    mirror.cycle().await;
    mirror.merge_everything();
    mirror.source("DELETE FROM line WHERE id = 3; DELETE FROM line WHERE id = 2;");
    mirror.cycle().await;
    mirror.merge_everything();
    for number in 1..=3 {
        mirror.source(&format!(
            "SET gtid_next = 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:{number}'; \
             INSERT INTO line VALUES ({number}0,{number}); SET gtid_next = 'AUTOMATIC';"
        ));
    }
    mirror.cycle().await;
    mirror.assert_exact("line");
    mirror.assert_exact("kept");
}

/// The run that copied a paused table made anew dies before it lists the
/// table. The next one reads the `CREATE` again, finds the copy whole and
/// opens it all the same: what a pause passes over has to be noted, or the
/// table goes on without it once it is resumed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_paused_table_made_anew_is_opened_after_a_crash() {
    let mirror = Mirror::of(
        "CREATE TABLE line (id INT PRIMARY KEY); INSERT INTO line VALUES (1); \
         CREATE TABLE kept (id INT PRIMARY KEY);",
    )
    .await;
    mirror.cycle().await;
    let metadata = mirror.metadata();
    metadata.pause_table(DATABASE_ID, "line").expect("pause");
    mirror.source("DROP TABLE line;");
    mirror.cycle().await;
    // As a look at the source while it lacks the table leaves it.
    mirror.store_probe(&mirror.probe().await);
    mirror.source("CREATE TABLE line (id INT PRIMARY KEY); INSERT INTO line VALUES (7);");
    let control = Connection::open(&mirror.metadata_path).expect("control plane");
    control
        .execute_batch(
            "CREATE TRIGGER no_list BEFORE UPDATE OF probe_json ON databases \
             BEGIN SELECT RAISE(ABORT, 'the process died here'); END",
        )
        .expect("arm");
    let died = mirror.try_cycle().await.err().expect("the cycle ended");
    assert!(
        format!("{died:?}").contains("the process died here"),
        "{died:?}"
    );
    control
        .execute_batch("DROP TRIGGER no_list")
        .expect("disarm");
    assert_eq!(mirror.states()["line"], "streaming", "the copy is whole");
    mirror.cycle().await;
    mirror.source("INSERT INTO line VALUES (8);");
    mirror.cycle().await;
    assert_eq!(mirror.mirrored("line"), ["7"], "it is paused still");
    let recopied = metadata.resume_table(DATABASE_ID, "line").expect("resume");
    assert!(recopied, "it has missed a change");
}

/// A pause moves with a rename, also where the table was made anew just before
/// and there is nothing of it here yet.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_paused_table_that_is_not_open_is_renamed_with_its_pause() {
    let mirror = Mirror::of(
        "CREATE TABLE line (id INT PRIMARY KEY); INSERT INTO line VALUES (1); \
         CREATE TABLE kept (id INT PRIMARY KEY);",
    )
    .await;
    mirror.cycle().await;
    let metadata = mirror.metadata();
    metadata.pause_table(DATABASE_ID, "line").expect("pause");
    mirror.source(
        "DROP TABLE line; CREATE TABLE line (id INT PRIMARY KEY); INSERT INTO line VALUES (7); \
         RENAME TABLE line TO bill; INSERT INTO kept VALUES (1);",
    );
    mirror.cycle().await;
    let paused = metadata.paused_tables(DATABASE_ID).expect("read");
    assert_eq!(paused.into_iter().collect::<Vec<_>>(), ["bill"]);
    mirror.source("INSERT INTO bill VALUES (8);");
    mirror.cycle().await;
    assert_eq!(mirror.mirrored("bill"), ["7"]);
    assert!(metadata.resume_table(DATABASE_ID, "bill").expect("resume"));
    mirror.assert_exact("kept");
}

/// A polled database is copied while its source does not name all its
/// transactions, for an account that may not ask where the log ends: nothing
/// marks how far each table was read. A stream may not begin from that.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_copy_without_marks_for_polling_is_no_place_for_a_stream() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    let kind = |mirror: &Mirror| {
        let checkpoint = mirror.metadata().snapshot_checkpoint(DATABASE_ID);
        checkpoint.expect("read").expect("a checkpoint").kind
    };
    mirror
        .metadata()
        .set_database_mode(DATABASE_ID, "polling", NOW)
        .expect("polling");
    mirror.copy_everything_again().await;
    assert_eq!(kind(&mirror), "gtid", "every table has its mark");
    mirror.revoke("REPLICATION CLIENT");
    mirror.copy_everything_again().await;
    assert_eq!(kind(&mirror), "gtid", "the names are enough");
    mirror.source("SET GLOBAL gtid_mode = ON_PERMISSIVE;");
    mirror.copy_everything_again().await;
    assert_eq!(kind(&mirror), "polling");
}

/// Transactions without a name in log files of their own, which a source steps
/// over: read once by a stream that stood before them, and once after a copy
/// that was made among them. Logs that were numbered anew say nothing of that,
/// and cost no copy, whichever way the numbers went.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires mysql:8.4 and mysql:5.7 on the configured Docker host"]
async fn transactions_without_a_name_in_files_of_their_own_are_not_stepped_over() {
    let down = "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE;";
    let up = "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = ON;";
    for image in ["mysql:8.4", "mysql:5.7"] {
        let arguments = [
            "--server-id=316",
            "--log-bin=mysql-bin",
            "--binlog-format=ROW",
            "--gtid-mode=ON",
            "--enforce-gtid-consistency=ON",
        ];
        let source = MysqlContainer::start_variant("nameless", image, "mysql", &arguments)
            .unwrap_or_else(|error| panic!("{error}"));
        let line = "CREATE TABLE line (id INT PRIMARY KEY); INSERT INTO line VALUES (1);";
        let mut mirror = Mirror::on(source, line).await;
        mirror.cycle().await;
        let recopied = async |mirror: &Mirror| {
            let result = mirror.try_cycle_with(true).await.expect(image);
            result.recopied
        };
        mirror.source(&format!("{down} INSERT INTO line VALUES (2); {up}"));
        assert!(recopied(&mirror).await, "{image}");
        mirror.assert_exact("line");
        assert!(!recopied(&mirror).await, "{image}: once is enough");

        mirror.source(&format!("{down} INSERT INTO line VALUES (3);"));
        mirror.copy_everything_again().await;
        mirror.source(&format!(
            "INSERT INTO line VALUES (4); {up} INSERT INTO line VALUES (5);"
        ));
        assert!(recopied(&mirror).await, "{image}: after a copy");
        mirror.assert_exact("line");

        // A copy among them that nothing was written after costs one more once the
        // mode is back: it does not say that. The other is of an account that cannot
        // say how far it had got.
        mirror.source(&format!("{down} INSERT INTO line VALUES (6);"));
        mirror.copy_everything_again().await;
        mirror.source(&format!("{up} INSERT INTO line VALUES (7);"));
        assert!(recopied(&mirror).await, "{image}: the mode is back");
        assert!(!recopied(&mirror).await, "{image}: once is enough");
        mirror.assert_exact("line");
        mirror.revoke("REPLICATION CLIENT");
        mirror.source(down);
        mirror.copy_everything_again().await;
        mirror.source(&format!("INSERT INTO line VALUES (8); {up}"));
        assert!(recopied(&mirror).await, "{image}: without a place");
        mirror.assert_exact("line");
    }
}

/// The logs of a source are numbered anew, which leaves it all of its history. That
/// costs no copy, whatever number the new one has, as in earlier releases.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn logs_that_are_numbered_anew_cost_nothing() {
    let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("FLUSH BINARY LOGS; FLUSH BINARY LOGS; INSERT INTO line VALUES (1);");
    mirror.cycle().await;
    for (id, number) in [(2, 1), (3, 700), (4, 701), (5, 3)] {
        // Files are dated to the second.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        mirror.renumber_logs(number);
        for write in ["SELECT 1;", &format!("INSERT INTO line VALUES ({id});")] {
            mirror.source(write);
            let looked = mirror.looks().await;
            assert_eq!(looked, (false, false), "numbered from {number}");
            mirror.assert_exact("line");
        }
    }
}

/// A source was seen without `gtid_mode = ON`, and wrote nothing then. That costs one
/// copy once the mode is back, also where the log can be read from the place, and
/// whatever the account may ask for.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_mode_that_was_seen_costs_one_copy() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("INSERT INTO line VALUES (1);");
    mirror.cycle().await;
    mirror.revoke("REPLICATION CLIENT");
    let owed = |mirror: &Mirror| {
        mirror
            .metadata()
            .servers_owed_for(DATABASE_ID)
            .expect("read")
    };
    mirror.source("SET GLOBAL gtid_mode = ON_PERMISSIVE;");
    let result = mirror.try_cycle_with(true).await.expect("a wait");
    assert!(result.stream.waits_for_source);
    drop(result);
    assert_eq!(owed(&mirror).len(), 1);
    mirror.source("SET GLOBAL gtid_mode = ON; INSERT INTO line VALUES (2);");
    for look in 0..3 {
        assert_eq!(mirror.looks().await, (look == 0, false), "{look}");
        mirror.assert_exact("line");
    }
    assert!(
        owed(&mirror)
            .iter()
            .all(|owed| !owed.counts_at(&owed.server))
    );
}

/// The mode is taken down while a stream is open, which goes on until it comes
/// to a transaction without a name. More of them follow, so nothing is copied
/// then: the mirror waits, and copies once when the mode is back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn an_open_stream_that_meets_a_transaction_without_a_name_waits() {
    let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("INSERT INTO line VALUES (1);");
    let (report, targets) = mirror.open();
    let options = CdcOptions {
        blocking: false,
        follow: Some(std::time::Duration::from_secs(8)),
        ..CdcOptions::default()
    };
    let cycle = Box::pin(run_cdc(
        &mirror.pool,
        &mirror.metadata_path,
        DATABASE_ID,
        &report,
        targets,
        options,
    ));
    let writes = async {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        mirror.source(
            "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE; \
             INSERT INTO line VALUES (2);",
        );
    };
    let (followed, ()) = tokio::join!(cycle, writes);
    let followed = followed.expect("a followed cycle");
    assert!(!followed.recopied && followed.stream.waits_for_source);
    drop(followed);
    assert_eq!(mirror.mirrored("line"), ["1"]);
    mirror.source(
        "INSERT INTO line VALUES (3); SET GLOBAL gtid_mode = ON_PERMISSIVE; \
         SET GLOBAL gtid_mode = ON;",
    );
    for copied in [true, false] {
        let result = mirror.try_cycle_with(true).await.expect("catch-up");
        assert_eq!(result.recopied, copied);
        drop(result);
        mirror.assert_exact("line");
    }
}

/// A source starts its log over in any way, and has written something without a GTID
/// just before or after that, in a mode that the mirror did not see. Nothing tells of
/// it, as in earlier releases, and the mirror goes on.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_log_that_is_started_over_costs_neither_a_copy_nor_a_question() {
    let down = "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE;";
    let up = "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = ON;";
    let mut said = Vec::new();
    let number = |mirror: &Mirror| {
        let file = mirror.checkpoint().binlog_file.expect("a file");
        let (_, number) = file.rsplit_once('.').expect("a number");
        number.parse::<u32>().expect("a number")
    };
    for case in [
        "lower",
        "equal",
        "higher",
        "written after, lower",
        "written after, the server begins in a file of the place's name",
        "a copy's place, equal",
        "a copy's place, written after, the server begins in a file of its name",
        "another base name",
    ] {
        let mut mirror = if case == "another base name" {
            Mirror::on(
                restartable_source(),
                "CREATE TABLE line (id INT PRIMARY KEY);",
            )
            .await
        } else {
            Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await
        };
        mirror.source(
            "FLUSH BINARY LOGS; FLUSH BINARY LOGS; FLUSH BINARY LOGS; FLUSH BINARY LOGS; \
             FLUSH BINARY LOGS; INSERT INTO line VALUES (1);",
        );
        mirror.cycle().await;
        if case.starts_with("a copy's place") {
            mirror.copy_everything_again().await;
        }
        let stands = number(&mirror);
        let nameless = format!("{down} INSERT INTO line VALUES (20); {up}");
        let after = case.contains("written after");
        if !after {
            mirror.source(&nameless);
        }
        match case {
            "lower" | "written after, lower" => mirror.renumber_logs(1),
            "equal" | "a copy's place, equal" => mirror.renumber_logs(stands),
            "higher" => mirror.renumber_logs(stands + 50),
            "another base name" => restart_with_other_logs(&mut mirror),
            // Four steps of the mode, and a file each.
            _ => mirror.renumber_logs(stands - 4),
        }
        if after {
            mirror.source(&nameless);
        }
        let result = mirror.try_cycle_with(true).await.expect(case);
        let (recopied, waits) = (result.recopied, result.stream.waits_for_source);
        drop(result);
        said.push((case, recopied, waits));
        // What has a GTID arrives.
        mirror.write(30..32);
        assert_eq!(mirror.looks().await, (false, false), "{case}");
        let here = mirror.mirrored("line");
        assert!(
            ["30", "31"]
                .iter()
                .all(|id| here.contains(&(*id).to_owned())),
            "{case}"
        );
    }
    let costs = said.iter().any(|(_, copied, asked)| *copied || *asked);
    assert!(!costs, "{said:?}");
}

/// A source whose data outlives a restart, and whose log has the name of the
/// server's own choice.
fn restartable_source() -> MysqlContainer {
    let name = format!("pintail-m4-restartable-{}", std::process::id());
    let run = std::process::Command::new("docker")
        .args(["run", "--detach", "--name", &name, "--publish", "0:3306"])
        .args(["--env", "MYSQL_ROOT_PASSWORD=pintail-root"])
        .args(["--env", "MYSQL_DATABASE=app", "mysql:8.4"])
        .args(["--server-id=317", "--gtid-mode=ON"])
        .args(["--enforce-gtid-consistency=ON"])
        .output()
        .expect("docker");
    assert!(run.status.success(), "{run:?}");
    ready(MysqlContainer {
        name,
        host: "127.0.0.1".to_owned(),
        port: 0,
        client: "mysql".to_owned(),
    })
}

fn ready(mut source: MysqlContainer) -> MysqlContainer {
    let mut answers = 0;
    while answers < 5 {
        std::thread::sleep(std::time::Duration::from_millis(700));
        answers = if source.query_batch("SELECT 1;").is_ok() {
            answers + 1
        } else {
            0
        };
    }
    let port = std::process::Command::new("docker")
        .args(["port", &source.name, "3306/tcp"])
        .output()
        .expect("docker");
    let port = String::from_utf8(port.stdout).expect("text");
    let port = port.lines().next().and_then(|line| line.rsplit(':').next());
    source.port = port.expect("a port").parse().expect("a number");
    source
}

fn restart_with_other_logs(mirror: &mut Mirror) {
    let name = mirror.mysql.name.clone();
    let config = "printf '[mysqld]\\nlog-bin=renamed\\n' > /etc/mysql/conf.d/log.cnf";
    for arguments in [
        vec!["exec", &name, "sh", "-c", config],
        vec!["restart", &name],
    ] {
        let done = std::process::Command::new("docker")
            .args(arguments)
            .output()
            .expect("docker");
        assert!(done.status.success(), "{done:?}");
    }
    let source = MysqlContainer {
        name: name.clone(),
        host: "127.0.0.1".to_owned(),
        port: 0,
        client: "mysql".to_owned(),
    };
    let source = ready(source);
    mirror.mysql.port = source.port;
    std::mem::forget(source);
    mirror.pool = super::source_pool(Opts::from_url(&mirror.mysql.dsn()).expect("DSN"));
}

/// A server refuses a transaction without a name on an open stream, and is gone
/// before it is asked anything else. The next one has all the names, and the
/// row, and its log does not tell of it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_refusal_is_kept_when_the_server_is_gone_right_after_it() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("INSERT INTO line VALUES (1);");
    mirror.cycle().await;
    let (relay, pool) = mirror.relayed();
    let (report, targets) = mirror.open();
    let options = CdcOptions {
        blocking: false,
        follow: Some(std::time::Duration::from_secs(8)),
        ..CdcOptions::default()
    };
    let cycle = Box::pin(run_cdc(
        &pool,
        &mirror.metadata_path,
        DATABASE_ID,
        &report,
        targets,
        options,
    ));
    let writes = async {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        // The question after the refusal.
        relay.cut_at("gtid_mode", 0);
        mirror.source(
            "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE; \
             INSERT INTO line VALUES (20);",
        );
    };
    let (ended, ()) = tokio::join!(cycle, writes);
    assert!(relay.has_cut() && ended.is_err());
    drop(ended);

    let other = second_server(&mirror, "(1),(20)");
    mirror.pool = super::source_pool(Opts::from_url(&other.dsn()).expect("DSN"));
    let result = mirror.try_cycle_with(true).await.expect("catch-up");
    assert!(result.recopied && !result.stream.waits_for_source);
    drop(result);
    assert_eq!(mirror.mirrored("line"), ["1", "20"]);
}

/// The log was started over, and the connection is lost while the server is
/// asked for its history. Nothing is stored by then, and the next look comes to
/// the same.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_look_cut_before_the_verdict_leaves_everything_as_it_was() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("FLUSH BINARY LOGS; INSERT INTO line VALUES (1);");
    mirror.cycle().await;
    mirror.renumber_logs(1);
    let stored = |mirror: &Mirror| {
        let metadata = mirror.metadata();
        (
            mirror.checkpoint(),
            metadata.log_place(DATABASE_ID).expect("the place"),
            metadata.servers_owed_for(DATABASE_ID).expect("the debts"),
        )
    };
    let before = stored(&mirror);
    assert!(before.1.is_some());
    let (relay, pool) = mirror.relayed();
    let direct = std::mem::replace(&mut mirror.pool, pool);
    relay.cut_at("gtid_purged", 0);
    assert!(mirror.try_cycle_with(true).await.is_err());
    assert!(relay.has_cut());
    assert_eq!(stored(&mirror), before);
    assert_eq!(mirror.mirrored("line"), ["1"]);
    mirror.pool = direct;
    for id in [2, 3] {
        assert_eq!(mirror.looks().await, (false, false));
        mirror.assert_exact("line");
        mirror.write(id..id + 1);
    }
}

/// A server is seen without `gtid_mode = ON`, and everything copied from
/// another one, which lacks what the first one wrote then. Back at the first
/// one, its log has no place of this mirror any more, so it is copied from.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_copy_from_another_server_does_not_settle_what_the_first_one_wrote() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("INSERT INTO line VALUES (1);");
    mirror.cycle().await;
    mirror.source(
        "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE; \
         INSERT INTO line VALUES (20);",
    );
    let result = mirror.try_cycle_with(true).await.expect("a wait");
    assert!(result.stream.waits_for_source);
    drop(result);
    mirror.source("SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = ON;");

    let other = second_server(&mirror, "(1)");
    let elsewhere = super::source_pool(Opts::from_url(&other.dsn()).expect("DSN"));
    let first = std::mem::replace(&mut mirror.pool, elsewhere);
    for copied in [true, false] {
        let result = mirror.try_cycle_with(true).await.expect("the other server");
        assert_eq!(result.recopied, copied);
        drop(result);
        assert_eq!(mirror.mirrored("line"), ["1"]);
    }
    mirror.pool = first;
    for copied in [true, false] {
        let result = mirror
            .try_cycle_with(true)
            .await
            .expect("the first one again");
        assert!(!result.stream.waits_for_source);
        assert_eq!(result.recopied, copied, "back at the first one");
        drop(result);
        mirror.assert_exact("line");
    }
}

/// The number of the file the mirror stands in.
fn file_number(mirror: &Mirror) -> u32 {
    let file = mirror.checkpoint().binlog_file.expect("a file");
    let (_, number) = file.rsplit_once('.').expect("a number");
    number.parse().expect("a number")
}

impl Mirror {
    /// How many transactions the source has numbered itself.
    fn numbered(&self) -> u32 {
        let last = self.source(
            "SELECT SUBSTRING_INDEX(REGEXP_SUBSTR(REPLACE(@@GLOBAL.gtid_executed, '\\n', ''), \
               CONCAT(@@server_uuid, ':[0-9]+-[0-9]+')), '-', -1);",
        );
        last.trim().parse().expect("a number")
    }

    /// One transaction for each number, to a table that is in the tables alone.
    fn write(&self, ids: std::ops::Range<u32>) {
        let rows = ids.map(|id| format!("INSERT INTO line VALUES ({id});"));
        self.source(&rows.collect::<String>());
    }

    /// `(copied, waits)` after one more cycle.
    async fn looks(&self) -> (bool, bool) {
        let result = self.try_cycle_with(true).await.expect("a cycle");
        (result.recopied, result.stream.waits_for_source)
    }
}

/// A source is reset, and numbers other transactions as it did those that are here.
/// Needed ones are purged from its log, which costs a copy. Where its log has a file
/// of the name that was read, begun at another time, somebody is asked before that:
/// a source that was reset does not replace the mirror.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_reset_source_is_asked_about_before_a_copy() {
    for reset in [true, false] {
        let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
        mirror.source("FLUSH BINARY LOGS; FLUSH BINARY LOGS; FLUSH BINARY LOGS;");
        // A replica, which has transactions of its source as well.
        let other = "bbbbbbbb-0000-4000-8000-00000000000b";
        for number in 1..=3 {
            mirror.source(&format!(
                "SET gtid_next = '{other}:{number}'; INSERT INTO line VALUES (90{number}); \
                 SET gtid_next = 'AUTOMATIC';"
            ));
        }
        mirror.write(1..4);
        mirror.cycle().await;
        let (stands, last) = (file_number(&mirror), mirror.numbered());
        let before = mirror.mirrored("line");
        // Files are dated to the second.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        if reset {
            mirror.source(&format!(
                "RESET BINARY LOGS AND GTIDS TO {stands}; SET GLOBAL gtid_purged = '{other}:1-4';"
            ));
            mirror.write(1000..1000 + last + 3);
        } else {
            mirror.write(1000..1003);
            mirror.source("FLUSH BINARY LOGS;");
            mirror.write(2000..2003);
            let next = stands + 1;
            mirror.source(&format!("PURGE BINARY LOGS TO 'mysql-bin.{next:06}';"));
        }
        for look in 0..2 {
            let looked = mirror.looks().await;
            if reset {
                assert_eq!(looked, (false, true), "{look}");
                assert_eq!(mirror.mirrored("line"), before);
            } else {
                assert_eq!(looked, (look == 0, false), "an ordinary purge: {look}");
            }
        }
        if reset {
            mirror.answered().await;
            assert_eq!(mirror.looks().await, (false, false), "answered");
        }
        mirror.assert_exact("line");
    }
}

/// A copy of everything comes to its end without one of the tables, which is repaired
/// from another server, or everything is begun anew there. That one lacks what the first
/// one wrote without a name.
///
/// What a copy has settled stays so. A table that comes from the other server by itself
/// lacks the row then, at the first one as well, until it is copied again: a known loss,
/// which 0.1.9 has too. It was brought by one more copy of everything before.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn what_is_owed_outlives_a_copy_that_was_cut_short() {
    let line = "CREATE TABLE kept (id INT PRIMARY KEY); CREATE TABLE line (id INT PRIMARY KEY);";
    for (case, copies) in [
        ("left out, and repaired from another one", false),
        ("whole, and repaired from another one", false),
        ("begun anew at another one", true),
        (
            "seen after a whole one, and repaired from another one",
            true,
        ),
        ("repaired from the same", false),
    ] {
        let mut mirror = Mirror::of(line).await;
        mirror.source("INSERT INTO line VALUES (1);");
        mirror.cycle().await;
        mirror.source(
            "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE; \
             INSERT INTO line VALUES (20);",
        );
        let seen_after = case.starts_with("seen after");
        if !seen_after {
            assert_eq!(mirror.looks().await, (false, true), "{case}");
        }
        mirror.source("SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = ON;");
        let other = second_server(&mirror, "(1)");
        other
            .query_batch("SET sql_log_bin = 0; CREATE TABLE kept (id INT PRIMARY KEY);")
            .expect("the other table");
        if seen_after {
            // The copy brings the row. Then the server is seen so once more.
            mirror.copy_everything_again().await;
            assert_eq!(mirror.looks().await, (false, false), "{case}");
            mirror.source("SET GLOBAL gtid_mode = ON_PERMISSIVE;");
            assert_eq!(mirror.looks().await, (false, true), "{case}");
            mirror.source("SET GLOBAL gtid_mode = ON;");
        }

        let first = mirror.probe().await;
        if case.starts_with("whole") {
            mirror.copy_everything_again().await;
            assert_eq!(mirror.looks().await, (false, false), "{case}");
        } else if !seen_after {
            mirror
                .metadata()
                .begin_resnapshot(DATABASE_ID, None, NOW)
                .expect("begin the copy");
            mirror.copy(&first, &["kept"]).await.expect("one table");
        }
        let elsewhere = super::source_pool(Opts::from_url(&other.dsn()).expect("DSN"));
        let at_the_first = mirror.pool.clone();
        if case.ends_with("another one") {
            mirror.pool = elsewhere;
        }
        if case.starts_with("begun anew") {
            mirror.copy_everything_again().await;
        } else {
            let report = mirror.probe().await;
            mirror.recopy(&report, "line").await.expect("the repair");
        }
        mirror.pool = at_the_first;
        for look in 0..2 {
            let expected = (copies && look == 0, false);
            let looked = mirror.looks().await;
            let from_there = case.starts_with("whole") || case.starts_with("left out");
            let rows = if from_there {
                vec!["1"]
            } else {
                vec!["1", "20"]
            };
            assert_eq!(mirror.mirrored("line"), rows, "{case}: {look}");
            assert_eq!(looked, expected, "{case}: {look}");
        }
    }
}

/// A server is dated by its own clock, which can be set back. The file that is
/// written to is dated later than the time then, and it is the same one still:
/// nobody is asked about it, and it costs no copy.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_clock_that_is_set_back_says_nothing_against_a_source() {
    let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("SET timestamp = UNIX_TIMESTAMP() + 600; FLUSH BINARY LOGS;");
    for id in 1..=3 {
        mirror.copy_everything_again().await;
        mirror.source(&format!("INSERT INTO line VALUES ({id});"));
        for _ in 0..2 {
            assert_eq!(mirror.looks().await, (false, false), "copy {id}");
            mirror.assert_exact("line");
        }
    }
}

/// What one server wrote without a name is settled for the one that everything
/// was copied from. A third one can have it, and its log does not tell of it.
/// Three that answer in turn cost no more than a copy each.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_copy_from_one_server_settles_nothing_at_a_third_one() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("INSERT INTO line VALUES (1);");
    mirror.cycle().await;
    mirror.source(
        "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE; \
         INSERT INTO line VALUES (20);",
    );
    assert_eq!(mirror.looks().await, (false, true));
    let second = second_server(&mirror, "(1)");
    let third = second_server(&mirror, "(1),(20)");
    // Each has what set the others up.
    let lacks = |server: &MysqlContainer| {
        let executed = mirror.source("SELECT REPLACE(@@GLOBAL.gtid_executed, '\\n', '');");
        let lacks = format!(
            "SELECT REPLACE(GTID_SUBTRACT('{}', @@GLOBAL.gtid_executed), '\\n', '');",
            executed.trim()
        );
        let lacks = server.query_batch(&lacks).expect("what it lacks");
        server
            .query_batch(&format!("SET GLOBAL gtid_purged = '+{}';", lacks.trim()))
            .expect("it has them");
    };
    lacks(&second);
    let pool =
        |server: &MysqlContainer| super::source_pool(Opts::from_url(&server.dsn()).expect("DSN"));
    mirror.pool = pool(&second);
    assert_eq!(mirror.looks().await, (true, false));
    assert_eq!(mirror.mirrored("line"), ["1"]);
    mirror.pool = pool(&third);
    assert_eq!(mirror.looks().await, (true, false), "at the third one");
    assert_eq!(mirror.mirrored("line"), ["1", "20"]);
    for turn in 0..3 {
        for server in [&second, &third] {
            mirror.pool = pool(server);
            assert_eq!(mirror.looks().await, (false, false), "turn {turn}");
        }
    }
}

/// A server is seen without `gtid_mode = ON` again after everything was copied from
/// another one, and what it writes by then comes to that one as well. Its log does not
/// tell of it, so each time that costs a copy, and no more than one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_server_that_is_seen_again_is_owed_for_again() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("INSERT INTO line VALUES (1);");
    mirror.cycle().await;
    let second = second_server(&mirror, "(1)");
    let executed = mirror.source("SELECT REPLACE(@@GLOBAL.gtid_executed, '\\n', '');");
    let lacks = format!(
        "SELECT REPLACE(GTID_SUBTRACT('{}', @@GLOBAL.gtid_executed), '\\n', '');",
        executed.trim()
    );
    let lacks = second.query_batch(&lacks).expect("what it lacks");
    second
        .query_batch(&format!("SET GLOBAL gtid_purged = '+{}';", lacks.trim()))
        .expect("it has them");
    let first = mirror.pool.clone();
    let there = super::source_pool(Opts::from_url(&second.dsn()).expect("DSN"));
    let mut rows = vec!["1".to_owned()];
    for id in 20..23 {
        mirror.source(&format!(
            "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE; \
             INSERT INTO line VALUES ({id});"
        ));
        mirror.pool = first.clone();
        for look in 0..2 {
            assert_eq!(mirror.looks().await, (false, true), "{id}: {look}");
        }
        second
            .query_batch(&format!(
                "SET sql_log_bin = 0; INSERT INTO line VALUES ({id});"
            ))
            .expect("it comes there, and is not in the log");
        rows.push(id.to_string());
        mirror.pool = there.clone();
        for look in 0..3 {
            let looked = mirror.looks().await;
            assert_eq!(mirror.mirrored("line"), rows, "{id}: {look}, {looked:?}");
            assert_eq!(looked, (look == 0, false), "{id}: {look}");
        }
    }
}

/// The mode goes away between the question for it and the request for the log, and the
/// server refuses that. It has said its mode so. What it writes until it is `ON` again
/// is copied, where no look can find it: the account has too few connections for one,
/// or the file is gone.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_refusal_for_the_mode_is_owed_for() {
    for is_limited in [true, false] {
        let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
        mirror.source("INSERT INTO line VALUES (1);");
        mirror.cycle().await;
        if is_limited {
            mirror.limit(15);
        }
        let here = mirror.pool.clone();
        mirror.pool = mirror.between(
            |run| {
                run("SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE;");
            },
            |_| {},
        );
        let refused = mirror.follows().await;
        assert!(
            matches!(&refused, Err(CdcError::Mysql(error)) if error.to_string().contains("GTID_MODE")),
            "{refused:?}"
        );
        mirror.source(
            "INSERT INTO line VALUES (20); \
             SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = ON; FLUSH BINARY LOGS;",
        );
        if !is_limited {
            let last = file_number(&mirror);
            mirror.source(&format!("PURGE BINARY LOGS TO 'mysql-bin.{last:06}';"));
        }
        mirror.pool = here;
        for look in 0..3 {
            let looked = mirror.looks().await;
            let rows = mirror.mirrored("line");
            assert_eq!(
                rows,
                ["1", "20"],
                "limited {is_limited}, {look}: {looked:?}"
            );
            assert_eq!(looked, (look == 0, false), "limited {is_limited}: {look}");
        }
    }
}

/// The offset of a copy stays what it is while nothing is written: with that of
/// the beginning of the file, a log that lost its end would pass for whole.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn an_idle_look_after_a_copy_keeps_its_offset() {
    let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..9);
    mirror.copy_everything_again().await;
    let copied = mirror.checkpoint();
    assert!(copied.binlog_pos.is_some_and(|position| position > 1000));
    for look in 0..3 {
        assert_eq!(mirror.looks().await, (false, false));
        assert_eq!(mirror.checkpoint(), copied, "look {look}");
    }
}

/// A source was reset, and the connection is lost at any question that is asked
/// before the verdict. What is known of the log that was read stays, or the
/// source itself would be the one that is doubted when it is back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_source_that_was_reset_leaves_no_trace_before_the_verdict() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("FLUSH BINARY LOGS; INSERT INTO line VALUES (1);");
    // Opened twice, the file is certain.
    mirror.cycle().await;
    mirror.cycle().await;
    let last = mirror.numbered();
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let stands = file_number(&mirror);
    mirror.source(&format!("RESET BINARY LOGS AND GTIDS TO {stands};"));
    mirror.write(1000..1000 + last + 3);
    let stored = |mirror: &Mirror| {
        let metadata = mirror.metadata();
        // The verdict itself is kept.
        let marks = pintail_meta::SourceMark::ALL
            .into_iter()
            .filter(|mark| *mark != pintail_meta::SourceMark::Doubted);
        let marks = marks.map(|mark| {
            let value = metadata.source_mark(mark, DATABASE_ID).expect("a mark");
            (mark.name(), value)
        });
        let marks = marks.collect::<Vec<_>>();
        (mirror.checkpoint(), marks)
    };
    let before = stored(&mirror);
    let (relay, pool) = mirror.relayed();
    mirror.pool = pool;
    let mut cuts = 0;
    for question in ["gtid_purged", "gtid_executed", "server_uuid"] {
        for times in 0.. {
            relay.cut_at(question, times);
            let looked = mirror.try_cycle_with(true).await;
            assert_eq!(stored(&mirror), before, "{question} {times}");
            if !relay.has_cut() {
                assert!(looked.expect("a wait").stream.waits_for_source);
                // The next look comes to it anew.
                let metadata = mirror.metadata();
                let [doubted] = &metadata.doubted_servers(DATABASE_ID).expect("read")[..] else {
                    panic!("it is not kept");
                };
                metadata
                    .server_is_not_doubted(DATABASE_ID, &doubted.server)
                    .expect("forgotten");
                metadata
                    .set_source_wait(DATABASE_ID, None)
                    .expect("no wait");
                break;
            }
            cuts += 1;
        }
    }
    assert!(cuts >= 3, "{cuts}");
    assert_eq!(mirror.mirrored("line"), ["1"]);
}

/// A source is reset, and somebody is asked. Nobody answers, and meanwhile it
/// writes on and purges its log past all that was read of the old one. It
/// looks like an ordinary purge by then, and is asked about all the same.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_question_about_a_reset_source_stays_open() {
    let mut forgotten = Vec::new();
    for case in ["from the first file on", "from the file of the place on"] {
        let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
        mirror.source("FLUSH BINARY LOGS; FLUSH BINARY LOGS; FLUSH BINARY LOGS;");
        mirror.write(1..4);
        mirror.cycle().await;
        let (stands, last) = (file_number(&mirror), mirror.numbered());
        let before = mirror.mirrored("line");
        // Opened twice, a file is certain. They are dated to the second.
        mirror.cycle().await;
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        let to = if case.starts_with("from the file") {
            stands
        } else {
            1
        };
        mirror.source(&format!("RESET BINARY LOGS AND GTIDS TO {to};"));
        mirror.write(1000..1000 + last + 3);
        assert_eq!(mirror.looks().await, (false, true), "{case}: the question");
        for _ in 0..stands + 2 {
            mirror.source("FLUSH BINARY LOGS;");
        }
        mirror.write(2000..2003);
        let next = to + stands + 2;
        mirror.source(&format!("PURGE BINARY LOGS TO 'mysql-bin.{next:06}';"));
        for look in 0..3 {
            let looked = mirror.looks().await;
            if looked != (false, true) || mirror.mirrored("line") != before {
                forgotten.push((case, look, looked));
            }
        }
        // An operator says that it is the right one.
        mirror.answered().await;
        assert_eq!(mirror.looks().await, (false, false), "{case}: answered");
        mirror.assert_exact("line");
    }
    assert_eq!(forgotten, [], "nobody has answered");
}

/// What is kept of the log files with these numbers once a stream has opened
/// them, as they say of themselves.
fn heads_of(mirror: &Mirror, files: &[u32]) -> String {
    let server = mirror.source("SELECT @@server_uuid;");
    let heads = files.iter().map(|number| {
        let begins = mirror.source(&format!(
            "SHOW BINLOG EVENTS IN 'mysql-bin.{number:06}' LIMIT 1;"
        ));
        let number_of_server = begins.split('\t').nth(3).expect("a server").to_owned();
        let begun = std::process::Command::new("docker")
            .args(["exec", &mirror.mysql.name, "sh", "-c"])
            .arg(format!(
                "od -An -tu4 -j4 -N4 $(mysql -uroot -ppintail-root -Ne 'SELECT @@log_bin_basename' \
                 2>/dev/null).{number:06}"
            ))
            .output()
            .expect("docker");
        let begun = String::from_utf8(begun.stdout).expect("text");
        format!(
            r#"{{"file":"mysql-bin.{number:06}","begun":{},"server":{number_of_server},"sent_by":"{}"}}"#,
            begun.trim(),
            server.trim()
        )
    });
    format!(
        r#"{{"proven":true,"heads":[{}]}}"#,
        heads.collect::<Vec<_>>().join(",")
    )
}

impl Mirror {
    /// The account may hold so many connections at once. The log says nothing of
    /// that.
    fn limit(&mut self, connections: u32) {
        self.source(&format!(
            "SET sql_log_bin = 0; ALTER USER 'pintail'@'%' WITH MAX_USER_CONNECTIONS {connections};"
        ));
        self.pool = super::source_pool(Opts::from_url(&self.mysql.dsn()).expect("DSN"));
    }
}

/// An account at the limit of its connections is refused a look at the log.
/// That says nothing about the log of an ordinary source.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_look_that_is_refused_says_nothing_against_a_source() {
    let mut doubted = Vec::new();
    let wait = |mirror: &Mirror| {
        let wait = pintail_cdc::SourceWait::of(&mirror.metadata(), DATABASE_ID).expect("read");
        wait.map(|wait| wait.to_string())
    };
    // A table is to be read, with one connection left.
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    mirror.cycle().await;
    mirror.limit(1);
    let admitted = pintail_cdc::admit(
        &mirror.pool,
        &mirror.metadata_path,
        DATABASE_ID,
        "app",
        None,
        (1, true),
    );
    if matches!(admitted.await, Ok(pintail_cdc::Admission::Stands(_))) || wait(&mirror).is_some() {
        doubted.push(format!("a table is to be read: {:?}", wait(&mirror)));
    }
    // The process dies when it has come to the next file, and before that was
    // stored as its place. There is enough to read for the stream to stay open.
    let mut mirror = Mirror::of(
        "CREATE TABLE line (id INT PRIMARY KEY); CREATE TABLE wide (id INT PRIMARY KEY, v LONGTEXT);",
    )
    .await;
    mirror.write(1..4);
    mirror.cycle().await;
    let place = file_number(&mirror);
    for id in 0..30 {
        mirror.source(&format!(
            "INSERT INTO wide VALUES ({id}, REPEAT('x', 1000000));"
        ));
    }
    mirror.source("FLUSH BINARY LOGS;");
    mirror.write(4..6);
    mirror
        .metadata()
        .set_source_mark(
            pintail_meta::SourceMark::LogHeads,
            DATABASE_ID,
            Some(&heads_of(&mirror, &[place, place + 1])),
        )
        .expect("the files it has opened");
    mirror.limit(2);
    for look in 0..2 {
        let looked = mirror.looks().await;
        if looked != (false, false) {
            doubted.push(format!("after a crash, look {look}: {:?}", wait(&mirror)));
        }
    }
    assert_eq!(doubted, Vec::<String>::new());
    mirror.assert_exact("line");
}

/// An account that may have one connection at a time comes to what is written:
/// after a rotation, whether or not it is told where the log ends, right after a
/// copy that had no place to record, and where another server's was recorded. The
/// source counts the stream of the look before until it has sent something to it,
/// so some looks are refused.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn an_account_with_one_connection_goes_on() {
    const LOOKS: u32 = 8;
    let mut stuck = Vec::new();
    for case in [
        "told",
        "not told",
        "copied without a place",
        "after a switch",
    ] {
        let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
        mirror.write(1..4);
        if case == "copied without a place" {
            mirror.revoke("REPLICATION CLIENT");
        }
        mirror.copy_everything_again().await;
        if case == "not told" {
            mirror.revoke("REPLICATION CLIENT");
        }
        if case == "after a switch" {
            mirror.revoke("REPLICATION CLIENT");
            mirror.stands_nowhere();
        }
        mirror.limit(1);
        for rotation in 0..3 {
            if case != "copied without a place" || rotation > 0 {
                mirror.source("FLUSH BINARY LOGS;");
            }
            let mut refused = None;
            for look in 0..LOOKS {
                let id = 10 + rotation * LOOKS + look;
                mirror.write(id..id + 1);
                match mirror.follows().await {
                    Ok(looked) => {
                        assert_eq!(looked, (false, false), "{case} {rotation}");
                        refused = None;
                        break;
                    }
                    Err(error) => refused = Some(error.to_string()),
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            if refused.is_some() {
                stuck.push((case, rotation, refused));
                break;
            }
            mirror.assert_exact("line");
        }
    }
    assert_eq!(stuck, []);
}

/// A keyless table that cannot be copied, as the global read lock is not to be
/// had, stays without its copy. The others are whole, and what is owed is
/// settled by that: two servers that answer in turn are copied once each.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_without_its_copy_does_not_keep_a_debt_open() {
    let mut mirror =
        Mirror::of("CREATE TABLE line (id INT PRIMARY KEY); CREATE TABLE bag (v INT);").await;
    mirror.source("INSERT INTO line VALUES (1); INSERT INTO bag VALUES (1);");
    mirror.cycle().await;
    mirror.revoke("RELOAD");
    mirror.source("SET GLOBAL gtid_mode = ON_PERMISSIVE;");
    assert_eq!(mirror.looks().await, (false, true));
    mirror.source("SET GLOBAL gtid_mode = ON;");
    let other = second_server(&mirror, "(1)");
    other
        .query_batch(
            "SET sql_log_bin = 0; CREATE TABLE bag (v INT); INSERT INTO bag VALUES (1); \
             REVOKE RELOAD ON *.* FROM 'pintail'@'%';",
        )
        .expect("the other server");
    let here = mirror.pool.clone();
    let there = super::source_pool(Opts::from_url(&other.dsn()).expect("DSN"));
    let mut copies = Vec::new();
    for turn in 0..4 {
        for (name, pool) in [("other", &there), ("first", &here)] {
            mirror.pool = pool.clone();
            let (again, waits) = mirror.looks().await;
            assert!(!waits, "{turn} {name}");
            if again {
                copies.push((turn, name));
            }
            // It is tried again by itself, and waits for the lock again.
            let now = mirror.probe().await;
            assert!(mirror.recopy(&now, "bag").await.is_err());
        }
    }
    assert!(mirror.flagged("bag"), "it was copied all the same");
    assert!(copies.len() <= 2, "copied in a circle: {copies:?}");
}

/// The same while the address leads to another server once, which is not let
/// pass or is, and then to the first one again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_question_outlives_the_answers_of_another_server() {
    let mut forgotten = Vec::new();
    for case in [
        "it is late",
        "it is late, after an upgrade",
        "it has another mode",
        "it goes on",
        "it goes on, after an upgrade",
    ] {
        let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
        let other = second_server(&mirror, "(1)");
        mirror.source("FLUSH BINARY LOGS; FLUSH BINARY LOGS; FLUSH BINARY LOGS;");
        if case.starts_with("it is late") {
            mirror.write(1..4);
        } else {
            mirror.source("SET sql_log_bin = 0; INSERT INTO line VALUES (1);");
        }
        if case == "it has another mode" {
            other
                .query_batch("SET GLOBAL gtid_mode = ON_PERMISSIVE;")
                .expect("the mode");
        }
        mirror.cycle().await;
        let (stands, last) = (file_number(&mirror), mirror.numbered());
        // What the other one numbered is put back, and its own is not.
        let others = mirror.source(
            "SELECT REPLACE(GTID_SUBTRACT(@@GLOBAL.gtid_executed, \
               CONCAT(@@server_uuid, ':1-1000000')), '\n', '');",
        );
        mirror.source(&format!(
            "RESET BINARY LOGS AND GTIDS TO 1; SET GLOBAL gtid_purged = '{}';",
            others.trim()
        ));
        mirror.write(1000..1000 + last + 3);
        assert_eq!(mirror.looks().await, (false, true), "{case}: the question");
        for _ in 0..stands + 2 {
            mirror.source("FLUSH BINARY LOGS;");
        }
        mirror.write(2000..2003);
        let next = stands + 3;
        mirror.source(&format!("PURGE BINARY LOGS TO 'mysql-bin.{next:06}';"));
        let here = mirror.pool.clone();
        mirror.pool = super::source_pool(Opts::from_url(&other.dsn()).expect("DSN"));
        let goes_on = case.starts_with("it goes on");
        if case.ends_with("after an upgrade") {
            // Release 0.1.9 has asked, and kept that in the wait alone.
            mirror
                .metadata()
                .set_source_mark(pintail_meta::SourceMark::Doubted, DATABASE_ID, None)
                .expect("nothing beside the wait");
        }
        if goes_on {
            other
                .query_batch("INSERT INTO line VALUES (9);")
                .expect("a row");
        }
        assert_eq!(mirror.looks().await, (false, !goes_on), "{case}: the other");
        if goes_on {
            let first = mirror.source("SELECT @@server_uuid;");
            let shown = pintail_cdc::SourceWait::shown(&mirror.metadata(), DATABASE_ID);
            let shown = shown.expect("read").map(|wait| (wait.server, wait.aside));
            let named = Some((first.trim().to_owned(), true));
            assert_eq!(shown, named, "{case}: the question is shown");
        }
        let before = mirror.mirrored("line");
        mirror.pool = here;
        for look in 0..2 {
            let looked = mirror.looks().await;
            if looked != (false, true) || mirror.mirrored("line") != before {
                forgotten.push((case, look, looked));
            }
        }
        mirror.answered().await;
        assert_eq!(mirror.looks().await, (false, false), "{case}: answered");
        let shown = pintail_cdc::SourceWait::shown(&mirror.metadata(), DATABASE_ID);
        assert!(shown.expect("read").is_none(), "{case}: nothing is asked");
        mirror.assert_exact("line");
    }
    assert_eq!(forgotten, [], "nobody has answered");
}

impl Mirror {
    /// An operator has everything copied from the server that answers, by its
    /// name.
    async fn answered(&self) {
        let mut connection = self.pool.get_conn().await.expect("a connection");
        let called = pintail_snapshot::server_name(&mut connection).await;
        drop(connection);
        self.metadata()
            .begin_resnapshot(DATABASE_ID, called.as_deref(), NOW)
            .expect("begin the copy");
        self.copy_everything().await;
    }
}

/// The same of a source that is read by file and offset.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host, mysql:8.4 and mariadb:11 images"]
async fn a_question_by_file_and_offset_stays_open() {
    let mut forgotten = Vec::new();
    for image in ["mysql:8.4", "mariadb:11"] {
        for began in ["from the first file on", "with the same file again"] {
            let case = (image, began);
            let maria = image.starts_with("mariadb");
            let source = source_by_offset(image);
            let mirror = Mirror::on(source, "CREATE TABLE line (id INT PRIMARY KEY);").await;
            if began.starts_with("from") {
                mirror.source("FLUSH BINARY LOGS; FLUSH BINARY LOGS; FLUSH BINARY LOGS;");
            } else {
                mirror.source(if maria {
                    "RESET MASTER;"
                } else {
                    "RESET BINARY LOGS AND GTIDS;"
                });
                mirror.copy_everything_again().await;
            }
            // Read often enough to be certain of the file.
            for id in 1..4 {
                mirror.write(id..id + 1);
                mirror.cycle().await;
            }
            let stands = file_number(&mirror);
            let before = mirror.mirrored("line");
            // Its files are told apart by the second in which they began.
            tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
            mirror.source(if maria {
                "RESET MASTER;"
            } else {
                "RESET BINARY LOGS AND GTIDS;"
            });
            mirror.write(1000..1020);
            assert_eq!(
                mirror.looks().await,
                (false, true),
                "{case:?}: the question"
            );
            for _ in 0..stands + 2 {
                mirror.source("FLUSH BINARY LOGS;");
            }
            mirror.write(2000..2003);
            mirror.source(&format!(
                "PURGE BINARY LOGS TO 'mysql-bin.{:06}';",
                stands + 2
            ));
            let left = mirror.source("SHOW BINARY LOGS;");
            assert!(!left.contains(&format!("mysql-bin.{stands:06}")), "{left}");
            for look in 0..2 {
                let looked = mirror.looks().await;
                if looked != (false, true) || mirror.mirrored("line") != before {
                    forgotten.push((case, look, looked));
                }
            }
            // Nor does it end where the database is polled from now on.
            if !mirror.stands_while_polled().await {
                forgotten.push((case, 9, (true, false)));
            }
            mirror.answered().await;
            assert_eq!(mirror.looks().await, (false, false), "{case:?}: answered");
            mirror.assert_exact("line");
        }
    }
    assert_eq!(forgotten, [], "nobody has answered");
}

/// When a log file began, as the server says it at `position` of `file`, and
/// how long it took to come to the end of what it sent.
async fn begun_by_the_stream(
    pool: &Pool,
    (file, position): (&str, u64),
) -> (Vec<(u32, u32)>, usize, std::time::Duration) {
    use futures_util::StreamExt as _;

    let connection = pool.get_conn().await.expect("a connection");
    let asked = std::time::Instant::now();
    let request = mysql_async::BinlogStreamRequest::new(4_000_000_000 + connection.id() % 1000)
        .with_filename(file.as_bytes())
        .with_pos(position)
        .with_non_blocking();
    let mut stream = connection.get_binlog_stream(request).await.expect("a log");
    let (mut begun, mut others) = (Vec::new(), 0);
    while let Some(event) = stream.next().await {
        let event = event.expect("an event");
        let header = event.header();
        match header.event_type_raw() {
            0x0f => begun.push((header.timestamp(), header.server_id())),
            _ => others += 1,
        }
    }
    (begun, others, asked.elapsed())
}

/// A copy asks at its own position how the file began. A server says there what
/// it says at the first byte, of a file that it began at its start and of one
/// that came by a rotation, and has nothing more to send: it answers at once, and
/// leaves nothing behind that keeps the file from being purged.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires mysql:5.7, mysql:8.0, mysql:8.4 and mariadb:11 on the configured Docker host"]
async fn a_log_file_says_at_its_end_how_it_began() {
    for image in ["mysql:5.7", "mysql:8.0", "mysql:8.4", "mariadb:11"] {
        let maria = image.starts_with("mariadb");
        let client = if maria { "mariadb" } else { "mysql" };
        let mut arguments = vec![
            "--server-id=311",
            "--log-bin=mysql-bin",
            "--binlog-format=ROW",
        ];
        if maria {
            // It purges nothing without a replica otherwise.
            arguments.push("--loose-slave-connections-needed-for-purge=0");
        } else {
            arguments.extend(["--gtid-mode=ON", "--enforce-gtid-consistency=ON"]);
        }
        let source = MysqlContainer::start_variant("begun", image, client, &arguments);
        let source = source.unwrap_or_else(|error| panic!("{error}"));
        source
            .query_batch(
                "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; \
                 GRANT ALL PRIVILEGES ON *.* TO 'pintail'@'%'; \
                 CREATE TABLE wide (id INT PRIMARY KEY, v LONGTEXT);",
            )
            .expect("the source");
        let relay = Relay::start(&source);
        let direct = super::source_pool(Opts::from_url(&source.dsn()).expect("DSN"));
        let through = super::source_pool(Opts::from_url(&relay.dsn()).expect("relay DSN"));
        let status = if matches!(image, "mysql:8.4") {
            "SHOW BINARY LOG STATUS;"
        } else {
            "SHOW MASTER STATUS;"
        };
        for (how, first) in [("a start", 1), ("a rotation", 100)] {
            for id in first..first + 12 {
                source
                    .query_batch(&format!(
                        "INSERT INTO wide VALUES ({id}, REPEAT('x', 1000000));"
                    ))
                    .expect("rows");
            }
            // The rows are of another second than the file.
            tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
            source
                .query_batch(&format!(
                    "INSERT INTO wide VALUES ({}, 'last');",
                    first + 50
                ))
                .expect("a row");
            let said = source.query_batch(status).expect("the end");
            let mut said = said.split('\t');
            let file = said.next().expect("a file").trim().to_owned();
            let end = said.next().and_then(|end| end.trim().parse::<u64>().ok());
            let end = end.expect("an offset");
            assert!(end > 12_000_000, "{image} {how}: {end}");
            let (from_the_first, sent, _) = begun_by_the_stream(&direct, (&file, 4)).await;
            assert!(sent > 12, "{image} {how}: {sent}");
            assert_eq!(from_the_first.len(), 1, "{image} {how}");
            assert_ne!(from_the_first[0].0, 0, "{image} {how}");
            for (way, pool) in [("directly", &direct), ("through a proxy", &through)] {
                let (at_the_end, sent, took) = begun_by_the_stream(pool, (&file, end)).await;
                assert_eq!(at_the_end, from_the_first, "{image} {how} {way}");
                assert!(sent <= 2, "{image} {how} {way}: {sent} events more");
                assert!(took.as_millis() < 1000, "{image} {how} {way}: {took:?}");
                let left = source
                    .query_batch(
                        "SELECT COUNT(*) FROM information_schema.PROCESSLIST \
                         WHERE COMMAND LIKE 'Binlog Dump%';",
                    )
                    .expect("the sessions");
                assert_eq!(left.trim(), "0", "{image} {how} {way}: it waits on");
            }
            source
                .query_batch("FLUSH BINARY LOGS;")
                .expect("a rotation");
            let said = source.query_batch(status).expect("the end");
            let next = said.split('\t').next().expect("a file").trim().to_owned();
            // MariaDB keeps a file until what is in it is on the disk, which it
            // finds out in the background.
            let looks = if maria { 20 } else { 1 };
            let mut left = String::new();
            for look in 0..looks {
                if look > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
                left = source
                    .query_batch(&format!("PURGE BINARY LOGS TO '{next}'; SHOW BINARY LOGS;"))
                    .expect("a purge");
                if !left.contains(&file) {
                    break;
                }
            }
            assert!(!left.contains(&file), "{image} {how}: {left}");
        }
    }
}

impl Mirror {
    /// The file the mirror stands in is taken for the one of that name that the
    /// source has now, as where both began within one second.
    fn takes_the_file_for_its_own(&self) {
        let metadata = self.metadata();
        let place = metadata.log_place(DATABASE_ID).expect("read");
        let mut place = place.expect("a place");
        let (_, number) = place.file.rsplit_once('.').expect("a number");
        let heads = heads_of(self, &[number.parse().expect("a number")]);
        let number_after = |key: &str| {
            let (_, rest) = heads.split_once(key).expect(key);
            let digits = rest.chars().take_while(char::is_ascii_digit);
            digits.collect::<String>().parse::<u32>().expect("a number")
        };
        place.begun = (number_after("\"begun\":"), number_after("\"server\":"));
        for (mark, value) in [
            (pintail_meta::SourceMark::Place, place.encoded()),
            (pintail_meta::SourceMark::LogHeads, heads),
        ] {
            metadata
                .set_source_mark(mark, DATABASE_ID, Some(&value))
                .expect("a mark");
        }
    }
}

/// The source's log is started over within the second, under the name of the file
/// the mirror stands in, and can be read from the old offset on. What was written
/// before that arrives with the first look, and before what came later: by the
/// cycles of the supervisor, which follow the log, and by one that ends with it,
/// and whether or not the account is told where the log ends.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_log_started_over_within_the_second_is_read_in_its_order() {
    let mut wrong = Vec::new();
    for (followed, told) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY, v INT);").await;
        mirror.source("INSERT INTO line VALUES (1, 0), (2, 0);");
        // Both begin with the history before them and two like statements, so
        // their offsets are alike.
        mirror.starts_its_log_over();
        mirror.copy_everything_again().await;
        let two = |one: u32, other: u32| {
            mirror.source(&format!("UPDATE line SET v = {one} WHERE id = 1;"));
            mirror.source(&format!("UPDATE line SET v = {other} WHERE id = 2;"));
        };
        two(5, 5);
        mirror.cycle().await;
        mirror.starts_its_log_over();
        // The one changes again later, the other does not.
        two(1, 7);
        for id in 10..60 {
            mirror.source(&format!("INSERT INTO line VALUES ({id}, 0);"));
        }
        mirror.source("UPDATE line SET v = 2 WHERE id = 1;");
        mirror.takes_the_file_for_its_own();
        if !told {
            mirror.revoke("REPLICATION CLIENT");
        }
        let (report, targets) = mirror.open();
        let follow = followed.then_some(std::time::Duration::from_secs(1));
        let result = Box::pin(run_cdc(
            &mirror.pool,
            &mirror.metadata_path,
            DATABASE_ID,
            &report,
            targets,
            CdcOptions {
                blocking: false,
                follow,
                ..CdcOptions::default()
            },
        ))
        .await
        .expect("one look");
        let recopied = result.recopied;
        drop(result);
        let source = mirror.source("SELECT * FROM line;");
        let mut source = source.lines().map(str::to_owned).collect::<Vec<_>>();
        source.sort();
        let here = mirror.mirrored("line");
        if recopied || here != source {
            let changed = here.into_iter().filter(|row| !row.ends_with("\t0"));
            wrong.push((followed, told, recopied, changed.collect::<Vec<_>>()));
        }
    }
    assert_eq!(wrong, []);
}

/// A source without transactions that have names, whose log is read by file and
/// offset.
fn source_by_offset(image: &str) -> MysqlContainer {
    let maria = image.starts_with("mariadb");
    let arguments = [
        "--server-id=311",
        "--log-bin=mysql-bin",
        "--binlog-format=ROW",
        "--binlog-row-image=FULL",
        if maria {
            // It purges nothing without a replica otherwise.
            "--loose-slave-connections-needed-for-purge=0"
        } else {
            "--gtid-mode=OFF"
        },
    ];
    let client = if maria { "mariadb" } else { "mysql" };
    MysqlContainer::start_variant("by-offset", image, client, &arguments)
        .unwrap_or_else(|error| panic!("{error}"))
}

/// The server cannot open the file the mirror stands in. It is an ordinary
/// source all the same, and nobody is asked. A moment costs nothing, nor does
/// the last file of the log, where a copy would stand in the same one. Any other
/// costs one copy.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host, mysql:8.4 and mariadb:11 images"]
async fn a_file_that_cannot_be_opened_is_no_other_history() {
    let mut said = Vec::new();
    let read = [
        "by GTIDs",
        "by GTIDs without a place",
        "by GTIDs without a file",
        "mysql:8.4",
        "mariadb:11",
    ];
    for (how, (case, expected)) in read.into_iter().flat_map(|how| {
        [
            ("for a moment", "(false, false)"),
            ("the last file", "not read"),
            ("one before", "(true, false)"),
        ]
        // MariaDB does not list its files then, and nothing is made of that.
        .map(|(case, expected)| match how {
            "mariadb:11" => (how, (case, "not read")),
            _ => (how, (case, expected)),
        })
    }) {
        let by_name = how.starts_with("by GTIDs");
        let schema = "CREATE TABLE line (id INT PRIMARY KEY);";
        let mut mirror = if by_name {
            Mirror::of(schema).await
        } else {
            Mirror::on(source_by_offset(how), schema).await
        };
        for id in 1..4 {
            mirror.write(id..id + 1);
            mirror.cycle().await;
        }
        let file = mirror.checkpoint().binlog_file.expect("a file");
        if how.ends_with("without a file") {
            mirror.revoke("REPLICATION CLIENT");
            mirror.copy_everything_again().await;
            assert_eq!(mirror.checkpoint().binlog_file, None);
        }
        mirror.write(4..6);
        if case == "one before" {
            mirror.source("FLUSH BINARY LOGS;");
        }
        if how.ends_with("without a place") {
            mirror.stands_nowhere();
        }
        let name = mirror.mysql.name.clone();
        let mode = move |mode: &str| {
            let done = std::process::Command::new("docker")
                .args(["exec", "--user", "root", &name, "chmod", mode])
                .arg(format!("/var/lib/mysql/{file}"))
                .status()
                .expect("docker");
            assert!(done.success());
        };
        mode("000");
        let back = (case == "for a moment").then(|| {
            let mode = mode.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(1200));
                mode("640");
            })
        });
        // The last one stays so for more than one cycle.
        let cycles = if case == "the last file" { 2 } else { 1 };
        let mut looked = Vec::new();
        for _ in 0..cycles {
            looked.push(match mirror.try_cycle_with(true).await {
                Ok(result) => {
                    format!("{:?}", (result.recopied, result.stream.waits_for_source))
                }
                Err(CdcError::Mysql(error)) => {
                    eprintln!("{how} {case}: {error}");
                    "not read".to_owned()
                }
                Err(error) => error.to_string(),
            });
        }
        if let Some(back) = back {
            back.join().expect("readable again");
        }
        let asked = mirror.metadata().source_wait(DATABASE_ID).expect("read");
        if looked.iter().any(|looked| looked != expected) || asked.is_some() {
            said.push((how, case, looked, asked));
            continue;
        }
        mode("640");
        assert_eq!(
            mirror.looks().await,
            (false, false),
            "{how} {case}: readable again"
        );
        mirror.assert_exact("line");
    }
    assert_eq!(said, []);
}

impl Mirror {
    /// Whether the source is asked about where the tables are to be polled.
    async fn stands_while_polled(&self) -> bool {
        let mode = |mode: &str| {
            let metadata = self.metadata();
            let database = metadata.database(DATABASE_ID).expect("read");
            let probe = database.expect("there").probe_json.expect("a probe");
            metadata
                .update_database_probe(DATABASE_ID, &probe, mode, NOW)
                .expect("the mode");
        };
        mode("polling");
        let path = &self.metadata_path;
        let admitted =
            pintail_cdc::admit(&self.pool, path, DATABASE_ID, "app", None, (1, true)).await;
        mode("cdc");
        matches!(admitted, Ok(pintail_cdc::Admission::Stands(_)))
    }
}

/// Leads each connection to the next one of several servers, as a balancer does.
fn balanced(sources: &[&MysqlContainer]) -> Pool {
    let ports = sources.iter().map(|source| source.port).collect::<Vec<_>>();
    let host = sources[0].host.trim_matches(['[', ']']).to_owned();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("an address");
    let port = listener.local_addr().expect("a port").port();
    std::thread::spawn(move || {
        for (index, client) in listener.incoming().enumerate() {
            let Ok(client) = client else { return };
            let next = index % ports.len();
            let Ok(server) = std::net::TcpStream::connect((host.as_str(), ports[next])) else {
                return;
            };
            let ways = [
                (client.try_clone(), server.try_clone()),
                (Ok(server), Ok(client)),
            ];
            for (from, to) in ways {
                let (Ok(mut from), Ok(mut to)) = (from, to) else {
                    return;
                };
                std::thread::spawn(move || {
                    let _ended = std::io::copy(&mut from, &mut to);
                    let _closed = to.shutdown(std::net::Shutdown::Both);
                    let _closed = from.shutdown(std::net::Shutdown::Both);
                });
            }
        }
    });
    let dsn = format!("mysql://pintail:pintail@127.0.0.1:{port}/app");
    super::source_pool(Opts::from_url(&dsn).expect("DSN"))
}

/// The source's log is started over within the second, under the name of the file
/// the mirror stands in, and ends before the offset. Nothing with a GTID is missing,
/// so it goes on, whether or not the account is told where the log ends.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_log_that_ends_before_the_offset_costs_nothing() {
    let mut copied = Vec::new();
    for told in [true, false] {
        let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
        mirror.starts_its_log_over();
        mirror.copy_everything_again().await;
        for id in 1..20 {
            mirror.write(id..id + 1);
        }
        mirror.cycle().await;
        mirror.starts_its_log_over();
        mirror.write(20..21);
        mirror.takes_the_file_for_its_own();
        if !told {
            mirror.revoke("REPLICATION CLIENT");
        }
        copied.push((told, mirror.looks().await));
        mirror.assert_exact("line");
    }
    assert_eq!(copied, [(true, (false, false)), (false, (false, false))]);
}

/// Runs statements at the source.
type AtTheSource = Box<dyn Fn(&str) + Send>;

impl Mirror {
    /// The source behind a relay that does something `before` the first stream by
    /// GTIDs is asked for, and `after` that has begun: as somebody connects next.
    fn between(
        &self,
        before: impl FnOnce(&AtTheSource) + Send + 'static,
        after: impl FnOnce(&AtTheSource) + Send + 'static,
    ) -> Pool {
        let mut after = Some(after);
        self.between_each(before, move |_, run| {
            if let Some(after) = after.take() {
                after(run);
            }
        })
    }

    /// The same, with something for `each` connection after that, by its number.
    fn between_each(
        &self,
        before: impl FnOnce(&AtTheSource) + Send + 'static,
        mut each: impl FnMut(usize, &AtTheSource) + Send + 'static,
    ) -> Pool {
        use std::sync::atomic::{AtomicBool, Ordering};
        let host = self.mysql.host.trim_matches(['[', ']']).to_owned();
        let (port, name) = (self.mysql.port, self.mysql.name.clone());
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("an address");
        let here = listener.local_addr().expect("a port").port();
        let at_the_source = move || -> AtTheSource {
            let name = name.clone();
            Box::new(move |sql: &str| {
                let done = std::process::Command::new("docker")
                    .args(["exec", &name, "mysql", "-uroot", "-ppintail-root", "app"])
                    .args(["-e", sql])
                    .status();
                assert!(done.expect("docker").success(), "{sql}");
            })
        };
        let has_begun = std::sync::Arc::new(AtomicBool::new(false));
        let before = std::sync::Arc::new(std::sync::Mutex::new(Some(before)));
        std::thread::spawn(move || {
            let mut numbers = 0..;
            for client in listener.incoming() {
                let Ok(client) = client else { return };
                if has_begun.load(Ordering::SeqCst)
                    && let Some(number) = numbers.next()
                {
                    each(number, &at_the_source());
                }
                let server = std::net::TcpStream::connect((host.as_str(), port)).expect("source");
                let (mut back, mut to) = (
                    server.try_clone().expect("a way"),
                    client.try_clone().expect("a way"),
                );
                std::thread::spawn(move || {
                    let _ended = std::io::copy(&mut back, &mut to);
                    let _closed = to.shutdown(std::net::Shutdown::Both);
                });
                let (mut from, mut to) = (client, server);
                let (before, has_begun) = (before.clone(), has_begun.clone());
                let at_the_source = at_the_source();
                std::thread::spawn(move || {
                    use std::io::{Read as _, Write as _};
                    const DUMP_BY_NAMES: u8 = 0x1e;
                    let mut buffer = vec![0_u8; 64 * 1024];
                    while let Ok(read @ 1..) = from.read(&mut buffer) {
                        let is_dump = buffer[..read].get(4) == Some(&DUMP_BY_NAMES);
                        if is_dump && let Some(before) = before.lock().expect("once").take() {
                            before(&at_the_source);
                            has_begun.store(true, Ordering::SeqCst);
                        }
                        if to.write_all(&buffer[..read]).is_err() {
                            break;
                        }
                    }
                    let _closed = to.shutdown(std::net::Shutdown::Both);
                });
            }
        });
        let dsn = format!("mysql://pintail:pintail@127.0.0.1:{here}/app");
        super::source_pool(Opts::from_url(&dsn).expect("DSN"))
    }

    /// A proxy that leads statements to the source, and the first stream by GTIDs
    /// to `other`: what is said on a connection is said to both, by an account
    /// that has no password on either.
    fn crossed(&self, other: &MysqlContainer) -> Pool {
        const DUMP_BY_NAMES: u8 = 0x1e;
        self.crossed_at(other, (DUMP_BY_NAMES, true))
    }

    /// The same for a stream that is opened by `command`: the first one, or each.
    fn crossed_at(&self, other: &MysqlContainer, (command, once): (u8, bool)) -> Pool {
        use std::{
            io::{Read as _, Write as _},
            net::{Shutdown, TcpListener, TcpStream},
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            },
        };
        const DUMP_BY_NAMES: u8 = 0x1e;
        /// Hands on what `from` says for as long as it is the one that `answers`.
        fn answer(mut from: TcpStream, mut to: TcpStream, crossed: Arc<AtomicBool>, answers: bool) {
            std::thread::spawn(move || {
                let mut buffer = vec![0_u8; 64 * 1024];
                while let Ok(read @ 1..) = from.read(&mut buffer) {
                    if crossed.load(Ordering::SeqCst) == answers
                        && to.write_all(&buffer[..read]).is_err()
                    {
                        break;
                    }
                }
                if crossed.load(Ordering::SeqCst) == answers {
                    let _closed = to.shutdown(Shutdown::Both);
                }
            });
        }
        for server in [&self.mysql, other] {
            server
                .query_batch(
                    "SET sql_log_bin = 0; CREATE USER 'plain'@'%'; \
                     GRANT ALL PRIVILEGES ON *.* TO 'plain'@'%';",
                )
                .expect("an account");
        }
        let at = |server: &MysqlContainer| {
            let host = server.host.trim_matches(['[', ']']).to_owned();
            (host, server.port)
        };
        let (source, other) = (at(&self.mysql), at(other));
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("an address");
        let here = listener.local_addr().expect("a port").port();
        let first = Arc::new(AtomicBool::new(true));
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(mut client) = client else { return };
                let connect = |to: &(String, u16)| TcpStream::connect((to.0.as_str(), to.1));
                let mut source = connect(&source).expect("the source");
                let mut other = connect(&other).expect("the other one");
                let crossed = Arc::new(AtomicBool::new(false));
                for (server, answers) in [(&source, false), (&other, true)] {
                    let server = server.try_clone().expect("a way");
                    let client = client.try_clone().expect("a way");
                    answer(server, client, crossed.clone(), answers);
                }
                let first = first.clone();
                std::thread::spawn(move || {
                    let mut buffer = vec![0_u8; 64 * 1024];
                    while let Ok(read @ 1..) = client.read(&mut buffer) {
                        let said = &buffer[..read];
                        if said.get(4) == Some(&command)
                            && (first.swap(false, Ordering::SeqCst) || !once)
                        {
                            // What it has answered so far is thrown away.
                            std::thread::sleep(std::time::Duration::from_millis(500));
                            crossed.store(true, Ordering::SeqCst);
                            let _closed = source.shutdown(Shutdown::Both);
                        }
                        let is_crossed = crossed.load(Ordering::SeqCst);
                        let to_the_source = is_crossed || source.write_all(said).is_ok();
                        let is_dump = matches!(said.get(4), Some(&DUMP_BY_NAMES | &0x12));
                        // Any other stream is the source's alone.
                        let to_the_other = !is_crossed && is_dump || other.write_all(said).is_ok();
                        if !(to_the_source && to_the_other) {
                            break;
                        }
                    }
                    let _closed = source.shutdown(Shutdown::Both);
                    let _closed = other.shutdown(Shutdown::Both);
                });
            }
        });
        let dsn = format!("mysql://plain@127.0.0.1:{here}/app");
        super::source_pool(Opts::from_url(&dsn).expect("DSN"))
    }

    /// `(copied, waits)` after a cycle as the supervisor runs it.
    async fn follows(&self) -> Result<(bool, bool), CdcError> {
        let (report, targets) = self.open();
        let options = CdcOptions {
            blocking: false,
            follow: Some(std::time::Duration::from_secs(1)),
            ..CdcOptions::default()
        };
        let ended = Box::pin(run_cdc(
            &self.pool,
            &self.metadata_path,
            DATABASE_ID,
            &report,
            targets,
            options,
        ));
        let ended = ended.await?;
        Ok((ended.recopied, ended.stream.waits_for_source))
    }
}

/// Another server sends the log than the one that was asked, and begins in a
/// later file. That says nothing of the files of the one that was.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn the_file_another_server_begins_in_is_not_used() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("SET GLOBAL server_id = 311;");
    mirror.write(1..4);
    mirror.cycle().await;
    mirror.source("FLUSH BINARY LOGS;");
    mirror.write(4..6);
    let here = mirror.pool.clone();
    mirror.pool = mirror.between(
        |run| run("SET GLOBAL server_id = 999"),
        |run| run("SET GLOBAL server_id = 311"),
    );
    let looked = mirror
        .try_cycle_with(true)
        .await
        .map(|result| result.recopied);
    assert!(
        matches!(looked, Err(CdcError::SplitSource { sends: 999, .. })),
        "{looked:?}"
    );
    assert_eq!(mirror.mirrored("line").len(), 3);
    mirror.pool = here;
    mirror.source("SET GLOBAL server_id = 311;");
    assert_eq!(mirror.looks().await, (false, false));
    mirror.assert_exact("line");
}

/// The stream by GTIDs begins in a later file than the mirror stands in. Before the
/// log is looked through from there, it is started over, and has the old file
/// again, as old by what that says. A row changes in it before the offset and
/// after it: what is applied is applied in the order of the source.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_log_that_is_started_over_between_two_streams_is_read_in_its_order() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY, v INT);").await;
    mirror.source("SET GLOBAL server_id = 311; INSERT INTO line VALUES (1, 0), (2, 0);");
    mirror.starts_its_log_over();
    mirror.copy_everything_again().await;
    let two = |one: u32, other: u32| {
        format!("UPDATE line SET v = {one} WHERE id = 1; UPDATE line SET v = {other} WHERE id = 2;")
    };
    mirror.source(&two(5, 5));
    mirror.cycle().await;
    mirror.source("FLUSH BINARY LOGS;");
    let applied = mirror.source("SELECT REPLACE(@@GLOBAL.gtid_executed, '\n', '');");
    // The second in which the other file is going to begin.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let begins = now.expect("a clock").as_secs() + 8;
    let place = mirror.metadata().log_place(DATABASE_ID).expect("read");
    let mut place = place.expect("a place");
    place.begun.0 = u32::try_from(begins).expect("this century");
    mirror
        .metadata()
        .set_source_mark(
            pintail_meta::SourceMark::Place,
            DATABASE_ID,
            Some(&place.encoded()),
        )
        .expect("a mark");
    let here = mirror.pool.clone();
    mirror.pool = mirror.between(
        |_| {},
        move |run| {
            run(&format!(
                "SELECT SLEEP({begins} + 0.05 - UNIX_TIMESTAMP(NOW(3))); \
                 RESET BINARY LOGS AND GTIDS TO 7; SET GLOBAL gtid_purged = '{}'; {} \
                 UPDATE line SET v = 2 WHERE id = 1;",
                applied.trim(),
                two(1, 7)
            ));
        },
    );
    let mut looked = Vec::new();
    for look in 0..4 {
        looked.push(mirror.follows().await.map_err(|error| error.to_string()));
        if look == 0 {
            mirror.pool = here.clone();
        }
    }
    println!("{looked:?}");
    assert_eq!(looked.last(), Some(&Ok((false, false))), "{looked:?}");
    mirror.assert_exact("line");
}

/// The source is slow to answer as a copy asks when its log file was begun. The
/// limit cuts that off, and the answer comes later: nobody who takes a connection
/// of the pool then reads it as the one to his own question.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_late_answer_of_the_log_is_read_by_nobody() {
    let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    let host = mirror.mysql.host.trim_matches(['[', ']']).to_owned();
    let port = mirror.mysql.port;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("an address");
    let here = listener.local_addr().expect("a port").port();
    let held = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let holds = held.clone();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        const REGISTER: u8 = 0x15;
        for client in listener.incoming() {
            let Ok(mut client) = client else { return };
            let mut server = std::net::TcpStream::connect((host.as_str(), port)).expect("source");
            let mut from = server.try_clone().expect("a way");
            let mut to = client.try_clone().expect("a way");
            let late = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let is_late = late.clone();
            std::thread::spawn(move || {
                let mut buffer = vec![0_u8; 64 * 1024];
                while let Ok(read @ 1..) = from.read(&mut buffer) {
                    if is_late.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_secs(4));
                    }
                    if to.write_all(&buffer[..read]).is_err() {
                        break;
                    }
                }
                let _closed = to.shutdown(std::net::Shutdown::Both);
            });
            let held = held.clone();
            std::thread::spawn(move || {
                let mut buffer = vec![0_u8; 64 * 1024];
                while let Ok(read @ 1..) = client.read(&mut buffer) {
                    if buffer[..read].get(4) == Some(&REGISTER) {
                        held.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        late.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    if server.write_all(&buffer[..read]).is_err() {
                        break;
                    }
                }
                let _closed = server.shutdown(std::net::Shutdown::Both);
            });
        }
    });
    // As the options come, a connection that is given back is reset.
    for reset in ["", "?reset_connection=false"] {
        let dsn = format!("mysql://pintail:pintail@127.0.0.1:{here}/app{reset}");
        let pool = Pool::new(Opts::from_url(&dsn).expect("DSN"));
        mirror
            .metadata()
            .begin_resnapshot(DATABASE_ID, None, NOW)
            .expect("begin the copy");
        let report = mirror.probe().await;
        mirror.store_probe(&report);
        let before = holds.load(std::sync::atomic::Ordering::SeqCst);
        let options = SnapshotOptions::default();
        let copied = mirror.copy_through(&pool, &report, &["line"], options, |_| {});
        // It goes on without what was asked.
        assert!(copied.await.is_ok(), "nothing but a place is lost");
        let place = mirror.metadata().log_place(DATABASE_ID).expect("read");
        assert_eq!(place, None, "it was not cut off");
        assert!(holds.load(std::sync::atomic::Ordering::SeqCst) > before);
        // The answer comes two seconds after that.
        let started = std::time::Instant::now();
        let mut number = 0_u32;
        while started.elapsed() < std::time::Duration::from_secs(4) {
            // All that the pool has at the moment.
            let mut taken = Vec::new();
            for _ in 0..3 {
                number += 1;
                let mut connection = pool.get_conn().await.expect("a connection");
                let asked = format!("SELECT {number}");
                let said =
                    mysql_async::prelude::Queryable::query_first::<u32, _>(&mut connection, asked);
                let said = said.await;
                assert!(
                    matches!(said, Ok(Some(said)) if said == number),
                    "{reset}: {said:?} to {number} after {:?}",
                    started.elapsed()
                );
                taken.push(connection);
            }
        }
    }
}

/// A source starts its log over and puts its history back, while the mirror has no
/// second connection to look at its place. It goes on by the GTIDs once there is one
/// again, and stands in the new log then: that costs neither a copy nor a question.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_new_log_that_is_not_looked_at_raises_no_question() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("FLUSH BINARY LOGS; FLUSH BINARY LOGS;");
    mirror.write(1..4);
    mirror.copy_everything_again().await;
    mirror.write(4..6);
    mirror.cycle().await;
    let applied = mirror.source("SELECT REPLACE(@@GLOBAL.gtid_executed, '\n', '');");
    mirror.source(&format!(
        "RESET BINARY LOGS AND GTIDS; SET GLOBAL gtid_purged = '{}';",
        applied.trim()
    ));
    mirror.write(6..8);
    let limit = |connections: u32| {
        format!(
            "SET sql_log_bin = 0; \
             ALTER USER 'pintail'@'%' WITH MAX_USER_CONNECTIONS {connections};"
        )
    };
    // From here on the source counts them.
    mirror.source(&limit(50));
    let here = mirror.pool.clone();
    mirror.pool = mirror.between_each(
        move |run| run(&limit(1)),
        // One is to be had again after the look has given up.
        move |number, run| {
            if number == 5 {
                run(&limit(50));
            }
        },
    );
    // The guard asks about the new log on a connection as well, as in earlier
    // releases: it waits for one.
    let looked = mirror.follows().await;
    assert!(
        matches!(looked, Ok((false, false)) | Err(CdcError::Mysql(_))),
        "{looked:?}"
    );
    mirror.pool = here;
    assert_eq!(mirror.follows().await.expect("a look"), (false, false));
    mirror.assert_exact("line");
    for id in [20, 30] {
        mirror.source("FLUSH BINARY LOGS;");
        mirror.write(id..id + 2);
        assert_eq!(mirror.follows().await.expect("a look"), (false, false));
        mirror.assert_exact("line");
    }
}

/// While the log is looked through, nobody reads the stream by GTIDs. A source with
/// little patience, and much to send, waits for as long as that takes.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_source_waits_while_its_log_is_looked_through() {
    let schema = "CREATE TABLE line (id INT PRIMARY KEY, v LONGTEXT);";
    let mut mirror = Mirror::of(schema).await;
    mirror.source("INSERT INTO line VALUES (1, 'a');");
    mirror.cycle().await;
    mirror.source("SET GLOBAL net_write_timeout = 5; FLUSH BINARY LOGS;");
    mirror.source("INSERT INTO line VALUES (2, REPEAT('x', 20000000));");
    mirror.pool = mirror.between(
        |_| {},
        |_| std::thread::sleep(std::time::Duration::from_secs(9)),
    );
    let (report, targets) = mirror.open();
    let ended = Box::pin(run_cdc(
        &mirror.pool,
        &mirror.metadata_path,
        DATABASE_ID,
        &report,
        targets,
        CdcOptions {
            blocking: false,
            follow: Some(std::time::Duration::from_secs(1)),
            max_reconnect_attempts: 0,
            ..CdcOptions::default()
        },
    ))
    .await;
    let ended = ended.map(|ended| ended.recopied);
    assert!(matches!(ended, Ok(false)), "{ended:?}");
    assert_eq!(mirror.mirrored("line").len(), 2);
}

/// A source on which nothing is written goes on to new log files, and purges the old
/// ones, while no second connection is to be had. The mirror goes with it, or it
/// would copy everything once it can look again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn an_idle_source_that_is_not_looked_at_costs_no_copy() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    mirror.cycle().await;
    let here = mirror.pool.clone();
    mirror.source("FLUSH BINARY LOGS;");
    for look in 0..2 {
        let no_second = mirror.between(
            |_| {},
            |run| run("SET sql_log_bin = 0; ALTER USER 'pintail'@'%' ACCOUNT LOCK;"),
        );
        mirror.pool = no_second;
        let looked = mirror.follows().await.expect("a look");
        assert_eq!(looked, (false, false), "{look}");
        mirror.source("SET sql_log_bin = 0; ALTER USER 'pintail'@'%' ACCOUNT UNLOCK;");
    }
    mirror.pool = here;
    let last = mirror.source("SHOW BINARY LOG STATUS;");
    let last = last.split('\t').next().expect("a file");
    mirror.source(&format!("PURGE BINARY LOGS TO '{last}';"));
    assert_eq!(mirror.follows().await.expect("a look"), (false, false));
    mirror.write(4..6);
    assert_eq!(mirror.follows().await.expect("a look"), (false, false));
    mirror.assert_exact("line");
}

/// The connection beside the stream answers too late, or not at all, and not for a
/// limit. A release without a place opens none, and goes on: so does this one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_look_that_fails_holds_nothing_up() {
    for case in ["late", "locked"] {
        let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
        mirror.write(1..4);
        mirror.cycle().await;
        for id in 10..13 {
            mirror.source("FLUSH BINARY LOGS;");
            mirror.write(id..id + 1);
            let here = mirror.pool.clone();
            mirror.pool = mirror.between(
                |_| {},
                move |run| {
                    if case == "late" {
                        std::thread::sleep(std::time::Duration::from_secs(12));
                    } else {
                        run("SET sql_log_bin = 0; ALTER USER 'pintail'@'%' ACCOUNT LOCK;");
                    }
                },
            );
            let (report, targets) = mirror.open();
            let ended = Box::pin(run_cdc(
                &mirror.pool,
                &mirror.metadata_path,
                DATABASE_ID,
                &report,
                targets,
                CdcOptions {
                    blocking: false,
                    follow: Some(std::time::Duration::from_secs(1)),
                    max_reconnect_attempts: 0,
                    stream_stall: std::time::Duration::from_secs(8),
                    ..CdcOptions::default()
                },
            ))
            .await;
            let ended = ended.map(|ended| ended.recopied);
            assert!(matches!(ended, Ok(false)), "{case} {id}: {ended:?}");
            if case == "locked" {
                mirror.source("SET sql_log_bin = 0; ALTER USER 'pintail'@'%' ACCOUNT UNLOCK;");
            }
            mirror.pool = here;
            mirror.assert_exact("line");
        }
    }
}

/// The stream by GTIDs comes from another server than the one that was asked, which
/// has the same number, lacks what is missing here, and begins in a later file. The
/// log of the source was started over within the second. What is applied is applied
/// in the order of the source all the same.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn two_servers_of_one_number_bring_nothing_in_another_order() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY, v INT);").await;
    let other = second_server(&mirror, "(1)");
    mirror.source("INSERT INTO line VALUES (1, 0), (2, 0);");
    mirror.starts_its_log_over();
    mirror.copy_everything_again().await;
    let two = |one: u32, other: u32| {
        mirror.source(&format!("UPDATE line SET v = {one} WHERE id = 1;"));
        mirror.source(&format!("UPDATE line SET v = {other} WHERE id = 2;"));
    };
    two(5, 5);
    mirror.cycle().await;
    let applied = mirror.source("SELECT REPLACE(@@GLOBAL.gtid_executed, '\n', '');");
    let number = mirror.source("SELECT @@GLOBAL.server_id;");
    other
        .query_batch(&format!(
            "SET GLOBAL server_id = {}; RESET BINARY LOGS AND GTIDS TO 8; \
             SET GLOBAL gtid_purged = '{}';",
            number.trim(),
            applied.trim()
        ))
        .expect("it has what the mirror has");
    mirror.starts_its_log_over();
    two(1, 7);
    mirror.source("UPDATE line SET v = 2 WHERE id = 1;");
    mirror.takes_the_file_for_its_own();
    let here = mirror.pool.clone();
    mirror.pool = mirror.crossed(&other);
    let crossed = mirror.follows().await.map_err(|error| error.to_string());
    println!("crossed: {crossed:?}, {:?}", mirror.mirrored("line"));
    // Nothing of the source has come, as the other server has nothing of it.
    assert_eq!(crossed, Ok((false, false)));
    assert_eq!(mirror.mirrored("line"), ["1\t5", "2\t5"]);
    mirror.pool = here;
    assert_eq!(mirror.follows().await.expect("a look"), (false, false));
    mirror.assert_exact("line");
}

/// An upgrade from a release that kept no place, but the file it had read. The log
/// goes on in another file after the server has said where it ends, and before the
/// stream begins. A transaction without a GTID in between is found.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_rotation_as_the_stream_is_opened_does_not_pass_over_a_file() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    mirror.cycle().await;
    mirror.stands_nowhere();
    mirror.pool = mirror.between(
        |run| {
            run("SET GLOBAL gtid_mode = ON_PERMISSIVE; \
                 SET GLOBAL gtid_mode = OFF_PERMISSIVE; INSERT INTO line VALUES (4); \
                 SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = ON; \
                 INSERT INTO line VALUES (5);");
        },
        |_| {},
    );
    let looked = mirror.follows().await.expect("a look");
    assert_eq!(looked, (true, false));
    mirror.assert_exact("line");
}

/// Whether something without a GTID was passed over cannot be looked for while no
/// second connection is to be had. The mirror goes on as releases without a place
/// do, and stands where it has come to. Nothing of that costs a copy later, or
/// raises a question. What comes after it is found again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn what_cannot_be_looked_for_is_passed_over() {
    let nameless = |id: u32| {
        format!(
            "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE; \
             INSERT INTO line VALUES ({id}); \
             SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = ON;"
        )
    };
    for purged in [false, true] {
        let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
        mirror.write(1..4);
        mirror.copy_everything_again().await;
        mirror.limit(1);
        mirror.source(&nameless(4));
        let place = || {
            let place = mirror.metadata().log_place(DATABASE_ID).expect("read");
            place.expect("a place")
        };
        let before = place();
        let mut went_on = 0;
        for id in 10..26 {
            mirror.source("FLUSH BINARY LOGS;");
            mirror.write(id..id + 1);
            // The source counts the stream before for a while.
            if let Ok(looked) = mirror.follows().await {
                assert_eq!(looked, (false, false), "{purged}");
                went_on += 1;
            }
        }
        assert!(went_on > 1, "{purged}: {went_on}");
        assert!(place().file > before.file, "{before:?} {:?}", place());
        assert!(!mirror.mirrored("line").contains(&"4".to_owned()));
        if purged {
            // It has come to the last file, or that would cost a copy.
            let mut ids = 100..110;
            while mirror.follows().await.is_err() {
                // The source counts the stream before until it sends something.
                let id = ids.next().expect("a look");
                mirror.write(id..id + 1);
            }
            let last = mirror.source("SHOW BINARY LOG STATUS;");
            let last = last.split('\t').next().expect("a file");
            mirror.source(&format!("PURGE BINARY LOGS TO '{last}';"));
        }
        mirror.limit(0);
        for id in 30..33 {
            mirror.source("FLUSH BINARY LOGS;");
            mirror.write(id..id + 1);
            let looked = mirror.follows().await.expect("a look");
            assert_eq!(looked, (false, false), "{purged}");
        }
        assert!(!mirror.mirrored("line").contains(&"4".to_owned()));
        mirror.source(&nameless(5));
        mirror.write(40..41);
        let looked = mirror.follows().await.expect("a look");
        assert_eq!(looked, (true, false), "{purged}");
        mirror.assert_exact("line");
    }
}

/// The log was started over within the second, and a balancer leads the question
/// for its end to another server, that has everything as well. What was written
/// before the place arrives with the first look all the same.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn what_is_before_the_offset_arrives_behind_a_balancer() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    let other = second_server(&mirror, "(1)");
    let executed = |of: &MysqlContainer| {
        of.query_batch("SELECT REPLACE(@@GLOBAL.gtid_executed, '\\n', '');")
            .expect("executed")
            .trim()
            .to_owned()
    };
    let start_over = |mirror: &Mirror| {
        let applied = executed(&mirror.mysql);
        mirror.source(&format!(
            "RESET BINARY LOGS AND GTIDS TO 7; SET GLOBAL gtid_purged = '{applied}';"
        ));
    };
    start_over(&mirror);
    mirror.copy_everything_again().await;
    mirror.write(1..3);
    mirror.cycle().await;
    start_over(&mirror);
    mirror.write(10..60);
    mirror.takes_the_file_for_its_own();
    let all = executed(&mirror.mysql);
    let missing = other
        .query_batch(&format!(
            "SELECT REPLACE(GTID_SUBTRACT('{all}', @@GLOBAL.gtid_executed), '\\n', '');"
        ))
        .expect("what it lacks");
    other
        .query_batch(&format!("SET GLOBAL gtid_purged = '+{}';", missing.trim()))
        .expect("it has them");
    let here = mirror.pool.clone();
    mirror.pool = balanced(&[&mirror.mysql, &other]);
    let (report, targets) = mirror.open();
    let result = Box::pin(run_cdc(
        &mirror.pool,
        &mirror.metadata_path,
        DATABASE_ID,
        &report,
        targets,
        CdcOptions {
            blocking: false,
            follow: Some(std::time::Duration::from_secs(1)),
            stream_stall: std::time::Duration::from_secs(4),
            ..CdcOptions::default()
        },
    ))
    .await
    .expect("a followed cycle");
    assert!(!result.recopied);
    // It holds the tables.
    drop(result);
    assert_eq!(mirror.mirrored("line").len(), 52);
    mirror.pool = here;
    assert_eq!(mirror.looks().await, (false, false));
    mirror.assert_exact("line");
    assert_eq!(mirror.mirrored("line").len(), 52);
}

impl Mirror {
    /// The source's log is started over, and told of the history before it.
    fn starts_its_log_over(&self) {
        let applied = self.source("SELECT REPLACE(@@GLOBAL.gtid_executed, '\\n', '');");
        self.source(&format!(
            "RESET BINARY LOGS AND GTIDS TO 7; SET GLOBAL gtid_purged = '{}';",
            applied.trim()
        ));
    }
}

/// A new replica is looked at before it has applied anything, and looks like a
/// server that has nothing to do with the source. It is not in `gtid_mode = ON`
/// yet, and what it writes so is in no log any more when it takes over.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_replica_that_has_applied_nothing_yet_is_owed_for() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..2);
    mirror.cycle().await;
    let new = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    let there = |sql: &str| new.query_batch(sql).expect("the new one");
    there(
        "SET sql_log_bin = 0; CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; \
         GRANT SELECT, RELOAD, LOCK TABLES, REPLICATION SLAVE, REPLICATION CLIENT \
           ON *.* TO 'pintail'@'%'; CREATE TABLE line (id INT PRIMARY KEY); \
         INSERT INTO line VALUES (1); \
         SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE;",
    );
    let here = mirror.pool.clone();
    mirror.pool = super::source_pool(Opts::from_url(&new.dsn()).expect("DSN"));
    assert_eq!(mirror.looks().await, (false, true), "nothing applied yet");
    mirror.pool = here;
    there("INSERT INTO line VALUES (20);");
    // What set it up is in both.
    let own = there("SELECT REPLACE(@@GLOBAL.gtid_executed, '\\n', '');");
    if !own.trim().is_empty() {
        mirror.source(&format!("SET GLOBAL gtid_purged = '+{}';", own.trim()));
    }
    mirror.copy_everything_again().await;
    mirror.cycle().await;
    // It catches up, and forgets the log it had.
    let applied = mirror.source(&format!(
        "SELECT REPLACE(GTID_SUBTRACT(@@GLOBAL.gtid_executed, '{}'), '\\n', '');",
        own.trim()
    ));
    there(&format!(
        "SET GLOBAL gtid_purged = '+{}'; \
         SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = ON;",
        applied.trim()
    ));
    let last = there("SHOW BINARY LOG STATUS;");
    let last = last.split('\t').next().expect("a file");
    there(&format!("PURGE BINARY LOGS TO '{last}';"));
    mirror.pool = super::source_pool(Opts::from_url(&new.dsn()).expect("DSN"));
    let looked = mirror.looks().await;
    assert_eq!(mirror.mirrored("line"), ["1", "20"], "{looked:?}");
    assert_eq!(mirror.looks().await, (false, false), "and no more");
}

/// A server that lacks transactions is waited for, and says at each look that
/// its mode is not `ON`. What it writes without a GTID then is owed for as well.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_server_that_is_behind_is_owed_for_its_mode_as_well() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("INSERT INTO line VALUES (1);");
    mirror.cycle().await;
    let other = second_server(&mirror, "(1)");
    mirror.cycle().await;
    // In both by one name, and in the other server later.
    let last = "SET gtid_next = 'bbbbbbbb-0000-4000-8000-00000000000b:1'; \
                INSERT INTO app.line VALUES (2); SET gtid_next = 'AUTOMATIC';";
    mirror.source(last);
    mirror.cycle().await;
    assert_eq!(mirror.mirrored("line"), ["1", "2"]);
    mirror.pool = super::source_pool(Opts::from_url(&other.dsn()).expect("DSN"));
    other
        .query_batch(
            "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE; \
             INSERT INTO line VALUES (20);",
        )
        .expect("without a name");
    assert_eq!(mirror.looks().await, (false, true), "it lacks one");
    other
        .query_batch(&format!(
            "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = ON; \
             FLUSH BINARY LOGS; {last}"
        ))
        .expect("the rest");
    let looked = mirror.looks().await;
    assert!(!looked.1);
    assert_eq!(mirror.mirrored("line"), ["1", "2", "20"], "{looked:?}");
}

/// One table is copied from a server that is without `gtid_mode = ON`. What it
/// writes then without a GTID is in that table, and is owed for in the others.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_copied_from_a_server_without_names_owes_for_the_others() {
    let mut mirror = Mirror::of(
        "CREATE TABLE line (id INT PRIMARY KEY); CREATE TABLE side (id INT PRIMARY KEY);",
    )
    .await;
    mirror.source("SET sql_log_bin = 0; INSERT INTO line VALUES (1); INSERT INTO side VALUES (1);");
    mirror.copy_everything_again().await;
    let other = second_server(&mirror, "(1)");
    other
        .query_batch(
            "SET sql_log_bin = 0; CREATE TABLE side (id INT PRIMARY KEY); \
             INSERT INTO side VALUES (1);",
        )
        .expect("the other table");
    mirror.cycle().await;
    mirror.pool = super::source_pool(Opts::from_url(&other.dsn()).expect("DSN"));
    other
        .query_batch(
            "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE; \
             INSERT INTO line VALUES (20); INSERT INTO side VALUES (20);",
        )
        .expect("without a name");
    let now = mirror.probe().await;
    mirror.recopy(&now, "side").await.expect("one table");
    other
        .query_batch(
            "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = ON; FLUSH BINARY LOGS;",
        )
        .expect("the mode");
    let looked = mirror.looks().await;
    assert!(!looked.1);
    assert_eq!(mirror.mirrored("line"), ["1", "20"], "{looked:?}");
    assert_eq!(mirror.mirrored("side"), ["1", "20"]);
}

/// One table is copied from another server than the mirror stands at, which is
/// without `gtid_mode = ON`. What that one alone has is in the table then, and
/// the place in the log of the first one says nothing of it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_from_a_server_without_names_ends_the_place_at_another() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    let other = second_server(&mirror, "(1)");
    mirror.source("SET sql_log_bin = 0; INSERT INTO line VALUES (1);");
    mirror.copy_everything_again().await;
    mirror.cycle().await;
    other
        .query_batch(
            "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE; \
             INSERT INTO line VALUES (20);",
        )
        .expect("without a name");
    let here = mirror.pool.clone();
    mirror.pool = super::source_pool(Opts::from_url(&other.dsn()).expect("DSN"));
    let now = mirror.probe().await;
    mirror.recopy(&now, "line").await.expect("one table");
    mirror.pool = here;
    let looked = mirror.looks().await;
    assert!(!looked.1);
    assert_eq!(mirror.mirrored("line"), ["1"], "{looked:?}");
    assert_eq!(mirror.looks().await, (false, false), "and no more");
}

/// Another server with `rows` that has executed what the source has.
fn second_server(mirror: &Mirror, rows: &str) -> MysqlContainer {
    let other = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    let executed = mirror.source("SELECT REPLACE(@@GLOBAL.gtid_executed, '\\n', '');");
    other
        .query_batch(&format!(
            "SET sql_log_bin = 0; CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; \
             GRANT SELECT, RELOAD, LOCK TABLES, REPLICATION SLAVE, REPLICATION CLIENT \
               ON *.* TO 'pintail'@'%'; CREATE TABLE line (id INT PRIMARY KEY); \
             INSERT INTO line VALUES {rows}; SET GLOBAL gtid_purged = '+{}';",
            executed.trim()
        ))
        .expect("the other server");
    // What set it up is in both, as in two that were made from one.
    let own = other
        .query_batch(&format!(
            "SELECT REPLACE(GTID_SUBTRACT(@@GLOBAL.gtid_executed, '{}'), '\\n', '');",
            executed.trim()
        ))
        .expect("its own");
    if !own.trim().is_empty() {
        mirror.source(&format!("SET GLOBAL gtid_purged = '+{}';", own.trim()));
    }
    other
}

/// A proxy asks the source, and has the stream from a clone of it that has its
/// number: the clone's log has a file of the same name, begun at another time, and
/// another row under the next GTID. The source's own log says that all is well.
/// The stream is not applied for that: it speaks for itself.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn no_other_connection_vouches_for_the_stream_of_a_clone() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY, v INT);").await;
    let clone = second_server(&mirror, "(1), (2)");
    mirror.source("INSERT INTO line VALUES (1, 0), (2, 0);");
    mirror.copy_everything_again().await;
    // The file is proven to say the same each time.
    for v in 1..4 {
        mirror.source(&format!("UPDATE line SET v = {v} WHERE id = 2;"));
        mirror.cycle().await;
    }
    let before = mirror.mirrored("line");
    let applied = mirror.source("SELECT REPLACE(@@GLOBAL.gtid_executed, '\n', '');");
    let name = mirror.source("SELECT @@server_uuid;");
    let number = mirror.source("SELECT @@GLOBAL.server_id;");
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    clone
        .query_batch(&format!(
            "SET sql_log_bin = 0; ALTER TABLE line ADD v INT; UPDATE line SET v = 0; \
             SET sql_log_bin = 1; SET GLOBAL server_id = {}; \
             RESET BINARY LOGS AND GTIDS TO {}; SET GLOBAL gtid_purged = '{}'; \
             SET gtid_next = '{}:{}'; UPDATE line SET v = 77 WHERE id = 1; \
             SET gtid_next = AUTOMATIC;",
            number.trim(),
            file_number(&mirror),
            applied.trim(),
            name.trim(),
            mirror.numbered() + 1,
        ))
        .expect("the clone goes on by itself");
    mirror.source("UPDATE line SET v = 11 WHERE id = 1;");
    let here = mirror.pool.clone();
    mirror.pool = mirror.crossed(&clone);
    let looked = mirror.follows().await.map_err(|error| error.to_string());
    println!("clone: {looked:?} {:?}", mirror.mirrored("line"));
    assert_eq!(mirror.mirrored("line"), before);
    assert_eq!(looked, Ok((false, true)));
    // The log of the source is the one that was read, and says so.
    mirror.pool = here;
    assert_eq!(mirror.follows().await.expect("a look"), (false, false));
    mirror.assert_exact("line");
}

/// The source takes most of the time that a stream may take to open, or nearly all
/// of it, and what is asked beside it takes the rest. The stream is read all the
/// same.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_look_takes_no_time_from_the_opening() {
    for (stall, begins_after) in [(5_000, 3_000), (10_000, 9_500)] {
        let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
        mirror.write(1..4);
        mirror.cycle().await;
        mirror.source("FLUSH BINARY LOGS;");
        mirror.write(4..6);
        mirror.pool = mirror.between(
            move |_| std::thread::sleep(std::time::Duration::from_millis(begins_after)),
            |_| std::thread::sleep(std::time::Duration::from_secs(12)),
        );
        let (report, targets) = mirror.open();
        let ended = Box::pin(run_cdc(
            &mirror.pool,
            &mirror.metadata_path,
            DATABASE_ID,
            &report,
            targets,
            CdcOptions {
                blocking: false,
                max_reconnect_attempts: 0,
                stream_stall: std::time::Duration::from_millis(stall),
                ..CdcOptions::default()
            },
        ))
        .await;
        let ended = ended.map(|ended| ended.recopied);
        println!("slow: {begins_after} {ended:?}");
        assert!(matches!(ended, Ok(false)), "{begins_after}: {ended:?}");
        mirror.assert_exact("line");
    }
}

/// A proxy leads the looks at the log to another server of the same number, and all
/// else to the source. That server does not have the file that the mirror stands
/// in, and the stream does.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_look_at_another_server_takes_no_file_from_the_stream() {
    const DUMP_BY_OFFSET: u8 = 0x12;
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    let other = second_server(&mirror, "(1)");
    mirror.write(1..4);
    mirror.copy_everything_again().await;
    mirror.write(4..6);
    mirror.cycle().await;
    let number = mirror.source("SELECT @@GLOBAL.server_id;");
    other
        .query_batch(&format!(
            "SET GLOBAL server_id = {}; RESET BINARY LOGS AND GTIDS TO 90;",
            number.trim()
        ))
        .expect("its log is another one");
    mirror.pool = mirror.crossed_at(&other, (DUMP_BY_OFFSET, false));
    // It is not told where the log ends, and looks for the place.
    for server in [&mirror.mysql, &other] {
        server
            .query_batch(
                "SET sql_log_bin = 0; REVOKE REPLICATION CLIENT, SUPER ON *.* FROM 'plain'@'%';",
            )
            .expect("fewer rights");
    }
    for id in 10..12 {
        mirror.write(id..id + 1);
        let looked = mirror.follows().await.map_err(|error| error.to_string());
        println!("elsewhere: {looked:?}");
        assert_eq!(looked, Ok((false, false)));
        mirror.assert_exact("line");
    }
}

/// One look is missed on a source on which nothing is written, and the file that
/// the mirror stands in is purged before the next one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_purge_after_a_missed_look_costs_no_copy() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    mirror.cycle().await;
    let here = mirror.pool.clone();
    mirror.source("FLUSH BINARY LOGS;");
    mirror.pool = mirror.between(
        |_| {},
        |run| run("SET sql_log_bin = 0; ALTER USER 'pintail'@'%' ACCOUNT LOCK;"),
    );
    assert_eq!(mirror.follows().await.expect("a look"), (false, false));
    mirror.source("SET sql_log_bin = 0; ALTER USER 'pintail'@'%' ACCOUNT UNLOCK;");
    mirror.pool = here;
    let last = mirror.source("SHOW BINARY LOG STATUS;");
    let last = last.split('\t').next().expect("a file");
    mirror.source(&format!("PURGE BINARY LOGS TO '{last}';"));
    let looked = mirror.follows().await.expect("a look");
    println!("purged: {looked:?}");
    assert_eq!(looked, (false, false));
    mirror.write(4..6);
    assert_eq!(mirror.follows().await.expect("a look"), (false, false));
    mirror.assert_exact("line");
}

/// The source has no connection left but those that the pool has open already. A
/// copy needs no other.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_copy_needs_no_connection_beside_its_pool() {
    let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    let report = mirror.probe().await;
    mirror.store_probe(&report);
    mirror
        .metadata()
        .begin_resnapshot(DATABASE_ID, None, NOW)
        .expect("begin the copy");
    let mut open = Vec::new();
    for _ in 0..6 {
        open.push(mirror.pool.get_conn().await.expect("a connection"));
    }
    drop(open);
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let connected = "SELECT COUNT(*) FROM performance_schema.threads \
                     WHERE PROCESSLIST_USER = 'pintail';";
    let connected = mirror.source(connected);
    mirror.source(&format!(
        "SET GLOBAL max_connections = {};",
        connected.trim()
    ));
    let options = SnapshotOptions::default();
    let copied = mirror.copy_on(&report, &["line"], options, |_| {}).await;
    // Without the tables, which would stay open with it.
    let copied = copied.map(|_| "copied");
    println!("full: {copied:?}");
    mirror.source("SET GLOBAL max_connections = 151;");
    assert!(copied.is_ok(), "{:?}", copied.err());
    mirror.assert_exact("line");
}

/// A managed server begins a new log file every few minutes, and purges the last one
/// as soon as nobody reads it, which is so between two cycles. That is an ordinary
/// source, whether or not anything is written meanwhile: it costs no copy.
async fn goes_with_a_log_that_is_purged_at_once(image: &str) {
    const ROUNDS: u32 = 200;
    let arguments = [
        "--server-id=57",
        "--log-bin=mysql-bin",
        "--binlog-format=ROW",
        "--gtid-mode=ON",
        "--enforce-gtid-consistency=ON",
        "--default-time-zone=+00:00",
    ];
    for writes in [false, true] {
        let source = MysqlContainer::start_variant("managed", image, "mysql", &arguments)
            .unwrap_or_else(|error| panic!("{error}"));
        let mirror = Mirror::on(source, "CREATE TABLE line (id INT PRIMARY KEY);").await;
        mirror.write(1..4);
        mirror.cycle().await;
        let (mut copied, mut asked) = (0, 0);
        for round in 0..ROUNDS {
            mirror.source("FLUSH BINARY LOGS; PURGE BINARY LOGS BEFORE NOW() + INTERVAL 1 DAY;");
            // After the purge: what is not read yet is not purged.
            if writes {
                mirror.write(10 + round..11 + round);
            }
            let result = mirror.try_cycle_with(true).await.expect("a cycle");
            copied += u32::from(result.recopied);
            asked += u32::from(result.stream.waits_for_source);
        }
        println!("managed: {image} writes {writes}: {copied} copied, {asked} asked");
        assert_eq!((copied, asked), (0, 0), "{image} {writes}");
        mirror.assert_exact("line");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:5.7 image"]
async fn a_log_that_is_purged_at_once_costs_no_copy_on_5_7() {
    goes_with_a_log_that_is_purged_at_once("mysql:5.7").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.0 image"]
async fn a_log_that_is_purged_at_once_costs_no_copy_on_8_0() {
    goes_with_a_log_that_is_purged_at_once("mysql:8.0").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_log_that_is_purged_at_once_costs_no_copy_on_8_4() {
    goes_with_a_log_that_is_purged_at_once("mysql:8.4").await;
}

/// The source was seen while not every transaction had a GTID, which is owed for,
/// and purges each file before the next cycle. That costs one copy, and no more.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_debt_is_settled_once_where_the_log_is_purged_at_once() {
    let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    mirror.cycle().await;
    mirror.source("SET GLOBAL gtid_mode = ON_PERMISSIVE;");
    let waits = mirror.try_cycle_with(true).await.expect("a cycle");
    assert!(waits.stream.waits_for_source && !waits.recopied);
    drop(waits);
    mirror.source("SET GLOBAL gtid_mode = ON;");
    let (mut copied, mut asked) = (Vec::new(), 0);
    for round in 0..50 {
        mirror.source("FLUSH BINARY LOGS; PURGE BINARY LOGS BEFORE NOW() + INTERVAL 1 DAY;");
        if round % 2 == 1 {
            mirror.write(10 + round..11 + round);
        }
        let result = mirror.try_cycle_with(true).await.expect("a cycle");
        if result.recopied {
            copied.push(round);
        }
        asked += u32::from(result.stream.waits_for_source);
    }
    println!("owed: copied in {copied:?}, {asked} asked");
    assert_eq!((copied, asked), (vec![0], 0));
    mirror.assert_exact("line");
}

/// By file and offset the place is the position itself. A file that is purged with
/// the position in it is lost there, as in earlier releases, and one that was read to
/// its end and is followed by another is not.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mariadb:11 image"]
async fn a_log_that_is_purged_at_once_on_mariadb() {
    let source = source_by_offset("mariadb:11");
    let mirror = Mirror::on(source, "CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    mirror.cycle().await;
    let mut said = Vec::new();
    for round in 0..20 {
        mirror.source("FLUSH BINARY LOGS;");
        if round % 2 == 1 {
            mirror.cycle().await;
        }
        mirror.source("PURGE BINARY LOGS BEFORE NOW() + INTERVAL 1 DAY;");
        mirror.write(10 + round..11 + round);
        let result = mirror.try_cycle_with(true).await.expect("a cycle");
        said.push((result.recopied, result.stream.waits_for_source));
        drop(result);
        mirror.assert_exact("line");
    }
    println!("mariadb: {said:?}");
}

/// Pintail is killed after a stream has gone on in a new log file, and before the
/// last transactions of the file before were stored. The next stream begins some
/// files back, in one that is known. An account with one connection goes on.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_stream_that_begins_some_files_back_asks_nothing() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    // Opened twice, a file is certain.
    mirror.cycle().await;
    mirror.cycle().await;
    mirror.write(4..6);
    mirror.source("FLUSH BINARY LOGS;");
    mirror.cycle_dying_before_its_checkpoint().await;
    mirror.limit(1);
    let mut looked = Vec::new();
    for _ in 0..4 {
        let said = mirror.follows().await;
        looked.push(said.map_err(|error| error.to_string()));
        // The source counts the stream before for a moment.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    assert!(looked.contains(&Ok((false, false))), "{looked:?}");
    mirror.assert_exact("line");
}

/// What a server counts as purged was put there by hand, as by the restore of a dump,
/// and it purges each file before the next cycle.
async fn goes_on_where_a_dump_was_restored(image: &str) {
    let arguments = [
        "--server-id=58",
        "--log-bin=mysql-bin",
        "--binlog-format=ROW",
        "--gtid-mode=ON",
        "--enforce-gtid-consistency=ON",
        "--default-time-zone=+00:00",
    ];
    let source = MysqlContainer::start_variant("restored", image, "mysql", &arguments)
        .unwrap_or_else(|error| panic!("{error}"));
    let mirror = Mirror::on(source, "CREATE TABLE line (id INT PRIMARY KEY);").await;
    let reset = if image == "mysql:8.4" {
        "RESET BINARY LOGS AND GTIDS;"
    } else {
        "RESET MASTER;"
    };
    mirror.source(&format!(
        "{reset} SET GLOBAL gtid_purged = 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-5000';"
    ));
    mirror.copy_everything_again().await;
    let mut said = Vec::new();
    for round in 0..20 {
        mirror.source("FLUSH BINARY LOGS; PURGE BINARY LOGS BEFORE NOW() + INTERVAL 1 DAY;");
        if round % 2 == 1 {
            mirror.write(10 + round..11 + round);
        }
        let result = mirror.try_cycle_with(true).await.expect("a cycle");
        said.push((result.recopied, result.stream.waits_for_source));
    }
    assert!(said.iter().all(|said| *said == (false, false)), "{said:?}");
    mirror.assert_exact("line");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:5.7 image"]
async fn a_restored_source_that_purges_at_once_is_read_on_5_7() {
    goes_on_where_a_dump_was_restored("mysql:5.7").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.0 image"]
async fn a_restored_source_that_purges_at_once_is_read_on_8_0() {
    goes_on_where_a_dump_was_restored("mysql:8.0").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_restored_source_that_purges_at_once_is_read_on_8_4() {
    goes_on_where_a_dump_was_restored("mysql:8.4").await;
}

/// All of a log file was read. It is there no more, by a hand that did not tell the
/// server, or the log goes on under another name after a restart. Nothing is missing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_file_that_was_read_to_its_end_costs_nothing_whatever_becomes_of_it() {
    let mut said = Vec::new();
    for case in ["unreadable", "removed", "another base name"] {
        let schema = "CREATE TABLE line (id INT PRIMARY KEY);";
        let mut mirror = Mirror::on(restartable_source(), schema).await;
        mirror.write(1..4);
        mirror.cycle().await;
        mirror.cycle().await;
        let file = mirror.checkpoint().binlog_file.expect("a file");
        if case == "another base name" {
            restart_with_other_logs(&mut mirror);
        } else {
            mirror.source("FLUSH BINARY LOGS;");
            let path = format!("/var/lib/mysql/{file}");
            let how = if case == "removed" {
                vec!["rm", &path]
            } else {
                vec!["chmod", "000", &path]
            };
            let done = std::process::Command::new("docker")
                .args(["exec", "--user", "root", &mirror.mysql.name])
                .args(how)
                .status()
                .expect("docker");
            assert!(done.success());
        }
        for id in 4..7 {
            let result = mirror.try_cycle_with(true).await.expect(case);
            said.push((case, result.recopied, result.stream.waits_for_source));
            drop(result);
            mirror.assert_exact("line");
            mirror.write(id..id + 1);
        }
    }
    let costs = said.iter().any(|(_, copied, asked)| *copied || *asked);
    assert!(!costs, "{said:?}");
}

/// The number of a server is changed while it runs, as an operator may do. Its
/// data and its history are the same.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_server_that_changes_its_number_is_the_same() {
    let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("INSERT INTO line VALUES (1);");
    mirror.cycle().await;
    let mut said = Vec::new();
    for (round, change) in [
        "SET GLOBAL server_id = 4711;",
        "",
        "FLUSH BINARY LOGS;",
        "SET GLOBAL server_id = 4712; FLUSH BINARY LOGS;",
        "",
        "SET GLOBAL server_id = 4713; FLUSH BINARY LOGS; PURGE BINARY LOGS BEFORE NOW() + INTERVAL 1 DAY;",
        "",
    ]
    .into_iter()
    .enumerate()
    {
        for write in [String::new(), format!("INSERT INTO line VALUES ({});", 10 + round)] {
            let change = if write.is_empty() { change } else { "" };
            mirror.source(&format!("{change} {write} SELECT 1;"));
            let result = mirror.try_cycle_with(true).await.map(|result| {
                (result.recopied, result.stream.waits_for_source)
            });
            said.push((round, result.map_err(|error| error.to_string())));
        }
        mirror.assert_exact("line");
    }
    assert!(
        said.iter().all(|(_, said)| *said == Ok((false, false))),
        "{said:?}"
    );
}

/// A source was reset, and its log has a transaction without a GTID behind the place
/// of the mirror, or it was seen in a mode in which it writes such. Either costs a copy
/// of an ordinary source. Of this one nothing is copied: somebody is asked, by what
/// the stream says of its own file.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_reset_source_is_asked_about_whatever_is_found_in_its_log() {
    let down = "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = OFF_PERMISSIVE;";
    let up = "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET GLOBAL gtid_mode = ON;";
    for seen in [false, true] {
        let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
        mirror.write(1..4);
        mirror.cycle().await;
        mirror.source("FLUSH BINARY LOGS;");
        mirror.write(4..6);
        mirror.cycle().await;
        mirror.cycle().await;
        let (stands, last) = (file_number(&mirror), mirror.numbered());
        let before = mirror.mirrored("line");
        if seen {
            mirror.source(down);
            assert_eq!(mirror.looks().await, (false, true), "the mode");
            mirror.source(up);
        }
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        // The first file has nothing that is missing here, and what is without a GTID
        // is behind it.
        mirror.source(&format!("RESET BINARY LOGS AND GTIDS TO {stands};"));
        mirror.write(1000..1000 + last);
        mirror.source(&format!("{down} INSERT INTO line VALUES (20); {up}"));
        mirror.write(2000..2003);
        for look in 0..2 {
            assert_eq!(mirror.looks().await, (false, true), "seen {seen}: {look}");
            assert_eq!(mirror.mirrored("line"), before);
        }
        mirror.answered().await;
        assert_eq!(mirror.looks().await, (false, false), "answered");
        mirror.assert_exact("line");
    }
}

/// A proxy that does not tell a server that a client is gone, and reads no more of what
/// that sends.
fn behind_a_proxy_that_holds_on(port: u16) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let here = listener.local_addr().expect("an address").port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for client in listener.incoming() {
            let (Ok(client), Ok(server)) =
                (client, std::net::TcpStream::connect(("127.0.0.1", port)))
            else {
                return;
            };
            held.push(server.try_clone().expect("the same"));
            let ways = [
                (client.try_clone(), server.try_clone()),
                (Ok(server), Ok(client)),
            ];
            for (from, to) in ways {
                let (mut from, mut to) = (from.expect("the same"), to.expect("the same"));
                std::thread::spawn(move || {
                    let _ended = std::io::copy(&mut from, &mut to);
                });
            }
        }
    });
    here
}

/// The log goes on for forty megabytes after what a look asks for, and a proxy is
/// between. Nobody reads that: a server that went on sending it would keep the file
/// from being purged.
async fn has_no_reader_after(mirror: &mut Mirror, looked: Option<(bool, bool)>, case: &str) {
    mirror.source("CREATE DATABASE beside; CREATE TABLE beside.wide (v LONGBLOB);");
    for _ in 0..40 {
        mirror.source("INSERT INTO beside.wide VALUES (REPEAT('x', 1000000));");
    }
    let port = behind_a_proxy_that_holds_on(mirror.mysql.port);
    let direct = mirror.mysql.dsn();
    let dsn = direct.replace(&format!(":{}/", mirror.mysql.port), &format!(":{port}/"));
    assert_ne!(dsn, direct);
    mirror.pool = super::source_pool(Opts::from_url(&dsn).expect("DSN"));
    if let Some(looked) = looked {
        assert_eq!(mirror.looks().await, looked, "{case}");
    } else {
        let path = &mirror.metadata_path;
        let admitted =
            pintail_cdc::admit(&mirror.pool, path, DATABASE_ID, "app", None, (1, true)).await;
        assert!(matches!(admitted, Ok(pintail_cdc::Admission::Passes(_))));
    }
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let readers = mirror.source(
        "SELECT id, command, state FROM information_schema.processlist \
         WHERE command LIKE 'Binlog%';",
    );
    assert_eq!(readers.trim(), "", "{case}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_look_leaves_no_reader_at_the_source() {
    for before_a_copy in [true, false] {
        let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
        mirror.write(1..4);
        mirror.cycle().await;
        mirror.cycle().await;
        if !before_a_copy {
            mirror.source("FLUSH BINARY LOGS;");
        }
        let looked = (!before_a_copy).then_some((false, false));
        has_no_reader_after(&mut mirror, looked, "8.4").await;
    }
}

/// While somebody is asked, the file that was read is looked at where that ended. The
/// new log has an event there as well, and much after it.
async fn an_open_question_leaves_no_reader(image: &str) {
    let source = source_by_offset(image);
    let mut mirror = Mirror::on(source, "CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.source("RESET MASTER;");
    mirror.copy_everything_again().await;
    for id in 1..4 {
        mirror.write(id..id + 1);
        mirror.cycle().await;
    }
    // Its files are told apart by the second in which they began.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    mirror.source("RESET MASTER;");
    for id in 4..9 {
        mirror.write(id..id + 1);
    }
    assert_eq!(mirror.looks().await, (false, true), "{image}");
    has_no_reader_after(&mut mirror, Some((false, true)), image).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:5.7 image"]
async fn an_open_question_leaves_no_reader_on_5_7() {
    an_open_question_leaves_no_reader("mysql:5.7").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.0 image"]
async fn an_open_question_leaves_no_reader_on_8_0() {
    an_open_question_leaves_no_reader("mysql:8.0").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mariadb:11 image"]
async fn an_open_question_leaves_no_reader_on_mariadb() {
    an_open_question_leaves_no_reader("mariadb:11").await;
}

/// The same, more files back than are kept, and the account may not ask for the files
/// of the log. The last one that was read is there.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_stream_that_begins_before_all_known_files_asks_nothing() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    mirror.cycle().await;
    mirror.cycle().await;
    for id in 4..10 {
        mirror.write(id..id + 1);
        mirror.source("FLUSH BINARY LOGS;");
    }
    mirror.cycle_dying_before_its_checkpoint().await;
    mirror.revoke("REPLICATION CLIENT");
    assert_eq!(mirror.looks().await, (false, false));
    mirror.assert_exact("line");
}

/// What a mirror does at its source, by way of a relay: how many streams it has open
/// that wait for more, and the most it had when a copy read `line`.
#[derive(Default)]
struct Streams {
    open: usize,
    while_copying: Option<usize>,
}

fn counts_streams(port: u16) -> (u16, std::sync::Arc<std::sync::Mutex<Streams>>) {
    use std::io::{Read as _, Write as _};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let here = listener.local_addr().expect("an address").port();
    let streams = std::sync::Arc::<std::sync::Mutex<Streams>>::default();
    let counted = std::sync::Arc::clone(&streams);
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let mut client = client.expect("a client");
            let mut server = std::net::TcpStream::connect(("127.0.0.1", port)).expect("a server");
            let (mut back, mut there) = (
                server.try_clone().expect("the same"),
                client.try_clone().expect("the same"),
            );
            std::thread::spawn(move || {
                let _ended = std::io::copy(&mut back, &mut there);
                let _closed = there.shutdown(std::net::Shutdown::Both);
            });
            let counted = std::sync::Arc::clone(&counted);
            std::thread::spawn(move || {
                let (mut buffer, mut is_stream) = (vec![0; 65536], false);
                while let Ok(read @ 1..) = client.read(&mut buffer) {
                    let sent = &buffer[..read];
                    let mut counted = counted.lock().expect("no panic");
                    // The command by the names of transactions, without the flag that
                    // ends it with the log.
                    if !is_stream && sent.get(3..5) == Some(&[0, 0x1e]) && sent[5] & 1 == 0 {
                        is_stream = true;
                        counted.open += 1;
                    }
                    let text = String::from_utf8_lossy(sent);
                    if text.contains("SELECT") && text.contains("`line`") {
                        counted.while_copying = counted.while_copying.max(Some(counted.open));
                    }
                    drop(counted);
                    if server.write_all(sent).is_err() {
                        break;
                    }
                }
                if is_stream {
                    counted.lock().expect("no panic").open -= 1;
                }
                let _closed = server.shutdown(std::net::Shutdown::Both);
            });
        }
    });
    (here, streams)
}

/// A look finds a transaction without a GTID, and everything is copied. The stream it
/// was beside is not kept open meanwhile.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn no_stream_is_open_while_everything_is_copied() {
    let mut mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    mirror.cycle().await;
    mirror.cycle().await;
    mirror.source(
        "SET GLOBAL gtid_mode = ON_PERMISSIVE; SET gtid_next = 'ANONYMOUS'; \
         INSERT INTO line VALUES (900); SET gtid_next = 'AUTOMATIC'; \
         SET GLOBAL gtid_mode = ON; FLUSH BINARY LOGS;",
    );
    let (port, streams) = counts_streams(mirror.mysql.port);
    let direct = mirror.mysql.dsn();
    let dsn = direct.replace(&format!(":{}/", mirror.mysql.port), &format!(":{port}/"));
    mirror.pool = super::source_pool(Opts::from_url(&dsn).expect("DSN"));
    assert_eq!(mirror.follows().await.expect("a cycle"), (true, false));
    mirror.assert_exact("line");
    assert_eq!(streams.lock().expect("no panic").while_copying, Some(0));
}

/// The source refuses to open a file that it does not have. Nothing is sent, and there
/// is nothing to be ended.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_look_that_is_refused_ends_nothing() {
    let mirror = Mirror::of("CREATE TABLE line (id INT PRIMARY KEY);").await;
    mirror.write(1..4);
    mirror.cycle().await;
    mirror.cycle().await;
    let stands = file_number(&mirror) + 1;
    mirror.source(&format!(
        "FLUSH BINARY LOGS; PURGE BINARY LOGS TO 'mysql-bin.{stands:06}'; \
         SET GLOBAL log_output = 'TABLE'; SET GLOBAL general_log = ON;"
    ));
    let path = &mirror.metadata_path;
    let admitted =
        pintail_cdc::admit(&mirror.pool, path, DATABASE_ID, "app", None, (1, true)).await;
    assert!(matches!(admitted, Ok(pintail_cdc::Admission::Passes(_))));
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let count = |of: &str| {
        mirror
            .source(&format!(
                "SELECT COUNT(*) FROM mysql.general_log WHERE user_host LIKE 'pintail%' AND {of};"
            ))
            .trim()
            .to_owned()
    };
    assert_eq!(count("command_type LIKE 'Binlog Dump%'"), "1", "the look");
    assert_eq!(
        count("argument LIKE '%PROCESSLIST%'"),
        "0",
        "what would end it"
    );
}

/// The source begins a new file between two streams, and the account may have a few
/// connections. The look at the file before has none of them where it could take the
/// place of what the stream needs. A proxy that keeps the other side open is between, so
/// that the source counts each for as long as it can.
///
/// A known fault, as in release 0.1.9, and not what is wanted: with two connections and a
/// failure on record nothing is read any more, as the end of the log is asked for on the
/// one that the stream needs.
#[tokio::test]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn an_account_with_few_connections_goes_on_at_a_new_file() {
    let mut said = Vec::new();
    for (limit, on_record) in [(2, false), (2, true), (3, true), (15, true), (16, true)] {
        let mut mirror = Mirror::of(
            "CREATE DATABASE beside; CREATE TABLE beside.wide (v LONGBLOB); \
             CREATE TABLE line (id INT PRIMARY KEY);",
        )
        .await;
        mirror.write(1..4);
        mirror.cycle().await;
        mirror.cycle().await;
        mirror.source("SET GLOBAL log_output = 'TABLE'; SET GLOBAL general_log = ON;");
        mirror.limit(limit);
        let port = behind_a_proxy_that_holds_on(mirror.mysql.port);
        let direct = mirror.mysql.dsn();
        let dsn = direct.replace(&format!(":{}/", mirror.mysql.port), &format!(":{port}/"));
        mirror.source("FLUSH BINARY LOGS;");
        for _ in 0..20 {
            mirror.source("INSERT INTO beside.wide VALUES (REPEAT('x', 1000000));");
        }
        mirror.write(4..6);
        if on_record {
            let metadata = mirror.metadata();
            let failed = metadata.fail_database_job(DATABASE_ID, "a failure", NOW);
            failed.expect("recorded");
        }
        mirror.pool = super::source_pool(Opts::from_url(&dsn).expect("DSN"));
        let looked = mirror.follows().await.ok();
        let by_name = mirror.source(
            "SELECT COUNT(*) FROM mysql.general_log \
             WHERE user_host LIKE 'pintail%' AND command_type = 'Binlog Dump GTID';",
        );
        // The stream is one of them.
        let looks = by_name.trim().parse::<u32>().expect("a number") - 1;
        said.push((limit, on_record, (looked, looks)));
    }
    let goes_on = |looks| (Some((false, false)), looks);
    let expected = [
        (2, false, goes_on(0)),
        (2, true, (None, 0)),
        (3, true, goes_on(0)),
        (15, true, goes_on(0)),
        (16, true, goes_on(1)),
    ];
    assert_eq!(said, expected);
}

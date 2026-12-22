use std::{fmt::Write as _, path::Path, process::Command};

use axum::{
    body::Body,
    extract::State,
    http::{StatusCode, header},
    response::Response,
};
use chrono::{DateTime, Utc};

use crate::ApiState;

pub(crate) async fn metrics(State(state): State<ApiState>) -> Response {
    match render(&state) {
        Ok(body) => Response::builder()
            .status(StatusCode::OK)
            .header(
                header::CONTENT_TYPE,
                "text/plain; version=0.0.4; charset=utf-8",
            )
            .body(Body::from(body))
            .expect("metrics response is valid"),
        Err(error) => Response::builder()
            .status(StatusCode::SERVICE_UNAVAILABLE)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Body::from(format!("metrics unavailable: {error}\n")))
            .expect("metrics error response is valid"),
    }
}

#[allow(clippy::too_many_lines)]
fn render(state: &ApiState) -> anyhow::Result<String> {
    let runtime = state.runtime_metrics();
    let spill = pintail_exec::spill::metrics();
    let metadata = state
        .metadata()
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let databases = metadata.databases()?;
    let mut output = String::with_capacity(8 * 1024);
    counter(
        &mut output,
        "pintail_queries_total",
        "Read-only queries completed.",
        runtime.queries,
    );
    counter(
        &mut output,
        "pintail_query_rows_total",
        "Rows returned by read-only queries.",
        runtime.query_rows,
    );
    counter(
        &mut output,
        "pintail_query_duration_milliseconds_total",
        "Cumulative read-only query latency.",
        runtime.query_duration_ms,
    );
    counter(
        &mut output,
        "pintail_query_spill_bytes_total",
        "Bytes written to query spill files.",
        spill.written_bytes,
    );
    counter(
        &mut output,
        "pintail_query_spill_files_total",
        "Query spill files created.",
        spill.files,
    );
    counter(
        &mut output,
        "pintail_query_spill_quota_failures_total",
        "Spill writes rejected by query or process disk quotas.",
        spill.quota_failures,
    );
    gauge(
        &mut output,
        "pintail_query_spill_active_bytes",
        "Bytes retained by live query spill files.",
        spill.active_bytes,
    );
    counter(
        &mut output,
        "pintail_replication_cycles_total",
        "Finite supervised replication cycles attempted.",
        runtime.replication_cycles,
    );
    counter(
        &mut output,
        "pintail_replication_errors_total",
        "Supervised replication cycles that failed.",
        runtime.replication_errors,
    );
    counter(
        &mut output,
        "pintail_ingested_rows_total",
        "Rows and tombstones applied by supervised replication cycles.",
        runtime.ingested_rows,
    );
    gauge(
        &mut output,
        "pintail_startup_milliseconds",
        "Time from process start until the API accepted connections: manifest          load, WAL replay and control-plane open. This is how long analytics          is unavailable across a restart.",
        crate::startup_milliseconds(),
    );
    gauge(
        &mut output,
        "pintail_process_resident_memory_bytes",
        "Resident memory reported by the host process table.",
        process_resident_bytes(),
    );
    // The wire bounds: what a client can hold open without running a
    // query. Refusals are counters because a pool that keeps hitting the
    // ceiling is the thing to alert on; the active gauge against its limit
    // is what says how close a quiet server is to that.
    let wire = pintail_wire::wire_metrics();
    gauge(
        &mut output,
        "pintail_wire_connections_active",
        "MySQL wire connections currently holding a slot, authenticated or not.",
        wire.connections_active,
    );
    gauge(
        &mut output,
        "pintail_wire_connections_limit",
        "Configured wire connection ceiling; zero when unbounded.",
        wire.connections_limit,
    );
    counter(
        &mut output,
        "pintail_wire_connections_refused_total",
        "Wire connections refused at the connection ceiling (MySQL error 1040).",
        wire.connections_refused,
    );
    counter(
        &mut output,
        "pintail_wire_prepared_statements_refused_total",
        "PREPAREs refused at a session's prepared-statement ceiling (MySQL error 1461).",
        wire.prepared_statements_refused,
    );
    // The settled aggregate memo answers a repeat with no work, which a
    // client cannot tell from an execution; these say which one it got.
    let memo = pintail_exec::settled_memo_stats();
    counter(
        &mut output,
        "pintail_settled_memo_hits_total",
        "Aggregates answered from the settled result memo without reading rows.",
        memo.hits,
    );
    counter(
        &mut output,
        "pintail_settled_memo_misses_total",
        "Memo-eligible aggregates over a settled snapshot that found no entry and executed.",
        memo.misses,
    );
    counter(
        &mut output,
        "pintail_settled_memo_stores_total",
        "Settled result memo entries written after an execution.",
        memo.stores,
    );
    counter(
        &mut output,
        "pintail_settled_memo_delta_merges_total",
        "Answers built from a memo entry plus insert-only memtable rows.",
        memo.delta_merges,
    );

    output.push_str(
        "# HELP pintail_database_state Database state as a one-hot labeled gauge.\n\
         # TYPE pintail_database_state gauge\n\
         # HELP pintail_replication_lag_seconds Seconds since the database state last advanced.\n\
         # TYPE pintail_replication_lag_seconds gauge\n\
         # HELP pintail_replication_caught_up Whether the last cycle reached the end of the source's log with every table complete and no repair queued.\n\
         # TYPE pintail_replication_caught_up gauge\n\
         # HELP pintail_replication_incomplete_tables Tables quarantined, awaiting a copy, being copied, missing from the catalog, or paused past a write.\n\
         # TYPE pintail_replication_incomplete_tables gauge\n\
         # HELP pintail_replication_pending_repair_tables Tables whose rows a foreign key changed at the source, waiting for their repair pass.\n\
         # TYPE pintail_replication_pending_repair_tables gauge\n\
         # HELP pintail_replication_unverified_tables Tables the last polling pass could not prove current before a reconciliation.\n\
         # TYPE pintail_replication_unverified_tables gauge\n\
         # HELP pintail_replication_source_outage_seconds How long the source has been unreachable; zero while it answers.\n\
         # TYPE pintail_replication_source_outage_seconds gauge\n\
         # HELP pintail_replication_checkpoint_age_seconds Seconds since the durable checkpoint last advanced.\n\
         # TYPE pintail_replication_checkpoint_age_seconds gauge\n\
         # HELP pintail_replication_apply_lag_seconds Greatest age of a source change when the last cycle applied it; absent when it applied none.\n\
         # TYPE pintail_replication_apply_lag_seconds gauge\n\
         # HELP pintail_replication_backlog_transactions Source transactions not applied when the last cycle ended; absent when not known.\n\
         # TYPE pintail_replication_backlog_transactions gauge\n\
         # HELP pintail_table_rows Durable mirrored row counter.\n\
         # TYPE pintail_table_rows gauge\n\
         # HELP pintail_table_keyless Whether a table lacks a stable source key.\n\
         # TYPE pintail_table_keyless gauge\n\
         # HELP pintail_table_needs_resync Whether a table is quarantined pending resnapshot.\n\
         # TYPE pintail_table_needs_resync gauge\n\
         # HELP pintail_dead_letters Dead-letter records awaiting operator action.\n\
         # TYPE pintail_dead_letters gauge\n\
         # HELP pintail_backup_runs Backup runs by terminal or active status.\n\
         # TYPE pintail_backup_runs gauge\n\
         # HELP pintail_restored_data_age_seconds Age of the restored backup manifest in seconds.\n\
         # TYPE pintail_restored_data_age_seconds gauge\n\
         # HELP pintail_catalog_missing_tables Included source tables absent from the catalog.\n\
         # TYPE pintail_catalog_missing_tables gauge\n",
    );
    let now = Utc::now();
    for database in &databases {
        let database_id = label(&database.id);
        if let Some(age) = crate::backup::restored_data_age(
            database.restored_backup_created_at.as_deref(),
            &database.state,
            now,
        ) {
            let _ = writeln!(
                output,
                "pintail_restored_data_age_seconds{{database=\"{database_id}\"}} {age}"
            );
        }
        let database_state = label(&database.state);
        let _ = writeln!(
            output,
            "pintail_database_state{{database=\"{database_id}\",state=\"{database_state}\"}} 1"
        );
        let lag = DateTime::parse_from_rfc3339(&database.updated_at)
            .ok()
            .and_then(|updated| {
                now.signed_duration_since(updated.with_timezone(&Utc))
                    .num_seconds()
                    .try_into()
                    .ok()
            })
            .unwrap_or(0_u64);
        let _ = writeln!(
            output,
            "pintail_replication_lag_seconds{{database=\"{database_id}\"}} {lag}"
        );
        write_replication(&mut output, &metadata, database, &database_id)?;
        for table in metadata.tables(&database.id)? {
            let table_name = label(&table.name);
            let _ = writeln!(
                output,
                "pintail_table_rows{{database=\"{database_id}\",table=\"{table_name}\"}} {}",
                table.rows_synced
            );
            let keyless = table
                .primary_key_json
                .as_deref()
                .is_none_or(|columns| columns == "[]");
            let _ = writeln!(
                output,
                "pintail_table_keyless{{database=\"{database_id}\",table=\"{table_name}\"}} {}",
                u8::from(keyless)
            );
            let _ = writeln!(
                output,
                "pintail_table_needs_resync{{database=\"{database_id}\",table=\"{table_name}\"}} {}",
                u8::from(table.state == "needs_resync")
            );
            let _ = writeln!(
                output,
                "pintail_table_paused{{database=\"{database_id}\",table=\"{table_name}\"}} {}",
                u8::from(table.paused.is_some())
            );
        }
        if database.kind != "local" {
            let missing = crate::upstream::stored_drift(&metadata, database)?.len();
            let _ = writeln!(
                output,
                "pintail_catalog_missing_tables{{database=\"{database_id}\"}} {missing}"
            );
        }
        // Counted in SQL: a scrape read up to a million records of each
        // kind into memory only to take their number.
        let dlq = metadata.dlq_count(&database.id)?;
        let _ = writeln!(
            output,
            "pintail_dead_letters{{database=\"{database_id}\"}} {dlq}"
        );
        for status in ["running", "completed", "error"] {
            let count = metadata.backup_count(&database.id, status)?;
            let _ = writeln!(
                output,
                "pintail_backup_runs{{database=\"{database_id}\",status=\"{status}\"}} {count}"
            );
        }
    }

    let storage = storage_observation(
        state
            .data_dir()
            .map_err(|error| anyhow::anyhow!(error.to_string()))?,
    );
    gauge(
        &mut output,
        "pintail_storage_bytes",
        "Bytes occupied by replica storage files.",
        storage.bytes,
    );
    gauge(
        &mut output,
        "pintail_storage_segments",
        "Immutable replica segment files.",
        storage.segments,
    );
    gauge(
        &mut output,
        "pintail_compaction_debt_segments",
        "Immutable segments above the default eight-segment steady-state target.",
        storage.segments.saturating_sub(8),
    );
    Ok(output)
}

#[derive(Default)]
struct StorageObservation {
    bytes: u64,
    segments: u64,
}

/// Outage, checkpoint age, lag and completeness as separate series: a source
/// that is away, one that is idle and one that is ahead read differently.
fn write_replication(
    output: &mut String,
    metadata: &pintail_meta::MetaStore,
    database: &pintail_meta::DatabaseRecord,
    database_id: &str,
) -> anyhow::Result<()> {
    let Some(status) = crate::outage::ReplicationStatus::of(metadata, database)? else {
        return Ok(());
    };
    let _ = writeln!(
        output,
        "pintail_replication_caught_up{{database=\"{database_id}\"}} {}\n\
         pintail_replication_incomplete_tables{{database=\"{database_id}\"}} {}\n\
         pintail_replication_pending_repair_tables{{database=\"{database_id}\"}} {}\n\
         pintail_replication_unverified_tables{{database=\"{database_id}\"}} {}\n\
         pintail_replication_source_outage_seconds{{database=\"{database_id}\"}} {:.3}",
        u8::from(status.caught_up),
        status.incomplete_tables,
        status.tables.pending_repair_tables,
        status.unverified_tables,
        status.outage_seconds.unwrap_or(0.0),
    );
    if let Some(age) = status.checkpoint_age_seconds {
        let _ = writeln!(
            output,
            "pintail_replication_checkpoint_age_seconds{{database=\"{database_id}\"}} {age:.3}"
        );
    }
    if let Some(lag) = status.replication_lag_seconds {
        let _ = writeln!(
            output,
            "pintail_replication_apply_lag_seconds{{database=\"{database_id}\"}} {lag:.3}"
        );
    }
    if let Some(backlog) = status.backlog_transactions {
        let _ = writeln!(
            output,
            "pintail_replication_backlog_transactions{{database=\"{database_id}\"}} {backlog}"
        );
    }
    Ok(())
}

fn storage_observation(root: &Path) -> StorageObservation {
    let mut observation = StorageObservation::default();
    visit_storage(root, &mut observation);
    observation
}

fn visit_storage(path: &Path, observation: &mut StorageObservation) {
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            visit_storage(&path, observation);
        } else if metadata.is_file() {
            observation.bytes = observation.bytes.saturating_add(metadata.len());
            if path.extension().is_some_and(|extension| extension == "pts") {
                observation.segments = observation.segments.saturating_add(1);
            }
        }
    }
}

fn process_resident_bytes() -> u64 {
    // Linux says it in /proc; forking `ps` on every scrape is the fallback
    // for systems that do not.
    if let Some(bytes) = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("VmRSS:"))
                .and_then(|value| {
                    value
                        .trim()
                        .trim_end_matches("kB")
                        .trim()
                        .parse::<u64>()
                        .ok()
                })
        })
        .and_then(|kilobytes| kilobytes.checked_mul(1024))
    {
        return bytes;
    }
    Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|rss| rss.trim().parse::<u64>().ok())
        .and_then(|kilobytes| kilobytes.checked_mul(1024))
        .unwrap_or(0)
}

fn counter(output: &mut String, name: &str, help: &str, value: u64) {
    let _ = writeln!(
        output,
        "# HELP {name} {help}\n# TYPE {name} counter\n{name} {value}"
    );
}

fn gauge(output: &mut String, name: &str, help: &str, value: u64) {
    let _ = writeln!(
        output,
        "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}"
    );
}

fn label(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

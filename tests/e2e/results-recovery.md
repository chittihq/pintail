# Recovery suite — 2026-12-23T04:34:49.682Z

Verdict: **PASS**

HEAD: 2c8539d939ead1fa6fea29b85a0f225125243bc8; rustc 1.99.0 (b940084d7 2026-09-28); Bun 1.3.14.
Working tree: clean. Binary: built from checkout (recovery profile); SHA-256: ec5cd52281c2903c4bf9ac23961da391372fec351c982e7eca7432defacc7130.
Source: MySQL 8.4.11; ROW/FULL images; MINIMAL metadata; GTID. Seed: 953.
Checks: 2337 PASS, 3 WARN, 0 FAIL.
Scenarios: 150/150 requested; 214 registered, 64 of them only with --long. Duration: 39.4 minutes.

Failure policy: stop after the first scenario failure.

| scenario | check | status | detail |
|---|---|---|---|
| baseline | contract | PASS | docs/design/recovery-suite.md §0 |
| baseline | converged:baseline | PASS |  |
| baseline | dlq:baseline | PASS | [] |
| baseline | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=13; rolled_back=1 |
| baseline | converged:after-recovery | PASS |  |
| baseline | dlq:after-recovery | PASS | [] |
| baseline | converged:after-live-writes | PASS |  |
| baseline | dlq:after-live-writes | PASS | [] |
| baseline | converged:after-second-restart | PASS |  |
| baseline | dlq:after-second-restart | PASS | [] |
| baseline | automatic:no-manual-repair-event | PASS |  |
| mode-cdc-poll-cdc | contract | PASS | crates/pintail-api/src/supervisor.rs: polling handoff |
| mode-cdc-poll-cdc | converged:baseline | PASS |  |
| mode-cdc-poll-cdc | dlq:baseline | PASS | [] |
| mode-cdc-poll-cdc | durable-before-restart:polling-handoff | PASS | {"checkpoints":[{"db_id":"db_1f38d8256c38231c8dc95843091f9b8b","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T03:57:20.720119614+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| mode-cdc-poll-cdc | handoff:starts-with-polling-checkpoint | PASS |  |
| mode-cdc-poll-cdc | durable-before-restart:cdc-handoff | PASS | {"checkpoints":[{"db_id":"db_1f38d8256c38231c8dc95843091f9b8b","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-77","binlog_file":"mysql-bin.000003","binlog_pos":61180,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:21.167701228+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mode-cdc-poll-cdc | handoff:has-new-gtid-checkpoint | PASS |  |
| mode-cdc-poll-cdc | handoff:automatic-event | PASS |  |
| mode-cdc-poll-cdc | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=43; rolled_back=4 |
| mode-cdc-poll-cdc | converged:after-recovery | PASS |  |
| mode-cdc-poll-cdc | dlq:after-recovery | PASS | [] |
| mode-cdc-poll-cdc | converged:after-live-writes | PASS |  |
| mode-cdc-poll-cdc | dlq:after-live-writes | PASS | [] |
| mode-cdc-poll-cdc | converged:after-second-restart | PASS |  |
| mode-cdc-poll-cdc | dlq:after-second-restart | PASS | [] |
| mode-cdc-poll-cdc | automatic:no-manual-repair-event | PASS |  |
| mode-handoff-abort | contract | PASS | crates/pintail-api/src/supervisor.rs: interrupted handoff |
| mode-handoff-abort | converged:baseline | PASS |  |
| mode-handoff-abort | dlq:baseline | PASS | [] |
| mode-handoff-abort | durable-before-restart:polling-handoff | PASS | {"checkpoints":[{"db_id":"db_3c52a5c64a9f2a26e0d09a686e980cd5","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T03:57:22.864862079+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| mode-handoff-abort | handoff:starts-with-polling-checkpoint | PASS |  |
| mode-handoff-abort | interrupts at supervisor.handoff.after_begin | PASS | failpoint supervisor.handoff.after_begin hit 1: aborting |
| mode-handoff-abort | durable-before-restart:fault-supervisor.handoff.after_begin | PASS | {"checkpoints":[{"db_id":"db_3c52a5c64a9f2a26e0d09a686e980cd5","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T03:57:23.020539975+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| mode-handoff-abort | churn:during-crash:supervisor.handoff.after_begin | PASS | commits=71→74 |
| mode-handoff-abort | durable-before-restart:cdc-handoff | PASS | {"checkpoints":[{"db_id":"db_3c52a5c64a9f2a26e0d09a686e980cd5","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-174","binlog_file":"mysql-bin.000003","binlog_pos":159863,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:24.564669054+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mode-handoff-abort | handoff:has-new-gtid-checkpoint | PASS |  |
| mode-handoff-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=81; rolled_back=8 |
| mode-handoff-abort | converged:after-recovery | PASS |  |
| mode-handoff-abort | dlq:after-recovery | PASS | [] |
| mode-handoff-abort | converged:after-live-writes | PASS |  |
| mode-handoff-abort | dlq:after-live-writes | PASS | [] |
| mode-handoff-abort | converged:after-second-restart | PASS |  |
| mode-handoff-abort | dlq:after-second-restart | PASS | [] |
| mode-handoff-abort | automatic:no-manual-repair-event | PASS |  |
| mode-handoff-snapshot-abort | contract | PASS | crates/pintail-api/src/supervisor.rs: interrupted snapshot recovery |
| mode-handoff-snapshot-abort | converged:baseline | PASS |  |
| mode-handoff-snapshot-abort | dlq:baseline | PASS | [] |
| mode-handoff-snapshot-abort | durable-before-restart:polling-handoff | PASS | {"checkpoints":[{"db_id":"db_ed78fbba82d3293ccf1c0c19050c90a5","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T03:57:26.216673975+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| mode-handoff-snapshot-abort | handoff:starts-with-polling-checkpoint | PASS |  |
| mode-handoff-snapshot-abort | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 2: aborting |
| mode-handoff-snapshot-abort | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_ed78fbba82d3293ccf1c0c19050c90a5","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-227","binlog_file":"mysql-bin.000003","binlog_pos":211513,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:26.574616302+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| mode-handoff-snapshot-abort | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=74→78 |
| mode-handoff-snapshot-abort | durable-before-restart:mode-handoff-copy | PASS | {"checkpoints":[{"db_id":"db_ed78fbba82d3293ccf1c0c19050c90a5","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-227","binlog_file":"mysql-bin.000003","binlog_pos":211513,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:26.574616302+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| mode-handoff-snapshot-abort | partial-copy:not-healthy:mode-handoff-copy | PASS |  |
| mode-handoff-snapshot-abort | partial-database:not-healthy:mode-handoff-copy | PASS |  |
| mode-handoff-snapshot-abort | durable-before-restart:cdc-handoff | PASS | {"checkpoints":[{"db_id":"db_ed78fbba82d3293ccf1c0c19050c90a5","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-274","binlog_file":"mysql-bin.000003","binlog_pos":266520,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:28.075361342+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mode-handoff-snapshot-abort | handoff:has-new-gtid-checkpoint | PASS |  |
| mode-handoff-snapshot-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=88; rolled_back=9 |
| mode-handoff-snapshot-abort | converged:after-recovery | PASS |  |
| mode-handoff-snapshot-abort | dlq:after-recovery | PASS | [] |
| mode-handoff-snapshot-abort | converged:after-live-writes | PASS |  |
| mode-handoff-snapshot-abort | dlq:after-live-writes | PASS | [] |
| mode-handoff-snapshot-abort | converged:after-second-restart | PASS |  |
| mode-handoff-snapshot-abort | dlq:after-second-restart | PASS | [] |
| mode-handoff-snapshot-abort | automatic:no-manual-repair-event | PASS |  |
| mode-poll-during-cdc-lag | contract | PASS | crates/pintail-api/src/supervisor.rs: fresh handoff preserves polling-era writes |
| mode-poll-during-cdc-lag | converged:baseline | PASS |  |
| mode-poll-during-cdc-lag | dlq:baseline | PASS | [] |
| mode-poll-during-cdc-lag | durable-before-restart:polling-handoff | PASS | {"checkpoints":[{"db_id":"db_eb4f9b31e522acac2bf4db6c00a16094","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T03:57:30.189900746+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| mode-poll-during-cdc-lag | handoff:starts-with-polling-checkpoint | PASS |  |
| mode-poll-during-cdc-lag | durable-before-restart:cdc-handoff | PASS | {"checkpoints":[{"db_id":"db_eb4f9b31e522acac2bf4db6c00a16094","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-346","binlog_file":"mysql-bin.000003","binlog_pos":339859,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:30.649790625+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mode-poll-during-cdc-lag | handoff:has-new-gtid-checkpoint | PASS |  |
| mode-poll-during-cdc-lag | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=60; rolled_back=6 |
| mode-poll-during-cdc-lag | converged:after-recovery | PASS |  |
| mode-poll-during-cdc-lag | dlq:after-recovery | PASS | [] |
| mode-poll-during-cdc-lag | converged:after-live-writes | PASS |  |
| mode-poll-during-cdc-lag | dlq:after-live-writes | PASS | [] |
| mode-poll-during-cdc-lag | converged:after-second-restart | PASS |  |
| mode-poll-during-cdc-lag | dlq:after-second-restart | PASS | [] |
| mode-poll-during-cdc-lag | automatic:no-manual-repair-event | PASS |  |
| cdc-cascade-queued-first | contract | PASS | crates/pintail-cdc/src/lib.rs: a stale child is queued before its parent goes |
| cdc-cascade-queued-first | converged:baseline | PASS |  |
| cdc-cascade-queued-first | dlq:baseline | PASS | [] |
| cdc-cascade-queued-first | converged:cascade-tables | PASS |  |
| cdc-cascade-queued-first | dlq:cascade-tables | PASS | [] |
| cdc-cascade-queued-first | interrupts at cdc.after_cascade_queue | PASS | failpoint cdc.after_cascade_queue hit 1: aborting |
| cdc-cascade-queued-first | durable-before-restart:fault-cdc.after_cascade_queue | PASS | {"checkpoints":[{"db_id":"db_34d44d348f4f3cad008d15fc650f7ae8","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-378","binlog_file":"mysql-bin.000003","binlog_pos":364879,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:31.953813617+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"basket_lines","state":"streaming"},{"name":"baskets","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-cascade-queued-first | churn:during-crash:cdc.after_cascade_queue | PASS | commits=45→49 |
| cdc-cascade-queued-first | durable-before-restart:queued | PASS | {"checkpoints":[{"db_id":"db_34d44d348f4f3cad008d15fc650f7ae8","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-378","binlog_file":"mysql-bin.000003","binlog_pos":364879,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:31.953813617+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"basket_lines","state":"streaming"},{"name":"baskets","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-cascade-queued-first | cascade:queued-before-stored | PASS |  |
| cdc-cascade-queued-first | cascade:only-the-gone-child-went | PASS |  |
| cdc-cascade-queued-first | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=49; rolled_back=5 |
| cdc-cascade-queued-first | converged:after-recovery | PASS |  |
| cdc-cascade-queued-first | dlq:after-recovery | PASS | [] |
| cdc-cascade-queued-first | converged:after-live-writes | PASS |  |
| cdc-cascade-queued-first | dlq:after-live-writes | PASS | [] |
| cdc-cascade-queued-first | converged:after-second-restart | PASS |  |
| cdc-cascade-queued-first | dlq:after-second-restart | PASS | [] |
| cdc-cascade-queued-first | automatic:no-manual-repair-event | PASS |  |
| cdc-cascade-before-it-is-queued | contract | PASS | crates/pintail-api/src/outage.rs: caught up needs every repair done |
| cdc-cascade-before-it-is-queued | converged:baseline | PASS |  |
| cdc-cascade-before-it-is-queued | dlq:baseline | PASS | [] |
| cdc-cascade-before-it-is-queued | converged:cascade-tables | PASS |  |
| cdc-cascade-before-it-is-queued | dlq:cascade-tables | PASS | [] |
| cdc-cascade-before-it-is-queued | cascade:the-moment-was-seen | PASS | 38 samples |
| cdc-cascade-before-it-is-queued | cascade:not-caught-up-before-it-is-queued | PASS | 0/38:  |
| cdc-cascade-before-it-is-queued | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=11; rolled_back=1 |
| cdc-cascade-before-it-is-queued | converged:after-recovery | PASS |  |
| cdc-cascade-before-it-is-queued | dlq:after-recovery | PASS | [] |
| cdc-cascade-before-it-is-queued | converged:after-live-writes | PASS |  |
| cdc-cascade-before-it-is-queued | dlq:after-live-writes | PASS | [] |
| cdc-cascade-before-it-is-queued | converged:after-second-restart | PASS |  |
| cdc-cascade-before-it-is-queued | dlq:after-second-restart | PASS | [] |
| cdc-cascade-before-it-is-queued | automatic:no-manual-repair-event | PASS |  |
| cdc-cascade-awaiting-repair | contract | PASS | crates/pintail-api/src/outage.rs: queued cascade repairs are outstanding |
| cdc-cascade-awaiting-repair | converged:baseline | PASS |  |
| cdc-cascade-awaiting-repair | dlq:baseline | PASS | [] |
| cdc-cascade-awaiting-repair | converged:cascade-tables | PASS |  |
| cdc-cascade-awaiting-repair | dlq:cascade-tables | PASS | [] |
| cdc-cascade-awaiting-repair | cascade:stale-child-witnessed | PASS | 98 samples |
| cdc-cascade-awaiting-repair | cascade:stale-child-is-not-caught-up | PASS | 0/98:  |
| cdc-cascade-awaiting-repair | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=11; rolled_back=1 |
| cdc-cascade-awaiting-repair | converged:after-recovery | PASS |  |
| cdc-cascade-awaiting-repair | dlq:after-recovery | PASS | [] |
| cdc-cascade-awaiting-repair | converged:after-live-writes | PASS |  |
| cdc-cascade-awaiting-repair | dlq:after-live-writes | PASS | [] |
| cdc-cascade-awaiting-repair | converged:after-second-restart | PASS |  |
| cdc-cascade-awaiting-repair | dlq:after-second-restart | PASS | [] |
| cdc-cascade-awaiting-repair | automatic:no-manual-repair-event | PASS |  |
| cdc-after-ingest | contract | PASS | crates/pintail-cdc/src/lib.rs: crate durability contract |
| cdc-after-ingest | converged:baseline | PASS |  |
| cdc-after-ingest | dlq:baseline | PASS | [] |
| cdc-after-ingest | converged:before-fault | PASS |  |
| cdc-after-ingest | dlq:before-fault | PASS | [] |
| cdc-after-ingest | durable-before-restart:before-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_99b9bddbcb9d3dcf379aa272e49ca891","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-500","binlog_file":"mysql-bin.000003","binlog_pos":470754,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:54.448375388+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-ingest | fixture:single-witness-transaction | PASS | efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:501 |
| cdc-after-ingest | interrupts at cdc.after_ingest | PASS | failpoint cdc.after_ingest hit 1: aborting |
| cdc-after-ingest | durable-before-restart:fault-cdc.after_ingest | PASS | {"checkpoints":[{"db_id":"db_99b9bddbcb9d3dcf379aa272e49ca891","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-500","binlog_file":"mysql-bin.000003","binlog_pos":470754,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:54.448375388+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-ingest | churn:during-crash:cdc.after_ingest | PASS | commits=55→59 |
| cdc-after-ingest | durable-before-restart:after-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_99b9bddbcb9d3dcf379aa272e49ca891","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-500","binlog_file":"mysql-bin.000003","binlog_pos":470754,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:54.448375388+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-ingest | checkpoint:acknowledges-exact-witness-only-after-commit | PASS | efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:501 |
| cdc-after-ingest | checkpoint:previous-transaction-retained | PASS | {"before":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-500","after":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-500"} |
| cdc-after-ingest | checkpoint:belongs-to-source-history | PASS |  |
| cdc-after-ingest | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=63; rolled_back=6 |
| cdc-after-ingest | converged:after-recovery | PASS |  |
| cdc-after-ingest | dlq:after-recovery | PASS | [] |
| cdc-after-ingest | converged:after-live-writes | PASS |  |
| cdc-after-ingest | dlq:after-live-writes | PASS | [] |
| cdc-after-ingest | converged:after-second-restart | PASS |  |
| cdc-after-ingest | dlq:after-second-restart | PASS | [] |
| cdc-after-ingest | automatic:no-manual-repair-event | PASS |  |
| cdc-after-first-table-sync | contract | PASS | crates/pintail-cdc/src/lib.rs: crate durability contract |
| cdc-after-first-table-sync | converged:baseline | PASS |  |
| cdc-after-first-table-sync | dlq:baseline | PASS | [] |
| cdc-after-first-table-sync | converged:before-fault | PASS |  |
| cdc-after-first-table-sync | dlq:before-fault | PASS | [] |
| cdc-after-first-table-sync | durable-before-restart:before-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_a155e84dd9cf0eeb9c787a0c1fd412ee","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-574","binlog_file":"mysql-bin.000003","binlog_pos":544452,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:56.967062448+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-first-table-sync | fixture:single-witness-transaction | PASS | efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:575 |
| cdc-after-first-table-sync | interrupts at cdc.after_first_table_sync | PASS | failpoint cdc.after_first_table_sync hit 1: aborting |
| cdc-after-first-table-sync | durable-before-restart:fault-cdc.after_first_table_sync | PASS | {"checkpoints":[{"db_id":"db_a155e84dd9cf0eeb9c787a0c1fd412ee","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-574","binlog_file":"mysql-bin.000003","binlog_pos":544452,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:56.967062448+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-first-table-sync | churn:during-crash:cdc.after_first_table_sync | PASS | commits=54→58 |
| cdc-after-first-table-sync | durable-before-restart:after-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_a155e84dd9cf0eeb9c787a0c1fd412ee","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-574","binlog_file":"mysql-bin.000003","binlog_pos":544452,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:56.967062448+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-first-table-sync | checkpoint:acknowledges-exact-witness-only-after-commit | PASS | efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:575 |
| cdc-after-first-table-sync | checkpoint:previous-transaction-retained | PASS | {"before":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-574","after":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-574"} |
| cdc-after-first-table-sync | checkpoint:belongs-to-source-history | PASS |  |
| cdc-after-first-table-sync | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=61; rolled_back=6 |
| cdc-after-first-table-sync | converged:after-recovery | PASS |  |
| cdc-after-first-table-sync | dlq:after-recovery | PASS | [] |
| cdc-after-first-table-sync | converged:after-live-writes | PASS |  |
| cdc-after-first-table-sync | dlq:after-live-writes | PASS | [] |
| cdc-after-first-table-sync | converged:after-second-restart | PASS |  |
| cdc-after-first-table-sync | dlq:after-second-restart | PASS | [] |
| cdc-after-first-table-sync | automatic:no-manual-repair-event | PASS |  |
| cdc-before-checkpoint-commit | contract | PASS | crates/pintail-cdc/src/lib.rs: crate durability contract |
| cdc-before-checkpoint-commit | converged:baseline | PASS |  |
| cdc-before-checkpoint-commit | dlq:baseline | PASS | [] |
| cdc-before-checkpoint-commit | converged:before-fault | PASS |  |
| cdc-before-checkpoint-commit | dlq:before-fault | PASS | [] |
| cdc-before-checkpoint-commit | durable-before-restart:before-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_9693eed27443e4add8a6e69f4d0ffb40","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-648","binlog_file":"mysql-bin.000003","binlog_pos":621681,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:59.503898931+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-before-checkpoint-commit | fixture:single-witness-transaction | PASS | efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:649 |
| cdc-before-checkpoint-commit | interrupts at cdc.before_checkpoint_commit | PASS | failpoint cdc.before_checkpoint_commit hit 1: aborting |
| cdc-before-checkpoint-commit | durable-before-restart:fault-cdc.before_checkpoint_commit | PASS | {"checkpoints":[{"db_id":"db_9693eed27443e4add8a6e69f4d0ffb40","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-648","binlog_file":"mysql-bin.000003","binlog_pos":621681,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:59.503898931+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-before-checkpoint-commit | churn:during-crash:cdc.before_checkpoint_commit | PASS | commits=54→57 |
| cdc-before-checkpoint-commit | durable-before-restart:after-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_9693eed27443e4add8a6e69f4d0ffb40","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-648","binlog_file":"mysql-bin.000003","binlog_pos":621681,"poll_cursors_json":null,"updated_at":"2026-12-23T03:57:59.503898931+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-before-checkpoint-commit | checkpoint:acknowledges-exact-witness-only-after-commit | PASS | efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:649 |
| cdc-before-checkpoint-commit | checkpoint:previous-transaction-retained | PASS | {"before":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-648","after":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-648"} |
| cdc-before-checkpoint-commit | checkpoint:belongs-to-source-history | PASS |  |
| cdc-before-checkpoint-commit | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=61; rolled_back=6 |
| cdc-before-checkpoint-commit | converged:after-recovery | PASS |  |
| cdc-before-checkpoint-commit | dlq:after-recovery | PASS | [] |
| cdc-before-checkpoint-commit | converged:after-live-writes | PASS |  |
| cdc-before-checkpoint-commit | dlq:after-live-writes | PASS | [] |
| cdc-before-checkpoint-commit | converged:after-second-restart | PASS |  |
| cdc-before-checkpoint-commit | dlq:after-second-restart | PASS | [] |
| cdc-before-checkpoint-commit | automatic:no-manual-repair-event | PASS |  |
| cdc-after-checkpoint-commit | contract | PASS | crates/pintail-cdc/src/lib.rs: crate durability contract |
| cdc-after-checkpoint-commit | converged:baseline | PASS |  |
| cdc-after-checkpoint-commit | dlq:baseline | PASS | [] |
| cdc-after-checkpoint-commit | converged:before-fault | PASS |  |
| cdc-after-checkpoint-commit | dlq:before-fault | PASS | [] |
| cdc-after-checkpoint-commit | durable-before-restart:before-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_54faec1206063a172e822b349b26e99c","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-721","binlog_file":"mysql-bin.000003","binlog_pos":698373,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:02.089203825+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-checkpoint-commit | fixture:single-witness-transaction | PASS | efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:722 |
| cdc-after-checkpoint-commit | interrupts at cdc.after_checkpoint_commit | PASS | failpoint cdc.after_checkpoint_commit hit 1: aborting |
| cdc-after-checkpoint-commit | durable-before-restart:fault-cdc.after_checkpoint_commit | PASS | {"checkpoints":[{"db_id":"db_54faec1206063a172e822b349b26e99c","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-726","binlog_file":"mysql-bin.000003","binlog_pos":704198,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:02.261766373+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-checkpoint-commit | churn:during-crash:cdc.after_checkpoint_commit | PASS | commits=53→56 |
| cdc-after-checkpoint-commit | durable-before-restart:after-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_54faec1206063a172e822b349b26e99c","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-726","binlog_file":"mysql-bin.000003","binlog_pos":704198,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:02.261766373+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-checkpoint-commit | checkpoint:acknowledges-exact-witness-only-after-commit | PASS | efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:722 |
| cdc-after-checkpoint-commit | checkpoint:advances-after-commit | PASS | {"before":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-721","after":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-726"} |
| cdc-after-checkpoint-commit | checkpoint:belongs-to-source-history | PASS |  |
| cdc-after-checkpoint-commit | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=59; rolled_back=6 |
| cdc-after-checkpoint-commit | converged:after-recovery | PASS |  |
| cdc-after-checkpoint-commit | dlq:after-recovery | PASS | [] |
| cdc-after-checkpoint-commit | converged:after-live-writes | PASS |  |
| cdc-after-checkpoint-commit | dlq:after-live-writes | PASS | [] |
| cdc-after-checkpoint-commit | converged:after-second-restart | PASS |  |
| cdc-after-checkpoint-commit | dlq:after-second-restart | PASS | [] |
| cdc-after-checkpoint-commit | automatic:no-manual-repair-event | PASS |  |
| cdc-wal-before-sync | contract | PASS | crates/pintail-cdc/src/lib.rs: crate durability contract |
| cdc-wal-before-sync | converged:baseline | PASS |  |
| cdc-wal-before-sync | dlq:baseline | PASS | [] |
| cdc-wal-before-sync | converged:before-fault | PASS |  |
| cdc-wal-before-sync | dlq:before-fault | PASS | [] |
| cdc-wal-before-sync | durable-before-restart:before-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_7ad9779722da73239482c32c2e5e2371","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-793","binlog_file":"mysql-bin.000003","binlog_pos":773028,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:04.654789228+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-wal-before-sync | fixture:single-witness-transaction | PASS | efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:794 |
| cdc-wal-before-sync | interrupts at store.wal.before_sync | PASS | failpoint store.wal.before_sync hit 1: aborting |
| cdc-wal-before-sync | durable-before-restart:fault-store.wal.before_sync | PASS | {"checkpoints":[{"db_id":"db_7ad9779722da73239482c32c2e5e2371","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-793","binlog_file":"mysql-bin.000003","binlog_pos":773028,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:04.654789228+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-wal-before-sync | churn:during-crash:store.wal.before_sync | PASS | commits=54→57 |
| cdc-wal-before-sync | durable-before-restart:after-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_7ad9779722da73239482c32c2e5e2371","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-793","binlog_file":"mysql-bin.000003","binlog_pos":773028,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:04.654789228+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-wal-before-sync | checkpoint:acknowledges-exact-witness-only-after-commit | PASS | efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:794 |
| cdc-wal-before-sync | checkpoint:previous-transaction-retained | PASS | {"before":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-793","after":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-793"} |
| cdc-wal-before-sync | checkpoint:belongs-to-source-history | PASS |  |
| cdc-wal-before-sync | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=61; rolled_back=6 |
| cdc-wal-before-sync | converged:after-recovery | PASS |  |
| cdc-wal-before-sync | dlq:after-recovery | PASS | [] |
| cdc-wal-before-sync | converged:after-live-writes | PASS |  |
| cdc-wal-before-sync | dlq:after-live-writes | PASS | [] |
| cdc-wal-before-sync | converged:after-second-restart | PASS |  |
| cdc-wal-before-sync | dlq:after-second-restart | PASS | [] |
| cdc-wal-before-sync | automatic:no-manual-repair-event | PASS |  |
| cdc-meta-commit-error | contract | PASS | crates/pintail-cdc/src/lib.rs: checkpoint commit after WAL synchronization |
| cdc-meta-commit-error | converged:baseline | PASS |  |
| cdc-meta-commit-error | dlq:baseline | PASS | [] |
| cdc-meta-commit-error | interrupts at meta.before_commit | PASS | failpoint meta.before_commit hit 1: error |
| cdc-meta-commit-error | metadata:error-visible | PASS |  |
| cdc-meta-commit-error | metadata:retries-without-restart | PASS |  |
| cdc-meta-commit-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=31; rolled_back=3 |
| cdc-meta-commit-error | converged:after-recovery | PASS |  |
| cdc-meta-commit-error | dlq:after-recovery | PASS | [] |
| cdc-meta-commit-error | converged:after-live-writes | PASS |  |
| cdc-meta-commit-error | dlq:after-live-writes | PASS | [] |
| cdc-meta-commit-error | converged:after-second-restart | PASS |  |
| cdc-meta-commit-error | dlq:after-second-restart | PASS | [] |
| cdc-meta-commit-error | automatic:no-manual-repair-event | PASS |  |
| purge-key-reordered | contract | PASS | docs/limitations.md: a table made again with another key in the purged log |
| purge-key-reordered | converged:baseline | PASS |  |
| purge-key-reordered | dlq:baseline | PASS | [] |
| purge-key-reordered | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_0a71dfb9b8fec734c51b24ad72a8e013","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-915","binlog_file":"mysql-bin.000003","binlog_pos":891322,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:08.887552075+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"},{"name":"parts","state":"streaming"}]} |
| purge-key-reordered | purge:required-file-is-gone | PASS |  |
| purge-key-reordered | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_0a71dfb9b8fec734c51b24ad72a8e013 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-915', and the missing transactions are 'efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:916-929'' |
| purge-key-reordered | converged:after the changes | PASS |  |
| purge-key-reordered | dlq:after the changes | PASS | [] |
| purge-key-reordered | purge:key-reordered:rows | PASS | 1 100 6,2 100 6 |
| purge-key-reordered | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=135; rolled_back=14 |
| purge-key-reordered | converged:after-recovery | PASS |  |
| purge-key-reordered | dlq:after-recovery | PASS | [] |
| purge-key-reordered | converged:after-live-writes | PASS |  |
| purge-key-reordered | dlq:after-live-writes | PASS | [] |
| purge-key-reordered | converged:after-second-restart | PASS |  |
| purge-key-reordered | dlq:after-second-restart | PASS | [] |
| purge-key-reordered | automatic:no-manual-repair-event | PASS |  |
| renumbered-binlogs-resume | contract | PASS | crates/pintail-cdc/src/lib.rs: a GTID resume names no file |
| renumbered-binlogs-resume | converged:baseline | PASS |  |
| renumbered-binlogs-resume | dlq:baseline | PASS | [] |
| renumbered-binlogs-resume | converged:before-renumber | PASS |  |
| renumbered-binlogs-resume | dlq:before-renumber | PASS | [] |
| renumbered-binlogs-resume | durable-before-restart:before-renumber | PASS | {"checkpoints":[{"db_id":"db_b8df326e471b8157d169d70705c4b5d9","kind":"gtid","gtid_set":"efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1084","binlog_file":"mysql-bin.000007","binlog_pos":23258,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:14.341265200+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| renumbered-binlogs-resume | renumber:checkpoint-file-is-gone | PASS | mysql-bin.000007 -> mysql-bin.000001 |
| renumbered-binlogs-resume | renumber:history-is-kept | PASS | efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1084 |
| renumbered-binlogs-resume | converged:after-renumber | PASS |  |
| renumbered-binlogs-resume | dlq:after-renumber | PASS | [] |
| renumbered-binlogs-resume | no-diagnostic:cdc\.resnapshot | PASS |  |
| renumbered-binlogs-resume | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=58; rolled_back=6 |
| renumbered-binlogs-resume | converged:after-recovery | PASS |  |
| renumbered-binlogs-resume | dlq:after-recovery | PASS | [] |
| renumbered-binlogs-resume | converged:after-live-writes | PASS |  |
| renumbered-binlogs-resume | dlq:after-live-writes | PASS | [] |
| renumbered-binlogs-resume | converged:after-second-restart | PASS |  |
| renumbered-binlogs-resume | dlq:after-second-restart | PASS | [] |
| renumbered-binlogs-resume | automatic:no-manual-repair-event | PASS |  |
| new-source-identity-recopies | contract | PASS | crates/pintail-cdc/src/lib.rs: a transaction versioned below the stored rows is refused |
| new-source-identity-recopies | converged:baseline | PASS |  |
| new-source-identity-recopies | dlq:baseline | PASS | [] |
| new-source-identity-recopies | diagnostic:cdc\.resnapshot .*at or below the \d+ already stored | PASS | pintail cdc.resnapshot db=db_2cc84ac19fcb26e4130ff7890038a39b rebuilding after unavailable source position: CDC position requires resnapshot: source transaction GTID sequence 1 versions at 16777217, at or below the 19025362953 already stored; the source's transaction numbering restarted |
| new-source-identity-recopies | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=14; rolled_back=1 |
| new-source-identity-recopies | converged:after-recovery | PASS |  |
| new-source-identity-recopies | dlq:after-recovery | PASS | [] |
| new-source-identity-recopies | converged:after-live-writes | PASS |  |
| new-source-identity-recopies | dlq:after-live-writes | PASS | [] |
| new-source-identity-recopies | converged:after-second-restart | PASS |  |
| new-source-identity-recopies | dlq:after-second-restart | PASS | [] |
| new-source-identity-recopies | automatic:no-manual-repair-event | PASS |  |
| purge-cascade-planned-before | contract | PASS | crates/pintail-api/src/supervisor.rs: a cascade plan does not outlive the copies of a purge recovery |
| purge-cascade-planned-before | converged:baseline | PASS |  |
| purge-cascade-planned-before | dlq:baseline | PASS | [] |
| purge-cascade-planned-before | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_29271c2d2122807866744ec55c09babf","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1168","binlog_file":"mysql-bin.000001","binlog_pos":77705,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:17.346485615+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"basket_notes","state":"streaming"},{"name":"baskets","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-cascade-planned-before | purge:required-file-is-gone | PASS |  |
| purge-cascade-planned-before | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_29271c2d2122807866744ec55c09babf rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1, |
| purge-cascade-planned-before | no-diagnostic:table=basket_notes.*(a foreign-key action|is being recopied) | PASS |  |
| purge-cascade-planned-before | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=414; rolled_back=46 |
| purge-cascade-planned-before | converged:after-recovery | PASS |  |
| purge-cascade-planned-before | dlq:after-recovery | PASS | [] |
| purge-cascade-planned-before | converged:after-live-writes | PASS |  |
| purge-cascade-planned-before | dlq:after-live-writes | PASS | [] |
| purge-cascade-planned-before | converged:after-second-restart | PASS |  |
| purge-cascade-planned-before | dlq:after-second-restart | PASS | [] |
| purge-cascade-planned-before | automatic:no-manual-repair-event | PASS |  |
| purge-auto-resnapshot | contract | PASS | docs/limitations.md: automatic purge recovery |
| purge-auto-resnapshot | converged:baseline | PASS |  |
| purge-auto-resnapshot | dlq:baseline | PASS | [] |
| purge-auto-resnapshot | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_1aedd04512c5acd4b63b394a0b38a789","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1590","binlog_file":"mysql-bin.000003","binlog_pos":475198,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:30.772823654+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-auto-resnapshot | purge:required-file-is-gone | PASS |  |
| purge-auto-resnapshot | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_1aedd04512c5acd4b63b394a0b38a789 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1, |
| purge-auto-resnapshot | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=24; rolled_back=2 |
| purge-auto-resnapshot | converged:after-recovery | PASS |  |
| purge-auto-resnapshot | dlq:after-recovery | PASS | [] |
| purge-auto-resnapshot | converged:after-live-writes | PASS |  |
| purge-auto-resnapshot | dlq:after-live-writes | PASS | [] |
| purge-auto-resnapshot | converged:after-second-restart | PASS |  |
| purge-auto-resnapshot | dlq:after-second-restart | PASS | [] |
| purge-auto-resnapshot | automatic:no-manual-repair-event | PASS |  |
| purge-resnapshot-abort-once | contract | PASS | crates/pintail-api/src/supervisor.rs: interrupted copy recovery |
| purge-resnapshot-abort-once | converged:baseline | PASS |  |
| purge-resnapshot-abort-once | dlq:baseline | PASS | [] |
| purge-resnapshot-abort-once | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_424f837cb350122abf2121e9e4cbd643","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1626","binlog_file":"mysql-bin.000005","binlog_pos":21470,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:32.175042894+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-resnapshot-abort-once | purge:required-file-is-gone | PASS |  |
| purge-resnapshot-abort-once | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_424f837cb350122abf2121e9e4cbd643 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1, |
| purge-resnapshot-abort-once | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 2: aborting |
| purge-resnapshot-abort-once | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_424f837cb350122abf2121e9e4cbd643","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1638","binlog_file":"mysql-bin.000007","binlog_pos":2568,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:32.544547692+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| purge-resnapshot-abort-once | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=60→63 |
| purge-resnapshot-abort-once | durable-before-restart:after-snapshot.chunk.after_ingest-2 | PASS | {"checkpoints":[{"db_id":"db_424f837cb350122abf2121e9e4cbd643","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1638","binlog_file":"mysql-bin.000007","binlog_pos":2568,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:32.544547692+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| purge-resnapshot-abort-once | partial-copy:not-healthy:after-snapshot.chunk.after_ingest-2 | PASS |  |
| purge-resnapshot-abort-once | partial-database:not-healthy:after-snapshot.chunk.after_ingest-2 | PASS |  |
| purge-resnapshot-abort-once | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=67; rolled_back=7 |
| purge-resnapshot-abort-once | converged:after-recovery | PASS |  |
| purge-resnapshot-abort-once | dlq:after-recovery | PASS | [] |
| purge-resnapshot-abort-once | converged:after-live-writes | PASS |  |
| purge-resnapshot-abort-once | dlq:after-live-writes | PASS | [] |
| purge-resnapshot-abort-once | converged:after-second-restart | PASS |  |
| purge-resnapshot-abort-once | dlq:after-second-restart | PASS | [] |
| purge-resnapshot-abort-once | automatic:no-manual-repair-event | PASS |  |
| purge-resnapshot-abort-twice | contract | PASS | docs/limitations.md: purge recovery once per runner invocation |
| purge-resnapshot-abort-twice | converged:baseline | PASS |  |
| purge-resnapshot-abort-twice | dlq:baseline | PASS | [] |
| purge-resnapshot-abort-twice | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_f5887c388d14e907a9e4ce11d240a322","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1705","binlog_file":"mysql-bin.000007","binlog_pos":72036,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:35.138277586+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-resnapshot-abort-twice | purge:required-file-is-gone | PASS |  |
| purge-resnapshot-abort-twice | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_f5887c388d14e907a9e4ce11d240a322 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1, |
| purge-resnapshot-abort-twice | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 2: aborting |
| purge-resnapshot-abort-twice | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_f5887c388d14e907a9e4ce11d240a322","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1717","binlog_file":"mysql-bin.000009","binlog_pos":2580,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:35.497209686+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| purge-resnapshot-abort-twice | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=59→63 |
| purge-resnapshot-abort-twice | durable-before-restart:after-snapshot.chunk.after_ingest-2 | PASS | {"checkpoints":[{"db_id":"db_f5887c388d14e907a9e4ce11d240a322","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1717","binlog_file":"mysql-bin.000009","binlog_pos":2580,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:35.497209686+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| purge-resnapshot-abort-twice | partial-copy:not-healthy:after-snapshot.chunk.after_ingest-2 | PASS |  |
| purge-resnapshot-abort-twice | partial-database:not-healthy:after-snapshot.chunk.after_ingest-2 | PASS |  |
| purge-resnapshot-abort-twice | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 1: aborting |
| purge-resnapshot-abort-twice | durable-before-restart:fault-snapshot.table.before_complete | PASS | {"checkpoints":[{"db_id":"db_f5887c388d14e907a9e4ce11d240a322","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1758","binlog_file":"mysql-bin.000009","binlog_pos":50617,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:36.806490260+00:00"}],"tables":[{"name":"accounts","state":"snapshotting"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| purge-resnapshot-abort-twice | churn:during-crash:snapshot.table.before_complete | PASS | commits=102→106 |
| purge-resnapshot-abort-twice | durable-before-restart:after-snapshot.table.before_complete | PASS | {"checkpoints":[{"db_id":"db_f5887c388d14e907a9e4ce11d240a322","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1758","binlog_file":"mysql-bin.000009","binlog_pos":50617,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:36.806490260+00:00"}],"tables":[{"name":"accounts","state":"snapshotting"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| purge-resnapshot-abort-twice | partial-copy:not-healthy:after-snapshot.table.before_complete | PASS |  |
| purge-resnapshot-abort-twice | partial-database:not-healthy:after-snapshot.table.before_complete | PASS |  |
| purge-resnapshot-abort-twice | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=109; rolled_back=12 |
| purge-resnapshot-abort-twice | converged:after-recovery | PASS |  |
| purge-resnapshot-abort-twice | dlq:after-recovery | PASS | [] |
| purge-resnapshot-abort-twice | converged:after-live-writes | PASS |  |
| purge-resnapshot-abort-twice | dlq:after-live-writes | PASS | [] |
| purge-resnapshot-abort-twice | converged:after-second-restart | PASS |  |
| purge-resnapshot-abort-twice | dlq:after-second-restart | PASS | [] |
| purge-resnapshot-abort-twice | automatic:no-manual-repair-event | PASS |  |
| purge-resnapshot-position-abort | contract | PASS | crates/pintail-cdc/src/lib.rs: durable resnapshot handoff |
| purge-resnapshot-position-abort | converged:baseline | PASS |  |
| purge-resnapshot-position-abort | dlq:baseline | PASS | [] |
| purge-resnapshot-position-abort | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_b8a85da9e80a0f9a410e39764a259b13","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1826","binlog_file":"mysql-bin.000009","binlog_pos":121936,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:39.369543011+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-resnapshot-position-abort | purge:required-file-is-gone | PASS |  |
| purge-resnapshot-position-abort | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_b8a85da9e80a0f9a410e39764a259b13 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1, |
| purge-resnapshot-position-abort | interrupts at cdc.resnapshot.after_targets | PASS | failpoint cdc.resnapshot.after_targets hit 1: aborting |
| purge-resnapshot-position-abort | durable-before-restart:fault-cdc.resnapshot.after_targets | PASS | {"checkpoints":[{"db_id":"db_b8a85da9e80a0f9a410e39764a259b13","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1838","binlog_file":"mysql-bin.000011","binlog_pos":2616,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:39.782167719+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-resnapshot-position-abort | churn:during-crash:cdc.resnapshot.after_targets | PASS | commits=63→66 |
| purge-resnapshot-position-abort | durable-before-restart:after-cdc.resnapshot.after_targets | PASS | {"checkpoints":[{"db_id":"db_b8a85da9e80a0f9a410e39764a259b13","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1838","binlog_file":"mysql-bin.000011","binlog_pos":2616,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:39.782167719+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-resnapshot-position-abort | partial-copy:not-healthy:after-cdc.resnapshot.after_targets | PASS |  |
| purge-resnapshot-position-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=69; rolled_back=7 |
| purge-resnapshot-position-abort | converged:after-recovery | PASS |  |
| purge-resnapshot-position-abort | dlq:after-recovery | PASS | [] |
| purge-resnapshot-position-abort | converged:after-live-writes | PASS |  |
| purge-resnapshot-position-abort | dlq:after-live-writes | PASS | [] |
| purge-resnapshot-position-abort | converged:after-second-restart | PASS |  |
| purge-resnapshot-position-abort | dlq:after-second-restart | PASS | [] |
| purge-resnapshot-position-abort | automatic:no-manual-repair-event | PASS |  |
| repair-alter-add-column | contract | PASS | docs/limitations.md: ADD COLUMN evolves schema |
| repair-alter-add-column | converged:baseline | PASS |  |
| repair-alter-add-column | dlq:baseline | PASS | [] |
| repair-alter-add-column | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_dc459f03b3c1f5ae0636c15054091b28","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1910","binlog_file":"mysql-bin.000011","binlog_pos":5500233,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:44.234052032+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| repair-alter-add-column | purge:required-file-is-gone | PASS |  |
| repair-alter-add-column | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 3: aborting |
| repair-alter-add-column | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_dc459f03b3c1f5ae0636c15054091b28","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1922","binlog_file":"mysql-bin.000013","binlog_pos":2520,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:44.598241700+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-alter-add-column | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=62→64 |
| repair-alter-add-column | durable-before-restart:schema-window | PASS | {"checkpoints":[{"db_id":"db_dc459f03b3c1f5ae0636c15054091b28","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1922","binlog_file":"mysql-bin.000013","binlog_pos":2520,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:44.598241700+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-alter-add-column | partial-copy:not-healthy:schema-window | PASS |  |
| repair-alter-add-column | partial-database:not-healthy:schema-window | PASS |  |
| repair-alter-add-column | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=68; rolled_back=7 |
| repair-alter-add-column | converged:after-recovery | PASS |  |
| repair-alter-add-column | dlq:after-recovery | PASS | [] |
| repair-alter-add-column | converged:after-live-writes | PASS |  |
| repair-alter-add-column | dlq:after-live-writes | PASS | [] |
| repair-alter-add-column | converged:after-second-restart | PASS |  |
| repair-alter-add-column | dlq:after-second-restart | PASS | [] |
| repair-alter-add-column | automatic:no-manual-repair-event | PASS |  |
| repair-truncate | contract | PASS | docs/limitations.md: TRUNCATE replaces generation |
| repair-truncate | converged:baseline | PASS |  |
| repair-truncate | dlq:baseline | PASS | [] |
| repair-truncate | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_d33b0916a7d569ccb3e53d4ef6d6738a","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-1999","binlog_file":"mysql-bin.000013","binlog_pos":5496449,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:53.648769383+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| repair-truncate | purge:required-file-is-gone | PASS |  |
| repair-truncate | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 3: aborting |
| repair-truncate | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_d33b0916a7d569ccb3e53d4ef6d6738a","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2015","binlog_file":"mysql-bin.000015","binlog_pos":3517,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:54.205852597+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-truncate | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=67→71 |
| repair-truncate | durable-before-restart:schema-window | PASS | {"checkpoints":[{"db_id":"db_d33b0916a7d569ccb3e53d4ef6d6738a","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2015","binlog_file":"mysql-bin.000015","binlog_pos":3517,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:54.205852597+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-truncate | partial-copy:not-healthy:schema-window | PASS |  |
| repair-truncate | partial-database:not-healthy:schema-window | PASS |  |
| repair-truncate | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=74; rolled_back=8 |
| repair-truncate | converged:after-recovery | PASS |  |
| repair-truncate | dlq:after-recovery | PASS | [] |
| repair-truncate | converged:after-live-writes | PASS |  |
| repair-truncate | dlq:after-live-writes | PASS | [] |
| repair-truncate | converged:after-second-restart | PASS |  |
| repair-truncate | dlq:after-second-restart | PASS | [] |
| repair-truncate | automatic:no-manual-repair-event | PASS |  |
| repair-drop-recreate | contract | PASS | docs/limitations.md: DROP and recreated table identity |
| repair-drop-recreate | converged:baseline | PASS |  |
| repair-drop-recreate | dlq:baseline | PASS | [] |
| repair-drop-recreate | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_f7d4694b8acb5d32924032bd62e5048a","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2096","binlog_file":"mysql-bin.000015","binlog_pos":5501733,"poll_cursors_json":null,"updated_at":"2026-12-23T03:58:59.383758002+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| repair-drop-recreate | purge:required-file-is-gone | PASS |  |
| repair-drop-recreate | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 3: aborting |
| repair-drop-recreate | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_f7d4694b8acb5d32924032bd62e5048a","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2116","binlog_file":"mysql-bin.000017","binlog_pos":9222,"poll_cursors_json":null,"updated_at":"2026-12-23T03:59:00.087025030+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-drop-recreate | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=72→75 |
| repair-drop-recreate | durable-before-restart:schema-window | PASS | {"checkpoints":[{"db_id":"db_f7d4694b8acb5d32924032bd62e5048a","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2116","binlog_file":"mysql-bin.000017","binlog_pos":9222,"poll_cursors_json":null,"updated_at":"2026-12-23T03:59:00.087025030+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-drop-recreate | partial-copy:not-healthy:schema-window | PASS |  |
| repair-drop-recreate | partial-database:not-healthy:schema-window | PASS |  |
| repair-drop-recreate | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=78; rolled_back=8 |
| repair-drop-recreate | converged:after-recovery | PASS |  |
| repair-drop-recreate | dlq:after-recovery | PASS | [] |
| repair-drop-recreate | converged:after-live-writes | PASS |  |
| repair-drop-recreate | dlq:after-live-writes | PASS | [] |
| repair-drop-recreate | converged:after-second-restart | PASS |  |
| repair-drop-recreate | dlq:after-second-restart | PASS | [] |
| repair-drop-recreate | automatic:no-manual-repair-event | PASS |  |
| repair-rename | contract | PASS | docs/limitations.md: a name renamed away mid-copy is retained as a dropped table |
| repair-rename | converged:baseline | PASS |  |
| repair-rename | dlq:baseline | PASS | [] |
| repair-rename | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_bacff2d8da0340cb7901e90925bb5e90","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2198","binlog_file":"mysql-bin.000017","binlog_pos":5506992,"poll_cursors_json":null,"updated_at":"2026-12-23T03:59:05.875739302+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| repair-rename | purge:required-file-is-gone | PASS |  |
| repair-rename | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 3: aborting |
| repair-rename | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_bacff2d8da0340cb7901e90925bb5e90","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2210","binlog_file":"mysql-bin.000019","binlog_pos":2400,"poll_cursors_json":null,"updated_at":"2026-12-23T03:59:06.275542772+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-rename | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=61→63 |
| repair-rename | durable-before-restart:schema-window | PASS | {"checkpoints":[{"db_id":"db_bacff2d8da0340cb7901e90925bb5e90","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2210","binlog_file":"mysql-bin.000019","binlog_pos":2400,"poll_cursors_json":null,"updated_at":"2026-12-23T03:59:06.275542772+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-rename | partial-copy:not-healthy:schema-window | PASS |  |
| repair-rename | partial-database:not-healthy:schema-window | PASS |  |
| repair-rename | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=67; rolled_back=7 |
| repair-rename | converged:after-recovery | PASS |  |
| repair-rename | dlq:after-recovery | PASS | [] |
| repair-rename | documented-state-gap:after-recovery | WARN | big: excluded; docs/limitations.md: the old name of a table renamed mid-copy is retained as a dropped table, never streamed or served. All source rows and columns compared exactly. |
| repair-rename | converged:after-live-writes | PASS |  |
| repair-rename | dlq:after-live-writes | PASS | [] |
| repair-rename | documented-state-gap:after-live-writes | WARN | big: excluded; docs/limitations.md: the old name of a table renamed mid-copy is retained as a dropped table, never streamed or served. All source rows and columns compared exactly. |
| repair-rename | converged:after-second-restart | PASS |  |
| repair-rename | dlq:after-second-restart | PASS | [] |
| repair-rename | documented-state-gap:after-second-restart | WARN | big: excluded; docs/limitations.md: the old name of a table renamed mid-copy is retained as a dropped table, never streamed or served. All source rows and columns compared exactly. |
| repair-rename | durable-before-restart:documented-state-gap | PASS | {"checkpoints":[{"db_id":"db_bacff2d8da0340cb7901e90925bb5e90","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2266","binlog_file":"mysql-bin.000019","binlog_pos":57101,"poll_cursors_json":null,"updated_at":"2026-12-23T03:59:09.605151039+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"excluded"},{"name":"big2","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| repair-rename | gap:old-name-is-not-a-complete-copy | PASS |  |
| repair-rename | automatic:no-manual-repair-event | PASS |  |
| reconcile-alter | contract | PASS | docs/limitations.md: polling re-probe after DDL |
| reconcile-alter | converged:baseline | PASS |  |
| reconcile-alter | dlq:baseline | PASS | [] |
| reconcile-alter | interrupts at poll.reconcile.before_state_commit | PASS | failpoint poll.reconcile.before_state_commit hit 3: aborting |
| reconcile-alter | durable-before-restart:fault-poll.reconcile.before_state_commit | PASS | {"checkpoints":[{"db_id":"db_2552e304a3648113987c678e59852337","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T03:59:22.854232814+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"big","state":"polling"},{"name":"ledger","state":"polling"}]} |
| reconcile-alter | churn:during-crash:poll.reconcile.before_state_commit | PASS | commits=225→228 |
| reconcile-alter | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=231; rolled_back=25 |
| reconcile-alter | converged:after-recovery | PASS |  |
| reconcile-alter | dlq:after-recovery | PASS | [] |
| reconcile-alter | converged:after-live-writes | PASS |  |
| reconcile-alter | dlq:after-live-writes | PASS | [] |
| reconcile-alter | converged:after-second-restart | PASS |  |
| reconcile-alter | dlq:after-second-restart | PASS | [] |
| reconcile-alter | automatic:no-manual-repair-event | PASS |  |
| rename-swap-rename-after-metadata-1 | contract | PASS | crates/pintail-cdc/src/lib.rs: a rename read twice is applied once |
| rename-swap-rename-after-metadata-1 | converged:baseline | PASS |  |
| rename-swap-rename-after-metadata-1 | dlq:baseline | PASS | [] |
| rename-swap-rename-after-metadata-1 | interrupts at cdc.rename.after_metadata | PASS | failpoint cdc.rename.after_metadata hit 1: aborting |
| rename-swap-rename-after-metadata-1 | durable-before-restart:fault-cdc.rename.after_metadata | PASS | {"checkpoints":[{"db_id":"db_a66dcd869e01efe0960ea4767156dafd","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2543","binlog_file":"mysql-bin.000019","binlog_pos":5759893,"poll_cursors_json":null,"updated_at":"2026-12-23T03:59:42.060114403+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_between","state":"needs_resync"},{"name":"bin_spare","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-rename-after-metadata-1 | churn:during-crash:cdc.rename.after_metadata | PASS | commits=43→45 |
| rename-swap-rename-after-metadata-1 | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-rename-after-metadata-1 | converged:after-the-swap | PASS |  |
| rename-swap-rename-after-metadata-1 | dlq:after-the-swap | PASS | [] |
| rename-swap-rename-after-metadata-1 | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-rename-after-metadata-1 | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=74; rolled_back=8 |
| rename-swap-rename-after-metadata-1 | converged:after-recovery | PASS |  |
| rename-swap-rename-after-metadata-1 | dlq:after-recovery | PASS | [] |
| rename-swap-rename-after-metadata-1 | converged:after-live-writes | PASS |  |
| rename-swap-rename-after-metadata-1 | dlq:after-live-writes | PASS | [] |
| rename-swap-rename-after-metadata-1 | converged:after-second-restart | PASS |  |
| rename-swap-rename-after-metadata-1 | dlq:after-second-restart | PASS | [] |
| rename-swap-rename-after-metadata-1 | automatic:no-manual-repair-event | PASS |  |
| rename-swap-rename-after-metadata-2 | contract | PASS | crates/pintail-cdc/src/lib.rs: a rename read twice is applied once |
| rename-swap-rename-after-metadata-2 | converged:baseline | PASS |  |
| rename-swap-rename-after-metadata-2 | dlq:baseline | PASS | [] |
| rename-swap-rename-after-metadata-2 | interrupts at cdc.rename.after_metadata | PASS | failpoint cdc.rename.after_metadata hit 2: aborting |
| rename-swap-rename-after-metadata-2 | durable-before-restart:fault-cdc.rename.after_metadata | PASS | {"checkpoints":[{"db_id":"db_349c9bf535c72e0b1a4b2714d06a7b8f","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2646","binlog_file":"mysql-bin.000019","binlog_pos":5861779,"poll_cursors_json":null,"updated_at":"2026-12-23T03:59:47.542431582+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_between","state":"streaming"},{"name":"bin_live","state":"needs_resync"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-rename-after-metadata-2 | churn:during-crash:cdc.rename.after_metadata | PASS | commits=40→43 |
| rename-swap-rename-after-metadata-2 | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-rename-after-metadata-2 | converged:after-the-swap | PASS |  |
| rename-swap-rename-after-metadata-2 | dlq:after-the-swap | PASS | [] |
| rename-swap-rename-after-metadata-2 | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-rename-after-metadata-2 | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=69; rolled_back=7 |
| rename-swap-rename-after-metadata-2 | converged:after-recovery | PASS |  |
| rename-swap-rename-after-metadata-2 | dlq:after-recovery | PASS | [] |
| rename-swap-rename-after-metadata-2 | converged:after-live-writes | PASS |  |
| rename-swap-rename-after-metadata-2 | dlq:after-live-writes | PASS | [] |
| rename-swap-rename-after-metadata-2 | converged:after-second-restart | PASS |  |
| rename-swap-rename-after-metadata-2 | dlq:after-second-restart | PASS | [] |
| rename-swap-rename-after-metadata-2 | automatic:no-manual-repair-event | PASS |  |
| rename-swap-rename-after-metadata-3 | contract | PASS | crates/pintail-cdc/src/lib.rs: a rename read twice is applied once |
| rename-swap-rename-after-metadata-3 | converged:baseline | PASS |  |
| rename-swap-rename-after-metadata-3 | dlq:baseline | PASS | [] |
| rename-swap-rename-after-metadata-3 | interrupts at cdc.rename.after_metadata | PASS | failpoint cdc.rename.after_metadata hit 3: aborting |
| rename-swap-rename-after-metadata-3 | durable-before-restart:fault-cdc.rename.after_metadata | PASS | {"checkpoints":[{"db_id":"db_5129a055cf2526ee08a4235a19566eb8","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2747","binlog_file":"mysql-bin.000019","binlog_pos":5961214,"poll_cursors_json":null,"updated_at":"2026-12-23T03:59:53.863609007+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_live","state":"streaming"},{"name":"bin_spare","state":"needs_resync"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-rename-after-metadata-3 | churn:during-crash:cdc.rename.after_metadata | PASS | commits=45→48 |
| rename-swap-rename-after-metadata-3 | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-rename-after-metadata-3 | converged:after-the-swap | PASS |  |
| rename-swap-rename-after-metadata-3 | dlq:after-the-swap | PASS | [] |
| rename-swap-rename-after-metadata-3 | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-rename-after-metadata-3 | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=63; rolled_back=6 |
| rename-swap-rename-after-metadata-3 | converged:after-recovery | PASS |  |
| rename-swap-rename-after-metadata-3 | dlq:after-recovery | PASS | [] |
| rename-swap-rename-after-metadata-3 | converged:after-live-writes | PASS |  |
| rename-swap-rename-after-metadata-3 | dlq:after-live-writes | PASS | [] |
| rename-swap-rename-after-metadata-3 | converged:after-second-restart | PASS |  |
| rename-swap-rename-after-metadata-3 | dlq:after-second-restart | PASS | [] |
| rename-swap-rename-after-metadata-3 | automatic:no-manual-repair-event | PASS |  |
| rename-swap-rename-after-directory-1 | contract | PASS | crates/pintail-cdc/src/lib.rs: a rename read twice is applied once |
| rename-swap-rename-after-directory-1 | converged:baseline | PASS |  |
| rename-swap-rename-after-directory-1 | dlq:baseline | PASS | [] |
| rename-swap-rename-after-directory-1 | interrupts at cdc.rename.after_directory | PASS | failpoint cdc.rename.after_directory hit 1: aborting |
| rename-swap-rename-after-directory-1 | durable-before-restart:fault-cdc.rename.after_directory | PASS | {"checkpoints":[{"db_id":"db_917e069c192e618b21307c967c33e127","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2840","binlog_file":"mysql-bin.000019","binlog_pos":6050951,"poll_cursors_json":null,"updated_at":"2026-12-23T03:59:58.367636534+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_between","state":"streaming"},{"name":"bin_spare","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-rename-after-directory-1 | churn:during-crash:cdc.rename.after_directory | PASS | commits=45→46 |
| rename-swap-rename-after-directory-1 | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-rename-after-directory-1 | converged:after-the-swap | PASS |  |
| rename-swap-rename-after-directory-1 | dlq:after-the-swap | PASS | [] |
| rename-swap-rename-after-directory-1 | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-rename-after-directory-1 | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=54; rolled_back=5 |
| rename-swap-rename-after-directory-1 | converged:after-recovery | PASS |  |
| rename-swap-rename-after-directory-1 | dlq:after-recovery | PASS | [] |
| rename-swap-rename-after-directory-1 | converged:after-live-writes | PASS |  |
| rename-swap-rename-after-directory-1 | dlq:after-live-writes | PASS | [] |
| rename-swap-rename-after-directory-1 | converged:after-second-restart | PASS |  |
| rename-swap-rename-after-directory-1 | dlq:after-second-restart | PASS | [] |
| rename-swap-rename-after-directory-1 | automatic:no-manual-repair-event | PASS |  |
| rename-swap-rename-after-directory-2 | contract | PASS | crates/pintail-cdc/src/lib.rs: a rename read twice is applied once |
| rename-swap-rename-after-directory-2 | converged:baseline | PASS |  |
| rename-swap-rename-after-directory-2 | dlq:baseline | PASS | [] |
| rename-swap-rename-after-directory-2 | interrupts at cdc.rename.after_directory | PASS | failpoint cdc.rename.after_directory hit 2: aborting |
| rename-swap-rename-after-directory-2 | durable-before-restart:fault-cdc.rename.after_directory | PASS | {"checkpoints":[{"db_id":"db_7818109b987faa018353fd52b0677d27","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-2920","binlog_file":"mysql-bin.000019","binlog_pos":6125141,"poll_cursors_json":null,"updated_at":"2026-12-23T04:00:02.187333596+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_between","state":"streaming"},{"name":"bin_live","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-rename-after-directory-2 | churn:during-crash:cdc.rename.after_directory | PASS | commits=46→49 |
| rename-swap-rename-after-directory-2 | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-rename-after-directory-2 | converged:after-the-swap | PASS |  |
| rename-swap-rename-after-directory-2 | dlq:after-the-swap | PASS | [] |
| rename-swap-rename-after-directory-2 | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-rename-after-directory-2 | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=53; rolled_back=5 |
| rename-swap-rename-after-directory-2 | converged:after-recovery | PASS |  |
| rename-swap-rename-after-directory-2 | dlq:after-recovery | PASS | [] |
| rename-swap-rename-after-directory-2 | converged:after-live-writes | PASS |  |
| rename-swap-rename-after-directory-2 | dlq:after-live-writes | PASS | [] |
| rename-swap-rename-after-directory-2 | converged:after-second-restart | PASS |  |
| rename-swap-rename-after-directory-2 | dlq:after-second-restart | PASS | [] |
| rename-swap-rename-after-directory-2 | automatic:no-manual-repair-event | PASS |  |
| rename-swap-ddl-before-checkpoint | contract | PASS | crates/pintail-cdc/src/lib.rs: a rename read twice is applied once |
| rename-swap-ddl-before-checkpoint | converged:baseline | PASS |  |
| rename-swap-ddl-before-checkpoint | dlq:baseline | PASS | [] |
| rename-swap-ddl-before-checkpoint | interrupts at cdc.ddl.before_checkpoint | PASS | failpoint cdc.ddl.before_checkpoint hit 1: aborting |
| rename-swap-ddl-before-checkpoint | durable-before-restart:fault-cdc.ddl.before_checkpoint | PASS | {"checkpoints":[{"db_id":"db_27a8151d24f3aa39b21602ae7e31f53c","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-3005","binlog_file":"mysql-bin.000019","binlog_pos":6205129,"poll_cursors_json":null,"updated_at":"2026-12-23T04:00:06.459035586+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_live","state":"streaming"},{"name":"bin_spare","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-ddl-before-checkpoint | churn:during-crash:cdc.ddl.before_checkpoint | PASS | commits=44→46 |
| rename-swap-ddl-before-checkpoint | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-ddl-before-checkpoint | converged:after-the-swap | PASS |  |
| rename-swap-ddl-before-checkpoint | dlq:after-the-swap | PASS | [] |
| rename-swap-ddl-before-checkpoint | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-ddl-before-checkpoint | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=50; rolled_back=5 |
| rename-swap-ddl-before-checkpoint | converged:after-recovery | PASS |  |
| rename-swap-ddl-before-checkpoint | dlq:after-recovery | PASS | [] |
| rename-swap-ddl-before-checkpoint | converged:after-live-writes | PASS |  |
| rename-swap-ddl-before-checkpoint | dlq:after-live-writes | PASS | [] |
| rename-swap-ddl-before-checkpoint | converged:after-second-restart | PASS |  |
| rename-swap-ddl-before-checkpoint | dlq:after-second-restart | PASS | [] |
| rename-swap-ddl-before-checkpoint | automatic:no-manual-repair-event | PASS |  |
| new-table-snapshot-chunk-after-ingest | contract | PASS | crates/pintail-cdc/src/lib.rs: a new table is whole only behind its fence, and never goes on from an earlier copy |
| new-table-snapshot-chunk-after-ingest | converged:baseline | PASS |  |
| new-table-snapshot-chunk-after-ingest | dlq:baseline | PASS | [] |
| new-table-snapshot-chunk-after-ingest | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 1: aborting |
| new-table-snapshot-chunk-after-ingest | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_75d943633e92822149fe6b8748406c10","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-3079","binlog_file":"mysql-bin.000019","binlog_pos":6274730,"poll_cursors_json":null,"updated_at":"2026-12-23T04:00:09.762350768+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"},{"name":"loose","state":"snapshotting"}]} |
| new-table-snapshot-chunk-after-ingest | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=46→48 |
| new-table-snapshot-chunk-after-ingest | converged:after-the-copy | PASS |  |
| new-table-snapshot-chunk-after-ingest | dlq:after-the-copy | PASS | [] |
| new-table-snapshot-chunk-after-ingest | tables:only-the-sources:after-the-copy | PASS | accounts,audit,ledger,loose |
| new-table-snapshot-chunk-after-ingest | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=53; rolled_back=5 |
| new-table-snapshot-chunk-after-ingest | converged:after-recovery | PASS |  |
| new-table-snapshot-chunk-after-ingest | dlq:after-recovery | PASS | [] |
| new-table-snapshot-chunk-after-ingest | converged:after-live-writes | PASS |  |
| new-table-snapshot-chunk-after-ingest | dlq:after-live-writes | PASS | [] |
| new-table-snapshot-chunk-after-ingest | converged:after-second-restart | PASS |  |
| new-table-snapshot-chunk-after-ingest | dlq:after-second-restart | PASS | [] |
| new-table-snapshot-chunk-after-ingest | automatic:no-manual-repair-event | PASS |  |
| new-table-snapshot-table-before-complete | contract | PASS | crates/pintail-cdc/src/lib.rs: a new table is whole only behind its fence, and never goes on from an earlier copy |
| new-table-snapshot-table-before-complete | converged:baseline | PASS |  |
| new-table-snapshot-table-before-complete | dlq:baseline | PASS | [] |
| new-table-snapshot-table-before-complete | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 1: aborting |
| new-table-snapshot-table-before-complete | durable-before-restart:fault-snapshot.table.before_complete | PASS | {"checkpoints":[{"db_id":"db_05916fa304893a03dc12318882671c62","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-3152","binlog_file":"mysql-bin.000019","binlog_pos":6350979,"poll_cursors_json":null,"updated_at":"2026-12-23T04:00:13.566336725+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"},{"name":"loose","state":"snapshotting"}]} |
| new-table-snapshot-table-before-complete | churn:during-crash:snapshot.table.before_complete | PASS | commits=47→50 |
| new-table-snapshot-table-before-complete | converged:after-the-copy | PASS |  |
| new-table-snapshot-table-before-complete | dlq:after-the-copy | PASS | [] |
| new-table-snapshot-table-before-complete | tables:only-the-sources:after-the-copy | PASS | accounts,audit,ledger,loose |
| new-table-snapshot-table-before-complete | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=53; rolled_back=5 |
| new-table-snapshot-table-before-complete | converged:after-recovery | PASS |  |
| new-table-snapshot-table-before-complete | dlq:after-recovery | PASS | [] |
| new-table-snapshot-table-before-complete | converged:after-live-writes | PASS |  |
| new-table-snapshot-table-before-complete | dlq:after-live-writes | PASS | [] |
| new-table-snapshot-table-before-complete | converged:after-second-restart | PASS |  |
| new-table-snapshot-table-before-complete | dlq:after-second-restart | PASS | [] |
| new-table-snapshot-table-before-complete | automatic:no-manual-repair-event | PASS |  |
| new-table-cdc-create-after-copy | contract | PASS | crates/pintail-cdc/src/lib.rs: a new table is whole only behind its fence, and never goes on from an earlier copy |
| new-table-cdc-create-after-copy | converged:baseline | PASS |  |
| new-table-cdc-create-after-copy | dlq:baseline | PASS | [] |
| new-table-cdc-create-after-copy | interrupts at cdc.create.after_copy | PASS | failpoint cdc.create.after_copy hit 1: aborting |
| new-table-cdc-create-after-copy | durable-before-restart:fault-cdc.create.after_copy | PASS | {"checkpoints":[{"db_id":"db_5e92d583a12bb04517078a7687b4e3ad","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-3224","binlog_file":"mysql-bin.000019","binlog_pos":6425973,"poll_cursors_json":null,"updated_at":"2026-12-23T04:00:17.597455377+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"},{"name":"loose","state":"snapshotting"}]} |
| new-table-cdc-create-after-copy | churn:during-crash:cdc.create.after_copy | PASS | commits=49→52 |
| new-table-cdc-create-after-copy | converged:after-the-copy | PASS |  |
| new-table-cdc-create-after-copy | dlq:after-the-copy | PASS | [] |
| new-table-cdc-create-after-copy | tables:only-the-sources:after-the-copy | PASS | accounts,audit,ledger,loose |
| new-table-cdc-create-after-copy | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=54; rolled_back=6 |
| new-table-cdc-create-after-copy | converged:after-recovery | PASS |  |
| new-table-cdc-create-after-copy | dlq:after-recovery | PASS | [] |
| new-table-cdc-create-after-copy | converged:after-live-writes | PASS |  |
| new-table-cdc-create-after-copy | dlq:after-live-writes | PASS | [] |
| new-table-cdc-create-after-copy | converged:after-second-restart | PASS |  |
| new-table-cdc-create-after-copy | dlq:after-second-restart | PASS | [] |
| new-table-cdc-create-after-copy | automatic:no-manual-repair-event | PASS |  |
| new-table-cdc-ddl-before-checkpoint | contract | PASS | crates/pintail-cdc/src/lib.rs: a new table is whole only behind its fence, and never goes on from an earlier copy |
| new-table-cdc-ddl-before-checkpoint | converged:baseline | PASS |  |
| new-table-cdc-ddl-before-checkpoint | dlq:baseline | PASS | [] |
| new-table-cdc-ddl-before-checkpoint | interrupts at cdc.ddl.before_checkpoint | PASS | failpoint cdc.ddl.before_checkpoint hit 1: aborting |
| new-table-cdc-ddl-before-checkpoint | durable-before-restart:fault-cdc.ddl.before_checkpoint | PASS | {"checkpoints":[{"db_id":"db_400342e0074f1ebd52d774467cf26d83","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-3295","binlog_file":"mysql-bin.000019","binlog_pos":6497736,"poll_cursors_json":null,"updated_at":"2026-12-23T04:00:22.275150421+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"},{"name":"loose","state":"streaming"}]} |
| new-table-cdc-ddl-before-checkpoint | churn:during-crash:cdc.ddl.before_checkpoint | PASS | commits=51→54 |
| new-table-cdc-ddl-before-checkpoint | converged:after-the-copy | PASS |  |
| new-table-cdc-ddl-before-checkpoint | dlq:after-the-copy | PASS | [] |
| new-table-cdc-ddl-before-checkpoint | tables:only-the-sources:after-the-copy | PASS | accounts,audit,ledger,loose |
| new-table-cdc-ddl-before-checkpoint | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=57; rolled_back=6 |
| new-table-cdc-ddl-before-checkpoint | converged:after-recovery | PASS |  |
| new-table-cdc-ddl-before-checkpoint | dlq:after-recovery | PASS | [] |
| new-table-cdc-ddl-before-checkpoint | converged:after-live-writes | PASS |  |
| new-table-cdc-ddl-before-checkpoint | dlq:after-live-writes | PASS | [] |
| new-table-cdc-ddl-before-checkpoint | converged:after-second-restart | PASS |  |
| new-table-cdc-ddl-before-checkpoint | dlq:after-second-restart | PASS | [] |
| new-table-cdc-ddl-before-checkpoint | automatic:no-manual-repair-event | PASS |  |
| new-table-copy-cancelled-by-resync | contract | PASS | crates/pintail-cdc/src/lib.rs: a new table never goes on from an earlier copy |
| new-table-copy-cancelled-by-resync | converged:baseline | PASS |  |
| new-table-copy-cancelled-by-resync | dlq:baseline | PASS | [] |
| new-table-copy-cancelled-by-resync | copy:starts-from-nothing | PASS | pintail snapshot table start db=db_37e4d225031b865a8226788457b5914f table=fresh completed_chunks=0 rows_in_store=0 |
| new-table-copy-cancelled-by-resync | converged:after-the-copy | PASS |  |
| new-table-copy-cancelled-by-resync | dlq:after-the-copy | PASS | [] |
| new-table-copy-cancelled-by-resync | tables:only-the-sources:after-the-copy | PASS | accounts,audit,fresh,ledger |
| new-table-copy-cancelled-by-resync | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=291; rolled_back=32 |
| new-table-copy-cancelled-by-resync | converged:after-recovery | PASS |  |
| new-table-copy-cancelled-by-resync | dlq:after-recovery | PASS | [] |
| new-table-copy-cancelled-by-resync | converged:after-live-writes | PASS |  |
| new-table-copy-cancelled-by-resync | dlq:after-live-writes | PASS | [] |
| new-table-copy-cancelled-by-resync | converged:after-second-restart | PASS |  |
| new-table-copy-cancelled-by-resync | dlq:after-second-restart | PASS | [] |
| new-table-copy-cancelled-by-resync | automatic:no-manual-repair-event | PASS |  |
| new-table-copy-cancelled-by-backup | contract | PASS | crates/pintail-cdc/src/lib.rs: a new table never goes on from an earlier copy |
| new-table-copy-cancelled-by-backup | converged:baseline | PASS |  |
| new-table-copy-cancelled-by-backup | dlq:baseline | PASS | [] |
| new-table-copy-cancelled-by-backup | backup:refused-after-it-took-the-slot | PASS | Error: /api/databases/db_4b8bb5819de8569112d0a8fd4991a2a8/backups: HTTP 409: {"error":"configure a backup destination before starting a backup"} |
| new-table-copy-cancelled-by-backup | copy:starts-from-nothing | PASS | pintail snapshot table start db=db_4b8bb5819de8569112d0a8fd4991a2a8 table=fresh completed_chunks=0 rows_in_store=0 |
| new-table-copy-cancelled-by-backup | converged:after-the-copy | PASS |  |
| new-table-copy-cancelled-by-backup | dlq:after-the-copy | PASS | [] |
| new-table-copy-cancelled-by-backup | tables:only-the-sources:after-the-copy | PASS | accounts,audit,fresh,ledger |
| new-table-copy-cancelled-by-backup | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=270; rolled_back=30 |
| new-table-copy-cancelled-by-backup | converged:after-recovery | PASS |  |
| new-table-copy-cancelled-by-backup | dlq:after-recovery | PASS | [] |
| new-table-copy-cancelled-by-backup | converged:after-live-writes | PASS |  |
| new-table-copy-cancelled-by-backup | dlq:after-live-writes | PASS | [] |
| new-table-copy-cancelled-by-backup | converged:after-second-restart | PASS |  |
| new-table-copy-cancelled-by-backup | dlq:after-second-restart | PASS | [] |
| new-table-copy-cancelled-by-backup | automatic:no-manual-repair-event | PASS |  |
| staged-table-copy-cancelled | contract | PASS | crates/pintail-cdc/src/lib.rs: a table is whole only when its own copy ended |
| staged-table-copy-cancelled | converged:baseline | PASS |  |
| staged-table-copy-cancelled | dlq:baseline | PASS | [] |
| staged-table-copy-cancelled | converged:after-the-copy | PASS |  |
| staged-table-copy-cancelled | dlq:after-the-copy | PASS | [] |
| staged-table-copy-cancelled | tables:only-the-sources:after-the-copy | PASS | accounts,audit,fresh,ledger |
| staged-table-copy-cancelled | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=262; rolled_back=29 |
| staged-table-copy-cancelled | converged:after-recovery | PASS |  |
| staged-table-copy-cancelled | dlq:after-recovery | PASS | [] |
| staged-table-copy-cancelled | converged:after-live-writes | PASS |  |
| staged-table-copy-cancelled | dlq:after-live-writes | PASS | [] |
| staged-table-copy-cancelled | converged:after-second-restart | PASS |  |
| staged-table-copy-cancelled | dlq:after-second-restart | PASS | [] |
| staged-table-copy-cancelled | automatic:no-manual-repair-event | PASS |  |
| truncated-before-a-resync | contract | PASS | crates/pintail-cdc/src/lib.rs: a statement the copy was made after is not applied to it |
| truncated-before-a-resync | converged:baseline | PASS |  |
| truncated-before-a-resync | dlq:baseline | PASS | [] |
| truncated-before-a-resync | converged:after-the-truncate | PASS |  |
| truncated-before-a-resync | dlq:after-the-truncate | PASS | [] |
| truncated-before-a-resync | tables:only-the-sources:after-the-truncate | PASS | accounts,audit,ledger,refilled |
| truncated-before-a-resync | refilled:every-row | PASS |  |
| truncated-before-a-resync | refilled:same-process | PASS |  |
| truncated-before-a-resync | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=16; rolled_back=1 |
| truncated-before-a-resync | converged:after-recovery | PASS |  |
| truncated-before-a-resync | dlq:after-recovery | PASS | [] |
| truncated-before-a-resync | converged:after-live-writes | PASS |  |
| truncated-before-a-resync | dlq:after-live-writes | PASS | [] |
| truncated-before-a-resync | converged:after-second-restart | PASS |  |
| truncated-before-a-resync | dlq:after-second-restart | PASS | [] |
| truncated-before-a-resync | automatic:no-manual-repair-event | PASS |  |
| truncated-before-a-partial-snapshot | contract | PASS | crates/pintail-cdc/src/lib.rs: a statement the copy was made after is not applied to it |
| truncated-before-a-partial-snapshot | converged:baseline | PASS |  |
| truncated-before-a-partial-snapshot | dlq:baseline | PASS | [] |
| truncated-before-a-partial-snapshot | converged:after-the-truncate | PASS |  |
| truncated-before-a-partial-snapshot | dlq:after-the-truncate | PASS | [] |
| truncated-before-a-partial-snapshot | tables:only-the-sources:after-the-truncate | PASS | accounts,audit,ledger,refilled |
| truncated-before-a-partial-snapshot | refilled:every-row | PASS |  |
| truncated-before-a-partial-snapshot | refilled:same-process | PASS |  |
| truncated-before-a-partial-snapshot | refilled:by-a-partial-snapshot | PASS |  |
| truncated-before-a-partial-snapshot | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=306; rolled_back=33 |
| truncated-before-a-partial-snapshot | converged:after-recovery | PASS |  |
| truncated-before-a-partial-snapshot | dlq:after-recovery | PASS | [] |
| truncated-before-a-partial-snapshot | converged:after-live-writes | PASS |  |
| truncated-before-a-partial-snapshot | dlq:after-live-writes | PASS | [] |
| truncated-before-a-partial-snapshot | converged:after-second-restart | PASS |  |
| truncated-before-a-partial-snapshot | dlq:after-second-restart | PASS | [] |
| truncated-before-a-partial-snapshot | automatic:no-manual-repair-event | PASS |  |
| recopy-altered-before-its-lock | contract | PASS | crates/pintail-snapshot/src/lib.rs: a copy is of the table that was probed |
| recopy-altered-before-its-lock | converged:baseline | PASS |  |
| recopy-altered-before-its-lock | dlq:baseline | PASS | [] |
| recopy-altered-before-its-lock | converged:after-the-recopy | PASS |  |
| recopy-altered-before-its-lock | dlq:after-the-recopy | PASS | [] |
| recopy-altered-before-its-lock | tables:only-the-sources:after-the-recopy | PASS | accounts,audit,graded,ledger |
| recopy-altered-before-its-lock | diagnostic:the table changed after it was probed for this copy | PASS | pintail snapshot table failed db=db_c254db8b997e55d79e89d649a476ed04 table=graded flagged for resync: the table changed after it was probed for this copy: its columns, keys or foreign keys are not the ones that were probed |
| recopy-altered-before-its-lock | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=14; rolled_back=1 |
| recopy-altered-before-its-lock | converged:after-recovery | PASS |  |
| recopy-altered-before-its-lock | dlq:after-recovery | PASS | [] |
| recopy-altered-before-its-lock | converged:after-live-writes | PASS |  |
| recopy-altered-before-its-lock | dlq:after-live-writes | PASS | [] |
| recopy-altered-before-its-lock | converged:after-second-restart | PASS |  |
| recopy-altered-before-its-lock | dlq:after-second-restart | PASS | [] |
| recopy-altered-before-its-lock | automatic:no-manual-repair-event | PASS |  |
| new-table-altered-before-its-lock | contract | PASS | crates/pintail-snapshot/src/lib.rs: a copy is of the table that was probed |
| new-table-altered-before-its-lock | converged:baseline | PASS |  |
| new-table-altered-before-its-lock | dlq:baseline | PASS | [] |
| new-table-altered-before-its-lock | converged:after-the-copy | PASS |  |
| new-table-altered-before-its-lock | dlq:after-the-copy | PASS | [] |
| new-table-altered-before-its-lock | tables:only-the-sources:after-the-copy | PASS | accounts,audit,fresh,ledger |
| new-table-altered-before-its-lock | diagnostic:the table changed after it was probed for this copy | PASS | pintail snapshot table failed db=db_4899dbbf269230626654dce7c64a367d table=fresh flagged for resync: the table changed after it was probed for this copy: its columns, keys or foreign keys are not the ones that were probed |
| new-table-altered-before-its-lock | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=13; rolled_back=1 |
| new-table-altered-before-its-lock | converged:after-recovery | PASS |  |
| new-table-altered-before-its-lock | dlq:after-recovery | PASS | [] |
| new-table-altered-before-its-lock | converged:after-live-writes | PASS |  |
| new-table-altered-before-its-lock | dlq:after-live-writes | PASS | [] |
| new-table-altered-before-its-lock | converged:after-second-restart | PASS |  |
| new-table-altered-before-its-lock | dlq:after-second-restart | PASS | [] |
| new-table-altered-before-its-lock | automatic:no-manual-repair-event | PASS |  |
| new-table-swapped-before-its-lock | contract | PASS | crates/pintail-snapshot/src/lib.rs: a name read late is another table when the stream finds its rename |
| new-table-swapped-before-its-lock | converged:baseline | PASS |  |
| new-table-swapped-before-its-lock | dlq:baseline | PASS | [] |
| new-table-swapped-before-its-lock | converged:after-the-copy | PASS |  |
| new-table-swapped-before-its-lock | dlq:after-the-copy | PASS | [] |
| new-table-swapped-before-its-lock | tables:only-the-sources:after-the-copy | PASS | accounts,audit,fresh,fresh_old,ledger |
| new-table-swapped-before-its-lock | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=13; rolled_back=1 |
| new-table-swapped-before-its-lock | converged:after-recovery | PASS |  |
| new-table-swapped-before-its-lock | dlq:after-recovery | PASS | [] |
| new-table-swapped-before-its-lock | converged:after-live-writes | PASS |  |
| new-table-swapped-before-its-lock | dlq:after-live-writes | PASS | [] |
| new-table-swapped-before-its-lock | converged:after-second-restart | PASS |  |
| new-table-swapped-before-its-lock | dlq:after-second-restart | PASS | [] |
| new-table-swapped-before-its-lock | automatic:no-manual-repair-event | PASS |  |
| first-copy-of-a-database-swapped-while-down | contract | PASS | crates/pintail-snapshot/src/lib.rs: a copy taken up again does not mix two tables |
| first-copy-of-a-database-swapped-while-down | converged:baseline | PASS |  |
| first-copy-of-a-database-swapped-while-down | dlq:baseline | PASS | [] |
| first-copy-of-a-database-swapped-while-down | converged:before-the-copy | PASS |  |
| first-copy-of-a-database-swapped-while-down | dlq:before-the-copy | PASS | [] |
| first-copy-of-a-database-swapped-while-down | converged:after-the-copy | PASS |  |
| first-copy-of-a-database-swapped-while-down | dlq:after-the-copy | PASS | [] |
| first-copy-of-a-database-swapped-while-down | tables:retired:fresh_new:after-the-copy | PASS | {"name":"fresh_new","state":"excluded","rows":0,"completed_chunks":0,"total_chunks":0,"last_error":"the source no longer has this table"} |
| first-copy-of-a-database-swapped-while-down | tables:only-the-sources:after-the-copy | PASS | accounts,audit,fresh,fresh_old,ledger |
| first-copy-of-a-database-swapped-while-down | copy:starts-from-nothing | PASS | pintail snapshot table start db=db_ecc84c21de961affda4d504afa8d1ea4 table=ledger completed_chunks=0 rows_in_store=0 |
| first-copy-of-a-database-swapped-while-down | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=14; rolled_back=1 |
| first-copy-of-a-database-swapped-while-down | converged:after-recovery | PASS |  |
| first-copy-of-a-database-swapped-while-down | dlq:after-recovery | PASS | [] |
| first-copy-of-a-database-swapped-while-down | converged:after-live-writes | PASS |  |
| first-copy-of-a-database-swapped-while-down | dlq:after-live-writes | PASS | [] |
| first-copy-of-a-database-swapped-while-down | converged:after-second-restart | PASS |  |
| first-copy-of-a-database-swapped-while-down | dlq:after-second-restart | PASS | [] |
| first-copy-of-a-database-swapped-while-down | automatic:no-manual-repair-event | PASS |  |
| first-copy-of-a-new-table-swapped-while-down | contract | PASS | crates/pintail-snapshot/src/lib.rs: a copy taken up again does not mix two tables |
| first-copy-of-a-new-table-swapped-while-down | converged:baseline | PASS |  |
| first-copy-of-a-new-table-swapped-while-down | dlq:baseline | PASS | [] |
| first-copy-of-a-new-table-swapped-while-down | converged:before-the-copy | PASS |  |
| first-copy-of-a-new-table-swapped-while-down | dlq:before-the-copy | PASS | [] |
| first-copy-of-a-new-table-swapped-while-down | converged:after-the-copy | PASS |  |
| first-copy-of-a-new-table-swapped-while-down | dlq:after-the-copy | PASS | [] |
| first-copy-of-a-new-table-swapped-while-down | tables:only-the-sources:after-the-copy | PASS | accounts,audit,fresh,fresh_old,ledger |
| first-copy-of-a-new-table-swapped-while-down | copy:starts-from-nothing | PASS | pintail snapshot table start db=db_1ab4b1f3c6b09daf4080f0330eded4e5 table=fresh_old completed_chunks=0 rows_in_store=0 |
| first-copy-of-a-new-table-swapped-while-down | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=10; rolled_back=1 |
| first-copy-of-a-new-table-swapped-while-down | converged:after-recovery | PASS |  |
| first-copy-of-a-new-table-swapped-while-down | dlq:after-recovery | PASS | [] |
| first-copy-of-a-new-table-swapped-while-down | converged:after-live-writes | PASS |  |
| first-copy-of-a-new-table-swapped-while-down | dlq:after-live-writes | PASS | [] |
| first-copy-of-a-new-table-swapped-while-down | converged:after-second-restart | PASS |  |
| first-copy-of-a-new-table-swapped-while-down | dlq:after-second-restart | PASS | [] |
| first-copy-of-a-new-table-swapped-while-down | automatic:no-manual-repair-event | PASS |  |
| names-rotated-while-down | contract | PASS | crates/pintail-cdc/src/fence.rs: a copy belongs to a name, and holds what the source did to that name |
| names-rotated-while-down | converged:baseline | PASS |  |
| names-rotated-while-down | dlq:baseline | PASS | [] |
| names-rotated-while-down | converged:after-the-rotation | PASS |  |
| names-rotated-while-down | dlq:after-the-rotation | PASS | [] |
| names-rotated-while-down | tables:only-the-sources:after-the-rotation | PASS | accounts,audit,bin_live,bin_spare,ledger,trail,trail_1,trail_2 |
| names-rotated-while-down | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=16; rolled_back=1 |
| names-rotated-while-down | converged:after-recovery | PASS |  |
| names-rotated-while-down | dlq:after-recovery | PASS | [] |
| names-rotated-while-down | converged:after-live-writes | PASS |  |
| names-rotated-while-down | dlq:after-live-writes | PASS | [] |
| names-rotated-while-down | converged:after-second-restart | PASS |  |
| names-rotated-while-down | dlq:after-second-restart | PASS | [] |
| names-rotated-while-down | automatic:no-manual-repair-event | PASS |  |
| renumbered-binlogs-quiet-table | contract | PASS | crates/pintail-cdc/src/fence.rs: a fence goes once the checkpoint has passed it |
| renumbered-binlogs-quiet-table | converged:baseline | PASS |  |
| renumbered-binlogs-quiet-table | dlq:baseline | PASS | [] |
| renumbered-binlogs-quiet-table | converged:before-renumber | PASS |  |
| renumbered-binlogs-quiet-table | dlq:before-renumber | PASS | [] |
| renumbered-binlogs-quiet-table | converged:after-renumber | PASS |  |
| renumbered-binlogs-quiet-table | dlq:after-renumber | PASS | [] |
| renumbered-binlogs-quiet-table | tables:only-the-sources:after-renumber | PASS | accounts,audit,ledger,quiet |
| renumbered-binlogs-quiet-table | no-diagnostic:cdc\.resnapshot | PASS |  |
| renumbered-binlogs-quiet-table | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=16; rolled_back=1 |
| renumbered-binlogs-quiet-table | converged:after-recovery | PASS |  |
| renumbered-binlogs-quiet-table | dlq:after-recovery | PASS | [] |
| renumbered-binlogs-quiet-table | converged:after-live-writes | PASS |  |
| renumbered-binlogs-quiet-table | dlq:after-live-writes | PASS | [] |
| renumbered-binlogs-quiet-table | converged:after-second-restart | PASS |  |
| renumbered-binlogs-quiet-table | dlq:after-second-restart | PASS | [] |
| renumbered-binlogs-quiet-table | automatic:no-manual-repair-event | PASS |  |
| poll-after-ingest | contract | PASS | crates/pintail-poll/src/lib.rs: run_poll_cycle durability |
| poll-after-ingest | converged:baseline | PASS |  |
| poll-after-ingest | dlq:baseline | PASS | [] |
| poll-after-ingest | durable-before-restart:poll-strategies | PASS | {"checkpoints":[{"db_id":"db_35565a38544a64bc9dd2011f81cea099","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:01:58.580937855+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-after-ingest | poll:cursor-strategy | PASS |  |
| poll-after-ingest | poll:checksum-strategy | PASS |  |
| poll-after-ingest | poll:keyless-fixture | PASS |  |
| poll-after-ingest | interrupts at poll.after_ingest | PASS | failpoint poll.after_ingest hit 3: aborting |
| poll-after-ingest | durable-before-restart:fault-poll.after_ingest | PASS | {"checkpoints":[{"db_id":"db_35565a38544a64bc9dd2011f81cea099","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:01:58.726296486+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-after-ingest | churn:during-crash:poll.after_ingest | PASS | commits=45→48 |
| poll-after-ingest | durable-before-restart:poll-interrupted | PASS | {"checkpoints":[{"db_id":"db_35565a38544a64bc9dd2011f81cea099","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:01:58.726296486+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-after-ingest | poll:retains-durable-poll-state | PASS |  |
| poll-after-ingest | poll:interrupted-table-state-is-old | PASS | ledger |
| poll-after-ingest | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=51; rolled_back=5 |
| poll-after-ingest | converged:after-recovery | PASS |  |
| poll-after-ingest | dlq:after-recovery | PASS | [] |
| poll-after-ingest | converged:after-live-writes | PASS |  |
| poll-after-ingest | dlq:after-live-writes | PASS | [] |
| poll-after-ingest | converged:after-second-restart | PASS |  |
| poll-after-ingest | dlq:after-second-restart | PASS | [] |
| poll-after-ingest | automatic:no-manual-repair-event | PASS |  |
| poll-before-state-commit | contract | PASS | crates/pintail-poll/src/lib.rs: run_poll_cycle durability |
| poll-before-state-commit | converged:baseline | PASS |  |
| poll-before-state-commit | dlq:baseline | PASS | [] |
| poll-before-state-commit | durable-before-restart:poll-strategies | PASS | {"checkpoints":[{"db_id":"db_78557e7029a64e2e7d9d636f514e7731","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:02:04.919284980+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-before-state-commit | poll:cursor-strategy | PASS |  |
| poll-before-state-commit | poll:checksum-strategy | PASS |  |
| poll-before-state-commit | poll:keyless-fixture | PASS |  |
| poll-before-state-commit | interrupts at poll.before_state_commit | PASS | failpoint poll.before_state_commit hit 3: aborting |
| poll-before-state-commit | durable-before-restart:fault-poll.before_state_commit | PASS | {"checkpoints":[{"db_id":"db_78557e7029a64e2e7d9d636f514e7731","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:02:05.037872677+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-before-state-commit | churn:during-crash:poll.before_state_commit | PASS | commits=45→48 |
| poll-before-state-commit | durable-before-restart:poll-interrupted | PASS | {"checkpoints":[{"db_id":"db_78557e7029a64e2e7d9d636f514e7731","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:02:05.037872677+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-before-state-commit | poll:retains-durable-poll-state | PASS |  |
| poll-before-state-commit | poll:interrupted-table-state-is-old | PASS | ledger |
| poll-before-state-commit | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=51; rolled_back=5 |
| poll-before-state-commit | converged:after-recovery | PASS |  |
| poll-before-state-commit | dlq:after-recovery | PASS | [] |
| poll-before-state-commit | converged:after-live-writes | PASS |  |
| poll-before-state-commit | dlq:after-live-writes | PASS | [] |
| poll-before-state-commit | converged:after-second-restart | PASS |  |
| poll-before-state-commit | dlq:after-second-restart | PASS | [] |
| poll-before-state-commit | automatic:no-manual-repair-event | PASS |  |
| poll-append-after-reset | contract | PASS | crates/pintail-poll/src/lib.rs: run_poll_cycle durability |
| poll-append-after-reset | converged:baseline | PASS |  |
| poll-append-after-reset | dlq:baseline | PASS | [] |
| poll-append-after-reset | durable-before-restart:poll-strategies | PASS | {"checkpoints":[{"db_id":"db_0ffdf95f84e9119cc2c8a1d91430b414","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:02:10.723938441+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-append-after-reset | poll:cursor-strategy | PASS |  |
| poll-append-after-reset | poll:checksum-strategy | PASS |  |
| poll-append-after-reset | poll:keyless-fixture | PASS |  |
| poll-append-after-reset | interrupts at poll.append.after_reset | PASS | failpoint poll.append.after_reset hit 1: aborting |
| poll-append-after-reset | durable-before-restart:fault-poll.append.after_reset | PASS | {"checkpoints":[{"db_id":"db_0ffdf95f84e9119cc2c8a1d91430b414","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:02:11.049578722+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-append-after-reset | churn:during-crash:poll.append.after_reset | PASS | commits=49→52 |
| poll-append-after-reset | durable-before-restart:poll-interrupted | PASS | {"checkpoints":[{"db_id":"db_0ffdf95f84e9119cc2c8a1d91430b414","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:02:11.049578722+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-append-after-reset | poll:retains-durable-poll-state | PASS |  |
| poll-append-after-reset | poll:interrupted-table-state-is-old | PASS | audit |
| poll-append-after-reset | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=54; rolled_back=6 |
| poll-append-after-reset | converged:after-recovery | PASS |  |
| poll-append-after-reset | dlq:after-recovery | PASS | [] |
| poll-append-after-reset | converged:after-live-writes | PASS |  |
| poll-append-after-reset | dlq:after-live-writes | PASS | [] |
| poll-append-after-reset | converged:after-second-restart | PASS |  |
| poll-append-after-reset | dlq:after-second-restart | PASS | [] |
| poll-append-after-reset | automatic:no-manual-repair-event | PASS |  |
| poll-checksum-before-chunk-commit | contract | PASS | crates/pintail-poll/src/lib.rs: run_poll_cycle durability |
| poll-checksum-before-chunk-commit | converged:baseline | PASS |  |
| poll-checksum-before-chunk-commit | dlq:baseline | PASS | [] |
| poll-checksum-before-chunk-commit | durable-before-restart:poll-strategies | PASS | {"checkpoints":[{"db_id":"db_6894f9db8e3153093547632e14499e95","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:02:16.565994993+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-checksum-before-chunk-commit | poll:cursor-strategy | PASS |  |
| poll-checksum-before-chunk-commit | poll:checksum-strategy | PASS |  |
| poll-checksum-before-chunk-commit | poll:keyless-fixture | PASS |  |
| poll-checksum-before-chunk-commit | interrupts at poll.checksum.before_chunk_commit | PASS | failpoint poll.checksum.before_chunk_commit hit 1: aborting |
| poll-checksum-before-chunk-commit | durable-before-restart:fault-poll.checksum.before_chunk_commit | PASS | {"checkpoints":[{"db_id":"db_6894f9db8e3153093547632e14499e95","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:02:16.688949552+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-checksum-before-chunk-commit | churn:during-crash:poll.checksum.before_chunk_commit | PASS | commits=45→47 |
| poll-checksum-before-chunk-commit | durable-before-restart:poll-interrupted | PASS | {"checkpoints":[{"db_id":"db_6894f9db8e3153093547632e14499e95","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:02:16.688949552+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-checksum-before-chunk-commit | poll:retains-durable-poll-state | PASS |  |
| poll-checksum-before-chunk-commit | poll:interrupted-table-state-is-old | PASS | ledger |
| poll-checksum-before-chunk-commit | poll:chunk-journal-is-old | PASS |  |
| poll-checksum-before-chunk-commit | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=51; rolled_back=5 |
| poll-checksum-before-chunk-commit | converged:after-recovery | PASS |  |
| poll-checksum-before-chunk-commit | dlq:after-recovery | PASS | [] |
| poll-checksum-before-chunk-commit | converged:after-live-writes | PASS |  |
| poll-checksum-before-chunk-commit | dlq:after-live-writes | PASS | [] |
| poll-checksum-before-chunk-commit | converged:after-second-restart | PASS |  |
| poll-checksum-before-chunk-commit | dlq:after-second-restart | PASS | [] |
| poll-checksum-before-chunk-commit | automatic:no-manual-repair-event | PASS |  |
| poll-delete-before-reconcile | contract | PASS | crates/pintail-api/src/supervisor.rs: a cursor pass does not prove a table current |
| poll-delete-before-reconcile | converged:baseline | PASS |  |
| poll-delete-before-reconcile | dlq:baseline | PASS | [] |
| poll-delete-before-reconcile | poll:stale-row-witnessed | PASS | 70 samples |
| poll-delete-before-reconcile | poll:stale-row-is-not-caught-up | PASS | 0/70:  |
| poll-delete-before-reconcile | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=10; rolled_back=1 |
| poll-delete-before-reconcile | converged:after-recovery | PASS |  |
| poll-delete-before-reconcile | dlq:after-recovery | PASS | [] |
| poll-delete-before-reconcile | converged:after-live-writes | PASS |  |
| poll-delete-before-reconcile | dlq:after-live-writes | PASS | [] |
| poll-delete-before-reconcile | converged:after-second-restart | PASS |  |
| poll-delete-before-reconcile | dlq:after-second-restart | PASS | [] |
| poll-delete-before-reconcile | automatic:no-manual-repair-event | PASS |  |
| poll-table-dropped-and-made-again | contract | PASS | crates/pintail-poll/src/lib.rs: a table the source no longer has does not stop the others |
| poll-table-dropped-and-made-again | converged:baseline | PASS |  |
| poll-table-dropped-and-made-again | dlq:baseline | PASS | [] |
| poll-table-dropped-and-made-again | converged:report | PASS |  |
| poll-table-dropped-and-made-again | dlq:report | PASS | [] |
| poll-table-dropped-and-made-again | poll:dropped-table-is-retired | PASS | excluded |
| poll-table-dropped-and-made-again | poll:dropped-table-keeps-its-rows | PASS | [["1"],["2"]] |
| poll-table-dropped-and-made-again | converged:report-made-again | PASS |  |
| poll-table-dropped-and-made-again | dlq:report-made-again | PASS | [] |
| poll-table-dropped-and-made-again | converged:report-followed | PASS |  |
| poll-table-dropped-and-made-again | dlq:report-followed | PASS | [] |
| poll-table-dropped-and-made-again | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=129; rolled_back=14 |
| poll-table-dropped-and-made-again | converged:after-recovery | PASS |  |
| poll-table-dropped-and-made-again | dlq:after-recovery | PASS | [] |
| poll-table-dropped-and-made-again | converged:after-live-writes | PASS |  |
| poll-table-dropped-and-made-again | dlq:after-live-writes | PASS | [] |
| poll-table-dropped-and-made-again | converged:after-second-restart | PASS |  |
| poll-table-dropped-and-made-again | dlq:after-second-restart | PASS | [] |
| poll-table-dropped-and-made-again | automatic:no-manual-repair-event | PASS |  |
| poll-dropped-between-others | contract | PASS | crates/pintail-poll/src/lib.rs: a table the source no longer has does not stop the others |
| poll-dropped-between-others | converged:baseline | PASS |  |
| poll-dropped-between-others | dlq:baseline | PASS | [] |
| poll-dropped-between-others | converged:report | PASS |  |
| poll-dropped-between-others | dlq:report | PASS | [] |
| poll-dropped-between-others | poll:gone:no-cycle-failed | PASS |  |
| poll-dropped-between-others | poll:gone:retired | PASS | excluded |
| poll-dropped-between-others | poll:gone:not-served-after-the-probe-before-it | PASS | Error: unknown table rec_poll_dropped_between_others_e86d96.b_report |
| poll-dropped-between-others | poll:gone:not-served-after-a-probe | PASS | Error: unknown table rec_poll_dropped_between_others_e86d96.b_report |
| poll-dropped-between-others | poll:gone:stays-retired | PASS | excluded |
| poll-dropped-between-others | converged:removed | PASS |  |
| poll-dropped-between-others | dlq:removed | PASS | [] |
| poll-dropped-between-others | poll:gone:no-cycle-failed-later | PASS |  |
| poll-dropped-between-others | poll:gone:never-in-error | PASS | polling |
| poll-dropped-between-others | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=12; rolled_back=1 |
| poll-dropped-between-others | converged:after-recovery | PASS |  |
| poll-dropped-between-others | dlq:after-recovery | PASS | [] |
| poll-dropped-between-others | converged:after-live-writes | PASS |  |
| poll-dropped-between-others | dlq:after-live-writes | PASS | [] |
| poll-dropped-between-others | converged:after-second-restart | PASS |  |
| poll-dropped-between-others | dlq:after-second-restart | PASS | [] |
| poll-dropped-between-others | automatic:no-manual-repair-event | PASS |  |
| poll-dropped-between-others-copy-panics | contract | PASS | crates/pintail-poll/src/lib.rs: a table the source no longer has does not stop the others |
| poll-dropped-between-others-copy-panics | converged:baseline | PASS |  |
| poll-dropped-between-others-copy-panics | dlq:baseline | PASS | [] |
| poll-dropped-between-others-copy-panics | converged:report | PASS |  |
| poll-dropped-between-others-copy-panics | dlq:report | PASS | [] |
| poll-dropped-between-others-copy-panics | poll:gone:no-cycle-failed | PASS |  |
| poll-dropped-between-others-copy-panics | poll:gone:retired | PASS | excluded |
| poll-dropped-between-others-copy-panics | poll:gone:not-served-after-a-probe | PASS | Error: unknown table rec_poll_dropped_between_others_copy_panics_f9279b.b_report |
| poll-dropped-between-others-copy-panics | poll:gone:stays-retired | PASS | excluded |
| poll-dropped-between-others-copy-panics | converged:removed | PASS |  |
| poll-dropped-between-others-copy-panics | dlq:removed | PASS | [] |
| poll-dropped-between-others-copy-panics | poll:gone:no-cycle-failed-later | PASS |  |
| poll-dropped-between-others-copy-panics | poll:gone:never-in-error | PASS | polling |
| poll-dropped-between-others-copy-panics | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=13; rolled_back=1 |
| poll-dropped-between-others-copy-panics | converged:after-recovery | PASS |  |
| poll-dropped-between-others-copy-panics | dlq:after-recovery | PASS | [] |
| poll-dropped-between-others-copy-panics | converged:after-live-writes | PASS |  |
| poll-dropped-between-others-copy-panics | dlq:after-live-writes | PASS | [] |
| poll-dropped-between-others-copy-panics | converged:after-second-restart | PASS |  |
| poll-dropped-between-others-copy-panics | dlq:after-second-restart | PASS | [] |
| poll-dropped-between-others-copy-panics | automatic:no-manual-repair-event | PASS |  |
| poll-changes-seen-while-busy | contract | PASS | crates/pintail-api/src/supervisor.rs: a look at the source that no due reconciliation decides |
| poll-changes-seen-while-busy | converged:baseline | PASS |  |
| poll-changes-seen-while-busy | dlq:baseline | PASS | [] |
| poll-changes-seen-while-busy | poll:busy:added-column | PASS | 1 7,2 7 |
| poll-changes-seen-while-busy | poll:busy:made-again | PASS | 2 again,3 again; polling |
| poll-changes-seen-while-busy | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=524; rolled_back=58 |
| poll-changes-seen-while-busy | converged:after-recovery | PASS |  |
| poll-changes-seen-while-busy | dlq:after-recovery | PASS | [] |
| poll-changes-seen-while-busy | converged:after-live-writes | PASS |  |
| poll-changes-seen-while-busy | dlq:after-live-writes | PASS | [] |
| poll-changes-seen-while-busy | converged:after-second-restart | PASS |  |
| poll-changes-seen-while-busy | dlq:after-second-restart | PASS | [] |
| poll-changes-seen-while-busy | automatic:no-manual-repair-event | PASS |  |
| poll-paused-table-costs-nothing | contract | PASS | crates/pintail-api/src/supervisor.rs: only what is polled makes a reconciliation due |
| poll-paused-table-costs-nothing | converged:baseline | PASS |  |
| poll-paused-table-costs-nothing | dlq:baseline | PASS | [] |
| poll-paused-table-costs-nothing | poll:paused:probes-are-counted | PASS |  |
| poll-paused-table-costs-nothing | poll:paused:one-look-an-interval | PASS | 5 in 25.002 s |
| poll-paused-table-costs-nothing | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=966; rolled_back=107 |
| poll-paused-table-costs-nothing | converged:after-recovery | PASS |  |
| poll-paused-table-costs-nothing | dlq:after-recovery | PASS | [] |
| poll-paused-table-costs-nothing | converged:after-live-writes | PASS |  |
| poll-paused-table-costs-nothing | dlq:after-live-writes | PASS | [] |
| poll-paused-table-costs-nothing | converged:after-second-restart | PASS |  |
| poll-paused-table-costs-nothing | dlq:after-second-restart | PASS | [] |
| poll-paused-table-costs-nothing | automatic:no-manual-repair-event | PASS |  |
| poll-meta-commit-error | contract | PASS | crates/pintail-poll/src/lib.rs: atomic poll state |
| poll-meta-commit-error | converged:baseline | PASS |  |
| poll-meta-commit-error | dlq:baseline | PASS | [] |
| poll-meta-commit-error | interrupts at meta.before_commit | PASS | failpoint meta.before_commit hit 1: error |
| poll-meta-commit-error | metadata:error-visible | PASS |  |
| poll-meta-commit-error | metadata:retries-without-restart | PASS |  |
| poll-meta-commit-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=20; rolled_back=2 |
| poll-meta-commit-error | converged:after-recovery | PASS |  |
| poll-meta-commit-error | dlq:after-recovery | PASS | [] |
| poll-meta-commit-error | converged:after-live-writes | PASS |  |
| poll-meta-commit-error | dlq:after-live-writes | PASS | [] |
| poll-meta-commit-error | converged:after-second-restart | PASS |  |
| poll-meta-commit-error | dlq:after-second-restart | PASS | [] |
| poll-meta-commit-error | automatic:no-manual-repair-event | PASS |  |
| poll-timestamp-ties | contract | PASS | GOAL.md §9; docs/limitations.md DDL and polling |
| poll-timestamp-ties | converged:baseline | PASS |  |
| poll-timestamp-ties | dlq:baseline | PASS | [] |
| poll-timestamp-ties | ties:observed-cycle-0 | PASS |  |
| poll-timestamp-ties | ties:observed-cycle-1 | PASS |  |
| poll-timestamp-ties | ties:observed-cycle-2 | PASS |  |
| poll-timestamp-ties | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=13; rolled_back=1 |
| poll-timestamp-ties | converged:after-recovery | PASS |  |
| poll-timestamp-ties | dlq:after-recovery | PASS | [] |
| poll-timestamp-ties | converged:after-live-writes | PASS |  |
| poll-timestamp-ties | dlq:after-live-writes | PASS | [] |
| poll-timestamp-ties | converged:after-second-restart | PASS |  |
| poll-timestamp-ties | dlq:after-second-restart | PASS | [] |
| poll-timestamp-ties | automatic:no-manual-repair-event | PASS |  |
| poll-update-no-timestamp | contract | PASS | GOAL.md §9; docs/limitations.md DDL and polling |
| poll-update-no-timestamp | converged:baseline | PASS |  |
| poll-update-no-timestamp | dlq:baseline | PASS | [] |
| poll-update-no-timestamp | converged:before-unchanged-cursor | PASS |  |
| poll-update-no-timestamp | dlq:before-unchanged-cursor | PASS | [] |
| poll-update-no-timestamp | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=14; rolled_back=1 |
| poll-update-no-timestamp | converged:after-recovery | PASS |  |
| poll-update-no-timestamp | dlq:after-recovery | PASS | [] |
| poll-update-no-timestamp | converged:after-live-writes | PASS |  |
| poll-update-no-timestamp | dlq:after-live-writes | PASS | [] |
| poll-update-no-timestamp | converged:after-second-restart | PASS |  |
| poll-update-no-timestamp | dlq:after-second-restart | PASS | [] |
| poll-update-no-timestamp | automatic:no-manual-repair-event | PASS |  |
| poll-backdated-update | contract | PASS | GOAL.md §9; docs/limitations.md DDL and polling |
| poll-backdated-update | converged:baseline | PASS |  |
| poll-backdated-update | dlq:baseline | PASS | [] |
| poll-backdated-update | converged:before-backdated-cursor | PASS |  |
| poll-backdated-update | dlq:before-backdated-cursor | PASS | [] |
| poll-backdated-update | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=10; rolled_back=1 |
| poll-backdated-update | converged:after-recovery | PASS |  |
| poll-backdated-update | dlq:after-recovery | PASS | [] |
| poll-backdated-update | converged:after-live-writes | PASS |  |
| poll-backdated-update | dlq:after-live-writes | PASS | [] |
| poll-backdated-update | converged:after-second-restart | PASS |  |
| poll-backdated-update | dlq:after-second-restart | PASS | [] |
| poll-backdated-update | automatic:no-manual-repair-event | PASS |  |
| poll-delete-insert-neutral | contract | PASS | GOAL.md §9; docs/limitations.md DDL and polling |
| poll-delete-insert-neutral | converged:baseline | PASS |  |
| poll-delete-insert-neutral | dlq:baseline | PASS | [] |
| poll-delete-insert-neutral | converged:before-neutral-mutation | PASS |  |
| poll-delete-insert-neutral | dlq:before-neutral-mutation | PASS | [] |
| poll-delete-insert-neutral | neutral:mutation-during-pagination | PASS | SELECT `id`,`owner`,`balance`,`updated_at` FROM `rec_poll_delete_insert_neutral_466681`.`accounts` WHERE `updated_at` >= ? ORDER BY `updated_at`,`id` LIMIT 10000 OFFSET 10000 |
| poll-delete-insert-neutral | fixture:count-max-token-unchanged | PASS |  |
| poll-delete-insert-neutral | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=10; rolled_back=1 |
| poll-delete-insert-neutral | converged:after-recovery | PASS |  |
| poll-delete-insert-neutral | dlq:after-recovery | PASS | [] |
| poll-delete-insert-neutral | converged:after-live-writes | PASS |  |
| poll-delete-insert-neutral | dlq:after-live-writes | PASS | [] |
| poll-delete-insert-neutral | converged:after-second-restart | PASS |  |
| poll-delete-insert-neutral | dlq:after-second-restart | PASS | [] |
| poll-delete-insert-neutral | automatic:no-manual-repair-event | PASS |  |
| poll-keyless-dup-churn | contract | PASS | GOAL.md §9; docs/limitations.md DDL and polling |
| poll-keyless-dup-churn | converged:baseline | PASS |  |
| poll-keyless-dup-churn | dlq:baseline | PASS | [] |
| poll-keyless-dup-churn | converged:before-duplicate-delete | PASS |  |
| poll-keyless-dup-churn | dlq:before-duplicate-delete | PASS | [] |
| poll-keyless-dup-churn | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=14; rolled_back=1 |
| poll-keyless-dup-churn | converged:after-recovery | PASS |  |
| poll-keyless-dup-churn | dlq:after-recovery | PASS | [] |
| poll-keyless-dup-churn | converged:after-live-writes | PASS |  |
| poll-keyless-dup-churn | dlq:after-live-writes | PASS | [] |
| poll-keyless-dup-churn | converged:after-second-restart | PASS |  |
| poll-keyless-dup-churn | dlq:after-second-restart | PASS | [] |
| poll-keyless-dup-churn | automatic:no-manual-repair-event | PASS |  |
| outage-then-quarantine | contract | PASS | crates/pintail-api/src/outage.rs: caught up needs every table complete |
| outage-then-quarantine | converged:baseline | PASS |  |
| outage-then-quarantine | dlq:baseline | PASS | [] |
| outage-then-quarantine | interrupts at store.wal.append | PASS | failpoint store.wal.append hit 1: error |
| outage-then-quarantine | outage:quarantine-is-not-caught-up | PASS | pintail replication.recovered db=db_99dfd614029fa31fa3e49f3ea0bc3a38 the source is back after 0.5s; not known to be caught up, 1 table incomplete down_seconds=0.5 caught_up=false failed_cycles=2 incomplete_tables=1 checkpoint_age_seconds=0.6 |
| outage-then-quarantine | outage:quarantine-counts-tables | PASS | pintail replication.recovered db=db_99dfd614029fa31fa3e49f3ea0bc3a38 the source is back after 0.5s; not known to be caught up, 1 table incomplete down_seconds=0.5 caught_up=false failed_cycles=2 incomplete_tables=1 checkpoint_age_seconds=0.6 |
| outage-then-quarantine | outage:quarantine-run-is-not-completed | PASS | {"id":"run_de5e29dc83d3d646a755f033e3ae38f3","database_id":"db_99dfd614029fa31fa3e49f3ea0bc3a38","table":null,"kind":"cdc","status":"error","rows":0,"bytes":0,"duration_ms":34,"error":"table accounts was quarantined: CDC storage failed: append WAL record: failpoint store.wal.append (table accounts)","started_at":"2026-12-23T04:05:30.448302584+00:00"} |
| outage-then-quarantine | outage:quarantine-status | PASS | {"caught_up":false,"watermark":"unknown","unverified_tables":0,"incomplete_tables":1,"quarantined_tables":0,"awaiting_copy_tables":0,"copying_tables":1,"missing_tables":0,"paused_tables":0,"paused_stale_tables":0,"pending_repair_tables":0,"checkpoint_age_seconds":0.63262616,"last_cycle_seconds":0.064700957} |
| outage-then-quarantine | outage:no-early-catch-up | PASS |  |
| outage-then-quarantine | outage:caught-up-after-recopy | PASS | pintail replication.caught_up db=db_99dfd614029fa31fa3e49f3ea0bc3a38 replication caught up with the source and every table is complete 0.5s after the source was back complete_after_seconds=0.5 lag_peak_seconds=1.7 catchup_seconds=0.3 applied_transactions=32 |
| outage-then-quarantine | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=45; rolled_back=4 |
| outage-then-quarantine | converged:after-recovery | PASS |  |
| outage-then-quarantine | dlq:after-recovery | PASS | [] |
| outage-then-quarantine | converged:after-live-writes | PASS |  |
| outage-then-quarantine | dlq:after-live-writes | PASS | [] |
| outage-then-quarantine | converged:after-second-restart | PASS |  |
| outage-then-quarantine | dlq:after-second-restart | PASS | [] |
| outage-then-quarantine | automatic:no-manual-repair-event | PASS |  |
| outage-idle-source | contract | PASS | crates/pintail-api/src/outage.rs: an outage is not replication lag |
| outage-idle-source | converged:baseline | PASS |  |
| outage-idle-source | dlq:baseline | PASS | [] |
| outage-idle-source | converged:before-idle-outage | PASS |  |
| outage-idle-source | dlq:before-idle-outage | PASS | [] |
| outage-idle-source | outage:idle-down-measured | PASS | pintail replication.recovered db=db_b9edb5534fd3bfec4a270a594b0b0267 the source is back after 12.2s; caught up with the source down_seconds=12.2 caught_up=true failed_cycles=49 incomplete_tables=0 checkpoint_age_seconds=12.5 catchup_seconds=0.0 applied_transactions=0 |
| outage-idle-source | outage:idle-caught-up | PASS | pintail replication.recovered db=db_b9edb5534fd3bfec4a270a594b0b0267 the source is back after 12.2s; caught up with the source down_seconds=12.2 caught_up=true failed_cycles=49 incomplete_tables=0 checkpoint_age_seconds=12.5 catchup_seconds=0.0 applied_transactions=0 |
| outage-idle-source | outage:idle-reports-no-lag | PASS | pintail replication.recovered db=db_b9edb5534fd3bfec4a270a594b0b0267 the source is back after 12.2s; caught up with the source down_seconds=12.2 caught_up=true failed_cycles=49 incomplete_tables=0 checkpoint_age_seconds=12.5 catchup_seconds=0.0 applied_transactions=0 |
| outage-idle-source | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=13; rolled_back=1 |
| outage-idle-source | converged:after-recovery | PASS |  |
| outage-idle-source | dlq:after-recovery | PASS | [] |
| outage-idle-source | converged:after-live-writes | PASS |  |
| outage-idle-source | dlq:after-live-writes | PASS | [] |
| outage-idle-source | converged:after-second-restart | PASS |  |
| outage-idle-source | dlq:after-second-restart | PASS | [] |
| outage-idle-source | automatic:no-manual-repair-event | PASS |  |
| outage-large-backlog | contract | PASS | crates/pintail-api/src/outage.rs: a backlog is reported until the source watermark is reached |
| outage-large-backlog | converged:baseline | PASS |  |
| outage-large-backlog | dlq:baseline | PASS | [] |
| outage-large-backlog | converged:backlog-table | PASS |  |
| outage-large-backlog | dlq:backlog-table | PASS | [] |
| outage-large-backlog | outage:backlog-is-not-caught-up | PASS | pintail replication.recovered db=db_3b8895d1b748ddaf78833b37ba1ec1fe the source is back after 3.0s; still catching up down_seconds=3.0 caught_up=false failed_cycles=12 incomplete_tables=0 backlog_transactions=2995 checkpoint_age_seconds=0.0 lag_peak_seconds=3.3 applied_transactions=101 |
| outage-large-backlog | outage:backlog-reported | PASS | pintail replication.recovered db=db_3b8895d1b748ddaf78833b37ba1ec1fe the source is back after 3.0s; still catching up down_seconds=3.0 caught_up=false failed_cycles=12 incomplete_tables=0 backlog_transactions=2995 checkpoint_age_seconds=0.0 lag_peak_seconds=3.3 applied_transactions=101 |
| outage-large-backlog | outage:backlog-lag-reported | PASS | pintail replication.recovered db=db_3b8895d1b748ddaf78833b37ba1ec1fe the source is back after 3.0s; still catching up down_seconds=3.0 caught_up=false failed_cycles=12 incomplete_tables=0 backlog_transactions=2995 checkpoint_age_seconds=0.0 lag_peak_seconds=3.3 applied_transactions=101 |
| outage-large-backlog | outage:backlog-applied | PASS | pintail replication.caught_up db=db_3b8895d1b748ddaf78833b37ba1ec1fe replication caught up with the source and every table is complete 9.7s after the source was back complete_after_seconds=9.7 lag_peak_seconds=10.5 catchup_seconds=9.7 applied_transactions=3376 |
| outage-large-backlog | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=399; rolled_back=44 |
| outage-large-backlog | converged:after-recovery | PASS |  |
| outage-large-backlog | dlq:after-recovery | PASS | [] |
| outage-large-backlog | converged:after-live-writes | PASS |  |
| outage-large-backlog | dlq:after-live-writes | PASS | [] |
| outage-large-backlog | converged:after-second-restart | PASS |  |
| outage-large-backlog | dlq:after-second-restart | PASS | [] |
| outage-large-backlog | automatic:no-manual-repair-event | PASS |  |
| outage-during-cdc | contract | PASS | crates/pintail-api/src/supervisor.rs: per-database failure containment |
| outage-during-cdc | converged:baseline | PASS |  |
| outage-during-cdc | dlq:baseline | PASS | [] |
| outage-during-cdc | bystander:live-through-outage-2 | PASS | source commits continued; exact prefix through 12 |
| outage-during-cdc | outage:0:error-visible | PASS |  |
| outage-during-cdc | bystander:live-through-outage-3 | PASS | source commits continued; exact prefix through 20 |
| outage-during-cdc | outage:0:source-writes-continue | PASS |  |
| outage-during-cdc | converged:outage-0-restored | PASS |  |
| outage-during-cdc | dlq:outage-0-restored | PASS | [] |
| outage-during-cdc | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=31; rolled_back=3 |
| outage-during-cdc | converged:after-recovery | PASS |  |
| outage-during-cdc | dlq:after-recovery | PASS | [] |
| outage-during-cdc | converged:after-live-writes | PASS |  |
| outage-during-cdc | dlq:after-live-writes | PASS | [] |
| outage-during-cdc | converged:after-second-restart | PASS |  |
| outage-during-cdc | dlq:after-second-restart | PASS | [] |
| outage-during-cdc | automatic:no-manual-repair-event | PASS |  |
| outage-repeated | contract | PASS | docs/design/recovery-suite.md §8: repeated failures and eventual catch-up |
| outage-repeated | converged:baseline | PASS |  |
| outage-repeated | dlq:baseline | PASS | [] |
| outage-repeated | bystander:live-through-outage-2 | PASS | source commits continued; exact prefix through 12 |
| outage-repeated | outage:0:error-visible | PASS |  |
| outage-repeated | bystander:live-through-outage-3 | PASS | source commits continued; exact prefix through 18 |
| outage-repeated | outage:0:source-writes-continue | PASS |  |
| outage-repeated | converged:outage-0-restored | PASS |  |
| outage-repeated | dlq:outage-0-restored | PASS | [] |
| outage-repeated | outage:1:error-visible | PASS |  |
| outage-repeated | bystander:live-through-outage-4 | PASS | source commits continued; exact prefix through 32 |
| outage-repeated | outage:1:source-writes-continue | PASS |  |
| outage-repeated | converged:outage-1-restored | PASS |  |
| outage-repeated | dlq:outage-1-restored | PASS | [] |
| outage-repeated | outage:2:error-visible | PASS |  |
| outage-repeated | bystander:live-through-outage-5 | PASS | source commits continued; exact prefix through 47 |
| outage-repeated | outage:2:source-writes-continue | PASS |  |
| outage-repeated | converged:outage-2-restored | PASS |  |
| outage-repeated | dlq:outage-2-restored | PASS | [] |
| outage-repeated | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=54; rolled_back=6 |
| outage-repeated | converged:after-recovery | PASS |  |
| outage-repeated | dlq:after-recovery | PASS | [] |
| outage-repeated | converged:after-live-writes | PASS |  |
| outage-repeated | dlq:after-live-writes | PASS | [] |
| outage-repeated | converged:after-second-restart | PASS |  |
| outage-repeated | dlq:after-second-restart | PASS | [] |
| outage-repeated | automatic:no-manual-repair-event | PASS |  |
| outage-during-snapshot | contract | PASS | crates/pintail-api/src/supervisor.rs: interrupted snapshot recovery |
| outage-during-snapshot | converged:baseline | PASS |  |
| outage-during-snapshot | dlq:baseline | PASS | [] |
| outage-during-snapshot | bystander:live-through-outage-2 | PASS | source commits continued; exact prefix through 12 |
| outage-during-snapshot | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_71451e032a30b2ea9ea1c5d52f005f33","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-11245","binlog_file":"mysql-bin.000001","binlog_pos":41287113,"poll_cursors_json":null,"updated_at":"2026-12-23T04:06:19.491091653+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| outage-during-snapshot | purge:required-file-is-gone | PASS |  |
| outage-during-snapshot | durable-before-restart:before-snapshot-outage | PASS | {"checkpoints":[{"db_id":"db_71451e032a30b2ea9ea1c5d52f005f33","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-11245","binlog_file":"mysql-bin.000001","binlog_pos":41287113,"poll_cursors_json":null,"updated_at":"2026-12-23T04:06:19.491091653+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| outage-during-snapshot | outage:snapshot-query-witness | PASS | SELECT `id`, `value` FROM `rec_outage_during_snapshot_84450b`.`big` ORDER BY `id` LIMIT ? |
| outage-during-snapshot | outage:interrupted-snapshot-source-error | PASS |  |
| outage-during-snapshot | bystander:live-through-outage-3 | PASS | source commits continued; exact prefix through 33 |
| outage-during-snapshot | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=50; rolled_back=5 |
| outage-during-snapshot | converged:after-recovery | PASS |  |
| outage-during-snapshot | dlq:after-recovery | PASS | [] |
| outage-during-snapshot | converged:after-live-writes | PASS |  |
| outage-during-snapshot | dlq:after-live-writes | PASS | [] |
| outage-during-snapshot | converged:after-second-restart | PASS |  |
| outage-during-snapshot | dlq:after-second-restart | PASS | [] |
| outage-during-snapshot | automatic:no-manual-repair-event | PASS |  |
| outage-during-reconcile | contract | PASS | crates/pintail-poll/src/lib.rs: failed reconciliation does not commit state |
| outage-during-reconcile | converged:baseline | PASS |  |
| outage-during-reconcile | dlq:baseline | PASS | [] |
| outage-during-reconcile | bystander:live-through-outage-2 | PASS | source commits continued; exact prefix through 12 |
| outage-during-reconcile | outage:query-witness | PASS | SELECT `id`,`owner`,`balance`,`updated_at` FROM `rec_outage_during_reconcile_4cb8dd`.`accounts` ORDER BY `updated_at`,`id` LIMIT 10000 OFFSET 0 |
| outage-during-reconcile | outage:0:error-visible | PASS |  |
| outage-during-reconcile | bystander:live-through-outage-3 | PASS | source commits continued; exact prefix through 109 |
| outage-during-reconcile | outage:0:source-writes-continue | PASS |  |
| outage-during-reconcile | outage:scheduled-reconciliation-completed | PASS |  |
| outage-during-reconcile | converged:outage-0-restored | PASS |  |
| outage-during-reconcile | dlq:outage-0-restored | PASS | [] |
| outage-during-reconcile | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=171; rolled_back=19 |
| outage-during-reconcile | converged:after-recovery | PASS |  |
| outage-during-reconcile | dlq:after-recovery | PASS | [] |
| outage-during-reconcile | converged:after-live-writes | PASS |  |
| outage-during-reconcile | dlq:after-live-writes | PASS | [] |
| outage-during-reconcile | converged:after-second-restart | PASS |  |
| outage-during-reconcile | dlq:after-second-restart | PASS | [] |
| outage-during-reconcile | automatic:no-manual-repair-event | PASS |  |
| operator-paused-table-is-stale | contract | PASS | crates/pintail-api/src/outage.rs: a paused table that missed writes is incomplete |
| operator-paused-table-is-stale | converged:baseline | PASS |  |
| operator-paused-table-is-stale | dlq:baseline | PASS | [] |
| operator-paused-table-is-stale | operator:paused-table-is-incomplete | PASS | {"caught_up":false,"watermark":"reached","unverified_tables":0,"incomplete_tables":1,"quarantined_tables":0,"awaiting_copy_tables":0,"copying_tables":0,"missing_tables":0,"paused_tables":1,"paused_stale_tables":1,"pending_repair_tables":0,"checkpoint_age_seconds":0.02800037,"replication_lag_seconds":0.301,"last_cycle_seconds":0.256450645} |
| operator-paused-table-is-stale | converged:resumed | PASS |  |
| operator-paused-table-is-stale | dlq:resumed | PASS | [] |
| operator-paused-table-is-stale | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=34; rolled_back=3 |
| operator-paused-table-is-stale | converged:after-recovery | PASS |  |
| operator-paused-table-is-stale | dlq:after-recovery | PASS | [] |
| operator-paused-table-is-stale | converged:after-live-writes | PASS |  |
| operator-paused-table-is-stale | dlq:after-live-writes | PASS | [] |
| operator-paused-table-is-stale | converged:after-second-restart | PASS |  |
| operator-paused-table-is-stale | dlq:after-second-restart | PASS | [] |
| operator-paused-table-is-stale | automatic:no-manual-repair-event | PASS |  |
| operator-recopied-parent-sweeps-children | contract | PASS | crates/pintail-api/src/snapshot.rs: a recopied parent leaves its children owed a sweep |
| operator-recopied-parent-sweeps-children | converged:baseline | PASS |  |
| operator-recopied-parent-sweeps-children | dlq:baseline | PASS | [] |
| operator-recopied-parent-sweeps-children | converged:cascade-tables | PASS |  |
| operator-recopied-parent-sweeps-children | dlq:cascade-tables | PASS | [] |
| operator-recopied-parent-sweeps-children | operator:stale-child-witnessed | PASS | 91 samples |
| operator-recopied-parent-sweeps-children | operator:stale-child-is-not-caught-up | PASS | 0/91:  |
| operator-recopied-parent-sweeps-children | operator:stale-child-is-swept | PASS | 91 samples |
| operator-recopied-parent-sweeps-children | operator:moved-child-is-fetched | PASS |  |
| operator-recopied-parent-sweeps-children | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=12; rolled_back=1 |
| operator-recopied-parent-sweeps-children | converged:after-recovery | PASS |  |
| operator-recopied-parent-sweeps-children | dlq:after-recovery | PASS | [] |
| operator-recopied-parent-sweeps-children | converged:after-live-writes | PASS |  |
| operator-recopied-parent-sweeps-children | dlq:after-live-writes | PASS | [] |
| operator-recopied-parent-sweeps-children | converged:after-second-restart | PASS |  |
| operator-recopied-parent-sweeps-children | dlq:after-second-restart | PASS | [] |
| operator-recopied-parent-sweeps-children | automatic:no-manual-repair-event | PASS |  |
| operator-parent-copied-far-ahead | contract | PASS | crates/pintail-api/src/supervisor.rs: a pass waits for the stream to pass the copy of the parent |
| operator-parent-copied-far-ahead | converged:baseline | PASS |  |
| operator-parent-copied-far-ahead | dlq:baseline | PASS | [] |
| operator-parent-copied-far-ahead | converged:baskets | PASS |  |
| operator-parent-copied-far-ahead | dlq:baskets | PASS | [] |
| operator-parent-copied-far-ahead | diagnostic:table=baskets rows=2 .*resnapshot completed | PASS | pintail resnapshot.completed db=db_3e2e37644b9390daea97efbe3d961a61 table=baskets rows=2 bytes=0 baskets resnapshot completed |
| operator-parent-copied-far-ahead | operator:several-cycles-behind-the-copy | PASS | 17 cycles |
| operator-parent-copied-far-ahead | operator:never-caught-up-while-wrong | PASS |  |
| operator-parent-copied-far-ahead | operator:no-older-change-over-the-repair | PASS | 1-1,5-1,5-2,line 1 |
| operator-parent-copied-far-ahead | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=12; rolled_back=1 |
| operator-parent-copied-far-ahead | converged:after-recovery | PASS |  |
| operator-parent-copied-far-ahead | dlq:after-recovery | PASS | [] |
| operator-parent-copied-far-ahead | converged:after-live-writes | PASS |  |
| operator-parent-copied-far-ahead | dlq:after-live-writes | PASS | [] |
| operator-parent-copied-far-ahead | converged:after-second-restart | PASS |  |
| operator-parent-copied-far-ahead | dlq:after-second-restart | PASS | [] |
| operator-parent-copied-far-ahead | automatic:no-manual-repair-event | PASS |  |
| cdc-parent-created-in-the-backlog | contract | PASS | crates/pintail-cdc/src/lib.rs: the children of a table the stream copies are owed their repair |
| cdc-parent-created-in-the-backlog | converged:baseline | PASS |  |
| cdc-parent-created-in-the-backlog | dlq:baseline | PASS | [] |
| cdc-parent-created-in-the-backlog | converged:older-children | PASS |  |
| cdc-parent-created-in-the-backlog | dlq:older-children | PASS | [] |
| cdc-parent-created-in-the-backlog | cdc:several-cycles-behind-the-copy | PASS | 17 cycles |
| cdc-parent-created-in-the-backlog | cdc:caught-up-without-the-deleted-parents-child | PASS | 1,8 |
| cdc-parent-created-in-the-backlog | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=13; rolled_back=1 |
| cdc-parent-created-in-the-backlog | converged:after-recovery | PASS |  |
| cdc-parent-created-in-the-backlog | dlq:after-recovery | PASS | [] |
| cdc-parent-created-in-the-backlog | converged:after-live-writes | PASS |  |
| cdc-parent-created-in-the-backlog | dlq:after-live-writes | PASS | [] |
| cdc-parent-created-in-the-backlog | converged:after-second-restart | PASS |  |
| cdc-parent-created-in-the-backlog | dlq:after-second-restart | PASS | [] |
| cdc-parent-created-in-the-backlog | automatic:no-manual-repair-event | PASS |  |
| operator-killed-child-compare-is-owed | contract | PASS | crates/pintail-poll/src/cascade.rs: a full compare of a child stays queued until it has ended |
| operator-killed-child-compare-is-owed | converged:baseline | PASS |  |
| operator-killed-child-compare-is-owed | dlq:baseline | PASS | [] |
| operator-killed-child-compare-is-owed | operator:killed-in-the-compare | PASS |  |
| operator-killed-child-compare-is-owed | operator:compare-was-still-owed | PASS |  |
| operator-killed-child-compare-is-owed | operator:moved-rows-are-here | PASS |  |
| operator-killed-child-compare-is-owed | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=35; rolled_back=3 |
| operator-killed-child-compare-is-owed | converged:after-recovery | PASS |  |
| operator-killed-child-compare-is-owed | dlq:after-recovery | PASS | [] |
| operator-killed-child-compare-is-owed | converged:after-live-writes | PASS |  |
| operator-killed-child-compare-is-owed | dlq:after-live-writes | PASS | [] |
| operator-killed-child-compare-is-owed | converged:after-second-restart | PASS |  |
| operator-killed-child-compare-is-owed | dlq:after-second-restart | PASS | [] |
| operator-killed-child-compare-is-owed | automatic:no-manual-repair-event | PASS |  |
| operator-poll-keyless-schema-quarantine | contract | PASS | crates/pintail-api/src/supervisor.rs: quarantine contains schema drift to one table |
| operator-poll-keyless-schema-quarantine | converged:baseline | PASS |  |
| operator-poll-keyless-schema-quarantine | dlq:baseline | PASS | [] |
| operator-poll-keyless-schema-quarantine | quarantine:healthy-table-continues | PASS |  |
| operator-poll-keyless-schema-quarantine | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 1: aborting |
| operator-poll-keyless-schema-quarantine | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_5541af84aa8aa0b1d64e95b4c3c07695","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:07:46.243770275+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"polling"}]} |
| operator-poll-keyless-schema-quarantine | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=189→193 |
| operator-poll-keyless-schema-quarantine | durable-before-restart:operator-poll-keyless-copy | PASS | {"checkpoints":[{"db_id":"db_5541af84aa8aa0b1d64e95b4c3c07695","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:07:46.243770275+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"polling"}]} |
| operator-poll-keyless-schema-quarantine | partial-copy:not-healthy:operator-poll-keyless-copy | PASS |  |
| operator-poll-keyless-schema-quarantine | operator:interrupted-copy-resumes-without-repost | PASS |  |
| operator-poll-keyless-schema-quarantine | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=196; rolled_back=21 |
| operator-poll-keyless-schema-quarantine | converged:after-recovery | PASS |  |
| operator-poll-keyless-schema-quarantine | dlq:after-recovery | PASS | [] |
| operator-poll-keyless-schema-quarantine | converged:after-live-writes | PASS |  |
| operator-poll-keyless-schema-quarantine | dlq:after-live-writes | PASS | [] |
| operator-poll-keyless-schema-quarantine | converged:after-second-restart | PASS |  |
| operator-poll-keyless-schema-quarantine | dlq:after-second-restart | PASS | [] |
| operator-poll-keyless-schema-quarantine | automatic:no-manual-repair-event | PASS |  |
| operator-resync-table-abort | contract | PASS | docs/limitations.md: quarantined keyless table requires generation rebuild |
| operator-resync-table-abort | converged:baseline | PASS |  |
| operator-resync-table-abort | dlq:baseline | PASS | [] |
| operator-resync-table-abort | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 1: aborting |
| operator-resync-table-abort | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_c899d9ad43de1fdc036f9da38c516f1e","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-18052","binlog_file":"mysql-bin.000003","binlog_pos":60504142,"poll_cursors_json":null,"updated_at":"2026-12-23T04:07:52.536360198+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"streaming"}]} |
| operator-resync-table-abort | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=54→57 |
| operator-resync-table-abort | durable-before-restart:operator-table-copy | PASS | {"checkpoints":[{"db_id":"db_c899d9ad43de1fdc036f9da38c516f1e","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-18052","binlog_file":"mysql-bin.000003","binlog_pos":60504142,"poll_cursors_json":null,"updated_at":"2026-12-23T04:07:52.536360198+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"streaming"}]} |
| operator-resync-table-abort | partial-copy:not-healthy:operator-table-copy | PASS |  |
| operator-resync-table-abort | operator:interrupted-copy-resumes-without-repost | PASS |  |
| operator-resync-table-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=60; rolled_back=6 |
| operator-resync-table-abort | converged:after-recovery | PASS |  |
| operator-resync-table-abort | dlq:after-recovery | PASS | [] |
| operator-resync-table-abort | converged:after-live-writes | PASS |  |
| operator-resync-table-abort | dlq:after-live-writes | PASS | [] |
| operator-resync-table-abort | converged:after-second-restart | PASS |  |
| operator-resync-table-abort | dlq:after-second-restart | PASS | [] |
| operator-resync-table-abort | automatic:no-manual-repair-event | PASS |  |
| operator-reset-abort | contract | PASS | crates/pintail-api/src/snapshot.rs: reset and interrupted snapshot recovery |
| operator-reset-abort | converged:baseline | PASS |  |
| operator-reset-abort | dlq:baseline | PASS | [] |
| operator-reset-abort | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 2: aborting |
| operator-reset-abort | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_3a2b485711752ad5d471e0c2b7152d88","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-18124","binlog_file":"mysql-bin.000003","binlog_pos":60578530,"poll_cursors_json":null,"updated_at":"2026-12-23T04:07:56.141889135+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| operator-reset-abort | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=50→53 |
| operator-reset-abort | durable-before-restart:operator-reset | PASS | {"checkpoints":[{"db_id":"db_3a2b485711752ad5d471e0c2b7152d88","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,\nefc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-18124","binlog_file":"mysql-bin.000003","binlog_pos":60578530,"poll_cursors_json":null,"updated_at":"2026-12-23T04:07:56.141889135+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| operator-reset-abort | partial-copy:not-healthy:operator-reset | PASS |  |
| operator-reset-abort | partial-database:not-healthy:operator-reset | PASS |  |
| operator-reset-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=54; rolled_back=6 |
| operator-reset-abort | converged:after-recovery | PASS |  |
| operator-reset-abort | dlq:after-recovery | PASS | [] |
| operator-reset-abort | converged:after-live-writes | PASS |  |
| operator-reset-abort | dlq:after-live-writes | PASS | [] |
| operator-reset-abort | converged:after-second-restart | PASS |  |
| operator-reset-abort | dlq:after-second-restart | PASS | [] |
| operator-reset-abort | automatic:no-manual-repair-event | PASS |  |
| operator-reconcile-abort | contract | PASS | crates/pintail-poll/src/lib.rs: reconciliation checkpoint follows WAL |
| operator-reconcile-abort | converged:baseline | PASS |  |
| operator-reconcile-abort | dlq:baseline | PASS | [] |
| operator-reconcile-abort | interrupts at poll.reconcile.before_state_commit | PASS | failpoint poll.reconcile.before_state_commit hit 1: aborting |
| operator-reconcile-abort | durable-before-restart:fault-poll.reconcile.before_state_commit | PASS | {"checkpoints":[{"db_id":"db_47beb4b147136d402cf7453e5f9e0120","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:07:59.464391861+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| operator-reconcile-abort | churn:during-crash:poll.reconcile.before_state_commit | PASS | commits=46→49 |
| operator-reconcile-abort | durable-before-restart:operator-reconcile | PASS | {"checkpoints":[{"db_id":"db_47beb4b147136d402cf7453e5f9e0120","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-23T04:07:59.464391861+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| operator-reconcile-abort | operator:reconcile-was-running | PASS |  |
| operator-reconcile-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=52; rolled_back=5 |
| operator-reconcile-abort | converged:after-recovery | PASS |  |
| operator-reconcile-abort | dlq:after-recovery | PASS | [] |
| operator-reconcile-abort | converged:after-live-writes | PASS |  |
| operator-reconcile-abort | dlq:after-live-writes | PASS | [] |
| operator-reconcile-abort | converged:after-second-restart | PASS |  |
| operator-reconcile-abort | dlq:after-second-restart | PASS | [] |
| operator-reconcile-abort | automatic:no-manual-repair-event | PASS |  |
| source-restart | contract | PASS | crates/pintail-api/src/supervisor.rs: a restarted source is resumed from the checkpoint |
| source-restart | converged:baseline | PASS |  |
| source-restart | dlq:baseline | PASS | [] |
| source-restart | converged:restart-recovered | PASS |  |
| source-restart | dlq:restart-recovered | PASS | [] |
| source-restart | lifecycle:restart:recovered-without-action | PASS | unhealthy after 0.5s; source down 12.2s; recovered 0.3s after the source returned; peak lag 0.1s; error runs 48; exported errors 0; exported warnings 1; recovery events 1; states error:accounts=error,audit=error,beats=error,ledger=error,widgets=error |
| source-restart | lifecycle:restart:counts-and-checksums | PASS | accounts 2/2 613bdf619f722724; audit 12/12 f94104b167cf912a; beats 62/62 6d43add301ab0b0e; ledger 17/17 3a5575bd68e39414; widgets 2001/2001 fa75d31e70831985 |
| source-restart | lifecycle:restart:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_b09f4e19ca6ded94079e9e4c16b46945 the source is back after 11.9s; caught up with the source down_seconds=11.9 caught_up=true failed_cycles=48 incomplete_tables=0 checkpoint_age_seconds=0.0 lag_peak_seconds=0.8 catchup_seconds=0.0 applied_transactions=4"] |
| source-restart | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=10; rolled_back=1 |
| source-restart | converged:after-recovery | PASS |  |
| source-restart | dlq:after-recovery | PASS | [] |
| source-restart | converged:after-live-writes | PASS |  |
| source-restart | dlq:after-live-writes | PASS | [] |
| source-restart | converged:after-second-restart | PASS |  |
| source-restart | dlq:after-second-restart | PASS | [] |
| source-restart | automatic:no-manual-repair-event | PASS |  |
| source-stop-60s | contract | PASS | crates/pintail-api/src/supervisor.rs: a minute without a source is caught up |
| source-stop-60s | converged:baseline | PASS |  |
| source-stop-60s | dlq:baseline | PASS | [] |
| source-stop-60s | converged:stop-60s-recovered | PASS |  |
| source-stop-60s | dlq:stop-60s-recovered | PASS | [] |
| source-stop-60s | lifecycle:stop-60s:recovered-without-action | PASS | unhealthy after 0.3s; source down 73.5s; recovered 0.1s after the source returned; peak lag 0.0s; error runs 294; exported errors 0; exported warnings 1; recovery events 1; states error:accounts=error,audit=error,beats=error,ledger=error,widgets=error |
| source-stop-60s | lifecycle:stop-60s:counts-and-checksums | PASS | accounts 2/2 de9975298261b173; audit 14/14 657d923b4404a1b7; beats 57/57 34247f54109b28ce; ledger 17/17 f31862bc5eec597c; widgets 2000/2000 ab7d9a39cc253125 |
| source-stop-60s | lifecycle:stop-60s:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_aa8a0cdaef148d124c7d10fe0d4e8611 the source is back after 73.4s; caught up with the source down_seconds=73.4 caught_up=true failed_cycles=294 incomplete_tables=0 checkpoint_age_seconds=0.1 lag_peak_seconds=0.7 catchup_seconds=0.0 applied_transactions=4"] |
| source-stop-60s | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=12; rolled_back=1 |
| source-stop-60s | converged:after-recovery | PASS |  |
| source-stop-60s | dlq:after-recovery | PASS | [] |
| source-stop-60s | converged:after-live-writes | PASS |  |
| source-stop-60s | dlq:after-live-writes | PASS | [] |
| source-stop-60s | converged:after-second-restart | PASS |  |
| source-stop-60s | dlq:after-second-restart | PASS | [] |
| source-stop-60s | automatic:no-manual-repair-event | PASS |  |
| source-restart-during-resnapshot | contract | PASS | crates/pintail-api/src/controls.rs: an interrupted table copy finishes by itself |
| source-restart-during-resnapshot | converged:baseline | PASS |  |
| source-restart-during-resnapshot | dlq:baseline | PASS | [] |
| source-restart-during-resnapshot | converged:restart-during-resnapshot-recovered | PASS |  |
| source-restart-during-resnapshot | dlq:restart-during-resnapshot-recovered | PASS | [] |
| source-restart-during-resnapshot | lifecycle:restart-during-resnapshot:recovered-without-action | PASS | unhealthy after 0.3s; source down 6.9s; recovered 0.2s after the source returned; peak lag 0.5s; error runs 26; exported errors 0; exported warnings 1; recovery events 1; states streaming:big=snapshotting streaming:big=needs_resync error:accounts=error,audit=error,beats=error,big=needs_resync,ledger=error,widgets=error |
| source-restart-during-resnapshot | lifecycle:restart-during-resnapshot:stream-not-held | PASS | 0.2s after the source returned; limit 2.0s |
| source-restart-during-resnapshot | lifecycle:restart-during-resnapshot:counts-and-checksums | PASS | accounts 2/2 2727259604a6a6f6; audit 11/11 b77b51e7bf7f587c; beats 64/64 d98d00236b18fbfb; big 600000/600000 6d3851dce8cb789c; ledger 19/19 bb6b7e1decfea21e; widgets 2002/2002 f54780bc4bbdb704 |
| source-restart-during-resnapshot | lifecycle:restart-during-resnapshot:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_723ac401292c6a6b3a16e6a72f3498a4 the source is back after 6.3s; read to the end of the source's log, 1 table incomplete down_seconds=6.3 caught_up=false failed_cycles=25 incomplete_tables=1 checkpoint_age_seconds=0.1 lag_peak_seconds=7.1 catchup_seconds=0.0 applied_transactions=12"] |
| source-restart-during-resnapshot | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=12; rolled_back=1 |
| source-restart-during-resnapshot | converged:after-recovery | PASS |  |
| source-restart-during-resnapshot | dlq:after-recovery | PASS | [] |
| source-restart-during-resnapshot | converged:after-live-writes | PASS |  |
| source-restart-during-resnapshot | dlq:after-live-writes | PASS | [] |
| source-restart-during-resnapshot | converged:after-second-restart | PASS |  |
| source-restart-during-resnapshot | dlq:after-second-restart | PASS | [] |
| source-restart-during-resnapshot | automatic:no-manual-repair-event | PASS |  |
| source-restart-during-reprobe | contract | PASS | crates/pintail-cdc/src/lib.rs: a reprobe the source shut down under is retried |
| source-restart-during-reprobe | converged:baseline | PASS |  |
| source-restart-during-reprobe | dlq:baseline | PASS | [] |
| source-restart-during-reprobe | lifecycle:reprobe-held | PASS | SELECT TABLE_NAME, ENGINE, TABLE_ROWS FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE |
| source-restart-during-reprobe | lifecycle:reprobe-interrupted-witness | PASS | pintail replication.interrupted db=db_40fc03cd40a5e4bd13b07c6875d5e874 source unavailable; replication resumes from its checkpoint when it is back: CDC source reprobe failed: MySQL probe failed: Input/output error: Input/output error: conne |
| source-restart-during-reprobe | converged:restart-during-reprobe-recovered | PASS |  |
| source-restart-during-reprobe | dlq:restart-during-reprobe-recovered | PASS | [] |
| source-restart-during-reprobe | lifecycle:restart-during-reprobe:recovered-without-action | PASS | unhealthy after 10.3s; source down 13.1s; recovered 0.3s after the source returned; peak lag 13.2s; error runs 13; exported errors 0; exported warnings 1; recovery events 1; states error:accounts=error,audit=error,beats=error,ledger=error,widgets=error |
| source-restart-during-reprobe | lifecycle:restart-during-reprobe:counts-and-checksums | PASS | accounts 2/2 92b45e633ef7308d; audit 12/12 f94104b167cf912a; beats 64/64 d6d9d6ed9852162e; ledger 17/17 3a5575bd68e39414; widgets 2001/2001 61bf69434de02985 |
| source-restart-during-reprobe | lifecycle:restart-during-reprobe:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_40fc03cd40a5e4bd13b07c6875d5e874 the source is back after 3.2s; caught up with the source down_seconds=3.2 caught_up=true failed_cycles=13 incomplete_tables=0 checkpoint_age_seconds=0.0 lag_peak_seconds=14.2 catchup_seconds=0.1 applied_transactions=15"] |
| source-restart-during-reprobe | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=13; rolled_back=1 |
| source-restart-during-reprobe | converged:after-recovery | PASS |  |
| source-restart-during-reprobe | dlq:after-recovery | PASS | [] |
| source-restart-during-reprobe | converged:after-live-writes | PASS |  |
| source-restart-during-reprobe | dlq:after-live-writes | PASS | [] |
| source-restart-during-reprobe | converged:after-second-restart | PASS |  |
| source-restart-during-reprobe | dlq:after-second-restart | PASS | [] |
| source-restart-during-reprobe | automatic:no-manual-repair-event | PASS |  |
| source-sigkill | contract | PASS | crates/pintail-api/src/supervisor.rs: a source that crashed is resumed after its crash recovery |
| source-sigkill | converged:baseline | PASS |  |
| source-sigkill | dlq:baseline | PASS | [] |
| source-sigkill | converged:sigkill-recovered | PASS |  |
| source-sigkill | dlq:sigkill-recovered | PASS | [] |
| source-sigkill | lifecycle:sigkill:recovered-without-action | PASS | unhealthy after 0.3s; source down 5.4s; recovered 0.3s after the source returned; peak lag 0.0s; error runs 22; exported errors 0; exported warnings 1; recovery events 1; states error:accounts=error,audit=error,beats=error,ledger=error,widgets=error |
| source-sigkill | lifecycle:sigkill:counts-and-checksums | PASS | accounts 2/2 414e126dd300470a; audit 11/11 b77b51e7bf7f587c; beats 62/62 6748aed9cf7e8f48; ledger 19/19 bb6b7e1decfea21e; widgets 2001/2001 bb97c24704a9634e |
| source-sigkill | lifecycle:sigkill:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_b0829197ecf18c727594ca3b9c3dff51 the source is back after 5.4s; caught up with the source down_seconds=5.4 caught_up=true failed_cycles=22 incomplete_tables=0 checkpoint_age_seconds=0.0 lag_peak_seconds=0.6 catchup_seconds=0.0 applied_transactions=6"] |
| source-sigkill | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=12; rolled_back=1 |
| source-sigkill | converged:after-recovery | PASS |  |
| source-sigkill | dlq:after-recovery | PASS | [] |
| source-sigkill | converged:after-live-writes | PASS |  |
| source-sigkill | dlq:after-live-writes | PASS | [] |
| source-sigkill | converged:after-second-restart | PASS |  |
| source-sigkill | dlq:after-second-restart | PASS | [] |
| source-sigkill | automatic:no-manual-repair-event | PASS |  |
| source-restart-during-drift-reprobe | contract | PASS | crates/pintail-cdc/src/lib.rs: a row image no schema statement explains is never read by a guess at its shape: the table is copied again, once and by itself, also when the source restarts under it, and that is reported as one warning |
| source-restart-during-drift-reprobe | converged:baseline | PASS |  |
| source-restart-during-drift-reprobe | dlq:baseline | PASS | [] |
| source-restart-during-drift-reprobe | lifecycle:drift-reprobe-held | PASS | SELECT TABLE_NAME, ENGINE, TABLE_ROWS FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE |
| source-restart-during-drift-reprobe | converged:restart-during-drift-reprobe-recovered | PASS |  |
| source-restart-during-drift-reprobe | dlq:restart-during-drift-reprobe-recovered | PASS | [] |
| source-restart-during-drift-reprobe | lifecycle:restart-during-drift-reprobe:recovered-without-action | PASS | unhealthy after 0.3s; source down 13.5s; recovered 0.1s after the source returned; peak lag 0.1s; error runs 12; exported errors 0; exported warnings 2; recovery events 1; states streaming:widgets=needs_resync streaming:widgets=snapshotting error:accounts=error,audit=error,beats=error,ledger=error,widgets=needs_resync |
| source-restart-during-drift-reprobe | lifecycle:restart-during-drift-reprobe:counts-and-checksums | PASS | accounts 2/2 dd43fd44eb8613b5; audit 14/14 657d923b4404a1b7; beats 64/64 18435ad0d23373c9; ledger 17/17 f31862bc5eec597c; widgets 2002/2002 ff5221f0ed02e8ab |
| source-restart-during-drift-reprobe | lifecycle:restart-during-drift-reprobe:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_aa2429563771dbd8fa42b45da1485c6f the source is back after 2.8s; read to the end of the source's log, 1 table incomplete down_seconds=2.8 caught_up=false failed_cycles=11 incomplete_tables=1 checkpoint_age_seconds=0.0 lag_peak_seconds=14.0 catchup_seconds=0.0 applied_transactions=8"] |
| source-restart-during-drift-reprobe | lifecycle:restart-during-drift-reprobe:copied-once | PASS | 1 copies of widgets |
| source-restart-during-drift-reprobe | lifecycle:restart-during-drift-reprobe:one-warning | PASS | table copied again db=db_aa2429563771dbd8fa42b45da1485c6f table=widgets: a row image of 6 columns meets a tracked table of 5 and no schema statement says what changed; the source's present shape is no |
| source-restart-during-drift-reprobe | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=12; rolled_back=1 |
| source-restart-during-drift-reprobe | converged:after-recovery | PASS |  |
| source-restart-during-drift-reprobe | dlq:after-recovery | PASS | [] |
| source-restart-during-drift-reprobe | converged:after-live-writes | PASS |  |
| source-restart-during-drift-reprobe | dlq:after-live-writes | PASS | [] |
| source-restart-during-drift-reprobe | converged:after-second-restart | PASS |  |
| source-restart-during-drift-reprobe | dlq:after-second-restart | PASS | [] |
| source-restart-during-drift-reprobe | automatic:no-manual-repair-event | PASS |  |
| panic-every-cycle | contract | PASS | crates/pintail-api/src/state.rs: a job slot is given up however its job ends |
| panic-every-cycle | converged:baseline | PASS |  |
| panic-every-cycle | dlq:baseline | PASS | [] |
| panic-every-cycle | interrupts at cdc.after_ingest | PASS | failpoint cdc.after_ingest hit 0: panic |
| panic-every-cycle | panic:other-database-follows | PASS | 2694ms |
| panic-every-cycle | panic:never-reads-streaming | PASS | [["error",5]] |
| panic-every-cycle | panic:each-cycle-is-a-failed-run | PASS | 11 runs |
| panic-every-cycle | panic:retried-at-the-cadence | PASS | 10 in 2694ms |
| panic-every-cycle | panic:tables-say-why | PASS | [["error","panicked: failpoint cdc.after_ingest"],["error","panicked: failpoint cdc.after_ingest"],["error","panicked: failpoint cdc.after_ingest"]] |
| panic-every-cycle | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=87; rolled_back=9 |
| panic-every-cycle | converged:after-recovery | PASS |  |
| panic-every-cycle | dlq:after-recovery | PASS | [] |
| panic-every-cycle | converged:after-live-writes | PASS |  |
| panic-every-cycle | dlq:after-live-writes | PASS | [] |
| panic-every-cycle | converged:after-second-restart | PASS |  |
| panic-every-cycle | dlq:after-second-restart | PASS | [] |
| panic-every-cycle | automatic:no-manual-repair-event | PASS |  |
| panic-cdc-ingest | contract | PASS | crates/pintail-api/src/state.rs: a job slot is given up however its job ends |
| panic-cdc-ingest | converged:baseline | PASS |  |
| panic-cdc-ingest | dlq:baseline | PASS | [] |
| panic-cdc-ingest | interrupts at cdc.after_ingest | PASS | failpoint cdc.after_ingest hit 1: panic |
| panic-cdc-ingest | panic:run-says-why | PASS | {"id":"run_d01f38ac1305f88234d292b02f547805","database_id":"db_9b7afd266956178e7e6b8255d094ed4b","table":null,"kind":"cdc","status":"error","rows":0,"bytes":0,"duration_ms":50,"error":"panicked: failpoint cdc.after_ingest","started_at":"2026-12-23T04:13:21.328363467+00:00"} |
| panic-cdc-ingest | panic:same-process-goes-on | PASS |  |
| panic-cdc-ingest | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=27; rolled_back=2 |
| panic-cdc-ingest | converged:after-recovery | PASS |  |
| panic-cdc-ingest | dlq:after-recovery | PASS | [] |
| panic-cdc-ingest | converged:after-live-writes | PASS |  |
| panic-cdc-ingest | dlq:after-live-writes | PASS | [] |
| panic-cdc-ingest | converged:after-second-restart | PASS |  |
| panic-cdc-ingest | dlq:after-second-restart | PASS | [] |
| panic-cdc-ingest | automatic:no-manual-repair-event | PASS |  |
| panic-cdc-checkpoint | contract | PASS | crates/pintail-api/src/state.rs: a job slot is given up however its job ends |
| panic-cdc-checkpoint | converged:baseline | PASS |  |
| panic-cdc-checkpoint | dlq:baseline | PASS | [] |
| panic-cdc-checkpoint | interrupts at cdc.before_checkpoint_commit | PASS | failpoint cdc.before_checkpoint_commit hit 1: panic |
| panic-cdc-checkpoint | panic:run-says-why | PASS | {"id":"run_89d7d98930864e9443400a6035f2a210","database_id":"db_0f6400ee189279e768df28136adf9494","table":null,"kind":"cdc","status":"error","rows":0,"bytes":0,"duration_ms":55,"error":"panicked: failpoint cdc.before_checkpoint_commit","started_at":"2026-12-23T04:13:24.252819103+00:00"} |
| panic-cdc-checkpoint | panic:same-process-goes-on | PASS |  |
| panic-cdc-checkpoint | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=28; rolled_back=3 |
| panic-cdc-checkpoint | converged:after-recovery | PASS |  |
| panic-cdc-checkpoint | dlq:after-recovery | PASS | [] |
| panic-cdc-checkpoint | converged:after-live-writes | PASS |  |
| panic-cdc-checkpoint | dlq:after-live-writes | PASS | [] |
| panic-cdc-checkpoint | converged:after-second-restart | PASS |  |
| panic-cdc-checkpoint | dlq:after-second-restart | PASS | [] |
| panic-cdc-checkpoint | automatic:no-manual-repair-event | PASS |  |
| panic-wal-sync | contract | PASS | crates/pintail-api/src/state.rs: a job slot is given up however its job ends |
| panic-wal-sync | converged:baseline | PASS |  |
| panic-wal-sync | dlq:baseline | PASS | [] |
| panic-wal-sync | interrupts at store.wal.before_sync | PASS | failpoint store.wal.before_sync hit 5: panic |
| panic-wal-sync | panic:run-says-why | PASS | {"id":"run_fbc1ceda40e7d9919509bae9de3c31de","database_id":"db_813666fa553d86d08f4a956972af015f","table":null,"kind":"cdc","status":"error","rows":0,"bytes":0,"duration_ms":63,"error":"panicked: a scoped thread panicked","started_at":"2026-12-23T04:13:26.388984384+00:00"} |
| panic-wal-sync | panic:same-process-goes-on | PASS |  |
| panic-wal-sync | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=27; rolled_back=3 |
| panic-wal-sync | converged:after-recovery | PASS |  |
| panic-wal-sync | dlq:after-recovery | PASS | [] |
| panic-wal-sync | converged:after-live-writes | PASS |  |
| panic-wal-sync | dlq:after-live-writes | PASS | [] |
| panic-wal-sync | converged:after-second-restart | PASS |  |
| panic-wal-sync | dlq:after-second-restart | PASS | [] |
| panic-wal-sync | automatic:no-manual-repair-event | PASS |  |
| panic-poll-ingest | contract | PASS | crates/pintail-api/src/state.rs: a job slot is given up however its job ends |
| panic-poll-ingest | converged:baseline | PASS |  |
| panic-poll-ingest | dlq:baseline | PASS | [] |
| panic-poll-ingest | interrupts at poll.after_ingest | PASS | failpoint poll.after_ingest hit 1: panic |
| panic-poll-ingest | panic:run-says-why | PASS | {"id":"run_d83e568fb7990d742599820717037246","database_id":"db_6c899ba25796cecde6294b46fbd966f6","table":null,"kind":"polling","status":"error","rows":0,"bytes":0,"duration_ms":40,"error":"panicked: failpoint poll.after_ingest","started_at":"2026-12-23T04:13:28.128845020+00:00"} |
| panic-poll-ingest | panic:same-process-goes-on | PASS |  |
| panic-poll-ingest | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=25; rolled_back=2 |
| panic-poll-ingest | converged:after-recovery | PASS |  |
| panic-poll-ingest | dlq:after-recovery | PASS | [] |
| panic-poll-ingest | converged:after-live-writes | PASS |  |
| panic-poll-ingest | dlq:after-live-writes | PASS | [] |
| panic-poll-ingest | converged:after-second-restart | PASS |  |
| panic-poll-ingest | dlq:after-second-restart | PASS | [] |
| panic-poll-ingest | automatic:no-manual-repair-event | PASS |  |
| panic-table-resync | contract | PASS | crates/pintail-api/src/state.rs: a job slot is given up however its job ends |
| panic-table-resync | converged:baseline | PASS |  |
| panic-table-resync | dlq:baseline | PASS | [] |
| panic-table-resync | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 1: panic |
| panic-table-resync | panic:run-says-why | PASS | {"id":"run_325a03d7890c9fce8751ed3503f0a724","database_id":"db_58b29a614dcb83fdd08cede49c5318ad","table":"accounts","kind":"resnapshot","status":"error","rows":0,"bytes":0,"duration_ms":86,"error":"invalid snapshot configuration: snapshot worker stopped: task 20 panicked with message \"failpoint snapshot.chunk.after_ingest\"","started_at":"2026-12-23T04:13:34.396833179+00:00"} |
| panic-table-resync | panic:same-process-goes-on | PASS |  |
| panic-table-resync | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=25; rolled_back=2 |
| panic-table-resync | converged:after-recovery | PASS |  |
| panic-table-resync | dlq:after-recovery | PASS | [] |
| panic-table-resync | converged:after-live-writes | PASS |  |
| panic-table-resync | dlq:after-live-writes | PASS | [] |
| panic-table-resync | converged:after-second-restart | PASS |  |
| panic-table-resync | dlq:after-second-restart | PASS | [] |
| panic-table-resync | automatic:no-manual-repair-event | PASS |  |
| copy-partial-error | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-partial-error | converged:baseline | PASS |  |
| copy-partial-error | dlq:baseline | PASS | [] |
| copy-partial-error | copy:both-tables-are-new | PASS |  |
| copy-partial-error | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 2: error |
| copy-partial-error | converged:after the copy that failed, with 1225 rows | PASS |  |
| copy-partial-error | dlq:after the copy that failed, with 1225 rows | PASS | [] |
| copy-partial-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=72; rolled_back=7 |
| copy-partial-error | converged:after-recovery | PASS |  |
| copy-partial-error | dlq:after-recovery | PASS | [] |
| copy-partial-error | converged:after-live-writes | PASS |  |
| copy-partial-error | dlq:after-live-writes | PASS | [] |
| copy-partial-error | converged:after-second-restart | PASS |  |
| copy-partial-error | dlq:after-second-restart | PASS | [] |
| copy-partial-error | automatic:no-manual-repair-event | PASS |  |
| copy-partial-panic | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-partial-panic | converged:baseline | PASS |  |
| copy-partial-panic | dlq:baseline | PASS | [] |
| copy-partial-panic | copy:both-tables-are-new | PASS |  |
| copy-partial-panic | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 2: panic |
| copy-partial-panic | converged:after the copy that failed, with 977 rows | PASS |  |
| copy-partial-panic | dlq:after the copy that failed, with 977 rows | PASS | [] |
| copy-partial-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=63; rolled_back=7 |
| copy-partial-panic | converged:after-recovery | PASS |  |
| copy-partial-panic | dlq:after-recovery | PASS | [] |
| copy-partial-panic | converged:after-live-writes | PASS |  |
| copy-partial-panic | dlq:after-live-writes | PASS | [] |
| copy-partial-panic | converged:after-second-restart | PASS |  |
| copy-partial-panic | dlq:after-second-restart | PASS | [] |
| copy-partial-panic | automatic:no-manual-repair-event | PASS |  |
| copy-first-error | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-first-error | converged:baseline | PASS |  |
| copy-first-error | dlq:baseline | PASS | [] |
| copy-first-error | interrupts at snapshot.before_targets | PASS | failpoint snapshot.before_targets hit 1: error |
| copy-first-error | copy:never-healthy-without-tables | PASS | error with 0 tables, snapshotting with 1 tables, polling with 1 tables |
| copy-first-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=412; rolled_back=45 |
| copy-first-error | converged:after-recovery | PASS |  |
| copy-first-error | dlq:after-recovery | PASS | [] |
| copy-first-error | converged:after-live-writes | PASS |  |
| copy-first-error | dlq:after-live-writes | PASS | [] |
| copy-first-error | converged:after-second-restart | PASS |  |
| copy-first-error | dlq:after-second-restart | PASS | [] |
| copy-first-error | automatic:no-manual-repair-event | PASS |  |
| copy-first-panic | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-first-panic | converged:baseline | PASS |  |
| copy-first-panic | dlq:baseline | PASS | [] |
| copy-first-panic | interrupts at snapshot.before_targets | PASS | failpoint snapshot.before_targets hit 1: panic |
| copy-first-panic | copy:never-healthy-without-tables | PASS | error with 0 tables, snapshotting with 1 tables, polling with 1 tables |
| copy-first-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=424; rolled_back=47 |
| copy-first-panic | converged:after-recovery | PASS |  |
| copy-first-panic | dlq:after-recovery | PASS | [] |
| copy-first-panic | converged:after-live-writes | PASS |  |
| copy-first-panic | dlq:after-live-writes | PASS | [] |
| copy-first-panic | converged:after-second-restart | PASS |  |
| copy-first-panic | dlq:after-second-restart | PASS | [] |
| copy-first-panic | automatic:no-manual-repair-event | PASS |  |
| copy-forced-error | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-forced-error | converged:baseline | PASS |  |
| copy-forced-error | dlq:baseline | PASS | [] |
| copy-forced-error | interrupts at snapshot.before_targets | PASS | failpoint snapshot.before_targets hit 1: error |
| copy-forced-error | copy:no-cycle-without-a-position | PASS | 0 of 3 runs |
| copy-forced-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=443; rolled_back=49 |
| copy-forced-error | converged:after-recovery | PASS |  |
| copy-forced-error | dlq:after-recovery | PASS | [] |
| copy-forced-error | converged:after-live-writes | PASS |  |
| copy-forced-error | dlq:after-live-writes | PASS | [] |
| copy-forced-error | converged:after-second-restart | PASS |  |
| copy-forced-error | dlq:after-second-restart | PASS | [] |
| copy-forced-error | automatic:no-manual-repair-event | PASS |  |
| copy-forced-panic | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-forced-panic | converged:baseline | PASS |  |
| copy-forced-panic | dlq:baseline | PASS | [] |
| copy-forced-panic | interrupts at snapshot.before_targets | PASS | failpoint snapshot.before_targets hit 1: panic |
| copy-forced-panic | copy:no-cycle-without-a-position | PASS | 0 of 2 runs |
| copy-forced-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=449; rolled_back=49 |
| copy-forced-panic | converged:after-recovery | PASS |  |
| copy-forced-panic | dlq:after-recovery | PASS | [] |
| copy-forced-panic | converged:after-live-writes | PASS |  |
| copy-forced-panic | dlq:after-live-writes | PASS | [] |
| copy-forced-panic | converged:after-second-restart | PASS |  |
| copy-forced-panic | dlq:after-second-restart | PASS | [] |
| copy-forced-panic | automatic:no-manual-repair-event | PASS |  |
| copy-forced-late-error | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-forced-late-error | converged:baseline | PASS |  |
| copy-forced-late-error | dlq:baseline | PASS | [] |
| copy-forced-late-error | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 1: error |
| copy-forced-late-error | copy:no-cycle-without-a-position | PASS | 0 of 7 runs |
| copy-forced-late-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=55; rolled_back=6 |
| copy-forced-late-error | converged:after-recovery | PASS |  |
| copy-forced-late-error | dlq:after-recovery | PASS | [] |
| copy-forced-late-error | converged:after-live-writes | PASS |  |
| copy-forced-late-error | dlq:after-live-writes | PASS | [] |
| copy-forced-late-error | converged:after-second-restart | PASS |  |
| copy-forced-late-error | dlq:after-second-restart | PASS | [] |
| copy-forced-late-error | automatic:no-manual-repair-event | PASS |  |
| copy-forced-late-panic | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-forced-late-panic | converged:baseline | PASS |  |
| copy-forced-late-panic | dlq:baseline | PASS | [] |
| copy-forced-late-panic | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 1: panic |
| copy-forced-late-panic | copy:no-cycle-without-a-position | PASS | 0 of 7 runs |
| copy-forced-late-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=57; rolled_back=6 |
| copy-forced-late-panic | converged:after-recovery | PASS |  |
| copy-forced-late-panic | dlq:after-recovery | PASS | [] |
| copy-forced-late-panic | converged:after-live-writes | PASS |  |
| copy-forced-late-panic | dlq:after-live-writes | PASS | [] |
| copy-forced-late-panic | converged:after-second-restart | PASS |  |
| copy-forced-late-panic | dlq:after-second-restart | PASS | [] |
| copy-forced-late-panic | automatic:no-manual-repair-event | PASS |  |
| copy-first-late-error | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-first-late-error | converged:baseline | PASS |  |
| copy-first-late-error | dlq:baseline | PASS | [] |
| copy-first-late-error | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 1: error |
| copy-first-late-error | copy:every-row-once | PASS | rows, numbers and their sum: 1588,1588,1260078 of 1588,1588,1260078 |
| copy-first-late-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=75; rolled_back=8 |
| copy-first-late-error | converged:after-recovery | PASS |  |
| copy-first-late-error | dlq:after-recovery | PASS | [] |
| copy-first-late-error | converged:after-live-writes | PASS |  |
| copy-first-late-error | dlq:after-live-writes | PASS | [] |
| copy-first-late-error | converged:after-second-restart | PASS |  |
| copy-first-late-error | dlq:after-second-restart | PASS | [] |
| copy-first-late-error | automatic:no-manual-repair-event | PASS |  |
| copy-first-late-panic | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-first-late-panic | converged:baseline | PASS |  |
| copy-first-late-panic | dlq:baseline | PASS | [] |
| copy-first-late-panic | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 1: panic |
| copy-first-late-panic | copy:every-row-once | PASS | rows, numbers and their sum: 689,689,237016 of 689,689,237016 |
| copy-first-late-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=63; rolled_back=7 |
| copy-first-late-panic | converged:after-recovery | PASS |  |
| copy-first-late-panic | dlq:after-recovery | PASS | [] |
| copy-first-late-panic | converged:after-live-writes | PASS |  |
| copy-first-late-panic | dlq:after-live-writes | PASS | [] |
| copy-first-late-panic | converged:after-second-restart | PASS |  |
| copy-first-late-panic | dlq:after-second-restart | PASS | [] |
| copy-first-late-panic | automatic:no-manual-repair-event | PASS |  |
| copy-first-late-abort | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-first-late-abort | converged:baseline | PASS |  |
| copy-first-late-abort | dlq:baseline | PASS | [] |
| copy-first-late-abort | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 1: aborting |
| copy-first-late-abort | durable-before-restart:fault-snapshot.table.before_complete | PASS | {"checkpoints":[{"db_id":"db_22109b480f56484fcdd97bc129d17be9","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-27710","binlog_file":"mysql-bin.000003","binlog_pos":65797517,"poll_cursors_json":null,"updated_at":"2026-12-23T04:15:25.334856237+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| copy-first-late-abort | churn:during-crash:snapshot.table.before_complete | PASS | commits=59→62 |
| copy-first-late-abort | copy:every-row-once | PASS | rows, numbers and their sum: 1643,1643,1348903 of 1643,1643,1348903 |
| copy-first-late-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=84; rolled_back=9 |
| copy-first-late-abort | converged:after-recovery | PASS |  |
| copy-first-late-abort | dlq:after-recovery | PASS | [] |
| copy-first-late-abort | converged:after-live-writes | PASS |  |
| copy-first-late-abort | dlq:after-live-writes | PASS | [] |
| copy-first-late-abort | converged:after-second-restart | PASS |  |
| copy-first-late-abort | dlq:after-second-restart | PASS | [] |
| copy-first-late-abort | automatic:no-manual-repair-event | PASS |  |
| copy-reset-fails-late | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it |
| copy-reset-fails-late | converged:baseline | PASS |  |
| copy-reset-fails-late | dlq:baseline | PASS | [] |
| copy-reset-fails-late | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 3: error |
| copy-reset-fails-late | copy:first-attempt-read-every-table | PASS | 3 chunks of 3 tables |
| copy-reset-fails-late | copy:only-the-unfinished-table-again | PASS | 1 chunks |
| copy-reset-fails-late | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=12; rolled_back=1 |
| copy-reset-fails-late | converged:after-recovery | PASS |  |
| copy-reset-fails-late | dlq:after-recovery | PASS | [] |
| copy-reset-fails-late | converged:after-live-writes | PASS |  |
| copy-reset-fails-late | dlq:after-live-writes | PASS | [] |
| copy-reset-fails-late | converged:after-second-restart | PASS |  |
| copy-reset-fails-late | dlq:after-second-restart | PASS | [] |
| copy-reset-fails-late | automatic:no-manual-repair-event | PASS |  |
| mx-forced-nokey-cdc-chunk-panic-ins | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that ends partway ends in the rows of its source |
| mx-forced-nokey-cdc-chunk-panic-ins | converged:baseline | PASS |  |
| mx-forced-nokey-cdc-chunk-panic-ins | dlq:baseline | PASS | [] |
| mx-forced-nokey-cdc-chunk-panic-ins | copy:fault-is-inside-the-copy | PASS |  |
| mx-forced-nokey-cdc-chunk-panic-ins | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 3: panic |
| mx-forced-nokey-cdc-chunk-panic-ins | copy:exact-and-never-healthy-while-wrong | PASS | 32 transactions, 34 samples; 726ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > error: a_side=error b_doomed=error m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=snapshotting z_tail=needs_resync; exact and healthy 1.2s after the last write |
| mx-forced-nokey-cdc-chunk-panic-ins | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1017; rolled_back=113 |
| mx-forced-nokey-cdc-chunk-panic-ins | converged:after-recovery | PASS |  |
| mx-forced-nokey-cdc-chunk-panic-ins | dlq:after-recovery | PASS | [] |
| mx-forced-nokey-cdc-chunk-panic-ins | converged:after-live-writes | PASS |  |
| mx-forced-nokey-cdc-chunk-panic-ins | dlq:after-live-writes | PASS | [] |
| mx-forced-nokey-cdc-chunk-panic-ins | converged:after-second-restart | PASS |  |
| mx-forced-nokey-cdc-chunk-panic-ins | dlq:after-second-restart | PASS | [] |
| mx-forced-nokey-cdc-chunk-panic-ins | automatic:no-manual-repair-event | PASS |  |
| mx-forced-int-cdc-handoff-error-upd | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that ends partway ends in the rows of its source |
| mx-forced-int-cdc-handoff-error-upd | converged:baseline | PASS |  |
| mx-forced-int-cdc-handoff-error-upd | dlq:baseline | PASS | [] |
| mx-forced-int-cdc-handoff-error-upd | copy:fault-is-inside-the-copy | PASS |  |
| mx-forced-int-cdc-handoff-error-upd | interrupts at cdc.after_ingest | PASS | failpoint cdc.after_ingest hit 1: error |
| mx-forced-int-cdc-handoff-error-upd | copy:exact-and-never-healthy-while-wrong | PASS | 29 transactions, 34 samples; 315ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > snapshotting: a_side=pending b_doomed=pending m_subject=pending z_tail=pending > error: a_side=error b_doomed=error m_subject=error z_tail=error; exact and healthy 1.3s after the last write |
| mx-forced-int-cdc-handoff-error-upd | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1017; rolled_back=113 |
| mx-forced-int-cdc-handoff-error-upd | converged:after-recovery | PASS |  |
| mx-forced-int-cdc-handoff-error-upd | dlq:after-recovery | PASS | [] |
| mx-forced-int-cdc-handoff-error-upd | converged:after-live-writes | PASS |  |
| mx-forced-int-cdc-handoff-error-upd | dlq:after-live-writes | PASS | [] |
| mx-forced-int-cdc-handoff-error-upd | converged:after-second-restart | PASS |  |
| mx-forced-int-cdc-handoff-error-upd | dlq:after-second-restart | PASS | [] |
| mx-forced-int-cdc-handoff-error-upd | automatic:no-manual-repair-event | PASS |  |
| mx-partial-nokey-cdc-whole-kill-ins | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that ends partway ends in the rows of its source |
| mx-partial-nokey-cdc-whole-kill-ins | converged:baseline | PASS |  |
| mx-partial-nokey-cdc-whole-kill-ins | dlq:baseline | PASS | [] |
| mx-partial-nokey-cdc-whole-kill-ins | copy:fault-is-inside-the-copy | PASS |  |
| mx-partial-nokey-cdc-whole-kill-ins | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 2: aborting |
| mx-partial-nokey-cdc-whole-kill-ins | durable-before-restart:fault-snapshot.table.before_complete | PASS | {"checkpoints":[{"db_id":"db_2d88e2d903d96c7bf4e0baa2df5c6d7d","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-31409","binlog_file":"mysql-bin.000003","binlog_pos":79908075,"poll_cursors_json":null,"updated_at":"2026-12-23T04:16:50.755302534+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mx-partial-nokey-cdc-whole-kill-ins | churn:during-crash:snapshot.table.before_complete | PASS | commits=113→116 |
| mx-partial-nokey-cdc-whole-kill-ins | copy:exact-and-never-healthy-while-wrong | PASS | 77 transactions, 48 samples; 1039ms; streaming: a_side=streaming b_doomed=snapshotting m_subject=snapshotting z_tail=snapshotting > streaming: a_side=streaming b_doomed=snapshotting m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=snapshotting z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=streaming z_tail=needs_resync; exact and healthy 1.3s after the last write |
| mx-partial-nokey-cdc-whole-kill-ins | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=981; rolled_back=108 |
| mx-partial-nokey-cdc-whole-kill-ins | converged:after-recovery | PASS |  |
| mx-partial-nokey-cdc-whole-kill-ins | dlq:after-recovery | PASS | [] |
| mx-partial-nokey-cdc-whole-kill-ins | converged:after-live-writes | PASS |  |
| mx-partial-nokey-cdc-whole-kill-ins | dlq:after-live-writes | PASS | [] |
| mx-partial-nokey-cdc-whole-kill-ins | converged:after-second-restart | PASS |  |
| mx-partial-nokey-cdc-whole-kill-ins | dlq:after-second-restart | PASS | [] |
| mx-partial-nokey-cdc-whole-kill-ins | automatic:no-manual-repair-event | PASS |  |
| mx-resync-nokey-cdc-final-kill-ins | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that ends partway ends in the rows of its source |
| mx-resync-nokey-cdc-final-kill-ins | converged:baseline | PASS |  |
| mx-resync-nokey-cdc-final-kill-ins | dlq:baseline | PASS | [] |
| mx-resync-nokey-cdc-final-kill-ins | copy:fault-is-inside-the-copy | PASS |  |
| mx-resync-nokey-cdc-final-kill-ins | interrupts at snapshot.before_bookkeeping | PASS | failpoint snapshot.before_bookkeeping hit 1: aborting |
| mx-resync-nokey-cdc-final-kill-ins | durable-before-restart:fault-snapshot.before_bookkeeping | PASS | {"checkpoints":[{"db_id":"db_bd4469cd05bba09843d8f8c1f39121ae","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-32496","binlog_file":"mysql-bin.000003","binlog_pos":86634985,"poll_cursors_json":null,"updated_at":"2026-12-23T04:17:33.184447466+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mx-resync-nokey-cdc-final-kill-ins | churn:during-crash:snapshot.before_bookkeeping | PASS | commits=147→151 |
| mx-resync-nokey-cdc-final-kill-ins | copy:exact-and-never-healthy-while-wrong | PASS | 58 transactions, 51 samples; 312ms; streaming: a_side=streaming b_doomed=streaming m_subject=snapshotting z_tail=streaming; exact and healthy 1.3s after the last write |
| mx-resync-nokey-cdc-final-kill-ins | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=949; rolled_back=105 |
| mx-resync-nokey-cdc-final-kill-ins | converged:after-recovery | PASS |  |
| mx-resync-nokey-cdc-final-kill-ins | dlq:after-recovery | PASS | [] |
| mx-resync-nokey-cdc-final-kill-ins | converged:after-live-writes | PASS |  |
| mx-resync-nokey-cdc-final-kill-ins | dlq:after-live-writes | PASS | [] |
| mx-resync-nokey-cdc-final-kill-ins | converged:after-second-restart | PASS |  |
| mx-resync-nokey-cdc-final-kill-ins | dlq:after-second-restart | PASS | [] |
| mx-resync-nokey-cdc-final-kill-ins | automatic:no-manual-repair-event | PASS |  |
| mx-first-text-poll-chunk-kill-droptab | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that ends partway ends in the rows of its source |
| mx-first-text-poll-chunk-kill-droptab | converged:baseline | PASS |  |
| mx-first-text-poll-chunk-kill-droptab | dlq:baseline | PASS | [] |
| mx-first-text-poll-chunk-kill-droptab | copy:fault-is-inside-the-copy | PASS |  |
| mx-first-text-poll-chunk-kill-droptab | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 3: aborting |
| mx-first-text-poll-chunk-kill-droptab | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_67ab56a49ef1e5c855de904ec9f4aba4","kind":"gtid","gtid_set":"e1d2c3b4-a5f6-4789-8abc-0000000009a1:1,efc4cdab-fe84-11f1-ba9c-e6f0c2ab67ef:1-33521","binlog_file":"mysql-bin.000003","binlog_pos":93293094,"poll_cursors_json":null,"updated_at":"2026-12-23T04:18:14.948602442+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mx-first-text-poll-chunk-kill-droptab | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=79→81 |
| mx-first-text-poll-chunk-kill-droptab | copy:exact-and-never-healthy-while-wrong | PASS | 160 transactions, 224 samples; 5294ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > snapshotting: a_side=snapshotting b_doomed=snapshotting m_subject=snapshotting z_tail=snapshotting > snapshotting: a_side=snapshotting b_doomed=excluded m_subject=snapshotting z_tail=snapshotting > snapshotting: a_side=pending b_doomed=excluded m_subject=snapshotting z_tail=snapshotting > snapshotting: a_side=pending b_doomed=excluded m_subject=pending z_tail=snapshotting > polling: a_side=polling b_doomed=excluded m_subject=pending z_tail=pending; exact and healthy 6.6s after the last write |
| mx-first-text-poll-chunk-kill-droptab | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=369; rolled_back=41 |
| mx-first-text-poll-chunk-kill-droptab | converged:after-recovery | PASS |  |
| mx-first-text-poll-chunk-kill-droptab | dlq:after-recovery | PASS | [] |
| mx-first-text-poll-chunk-kill-droptab | converged:after-live-writes | PASS |  |
| mx-first-text-poll-chunk-kill-droptab | dlq:after-live-writes | PASS | [] |
| mx-first-text-poll-chunk-kill-droptab | converged:after-second-restart | PASS |  |
| mx-first-text-poll-chunk-kill-droptab | dlq:after-second-restart | PASS | [] |
| mx-first-text-poll-chunk-kill-droptab | automatic:no-manual-repair-event | PASS |  |
| mx-forced-text-poll-final-error-del | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that ends partway ends in the rows of its source |
| mx-forced-text-poll-final-error-del | converged:baseline | PASS |  |
| mx-forced-text-poll-final-error-del | dlq:baseline | PASS | [] |
| mx-forced-text-poll-final-error-del | copy:fault-is-inside-the-copy | PASS |  |
| mx-forced-text-poll-final-error-del | interrupts at snapshot.before_bookkeeping | PASS | failpoint snapshot.before_bookkeeping hit 1: error |
| mx-forced-text-poll-final-error-del | copy:exact-and-never-healthy-while-wrong | PASS | 79 transactions, 254 samples; 5256ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > snapshotting: a_side=pending b_doomed=pending m_subject=pending z_tail=snapshotting > snapshotting: a_side=pending b_doomed=pending m_subject=pending z_tail=pending > polling: a_side=polling b_doomed=polling m_subject=pending z_tail=pending > polling: a_side=polling b_doomed=polling m_subject=polling z_tail=pending > error: a_side=error b_doomed=error m_subject=error z_tail=error > polling: a_side=polling b_doomed=error m_subject=error z_tail=error > polling: a_side=polling b_doomed=polling m_subject=error z_tail=error > polling: a_side=polling b_doomed=polling m_subject=polling z_tail=error; exact and healthy 6.8s after the last write |
| mx-forced-text-poll-final-error-del | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=594; rolled_back=66 |
| mx-forced-text-poll-final-error-del | converged:after-recovery | PASS |  |
| mx-forced-text-poll-final-error-del | dlq:after-recovery | PASS | [] |
| mx-forced-text-poll-final-error-del | converged:after-live-writes | PASS |  |
| mx-forced-text-poll-final-error-del | dlq:after-live-writes | PASS | [] |
| mx-forced-text-poll-final-error-del | converged:after-second-restart | PASS |  |
| mx-forced-text-poll-final-error-del | dlq:after-second-restart | PASS | [] |
| mx-forced-text-poll-final-error-del | automatic:no-manual-repair-event | PASS |  |
| mx-forced-comp-cdc-whole-error-droptab | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that ends partway ends in the rows of its source |
| mx-forced-comp-cdc-whole-error-droptab | converged:baseline | PASS |  |
| mx-forced-comp-cdc-whole-error-droptab | dlq:baseline | PASS | [] |
| mx-forced-comp-cdc-whole-error-droptab | copy:fault-is-inside-the-copy | PASS |  |
| mx-forced-comp-cdc-whole-error-droptab | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 3: error |
| mx-forced-comp-cdc-whole-error-droptab | copy:exact-and-never-healthy-while-wrong | PASS | 82 transactions, 106 samples; 2698ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > snapshotting: a_side=pending b_doomed=pending m_subject=needs_resync z_tail=needs_resync > error: a_side=error b_doomed=error m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=error m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=excluded m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=excluded m_subject=snapshotting z_tail=needs_resync; exact and healthy 3.1s after the last write |
| mx-forced-comp-cdc-whole-error-droptab | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=300; rolled_back=33 |
| mx-forced-comp-cdc-whole-error-droptab | converged:after-recovery | PASS |  |
| mx-forced-comp-cdc-whole-error-droptab | dlq:after-recovery | PASS | [] |
| mx-forced-comp-cdc-whole-error-droptab | converged:after-live-writes | PASS |  |
| mx-forced-comp-cdc-whole-error-droptab | dlq:after-live-writes | PASS | [] |
| mx-forced-comp-cdc-whole-error-droptab | converged:after-second-restart | PASS |  |
| mx-forced-comp-cdc-whole-error-droptab | dlq:after-second-restart | PASS | [] |
| mx-forced-comp-cdc-whole-error-droptab | automatic:no-manual-repair-event | PASS |  |
| mx-forced-nokey-cdc-read-lost-dropcol | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that ends partway ends in the rows of its source |
| mx-forced-nokey-cdc-read-lost-dropcol | converged:baseline | PASS |  |
| mx-forced-nokey-cdc-read-lost-dropcol | dlq:baseline | PASS | [] |
| mx-forced-nokey-cdc-read-lost-dropcol | copy:fault-is-inside-the-copy | PASS |  |
| mx-forced-nokey-cdc-read-lost-dropcol | copy:exact-and-never-healthy-while-wrong | PASS | 54 transactions, 75 samples; cut at page 1; 2094ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > snapshotting: a_side=pending b_doomed=pending m_subject=needs_resync z_tail=needs_resync > error: a_side=error b_doomed=error m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=error m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=snapshotting z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=streaming z_tail=needs_resync; exact and healthy 1.8s after the last write |
| mx-forced-nokey-cdc-read-lost-dropcol | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=211; rolled_back=23 |
| mx-forced-nokey-cdc-read-lost-dropcol | converged:after-recovery | PASS |  |
| mx-forced-nokey-cdc-read-lost-dropcol | dlq:after-recovery | PASS | [] |
| mx-forced-nokey-cdc-read-lost-dropcol | converged:after-live-writes | PASS |  |
| mx-forced-nokey-cdc-read-lost-dropcol | dlq:after-live-writes | PASS | [] |
| mx-forced-nokey-cdc-read-lost-dropcol | converged:after-second-restart | PASS |  |
| mx-forced-nokey-cdc-read-lost-dropcol | dlq:after-second-restart | PASS | [] |
| mx-forced-nokey-cdc-read-lost-dropcol | automatic:no-manual-repair-event | PASS |  |
| owed-source-changed-schema | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| owed-source-changed-schema | converged:baseline | PASS |  |
| owed-source-changed-schema | dlq:baseline | PASS | [] |
| owed-source-changed-schema | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 58 samples; exact and healthy 3.3s after the last write |
| owed-source-changed-schema | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=150; rolled_back=16 |
| owed-source-changed-schema | converged:after-recovery | PASS |  |
| owed-source-changed-schema | dlq:after-recovery | PASS | [] |
| owed-source-changed-schema | converged:after-live-writes | PASS |  |
| owed-source-changed-schema | dlq:after-live-writes | PASS | [] |
| owed-source-changed-schema | converged:after-second-restart | PASS |  |
| owed-source-changed-schema | dlq:after-second-restart | PASS | [] |
| owed-source-changed-schema | automatic:no-manual-repair-event | PASS |  |
| owed-new-table | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| owed-new-table | converged:baseline | PASS |  |
| owed-new-table | dlq:baseline | PASS | [] |
| owed-new-table | interrupts at snapshot.before_targets | PASS | failpoint snapshot.before_targets hit 1: error |
| owed-new-table | copy:exact-and-never-healthy-while-wrong | PASS | 52 transactions, 60 samples; exact and healthy 18.1s after the last write |
| owed-new-table | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=404; rolled_back=44 |
| owed-new-table | converged:after-recovery | PASS |  |
| owed-new-table | dlq:after-recovery | PASS | [] |
| owed-new-table | converged:after-live-writes | PASS |  |
| owed-new-table | dlq:after-live-writes | PASS | [] |
| owed-new-table | converged:after-second-restart | PASS |  |
| owed-new-table | dlq:after-second-restart | PASS | [] |
| owed-new-table | automatic:no-manual-repair-event | PASS |  |
| owed-pause | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| owed-pause | converged:baseline | PASS |  |
| owed-pause | dlq:baseline | PASS | [] |
| owed-pause | owed:a-pause-holds | PASS | 0 statements, reads paused |
| owed-pause | copy:exact-and-never-healthy-while-wrong | PASS | 389 transactions, 72 samples; exact and healthy 4.7s after the last write |
| owed-pause | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=568; rolled_back=63 |
| owed-pause | converged:after-recovery | PASS |  |
| owed-pause | dlq:after-recovery | PASS | [] |
| owed-pause | converged:after-live-writes | PASS |  |
| owed-pause | dlq:after-live-writes | PASS | [] |
| owed-pause | converged:after-second-restart | PASS |  |
| owed-pause | dlq:after-second-restart | PASS | [] |
| owed-pause | automatic:no-manual-repair-event | PASS |  |
| owed-pause-while-probing | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| owed-pause-while-probing | converged:baseline | PASS |  |
| owed-pause-while-probing | dlq:baseline | PASS | [] |
| owed-pause-while-probing | owed:reads-as-paused | PASS | {"database_id":"db_4b3911f97d4da5f9f0f56832b7f2c7ff","state":"paused","effective_mode":"paused","job":null,"replication":{"caught_up":false,"watermark":"unknown","unverified_tables":0,"incomplete_tables":0,"quarantined_tables":0,"awaiting_copy_tables":0,"copying_tables":0,"missing_tables":0,"paused_tables":0,"paused_stale_tables":0,"pending_repair_tables":0,"checkpoint_age_seconds":3.763267622},"t |
| owed-pause-while-probing | copy:exact-and-never-healthy-while-wrong | PASS | 162 transactions, 126 samples; exact and healthy 1.9s after the last write |
| owed-pause-while-probing | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=290; rolled_back=32 |
| owed-pause-while-probing | converged:after-recovery | PASS |  |
| owed-pause-while-probing | dlq:after-recovery | PASS | [] |
| owed-pause-while-probing | converged:after-live-writes | PASS |  |
| owed-pause-while-probing | dlq:after-live-writes | PASS | [] |
| owed-pause-while-probing | converged:after-second-restart | PASS |  |
| owed-pause-while-probing | dlq:after-second-restart | PASS | [] |
| owed-pause-while-probing | automatic:no-manual-repair-event | PASS |  |
| owed-forced-then-plain | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| owed-forced-then-plain | converged:baseline | PASS |  |
| owed-forced-then-plain | dlq:baseline | PASS | [] |
| owed-forced-then-plain | interrupts at snapshot.before_targets | PASS | failpoint snapshot.before_targets hit 1: error |
| owed-forced-then-plain | copy:exact-and-never-healthy-while-wrong | PASS | 404 transactions, 71 samples; exact and healthy 5.2s after the last write |
| owed-forced-then-plain | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=627; rolled_back=69 |
| owed-forced-then-plain | converged:after-recovery | PASS |  |
| owed-forced-then-plain | dlq:after-recovery | PASS | [] |
| owed-forced-then-plain | converged:after-live-writes | PASS |  |
| owed-forced-then-plain | dlq:after-live-writes | PASS | [] |
| owed-forced-then-plain | converged:after-second-restart | PASS |  |
| owed-forced-then-plain | dlq:after-second-restart | PASS | [] |
| owed-forced-then-plain | automatic:no-manual-repair-event | PASS |  |
| owed-cancelled-by-reset | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| owed-cancelled-by-reset | converged:baseline | PASS |  |
| owed-cancelled-by-reset | dlq:baseline | PASS | [] |
| owed-cancelled-by-reset | interrupts at reset.before_metadata_wipe | PASS | failpoint reset.before_metadata_wipe hit 1: error |
| owed-cancelled-by-reset | owed:the-reset-did-not-complete | PASS | Error: /api/databases/db_05dbc87689c0b92ecc60621b214876ab/reset: HTTP 500: {"error":"failpoint reset.before_metadata_wipe"} |
| owed-cancelled-by-reset | owed:cycles-went-on | PASS | transaction 271 of 272; [["a_side","streaming"],["b_doomed","streaming"],["m_subject","streaming"],["z_tail","streaming"]] |
| owed-cancelled-by-reset | copy:exact-and-never-healthy-while-wrong | PASS | 374 transactions, 213 samples; exact and healthy 2.1s after the last write |
| owed-cancelled-by-reset | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=984; rolled_back=109 |
| owed-cancelled-by-reset | converged:after-recovery | PASS |  |
| owed-cancelled-by-reset | dlq:after-recovery | PASS | [] |
| owed-cancelled-by-reset | converged:after-live-writes | PASS |  |
| owed-cancelled-by-reset | dlq:after-live-writes | PASS | [] |
| owed-cancelled-by-reset | converged:after-second-restart | PASS |  |
| owed-cancelled-by-reset | dlq:after-second-restart | PASS | [] |
| owed-cancelled-by-reset | automatic:no-manual-repair-event | PASS |  |
| owed-never-probed | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| owed-never-probed | converged:baseline | PASS |  |
| owed-never-probed | dlq:baseline | PASS | [] |
| owed-never-probed | owed:unprobed-does-not-loop | PASS | accepted; 1 runs, 1825 statements in 35s, reads streaming:  |
| owed-never-probed | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 738 samples; exact and healthy 1.5s after the last write |
| owed-never-probed | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=702; rolled_back=78 |
| owed-never-probed | converged:after-recovery | PASS |  |
| owed-never-probed | dlq:after-recovery | PASS | [] |
| owed-never-probed | converged:after-live-writes | PASS |  |
| owed-never-probed | dlq:after-live-writes | PASS | [] |
| owed-never-probed | converged:after-second-restart | PASS |  |
| owed-never-probed | dlq:after-second-restart | PASS | [] |
| owed-never-probed | automatic:no-manual-repair-event | PASS |  |
| purge-recovery-cancelled-probing | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| purge-recovery-cancelled-probing | converged:baseline | PASS |  |
| purge-recovery-cancelled-probing | dlq:baseline | PASS | [] |
| purge-recovery-cancelled-probing | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_b631302bb18b81163e8a8cca02f60463 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1, |
| purge-recovery-cancelled-probing | copy:exact-and-never-healthy-while-wrong | PASS | 340 transactions, 66 samples; the resync was accepted; soon after: a_side is refused; soon after: m_subject answers with 150/150; soon after: z_tail answers with 100/100; exact and healthy 1.9s after the last write |
| purge-recovery-cancelled-probing | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=409; rolled_back=45 |
| purge-recovery-cancelled-probing | converged:after-recovery | PASS |  |
| purge-recovery-cancelled-probing | dlq:after-recovery | PASS | [] |
| purge-recovery-cancelled-probing | converged:after-live-writes | PASS |  |
| purge-recovery-cancelled-probing | dlq:after-live-writes | PASS | [] |
| purge-recovery-cancelled-probing | converged:after-second-restart | PASS |  |
| purge-recovery-cancelled-probing | dlq:after-second-restart | PASS | [] |
| purge-recovery-cancelled-probing | automatic:no-manual-repair-event | PASS |  |
| purge-recovery-cancelled-copying | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| purge-recovery-cancelled-copying | converged:baseline | PASS |  |
| purge-recovery-cancelled-copying | dlq:baseline | PASS | [] |
| purge-recovery-cancelled-copying | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_38e881e469f122ec08e2d09d45306683 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1, |
| purge-recovery-cancelled-copying | copy:exact-and-never-healthy-while-wrong | PASS | 355 transactions, 47 samples; the resync was accepted; soon after: a_side is refused; soon after: m_subject is refused; soon after: z_tail is refused; exact and healthy 3.1s after the last write |
| purge-recovery-cancelled-copying | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=990; rolled_back=109 |
| purge-recovery-cancelled-copying | converged:after-recovery | PASS |  |
| purge-recovery-cancelled-copying | dlq:after-recovery | PASS | [] |
| purge-recovery-cancelled-copying | converged:after-live-writes | PASS |  |
| purge-recovery-cancelled-copying | dlq:after-live-writes | PASS | [] |
| purge-recovery-cancelled-copying | converged:after-second-restart | PASS |  |
| purge-recovery-cancelled-copying | dlq:after-second-restart | PASS | [] |
| purge-recovery-cancelled-copying | automatic:no-manual-repair-event | PASS |  |
| purge-recovery-paused-probe | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| purge-recovery-paused-probe | converged:baseline | PASS |  |
| purge-recovery-paused-probe | dlq:baseline | PASS | [] |
| purge-recovery-paused-probe | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_46e43d4e2fd45316c42c8ab2ef97f9c7 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1, |
| purge-recovery-paused-probe | copy:exact-and-never-healthy-while-wrong | PASS | 295 transactions, 63 samples; while paused: a_side answers with 100/100; while paused: m_subject answers with 150/150; while paused: z_tail answers with 100/100; soon after: a_side answers with 100/100; soon after: m_subject answers with 150/150; soon after: z_tail answers with 100/100; exact and healthy 3.4s after the last write |
| purge-recovery-paused-probe | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=378; rolled_back=41 |
| purge-recovery-paused-probe | converged:after-recovery | PASS |  |
| purge-recovery-paused-probe | dlq:after-recovery | PASS | [] |
| purge-recovery-paused-probe | converged:after-live-writes | PASS |  |
| purge-recovery-paused-probe | dlq:after-live-writes | PASS | [] |
| purge-recovery-paused-probe | converged:after-second-restart | PASS |  |
| purge-recovery-paused-probe | dlq:after-second-restart | PASS | [] |
| purge-recovery-paused-probe | automatic:no-manual-repair-event | PASS |  |
| purge-recovery-killed-probing | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| purge-recovery-killed-probing | converged:baseline | PASS |  |
| purge-recovery-killed-probing | dlq:baseline | PASS | [] |
| purge-recovery-killed-probing | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_97ed2630d774677889e29d3414b5cb6a rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1, |
| purge-recovery-killed-probing | copy:exact-and-never-healthy-while-wrong | PASS | 167 transactions, 90 samples; soon after: a_side answers with 100/100; soon after: m_subject answers with 150/150; soon after: z_tail answers with 100/100; exact and healthy 2.9s after the last write |
| purge-recovery-killed-probing | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=262; rolled_back=29 |
| purge-recovery-killed-probing | converged:after-recovery | PASS |  |
| purge-recovery-killed-probing | dlq:after-recovery | PASS | [] |
| purge-recovery-killed-probing | converged:after-live-writes | PASS |  |
| purge-recovery-killed-probing | dlq:after-live-writes | PASS | [] |
| purge-recovery-killed-probing | converged:after-second-restart | PASS |  |
| purge-recovery-killed-probing | dlq:after-second-restart | PASS | [] |
| purge-recovery-killed-probing | automatic:no-manual-repair-event | PASS |  |
| purge-recovery-killed-copying-addcol | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| purge-recovery-killed-copying-addcol | converged:baseline | PASS |  |
| purge-recovery-killed-copying-addcol | dlq:baseline | PASS | [] |
| purge-recovery-killed-copying-addcol | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_580ec657e73b51f7e7c63cc15f511fb1 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1, |
| purge-recovery-killed-copying-addcol | copy:exact-and-never-healthy-while-wrong | PASS | 224 transactions, 105 samples; soon after: a_side answers with 100/100; soon after: m_subject answers with 150/150; soon after: z_tail answers with 100/100; exact and healthy 3.5s after the last write |
| purge-recovery-killed-copying-addcol | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=287; rolled_back=31 |
| purge-recovery-killed-copying-addcol | converged:after-recovery | PASS |  |
| purge-recovery-killed-copying-addcol | dlq:after-recovery | PASS | [] |
| purge-recovery-killed-copying-addcol | converged:after-live-writes | PASS |  |
| purge-recovery-killed-copying-addcol | dlq:after-live-writes | PASS | [] |
| purge-recovery-killed-copying-addcol | converged:after-second-restart | PASS |  |
| purge-recovery-killed-copying-addcol | dlq:after-second-restart | PASS | [] |
| purge-recovery-killed-copying-addcol | automatic:no-manual-repair-event | PASS |  |
| purge-recovery-killed-copying-dropcol | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| purge-recovery-killed-copying-dropcol | converged:baseline | PASS |  |
| purge-recovery-killed-copying-dropcol | dlq:baseline | PASS | [] |
| purge-recovery-killed-copying-dropcol | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_e3e70108f6c17d517700d754998b0d1f rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is 'e1d2c3b4-a5f6-4789-8abc-0000000009a1:1, |
| purge-recovery-killed-copying-dropcol | copy:exact-and-never-healthy-while-wrong | PASS | 208 transactions, 72 samples; soon after: a_side answers with 100/100; soon after: m_subject answers with 150/150; soon after: z_tail is refused; exact and healthy 2.5s after the last write |
| purge-recovery-killed-copying-dropcol | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=245; rolled_back=27 |
| purge-recovery-killed-copying-dropcol | converged:after-recovery | PASS |  |
| purge-recovery-killed-copying-dropcol | dlq:after-recovery | PASS | [] |
| purge-recovery-killed-copying-dropcol | converged:after-live-writes | PASS |  |
| purge-recovery-killed-copying-dropcol | dlq:after-live-writes | PASS | [] |
| purge-recovery-killed-copying-dropcol | converged:after-second-restart | PASS |  |
| purge-recovery-killed-copying-dropcol | dlq:after-second-restart | PASS | [] |
| purge-recovery-killed-copying-dropcol | automatic:no-manual-repair-event | PASS |  |
| owed-created-table-backup | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| owed-created-table-backup | converged:baseline | PASS |  |
| owed-created-table-backup | dlq:baseline | PASS | [] |
| owed-created-table-backup | copy:exact-and-never-healthy-while-wrong | PASS | 466 transactions, 419 samples; the backup was accepted; attempts began with completed_chunks=0, completed_chunks=0; exact and healthy 2.1s after the last write |
| owed-created-table-backup | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=574; rolled_back=63 |
| owed-created-table-backup | converged:after-recovery | PASS |  |
| owed-created-table-backup | dlq:after-recovery | PASS | [] |
| owed-created-table-backup | converged:after-live-writes | PASS |  |
| owed-created-table-backup | dlq:after-live-writes | PASS | [] |
| owed-created-table-backup | converged:after-second-restart | PASS |  |
| owed-created-table-backup | dlq:after-second-restart | PASS | [] |
| owed-created-table-backup | automatic:no-manual-repair-event | PASS |  |
| fk-parent-rekeyed | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| fk-parent-rekeyed | converged:baseline | PASS |  |
| fk-parent-rekeyed | dlq:baseline | PASS | [] |
| fk-parent-rekeyed | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 137 samples; the child reads error when the parent failed; 300 child rows at the source before the change, 300 after; exact and healthy 6.3s after the last write |
| fk-parent-rekeyed | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=226; rolled_back=25 |
| fk-parent-rekeyed | converged:after-recovery | PASS |  |
| fk-parent-rekeyed | dlq:after-recovery | PASS | [] |
| fk-parent-rekeyed | converged:after-live-writes | PASS |  |
| fk-parent-rekeyed | dlq:after-live-writes | PASS | [] |
| fk-parent-rekeyed | converged:after-second-restart | PASS |  |
| fk-parent-rekeyed | dlq:after-second-restart | PASS | [] |
| fk-parent-rekeyed | automatic:no-manual-repair-event | PASS |  |
| fk-grandchild-replaced | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| fk-grandchild-replaced | converged:baseline | PASS |  |
| fk-grandchild-replaced | dlq:baseline | PASS | [] |
| fk-grandchild-replaced | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 639 samples; the child reads error when the parent failed; 300 child rows at the source before the change, 297 after; exact and healthy 31.3s after the last write |
| fk-grandchild-replaced | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=654; rolled_back=72 |
| fk-grandchild-replaced | converged:after-recovery | PASS |  |
| fk-grandchild-replaced | dlq:after-recovery | PASS | [] |
| fk-grandchild-replaced | converged:after-live-writes | PASS |  |
| fk-grandchild-replaced | dlq:after-live-writes | PASS | [] |
| fk-grandchild-replaced | converged:after-second-restart | PASS |  |
| fk-grandchild-replaced | dlq:after-second-restart | PASS | [] |
| fk-grandchild-replaced | automatic:no-manual-repair-event | PASS |  |
| fk-grandchild-rekeyed | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| fk-grandchild-rekeyed | converged:baseline | PASS |  |
| fk-grandchild-rekeyed | dlq:baseline | PASS | [] |
| fk-grandchild-rekeyed | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 1179 samples; the child reads error when the parent failed; 300 child rows at the source before the change, 300 after; exact and healthy 62.3s after the last write |
| fk-grandchild-rekeyed | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1079; rolled_back=119 |
| fk-grandchild-rekeyed | converged:after-recovery | PASS |  |
| fk-grandchild-rekeyed | dlq:after-recovery | PASS | [] |
| fk-grandchild-rekeyed | converged:after-live-writes | PASS |  |
| fk-grandchild-rekeyed | dlq:after-live-writes | PASS | [] |
| fk-grandchild-rekeyed | converged:after-second-restart | PASS |  |
| fk-grandchild-rekeyed | dlq:after-second-restart | PASS | [] |
| fk-grandchild-rekeyed | automatic:no-manual-repair-event | PASS |  |
| fk-grandchild-deleted | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| fk-grandchild-deleted | converged:baseline | PASS |  |
| fk-grandchild-deleted | dlq:baseline | PASS | [] |
| fk-grandchild-deleted | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 627 samples; the child reads error when the parent failed; 300 child rows at the source before the change, 297 after; exact and healthy 31.6s after the last write |
| fk-grandchild-deleted | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=656; rolled_back=72 |
| fk-grandchild-deleted | converged:after-recovery | PASS |  |
| fk-grandchild-deleted | dlq:after-recovery | PASS | [] |
| fk-grandchild-deleted | converged:after-live-writes | PASS |  |
| fk-grandchild-deleted | dlq:after-live-writes | PASS | [] |
| fk-grandchild-deleted | converged:after-second-restart | PASS |  |
| fk-grandchild-deleted | dlq:after-second-restart | PASS | [] |
| fk-grandchild-deleted | automatic:no-manual-repair-event | PASS |  |
| fk-queued-then-panic | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| fk-queued-then-panic | converged:baseline | PASS |  |
| fk-queued-then-panic | dlq:baseline | PASS | [] |
| fk-queued-then-panic | interrupts at cdc.after_cascade_queue | PASS | failpoint cdc.after_cascade_queue hit 1: panic |
| fk-queued-then-panic | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 748 samples; exact and healthy 29.6s after the last write |
| fk-queued-then-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=866; rolled_back=96 |
| fk-queued-then-panic | converged:after-recovery | PASS |  |
| fk-queued-then-panic | dlq:after-recovery | PASS | [] |
| fk-queued-then-panic | converged:after-live-writes | PASS |  |
| fk-queued-then-panic | dlq:after-live-writes | PASS | [] |
| fk-queued-then-panic | converged:after-second-restart | PASS |  |
| fk-queued-then-panic | dlq:after-second-restart | PASS | [] |
| fk-queued-then-panic | automatic:no-manual-repair-event | PASS |  |
| fk-parent-rekeyed-killed | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| fk-parent-rekeyed-killed | converged:baseline | PASS |  |
| fk-parent-rekeyed-killed | dlq:baseline | PASS | [] |
| fk-parent-rekeyed-killed | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 845 samples; the child reads error when the parent failed; 300 child rows at the source before the change, 300 after; killed at SELECT `parent_id`,`line`,`body` FROM `sub_1c9a7e62`.`fk_child` ORDER BY `parent_id`,`line` LIMIT 10000 OFFSET 0; exact and healthy 1.4s after the last write |
| fk-parent-rekeyed-killed | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=999; rolled_back=111 |
| fk-parent-rekeyed-killed | converged:after-recovery | PASS |  |
| fk-parent-rekeyed-killed | dlq:after-recovery | PASS | [] |
| fk-parent-rekeyed-killed | converged:after-live-writes | PASS |  |
| fk-parent-rekeyed-killed | dlq:after-live-writes | PASS | [] |
| fk-parent-rekeyed-killed | converged:after-second-restart | PASS |  |
| fk-parent-rekeyed-killed | dlq:after-second-restart | PASS | [] |
| fk-parent-rekeyed-killed | automatic:no-manual-repair-event | PASS |  |
| owed-every-table-fails | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| owed-every-table-fails | converged:baseline | PASS |  |
| owed-every-table-fails | dlq:baseline | PASS | [] |
| owed-every-table-fails | interrupts at snapshot.chunk.before_ingest | PASS | failpoint snapshot.chunk.before_ingest hit 0: error |
| owed-every-table-fails | owed:not-live-without-a-whole-table | PASS | 0 samples:  |
| owed-every-table-fails | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 41 samples; exact and healthy 3.2s after the last write |
| owed-every-table-fails | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1557; rolled_back=173 |
| owed-every-table-fails | converged:after-recovery | PASS |  |
| owed-every-table-fails | dlq:after-recovery | PASS | [] |
| owed-every-table-fails | converged:after-live-writes | PASS |  |
| owed-every-table-fails | dlq:after-live-writes | PASS | [] |
| owed-every-table-fails | converged:after-second-restart | PASS |  |
| owed-every-table-fails | dlq:after-second-restart | PASS | [] |
| owed-every-table-fails | automatic:no-manual-repair-event | PASS |  |
| fence-truncate-int | contract | PASS | crates/pintail-cdc/src/lib.rs: what a table's own copy already holds is not applied again, and nothing later is left out |
| fence-truncate-int | converged:baseline | PASS |  |
| fence-truncate-int | dlq:baseline | PASS | [] |
| fence-truncate-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.5s after the last write |
| fence-truncate-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=132; rolled_back=14 |
| fence-truncate-int | converged:after-recovery | PASS |  |
| fence-truncate-int | dlq:after-recovery | PASS | [] |
| fence-truncate-int | converged:after-live-writes | PASS |  |
| fence-truncate-int | dlq:after-live-writes | PASS | [] |
| fence-truncate-int | converged:after-second-restart | PASS |  |
| fence-truncate-int | dlq:after-second-restart | PASS | [] |
| fence-truncate-int | automatic:no-manual-repair-event | PASS |  |
| fence-swap-before-nokey | contract | PASS | crates/pintail-cdc/src/lib.rs: what a table's own copy already holds is not applied again, and nothing later is left out |
| fence-swap-before-nokey | converged:baseline | PASS |  |
| fence-swap-before-nokey | dlq:baseline | PASS | [] |
| fence-swap-before-nokey | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 2.0s after the last write |
| fence-swap-before-nokey | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=201; rolled_back=22 |
| fence-swap-before-nokey | converged:after-recovery | PASS |  |
| fence-swap-before-nokey | dlq:after-recovery | PASS | [] |
| fence-swap-before-nokey | converged:after-live-writes | PASS |  |
| fence-swap-before-nokey | dlq:after-live-writes | PASS | [] |
| fence-swap-before-nokey | converged:after-second-restart | PASS |  |
| fence-swap-before-nokey | dlq:after-second-restart | PASS | [] |
| fence-swap-before-nokey | automatic:no-manual-repair-event | PASS |  |
| fence-drop-another-int | contract | PASS | crates/pintail-cdc/src/lib.rs: what a table's own copy already holds is not applied again, and nothing later is left out |
| fence-drop-another-int | converged:baseline | PASS |  |
| fence-drop-another-int | dlq:baseline | PASS | [] |
| fence-drop-another-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 1.4s after the last write |
| fence-drop-another-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=189; rolled_back=21 |
| fence-drop-another-int | converged:after-recovery | PASS |  |
| fence-drop-another-int | dlq:after-recovery | PASS | [] |
| fence-drop-another-int | converged:after-live-writes | PASS |  |
| fence-drop-another-int | dlq:after-live-writes | PASS | [] |
| fence-drop-another-int | converged:after-second-restart | PASS |  |
| fence-drop-another-int | dlq:after-second-restart | PASS | [] |
| fence-drop-another-int | automatic:no-manual-repair-event | PASS |  |
| fence-drop-recreate-int | contract | PASS | crates/pintail-cdc/src/lib.rs: what a table's own copy already holds is not applied again, and nothing later is left out |
| fence-drop-recreate-int | converged:baseline | PASS |  |
| fence-drop-recreate-int | dlq:baseline | PASS | [] |
| fence-drop-recreate-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 1.2s after the last write |
| fence-drop-recreate-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=189; rolled_back=21 |
| fence-drop-recreate-int | converged:after-recovery | PASS |  |
| fence-drop-recreate-int | dlq:after-recovery | PASS | [] |
| fence-drop-recreate-int | converged:after-live-writes | PASS |  |
| fence-drop-recreate-int | dlq:after-live-writes | PASS | [] |
| fence-drop-recreate-int | converged:after-second-restart | PASS |  |
| fence-drop-recreate-int | dlq:after-second-restart | PASS | [] |
| fence-drop-recreate-int | automatic:no-manual-repair-event | PASS |  |
| fence-drop-recreate-late-same-int | contract | PASS | crates/pintail-cdc/src/lib.rs: what a table's own copy already holds is not applied again, and nothing later is left out |
| fence-drop-recreate-late-same-int | converged:baseline | PASS |  |
| fence-drop-recreate-late-same-int | dlq:baseline | PASS | [] |
| fence-drop-recreate-late-same-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.7s after the last write |
| fence-drop-recreate-late-same-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=450; rolled_back=50 |
| fence-drop-recreate-late-same-int | converged:after-recovery | PASS |  |
| fence-drop-recreate-late-same-int | dlq:after-recovery | PASS | [] |
| fence-drop-recreate-late-same-int | converged:after-live-writes | PASS |  |
| fence-drop-recreate-late-same-int | dlq:after-live-writes | PASS | [] |
| fence-drop-recreate-late-same-int | converged:after-second-restart | PASS |  |
| fence-drop-recreate-late-same-int | dlq:after-second-restart | PASS | [] |
| fence-drop-recreate-late-same-int | automatic:no-manual-repair-event | PASS |  |
| fence-rename-known-early-int | contract | PASS | crates/pintail-cdc/src/lib.rs: what a table's own copy already holds is not applied again, and nothing later is left out |
| fence-rename-known-early-int | converged:baseline | PASS |  |
| fence-rename-known-early-int | dlq:baseline | PASS | [] |
| fence-rename-known-early-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 1.5s after the last write |
| fence-rename-known-early-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=207; rolled_back=23 |
| fence-rename-known-early-int | converged:after-recovery | PASS |  |
| fence-rename-known-early-int | dlq:after-recovery | PASS | [] |
| fence-rename-known-early-int | converged:after-live-writes | PASS |  |
| fence-rename-known-early-int | dlq:after-live-writes | PASS | [] |
| fence-rename-known-early-int | converged:after-second-restart | PASS |  |
| fence-rename-known-early-int | dlq:after-second-restart | PASS | [] |
| fence-rename-known-early-int | automatic:no-manual-repair-event | PASS |  |
| fence-renumbered-int | contract | PASS | crates/pintail-cdc/src/lib.rs: what a table's own copy already holds is not applied again, and nothing later is left out |
| fence-renumbered-int | converged:baseline | PASS |  |
| fence-renumbered-int | dlq:baseline | PASS | [] |
| fence-renumbered-int | fence:logs-are-renumbered | PASS | mysql-bin.000021 to mysql-bin.000001 |
| fence-renumbered-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 1.2s after the last write |
| fence-renumbered-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=89; rolled_back=9 |
| fence-renumbered-int | converged:after-recovery | PASS |  |
| fence-renumbered-int | dlq:after-recovery | PASS | [] |
| fence-renumbered-int | converged:after-live-writes | PASS |  |
| fence-renumbered-int | dlq:after-live-writes | PASS | [] |
| fence-renumbered-int | converged:after-second-restart | PASS |  |
| fence-renumbered-int | dlq:after-second-restart | PASS | [] |
| fence-renumbered-int | automatic:no-manual-repair-event | PASS |  |
| session-text-cdc | contract | PASS | crates/pintail-snapshot/src/lib.rs: a row read by a copy is the row the stream would have written |
| session-text-cdc | converged:baseline | PASS |  |
| session-text-cdc | dlq:baseline | PASS | [] |
| session-text-cdc | session:source-is-elsewhere | PASS | latin1, +05:30 |
| session-text-cdc | session:every-value-is-the-sources | PASS |  |
| session-text-cdc | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=261; rolled_back=29 |
| session-text-cdc | converged:after-recovery | PASS |  |
| session-text-cdc | dlq:after-recovery | PASS | [] |
| session-text-cdc | converged:after-live-writes | PASS |  |
| session-text-cdc | dlq:after-live-writes | PASS | [] |
| session-text-cdc | converged:after-second-restart | PASS |  |
| session-text-cdc | dlq:after-second-restart | PASS | [] |
| session-text-cdc | automatic:no-manual-repair-event | PASS |  |
| session-text-poll | contract | PASS | crates/pintail-snapshot/src/lib.rs: a row read by a copy is the row the stream would have written |
| session-text-poll | converged:baseline | PASS |  |
| session-text-poll | dlq:baseline | PASS | [] |
| session-text-poll | session:source-is-elsewhere | PASS | latin1, +05:30 |
| session-text-poll | session:every-value-is-the-sources | PASS |  |
| session-text-poll | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=258; rolled_back=28 |
| session-text-poll | converged:after-recovery | PASS |  |
| session-text-poll | dlq:after-recovery | PASS | [] |
| session-text-poll | converged:after-live-writes | PASS |  |
| session-text-poll | dlq:after-live-writes | PASS | [] |
| session-text-poll | converged:after-second-restart | PASS |  |
| session-text-poll | dlq:after-second-restart | PASS | [] |
| session-text-poll | automatic:no-manual-repair-event | PASS |  |
| session-wide-cdc | contract | PASS | crates/pintail-snapshot/src/lib.rs: a row read by a copy is the row the stream would have written |
| session-wide-cdc | converged:baseline | PASS |  |
| session-wide-cdc | dlq:baseline | PASS | [] |
| session-wide-cdc | session:source-is-elsewhere | PASS | latin1, +05:30 |
| session-wide-cdc | session:every-value-is-the-sources | PASS |  |
| session-wide-cdc | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=212; rolled_back=23 |
| session-wide-cdc | converged:after-recovery | PASS |  |
| session-wide-cdc | dlq:after-recovery | PASS | [] |
| session-wide-cdc | converged:after-live-writes | PASS |  |
| session-wide-cdc | dlq:after-live-writes | PASS | [] |
| session-wide-cdc | converged:after-second-restart | PASS |  |
| session-wide-cdc | dlq:after-second-restart | PASS | [] |
| session-wide-cdc | automatic:no-manual-repair-event | PASS |  |
| session-wide-poll | contract | PASS | crates/pintail-snapshot/src/lib.rs: a row read by a copy is the row the stream would have written |
| session-wide-poll | converged:baseline | PASS |  |
| session-wide-poll | dlq:baseline | PASS | [] |
| session-wide-poll | session:source-is-elsewhere | PASS | latin1, +05:30 |
| session-wide-poll | session:every-value-is-the-sources | PASS |  |
| session-wide-poll | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=206; rolled_back=22 |
| session-wide-poll | converged:after-recovery | PASS |  |
| session-wide-poll | dlq:after-recovery | PASS | [] |
| session-wide-poll | converged:after-live-writes | PASS |  |
| session-wide-poll | dlq:after-live-writes | PASS | [] |
| session-wide-poll | converged:after-second-restart | PASS |  |
| session-wide-poll | dlq:after-second-restart | PASS | [] |
| session-wide-poll | automatic:no-manual-repair-event | PASS |  |
| session-time-cdc | contract | PASS | crates/pintail-snapshot/src/lib.rs: a row read by a copy is the row the stream would have written |
| session-time-cdc | converged:baseline | PASS |  |
| session-time-cdc | dlq:baseline | PASS | [] |
| session-time-cdc | session:source-is-elsewhere | PASS | latin1, +05:30 |
| session-time-cdc | session:every-value-is-the-sources | PASS |  |
| session-time-cdc | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=208; rolled_back=23 |
| session-time-cdc | converged:after-recovery | PASS |  |
| session-time-cdc | dlq:after-recovery | PASS | [] |
| session-time-cdc | converged:after-live-writes | PASS |  |
| session-time-cdc | dlq:after-live-writes | PASS | [] |
| session-time-cdc | converged:after-second-restart | PASS |  |
| session-time-cdc | dlq:after-second-restart | PASS | [] |
| session-time-cdc | automatic:no-manual-repair-event | PASS |  |
| session-time-poll | contract | PASS | crates/pintail-snapshot/src/lib.rs: a row read by a copy is the row the stream would have written |
| session-time-poll | converged:baseline | PASS |  |
| session-time-poll | dlq:baseline | PASS | [] |
| session-time-poll | session:source-is-elsewhere | PASS | latin1, +05:30 |
| session-time-poll | session:every-value-is-the-sources | PASS |  |
| session-time-poll | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=243; rolled_back=27 |
| session-time-poll | converged:after-recovery | PASS |  |
| session-time-poll | dlq:after-recovery | PASS | [] |
| session-time-poll | converged:after-live-writes | PASS |  |
| session-time-poll | dlq:after-live-writes | PASS | [] |
| session-time-poll | converged:after-second-restart | PASS |  |
| session-time-poll | dlq:after-second-restart | PASS | [] |
| session-time-poll | automatic:no-manual-repair-event | PASS |  |
| database-neighbours-in-the-backlog | contract | PASS | crates/pintail-cdc/src/lib.rs: a dropped database sets aside its tables by their own names, and only its own |
| database-neighbours-in-the-backlog | converged:baseline | PASS |  |
| database-neighbours-in-the-backlog | dlq:baseline | PASS | [] |
| database-neighbours-in-the-backlog | database:the-log-has-every-drop | PASS | 38: DROP DATABASE `sub_872051c32` \| DROP DATABASE sub_872051c32 \| DROP DATABASE IF EXISTS sub_872051c32 \| drop schema if exists `sub_872051c32` \| /* gone */ DROP DATABASE IF EXISTS `sub_872051c32` \| DROP DATABASE`sub_872051c32` \| DROP DATABASE\n`sub_872051c32` \| DROP DATABASE `sub_872051c32` \| DROP DATABASE `sub_872051c3_old` \| DROP DATABASE sub_872051c3_old \| DROP DATABASE IF EXISTS sub_872051c3_old \| drop schema if exists `sub_872051c3_old` \| /* gone */ DROP DATABASE IF EXISTS `sub_872051c3_old` \| DROP DATABASE`sub_872051c3_old` \| DROP DATABASE\n`sub_872051c3_old` \| DROP DATABASE `sub_872051c3_old` \| DROP DATABASE `sub_872051c` \| DROP DATABASE sub_872051c \| DROP DATABASE IF EXISTS sub_872051c \| drop schema if exists `sub_872051c` \| /* gone */ DROP DATABASE IF EXISTS `sub_872051c` \| DROP DATABASE`sub_872051c` \| DROP DATABASE\n`sub_872051c` \| DROP DATABASE `sub_872051c` \| DROP DATABASE `sub_872051c3-x` \| drop schema if exists `sub_872051c3-x` \| /* gone */ DROP DATABASE IF EXISTS `sub_872051c3-x` \| DROP DATABASE`sub_872051c3-x` \| DROP DATABASE\n`sub_872051c3-x` \| DROP DATABASE `sub_872051c3-x` \| DROP DATABASE `x_sub_872051c3` \| DROP DATABASE x_sub_872051c3 \| DROP DATABASE IF EXISTS x_sub_872051c3 \| drop schema if exists `x_sub_872051c3` \| /* gone */ DROP DATABASE IF EXISTS `x_sub_872051c3` \| DROP DATABASE`x_sub_872051c3` \| DROP DATABASE\n`x_sub_872051c3` \| DROP DATABASE `x_sub_872051c3` |
| database-neighbours-in-the-backlog | database:another-one-changes-nothing | PASS | 5 other databases dropped |
| database-neighbours-in-the-backlog | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; logged: DROP DATABASE `sub_872051c32` \| DROP DATABASE sub_872051c32 \| DROP DATABASE IF EXISTS sub_872051c32 \| drop schema if exists `sub_872051c32` \| /* gone */ DROP DATABASE IF EXISTS `sub_872051c32` \| DROP DATABASE`sub_872051c32` \| DROP DATABASE\n`sub_872051c32` \| DROP DATABASE `sub_872051c32` \| DROP DATABASE `sub_872051c3_old` \| DROP DATABASE sub_872051c3_old \| DROP DATABASE IF EXISTS sub_872051c3_old \| drop schema if exists `sub_872051c3_old` \| /* gone */ DROP DATABASE IF EXISTS `sub_872051c3_old` \| DROP DATABASE`sub_872051c3_old` \| DROP DATABASE\n`sub_872051c3_old` \| DROP DATABASE `sub_872051c3_old` \| DROP DATABASE `sub_872051c` \| DROP DATABASE sub_872051c \| DROP DATABASE IF EXISTS sub_872051c \| drop schema if exists `sub_872051c` \| /* gone */ DROP DATABASE IF EXISTS `sub_872051c` \| DROP DATABASE`sub_872051c` \| DROP DATABASE\n`sub_872051c` \| DROP DATABASE `sub_872051c` \| DROP DATABASE `sub_872051c3-x` \| drop schema if exists `sub_872051c3-x` \| /* gone */ DROP DATABASE IF EXISTS `sub_872051c3-x` \| DROP DATABASE`sub_872051c3-x` \| DROP DATABASE\n`sub_872051c3-x` \| DROP DATABASE `sub_872051c3-x` \| DROP DATABASE `x_sub_872051c3` \| DROP DATABASE x_sub_872051c3 \| DROP DATABASE IF EXISTS x_sub_872051c3 \| drop schema if exists `x_sub_872051c3` \| /* gone */ DROP DATABASE IF EXISTS `x_sub_872051c3` \| DROP DATABASE`x_sub_872051c3` \| DROP DATABASE\n`x_sub_872051c3` \| DROP DATABASE `x_sub_872051c3`; exact and healthy 1.4s after the last write |
| database-neighbours-in-the-backlog | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=184; rolled_back=20 |
| database-neighbours-in-the-backlog | converged:after-recovery | PASS |  |
| database-neighbours-in-the-backlog | dlq:after-recovery | PASS | [] |
| database-neighbours-in-the-backlog | converged:after-live-writes | PASS |  |
| database-neighbours-in-the-backlog | dlq:after-live-writes | PASS | [] |
| database-neighbours-in-the-backlog | converged:after-second-restart | PASS |  |
| database-neighbours-in-the-backlog | dlq:after-second-restart | PASS | [] |
| database-neighbours-in-the-backlog | automatic:no-manual-repair-event | PASS |  |
| database-made-again-in-the-backlog | contract | PASS | crates/pintail-cdc/src/lib.rs: a dropped database sets aside its tables by their own names, and only its own |
| database-made-again-in-the-backlog | converged:baseline | PASS |  |
| database-made-again-in-the-backlog | dlq:baseline | PASS | [] |
| database-made-again-in-the-backlog | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 1.8s after the last write |
| database-made-again-in-the-backlog | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=205; rolled_back=22 |
| database-made-again-in-the-backlog | converged:after-recovery | PASS |  |
| database-made-again-in-the-backlog | dlq:after-recovery | PASS | [] |
| database-made-again-in-the-backlog | converged:after-live-writes | PASS |  |
| database-made-again-in-the-backlog | dlq:after-live-writes | PASS | [] |
| database-made-again-in-the-backlog | converged:after-second-restart | PASS |  |
| database-made-again-in-the-backlog | dlq:after-second-restart | PASS | [] |
| database-made-again-in-the-backlog | automatic:no-manual-repair-event | PASS |  |
| database-made-again-in-two-cycles | contract | PASS | crates/pintail-cdc/src/lib.rs: a dropped database sets aside its tables by their own names, and only its own |
| database-made-again-in-two-cycles | converged:baseline | PASS |  |
| database-made-again-in-two-cycles | dlq:baseline | PASS | [] |
| database-made-again-in-two-cycles | database:no-dropped-table-is-live | PASS | live after the DROP: none |
| database-made-again-in-two-cycles | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 1.9s after the last write |
| database-made-again-in-two-cycles | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=198; rolled_back=22 |
| database-made-again-in-two-cycles | converged:after-recovery | PASS |  |
| database-made-again-in-two-cycles | dlq:after-recovery | PASS | [] |
| database-made-again-in-two-cycles | converged:after-live-writes | PASS |  |
| database-made-again-in-two-cycles | dlq:after-live-writes | PASS | [] |
| database-made-again-in-two-cycles | converged:after-second-restart | PASS |  |
| database-made-again-in-two-cycles | dlq:after-second-restart | PASS | [] |
| database-made-again-in-two-cycles | automatic:no-manual-repair-event | PASS |  |

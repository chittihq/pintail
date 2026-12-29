# Recovery suite — 2026-12-29T04:52:07.697Z

Verdict: **PASS**

HEAD: d276017ac8d9128966491dbae08b1647d71d4137; rustc 1.99.0 (b940084d7 2026-09-28); Bun 1.3.14.
Working tree: clean. Binary: built from checkout (recovery profile); SHA-256: 0e2d1fa236684760382ddfd27098d88d57ae4ab0e162a94c3fb8f61639703c82.
Source: MySQL 8.4.13; ROW/FULL images; MINIMAL metadata; GTID. Seed: 953.
Checks: 2861 PASS, 3 WARN, 0 FAIL.
Scenarios: 185/185 requested; 301 registered, 116 of them only with --long. Duration: 52.2 minutes.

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
| mode-cdc-poll-cdc | durable-before-restart:polling-handoff | PASS | {"checkpoints":[{"db_id":"db_26efc1a539f15e9ded41b375b1dedff4","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:01:53.836390491+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| mode-cdc-poll-cdc | handoff:starts-with-polling-checkpoint | PASS |  |
| mode-cdc-poll-cdc | durable-before-restart:cdc-handoff | PASS | {"checkpoints":[{"db_id":"db_26efc1a539f15e9ded41b375b1dedff4","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-80","binlog_file":"mysql-bin.000003","binlog_pos":64441,"poll_cursors_json":null,"updated_at":"2026-12-29T04:01:54.228188871+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mode-cdc-poll-cdc | handoff:has-new-gtid-checkpoint | PASS |  |
| mode-cdc-poll-cdc | handoff:automatic-event | PASS |  |
| mode-cdc-poll-cdc | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=46; rolled_back=5 |
| mode-cdc-poll-cdc | converged:after-recovery | PASS |  |
| mode-cdc-poll-cdc | dlq:after-recovery | PASS | [] |
| mode-cdc-poll-cdc | converged:after-live-writes | PASS |  |
| mode-cdc-poll-cdc | dlq:after-live-writes | PASS | [] |
| mode-cdc-poll-cdc | converged:after-second-restart | PASS |  |
| mode-cdc-poll-cdc | dlq:after-second-restart | PASS | [] |
| mode-cdc-poll-cdc | automatic:no-manual-repair-event | PASS |  |
| mode-streamed-then-polled | contract | PASS | crates/pintail-poll/src/lib.rs: a table without a key is read by its rows and not by their numbers |
| mode-streamed-then-polled | converged:baseline | PASS |  |
| mode-streamed-then-polled | dlq:baseline | PASS | [] |
| mode-streamed-then-polled | handoff:a-keyless-table-is-polled-after-the-stream | PASS |  |
| mode-streamed-then-polled | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=202; rolled_back=22 |
| mode-streamed-then-polled | converged:after-recovery | PASS |  |
| mode-streamed-then-polled | dlq:after-recovery | PASS | [] |
| mode-streamed-then-polled | converged:after-live-writes | PASS |  |
| mode-streamed-then-polled | dlq:after-live-writes | PASS | [] |
| mode-streamed-then-polled | converged:after-second-restart | PASS |  |
| mode-streamed-then-polled | dlq:after-second-restart | PASS | [] |
| mode-streamed-then-polled | automatic:no-manual-repair-event | PASS |  |
| mode-handoff-abort | contract | PASS | crates/pintail-api/src/supervisor.rs: interrupted handoff |
| mode-handoff-abort | converged:baseline | PASS |  |
| mode-handoff-abort | dlq:baseline | PASS | [] |
| mode-handoff-abort | durable-before-restart:polling-handoff | PASS | {"checkpoints":[{"db_id":"db_f37b7abb483666b63ad61ceb96dea721","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:02:03.399995661+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| mode-handoff-abort | handoff:starts-with-polling-checkpoint | PASS |  |
| mode-handoff-abort | interrupts at supervisor.handoff.after_begin | PASS | failpoint supervisor.handoff.after_begin hit 1: aborting |
| mode-handoff-abort | durable-before-restart:fault-supervisor.handoff.after_begin | PASS | {"checkpoints":[{"db_id":"db_f37b7abb483666b63ad61ceb96dea721","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:02:03.517407604+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| mode-handoff-abort | churn:during-crash:supervisor.handoff.after_begin | PASS | commits=90→93 |
| mode-handoff-abort | durable-before-restart:cdc-handoff | PASS | {"checkpoints":[{"db_id":"db_f37b7abb483666b63ad61ceb96dea721","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-410","binlog_file":"mysql-bin.000003","binlog_pos":423208,"poll_cursors_json":null,"updated_at":"2026-12-29T04:02:05.072354178+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mode-handoff-abort | handoff:has-new-gtid-checkpoint | PASS |  |
| mode-handoff-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=100; rolled_back=11 |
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
| mode-handoff-snapshot-abort | durable-before-restart:polling-handoff | PASS | {"checkpoints":[{"db_id":"db_d3a107f81bda5f408cd2e136d1e37e23","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:02:06.687226053+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| mode-handoff-snapshot-abort | handoff:starts-with-polling-checkpoint | PASS |  |
| mode-handoff-snapshot-abort | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 2: aborting |
| mode-handoff-snapshot-abort | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_d3a107f81bda5f408cd2e136d1e37e23","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-463","binlog_file":"mysql-bin.000003","binlog_pos":474922,"poll_cursors_json":null,"updated_at":"2026-12-29T04:02:07.039071186+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| mode-handoff-snapshot-abort | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=73→76 |
| mode-handoff-snapshot-abort | durable-before-restart:mode-handoff-copy | PASS | {"checkpoints":[{"db_id":"db_d3a107f81bda5f408cd2e136d1e37e23","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-463","binlog_file":"mysql-bin.000003","binlog_pos":474922,"poll_cursors_json":null,"updated_at":"2026-12-29T04:02:07.039071186+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| mode-handoff-snapshot-abort | partial-copy:not-healthy:mode-handoff-copy | PASS |  |
| mode-handoff-snapshot-abort | partial-database:not-healthy:mode-handoff-copy | PASS |  |
| mode-handoff-snapshot-abort | durable-before-restart:cdc-handoff | PASS | {"checkpoints":[{"db_id":"db_d3a107f81bda5f408cd2e136d1e37e23","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-506","binlog_file":"mysql-bin.000003","binlog_pos":525249,"poll_cursors_json":null,"updated_at":"2026-12-29T04:02:08.359051288+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mode-handoff-snapshot-abort | handoff:has-new-gtid-checkpoint | PASS |  |
| mode-handoff-snapshot-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=83; rolled_back=9 |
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
| mode-poll-during-cdc-lag | durable-before-restart:polling-handoff | PASS | {"checkpoints":[{"db_id":"db_73206b417953acdce9a309c1c0f00173","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:02:10.463811836+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| mode-poll-during-cdc-lag | handoff:starts-with-polling-checkpoint | PASS |  |
| mode-poll-during-cdc-lag | durable-before-restart:cdc-handoff | PASS | {"checkpoints":[{"db_id":"db_73206b417953acdce9a309c1c0f00173","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-577","binlog_file":"mysql-bin.000003","binlog_pos":597418,"poll_cursors_json":null,"updated_at":"2026-12-29T04:02:10.899626753+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mode-poll-during-cdc-lag | handoff:has-new-gtid-checkpoint | PASS |  |
| mode-poll-during-cdc-lag | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=61; rolled_back=6 |
| mode-poll-during-cdc-lag | converged:after-recovery | PASS |  |
| mode-poll-during-cdc-lag | dlq:after-recovery | PASS | [] |
| mode-poll-during-cdc-lag | converged:after-live-writes | PASS |  |
| mode-poll-during-cdc-lag | dlq:after-live-writes | PASS | [] |
| mode-poll-during-cdc-lag | converged:after-second-restart | PASS |  |
| mode-poll-during-cdc-lag | dlq:after-second-restart | PASS | [] |
| mode-poll-during-cdc-lag | automatic:no-manual-repair-event | PASS |  |
| cdc-character-sets-asked | contract | PASS | crates/pintail-api/src/stream_charsets.rs: a difference counts once the stream has read up to it |
| cdc-character-sets-asked | converged:baseline | PASS |  |
| cdc-character-sets-asked | dlq:baseline | PASS | [] |
| cdc-character-sets-asked | converged:tables | PASS |  |
| cdc-character-sets-asked | dlq:tables | PASS | [] |
| cdc-character-sets-asked | charsets:no-answer-does-not-hold-the-stream | PASS | true true  |
| cdc-character-sets-asked | charsets:nothing-while-a-conversion-is-still-read | PASS | [""] |
| cdc-character-sets-asked | charsets:only-what-the-stream-will-not-read-itself | PASS | ["set_unseen"] |
| cdc-character-sets-asked | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=15; rolled_back=1 |
| cdc-character-sets-asked | converged:after-recovery | PASS |  |
| cdc-character-sets-asked | dlq:after-recovery | PASS | [] |
| cdc-character-sets-asked | converged:after-live-writes | PASS |  |
| cdc-character-sets-asked | dlq:after-live-writes | PASS | [] |
| cdc-character-sets-asked | converged:after-second-restart | PASS |  |
| cdc-character-sets-asked | dlq:after-second-restart | PASS | [] |
| cdc-character-sets-asked | automatic:no-manual-repair-event | PASS |  |
| cdc-cascade-queued-first | contract | PASS | crates/pintail-cdc/src/lib.rs: a stale child is queued before its parent goes |
| cdc-cascade-queued-first | converged:baseline | PASS |  |
| cdc-cascade-queued-first | dlq:baseline | PASS | [] |
| cdc-cascade-queued-first | converged:cascade-tables | PASS |  |
| cdc-cascade-queued-first | dlq:cascade-tables | PASS | [] |
| cdc-cascade-queued-first | interrupts at cdc.after_cascade_queue | PASS | failpoint cdc.after_cascade_queue hit 1: aborting |
| cdc-cascade-queued-first | durable-before-restart:fault-cdc.after_cascade_queue | PASS | {"checkpoints":[{"db_id":"db_0adb21e8757d1209499e9f3879acc5b1","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-652","binlog_file":"mysql-bin.000004","binlog_pos":24260,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:02.052365599+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"basket_lines","state":"streaming"},{"name":"baskets","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-cascade-queued-first | churn:during-crash:cdc.after_cascade_queue | PASS | commits=46→50 |
| cdc-cascade-queued-first | durable-before-restart:queued | PASS | {"checkpoints":[{"db_id":"db_0adb21e8757d1209499e9f3879acc5b1","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-652","binlog_file":"mysql-bin.000004","binlog_pos":24260,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:02.052365599+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"basket_lines","state":"streaming"},{"name":"baskets","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-cascade-queued-first | cascade:queued-before-stored | PASS |  |
| cdc-cascade-queued-first | cascade:only-the-gone-child-went | PASS |  |
| cdc-cascade-queued-first | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=50; rolled_back=5 |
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
| cdc-cascade-awaiting-repair | cascade:stale-child-witnessed | PASS | 97 samples |
| cdc-cascade-awaiting-repair | cascade:stale-child-is-not-caught-up | PASS | 0/97:  |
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
| cdc-after-ingest | durable-before-restart:before-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_ceaf45b6fd77ce1b5fc1384e129a121d","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-772","binlog_file":"mysql-bin.000004","binlog_pos":127880,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:24.638014016+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-ingest | fixture:single-witness-transaction | PASS | 916804af-033c-11f2-b054-3eebc269bcc1:773 |
| cdc-after-ingest | interrupts at cdc.after_ingest | PASS | failpoint cdc.after_ingest hit 1: aborting |
| cdc-after-ingest | durable-before-restart:fault-cdc.after_ingest | PASS | {"checkpoints":[{"db_id":"db_ceaf45b6fd77ce1b5fc1384e129a121d","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-772","binlog_file":"mysql-bin.000004","binlog_pos":127880,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:24.638014016+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-ingest | churn:during-crash:cdc.after_ingest | PASS | commits=52→54 |
| cdc-after-ingest | durable-before-restart:after-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_ceaf45b6fd77ce1b5fc1384e129a121d","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-772","binlog_file":"mysql-bin.000004","binlog_pos":127880,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:24.638014016+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-ingest | checkpoint:acknowledges-exact-witness-only-after-commit | PASS | 916804af-033c-11f2-b054-3eebc269bcc1:773 |
| cdc-after-ingest | checkpoint:previous-transaction-retained | PASS | {"before":"916804af-033c-11f2-b054-3eebc269bcc1:1-772","after":"916804af-033c-11f2-b054-3eebc269bcc1:1-772"} |
| cdc-after-ingest | checkpoint:belongs-to-source-history | PASS |  |
| cdc-after-ingest | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=57; rolled_back=6 |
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
| cdc-after-first-table-sync | durable-before-restart:before-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_49cc9b5458ccfa252e1d75390b1f1db8","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-842","binlog_file":"mysql-bin.000004","binlog_pos":197278,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:27.454480486+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-first-table-sync | fixture:single-witness-transaction | PASS | 916804af-033c-11f2-b054-3eebc269bcc1:843 |
| cdc-after-first-table-sync | interrupts at cdc.after_first_table_sync | PASS | failpoint cdc.after_first_table_sync hit 1: aborting |
| cdc-after-first-table-sync | durable-before-restart:fault-cdc.after_first_table_sync | PASS | {"checkpoints":[{"db_id":"db_49cc9b5458ccfa252e1d75390b1f1db8","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-842","binlog_file":"mysql-bin.000004","binlog_pos":197278,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:27.454480486+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-first-table-sync | churn:during-crash:cdc.after_first_table_sync | PASS | commits=54→56 |
| cdc-after-first-table-sync | durable-before-restart:after-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_49cc9b5458ccfa252e1d75390b1f1db8","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-842","binlog_file":"mysql-bin.000004","binlog_pos":197278,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:27.454480486+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-first-table-sync | checkpoint:acknowledges-exact-witness-only-after-commit | PASS | 916804af-033c-11f2-b054-3eebc269bcc1:843 |
| cdc-after-first-table-sync | checkpoint:previous-transaction-retained | PASS | {"before":"916804af-033c-11f2-b054-3eebc269bcc1:1-842","after":"916804af-033c-11f2-b054-3eebc269bcc1:1-842"} |
| cdc-after-first-table-sync | checkpoint:belongs-to-source-history | PASS |  |
| cdc-after-first-table-sync | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=60; rolled_back=6 |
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
| cdc-before-checkpoint-commit | durable-before-restart:before-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_ab8c0835a3dce0e5ceb7fdb845ad5650","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-914","binlog_file":"mysql-bin.000004","binlog_pos":272211,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:30.030611858+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-before-checkpoint-commit | fixture:single-witness-transaction | PASS | 916804af-033c-11f2-b054-3eebc269bcc1:915 |
| cdc-before-checkpoint-commit | interrupts at cdc.before_checkpoint_commit | PASS | failpoint cdc.before_checkpoint_commit hit 1: aborting |
| cdc-before-checkpoint-commit | durable-before-restart:fault-cdc.before_checkpoint_commit | PASS | {"checkpoints":[{"db_id":"db_ab8c0835a3dce0e5ceb7fdb845ad5650","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-914","binlog_file":"mysql-bin.000004","binlog_pos":272211,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:30.030611858+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-before-checkpoint-commit | churn:during-crash:cdc.before_checkpoint_commit | PASS | commits=54→56 |
| cdc-before-checkpoint-commit | durable-before-restart:after-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_ab8c0835a3dce0e5ceb7fdb845ad5650","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-914","binlog_file":"mysql-bin.000004","binlog_pos":272211,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:30.030611858+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-before-checkpoint-commit | checkpoint:acknowledges-exact-witness-only-after-commit | PASS | 916804af-033c-11f2-b054-3eebc269bcc1:915 |
| cdc-before-checkpoint-commit | checkpoint:previous-transaction-retained | PASS | {"before":"916804af-033c-11f2-b054-3eebc269bcc1:1-914","after":"916804af-033c-11f2-b054-3eebc269bcc1:1-914"} |
| cdc-before-checkpoint-commit | checkpoint:belongs-to-source-history | PASS |  |
| cdc-before-checkpoint-commit | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=60; rolled_back=6 |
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
| cdc-after-checkpoint-commit | durable-before-restart:before-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_f95270e895ee090f4564b7f831e586ef","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-986","binlog_file":"mysql-bin.000004","binlog_pos":347727,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:32.624733193+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-checkpoint-commit | fixture:single-witness-transaction | PASS | 916804af-033c-11f2-b054-3eebc269bcc1:987 |
| cdc-after-checkpoint-commit | interrupts at cdc.after_checkpoint_commit | PASS | failpoint cdc.after_checkpoint_commit hit 1: aborting |
| cdc-after-checkpoint-commit | durable-before-restart:fault-cdc.after_checkpoint_commit | PASS | {"checkpoints":[{"db_id":"db_f95270e895ee090f4564b7f831e586ef","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-992","binlog_file":"mysql-bin.000004","binlog_pos":354717,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:32.789577429+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-checkpoint-commit | churn:during-crash:cdc.after_checkpoint_commit | PASS | commits=53→56 |
| cdc-after-checkpoint-commit | durable-before-restart:after-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_f95270e895ee090f4564b7f831e586ef","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-992","binlog_file":"mysql-bin.000004","binlog_pos":354717,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:32.789577429+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-after-checkpoint-commit | checkpoint:acknowledges-exact-witness-only-after-commit | PASS | 916804af-033c-11f2-b054-3eebc269bcc1:987 |
| cdc-after-checkpoint-commit | checkpoint:advances-after-commit | PASS | {"before":"916804af-033c-11f2-b054-3eebc269bcc1:1-986","after":"916804af-033c-11f2-b054-3eebc269bcc1:1-992"} |
| cdc-after-checkpoint-commit | checkpoint:belongs-to-source-history | PASS |  |
| cdc-after-checkpoint-commit | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=60; rolled_back=6 |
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
| cdc-wal-before-sync | durable-before-restart:before-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_fd4deea9f40ab080a2a63b08ea93cd63","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1058","binlog_file":"mysql-bin.000004","binlog_pos":422382,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:35.206658999+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-wal-before-sync | fixture:single-witness-transaction | PASS | 916804af-033c-11f2-b054-3eebc269bcc1:1059 |
| cdc-wal-before-sync | interrupts at store.wal.before_sync | PASS | failpoint store.wal.before_sync hit 1: aborting |
| cdc-wal-before-sync | durable-before-restart:fault-store.wal.before_sync | PASS | {"checkpoints":[{"db_id":"db_fd4deea9f40ab080a2a63b08ea93cd63","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1058","binlog_file":"mysql-bin.000004","binlog_pos":422382,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:35.206658999+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-wal-before-sync | churn:during-crash:store.wal.before_sync | PASS | commits=54→57 |
| cdc-wal-before-sync | durable-before-restart:after-cdc-fault | PASS | {"checkpoints":[{"db_id":"db_fd4deea9f40ab080a2a63b08ea93cd63","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1058","binlog_file":"mysql-bin.000004","binlog_pos":422382,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:35.206658999+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| cdc-wal-before-sync | checkpoint:acknowledges-exact-witness-only-after-commit | PASS | 916804af-033c-11f2-b054-3eebc269bcc1:1059 |
| cdc-wal-before-sync | checkpoint:previous-transaction-retained | PASS | {"before":"916804af-033c-11f2-b054-3eebc269bcc1:1-1058","after":"916804af-033c-11f2-b054-3eebc269bcc1:1-1058"} |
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
| cdc-meta-commit-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=30; rolled_back=3 |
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
| purge-key-reordered | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_c43b0315c5aa3c71d95bffde9e6a5d19","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1179","binlog_file":"mysql-bin.000004","binlog_pos":539547,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:39.511386252+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"},{"name":"parts","state":"streaming"}]} |
| purge-key-reordered | purge:required-file-is-gone | PASS |  |
| purge-key-reordered | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_c43b0315c5aa3c71d95bffde9e6a5d19 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-1179', and the missing transactions are '916804af-033c-11f2-b054-3eebc269bcc1:1180-1193'' |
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
| renumbered-binlogs-resume | durable-before-restart:before-renumber | PASS | {"checkpoints":[{"db_id":"db_0db866180df83d563d25cc782225e155","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1351","binlog_file":"mysql-bin.000008","binlog_pos":26717,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:45.020762779+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| renumbered-binlogs-resume | renumber:checkpoint-file-is-gone | PASS | mysql-bin.000008 -> mysql-bin.000001 |
| renumbered-binlogs-resume | renumber:history-is-kept | PASS | 916804af-033c-11f2-b054-3eebc269bcc1:1-1351 |
| renumbered-binlogs-resume | converged:after-renumber | PASS |  |
| renumbered-binlogs-resume | dlq:after-renumber | PASS | [] |
| renumbered-binlogs-resume | no-diagnostic:cdc\.resnapshot | PASS |  |
| renumbered-binlogs-resume | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=57; rolled_back=6 |
| renumbered-binlogs-resume | converged:after-recovery | PASS |  |
| renumbered-binlogs-resume | dlq:after-recovery | PASS | [] |
| renumbered-binlogs-resume | converged:after-live-writes | PASS |  |
| renumbered-binlogs-resume | dlq:after-live-writes | PASS | [] |
| renumbered-binlogs-resume | converged:after-second-restart | PASS |  |
| renumbered-binlogs-resume | dlq:after-second-restart | PASS | [] |
| renumbered-binlogs-resume | automatic:no-manual-repair-event | PASS |  |
| new-source-identity-goes-on | contract | PASS | crates/pintail-cdc/src/lib.rs: a transaction versions above every stored row |
| new-source-identity-goes-on | converged:baseline | PASS |  |
| new-source-identity-goes-on | dlq:baseline | PASS | [] |
| new-source-identity-goes-on | converged:after a restart | PASS |  |
| new-source-identity-goes-on | dlq:after a restart | PASS | [] |
| new-source-identity-goes-on | identity:nothing-is-copied | PASS |  |
| new-source-identity-goes-on | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=14; rolled_back=1 |
| new-source-identity-goes-on | converged:after-recovery | PASS |  |
| new-source-identity-goes-on | dlq:after-recovery | PASS | [] |
| new-source-identity-goes-on | converged:after-live-writes | PASS |  |
| new-source-identity-goes-on | dlq:after-live-writes | PASS | [] |
| new-source-identity-goes-on | converged:after-second-restart | PASS |  |
| new-source-identity-goes-on | dlq:after-second-restart | PASS | [] |
| new-source-identity-goes-on | automatic:no-manual-repair-event | PASS |  |
| purge-cascade-planned-before | contract | PASS | crates/pintail-api/src/supervisor.rs: a cascade plan does not outlive the copies of a purge recovery |
| purge-cascade-planned-before | converged:baseline | PASS |  |
| purge-cascade-planned-before | dlq:baseline | PASS | [] |
| purge-cascade-planned-before | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_cbeea14039efb34411eec15f0aae0226","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1437,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000001","binlog_pos":76056,"poll_cursors_json":null,"updated_at":"2026-12-29T04:03:48.208281522+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"basket_notes","state":"streaming"},{"name":"baskets","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-cascade-planned-before | purge:required-file-is-gone | PASS |  |
| purge-cascade-planned-before | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_cbeea14039efb34411eec15f0aae0226 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-1437, |
| purge-cascade-planned-before | no-diagnostic:table=basket_notes.*(a foreign-key action|is being recopied) | PASS |  |
| purge-cascade-planned-before | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=425; rolled_back=47 |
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
| purge-auto-resnapshot | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_aeee78dcf08a4a3cb80ff3a0017359c0","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1871,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000003","binlog_pos":487016,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:01.590017635+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-auto-resnapshot | purge:required-file-is-gone | PASS |  |
| purge-auto-resnapshot | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_aeee78dcf08a4a3cb80ff3a0017359c0 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-1871, |
| purge-auto-resnapshot | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=25; rolled_back=2 |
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
| purge-resnapshot-abort-once | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_e05bd1d9725260a5bfdf298a6a4c6012","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1907,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000005","binlog_pos":21470,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:02.953188443+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-resnapshot-abort-once | purge:required-file-is-gone | PASS |  |
| purge-resnapshot-abort-once | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_e05bd1d9725260a5bfdf298a6a4c6012 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-1907, |
| purge-resnapshot-abort-once | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 2: aborting |
| purge-resnapshot-abort-once | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_e05bd1d9725260a5bfdf298a6a4c6012","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1919,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000007","binlog_pos":1403,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:03.333404578+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| purge-resnapshot-abort-once | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=60→63 |
| purge-resnapshot-abort-once | durable-before-restart:after-snapshot.chunk.after_ingest-2 | PASS | {"checkpoints":[{"db_id":"db_e05bd1d9725260a5bfdf298a6a4c6012","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1919,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000007","binlog_pos":1403,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:03.333404578+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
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
| purge-resnapshot-abort-twice | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_84c75b93a0d5d258e182db2a833199d9","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1986,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000007","binlog_pos":70871,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:05.910604619+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-resnapshot-abort-twice | purge:required-file-is-gone | PASS |  |
| purge-resnapshot-abort-twice | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_84c75b93a0d5d258e182db2a833199d9 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-1986, |
| purge-resnapshot-abort-twice | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 2: aborting |
| purge-resnapshot-abort-twice | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_84c75b93a0d5d258e182db2a833199d9","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1998,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000009","binlog_pos":2580,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:06.287983248+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| purge-resnapshot-abort-twice | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=59→63 |
| purge-resnapshot-abort-twice | durable-before-restart:after-snapshot.chunk.after_ingest-2 | PASS | {"checkpoints":[{"db_id":"db_84c75b93a0d5d258e182db2a833199d9","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-1998,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000009","binlog_pos":2580,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:06.287983248+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| purge-resnapshot-abort-twice | partial-copy:not-healthy:after-snapshot.chunk.after_ingest-2 | PASS |  |
| purge-resnapshot-abort-twice | partial-database:not-healthy:after-snapshot.chunk.after_ingest-2 | PASS |  |
| purge-resnapshot-abort-twice | interrupts at snapshot.table.before_complete | PASS | failpoint snapshot.table.before_complete hit 1: aborting |
| purge-resnapshot-abort-twice | durable-before-restart:fault-snapshot.table.before_complete | PASS | {"checkpoints":[{"db_id":"db_84c75b93a0d5d258e182db2a833199d9","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2039,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000009","binlog_pos":50617,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:07.584436919+00:00"}],"tables":[{"name":"accounts","state":"snapshotting"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| purge-resnapshot-abort-twice | churn:during-crash:snapshot.table.before_complete | PASS | commits=101→105 |
| purge-resnapshot-abort-twice | durable-before-restart:after-snapshot.table.before_complete | PASS | {"checkpoints":[{"db_id":"db_84c75b93a0d5d258e182db2a833199d9","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2039,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000009","binlog_pos":50617,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:07.584436919+00:00"}],"tables":[{"name":"accounts","state":"snapshotting"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| purge-resnapshot-abort-twice | partial-copy:not-healthy:after-snapshot.table.before_complete | PASS |  |
| purge-resnapshot-abort-twice | partial-database:not-healthy:after-snapshot.table.before_complete | PASS |  |
| purge-resnapshot-abort-twice | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=128; rolled_back=14 |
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
| purge-resnapshot-position-abort | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_218d9552bfcb023e7361775903519fd1","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2126,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000009","binlog_pos":144280,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:10.900234022+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-resnapshot-position-abort | purge:required-file-is-gone | PASS |  |
| purge-resnapshot-position-abort | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_218d9552bfcb023e7361775903519fd1 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-2126, |
| purge-resnapshot-position-abort | interrupts at cdc.resnapshot.after_targets | PASS | failpoint cdc.resnapshot.after_targets hit 1: aborting |
| purge-resnapshot-position-abort | durable-before-restart:fault-cdc.resnapshot.after_targets | PASS | {"checkpoints":[{"db_id":"db_218d9552bfcb023e7361775903519fd1","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2138,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000011","binlog_pos":2616,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:11.285332975+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-resnapshot-position-abort | churn:during-crash:cdc.resnapshot.after_targets | PASS | commits=61→64 |
| purge-resnapshot-position-abort | durable-before-restart:after-cdc.resnapshot.after_targets | PASS | {"checkpoints":[{"db_id":"db_218d9552bfcb023e7361775903519fd1","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2138,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000011","binlog_pos":2616,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:11.285332975+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| purge-resnapshot-position-abort | partial-copy:not-healthy:after-cdc.resnapshot.after_targets | PASS |  |
| purge-resnapshot-position-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=68; rolled_back=7 |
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
| repair-alter-add-column | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_e0f25099e8e49985423b52d70e2de4f5","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2209,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000011","binlog_pos":5498986,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:15.055104011+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| repair-alter-add-column | purge:required-file-is-gone | PASS |  |
| repair-alter-add-column | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 3: aborting |
| repair-alter-add-column | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_e0f25099e8e49985423b52d70e2de4f5","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2221,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000013","binlog_pos":2520,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:15.410393733+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-alter-add-column | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=64→68 |
| repair-alter-add-column | durable-before-restart:schema-window | PASS | {"checkpoints":[{"db_id":"db_e0f25099e8e49985423b52d70e2de4f5","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2221,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000013","binlog_pos":2520,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:15.410393733+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-alter-add-column | partial-copy:not-healthy:schema-window | PASS |  |
| repair-alter-add-column | partial-database:not-healthy:schema-window | PASS |  |
| repair-alter-add-column | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=71; rolled_back=7 |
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
| repair-truncate | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_fffddbd8abcf49811d19d69bd35f8197","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2302,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000013","binlog_pos":5500983,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:22.020631922+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| repair-truncate | purge:required-file-is-gone | PASS |  |
| repair-truncate | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 3: aborting |
| repair-truncate | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_fffddbd8abcf49811d19d69bd35f8197","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2314,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000015","binlog_pos":2424,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:22.408606765+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-truncate | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=61→63 |
| repair-truncate | durable-before-restart:schema-window | PASS | {"checkpoints":[{"db_id":"db_fffddbd8abcf49811d19d69bd35f8197","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2314,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000015","binlog_pos":2424,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:22.408606765+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-truncate | partial-copy:not-healthy:schema-window | PASS |  |
| repair-truncate | partial-database:not-healthy:schema-window | PASS |  |
| repair-truncate | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=67; rolled_back=7 |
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
| repair-drop-recreate | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_b8b2e950f2d6d8e08c42d7ef619b9917","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2391,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000015","binlog_pos":5496233,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:26.871698877+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| repair-drop-recreate | purge:required-file-is-gone | PASS |  |
| repair-drop-recreate | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 3: aborting |
| repair-drop-recreate | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_b8b2e950f2d6d8e08c42d7ef619b9917","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2403,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000017","binlog_pos":2484,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:27.247182593+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-drop-recreate | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=62→64 |
| repair-drop-recreate | durable-before-restart:schema-window | PASS | {"checkpoints":[{"db_id":"db_b8b2e950f2d6d8e08c42d7ef619b9917","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2403,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000017","binlog_pos":2484,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:27.247182593+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-drop-recreate | partial-copy:not-healthy:schema-window | PASS |  |
| repair-drop-recreate | partial-database:not-healthy:schema-window | PASS |  |
| repair-drop-recreate | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=68; rolled_back=7 |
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
| repair-rename | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_d9ca9bf8ac48aea42724d11452524d5c","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2482,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000017","binlog_pos":5496830,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:32.308870457+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| repair-rename | purge:required-file-is-gone | PASS |  |
| repair-rename | interrupts at snapshot.chunk.after_ingest | PASS | failpoint snapshot.chunk.after_ingest hit 3: aborting |
| repair-rename | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_d9ca9bf8ac48aea42724d11452524d5c","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2495,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":2400,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:32.689559615+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-rename | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=62→65 |
| repair-rename | durable-before-restart:schema-window | PASS | {"checkpoints":[{"db_id":"db_d9ca9bf8ac48aea42724d11452524d5c","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2495,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":2400,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:32.689559615+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"pending"},{"name":"big","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| repair-rename | partial-copy:not-healthy:schema-window | PASS |  |
| repair-rename | partial-database:not-healthy:schema-window | PASS |  |
| repair-rename | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=69; rolled_back=7 |
| repair-rename | converged:after-recovery | PASS |  |
| repair-rename | dlq:after-recovery | PASS | [] |
| repair-rename | documented-state-gap:after-recovery | WARN | big: excluded; docs/limitations.md: the old name of a table renamed mid-copy is retained as a dropped table, never streamed or served. All source rows and columns compared exactly. |
| repair-rename | converged:after-live-writes | PASS |  |
| repair-rename | dlq:after-live-writes | PASS | [] |
| repair-rename | documented-state-gap:after-live-writes | WARN | big: excluded; docs/limitations.md: the old name of a table renamed mid-copy is retained as a dropped table, never streamed or served. All source rows and columns compared exactly. |
| repair-rename | converged:after-second-restart | PASS |  |
| repair-rename | dlq:after-second-restart | PASS | [] |
| repair-rename | documented-state-gap:after-second-restart | WARN | big: excluded; docs/limitations.md: the old name of a table renamed mid-copy is retained as a dropped table, never streamed or served. All source rows and columns compared exactly. |
| repair-rename | durable-before-restart:documented-state-gap | PASS | {"checkpoints":[{"db_id":"db_d9ca9bf8ac48aea42724d11452524d5c","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2552,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":58192,"poll_cursors_json":null,"updated_at":"2026-12-29T04:04:35.170480817+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"excluded"},{"name":"big2","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| repair-rename | gap:old-name-is-not-a-complete-copy | PASS |  |
| repair-rename | automatic:no-manual-repair-event | PASS |  |
| dropped-beside-other-letters | contract | PASS | crates/pintail-types/src/names.rs: two names in other letters are two tables where the source says so |
| dropped-beside-other-letters | converged:baseline | PASS |  |
| dropped-beside-other-letters | dlq:baseline | PASS | [] |
| dropped-beside-other-letters | letters:the-source-tells-them-apart | PASS | 0 |
| dropped-beside-other-letters | converged:the first is followed | PASS |  |
| dropped-beside-other-letters | dlq:the first is followed | PASS | [] |
| dropped-beside-other-letters | converged:after a restart | PASS |  |
| dropped-beside-other-letters | dlq:after a restart | PASS | [] |
| dropped-beside-other-letters | letters:one-table-is-left | PASS | [{"name":"report","state":"streaming","rows":2,"completed_chunks":1,"total_chunks":1,"last_error":null}] |
| dropped-beside-other-letters | letters:the-first-is-not-brought-back | PASS |  |
| dropped-beside-other-letters | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=15; rolled_back=1 |
| dropped-beside-other-letters | converged:after-recovery | PASS |  |
| dropped-beside-other-letters | dlq:after-recovery | PASS | [] |
| dropped-beside-other-letters | converged:after-live-writes | PASS |  |
| dropped-beside-other-letters | dlq:after-live-writes | PASS | [] |
| dropped-beside-other-letters | converged:after-second-restart | PASS |  |
| dropped-beside-other-letters | dlq:after-second-restart | PASS | [] |
| dropped-beside-other-letters | automatic:no-manual-repair-event | PASS |  |
| reconcile-alter | contract | PASS | docs/limitations.md: polling re-probe after DDL |
| reconcile-alter | converged:baseline | PASS |  |
| reconcile-alter | dlq:baseline | PASS | [] |
| reconcile-alter | interrupts at poll.reconcile.before_state_commit | PASS | failpoint poll.reconcile.before_state_commit hit 3: aborting |
| reconcile-alter | durable-before-restart:fault-poll.reconcile.before_state_commit | PASS | {"checkpoints":[{"db_id":"db_18705425a3b43706a94ec45516513397","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:04:48.197100877+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"big","state":"polling"},{"name":"ledger","state":"polling"}]} |
| reconcile-alter | churn:during-crash:poll.reconcile.before_state_commit | PASS | commits=274→278 |
| reconcile-alter | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=280; rolled_back=31 |
| reconcile-alter | converged:after-recovery | PASS |  |
| reconcile-alter | dlq:after-recovery | PASS | [] |
| reconcile-alter | converged:after-live-writes | PASS |  |
| reconcile-alter | dlq:after-live-writes | PASS | [] |
| reconcile-alter | converged:after-second-restart | PASS |  |
| reconcile-alter | dlq:after-second-restart | PASS | [] |
| reconcile-alter | automatic:no-manual-repair-event | PASS |  |
| key-reordered-under-a-probe | contract | PASS | crates/pintail-store/src/store/key_order.rs: a table is followed by the key its rows are stored under |
| key-reordered-under-a-probe | converged:baseline | PASS |  |
| key-reordered-under-a-probe | dlq:baseline | PASS | [] |
| key-reordered-under-a-probe | schema:a-reordered-key-doubles-no-row | PASS | ; the table reads streaming |
| key-reordered-under-a-probe | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=40; rolled_back=4 |
| key-reordered-under-a-probe | converged:after-recovery | PASS |  |
| key-reordered-under-a-probe | dlq:after-recovery | PASS | [] |
| key-reordered-under-a-probe | converged:after-live-writes | PASS |  |
| key-reordered-under-a-probe | dlq:after-live-writes | PASS | [] |
| key-reordered-under-a-probe | converged:after-second-restart | PASS |  |
| key-reordered-under-a-probe | dlq:after-second-restart | PASS | [] |
| key-reordered-under-a-probe | automatic:no-manual-repair-event | PASS |  |
| rename-swap-rename-after-metadata-1 | contract | PASS | crates/pintail-cdc/src/lib.rs: a rename read twice is applied once |
| rename-swap-rename-after-metadata-1 | converged:baseline | PASS |  |
| rename-swap-rename-after-metadata-1 | dlq:baseline | PASS | [] |
| rename-swap-rename-after-metadata-1 | interrupts at cdc.rename.after_metadata | PASS | failpoint cdc.rename.after_metadata hit 1: aborting |
| rename-swap-rename-after-metadata-1 | durable-before-restart:fault-cdc.rename.after_metadata | PASS | {"checkpoints":[{"db_id":"db_2229ad4c1c2cc224d4a2f72ef1ff844c","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-2984,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":5905249,"poll_cursors_json":null,"updated_at":"2026-12-29T04:05:01.816931777+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_between","state":"needs_resync"},{"name":"bin_live","state":"excluded"},{"name":"bin_spare","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-rename-after-metadata-1 | churn:during-crash:cdc.rename.after_metadata | PASS | commits=50→54 |
| rename-swap-rename-after-metadata-1 | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-rename-after-metadata-1 | converged:after-the-swap | PASS |  |
| rename-swap-rename-after-metadata-1 | dlq:after-the-swap | PASS | [] |
| rename-swap-rename-after-metadata-1 | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-rename-after-metadata-1 | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=81; rolled_back=9 |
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
| rename-swap-rename-after-metadata-2 | durable-before-restart:fault-cdc.rename.after_metadata | PASS | {"checkpoints":[{"db_id":"db_ff5244d3ce7c49c642791e92f669d2ad","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-3095,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":6016874,"poll_cursors_json":null,"updated_at":"2026-12-29T04:05:05.287100356+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_between","state":"streaming"},{"name":"bin_live","state":"needs_resync"},{"name":"bin_spare","state":"excluded"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-rename-after-metadata-2 | churn:during-crash:cdc.rename.after_metadata | PASS | commits=49→53 |
| rename-swap-rename-after-metadata-2 | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-rename-after-metadata-2 | converged:after-the-swap | PASS |  |
| rename-swap-rename-after-metadata-2 | dlq:after-the-swap | PASS | [] |
| rename-swap-rename-after-metadata-2 | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-rename-after-metadata-2 | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=81; rolled_back=8 |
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
| rename-swap-rename-after-metadata-3 | durable-before-restart:fault-cdc.rename.after_metadata | PASS | {"checkpoints":[{"db_id":"db_737a31620c87cee792c6287003ac7f85","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-3205,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":6127217,"poll_cursors_json":null,"updated_at":"2026-12-29T04:05:08.726685272+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_live","state":"streaming"},{"name":"bin_spare","state":"needs_resync"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-rename-after-metadata-3 | churn:during-crash:cdc.rename.after_metadata | PASS | commits=52→54 |
| rename-swap-rename-after-metadata-3 | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-rename-after-metadata-3 | converged:after-the-swap | PASS |  |
| rename-swap-rename-after-metadata-3 | dlq:after-the-swap | PASS | [] |
| rename-swap-rename-after-metadata-3 | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-rename-after-metadata-3 | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=65; rolled_back=7 |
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
| rename-swap-rename-after-directory-1 | durable-before-restart:fault-cdc.rename.after_directory | PASS | {"checkpoints":[{"db_id":"db_01485d5e892bf8e92a8a5e871e069ed0","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-3301,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":6220672,"poll_cursors_json":null,"updated_at":"2026-12-29T04:05:11.783660573+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_between","state":"streaming"},{"name":"bin_live","state":"excluded"},{"name":"bin_spare","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-rename-after-directory-1 | churn:during-crash:cdc.rename.after_directory | PASS | commits=51→54 |
| rename-swap-rename-after-directory-1 | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-rename-after-directory-1 | converged:after-the-swap | PASS |  |
| rename-swap-rename-after-directory-1 | dlq:after-the-swap | PASS | [] |
| rename-swap-rename-after-directory-1 | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-rename-after-directory-1 | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=57; rolled_back=6 |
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
| rename-swap-rename-after-directory-2 | durable-before-restart:fault-cdc.rename.after_directory | PASS | {"checkpoints":[{"db_id":"db_a688e36b4f997dbb499e44b00bee5337","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-3387,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":6302260,"poll_cursors_json":null,"updated_at":"2026-12-29T04:05:14.268429080+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_between","state":"streaming"},{"name":"bin_live","state":"streaming"},{"name":"bin_spare","state":"excluded"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-rename-after-directory-2 | churn:during-crash:cdc.rename.after_directory | PASS | commits=51→54 |
| rename-swap-rename-after-directory-2 | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-rename-after-directory-2 | converged:after-the-swap | PASS |  |
| rename-swap-rename-after-directory-2 | dlq:after-the-swap | PASS | [] |
| rename-swap-rename-after-directory-2 | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-rename-after-directory-2 | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=58; rolled_back=6 |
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
| rename-swap-ddl-before-checkpoint | durable-before-restart:fault-cdc.ddl.before_checkpoint | PASS | {"checkpoints":[{"db_id":"db_288018086eb1c569d3707828e6385b51","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-3475,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":6385994,"poll_cursors_json":null,"updated_at":"2026-12-29T04:05:16.766938142+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"bin_live","state":"streaming"},{"name":"bin_spare","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| rename-swap-ddl-before-checkpoint | churn:during-crash:cdc.ddl.before_checkpoint | PASS | commits=54→57 |
| rename-swap-ddl-before-checkpoint | swap:no-table-answers-empty | PASS | 0:  |
| rename-swap-ddl-before-checkpoint | converged:after-the-swap | PASS |  |
| rename-swap-ddl-before-checkpoint | dlq:after-the-swap | PASS | [] |
| rename-swap-ddl-before-checkpoint | tables:only-the-sources:after-the-swap | PASS | accounts,audit,bin_live,bin_spare,ledger |
| rename-swap-ddl-before-checkpoint | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=61; rolled_back=6 |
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
| new-table-snapshot-chunk-after-ingest | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_66bae2987ead85928c13dc46168ca6a4","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-3562,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":6471279,"poll_cursors_json":null,"updated_at":"2026-12-29T04:05:19.504589478+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"},{"name":"loose","state":"snapshotting"}]} |
| new-table-snapshot-chunk-after-ingest | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=54→56 |
| new-table-snapshot-chunk-after-ingest | converged:after-the-copy | PASS |  |
| new-table-snapshot-chunk-after-ingest | dlq:after-the-copy | PASS | [] |
| new-table-snapshot-chunk-after-ingest | tables:only-the-sources:after-the-copy | PASS | accounts,audit,ledger,loose |
| new-table-snapshot-chunk-after-ingest | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=60; rolled_back=6 |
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
| new-table-snapshot-table-before-complete | durable-before-restart:fault-snapshot.table.before_complete | PASS | {"checkpoints":[{"db_id":"db_3e0a11de37cac28f01454ad97e45e66d","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-3640,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":6553752,"poll_cursors_json":null,"updated_at":"2026-12-29T04:05:22.365579593+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"},{"name":"loose","state":"snapshotting"}]} |
| new-table-snapshot-table-before-complete | churn:during-crash:snapshot.table.before_complete | PASS | commits=53→56 |
| new-table-snapshot-table-before-complete | converged:after-the-copy | PASS |  |
| new-table-snapshot-table-before-complete | dlq:after-the-copy | PASS | [] |
| new-table-snapshot-table-before-complete | tables:only-the-sources:after-the-copy | PASS | accounts,audit,ledger,loose |
| new-table-snapshot-table-before-complete | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=60; rolled_back=6 |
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
| new-table-cdc-create-after-copy | durable-before-restart:fault-cdc.create.after_copy | PASS | {"checkpoints":[{"db_id":"db_f2a67b6cdaa5abdedb7062950e8315a5","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-3719,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":6637546,"poll_cursors_json":null,"updated_at":"2026-12-29T04:05:25.175267790+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"},{"name":"loose","state":"snapshotting"}]} |
| new-table-cdc-create-after-copy | churn:during-crash:cdc.create.after_copy | PASS | commits=54→57 |
| new-table-cdc-create-after-copy | converged:after-the-copy | PASS |  |
| new-table-cdc-create-after-copy | dlq:after-the-copy | PASS | [] |
| new-table-cdc-create-after-copy | tables:only-the-sources:after-the-copy | PASS | accounts,audit,ledger,loose |
| new-table-cdc-create-after-copy | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=61; rolled_back=6 |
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
| new-table-cdc-ddl-before-checkpoint | durable-before-restart:fault-cdc.ddl.before_checkpoint | PASS | {"checkpoints":[{"db_id":"db_d693ccf42714d74884a28ebc3b69cc3f","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-3797,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":6717635,"poll_cursors_json":null,"updated_at":"2026-12-29T04:05:28.084950707+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"},{"name":"loose","state":"streaming"}]} |
| new-table-cdc-ddl-before-checkpoint | churn:during-crash:cdc.ddl.before_checkpoint | PASS | commits=52→54 |
| new-table-cdc-ddl-before-checkpoint | converged:after-the-copy | PASS |  |
| new-table-cdc-ddl-before-checkpoint | dlq:after-the-copy | PASS | [] |
| new-table-cdc-ddl-before-checkpoint | tables:only-the-sources:after-the-copy | PASS | accounts,audit,ledger,loose |
| new-table-cdc-ddl-before-checkpoint | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=58; rolled_back=6 |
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
| new-table-copy-cancelled-by-resync | copy:starts-from-nothing | PASS | pintail snapshot table start db=db_8a0d95a831cabdcaa082def269234d28 table=fresh completed_chunks=0 rows_in_store=0 |
| new-table-copy-cancelled-by-resync | converged:after-the-copy | PASS |  |
| new-table-copy-cancelled-by-resync | dlq:after-the-copy | PASS | [] |
| new-table-copy-cancelled-by-resync | tables:only-the-sources:after-the-copy | PASS | accounts,audit,fresh,ledger |
| new-table-copy-cancelled-by-resync | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=307; rolled_back=34 |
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
| new-table-copy-cancelled-by-backup | backup:refused-after-it-took-the-slot | PASS | Error: /api/databases/db_f3d76f3144f4f2fc4b8afbda29d8bd3c/backups: HTTP 409: {"error":"configure a backup destination before starting a backup"} |
| new-table-copy-cancelled-by-backup | copy:starts-from-nothing | PASS | pintail snapshot table start db=db_f3d76f3144f4f2fc4b8afbda29d8bd3c table=fresh completed_chunks=0 rows_in_store=0 |
| new-table-copy-cancelled-by-backup | converged:after-the-copy | PASS |  |
| new-table-copy-cancelled-by-backup | dlq:after-the-copy | PASS | [] |
| new-table-copy-cancelled-by-backup | tables:only-the-sources:after-the-copy | PASS | accounts,audit,fresh,ledger |
| new-table-copy-cancelled-by-backup | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=277; rolled_back=30 |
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
| staged-table-copy-cancelled | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=273; rolled_back=30 |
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
| truncated-before-a-resync | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=11; rolled_back=1 |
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
| truncated-before-a-partial-snapshot | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=309; rolled_back=34 |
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
| recopy-altered-before-its-lock | diagnostic:the table changed after it was probed for this copy | PASS | pintail snapshot table failed db=db_d569a494944cd639a1d9379f5da25b7e table=graded flagged for resync: the table changed after it was probed for this copy: its columns, keys or foreign keys are not the ones that were probed |
| recopy-altered-before-its-lock | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=18; rolled_back=1 |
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
| new-table-altered-before-its-lock | diagnostic:the table changed after it was probed for this copy | PASS | pintail snapshot table failed db=db_0e5904409a959d9bd7ad1107d484f03a table=fresh flagged for resync: the table changed after it was probed for this copy: its columns, keys or foreign keys are not the ones that were probed |
| new-table-altered-before-its-lock | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=18; rolled_back=1 |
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
| new-table-swapped-before-its-lock | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=16; rolled_back=1 |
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
| first-copy-of-a-database-swapped-while-down | copy:starts-from-nothing | PASS | pintail snapshot table start db=db_0962da6dbd350946a53db6e01f35cb34 table=ledger completed_chunks=0 rows_in_store=0 |
| first-copy-of-a-database-swapped-while-down | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=10; rolled_back=1 |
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
| first-copy-of-a-new-table-swapped-while-down | copy:starts-from-nothing | PASS | pintail snapshot table start db=db_e5918ce55448c2a4576d9c0df4e8a65e table=fresh_old completed_chunks=0 rows_in_store=0 |
| first-copy-of-a-new-table-swapped-while-down | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=12; rolled_back=1 |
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
| names-rotated-while-down | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=14; rolled_back=1 |
| names-rotated-while-down | converged:after-recovery | PASS |  |
| names-rotated-while-down | dlq:after-recovery | PASS | [] |
| names-rotated-while-down | converged:after-live-writes | PASS |  |
| names-rotated-while-down | dlq:after-live-writes | PASS | [] |
| names-rotated-while-down | converged:after-second-restart | PASS |  |
| names-rotated-while-down | dlq:after-second-restart | PASS | [] |
| names-rotated-while-down | automatic:no-manual-repair-event | PASS |  |
| poll-after-ingest | contract | PASS | crates/pintail-poll/src/lib.rs: run_poll_cycle durability |
| poll-after-ingest | converged:baseline | PASS |  |
| poll-after-ingest | dlq:baseline | PASS | [] |
| poll-after-ingest | durable-before-restart:poll-strategies | PASS | {"checkpoints":[{"db_id":"db_b02cc853a801a751c8755d0abc924f93","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:39.406056956+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-after-ingest | poll:cursor-strategy | PASS |  |
| poll-after-ingest | poll:checksum-strategy | PASS |  |
| poll-after-ingest | poll:keyless-fixture | PASS |  |
| poll-after-ingest | interrupts at poll.after_ingest | PASS | failpoint poll.after_ingest hit 3: aborting |
| poll-after-ingest | durable-before-restart:fault-poll.after_ingest | PASS | {"checkpoints":[{"db_id":"db_b02cc853a801a751c8755d0abc924f93","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:39.569389255+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-after-ingest | churn:during-crash:poll.after_ingest | PASS | commits=45→48 |
| poll-after-ingest | durable-before-restart:poll-interrupted | PASS | {"checkpoints":[{"db_id":"db_b02cc853a801a751c8755d0abc924f93","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:39.569389255+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-after-ingest | poll:retains-durable-poll-state | PASS |  |
| poll-after-ingest | poll:interrupted-table-state-is-old | PASS | ledger |
| poll-after-ingest | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=52; rolled_back=5 |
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
| poll-before-state-commit | durable-before-restart:poll-strategies | PASS | {"checkpoints":[{"db_id":"db_a729e3ebe738117dc1e79d0676d061f4","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:45.099084483+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-before-state-commit | poll:cursor-strategy | PASS |  |
| poll-before-state-commit | poll:checksum-strategy | PASS |  |
| poll-before-state-commit | poll:keyless-fixture | PASS |  |
| poll-before-state-commit | interrupts at poll.before_state_commit | PASS | failpoint poll.before_state_commit hit 3: aborting |
| poll-before-state-commit | durable-before-restart:fault-poll.before_state_commit | PASS | {"checkpoints":[{"db_id":"db_a729e3ebe738117dc1e79d0676d061f4","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:45.349047622+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-before-state-commit | churn:during-crash:poll.before_state_commit | PASS | commits=47→51 |
| poll-before-state-commit | durable-before-restart:poll-interrupted | PASS | {"checkpoints":[{"db_id":"db_a729e3ebe738117dc1e79d0676d061f4","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:45.349047622+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-before-state-commit | poll:retains-durable-poll-state | PASS |  |
| poll-before-state-commit | poll:interrupted-table-state-is-old | PASS | ledger |
| poll-before-state-commit | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=54; rolled_back=5 |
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
| poll-append-after-reset | durable-before-restart:poll-strategies | PASS | {"checkpoints":[{"db_id":"db_f02049374fac0edb9a565424cf39800e","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:51.594783672+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-append-after-reset | poll:cursor-strategy | PASS |  |
| poll-append-after-reset | poll:checksum-strategy | PASS |  |
| poll-append-after-reset | poll:keyless-fixture | PASS |  |
| poll-append-after-reset | interrupts at poll.append.after_reset | PASS | failpoint poll.append.after_reset hit 1: aborting |
| poll-append-after-reset | durable-before-restart:fault-poll.append.after_reset | PASS | {"checkpoints":[{"db_id":"db_f02049374fac0edb9a565424cf39800e","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:51.843620143+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-append-after-reset | churn:during-crash:poll.append.after_reset | PASS | commits=46→49 |
| poll-append-after-reset | durable-before-restart:poll-interrupted | PASS | {"checkpoints":[{"db_id":"db_f02049374fac0edb9a565424cf39800e","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:51.843620143+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-append-after-reset | poll:retains-durable-poll-state | PASS |  |
| poll-append-after-reset | poll:interrupted-table-state-is-old | PASS | audit |
| poll-append-after-reset | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=52; rolled_back=5 |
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
| poll-checksum-before-chunk-commit | durable-before-restart:poll-strategies | PASS | {"checkpoints":[{"db_id":"db_381eda2732b4ede69847c5780f8a8b64","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:57.908644069+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-checksum-before-chunk-commit | poll:cursor-strategy | PASS |  |
| poll-checksum-before-chunk-commit | poll:checksum-strategy | PASS |  |
| poll-checksum-before-chunk-commit | poll:keyless-fixture | PASS |  |
| poll-checksum-before-chunk-commit | interrupts at poll.checksum.before_chunk_commit | PASS | failpoint poll.checksum.before_chunk_commit hit 1: aborting |
| poll-checksum-before-chunk-commit | durable-before-restart:fault-poll.checksum.before_chunk_commit | PASS | {"checkpoints":[{"db_id":"db_381eda2732b4ede69847c5780f8a8b64","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:58.017141555+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-checksum-before-chunk-commit | churn:during-crash:poll.checksum.before_chunk_commit | PASS | commits=45→49 |
| poll-checksum-before-chunk-commit | durable-before-restart:poll-interrupted | PASS | {"checkpoints":[{"db_id":"db_381eda2732b4ede69847c5780f8a8b64","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:06:58.017141555+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| poll-checksum-before-chunk-commit | poll:retains-durable-poll-state | PASS |  |
| poll-checksum-before-chunk-commit | poll:interrupted-table-state-is-old | PASS | ledger |
| poll-checksum-before-chunk-commit | poll:chunk-journal-is-old | PASS |  |
| poll-checksum-before-chunk-commit | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=52; rolled_back=5 |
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
| poll-delete-before-reconcile | poll:stale-row-witnessed | PASS | 76 samples |
| poll-delete-before-reconcile | poll:stale-row-is-not-caught-up | PASS | 0/76:  |
| poll-delete-before-reconcile | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=12; rolled_back=1 |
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
| poll-table-dropped-and-made-again | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=154; rolled_back=17 |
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
| poll-dropped-between-others | poll:gone:not-served-after-the-probe-before-it | PASS | Error: unknown table rec_poll_dropped_between_others_dfd82e.b_report |
| poll-dropped-between-others | poll:gone:not-served-after-a-probe | PASS | Error: unknown table rec_poll_dropped_between_others_dfd82e.b_report |
| poll-dropped-between-others | poll:gone:stays-retired | PASS | excluded |
| poll-dropped-between-others | converged:removed | PASS |  |
| poll-dropped-between-others | dlq:removed | PASS | [] |
| poll-dropped-between-others | poll:gone:no-cycle-failed-later | PASS |  |
| poll-dropped-between-others | poll:gone:never-in-error | PASS | polling |
| poll-dropped-between-others | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=11; rolled_back=1 |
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
| poll-dropped-between-others-copy-panics | poll:gone:not-served-after-a-probe | PASS | Error: unknown table rec_poll_dropped_between_others_copy_panics_b8759d.b_report |
| poll-dropped-between-others-copy-panics | poll:gone:stays-retired | PASS | excluded |
| poll-dropped-between-others-copy-panics | converged:removed | PASS |  |
| poll-dropped-between-others-copy-panics | dlq:removed | PASS | [] |
| poll-dropped-between-others-copy-panics | poll:gone:no-cycle-failed-later | PASS |  |
| poll-dropped-between-others-copy-panics | poll:gone:never-in-error | PASS | polling |
| poll-dropped-between-others-copy-panics | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=11; rolled_back=1 |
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
| poll-changes-seen-while-busy | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=497; rolled_back=55 |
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
| poll-paused-table-costs-nothing | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1000; rolled_back=111 |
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
| poll-meta-commit-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=23; rolled_back=2 |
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
| poll-timestamp-ties | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=14; rolled_back=1 |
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
| poll-update-no-timestamp | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=15; rolled_back=1 |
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
| poll-backdated-update | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=12; rolled_back=1 |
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
| poll-delete-insert-neutral | neutral:mutation-during-pagination | PASS | SELECT `id`,`owner`,`balance`,`updated_at` FROM `rec_poll_delete_insert_neutral_191d28`.`accounts` WHERE ((`updated_at` = ? AND `id` > ?) OR (`updated_at` > ?)) ORDER BY `updated_at`,`id` LIMIT ? |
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
| outage-then-quarantine | outage:quarantine-is-not-caught-up | PASS | pintail replication.recovered db=db_cfe87b20ebf2bafa20e9dfa46afd2102 the source is back after 0.5s; not known to be caught up, 1 table incomplete down_seconds=0.5 caught_up=false failed_cycles=2 incomplete_tables=1 checkpoint_age_seconds=0.6 |
| outage-then-quarantine | outage:quarantine-counts-tables | PASS | pintail replication.recovered db=db_cfe87b20ebf2bafa20e9dfa46afd2102 the source is back after 0.5s; not known to be caught up, 1 table incomplete down_seconds=0.5 caught_up=false failed_cycles=2 incomplete_tables=1 checkpoint_age_seconds=0.6 |
| outage-then-quarantine | outage:quarantine-run-is-not-completed | PASS | {"id":"run_1286a32929d05b65f6cdddcb1a811f3e","database_id":"db_cfe87b20ebf2bafa20e9dfa46afd2102","table":null,"kind":"cdc","status":"error","rows":0,"bytes":0,"duration_ms":27,"error":"table accounts was quarantined: CDC storage failed: append WAL record: failpoint store.wal.append (table accounts)","started_at":"2026-12-29T04:10:05.239288039+00:00"} |
| outage-then-quarantine | outage:quarantine-status | PASS | {"caught_up":false,"watermark":"unknown","unverified_tables":0,"incomplete_tables":1,"quarantined_tables":0,"awaiting_copy_tables":0,"copying_tables":1,"missing_tables":0,"paused_tables":0,"paused_stale_tables":0,"pending_repair_tables":0,"checkpoint_age_seconds":1.075593267,"last_cycle_seconds":0.483874948} |
| outage-then-quarantine | outage:no-early-catch-up | PASS |  |
| outage-then-quarantine | outage:caught-up-after-recopy | PASS | pintail replication.caught_up db=db_cfe87b20ebf2bafa20e9dfa46afd2102 replication caught up with the source and every table is complete 1.0s after the source was back complete_after_seconds=1.0 lag_peak_seconds=2.0 catchup_seconds=0.8 applied_transactions=47 |
| outage-then-quarantine | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=60; rolled_back=6 |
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
| outage-idle-source | outage:idle-down-measured | PASS | pintail replication.recovered db=db_8db770c57035631e102c77d23d3877fd the source is back after 12.3s; caught up with the source down_seconds=12.3 caught_up=true failed_cycles=50 incomplete_tables=0 checkpoint_age_seconds=12.6 catchup_seconds=0.0 applied_transactions=0 |
| outage-idle-source | outage:idle-caught-up | PASS | pintail replication.recovered db=db_8db770c57035631e102c77d23d3877fd the source is back after 12.3s; caught up with the source down_seconds=12.3 caught_up=true failed_cycles=50 incomplete_tables=0 checkpoint_age_seconds=12.6 catchup_seconds=0.0 applied_transactions=0 |
| outage-idle-source | outage:idle-reports-no-lag | PASS | pintail replication.recovered db=db_8db770c57035631e102c77d23d3877fd the source is back after 12.3s; caught up with the source down_seconds=12.3 caught_up=true failed_cycles=50 incomplete_tables=0 checkpoint_age_seconds=12.6 catchup_seconds=0.0 applied_transactions=0 |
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
| outage-large-backlog | outage:backlog-is-not-caught-up | PASS | pintail replication.recovered db=db_b087f6f667df2ebe128c1ae7131e54e4 the source is back after 3.8s; still catching up down_seconds=3.8 caught_up=false failed_cycles=15 incomplete_tables=0 backlog_transactions=3089 checkpoint_age_seconds=0.1 lag_peak_seconds=4.8 applied_transactions=18 |
| outage-large-backlog | outage:backlog-reported | PASS | pintail replication.recovered db=db_b087f6f667df2ebe128c1ae7131e54e4 the source is back after 3.8s; still catching up down_seconds=3.8 caught_up=false failed_cycles=15 incomplete_tables=0 backlog_transactions=3089 checkpoint_age_seconds=0.1 lag_peak_seconds=4.8 applied_transactions=18 |
| outage-large-backlog | outage:backlog-lag-reported | PASS | pintail replication.recovered db=db_b087f6f667df2ebe128c1ae7131e54e4 the source is back after 3.8s; still catching up down_seconds=3.8 caught_up=false failed_cycles=15 incomplete_tables=0 backlog_transactions=3089 checkpoint_age_seconds=0.1 lag_peak_seconds=4.8 applied_transactions=18 |
| outage-large-backlog | outage:backlog-applied | PASS | pintail replication.caught_up db=db_b087f6f667df2ebe128c1ae7131e54e4 replication caught up with the source and every table is complete 15.9s after the source was back complete_after_seconds=15.9 lag_peak_seconds=16.2 catchup_seconds=15.8 applied_transactions=3510 |
| outage-large-backlog | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=542; rolled_back=60 |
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
| outage-during-cdc | bystander:live-through-outage-3 | PASS | source commits continued; exact prefix through 21 |
| outage-during-cdc | outage:0:source-writes-continue | PASS |  |
| outage-during-cdc | converged:outage-0-restored | PASS |  |
| outage-during-cdc | dlq:outage-0-restored | PASS | [] |
| outage-during-cdc | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=32; rolled_back=3 |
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
| outage-repeated | bystander:live-through-outage-3 | PASS | source commits continued; exact prefix through 23 |
| outage-repeated | outage:0:source-writes-continue | PASS |  |
| outage-repeated | converged:outage-0-restored | PASS |  |
| outage-repeated | dlq:outage-0-restored | PASS | [] |
| outage-repeated | outage:1:error-visible | PASS |  |
| outage-repeated | bystander:live-through-outage-4 | PASS | source commits continued; exact prefix through 34 |
| outage-repeated | outage:1:source-writes-continue | PASS |  |
| outage-repeated | converged:outage-1-restored | PASS |  |
| outage-repeated | dlq:outage-1-restored | PASS | [] |
| outage-repeated | outage:2:error-visible | PASS |  |
| outage-repeated | bystander:live-through-outage-5 | PASS | source commits continued; exact prefix through 46 |
| outage-repeated | outage:2:source-writes-continue | PASS |  |
| outage-repeated | converged:outage-2-restored | PASS |  |
| outage-repeated | dlq:outage-2-restored | PASS | [] |
| outage-repeated | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=58; rolled_back=6 |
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
| outage-during-snapshot | durable-before-restart:before-purge | PASS | {"checkpoints":[{"db_id":"db_9ac6fe427ca14112c13bcc0540e8f0a0","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-11932,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":60769632,"poll_cursors_json":null,"updated_at":"2026-12-29T04:11:03.892785051+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| outage-during-snapshot | purge:required-file-is-gone | PASS |  |
| outage-during-snapshot | durable-before-restart:before-snapshot-outage | PASS | {"checkpoints":[{"db_id":"db_9ac6fe427ca14112c13bcc0540e8f0a0","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-11932,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000019","binlog_pos":60769632,"poll_cursors_json":null,"updated_at":"2026-12-29T04:11:03.892785051+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"big","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| outage-during-snapshot | outage:snapshot-query-witness | PASS | SELECT `id`, `value` FROM `rec_outage_during_snapshot_23cc21`.`big` ORDER BY `id` LIMIT ? |
| outage-during-snapshot | outage:interrupted-snapshot-source-error | PASS |  |
| outage-during-snapshot | bystander:live-through-outage-3 | PASS | source commits continued; exact prefix through 31 |
| outage-during-snapshot | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=47; rolled_back=5 |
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
| outage-during-reconcile | outage:query-witness | PASS | SELECT `id`,`owner`,`balance`,`updated_at` FROM `rec_outage_during_reconcile_421af5`.`accounts` ORDER BY `updated_at`,`id` LIMIT ? |
| outage-during-reconcile | outage:0:error-visible | PASS |  |
| outage-during-reconcile | bystander:live-through-outage-3 | PASS | source commits continued; exact prefix through 109 |
| outage-during-reconcile | outage:0:source-writes-continue | PASS |  |
| outage-during-reconcile | outage:scheduled-reconciliation-completed | PASS |  |
| outage-during-reconcile | converged:outage-0-restored | PASS |  |
| outage-during-reconcile | dlq:outage-0-restored | PASS | [] |
| outage-during-reconcile | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=167; rolled_back=18 |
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
| operator-paused-table-is-stale | operator:paused-table-is-incomplete | PASS | {"caught_up":false,"watermark":"reached","unverified_tables":0,"incomplete_tables":1,"quarantined_tables":0,"awaiting_copy_tables":0,"copying_tables":0,"missing_tables":0,"paused_tables":1,"paused_stale_tables":1,"pending_repair_tables":0,"checkpoint_age_seconds":0.044967364,"replication_lag_seconds":0.733,"last_cycle_seconds":0.021835715} |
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
| operator-recopied-parent-sweeps-children | operator:stale-child-witnessed | PASS | 85 samples |
| operator-recopied-parent-sweeps-children | operator:stale-child-is-not-caught-up | PASS | 0/85:  |
| operator-recopied-parent-sweeps-children | operator:stale-child-is-swept | PASS | 85 samples |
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
| operator-parent-copied-far-ahead | diagnostic:table=baskets rows=2 .*resnapshot completed | PASS | pintail resnapshot.completed db=db_0ce595563663b378e62497f33cb5b3b5 table=baskets rows=2 bytes=0 baskets resnapshot completed |
| operator-parent-copied-far-ahead | operator:several-cycles-behind-the-copy | PASS | 16 cycles |
| operator-parent-copied-far-ahead | operator:never-caught-up-while-wrong | PASS |  |
| operator-parent-copied-far-ahead | operator:no-older-change-over-the-repair | PASS | 1-1,5-1,5-2,line 1 |
| operator-parent-copied-far-ahead | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=16; rolled_back=1 |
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
| cdc-parent-created-in-the-backlog | cdc:several-cycles-behind-the-copy | PASS | 21 cycles |
| cdc-parent-created-in-the-backlog | cdc:caught-up-without-the-deleted-parents-child | PASS | 1,8 |
| cdc-parent-created-in-the-backlog | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=11; rolled_back=1 |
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
| operator-killed-child-compare-is-owed | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=28; rolled_back=3 |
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
| operator-poll-keyless-schema-quarantine | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_4449f1765c08d8b985d01644a985bcc4","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:12:26.634045101+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"polling"}]} |
| operator-poll-keyless-schema-quarantine | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=186→189 |
| operator-poll-keyless-schema-quarantine | durable-before-restart:operator-poll-keyless-copy | PASS | {"checkpoints":[{"db_id":"db_4449f1765c08d8b985d01644a985bcc4","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:12:26.634045101+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"polling"}]} |
| operator-poll-keyless-schema-quarantine | partial-copy:not-healthy:operator-poll-keyless-copy | PASS |  |
| operator-poll-keyless-schema-quarantine | operator:interrupted-copy-resumes-without-repost | PASS |  |
| operator-poll-keyless-schema-quarantine | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=195; rolled_back=21 |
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
| operator-resync-table-abort | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_23f6722031f520f6d5be9244e09bf3a6","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-18722,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000021","binlog_pos":60488251,"poll_cursors_json":null,"updated_at":"2026-12-29T04:12:32.593309030+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"streaming"}]} |
| operator-resync-table-abort | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=53→56 |
| operator-resync-table-abort | durable-before-restart:operator-table-copy | PASS | {"checkpoints":[{"db_id":"db_23f6722031f520f6d5be9244e09bf3a6","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-18722,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000021","binlog_pos":60488251,"poll_cursors_json":null,"updated_at":"2026-12-29T04:12:32.593309030+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"streaming"}]} |
| operator-resync-table-abort | partial-copy:not-healthy:operator-table-copy | PASS |  |
| operator-resync-table-abort | operator:interrupted-copy-resumes-without-repost | PASS |  |
| operator-resync-table-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=59; rolled_back=6 |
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
| operator-reset-abort | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_9671cc129edc80d81782c0ecf3f345fd","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-18789,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000021","binlog_pos":60557039,"poll_cursors_json":null,"updated_at":"2026-12-29T04:12:36.041874851+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| operator-reset-abort | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=50→53 |
| operator-reset-abort | durable-before-restart:operator-reset | PASS | {"checkpoints":[{"db_id":"db_9671cc129edc80d81782c0ecf3f345fd","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-18789,\ne1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000021","binlog_pos":60557039,"poll_cursors_json":null,"updated_at":"2026-12-29T04:12:36.041874851+00:00"}],"tables":[{"name":"accounts","state":"pending"},{"name":"audit","state":"snapshotting"},{"name":"ledger","state":"snapshotting"}]} |
| operator-reset-abort | partial-copy:not-healthy:operator-reset | PASS |  |
| operator-reset-abort | partial-database:not-healthy:operator-reset | PASS |  |
| operator-reset-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=55; rolled_back=6 |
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
| operator-reconcile-abort | durable-before-restart:fault-poll.reconcile.before_state_commit | PASS | {"checkpoints":[{"db_id":"db_54309f0b22abacda8738fafdf18a1c4e","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:12:39.617601197+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| operator-reconcile-abort | churn:during-crash:poll.reconcile.before_state_commit | PASS | commits=50→53 |
| operator-reconcile-abort | durable-before-restart:operator-reconcile | PASS | {"checkpoints":[{"db_id":"db_54309f0b22abacda8738fafdf18a1c4e","kind":"polling","gtid_set":null,"binlog_file":null,"binlog_pos":null,"poll_cursors_json":"{}","updated_at":"2026-12-29T04:12:39.617601197+00:00"}],"tables":[{"name":"accounts","state":"polling"},{"name":"audit","state":"polling"},{"name":"ledger","state":"polling"}]} |
| operator-reconcile-abort | operator:reconcile-was-running | PASS |  |
| operator-reconcile-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=56; rolled_back=6 |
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
| source-restart | lifecycle:restart:recovered-without-action | PASS | unhealthy after 0.3s; source down 12.1s; recovered 0.3s after the source returned; peak lag 0.1s; error runs 49; exported errors 0; exported warnings 1; recovery events 1; states error:accounts=error,audit=error,beats=error,ledger=error,widgets=error |
| source-restart | lifecycle:restart:counts-and-checksums | PASS | accounts 2/2 08c90beee81aedd8; audit 12/12 f94104b167cf912a; beats 63/63 bfad8dc4a552672c; ledger 17/17 3a5575bd68e39414; widgets 2001/2001 3fb40ed0ffb7062b |
| source-restart | lifecycle:restart:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_fd24c2e136385ff961193792bf08e812 the source is back after 12.1s; caught up with the source down_seconds=12.1 caught_up=true failed_cycles=49 incomplete_tables=0 checkpoint_age_seconds=0.0 lag_peak_seconds=0.3 catchup_seconds=0.0 applied_transactions=6"] |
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
| source-stop-60s | lifecycle:stop-60s:recovered-without-action | PASS | unhealthy after 0.5s; source down 71.6s; recovered 0.1s after the source returned; peak lag 0.0s; error runs 286; exported errors 0; exported warnings 1; recovery events 1; states error:accounts=error,audit=error,beats=error,ledger=error,widgets=error |
| source-stop-60s | lifecycle:stop-60s:counts-and-checksums | PASS | accounts 2/2 f80f330f8aa6ad4d; audit 13/13 6feca2a1f9d92c23; beats 62/62 43c5316351beb411; ledger 17/17 5472d9db7aa866e1; widgets 2000/2000 f59c01251a773ac6 |
| source-stop-60s | lifecycle:stop-60s:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_9057c8dfdde07efbf4d1addf64bde96d the source is back after 71.3s; caught up with the source down_seconds=71.3 caught_up=true failed_cycles=286 incomplete_tables=0 checkpoint_age_seconds=0.1 lag_peak_seconds=0.9 catchup_seconds=0.0 applied_transactions=6"] |
| source-stop-60s | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=15; rolled_back=1 |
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
| source-restart-during-resnapshot | lifecycle:restart-during-resnapshot:recovered-without-action | PASS | unhealthy after 0.3s; source down 4.7s; recovered 0.1s after the source returned; peak lag 0.4s; error runs 17; exported errors 0; exported warnings 1; recovery events 1; states streaming:big=snapshotting streaming:big=needs_resync error:accounts=error,audit=error,beats=error,big=needs_resync,ledger=error,widgets=error |
| source-restart-during-resnapshot | lifecycle:restart-during-resnapshot:stream-not-held | PASS | 0.1s after the source returned; limit 2.0s |
| source-restart-during-resnapshot | lifecycle:restart-during-resnapshot:counts-and-checksums | PASS | accounts 2/2 a13dc4d8d5b0894d; audit 12/12 f94104b167cf912a; beats 66/66 3c49033034130a00; big 600000/600000 6d3851dce8cb789c; ledger 17/17 3a5575bd68e39414; widgets 2000/2000 fd1cdbb2e66d9fd9 |
| source-restart-during-resnapshot | lifecycle:restart-during-resnapshot:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_29fce2e4bcafc7557fcd13bf9123a598 the source is back after 4.0s; read to the end of the source's log, 1 table incomplete down_seconds=4.0 caught_up=false failed_cycles=16 incomplete_tables=1 checkpoint_age_seconds=0.1 lag_peak_seconds=5.3 catchup_seconds=0.0 applied_transactions=12"] |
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
| source-restart-during-reprobe | lifecycle:reprobe-held | PASS | SELECT /*+ MAX_EXECUTION_TIME(120000) */ /* pintail probe 1798517759800180407-2 */ TABLE_NAME, ENGINE, TABLE_ROWS FROM i |
| source-restart-during-reprobe | lifecycle:reprobe-interrupted-witness | PASS | pintail replication.interrupted db=db_d324770f5b770c0a83c2ef70784a0384 source unavailable; replication resumes from its checkpoint when it is back: CDC source reprobe failed: MySQL probe failed: Input/output error: Input/output error: conne |
| source-restart-during-reprobe | converged:restart-during-reprobe-recovered | PASS |  |
| source-restart-during-reprobe | dlq:restart-during-reprobe-recovered | PASS | [] |
| source-restart-during-reprobe | lifecycle:restart-during-reprobe:recovered-without-action | PASS | unhealthy after 10.2s; source down 12.4s; recovered 0.3s after the source returned; peak lag 0.1s; error runs 10; exported errors 0; exported warnings 1; recovery events 1; states error:accounts=error,audit=error,beats=error,ledger=error,widgets=error |
| source-restart-during-reprobe | lifecycle:restart-during-reprobe:counts-and-checksums | PASS | accounts 2/2 a87601e87cbfa97c; audit 12/12 f94104b167cf912a; beats 64/64 5983ccb5a0f75158; ledger 17/17 3a5575bd68e39414; widgets 2002/2002 7810a7995fc414f4 |
| source-restart-during-reprobe | lifecycle:restart-during-reprobe:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_d324770f5b770c0a83c2ef70784a0384 the source is back after 2.4s; caught up with the source down_seconds=2.4 caught_up=true failed_cycles=10 incomplete_tables=0 checkpoint_age_seconds=0.1 lag_peak_seconds=13.3 catchup_seconds=0.0 applied_transactions=9"] |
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
| source-sigkill | lifecycle:sigkill:recovered-without-action | PASS | unhealthy after 0.3s; source down 3.9s; recovered 0.1s after the source returned; peak lag 0.1s; error runs 16; exported errors 0; exported warnings 1; recovery events 1; states error:accounts=error,audit=error,beats=error,ledger=error,widgets=error |
| source-sigkill | lifecycle:sigkill:counts-and-checksums | PASS | accounts 2/2 c91f8c776b07983d; audit 11/11 b77b51e7bf7f587c; beats 63/63 2dca6bdf28defeab; ledger 19/19 bb6b7e1decfea21e; widgets 2001/2001 621a91453165311a |
| source-sigkill | lifecycle:sigkill:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_b87687c317367befeee9b8c28e1fb2f2 the source is back after 4.0s; caught up with the source down_seconds=4.0 caught_up=true failed_cycles=16 incomplete_tables=0 checkpoint_age_seconds=0.1 lag_peak_seconds=0.6 catchup_seconds=0.0 applied_transactions=8"] |
| source-sigkill | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=13; rolled_back=1 |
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
| source-restart-during-drift-reprobe | lifecycle:drift-reprobe-held | PASS | SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE' |
| source-restart-during-drift-reprobe | converged:restart-during-drift-reprobe-recovered | PASS |  |
| source-restart-during-drift-reprobe | dlq:restart-during-drift-reprobe-recovered | PASS | [] |
| source-restart-during-drift-reprobe | lifecycle:restart-during-drift-reprobe:recovered-without-action | PASS | unhealthy after 0.3s; source down 12.8s; recovered 0.2s after the source returned; peak lag 0.1s; error runs 10; exported errors 0; exported warnings 2; recovery events 1; states streaming:widgets=needs_resync error:accounts=error,audit=error,beats=error,ledger=error,widgets=needs_resync |
| source-restart-during-drift-reprobe | lifecycle:restart-during-drift-reprobe:counts-and-checksums | PASS | accounts 2/2 dc07698864d19f76; audit 11/11 b77b51e7bf7f587c; beats 65/65 4d351b2237575eb2; ledger 19/19 bb6b7e1decfea21e; widgets 2002/2002 9996340a6c6a5de8 |
| source-restart-during-drift-reprobe | lifecycle:restart-during-drift-reprobe:reported-as-transient | PASS | errors=[]; recovery=["replication.recovered db=db_18a775bbfda15ed1137ba977b65723c6 the source is back after 2.3s; read to the end of the source's log, 1 table incomplete down_seconds=2.3 caught_up=false failed_cycles=9 incomplete_tables=1 checkpoint_age_seconds=0.1 lag_peak_seconds=12.7 catchup_seconds=0.0 applied_transactions=4"] |
| source-restart-during-drift-reprobe | lifecycle:restart-during-drift-reprobe:copied-once | PASS | 1 copies of widgets |
| source-restart-during-drift-reprobe | lifecycle:restart-during-drift-reprobe:one-warning | PASS | table copied again db=db_18a775bbfda15ed1137ba977b65723c6 table=widgets: a row image of 6 columns meets a tracked table of 5 and no schema statement says what changed; the source's present shape is no |
| source-restart-during-drift-reprobe | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=13; rolled_back=1 |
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
| panic-every-cycle | panic:other-database-follows | PASS | 2652ms |
| panic-every-cycle | panic:never-reads-streaming | PASS | [["error",5]] |
| panic-every-cycle | panic:each-cycle-is-a-failed-run | PASS | 11 runs |
| panic-every-cycle | panic:retried-at-the-cadence | PASS | 10 in 2652ms |
| panic-every-cycle | panic:tables-say-why | PASS | [["error","panicked: failpoint cdc.after_ingest"],["error","panicked: failpoint cdc.after_ingest"],["error","panicked: failpoint cdc.after_ingest"]] |
| panic-every-cycle | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=108; rolled_back=11 |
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
| panic-cdc-ingest | panic:run-says-why | PASS | {"id":"run_2c5301a3e7795ee47efa1bd8577b9a42","database_id":"db_edaeb066c2e8e473338ccf7fc41281e7","table":null,"kind":"cdc","status":"error","rows":0,"bytes":0,"duration_ms":21,"error":"panicked: failpoint cdc.after_ingest","started_at":"2026-12-29T04:17:17.868911161+00:00"} |
| panic-cdc-ingest | panic:same-process-goes-on | PASS |  |
| panic-cdc-ingest | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=31; rolled_back=3 |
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
| panic-cdc-checkpoint | panic:run-says-why | PASS | {"id":"run_b7b432a1b1561109a846934c8b94289a","database_id":"db_2a676f90e0c7b0975fc33cbe927e42e7","table":null,"kind":"cdc","status":"error","rows":0,"bytes":0,"duration_ms":22,"error":"panicked: failpoint cdc.before_checkpoint_commit","started_at":"2026-12-29T04:17:19.458705558+00:00"} |
| panic-cdc-checkpoint | panic:same-process-goes-on | PASS |  |
| panic-cdc-checkpoint | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=32; rolled_back=3 |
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
| panic-wal-sync | panic:run-says-why | PASS | {"id":"run_703777d2dd581636fca19707bf699de2","database_id":"db_3b6b4879fb8e9181cdcbe22e897d3ecf","table":null,"kind":"cdc","status":"error","rows":0,"bytes":0,"duration_ms":50,"error":"panicked: a scoped thread panicked","started_at":"2026-12-29T04:17:21.091643015+00:00"} |
| panic-wal-sync | panic:same-process-goes-on | PASS |  |
| panic-wal-sync | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=31; rolled_back=3 |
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
| panic-poll-ingest | panic:run-says-why | PASS | {"id":"run_21fdc768232d9516f8a89a392e48d110","database_id":"db_5b709a9d5b32795b752b809cc63b31f5","table":null,"kind":"polling","status":"error","rows":0,"bytes":0,"duration_ms":20,"error":"panicked: failpoint poll.after_ingest","started_at":"2026-12-29T04:17:22.718178007+00:00"} |
| panic-poll-ingest | panic:same-process-goes-on | PASS |  |
| panic-poll-ingest | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=21; rolled_back=2 |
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
| panic-table-resync | panic:run-says-why | PASS | {"id":"run_e12c9e9adb13343265a383dc0616f33f","database_id":"db_2254e62d1e4285c10c6bf5e9e529b211","table":"accounts","kind":"resnapshot","status":"error","rows":0,"bytes":0,"duration_ms":28,"error":"invalid snapshot configuration: snapshot worker stopped: task 24 panicked with message \"failpoint snapshot.chunk.after_ingest\"","started_at":"2026-12-29T04:17:28.369487201+00:00"} |
| panic-table-resync | panic:same-process-goes-on | PASS |  |
| panic-table-resync | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=28; rolled_back=3 |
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
| copy-partial-error | converged:after the copy that failed, with 4297 rows | PASS |  |
| copy-partial-error | dlq:after the copy that failed, with 4297 rows | PASS | [] |
| copy-partial-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=67; rolled_back=7 |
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
| copy-partial-panic | converged:after the copy that failed, with 3386 rows | PASS |  |
| copy-partial-panic | dlq:after the copy that failed, with 3386 rows | PASS | [] |
| copy-partial-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=62; rolled_back=6 |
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
| copy-first-error | copy:never-healthy-without-tables | PASS | error with 0 tables, polling with 1 tables |
| copy-first-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=492; rolled_back=54 |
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
| copy-first-panic | copy:never-healthy-without-tables | PASS | snapshotting with 0 tables, error with 0 tables, polling with 1 tables |
| copy-first-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=497; rolled_back=55 |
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
| copy-forced-error | copy:no-cycle-without-a-position | PASS | 0 of 2 runs |
| copy-forced-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=474; rolled_back=52 |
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
| copy-forced-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=420; rolled_back=46 |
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
| copy-forced-late-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=61; rolled_back=6 |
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
| copy-forced-late-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=64; rolled_back=7 |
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
| copy-first-late-error | copy:every-row-once | PASS | rows, numbers and their sum: 2109,2109,2222886 of 2109,2109,2222886 |
| copy-first-late-error | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=74; rolled_back=8 |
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
| copy-first-late-panic | copy:every-row-once | PASS | rows, numbers and their sum: 2900,2900,4203550 of 2900,2900,4203550 |
| copy-first-late-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=92; rolled_back=10 |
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
| copy-first-late-abort | durable-before-restart:fault-snapshot.table.before_complete | PASS | {"checkpoints":[{"db_id":"db_ae0cc3a5595155b8292abc8af16bae40","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-42603,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000021","binlog_pos":70873761,"poll_cursors_json":null,"updated_at":"2026-12-29T04:19:17.598384620+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| copy-first-late-abort | churn:during-crash:snapshot.table.before_complete | PASS | commits=63→67 |
| copy-first-late-abort | copy:every-row-once | PASS | rows, numbers and their sum: 3829,3829,7328706 of 3829,3829,7328706 |
| copy-first-late-abort | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=96; rolled_back=10 |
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
| copy-reset-fails-late | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=14; rolled_back=1 |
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
| mx-forced-nokey-cdc-chunk-panic-ins | copy:exact-and-never-healthy-while-wrong | PASS | 45 transactions, 53 samples; 1194ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > error: a_side=error b_doomed=error m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=snapshotting z_tail=needs_resync; exact and healthy 1.1s after the last write |
| mx-forced-nokey-cdc-chunk-panic-ins | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=194; rolled_back=21 |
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
| mx-forced-int-cdc-handoff-error-upd | copy:exact-and-never-healthy-while-wrong | PASS | 31 transactions, 25 samples; 316ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > snapshotting: a_side=pending b_doomed=pending m_subject=pending z_tail=snapshotting > snapshotting: a_side=pending b_doomed=pending m_subject=pending z_tail=pending > error: a_side=error b_doomed=error m_subject=error z_tail=error; exact and healthy 1.0s after the last write |
| mx-forced-int-cdc-handoff-error-upd | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=951; rolled_back=105 |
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
| mx-partial-nokey-cdc-whole-kill-ins | durable-before-restart:fault-snapshot.table.before_complete | PASS | {"checkpoints":[{"db_id":"db_9d64e962426786c27853e12865bdb22e","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-47323,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000021","binlog_pos":84598599,"poll_cursors_json":null,"updated_at":"2026-12-29T04:20:16.054723292+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mx-partial-nokey-cdc-whole-kill-ins | churn:during-crash:snapshot.table.before_complete | PASS | commits=113→117 |
| mx-partial-nokey-cdc-whole-kill-ins | copy:exact-and-never-healthy-while-wrong | PASS | 70 transactions, 60 samples; 930ms; streaming: a_side=streaming b_doomed=snapshotting m_subject=snapshotting z_tail=snapshotting > streaming: a_side=streaming b_doomed=streaming m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=snapshotting z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=streaming z_tail=needs_resync; exact and healthy 1.0s after the last write |
| mx-partial-nokey-cdc-whole-kill-ins | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=215; rolled_back=23 |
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
| mx-resync-nokey-cdc-final-kill-ins | durable-before-restart:fault-snapshot.before_bookkeeping | PASS | {"checkpoints":[{"db_id":"db_6989c4021789d6c9a81d19ec3ca39e45","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-47636,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000021","binlog_pos":90387042,"poll_cursors_json":null,"updated_at":"2026-12-29T04:20:27.027640625+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mx-resync-nokey-cdc-final-kill-ins | churn:during-crash:snapshot.before_bookkeeping | PASS | commits=126→128 |
| mx-resync-nokey-cdc-final-kill-ins | copy:exact-and-never-healthy-while-wrong | PASS | 52 transactions, 67 samples; 206ms; streaming: a_side=streaming b_doomed=streaming m_subject=snapshotting z_tail=streaming; exact and healthy 0.9s after the last write |
| mx-resync-nokey-cdc-final-kill-ins | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=207; rolled_back=22 |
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
| mx-first-text-poll-chunk-kill-droptab | durable-before-restart:fault-snapshot.chunk.after_ingest | PASS | {"checkpoints":[{"db_id":"db_07a4e2fc11f0af687240f1f261b46ef4","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-47916,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000021","binlog_pos":96145774,"poll_cursors_json":null,"updated_at":"2026-12-29T04:20:35.875961533+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| mx-first-text-poll-chunk-kill-droptab | churn:during-crash:snapshot.chunk.after_ingest | PASS | commits=81→85 |
| mx-first-text-poll-chunk-kill-droptab | copy:exact-and-never-healthy-while-wrong | PASS | 94 transactions, 100 samples; 1977ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > snapshotting: a_side=pending b_doomed=excluded m_subject=snapshotting z_tail=snapshotting > polling: a_side=polling b_doomed=excluded m_subject=pending z_tail=pending; exact and healthy 2.3s after the last write |
| mx-first-text-poll-chunk-kill-droptab | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=268; rolled_back=29 |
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
| mx-forced-text-poll-final-error-del | copy:exact-and-never-healthy-while-wrong | PASS | 74 transactions, 125 samples; 1848ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > polling: a_side=polling b_doomed=polling m_subject=pending z_tail=pending > polling: a_side=polling b_doomed=polling m_subject=polling z_tail=polling > error: a_side=error b_doomed=error m_subject=error z_tail=error > polling: a_side=polling b_doomed=polling m_subject=error z_tail=error; exact and healthy 2.1s after the last write |
| mx-forced-text-poll-final-error-del | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1316; rolled_back=146 |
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
| mx-forced-comp-cdc-whole-error-droptab | copy:exact-and-never-healthy-while-wrong | PASS | 39 transactions, 55 samples; 929ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > error: a_side=error b_doomed=error m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=excluded m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=excluded m_subject=snapshotting z_tail=needs_resync; exact and healthy 1.1s after the last write |
| mx-forced-comp-cdc-whole-error-droptab | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=202; rolled_back=22 |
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
| mx-forced-nokey-cdc-read-lost-dropcol | copy:exact-and-never-healthy-while-wrong | PASS | 37 transactions, 29 samples; cut at page 1; 1040ms; snapshotting: a_side=pending b_doomed=pending m_subject=snapshotting z_tail=snapshotting > error: a_side=error b_doomed=error m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=needs_resync z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=snapshotting z_tail=needs_resync > streaming: a_side=streaming b_doomed=streaming m_subject=streaming z_tail=needs_resync; exact and healthy 1.0s after the last write |
| mx-forced-nokey-cdc-read-lost-dropcol | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1000; rolled_back=111 |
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
| owed-source-changed-schema | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 39 samples; exact and healthy 1.4s after the last write |
| owed-source-changed-schema | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=114; rolled_back=12 |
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
| owed-new-table | copy:exact-and-never-healthy-while-wrong | PASS | 53 transactions, 51 samples; exact and healthy 15.0s after the last write |
| owed-new-table | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=612; rolled_back=68 |
| owed-new-table | converged:after-recovery | PASS |  |
| owed-new-table | dlq:after-recovery | PASS | [] |
| owed-new-table | converged:after-live-writes | PASS |  |
| owed-new-table | dlq:after-live-writes | PASS | [] |
| owed-new-table | converged:after-second-restart | PASS |  |
| owed-new-table | dlq:after-second-restart | PASS | [] |
| owed-new-table | automatic:no-manual-repair-event | PASS |  |
| owed-new-source | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| owed-new-source | converged:baseline | PASS |  |
| owed-new-source | dlq:baseline | PASS | [] |
| owed-new-source | owed:another-server-is-followed | PASS |  |
| owed-new-source | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.6s after the last write |
| owed-new-source | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=466; rolled_back=51 |
| owed-new-source | converged:after-recovery | PASS |  |
| owed-new-source | dlq:after-recovery | PASS | [] |
| owed-new-source | converged:after-live-writes | PASS |  |
| owed-new-source | dlq:after-live-writes | PASS | [] |
| owed-new-source | converged:after-second-restart | PASS |  |
| owed-new-source | dlq:after-second-restart | PASS | [] |
| owed-new-source | automatic:no-manual-repair-event | PASS |  |
| owed-pause | contract | PASS | crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile |
| owed-pause | converged:baseline | PASS |  |
| owed-pause | dlq:baseline | PASS | [] |
| owed-pause | owed:a-pause-holds | PASS | 0 statements, reads paused |
| owed-pause | copy:exact-and-never-healthy-while-wrong | PASS | 471 transactions, 38 samples; exact and healthy 2.2s after the last write |
| owed-pause | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1711; rolled_back=190 |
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
| owed-pause-while-probing | owed:reads-as-paused | PASS | {"database_id":"db_0fa842a80de9761b4eb14b71b7a797cd","state":"paused","effective_mode":"paused","job":null,"replication":{"caught_up":false,"watermark":"unknown","unverified_tables":0,"incomplete_tables":0,"quarantined_tables":0,"awaiting_copy_tables":0,"copying_tables":0,"missing_tables":0,"paused_tables":0,"paused_stale_tables":0,"pending_repair_tables":0,"checkpoint_age_seconds":3.247676361},"t |
| owed-pause-while-probing | copy:exact-and-never-healthy-while-wrong | PASS | 192 transactions, 91 samples; exact and healthy 0.4s after the last write |
| owed-pause-while-probing | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1109; rolled_back=123 |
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
| owed-forced-then-plain | copy:exact-and-never-healthy-while-wrong | PASS | 409 transactions, 26 samples; exact and healthy 1.6s after the last write |
| owed-forced-then-plain | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1575; rolled_back=175 |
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
| owed-cancelled-by-reset | owed:the-reset-did-not-complete | PASS | Error: /api/databases/db_95bd38d089b7838f24f78a8a3348b65a/reset: HTTP 500: {"error":"failpoint reset.before_metadata_wipe"} |
| owed-cancelled-by-reset | owed:cycles-went-on | PASS | transaction 330 of 330; [["a_side","streaming"],["b_doomed","streaming"],["m_subject","streaming"],["z_tail","streaming"]] |
| owed-cancelled-by-reset | copy:exact-and-never-healthy-while-wrong | PASS | 450 transactions, 294 samples; exact and healthy 0.4s after the last write |
| owed-cancelled-by-reset | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1582; rolled_back=175 |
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
| owed-never-probed | owed:unprobed-does-not-loop | PASS | accepted; 1 runs, 3560 statements in 35s, reads streaming:  |
| owed-never-probed | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 918 samples; exact and healthy 0.4s after the last write |
| owed-never-probed | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1062; rolled_back=118 |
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
| purge-recovery-cancelled-probing | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_e5097cdb83c7b71a3cf979d3df226702 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-61109, |
| purge-recovery-cancelled-probing | copy:exact-and-never-healthy-while-wrong | PASS | 359 transactions, 48 samples; the resync was accepted; soon after: a_side answers with 100/100; soon after: m_subject answers with 150/150; soon after: z_tail answers with 100/100; exact and healthy 1.3s after the last write |
| purge-recovery-cancelled-probing | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=414; rolled_back=46 |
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
| purge-recovery-cancelled-copying | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_f4451d481016ba240f2325fa3c0add82 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-61902, |
| purge-recovery-cancelled-copying | copy:exact-and-never-healthy-while-wrong | PASS | 363 transactions, 49 samples; the resync was accepted; soon after: a_side answers with 100/100; soon after: m_subject is refused; soon after: z_tail is refused; exact and healthy 1.9s after the last write |
| purge-recovery-cancelled-copying | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=422; rolled_back=46 |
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
| purge-recovery-paused-probe | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_d50a4b96c0158bd547a644d0ba7c8205 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-62689, |
| purge-recovery-paused-probe | copy:exact-and-never-healthy-while-wrong | PASS | 306 transactions, 27 samples; while paused: a_side answers with 100/100; while paused: m_subject answers with 150/150; while paused: z_tail answers with 100/100; soon after: a_side answers with 100/100; soon after: m_subject answers with 150/150; soon after: z_tail answers with 100/100; exact and healthy 2.0s after the last write |
| purge-recovery-paused-probe | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=398; rolled_back=44 |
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
| purge-recovery-killed-probing | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_52ba5c2560b29621c8a428b3be83e7d1 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-63421, |
| purge-recovery-killed-probing | copy:exact-and-never-healthy-while-wrong | PASS | 158 transactions, 48 samples; soon after: a_side answers with 100/100; soon after: m_subject answers with 150/150; soon after: z_tail answers with 100/100; exact and healthy 1.0s after the last write |
| purge-recovery-killed-probing | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=199; rolled_back=22 |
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
| purge-recovery-killed-copying-addcol | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_b193cec6ee36085eb291b4aa62c67256 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-63801, |
| purge-recovery-killed-copying-addcol | copy:exact-and-never-healthy-while-wrong | PASS | 161 transactions, 25 samples; soon after: a_side answers with 100/100; soon after: m_subject answers with 150/150; soon after: z_tail answers with 100/100; exact and healthy 1.0s after the last write |
| purge-recovery-killed-copying-addcol | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=953; rolled_back=105 |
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
| purge-recovery-killed-copying-dropcol | diagnostic:cdc\.resnapshot .*unavailable source position | PASS | pintail cdc.resnapshot db=db_c281b0f87891a7c0a209daa7cbcb3beb rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '916804af-033c-11f2-b054-3eebc269bcc1:1-64942, |
| purge-recovery-killed-copying-dropcol | copy:exact-and-never-healthy-while-wrong | PASS | 176 transactions, 25 samples; soon after: a_side answers with 100/100; soon after: m_subject answers with 150/150; soon after: z_tail answers with 100/100; exact and healthy 1.0s after the last write |
| purge-recovery-killed-copying-dropcol | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1053; rolled_back=117 |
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
| owed-created-table-backup | copy:exact-and-never-healthy-while-wrong | PASS | 332 transactions, 290 samples; the backup was accepted; attempts began with completed_chunks=0, completed_chunks=0; exact and healthy 1.3s after the last write |
| owed-created-table-backup | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1453; rolled_back=161 |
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
| fk-parent-rekeyed | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 143 samples; the child reads error when the parent failed; 300 child rows at the source before the change, 300 after; exact and healthy 6.3s after the last write |
| fk-parent-rekeyed | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1087; rolled_back=120 |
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
| fk-grandchild-replaced | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 810 samples; the child reads error when the parent failed; 300 child rows at the source before the change, 297 after; exact and healthy 31.1s after the last write |
| fk-grandchild-replaced | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1006; rolled_back=111 |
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
| fk-grandchild-rekeyed | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 1647 samples; the child reads error when the parent failed; 300 child rows at the source before the change, 300 after; exact and healthy 61.2s after the last write |
| fk-grandchild-rekeyed | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=2016; rolled_back=224 |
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
| fk-grandchild-deleted | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 764 samples; the child reads error when the parent failed; 300 child rows at the source before the change, 297 after; exact and healthy 30.9s after the last write |
| fk-grandchild-deleted | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1787; rolled_back=198 |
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
| fk-queued-then-panic | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 796 samples; exact and healthy 30.3s after the last write |
| fk-queued-then-panic | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1898; rolled_back=210 |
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
| fk-parent-rekeyed-killed | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 804 samples; the child reads error when the parent failed; 300 child rows at the source before the change, 300 after; killed at SELECT `parent_id`,`line`,`body` FROM `sub_e4c34720`.`fk_child` ORDER BY `parent_id`,`line` LIMIT 10000 OFFSET 0; exact and healthy 0.9s after the last write |
| fk-parent-rekeyed-killed | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1896; rolled_back=210 |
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
| owed-every-table-fails | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 57 samples; exact and healthy 2.9s after the last write |
| owed-every-table-fails | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=700; rolled_back=77 |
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
| fence-truncate-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.6s after the last write |
| fence-truncate-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=353; rolled_back=39 |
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
| fence-swap-before-nokey | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 1.8s after the last write |
| fence-swap-before-nokey | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=364; rolled_back=40 |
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
| fence-drop-another-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 1.1s after the last write |
| fence-drop-another-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=369; rolled_back=40 |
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
| fence-drop-recreate-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.9s after the last write |
| fence-drop-recreate-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=382; rolled_back=42 |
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
| fence-drop-recreate-late-same-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.5s after the last write |
| fence-drop-recreate-late-same-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=642; rolled_back=71 |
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
| fence-rename-known-early-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 1.0s after the last write |
| fence-rename-known-early-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=394; rolled_back=43 |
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
| fence-renumbered-int | fence:logs-are-renumbered | PASS | mysql-bin.000039 to mysql-bin.000001 |
| fence-renumbered-int | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.9s after the last write |
| fence-renumbered-int | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=73; rolled_back=8 |
| fence-renumbered-int | converged:after-recovery | PASS |  |
| fence-renumbered-int | dlq:after-recovery | PASS | [] |
| fence-renumbered-int | converged:after-live-writes | PASS |  |
| fence-renumbered-int | dlq:after-live-writes | PASS | [] |
| fence-renumbered-int | converged:after-second-restart | PASS |  |
| fence-renumbered-int | dlq:after-second-restart | PASS | [] |
| fence-renumbered-int | automatic:no-manual-repair-event | PASS |  |
| session-limited-cdc | contract | PASS | crates/pintail-snapshot/src/lib.rs: a row read by a copy is the row the stream would have written |
| session-limited-cdc | converged:baseline | PASS |  |
| session-limited-cdc | dlq:baseline | PASS | [] |
| session-limited-cdc | session:right-after-changes-1 | PASS | [] |
| session-limited-cdc | session:right-after-changes-2 | PASS | [] |
| session-limited-cdc | session:no-value-is-padded | PASS | [["b","1","5","6"],["c  d","4","9","10"],["n2","2","5","6"]] read as [["b","1","5","6"],["c  d","4","9","10"],["n2","2","5","6"]] |
| session-limited-cdc | session:nothing-was-cut-off | PASS |  |
| session-limited-cdc | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| session-limited-cdc | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=327; rolled_back=36 |
| session-limited-cdc | converged:after-recovery | PASS |  |
| session-limited-cdc | dlq:after-recovery | PASS | [] |
| session-limited-cdc | converged:after-live-writes | PASS |  |
| session-limited-cdc | dlq:after-live-writes | PASS | [] |
| session-limited-cdc | converged:after-second-restart | PASS |  |
| session-limited-cdc | dlq:after-second-restart | PASS | [] |
| session-limited-cdc | automatic:no-manual-repair-event | PASS |  |
| session-padded-poll | contract | PASS | crates/pintail-snapshot/src/lib.rs: a row read by a copy is the row the stream would have written |
| session-padded-poll | converged:baseline | PASS |  |
| session-padded-poll | dlq:baseline | PASS | [] |
| session-padded-poll | session:right-after-changes-1 | PASS | [] |
| session-padded-poll | session:right-after-changes-2 | PASS | [] |
| session-padded-poll | session:no-value-is-padded | PASS | [["b","1","5","6"],["c  d","4","9","10"],["n2","2","5","6"]] read as [["b","1","5","6"],["c  d","4","9","10"],["n2","2","5","6"]] |
| session-padded-poll | session:nothing-was-cut-off | PASS |  |
| session-padded-poll | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| session-padded-poll | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=548; rolled_back=60 |
| session-padded-poll | converged:after-recovery | PASS |  |
| session-padded-poll | dlq:after-recovery | PASS | [] |
| session-padded-poll | converged:after-live-writes | PASS |  |
| session-padded-poll | dlq:after-live-writes | PASS | [] |
| session-padded-poll | converged:after-second-restart | PASS |  |
| session-padded-poll | dlq:after-second-restart | PASS | [] |
| session-padded-poll | automatic:no-manual-repair-event | PASS |  |
| session-signed-cdc-57 | contract | PASS | crates/pintail-snapshot/src/lib.rs: a row read by a copy is the row the stream would have written |
| session-signed-cdc-57 | converged:baseline | PASS |  |
| session-signed-cdc-57 | dlq:baseline | PASS | [] |
| session-signed-cdc-57 | session:source-is-elsewhere | PASS | latin1, +05:30 |
| session-signed-cdc-57 | session:every-value-is-the-sources | PASS |  |
| session-signed-cdc-57 | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=259; rolled_back=28 |
| session-signed-cdc-57 | converged:after-recovery | PASS |  |
| session-signed-cdc-57 | dlq:after-recovery | PASS | [] |
| session-signed-cdc-57 | converged:after-live-writes | PASS |  |
| session-signed-cdc-57 | dlq:after-live-writes | PASS | [] |
| session-signed-cdc-57 | converged:after-second-restart | PASS |  |
| session-signed-cdc-57 | dlq:after-second-restart | PASS | [] |
| session-signed-cdc-57 | automatic:no-manual-repair-event | PASS |  |
| session-text-cdc | contract | PASS | crates/pintail-snapshot/src/lib.rs: a row read by a copy is the row the stream would have written |
| session-text-cdc | converged:baseline | PASS |  |
| session-text-cdc | dlq:baseline | PASS | [] |
| session-text-cdc | session:source-is-elsewhere | PASS | latin1, +05:30 |
| session-text-cdc | session:every-value-is-the-sources | PASS |  |
| session-text-cdc | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=221; rolled_back=24 |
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
| session-text-poll | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=212; rolled_back=23 |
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
| session-wide-cdc | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=223; rolled_back=24 |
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
| session-wide-poll | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=200; rolled_back=22 |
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
| session-time-cdc | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=202; rolled_back=22 |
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
| session-time-poll | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=206; rolled_back=22 |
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
| database-neighbours-in-the-backlog | database:the-log-has-every-drop | PASS | 38: DROP DATABASE `sub_69229ae32` \| DROP DATABASE sub_69229ae32 \| DROP DATABASE IF EXISTS sub_69229ae32 \| drop schema if exists `sub_69229ae32` \| /* gone */ DROP DATABASE IF EXISTS `sub_69229ae32` \| DROP DATABASE`sub_69229ae32` \| DROP DATABASE\n`sub_69229ae32` \| DROP DATABASE `sub_69229ae32` \| DROP DATABASE `sub_69229ae3_old` \| DROP DATABASE sub_69229ae3_old \| DROP DATABASE IF EXISTS sub_69229ae3_old \| drop schema if exists `sub_69229ae3_old` \| /* gone */ DROP DATABASE IF EXISTS `sub_69229ae3_old` \| DROP DATABASE`sub_69229ae3_old` \| DROP DATABASE\n`sub_69229ae3_old` \| DROP DATABASE `sub_69229ae3_old` \| DROP DATABASE `sub_69229ae` \| DROP DATABASE sub_69229ae \| DROP DATABASE IF EXISTS sub_69229ae \| drop schema if exists `sub_69229ae` \| /* gone */ DROP DATABASE IF EXISTS `sub_69229ae` \| DROP DATABASE`sub_69229ae` \| DROP DATABASE\n`sub_69229ae` \| DROP DATABASE `sub_69229ae` \| DROP DATABASE `sub_69229ae3-x` \| drop schema if exists `sub_69229ae3-x` \| /* gone */ DROP DATABASE IF EXISTS `sub_69229ae3-x` \| DROP DATABASE`sub_69229ae3-x` \| DROP DATABASE\n`sub_69229ae3-x` \| DROP DATABASE `sub_69229ae3-x` \| DROP DATABASE `x_sub_69229ae3` \| DROP DATABASE x_sub_69229ae3 \| DROP DATABASE IF EXISTS x_sub_69229ae3 \| drop schema if exists `x_sub_69229ae3` \| /* gone */ DROP DATABASE IF EXISTS `x_sub_69229ae3` \| DROP DATABASE`x_sub_69229ae3` \| DROP DATABASE\n`x_sub_69229ae3` \| DROP DATABASE `x_sub_69229ae3` |
| database-neighbours-in-the-backlog | database:another-one-changes-nothing | PASS | 5 other databases dropped |
| database-neighbours-in-the-backlog | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; logged: DROP DATABASE `sub_69229ae32` \| DROP DATABASE sub_69229ae32 \| DROP DATABASE IF EXISTS sub_69229ae32 \| drop schema if exists `sub_69229ae32` \| /* gone */ DROP DATABASE IF EXISTS `sub_69229ae32` \| DROP DATABASE`sub_69229ae32` \| DROP DATABASE\n`sub_69229ae32` \| DROP DATABASE `sub_69229ae32` \| DROP DATABASE `sub_69229ae3_old` \| DROP DATABASE sub_69229ae3_old \| DROP DATABASE IF EXISTS sub_69229ae3_old \| drop schema if exists `sub_69229ae3_old` \| /* gone */ DROP DATABASE IF EXISTS `sub_69229ae3_old` \| DROP DATABASE`sub_69229ae3_old` \| DROP DATABASE\n`sub_69229ae3_old` \| DROP DATABASE `sub_69229ae3_old` \| DROP DATABASE `sub_69229ae` \| DROP DATABASE sub_69229ae \| DROP DATABASE IF EXISTS sub_69229ae \| drop schema if exists `sub_69229ae` \| /* gone */ DROP DATABASE IF EXISTS `sub_69229ae` \| DROP DATABASE`sub_69229ae` \| DROP DATABASE\n`sub_69229ae` \| DROP DATABASE `sub_69229ae` \| DROP DATABASE `sub_69229ae3-x` \| drop schema if exists `sub_69229ae3-x` \| /* gone */ DROP DATABASE IF EXISTS `sub_69229ae3-x` \| DROP DATABASE`sub_69229ae3-x` \| DROP DATABASE\n`sub_69229ae3-x` \| DROP DATABASE `sub_69229ae3-x` \| DROP DATABASE `x_sub_69229ae3` \| DROP DATABASE x_sub_69229ae3 \| DROP DATABASE IF EXISTS x_sub_69229ae3 \| drop schema if exists `x_sub_69229ae3` \| /* gone */ DROP DATABASE IF EXISTS `x_sub_69229ae3` \| DROP DATABASE`x_sub_69229ae3` \| DROP DATABASE\n`x_sub_69229ae3` \| DROP DATABASE `x_sub_69229ae3`; exact and healthy 0.9s after the last write |
| database-neighbours-in-the-backlog | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=144; rolled_back=15 |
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
| database-made-again-in-the-backlog | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=177; rolled_back=19 |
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
| database-made-again-in-two-cycles | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 2.5s after the last write |
| database-made-again-in-two-cycles | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=197; rolled_back=21 |
| database-made-again-in-two-cycles | converged:after-recovery | PASS |  |
| database-made-again-in-two-cycles | dlq:after-recovery | PASS | [] |
| database-made-again-in-two-cycles | converged:after-live-writes | PASS |  |
| database-made-again-in-two-cycles | dlq:after-live-writes | PASS | [] |
| database-made-again-in-two-cycles | converged:after-second-restart | PASS |  |
| database-made-again-in-two-cycles | dlq:after-second-restart | PASS | [] |
| database-made-again-in-two-cycles | automatic:no-manual-repair-event | PASS |  |
| server-tagged-transactions | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-tagged-transactions | converged:baseline | PASS |  |
| server-tagged-transactions | dlq:baseline | PASS | [] |
| server-tagged-transactions | server:tags-stand-in-one-entry | PASS | df7e502e-0341-11f2-8588-86062932595c:1-30:blue:1-12:red:1-6 |
| server-tagged-transactions | interrupts at cdc.after_ingest | PASS | failpoint cdc.after_ingest hit 1: aborting |
| server-tagged-transactions | durable-before-restart:fault-cdc.after_ingest | PASS | {"checkpoints":[{"db_id":"db_fdf41cd0c5cb52116fe10281361db78b","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-84777,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000001","binlog_pos":31087071,"poll_cursors_json":null,"updated_at":"2026-12-29T04:39:51.918508632+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| server-tagged-transactions | churn:during-crash:cdc.after_ingest | PASS | commits=350→353 |
| server-tagged-transactions | interrupts at cdc.after_first_table_sync | PASS | failpoint cdc.after_first_table_sync hit 1: aborting |
| server-tagged-transactions | durable-before-restart:fault-cdc.after_first_table_sync | PASS | {"checkpoints":[{"db_id":"db_fdf41cd0c5cb52116fe10281361db78b","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-84777,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000001","binlog_pos":31087071,"poll_cursors_json":null,"updated_at":"2026-12-29T04:39:51.918508632+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| server-tagged-transactions | churn:during-crash:cdc.after_first_table_sync | PASS | commits=422→425 |
| server-tagged-transactions | interrupts at cdc.before_checkpoint_commit | PASS | failpoint cdc.before_checkpoint_commit hit 1: aborting |
| server-tagged-transactions | durable-before-restart:fault-cdc.before_checkpoint_commit | PASS | {"checkpoints":[{"db_id":"db_fdf41cd0c5cb52116fe10281361db78b","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-84777,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000001","binlog_pos":31087071,"poll_cursors_json":null,"updated_at":"2026-12-29T04:39:51.918508632+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| server-tagged-transactions | churn:during-crash:cdc.before_checkpoint_commit | PASS | commits=494→496 |
| server-tagged-transactions | server:tagged-transactions-are-followed | PASS |  |
| server-tagged-transactions | server:tags-copy-nothing | PASS |  |
| server-tagged-transactions | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 1.1s after the last write |
| server-tagged-transactions | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=617; rolled_back=68 |
| server-tagged-transactions | converged:after-recovery | PASS |  |
| server-tagged-transactions | dlq:after-recovery | PASS | [] |
| server-tagged-transactions | converged:after-live-writes | PASS |  |
| server-tagged-transactions | dlq:after-live-writes | PASS | [] |
| server-tagged-transactions | converged:after-second-restart | PASS |  |
| server-tagged-transactions | dlq:after-second-restart | PASS | [] |
| server-tagged-transactions | automatic:no-manual-repair-event | PASS |  |
| server-replica-promoted | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-replica-promoted | converged:baseline | PASS |  |
| server-replica-promoted | dlq:baseline | PASS | [] |
| server-replica-promoted | server:a-failover-copies-nothing | PASS |  |
| server-replica-promoted | server:the-way-back-copies-nothing | PASS |  |
| server-replica-promoted | server:a-failover-loses-nothing | PASS |  |
| server-replica-promoted | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-replica-promoted | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=501; rolled_back=55 |
| server-replica-promoted | converged:after-recovery | PASS |  |
| server-replica-promoted | dlq:after-recovery | PASS | [] |
| server-replica-promoted | converged:after-live-writes | PASS |  |
| server-replica-promoted | dlq:after-live-writes | PASS | [] |
| server-replica-promoted | converged:after-second-restart | PASS |  |
| server-replica-promoted | dlq:after-second-restart | PASS | [] |
| server-replica-promoted | automatic:no-manual-repair-event | PASS |  |
| server-replica-own-writes | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-replica-own-writes | converged:baseline | PASS |  |
| server-replica-own-writes | dlq:baseline | PASS | [] |
| server-replica-own-writes | server:a-replicas-own-transactions-copy-nothing | PASS |  |
| server-replica-own-writes | server:a-replicas-own-transactions-are-no-loss | PASS |  |
| server-replica-own-writes | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-replica-own-writes | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=378; rolled_back=41 |
| server-replica-own-writes | converged:after-recovery | PASS |  |
| server-replica-own-writes | dlq:after-recovery | PASS | [] |
| server-replica-own-writes | converged:after-live-writes | PASS |  |
| server-replica-own-writes | dlq:after-live-writes | PASS | [] |
| server-replica-own-writes | converged:after-second-restart | PASS |  |
| server-replica-own-writes | dlq:after-second-restart | PASS | [] |
| server-replica-own-writes | automatic:no-manual-repair-event | PASS |  |
| server-wait-ended | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-wait-ended | converged:baseline | PASS |  |
| server-wait-ended | dlq:baseline | PASS | [] |
| server-wait-ended | server:stands-still-until-told | PASS |  |
| server-wait-ended | server:a-forced-snapshot-ends-the-wait | PASS | 1413 ms;   |
| server-wait-ended | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.3s after the last write |
| server-wait-ended | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=554; rolled_back=61 |
| server-wait-ended | converged:after-recovery | PASS |  |
| server-wait-ended | dlq:after-recovery | PASS | [] |
| server-wait-ended | converged:after-live-writes | PASS |  |
| server-wait-ended | dlq:after-live-writes | PASS | [] |
| server-wait-ended | converged:after-second-restart | PASS |  |
| server-wait-ended | dlq:after-second-restart | PASS | [] |
| server-wait-ended | automatic:no-manual-repair-event | PASS |  |
| server-wait-polled | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-wait-polled | converged:baseline | PASS |  |
| server-wait-polled | dlq:baseline | PASS | [] |
| server-wait-polled | server:polling-does-not-get-round-the-wait | PASS |  [] |
| server-wait-polled | server:a-polled-server-is-copied-from | PASS | run_e703fc60bd81ce0e0706af662e3a75ee: {"id":"run_e703fc60bd81ce0e0706af662e3a75ee","database_id":"db_22af7593c688fc5cd25e8deea9319d0e","table":"a_side","kind":"resnapshot","status":"completed","rows":300,"bytes":0,"duration_ms":37,"error":null,"started_at":"2026-12-29T04:41:26.180647072+00:00"} |
| server-wait-polled | server:a-polled-server-is-followed | PASS |  |
| server-wait-polled | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1033; rolled_back=114 |
| server-wait-polled | converged:after-recovery | PASS |  |
| server-wait-polled | dlq:after-recovery | PASS | [] |
| server-wait-polled | converged:after-live-writes | PASS |  |
| server-wait-polled | dlq:after-live-writes | PASS | [] |
| server-wait-polled | converged:after-second-restart | PASS |  |
| server-wait-polled | dlq:after-second-restart | PASS | [] |
| server-wait-polled | automatic:no-manual-repair-event | PASS |  |
| server-different-no-database | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-different-no-database | converged:baseline | PASS |  |
| server-different-no-database | dlq:baseline | PASS | [] |
| server-different-no-database | server:nothing-is-replaced-by-a-different-server | PASS |  [] |
| server-different-no-database | server:goes-on-with-the-right-connection | PASS |  |
| server-different-no-database | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-different-no-database | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=478; rolled_back=53 |
| server-different-no-database | converged:after-recovery | PASS |  |
| server-different-no-database | dlq:after-recovery | PASS | [] |
| server-different-no-database | converged:after-live-writes | PASS |  |
| server-different-no-database | dlq:after-live-writes | PASS | [] |
| server-different-no-database | converged:after-second-restart | PASS |  |
| server-different-no-database | dlq:after-second-restart | PASS | [] |
| server-different-no-database | automatic:no-manual-repair-event | PASS |  |
| server-emptied | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-emptied | converged:baseline | PASS |  |
| server-emptied | dlq:baseline | PASS | [] |
| server-emptied | server:an-empty-database-retires-nothing | PASS |  [["300","19903","8199"]] [] |
| server-emptied | server:an-empty-database-is-told | PASS | the source, server 264bda9b-0342-11f2-a117-f2ea95b2413f, has no tables in this database: it is empty or missing there. What is here was read from server 264bda9b-0342-11f2-a117-f2ea95b2413f. Nothing is read from it since 2026-12-29 04:41:51 UTC, and nothing here is replaced: queries are answered from the rows this mirror has. If the connection leads to the wrong server, correct it, and replication goes on by itself. It also goes on once the tables are there. To take over the empty database, reset this one. |
| server-emptied | server:goes-on-with-the-tables | PASS |  |
| server-emptied | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-emptied | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=668; rolled_back=74 |
| server-emptied | converged:after-recovery | PASS |  |
| server-emptied | dlq:after-recovery | PASS | [] |
| server-emptied | converged:after-live-writes | PASS |  |
| server-emptied | dlq:after-live-writes | PASS | [] |
| server-emptied | converged:after-second-restart | PASS |  |
| server-emptied | dlq:after-second-restart | PASS | [] |
| server-emptied | automatic:no-manual-repair-event | PASS |  |
| server-fence-kept | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-fence-kept | converged:baseline | PASS |  |
| server-fence-kept | dlq:baseline | PASS | [] |
| server-fence-kept | server:a-fence-is-kept-until-the-server-is-known | PASS |  [] |
| server-fence-kept | server:and-nothing-is-copied-for-it | PASS |  |
| server-fence-kept | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-fence-kept | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1266; rolled_back=140 |
| server-fence-kept | converged:after-recovery | PASS |  |
| server-fence-kept | dlq:after-recovery | PASS | [] |
| server-fence-kept | converged:after-live-writes | PASS |  |
| server-fence-kept | dlq:after-live-writes | PASS | [] |
| server-fence-kept | converged:after-second-restart | PASS |  |
| server-fence-kept | dlq:after-second-restart | PASS | [] |
| server-fence-kept | automatic:no-manual-repair-event | PASS |  |
| server-purged-while-opening | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-purged-while-opening | converged:baseline | PASS |  |
| server-purged-while-opening | dlq:baseline | PASS | [] |
| server-purged-while-opening | server:a-purge-while-the-log-opens-is-a-purge | PASS |   |
| server-purged-while-opening | server:and-replication-goes-on | PASS |  |
| server-purged-while-opening | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-purged-while-opening | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=320; rolled_back=35 |
| server-purged-while-opening | converged:after-recovery | PASS |  |
| server-purged-while-opening | dlq:after-recovery | PASS | [] |
| server-purged-while-opening | converged:after-live-writes | PASS |  |
| server-purged-while-opening | dlq:after-live-writes | PASS | [] |
| server-purged-while-opening | converged:after-second-restart | PASS |  |
| server-purged-while-opening | dlq:after-second-restart | PASS | [] |
| server-purged-while-opening | automatic:no-manual-repair-event | PASS |  |
| server-without-a-log | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-without-a-log | converged:baseline | PASS |  |
| server-without-a-log | dlq:baseline | PASS | [] |
| server-without-a-log | server:a-polled-source-needs-no-log | PASS |  |
| server-without-a-log | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-without-a-log | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=346; rolled_back=38 |
| server-without-a-log | converged:after-recovery | PASS |  |
| server-without-a-log | dlq:after-recovery | PASS | [] |
| server-without-a-log | converged:after-live-writes | PASS |  |
| server-without-a-log | dlq:after-live-writes | PASS | [] |
| server-without-a-log | converged:after-second-restart | PASS |  |
| server-without-a-log | dlq:after-second-restart | PASS | [] |
| server-without-a-log | automatic:no-manual-repair-event | PASS |  |
| server-parted-by-a-proxy | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-parted-by-a-proxy | converged:baseline | PASS |  |
| server-parted-by-a-proxy | dlq:baseline | PASS | [] |
| server-parted-by-a-proxy | server:nothing-is-applied-from-a-server-that-was-not-asked | PASS |   |
| server-parted-by-a-proxy | server:goes-on-once-one-server-does-both | PASS |  |
| server-parted-by-a-proxy | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-parted-by-a-proxy | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=511; rolled_back=56 |
| server-parted-by-a-proxy | converged:after-recovery | PASS |  |
| server-parted-by-a-proxy | dlq:after-recovery | PASS | [] |
| server-parted-by-a-proxy | converged:after-live-writes | PASS |  |
| server-parted-by-a-proxy | dlq:after-live-writes | PASS | [] |
| server-parted-by-a-proxy | converged:after-second-restart | PASS |  |
| server-parted-by-a-proxy | dlq:after-second-restart | PASS | [] |
| server-parted-by-a-proxy | automatic:no-manual-repair-event | PASS |  |
| server-nameless-own-file | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-nameless-own-file | converged:baseline | PASS |  |
| server-nameless-own-file | dlq:baseline | PASS | [] |
| server-nameless-own-file | server:nameless-writes-cost-one-copy | PASS | pintail cdc.resnapshot db=db_c931f9ff8b8bab8d3357b83436faf80c rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate anonymous transaction when AUTO_POSITION = 1, at file ./mysql-bin.000005, position 198.; the first event 'mysql-bin.000003' at 5475654, the last event read from './mysql-bin.000005' at 277, the last byte read from './mysql-bin.000005' at 277.' |
| server-nameless-own-file | server:nameless-writes-are-not-lost | PASS |  |
| server-nameless-own-file | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-nameless-own-file | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=303; rolled_back=33 |
| server-nameless-own-file | converged:after-recovery | PASS |  |
| server-nameless-own-file | dlq:after-recovery | PASS | [] |
| server-nameless-own-file | converged:after-live-writes | PASS |  |
| server-nameless-own-file | dlq:after-live-writes | PASS | [] |
| server-nameless-own-file | converged:after-second-restart | PASS |  |
| server-nameless-own-file | dlq:after-second-restart | PASS | [] |
| server-nameless-own-file | automatic:no-manual-repair-event | PASS |  |
| server-mode-on-permissive | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-mode-on-permissive | converged:baseline | PASS |  |
| server-mode-on-permissive | dlq:baseline | PASS | [] |
| server-mode-on-permissive | server:another-mode-costs-one-copy | PASS | [["pintail cdc.resnapshot db=db_3e8c5841abcc4cb3beea278823369f97 rebuilding after unavailable source position: CDC position requires resnapshot: server 6a003701-0342-11f2-bb9f-129b8c3a2e3b did not have gtid_mode = ON for a while, and what it wrote without a GTID can be missing here: everything is copied once from server 6a003701-0342-11f2-bb9f-129b8c3a2e3b, which answers now"],["pintail cdc.resnapshot db=db_3e8c5841abcc4cb3beea278823369f97 rebuilding after unavailable source position: CDC position requires resnapshot: server 6a003701-0342-11f2-bb9f-129b8c3a2e3b did not have gtid_mode = ON for a while, and what it wrote without a GTID can be missing here: everything is copied once from server 6a003701-0342-11f2-bb9f-129b8c3a2e3b, which answers now"]] |
| server-mode-on-permissive | server:it-waits-for-the-mode | PASS |  |
| server-mode-on-permissive | server:the-wait-ends-by-itself | PASS |  |
| server-mode-on-permissive | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-mode-on-permissive | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1335; rolled_back=148 |
| server-mode-on-permissive | converged:after-recovery | PASS |  |
| server-mode-on-permissive | dlq:after-recovery | PASS | [] |
| server-mode-on-permissive | converged:after-live-writes | PASS |  |
| server-mode-on-permissive | dlq:after-live-writes | PASS | [] |
| server-mode-on-permissive | converged:after-second-restart | PASS |  |
| server-mode-on-permissive | dlq:after-second-restart | PASS | [] |
| server-mode-on-permissive | automatic:no-manual-repair-event | PASS |  |
| server-mode-off-permissive | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-mode-off-permissive | converged:baseline | PASS |  |
| server-mode-off-permissive | dlq:baseline | PASS | [] |
| server-mode-off-permissive | server:another-mode-costs-one-copy | PASS | [["pintail cdc.resnapshot db=db_2bfa9baad86eed4bd62c7171978f5b4b rebuilding after unavailable source position: CDC position requires resnapshot: server 842e8053-0342-11f2-9868-1267644ca083 did not have gtid_mode = ON for a while, and what it wrote without a GTID can be missing here: everything is copied once from server 842e8053-0342-11f2-9868-1267644ca083, which answers now"],["pintail cdc.resnapshot db=db_2bfa9baad86eed4bd62c7171978f5b4b rebuilding after unavailable source position: CDC position requires resnapshot: server 842e8053-0342-11f2-9868-1267644ca083 did not have gtid_mode = ON for a while, and what it wrote without a GTID can be missing here: everything is copied once from server 842e8053-0342-11f2-9868-1267644ca083, which answers now"]] |
| server-mode-off-permissive | server:it-waits-for-the-mode | PASS |  |
| server-mode-off-permissive | server:the-wait-ends-by-itself | PASS |  |
| server-mode-off-permissive | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-mode-off-permissive | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1404; rolled_back=156 |
| server-mode-off-permissive | converged:after-recovery | PASS |  |
| server-mode-off-permissive | dlq:after-recovery | PASS | [] |
| server-mode-off-permissive | converged:after-live-writes | PASS |  |
| server-mode-off-permissive | dlq:after-live-writes | PASS | [] |
| server-mode-off-permissive | converged:after-second-restart | PASS |  |
| server-mode-off-permissive | dlq:after-second-restart | PASS | [] |
| server-mode-off-permissive | automatic:no-manual-repair-event | PASS |  |
| server-mode-off | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-mode-off | converged:baseline | PASS |  |
| server-mode-off | dlq:baseline | PASS | [] |
| server-mode-off | server:another-mode-costs-one-copy | PASS | [["pintail cdc.resnapshot db=db_4a591dae3c227542d718f539a55bf509 rebuilding after unavailable source position: CDC position requires resnapshot: server 9fdd9477-0342-11f2-9baf-225b0fe00fb5 did not have gtid_mode = ON for a while, and what it wrote without a GTID can be missing here: everything is copied once from server 9fdd9477-0342-11f2-9baf-225b0fe00fb5, which answers now"],["pintail cdc.resnapshot db=db_4a591dae3c227542d718f539a55bf509 rebuilding after unavailable source position: CDC position requires resnapshot: server 9fdd9477-0342-11f2-9baf-225b0fe00fb5 did not have gtid_mode = ON for a while, and what it wrote without a GTID can be missing here: everything is copied once from server 9fdd9477-0342-11f2-9baf-225b0fe00fb5, which answers now"]] |
| server-mode-off | server:it-waits-for-the-mode | PASS |  |
| server-mode-off | server:the-wait-ends-by-itself | PASS |  |
| server-mode-off | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-mode-off | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1336; rolled_back=148 |
| server-mode-off | converged:after-recovery | PASS |  |
| server-mode-off | dlq:after-recovery | PASS | [] |
| server-mode-off | converged:after-live-writes | PASS |  |
| server-mode-off | dlq:after-live-writes | PASS | [] |
| server-mode-off | converged:after-second-restart | PASS |  |
| server-mode-off | dlq:after-second-restart | PASS | [] |
| server-mode-off | automatic:no-manual-repair-event | PASS |  |
| server-mode-added-meanwhile | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-mode-added-meanwhile | converged:baseline | PASS |  |
| server-mode-added-meanwhile | dlq:baseline | PASS | [] |
| server-mode-added-meanwhile | server:an-added-database-waits | PASS |  |
| server-mode-added-meanwhile | server:an-added-database-is-copied-once-more | PASS | pintail cdc.resnapshot db=db_121109bd56df5db825e94df3e8f24b51 rebuilding after unavailable source position: CDC position requires resnapshot: server ba95065e-0342-11f2-9d4c-567cf937ac76 did not have gtid_mode = ON for a while, and what it wrote without a GTID can be missing here: everything is copied once from server ba95065e-0342-11f2-9d4c-567cf937ac76, which answers now |
| server-mode-added-meanwhile | server:an-added-database-goes-on | PASS |  |
| server-mode-added-meanwhile | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-mode-added-meanwhile | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=683; rolled_back=75 |
| server-mode-added-meanwhile | converged:after-recovery | PASS |  |
| server-mode-added-meanwhile | dlq:after-recovery | PASS | [] |
| server-mode-added-meanwhile | converged:after-live-writes | PASS |  |
| server-mode-added-meanwhile | dlq:after-live-writes | PASS | [] |
| server-mode-added-meanwhile | converged:after-second-restart | PASS |  |
| server-mode-added-meanwhile | dlq:after-second-restart | PASS | [] |
| server-mode-added-meanwhile | automatic:no-manual-repair-event | PASS |  |
| server-mode-then-failover | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-mode-then-failover | converged:baseline | PASS |  |
| server-mode-then-failover | dlq:baseline | PASS | [] |
| server-mode-then-failover | server:a-switch-after-another-mode-copies | PASS | pintail cdc.resnapshot db=db_f5b7617b69f2879486a6ce5b04554df3 rebuilding after unavailable source position: CDC position requires resnapshot: server c8cd2b93-0342-11f2-8069-beecdcc027ef did not have gtid_mode = ON for a while, and what it wrote without a GTID can be missing here: everything is copied once from server c8cbb8f6-0342-11f2-a994-eacb8fe9bc8b, which answers now |
| server-mode-then-failover | server:a-switch-after-another-mode-loses-nothing | PASS |  |
| server-mode-then-failover | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-mode-then-failover | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=404; rolled_back=44 |
| server-mode-then-failover | converged:after-recovery | PASS |  |
| server-mode-then-failover | dlq:after-recovery | PASS | [] |
| server-mode-then-failover | converged:after-live-writes | PASS |  |
| server-mode-then-failover | dlq:after-live-writes | PASS | [] |
| server-mode-then-failover | converged:after-second-restart | PASS |  |
| server-mode-then-failover | dlq:after-second-restart | PASS | [] |
| server-mode-then-failover | automatic:no-manual-repair-event | PASS |  |
| server-mode-back-then-cut | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-mode-back-then-cut | converged:baseline | PASS |  |
| server-mode-back-then-cut | dlq:baseline | PASS | [] |
| server-mode-back-then-cut | server:a-stream-that-fails-costs-no-second-copy | PASS | pintail cdc.resnapshot db=db_10cb1ef54c40576ec7dbfcce0c1a3264 rebuilding after unavailable source position: CDC position requires resnapshot: server d14610ab-0342-11f2-b29c-ce61abc02ef1 did not have gtid_mode = ON for a while, and what it wrote without a GTID can be missing here: everything is copied once from server d14610ab-0342-11f2-b29c-ce61abc02ef1, which answers now |
| server-mode-back-then-cut | server:the-wait-ends-by-itself | PASS |  |
| server-mode-back-then-cut | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-mode-back-then-cut | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=506; rolled_back=56 |
| server-mode-back-then-cut | converged:after-recovery | PASS |  |
| server-mode-back-then-cut | dlq:after-recovery | PASS | [] |
| server-mode-back-then-cut | converged:after-live-writes | PASS |  |
| server-mode-back-then-cut | dlq:after-live-writes | PASS | [] |
| server-mode-back-then-cut | converged:after-second-restart | PASS |  |
| server-mode-back-then-cut | dlq:after-second-restart | PASS | [] |
| server-mode-back-then-cut | automatic:no-manual-repair-event | PASS |  |
| server-mode-back-and-down | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-mode-back-and-down | converged:baseline | PASS |  |
| server-mode-back-and-down | dlq:baseline | PASS | [] |
| server-mode-back-and-down | server:a-stream-that-fails-costs-no-second-copy | PASS | pintail cdc.resnapshot db=db_1c80fe7398bec679f26c319e4bd668ad rebuilding after unavailable source position: CDC position requires resnapshot: server dc5c11a4-0342-11f2-b892-0a63ef350772 did not have gtid_mode = ON for a while, and what it wrote without a GTID can be missing here: everything is copied once from server dc5c11a4-0342-11f2-b892-0a63ef350772, which answers now |
| server-mode-back-and-down | server:the-wait-ends-by-itself | PASS |  |
| server-mode-back-and-down | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-mode-back-and-down | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=573; rolled_back=63 |
| server-mode-back-and-down | converged:after-recovery | PASS |  |
| server-mode-back-and-down | dlq:after-recovery | PASS | [] |
| server-mode-back-and-down | converged:after-live-writes | PASS |  |
| server-mode-back-and-down | dlq:after-live-writes | PASS | [] |
| server-mode-back-and-down | converged:after-second-restart | PASS |  |
| server-mode-back-and-down | dlq:after-second-restart | PASS | [] |
| server-mode-back-and-down | automatic:no-manual-repair-event | PASS |  |
| server-mode-in-turn | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-mode-in-turn | converged:baseline | PASS |  |
| server-mode-in-turn | dlq:baseline | PASS | [] |
| server-mode-in-turn | server:servers-in-turn-lose-nothing | PASS |  |
| server-mode-in-turn | server:a-mode-on-its-way-beside-another-costs-one-copy-for-each-change | PASS |  |
| server-mode-in-turn | server:and-one-when-it-is-back | PASS | 1 copies |
| server-mode-in-turn | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.4s after the last write |
| server-mode-in-turn | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=4659; rolled_back=517 |
| server-mode-in-turn | converged:after-recovery | PASS |  |
| server-mode-in-turn | dlq:after-recovery | PASS | [] |
| server-mode-in-turn | converged:after-live-writes | PASS |  |
| server-mode-in-turn | dlq:after-live-writes | PASS | [] |
| server-mode-in-turn | converged:after-second-restart | PASS |  |
| server-mode-in-turn | dlq:after-second-restart | PASS | [] |
| server-mode-in-turn | automatic:no-manual-repair-event | PASS |  |
| server-at-rest-followed | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-at-rest-followed | converged:baseline | PASS |  |
| server-at-rest-followed | dlq:baseline | PASS | [] |
| server-at-rest-followed | server:a-source-at-rest-costs-nothing | PASS |  |
| server-at-rest-followed | server:a-source-at-rest-is-exact | PASS |  |
| server-at-rest-followed | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-at-rest-followed | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=333; rolled_back=37 |
| server-at-rest-followed | converged:after-recovery | PASS |  |
| server-at-rest-followed | dlq:after-recovery | PASS | [] |
| server-at-rest-followed | converged:after-live-writes | PASS |  |
| server-at-rest-followed | dlq:after-live-writes | PASS | [] |
| server-at-rest-followed | converged:after-second-restart | PASS |  |
| server-at-rest-followed | dlq:after-second-restart | PASS | [] |
| server-at-rest-followed | automatic:no-manual-repair-event | PASS |  |
| server-purged-between-cycles | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-purged-between-cycles | converged:baseline | PASS |  |
| server-purged-between-cycles | dlq:baseline | PASS | [] |
| server-purged-between-cycles | server:a-purge-between-cycles-costs-what-it-must | PASS | 0 copies in 3 rounds:  |
| server-purged-between-cycles | server:a-purge-between-cycles-is-exact | PASS |  |
| server-purged-between-cycles | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-purged-between-cycles | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=312; rolled_back=34 |
| server-purged-between-cycles | converged:after-recovery | PASS |  |
| server-purged-between-cycles | dlq:after-recovery | PASS | [] |
| server-purged-between-cycles | converged:after-live-writes | PASS |  |
| server-purged-between-cycles | dlq:after-live-writes | PASS | [] |
| server-purged-between-cycles | converged:after-second-restart | PASS |  |
| server-purged-between-cycles | dlq:after-second-restart | PASS | [] |
| server-purged-between-cycles | automatic:no-manual-repair-event | PASS |  |
| server-purged-between-cycles-written | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-purged-between-cycles-written | converged:baseline | PASS |  |
| server-purged-between-cycles-written | dlq:baseline | PASS | [] |
| server-purged-between-cycles-written | server:a-purge-between-cycles-costs-what-it-must | PASS | 0 copies in 3 rounds:  |
| server-purged-between-cycles-written | server:a-purge-between-cycles-is-exact | PASS |  |
| server-purged-between-cycles-written | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-purged-between-cycles-written | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=381; rolled_back=42 |
| server-purged-between-cycles-written | converged:after-recovery | PASS |  |
| server-purged-between-cycles-written | dlq:after-recovery | PASS | [] |
| server-purged-between-cycles-written | converged:after-live-writes | PASS |  |
| server-purged-between-cycles-written | dlq:after-live-writes | PASS | [] |
| server-purged-between-cycles-written | converged:after-second-restart | PASS |  |
| server-purged-between-cycles-written | dlq:after-second-restart | PASS | [] |
| server-purged-between-cycles-written | automatic:no-manual-repair-event | PASS |  |
| server-purged-between-cycles-unread | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-purged-between-cycles-unread | converged:baseline | PASS |  |
| server-purged-between-cycles-unread | dlq:baseline | PASS | [] |
| server-purged-between-cycles-unread | server:a-purge-between-cycles-costs-what-it-must | PASS | 3 copies in 3 rounds: pintail cdc.resnapshot db=db_ab0e022ed57148b2cf312042e22530b6 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '5817887f-0343-11f2-9d82-12465b91c402:1-24', and the missing transactions are '5817887f-0343-11f2-9d82-12465b91c402:25-30'', pintail cdc.resnapshot db=db_ab0e022ed57148b2cf312042e22530b6 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '5817887f-0343-11f2-9d82-12465b91c402:1-31', and the missing transactions are '5817887f-0343-11f2-9d82-12465b91c402:32-37'', pintail cdc.resnapshot db=db_ab0e022ed57148b2cf312042e22530b6 rebuilding after unavailable source position: CDC position requires resnapshot: Server error: `ERROR 1236 (HY000): Cannot replicate because the source purged required binary logs. Replicate the missing transactions from elsewhere, or provision a new replica from backup. Consider increasing the source's binary log expiration period. The GTID set sent by the replica is '5817887f-0343-11f2-9d82-12465b91c402:1-38', and the missing transactions are '5817887f-0343-11f2-9d82-12465b91c402:39-44'' |
| server-purged-between-cycles-unread | server:a-purge-between-cycles-is-exact | PASS |  |
| server-purged-between-cycles-unread | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-purged-between-cycles-unread | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=417; rolled_back=46 |
| server-purged-between-cycles-unread | converged:after-recovery | PASS |  |
| server-purged-between-cycles-unread | dlq:after-recovery | PASS | [] |
| server-purged-between-cycles-unread | converged:after-live-writes | PASS |  |
| server-purged-between-cycles-unread | dlq:after-live-writes | PASS | [] |
| server-purged-between-cycles-unread | converged:after-second-restart | PASS |  |
| server-purged-between-cycles-unread | dlq:after-second-restart | PASS | [] |
| server-purged-between-cycles-unread | automatic:no-manual-repair-event | PASS |  |
| server-tables-back-after-another | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-tables-back-after-another | converged:baseline | PASS |  |
| server-tables-back-after-another | dlq:baseline | PASS | [] |
| server-tables-back-after-another | server:nothing-is-retired-before-it-is-confirmed | PASS |  |
| server-tables-back-after-another | server:a-table-that-is-back-is-followed | PASS | copied by the forced snapshot; [] |
| server-tables-back-after-another | server:not-caught-up-without-it | PASS |  |
| server-tables-back-after-another | server:a-dropped-table-stays-out | PASS | {"state":"excluded","retired":1,"whole":1} |
| server-tables-back-after-another | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-tables-back-after-another | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=841; rolled_back=93 |
| server-tables-back-after-another | converged:after-recovery | PASS |  |
| server-tables-back-after-another | dlq:after-recovery | PASS | [] |
| server-tables-back-after-another | converged:after-live-writes | PASS |  |
| server-tables-back-after-another | dlq:after-live-writes | PASS | [] |
| server-tables-back-after-another | converged:after-second-restart | PASS |  |
| server-tables-back-after-another | dlq:after-second-restart | PASS | [] |
| server-tables-back-after-another | automatic:no-manual-repair-event | PASS |  |
| server-tables-back-after-purges | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-tables-back-after-purges | converged:baseline | PASS |  |
| server-tables-back-after-purges | dlq:baseline | PASS | [] |
| server-tables-back-after-purges | server:retired-as-meant | PASS | by a copy |
| server-tables-back-after-purges | interrupts at supervisor.after_table_back | PASS | failpoint supervisor.after_table_back hit 1: aborting |
| server-tables-back-after-purges | durable-before-restart:fault-supervisor.after_table_back | PASS | {"checkpoints":[{"db_id":"db_4e6e10fe2cc4818dd353784cff101d90","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-105230,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000001","binlog_pos":54203563,"poll_cursors_json":null,"updated_at":"2026-12-29T04:51:05.835036595+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| server-tables-back-after-purges | churn:during-crash:supervisor.after_table_back | PASS | commits=306→308 |
| server-tables-back-after-purges | server:a-table-that-is-back-is-followed | PASS | b_doomed {"state":"needs_resync","retired":0,"whole":0}, k_notes {"state":"needs_resync","retired":0,"whole":0}; [] |
| server-tables-back-after-purges | server:not-caught-up-without-it | PASS |  |
| server-tables-back-after-purges | server:a-dropped-table-stays-out | PASS | {"state":"excluded","retired":1,"whole":1} |
| server-tables-back-after-purges | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-tables-back-after-purges | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=420; rolled_back=46 |
| server-tables-back-after-purges | converged:after-recovery | PASS |  |
| server-tables-back-after-purges | dlq:after-recovery | PASS | [] |
| server-tables-back-after-purges | converged:after-live-writes | PASS |  |
| server-tables-back-after-purges | dlq:after-live-writes | PASS | [] |
| server-tables-back-after-purges | converged:after-second-restart | PASS |  |
| server-tables-back-after-purges | dlq:after-second-restart | PASS | [] |
| server-tables-back-after-purges | automatic:no-manual-repair-event | PASS |  |
| server-tables-back-after-a-drop | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-tables-back-after-a-drop | converged:baseline | PASS |  |
| server-tables-back-after-a-drop | dlq:baseline | PASS | [] |
| server-tables-back-after-a-drop | server:retired-as-meant | PASS | by its DROP |
| server-tables-back-after-a-drop | interrupts at supervisor.after_table_back | PASS | failpoint supervisor.after_table_back hit 1: aborting |
| server-tables-back-after-a-drop | durable-before-restart:fault-supervisor.after_table_back | PASS | {"checkpoints":[{"db_id":"db_34a9c04ecbbe58f7b1334894c8bbc1f8","kind":"gtid","gtid_set":"916804af-033c-11f2-b054-3eebc269bcc1:1-105664,e1d2c3b4-a5f6-4789-8abc-0000000009a1:1-3","binlog_file":"mysql-bin.000001","binlog_pos":54711628,"poll_cursors_json":null,"updated_at":"2026-12-29T04:51:20.147918991+00:00"}],"tables":[{"name":"accounts","state":"streaming"},{"name":"audit","state":"streaming"},{"name":"ledger","state":"streaming"}]} |
| server-tables-back-after-a-drop | churn:during-crash:supervisor.after_table_back | PASS | commits=315→318 |
| server-tables-back-after-a-drop | server:a-table-that-is-back-is-followed | PASS | b_doomed {"state":"needs_resync","retired":0,"whole":0}, k_notes {"state":"needs_resync","retired":0,"whole":0}; [] |
| server-tables-back-after-a-drop | server:not-caught-up-without-it | PASS |  |
| server-tables-back-after-a-drop | server:a-dropped-table-stays-out | PASS | {"state":"excluded","retired":1,"whole":1} |
| server-tables-back-after-a-drop | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.1s after the last write |
| server-tables-back-after-a-drop | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=429; rolled_back=47 |
| server-tables-back-after-a-drop | converged:after-recovery | PASS |  |
| server-tables-back-after-a-drop | dlq:after-recovery | PASS | [] |
| server-tables-back-after-a-drop | converged:after-live-writes | PASS |  |
| server-tables-back-after-a-drop | dlq:after-live-writes | PASS | [] |
| server-tables-back-after-a-drop | converged:after-second-restart | PASS |  |
| server-tables-back-after-a-drop | dlq:after-second-restart | PASS | [] |
| server-tables-back-after-a-drop | automatic:no-manual-repair-event | PASS |  |
| server-other-by-file | contract | PASS | crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so |
| server-other-by-file | converged:baseline | PASS |  |
| server-other-by-file | dlq:baseline | PASS | [] |
| server-other-by-file | server:the-same-log-copies-nothing | PASS |  |
| server-other-by-file | server:the-position-exists-there | PASS | {"file":"mysql-bin.000003","offset":13478487} and {"file":"mysql-bin.000003","offset":13478487} |
| server-other-by-file | server:a-different-server-is-called-that | PASS | this is a different server. What is here was read from server 82f9bb6e-0343-11f2-9be7-8608a0a1eda0, and server 85c02be1-0343-11f2-9ba8-12707fe718a7 answers now: the place this mirror has reached in the log of the one says nothing in the other's. Nothing is read from it since 2026-12-29 04:51:42 UTC, and nothing here is replaced: queries are answered from the rows this mirror has. If the connection leads to the wrong server, correct it, and replication goes on by itself. If it is the right one, confirm that with a forced snapshot that names 85c02be1-0343-11f2-9ba8-12707fe718a7 as the server, which replaces every table here with what it has. |
| server-other-by-file | server:nothing-is-replaced-by-a-different-server | PASS |  |
| server-other-by-file | server:the-other-server-is-followed | PASS |  |
| server-other-by-file | copy:exact-and-never-healthy-while-wrong | PASS | 0 transactions, 0 samples; exact and healthy 0.2s after the last write |
| server-other-by-file | churn:commits-and-rollbacks-through-injection | PASS | seed=953; committed=1249; rolled_back=138 |
| server-other-by-file | converged:after-recovery | PASS |  |
| server-other-by-file | dlq:after-recovery | PASS | [] |
| server-other-by-file | converged:after-live-writes | PASS |  |
| server-other-by-file | dlq:after-live-writes | PASS | [] |
| server-other-by-file | converged:after-second-restart | PASS |  |
| server-other-by-file | dlq:after-second-restart | PASS | [] |
| server-other-by-file | automatic:no-manual-repair-event | PASS |  |

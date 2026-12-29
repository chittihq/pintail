export interface Session {
  subject: string
  role: string
  database_id: string | null
  workspace_id: string | null
  scopes: string[]
  /// May change node-wide settings; a workspace admin is not always one.
  node_admin?: boolean
}

export interface Workspace {
  id: string
  name: string
  slug: string
  role: string
}

export interface WorkspaceMember {
  user_id: string
  email: string
  role: string
}

export interface Invite {
  id: string
  email: string
  role: string
  created_at: string
  expires_at: string
  accepted_at: string | null
  revoked_at: string | null
}

export interface CreatedInvite extends Invite {
  token: string
}

export interface InviteStatus {
  valid: boolean
  email: string | null
  role: string | null
  workspace_name: string | null
  reason: 'not_found' | 'revoked' | 'accepted' | 'expired' | null
}

export interface GoogleOAuthSettings {
  enabled: boolean
  client_id: string
  public_url: string
  configured: boolean
}

export interface AuditEvent {
  id: string
  actor_type: string
  actor_label: string
  action: string
  target_type: string | null
  target_id: string | null
  detail_json: string | null
  created_at: string
  client_ip: string | null
}

export interface DatabaseRecord {
  id: string
  name: string
  mode: 'auto' | 'cdc' | 'polling' | 'paused'
  effective_mode: 'cdc' | 'polling' | 'paused' | null
  state: string
  include_tables: string[]
  exclude_tables: string[]
  poll_interval_seconds: number
  reconcile_interval_seconds: number
  created_at: string
  updated_at: string
  replication?: ReplicationStatus
}

/// How far replication has got. A database streams on around a quarantined
/// table, so its state alone does not say that every table is current.
export interface ReplicationStatus {
  caught_up: boolean
  watermark: 'reached' | 'behind' | 'unknown'
  incomplete_tables: number
  quarantined_tables: number
  awaiting_copy_tables: number
  copying_tables: number
  missing_tables: number
  paused_tables: number
  paused_stale_tables: number
  pending_repair_tables: number
  unverified_tables: number
  outage_seconds?: number
  checkpoint_age_seconds?: number
  replication_lag_seconds?: number
  backlog_transactions?: number
  last_cycle_seconds?: number
  /// Nothing is read at the moment: the source is another server or lacks
  /// transactions that are applied here. The message says since when, and what
  /// ends it.
  waiting_for_source?: {
    since: string
    missing_transactions: number
    /// What the server that answers calls itself.
    server: string
    /// The server the rows here came from, as far as is known.
    read_from?: string
    /// It does not go on by itself: an operator corrects the connection, or
    /// says with a forced snapshot that this is the right server.
    needs_confirmation: boolean
    /// What a forced snapshot names as its `server` to confirm this one.
    /// Absent where only a reset takes the database over.
    confirm?: string
    /// Another server answers there too, and the database goes on with that
    /// one.
    aside: boolean
    /// It is aside for what its log told a stream, and not as a polled server
    /// that is not known.
    log_in_question: boolean
    /// What to call the server by to say that it has the same data, which
    /// copies nothing. Asked of a polled database alone.
    same_data?: string
    message: string
  }
  /// Any host with this port and server_id is taken for the source, as an
  /// operator chose for a server without a UUID.
  any_host?: string
}

/// Where a source table stands against the catalog: `missing` is an
/// included table the catalog has no row for, which nothing mirrors.
export type UpstreamStatus = 'mirrored' | 'missing' | 'not-included' | 'dropped-upstream'

export interface UpstreamTable {
  name: string
  status: UpstreamStatus
  estimated_rows: number | null
  rows_are_exact: boolean
  catalog_state: string | null
  excluded: boolean
}

export interface UpstreamTablesResponse {
  database_id: string
  include_all: boolean
  probed_at: string
  counts: { mirrored: number; missing: number; not_included: number; dropped_upstream: number }
  tables: UpstreamTable[]
}

export interface AddUpstreamTablesResponse {
  added_to_include: string[]
  removed_from_exclude: string[]
  run_id: string | null
  state: 'snapshotting' | 'queued'
}

export interface DatabaseStatus {
  database: DatabaseRecord
  tables: number
  rows: number
}

export interface ProbeColumn {
  id: number
  name: string
  mysql_data_type: string
  mysql_column_type: string
  pintail_type: string | Record<string, number>
  nullable: boolean
}

export interface ProbeTable {
  name: string
  engine: string | null
  estimated_rows: number | null
  columns: ProbeColumn[]
  key: {
    mode: 'primary' | 'unique' | 'append_row_id'
    index_name: string | null
    columns: string[]
  }
  unique_keys: string[][]
  requires_reconciliation: boolean
  warnings: string[]
}

export interface ProbeReport {
  database: string
  server: {
    version: string
    version_comment: string
    flavor: 'mysql' | 'maria_db'
  }
  capabilities: {
    log_bin: boolean
    row_binlog: boolean
    full_row_image: boolean
    full_row_metadata: boolean
    replication_grants: boolean
    global_read_lock: boolean
    gtid_available: boolean
    recommended_mode: 'cdc' | 'polling'
    reasons: string[]
  }
  tables: ProbeTable[]
  warnings: string[]
}

export interface TableSummary {
  name: string
  state: string
  rows: number
  schema_version: number
  last_error: string | null
  /** A source foreign key cascades into this table. MySQL performs cascades
   *  inside InnoDB without writing row events, so they are invisible to CDC
   *  and repaired by scheduled reconciliation instead of arriving in seconds. */
  cascade_reconciled: boolean
  /** When reconciliation last finished for this table (RFC 3339), if ever. */
  last_reconcile_at?: string | null
  /** Physical source identity. append_row_id cannot target UPDATE/DELETE. */
  key_mode: 'primary' | 'unique' | 'append_row_id' | null
  mutation_guarantee: 'row_level_cdc' | 'reconciled_polling' | 'generation_replacement' | 'insert_only' | 'quarantined'
  remediation: 'resnapshot' | 'resnapshot_after_update_or_delete' | null
  /** An operator holds the table still: its changes are skipped, not kept,
   *  until it is resumed; a resume after skipped changes recopies it. */
  paused: boolean
  /** Live copy progress, present only while this table is being copied.
   *  elapsed_seconds rather than a timestamp, so the client reconstructs the
   *  start time from its own clock instead of trusting clock agreement. */
  progress: { rows: number; eta_seconds: number | null; elapsed_seconds: number } | null
}

export interface SnapshotStatus {
  database_id: string
  state: string
  effective_mode: string | null
  /// What holds the database's one job slot right now, if anything.
  job?: { claim: string, seconds: number } | null
  replication?: ReplicationStatus
  tables: Array<{
    name: string
    state: string
    rows: number
    completed_chunks: number
    total_chunks: number
    last_error: string | null
    /// Present when rows change capture applied under an earlier binary may
    /// hold values decoded wrong, or its copy may lack rows; a resync of the
    /// table clears it.
    resync_advised?: {
      reason: string
      columns: Array<{ name: string, defect: 'negative_mediumint' | 'binary_trailing_zeros' | 'not_null_read_as_null' | 'copied_in_server_zone' | 'copied_in_server_charset' | 'rows_passed_over' }>
    }
  }>
}

export interface QueryResponse {
  fields: Array<{
    name: string
    data_type: string | Record<string, number> | null
    nullable: boolean
  }>
  rows: unknown[][]
  stats: {
    duration_ms: number
    rows: number
    batches: number
    segments_read: number
    segments_pruned: number
    blocks_read: number
    blocks_pruned: number
    blocks_decoded: number
  }
  truncated: boolean
}

export interface ActivityRecord {
  id: string
  database_id: string
  table: string | null
  kind: string
  status: string
  rows: number
  bytes: number
  duration_ms: number | null
  error: string | null
  started_at: string
}

export interface DlqRecord {
  id: string
  database_id: string
  table: string | null
  event: unknown
  error: string
  created_at: string
}

export interface BackupConfig {
  configured: boolean
  bucket: string
  prefix: string
  endpoint: string | null
  region: string
  schedule_minutes: number
  enabled: boolean
  credentials_configured: boolean
  updated_at: string
}

export interface BackupRecord {
  id: string
  database_id: string
  kind: 'full' | 'incremental'
  parent_id: string | null
  object_prefix: string
  status: 'running' | 'completed' | 'error'
  bytes: number
  object_count: number
  error: string | null
  started_at: string
  completed_at: string | null
}

export interface ApiKeyRecord {
  id: string
  database_id: string
  name: string
  enabled: boolean
  scopes: string[]
  expires_at: string | null
  last_used_at: string | null
  created_at: string
  secret?: string
}

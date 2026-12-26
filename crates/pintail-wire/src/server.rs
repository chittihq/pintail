#[path = "diagnostics.rs"]
mod diagnostics;
#[cfg(test)]
#[path = "read_ahead_tests.rs"]
mod read_ahead_tests;
#[path = "session_expression.rs"]
mod session_expression;
#[path = "sql_prepare.rs"]
mod sql_prepare;

use std::{
    collections::BTreeMap,
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Timelike, Utc};
use pintail_meta::{ApiKeyRecord, MetaStore};
use pintail_protocol::{
    BinaryValue, CapabilityFlags, Column, ColumnFlags, ColumnType, Connection, DisconnectWatch,
    EncodedRows, ErrorKind, Handler, HandshakeResponse, IntWidth, OkPacket, PacketWriter,
    PreparedStatement, Response, ResultSet, RowChunk, RowStream, SCRAMBLE_SIZE, TextRow, Wait,
    WatchOutcome, decode_execute_parameters, encode_binary_datetime, encode_binary_int,
    encode_binary_time, encode_error, packet::put_length_encoded_bytes,
};
use pintail_sql::DEFAULT_TEXT_COLLATION;
use pintail_types::{DataType, Value};
use rand::RngCore as _;
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use tokio::net::{TcpListener, TcpStream};

use crate::engine::{AUTOCOMMIT_REQUIRED, TRANSACTION_CONTROL_UNSUPPORTED};
use crate::limits::{
    ActiveConnection, WireLimits, record_connection_limit, record_connection_refused,
    record_prepared_refused,
};
use crate::result_rows::{ResultRows, RowSource};
use crate::{
    DEFAULT_QUERY_MEMORY_LIMIT, QueryError, QueryField, QueryOutput, QueryStats, ReplicaEngine,
    SqlRejection,
};
use pintail_exec::{Cell, RegexError, SpatialError};

static NEXT_CONNECTION_ID: AtomicU32 = AtomicU32::new(1);

/// The process-wide RSA keypair `caching_sha2_password` full
/// authentication encrypts toward. Generated once; a failure disables the
/// RSA leg (cleartext-over-TLS still works) rather than the server.
static FULL_AUTH_RSA: std::sync::LazyLock<Option<(rsa::PrivateKey, Vec<u8>)>> =
    std::sync::LazyLock::new(|| {
        let private = rsa::PrivateKey::new(&mut getrandom::SysRng, 2048).ok()?;
        let pem = rsa::pkcs8::EncodePublicKey::to_public_key_pem(
            &private.to_public_key(),
            rsa::pkcs8::LineEnding::LF,
        )
        .ok()?;
        Some((private, pem.into_bytes()))
    });

/// The query each connection is currently executing, by connection id, so
/// `KILL QUERY <id>` from another connection can interrupt it. Entries are
/// registered for exactly the duration of one statement.
static RUNNING_QUERIES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<u32, pintail_exec::ExecutionCancellation>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Removes this connection's registry entry when the statement finishes.
struct RunningQueryGuard(u32);

impl RunningQueryGuard {
    fn register(connection_id: u32, cancellation: &pintail_exec::ExecutionCancellation) -> Self {
        if let Ok(mut running) = RUNNING_QUERIES.lock() {
            running.insert(connection_id, cancellation.clone());
        }
        Self(connection_id)
    }
}

impl Drop for RunningQueryGuard {
    fn drop(&mut self) {
        if let Ok(mut running) = RUNNING_QUERIES.lock() {
            running.remove(&self.0);
        }
    }
}

/// `KILL QUERY <id>`: cancels whatever statement the target connection is
/// running. Idempotent and racy by design, as in `MySQL`: a statement that
/// finished first simply isn't there to cancel.
fn kill_query(connection_id: u32) -> bool {
    RUNNING_QUERIES
        .lock()
        .ok()
        .and_then(|running| running.get(&connection_id).cloned())
        .is_some_and(|cancellation| {
            cancellation.cancel();
            true
        })
}

/// Default time an authenticated wire connection may remain idle.
pub const DEFAULT_WIRE_IDLE_TIMEOUT: Duration = Duration::from_mins(15);

/// How long a client has to finish the pre-authentication exchange.
///
/// Every await before authentication used to be unbounded, so a peer that
/// opened a socket and then vanished WITHOUT closing it parked its task
/// forever - blocked on a read that would never return. That is not a rare
/// shape: a stateful firewall or NAT dropping an idle flow leaves exactly
/// this half-open socket, as does a client host losing power. The idle
/// timeout does not cover it, because that only wraps the serving loop a
/// connection reaches after it authenticates.
///
/// Each stalled task pinned two descriptors (the socket and the disconnect
/// watch's dup), so they accumulated until the process ran out, at which
/// point `accept` began failing for everyone.
///
/// `MySQL`'s own `connect_timeout` defaults to 10 seconds. This is more
/// generous because a TLS handshake over a slow link is legitimately slower
/// than a plaintext one, and the cost of being wrong here is refusing a real
/// client.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Bounds one step of the pre-authentication exchange.
async fn before_login<T>(step: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    within(LOGIN_TIMEOUT, step).await
}

/// The deadline itself, separated so a test can impose a short one rather
/// than wait out the real thirty seconds.
async fn within<T>(limit: Duration, step: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    tokio::time::timeout(limit, step).await.map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "client did not finish the handshake",
        )
    })?
}

/// Waits for the next client, surviving errors that are not about this
/// process being unable to continue.
///
/// `accept` used to propagate every error, which ended the accept loop and
/// with it the whole wire endpoint - one transient failure and the port
/// stopped answering until someone restarted the server. `ECONNABORTED` (a
/// client that hung up between SYN and accept) and descriptor exhaustion are
/// both recoverable, and neither should cost every other client its service.
///
/// The pause matters on exhaustion: the condition persists until some
/// connection closes, and retrying flat out would spin a core doing nothing.
async fn accept_recovering(listener: &TcpListener) -> (TcpStream, ()) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => return (stream, ()),
            Err(error) => {
                pintail_log::log_error!("wire accept failed, retrying: {error}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

/// Accepts `MySQL` clients and serves read-only Pintail queries.
///
/// # Errors
///
/// Returns an error when the listener cannot accept another connection.
pub async fn serve(
    listener: TcpListener,
    data_dir: impl Into<PathBuf>,
    metadata_path: impl Into<PathBuf>,
) -> io::Result<()> {
    let data_dir = data_dir.into();
    let metadata_path = metadata_path.into();
    let sql_mode = configured_sql_mode(std::env::var("PINTAIL_SQL_MODE").ok().as_deref())?;
    loop {
        let (stream, ()) = accept_recovering(&listener).await;
        let mut backend = Backend::new(
            &data_dir,
            &metadata_path,
            DEFAULT_QUERY_MEMORY_LIMIT,
            WireLimits::default(),
        );
        backend.use_default_sql_mode(&sql_mode);
        backend.client_ip = stream.peer_addr().ok().map(|peer| peer.ip().to_string());
        tokio::spawn(async move {
            match serve_connection(stream, backend, None, false, DEFAULT_WIRE_IDLE_TIMEOUT).await {
                Ok(end) => log_connection_close(end),
                Err(error) => log_connection_end(&error),
            }
        });
    }
}

/// Serves clients until the supplied shutdown signal resolves.
///
/// # Errors
///
/// Returns an error when the listener cannot accept another connection.
pub async fn serve_until<F>(
    listener: TcpListener,
    data_dir: impl Into<PathBuf>,
    metadata_path: impl Into<PathBuf>,
    shutdown: F,
) -> io::Result<()>
where
    F: Future<Output = ()>,
{
    serve_until_with_memory_limit(
        listener,
        data_dir,
        metadata_path,
        DEFAULT_QUERY_MEMORY_LIMIT,
        shutdown,
    )
    .await
}

/// Serves clients with an explicit hard per-query memory ceiling until shutdown.
///
/// # Errors
///
/// Returns an error when the listener cannot accept another connection.
pub async fn serve_until_with_memory_limit<F>(
    listener: TcpListener,
    data_dir: impl Into<PathBuf>,
    metadata_path: impl Into<PathBuf>,
    query_memory_limit: usize,
    shutdown: F,
) -> io::Result<()>
where
    F: Future<Output = ()>,
{
    serve_until_with_options(
        listener,
        data_dir,
        metadata_path,
        query_memory_limit,
        None,
        DEFAULT_WIRE_IDLE_TIMEOUT,
        shutdown,
    )
    .await
}

/// TLS termination policy for the wire listener.
#[derive(Clone)]
pub struct WireTls {
    /// Certificate chain and key, ready for per-connection handshakes.
    pub config: std::sync::Arc<tokio_rustls::rustls::ServerConfig>,
    /// Whether plaintext clients are refused after the greeting.
    pub required: bool,
}

/// Loads a PEM certificate chain and private key into a wire TLS policy.
///
/// # Errors
///
/// Returns an error when either file is unreadable or not valid PEM, or the
/// key does not match rustls' supported formats.
pub fn load_wire_tls(
    certificate_path: &std::path::Path,
    key_path: &std::path::Path,
    required: bool,
) -> io::Result<WireTls> {
    let certificates = rustls_pemfile::certs(&mut io::BufReader::new(std::fs::File::open(
        certificate_path,
    )?))
    .collect::<Result<Vec<_>, _>>()?;
    if certificates.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "certificate file contains no certificates",
        ));
    }
    let key = rustls_pemfile::private_key(&mut io::BufReader::new(std::fs::File::open(key_path)?))?
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "key file contains no private key",
            )
        })?;
    // An explicit provider keeps the build deterministic even when feature
    // unification enables more than one rustls crypto backend.
    let provider = std::sync::Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok(WireTls {
        config: std::sync::Arc::new(config),
        required,
    })
}

/// Serves clients with an explicit memory ceiling and optional TLS policy
/// until shutdown.
///
/// # Errors
///
/// Returns an error when the listener cannot accept another connection.
pub async fn serve_until_with_options<F>(
    listener: TcpListener,
    data_dir: impl Into<PathBuf>,
    metadata_path: impl Into<PathBuf>,
    query_memory_limit: usize,
    tls: Option<WireTls>,
    idle_timeout: Duration,
    shutdown: F,
) -> io::Result<()>
where
    F: Future<Output = ()>,
{
    serve_until_configured(
        listener,
        data_dir,
        metadata_path,
        WireOptions {
            query_memory_limit,
            require_tls: tls.as_ref().is_some_and(|tls| tls.required),
            tls,
            idle_timeout,
            limits: WireLimits::default(),
        },
        shutdown,
    )
    .await
}

/// Everything a wire listener is configured with, beyond where it listens.
#[derive(Clone)]
pub struct WireOptions {
    /// Hard byte ceiling for one query.
    pub query_memory_limit: usize,
    /// TLS to offer, or require, on the listener.
    pub tls: Option<WireTls>,
    /// Whether a client must be on TLS before it may log in.
    ///
    /// Held apart from [`WireOptions::tls`] on purpose. A requirement that
    /// lives only inside the certificate disappears with the certificate, and
    /// a listener that lost its certificate would then serve plaintext
    /// clients it was told to refuse. With the requirement set and no
    /// certificate the listener does not start, and a connection that reaches
    /// the login step unencrypted is closed whatever the listener holds.
    pub require_tls: bool,
    /// How long an authenticated connection may sit idle.
    pub idle_timeout: Duration,
    /// Connection and prepared-statement bounds.
    pub limits: WireLimits,
}

/// Whether the listener refuses plaintext logins: asked for directly, or
/// carried by the certificate's own policy.
fn tls_required(options: &WireOptions) -> bool {
    options.require_tls || options.tls.as_ref().is_some_and(|tls| tls.required)
}

/// Serves clients with every listener option, including the connection and
/// prepared-statement bounds, until the shutdown signal resolves.
///
/// # Errors
///
/// Returns an error when the listener cannot accept another connection, or
/// when TLS is required and the options carry no certificate to serve it with.
pub async fn serve_until_configured<F>(
    listener: TcpListener,
    data_dir: impl Into<PathBuf>,
    metadata_path: impl Into<PathBuf>,
    options: WireOptions,
    shutdown: F,
) -> io::Result<()>
where
    F: Future<Output = ()>,
{
    let data_dir = data_dir.into();
    let metadata_path = metadata_path.into();
    let require_tls = tls_required(&options);
    if require_tls && options.tls.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the wire listener requires TLS but has no certificate to serve it with",
        ));
    }
    let sql_mode = configured_sql_mode(std::env::var("PINTAIL_SQL_MODE").ok().as_deref())?;
    // One permit per connection, held from accept until the connection's
    // task ends, so an unauthenticated or idle session counts the same as a
    // busy one - both hold a task, a session and an engine handle.
    let connections = (options.limits.max_connections > 0)
        .then(|| std::sync::Arc::new(tokio::sync::Semaphore::new(options.limits.max_connections)));
    record_connection_limit(options.limits.max_connections);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            biased;
            () = &mut shutdown => return Ok(()),
            (stream, ()) = accept_recovering(&listener) => {
                let mut permit = None;
                if let Some(semaphore) = &connections {
                    let Ok(granted) = std::sync::Arc::clone(semaphore).try_acquire_owned() else {
                        record_connection_refused();
                        tokio::spawn(refuse_connection(stream));
                        continue;
                    };
                    permit = Some(granted);
                }
                let active = ActiveConnection::register();
                let mut backend = Backend::new(
                    &data_dir,
                    &metadata_path,
                    options.query_memory_limit,
                    options.limits,
                );
                backend.use_default_sql_mode(&sql_mode);
                backend.client_ip = stream.peer_addr().ok().map(|peer| peer.ip().to_string());
                let tls = options.tls.clone();
                let idle_timeout = options.idle_timeout;
                tokio::spawn(async move {
                    // Both released with the task, whatever ends it.
                    let _permit = permit;
                    let _active = active;
                    let served =
                        serve_connection(stream, backend, tls, require_tls, idle_timeout).await;
                    match served {
                        Ok(end) => log_connection_close(end),
                        Err(error) => log_connection_end(&error),
                    }
                });
            }
        }
    }
}

/// Answers a connection beyond the ceiling the way `MySQL` does: an ERR
/// packet in place of the greeting, then close. Drivers surface it as error
/// 1040, which pools already treat as "back off and retry", and which is
/// distinguishable from a dead server in a way a silently dropped socket is
/// not.
async fn refuse_connection(stream: TcpStream) {
    let (_reader, writer) = stream.into_split();
    let mut writer = PacketWriter::new(writer);
    let payload = encode_error(ErrorKind::ErConCountError, "Too many connections");
    // Bounded: a peer that never reads must not hold this task either.
    let _ = within(Duration::from_secs(5), async {
        writer.write_payload(&payload).await?;
        writer.flush().await
    })
    .await;
}

/// Watches a duplicated handle to the same socket for a disconnected peer.
///
/// `try_clone` dups the underlying file descriptor rather than sharing
/// `Connection`'s own reader, so this can poll read-readiness and peek
/// without any risk of a second waker overwriting the packet reader's —
/// they are independent registrations at the OS level, not two users of one
/// tokio-internal registration. `peek` never consumes bytes, so a false
/// alarm here has nothing to hand back through [`WatchOutcome::Primed`].
struct TcpDisconnectWatch {
    probe: TcpStream,
}

#[async_trait]
impl DisconnectWatch for TcpDisconnectWatch {
    async fn watch(&mut self) -> WatchOutcome {
        let mut probe_byte = [0_u8; 1];
        loop {
            // Three different things end a connection here, and only one of
            // them is a client hanging up. Collapsing them into a bare
            // verdict and dropping the error made a real disconnect and a
            // misclassified transient failure read identically afterwards -
            // which is why a connection lost mid-query could not be
            // attributed to either. Whatever decided it is now written down.
            if let Err(error) = self.probe.readable().await {
                pintail_log::log_error!(
                    "wire disconnect watch: readiness failed ({:?}): {error}",
                    error.kind()
                );
                return WatchOutcome::Disconnected;
            }
            match self.probe.peek(&mut probe_byte).await {
                Ok(0) => {
                    pintail_log::log_debug!("wire disconnect watch: the peer closed the socket");
                    return WatchOutcome::Disconnected;
                }
                // Data is genuinely there and untouched; not a disconnect.
                Ok(_) => return WatchOutcome::Primed(Vec::new()),
                // Readiness is advisory and a signal can cut a syscall short:
                // neither says the peer left, and calling either a disconnect
                // ends a live connection mid-query without an error packet.
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => {
                    // Not at debug: this is the path that would end a live
                    // connection on something other than the peer leaving,
                    // so its absence from a log has to mean it did not fire.
                    pintail_log::log_error!(
                        "wire disconnect watch: peek failed ({:?}): {error}",
                        error.kind()
                    );
                    return WatchOutcome::Disconnected;
                }
            }
        }
    }
}

/// Why a wire connection ended, when it ended without an I/O error.
///
/// Every one of these used to close the socket and say nothing, which is
/// indistinguishable to a client and to an operator reading the log. A
/// connection that goes away mid-query is then unattributable after the
/// fact: the client can only report that it went away, and the server,
/// which is the only side that knows, did not write it down.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConnectionEnd {
    /// The client sent `COM_QUIT`.
    PeerQuit,
    /// The peer closed while no command was in flight.
    PeerClosed,
    /// Nothing arrived within the idle deadline.
    IdleDeadline,
    /// The disconnect watch reported the peer gone while a command ran, so
    /// the reply was never written.
    DisconnectNoticed,
    /// The handshake was refused.
    AuthenticationFailed,
    /// A plaintext client reached a listener that requires TLS.
    TlsRequired,
}

impl ConnectionEnd {
    /// Whether this ending is the ordinary business of a connection pool
    /// rather than something an operator should look at.
    const fn routine(self) -> bool {
        matches!(self, Self::PeerQuit | Self::PeerClosed | Self::IdleDeadline)
    }

    const fn reason(self) -> &'static str {
        match self {
            Self::PeerQuit => "the client sent QUIT",
            Self::PeerClosed => "the peer closed while idle",
            Self::IdleDeadline => "the idle deadline elapsed",
            Self::DisconnectNoticed => "the peer went away while a command was running",
            Self::AuthenticationFailed => "authentication was refused",
            Self::TlsRequired => "the client offered no TLS and this listener requires it",
        }
    }
}

/// Records how a connection ended when no I/O error carried the reason.
fn log_connection_close(end: ConnectionEnd) {
    if end.routine() {
        pintail_log::log_debug!("wire connection closed: {}", end.reason());
    } else {
        pintail_log::log_info!("wire connection closed: {}", end.reason());
    }
}

/// Reports why a wire connection ended in an I/O failure.
///
/// A peer hanging up is normal and logs only at debug: every pooled client
/// disconnect would otherwise read as a server fault. Anything else is filed
/// by [`crate::reporting::connection_failure`], with the kind, since the kind
/// is what says whether the peer left or something here broke.
fn log_connection_end(error: &io::Error) {
    let benign = matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::UnexpectedEof
    );
    if benign {
        pintail_log::log_debug!("wire connection closed by peer: {error}");
    } else {
        crate::reporting::connection_failure(error);
    }
}

async fn serve_connection(
    stream: TcpStream,
    backend: Backend,
    tls: Option<WireTls>,
    require_tls: bool,
    idle_timeout: Duration,
) -> io::Result<ConnectionEnd> {
    // Small response packets must not wait for acknowledgements of earlier
    // packets before the rest of the response can reach the client.
    stream.set_nodelay(true)?;
    // Duplicating at the std level (rather than sharing a handle) gives the
    // watch its own OS-level socket registration, independent of the packet
    // reader's — two tokio users polling read-readiness on the SAME
    // registration can silently overwrite each other's waker; two
    // independent registrations over the same underlying socket cannot.
    let std_stream = stream.into_std()?;
    let probe_stream = std_stream.try_clone()?;
    let stream = TcpStream::from_std(std_stream)?;
    let watch = TcpDisconnectWatch {
        probe: TcpStream::from_std(probe_stream)?,
    };
    let scramble = backend.salt;
    let (reader, writer) = stream.into_split();
    let mut connection = Connection::new(reader, writer);
    let extra_capabilities = if tls.is_some() {
        CapabilityFlags::CLIENT_SSL
    } else {
        CapabilityFlags::empty()
    };
    before_login(connection.send_greeting(&backend, scramble, extra_capabilities)).await?;
    let initial = before_login(connection.read_initial_response()).await?;
    match (initial, tls) {
        // A required-TLS listener drops a plaintext client after the
        // greeting rather than serve it unencrypted; MySQL clients report
        // the closed connection as "server requires secure transport".
        //
        // Decided by the requirement alone, never by whether a certificate
        // is present: a listener holding the requirement and no certificate
        // has nothing to encrypt with, and must still not log this client in.
        (pintail_protocol::InitialResponse::Full(_), _) if require_tls => {
            Ok(ConnectionEnd::TlsRequired)
        }
        (pintail_protocol::InitialResponse::Full(response), _) => {
            run_connection(connection, response, backend, scramble, watch, idle_timeout).await
        }
        (pintail_protocol::InitialResponse::Ssl, Some(tls)) => {
            let (reader, writer, read_sequence, write_sequence) = connection.into_parts().await?;
            let stream = reader.reunite(writer).map_err(io_other)?;
            let acceptor = tokio_rustls::TlsAcceptor::from(tls.config);
            let tls_stream = before_login(acceptor.accept(stream)).await?;
            let (tls_reader, tls_writer) = tokio::io::split(tls_stream);
            let mut connection =
                Connection::new_at_sequence(tls_reader, tls_writer, read_sequence, write_sequence);
            let response = match before_login(connection.read_initial_response()).await? {
                pintail_protocol::InitialResponse::Full(response) => response,
                pintail_protocol::InitialResponse::Ssl => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "client requested TLS twice",
                    ));
                }
            };
            // The disconnect watch peeks the plaintext socket; once TLS is
            // established the ciphertext stream carries no equivalent
            // non-consuming probe, so this connection loses that guard and
            // relies on the idle timeout and the next read to notice a gone
            // peer, same as before this driver existed.
            run_connection_without_watch(connection, response, backend, scramble, idle_timeout)
                .await
        }
        (pintail_protocol::InitialResponse::Ssl, None) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "client requested TLS but this listener has none configured",
        )),
    }
}

async fn run_connection<R, W>(
    mut connection: Connection<R, W>,
    response: HandshakeResponse,
    mut backend: Backend,
    scramble: [u8; SCRAMBLE_SIZE],
    mut watch: TcpDisconnectWatch,
    idle_timeout: Duration,
) -> io::Result<ConnectionEnd>
where
    R: tokio::io::AsyncRead + Unpin + Send,
    W: tokio::io::AsyncWrite + Unpin + Send,
{
    if before_login(connection.complete_authentication(&mut backend, response, &scramble))
        .await
        .is_err()
    {
        return Ok(ConnectionEnd::AuthenticationFailed);
    }
    loop {
        // The deadline belongs on waiting for a command, not on serving one.
        // Wrapped around the whole of `serve_one` it closes the socket part
        // way through a long query, with no error packet - which a client
        // cannot tell from the server dying.
        match connection.await_command(idle_timeout).await? {
            Wait::Command => {}
            Wait::PeerClosed => return Ok(ConnectionEnd::PeerClosed),
            Wait::Idle => return Ok(ConnectionEnd::IdleDeadline),
        }
        if !connection
            .serve_one_with_disconnect_watch(&mut backend, &mut watch)
            .await?
        {
            return Ok(if connection.ended_by_disconnect_watch() {
                ConnectionEnd::DisconnectNoticed
            } else {
                ConnectionEnd::PeerQuit
            });
        }
    }
}

async fn run_connection_without_watch<R, W>(
    mut connection: Connection<R, W>,
    response: HandshakeResponse,
    mut backend: Backend,
    scramble: [u8; SCRAMBLE_SIZE],
    idle_timeout: Duration,
) -> io::Result<ConnectionEnd>
where
    R: tokio::io::AsyncRead + Unpin + Send,
    W: tokio::io::AsyncWrite + Unpin + Send,
{
    if before_login(connection.complete_authentication(&mut backend, response, &scramble))
        .await
        .is_err()
    {
        return Ok(ConnectionEnd::AuthenticationFailed);
    }
    loop {
        match connection.await_command(idle_timeout).await? {
            Wait::Command => {}
            Wait::PeerClosed => return Ok(ConnectionEnd::PeerClosed),
            Wait::Idle => return Ok(ConnectionEnd::IdleDeadline),
        }
        if !connection.serve_one(&mut backend).await? {
            return Ok(ConnectionEnd::PeerQuit);
        }
    }
}

/// Compound modes, each of which turns on result-changing flags.
const COMPOUND_SQL_MODES: &[&str] = &["DB2", "MAXDB", "MSSQL", "ORACLE", "POSTGRESQL"];

/// Refuses a `sql_mode` that would change results Pintail cannot deliver.
///
/// Parsing and temporal modes are captured for query binding. Modes that
/// govern writes are accepted for client compatibility; unsupported changes
/// to read semantics are rejected.
fn reject_unsupported_sql_modes(value: &str) -> Result<(), String> {
    for mode in value.split(',') {
        let mode = mode.trim().to_ascii_uppercase();
        if mode.is_empty() {
            continue;
        }
        if COMPOUND_SQL_MODES.contains(&mode.as_str()) {
            return Err(format!(
                "Variable 'sql_mode' can't be set to the value of '{mode}': \
                 the combination mode enables parsing changes Pintail does \
                 not implement"
            ));
        }
    }
    Ok(())
}

fn expanded_sql_mode(value: &str) -> String {
    // A composite mode is a name for a set, and the set is what takes effect.
    // TRADITIONAL carries NO_ZERO_IN_DATE and NO_ZERO_DATE, and reading only
    // its name for strictness left zero dates permitted under it - so
    // `SET sql_mode='TRADITIONAL'` then
    // `UNIX_TIMESTAMP(STR_TO_DATE('201506', '%Y%m'))` answered 0 where MySQL
    // answers NULL. Both composites keep their own name in the expansion,
    // where MySQL puts it, because `SELECT @@sql_mode` reports the whole list.
    let (leading, trailing) = if sql_mode_has(value, "ANSI") {
        (
            vec![
                "REAL_AS_FLOAT",
                "PIPES_AS_CONCAT",
                "ANSI_QUOTES",
                "IGNORE_SPACE",
                "ONLY_FULL_GROUP_BY",
            ],
            Vec::new(),
        )
    } else if sql_mode_has(value, "TRADITIONAL") {
        (
            vec![
                "STRICT_TRANS_TABLES",
                "STRICT_ALL_TABLES",
                "NO_ZERO_IN_DATE",
                "NO_ZERO_DATE",
                "ERROR_FOR_DIVISION_BY_ZERO",
            ],
            vec!["NO_ENGINE_SUBSTITUTION"],
        )
    } else {
        return value.to_owned();
    };
    let mut members = leading;
    for member in value
        .split(',')
        .map(str::trim)
        .filter(|member| !member.is_empty())
        .chain(trailing)
    {
        if !members
            .iter()
            .any(|known| known.eq_ignore_ascii_case(member))
        {
            members.push(member);
        }
    }
    members.join(",")
}

/// One entry of a statement's diagnostics area.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Condition {
    level: &'static str,
    code: u16,
    sql_state: &'static [u8; 5],
    message: String,
}

/// `MySQL`'s default `max_error_count`: the conditions a diagnostics area
/// lists.
const MAX_LISTED_CONDITIONS: usize = 1024;

/// The diagnostics area a statement leaves: its error, or its warnings.
fn statement_conditions<T>(
    result: &Result<T, QueryError>,
    group_concat: u64,
    division: u64,
) -> (Vec<Condition>, u64) {
    if let Err(error) = result {
        let condition = Condition {
            level: "Error",
            code: error_kind(error).code(),
            sql_state: error_kind(error).sql_state(),
            message: error.to_string(),
        };
        return (vec![condition], 1);
    }
    let warning = |code: u16, message: String| Condition {
        level: "Warning",
        code,
        sql_state: if code == 1365 { b"22012" } else { b"HY000" },
        message,
    };
    let conditions = (0..division)
        .map(|_| warning(1365, "Division by 0".to_owned()))
        .chain(
            (1..=group_concat)
                .map(|row| warning(1260, format!("Row {row} was cut by GROUP_CONCAT()"))),
        )
        .take(MAX_LISTED_CONDITIONS)
        .collect();
    (conditions, division.saturating_add(group_concat))
}

/// Whether a comma-separated `sql_mode` holds `mode`.
fn sql_mode_has(sql_mode: &str, mode: &str) -> bool {
    sql_mode
        .split(',')
        .any(|member| member.trim().eq_ignore_ascii_case(mode))
}

/// Per-connection session variables with real semantics: `time_zone`
/// shifts the statement-pinned time functions, `NAMES` accepts only the
/// utf8 charsets Pintail actually serves, and `sql_mode` accepts only
/// modes that are genuinely inert on a read-only replica.
///
/// A variable a client sets without being asked is implemented or
/// accepted and ignored - never refused. Refusing fails the connection
/// over a setting the user never chose: a driver sends what it always
/// sends, gets an error for it, and the session is unusable with nothing
/// the user can change. `sql_select_limit` is the worked example, and it
/// cost a BI client its connection entirely before it was implemented
/// properly; refusing it looked like the honest answer and was the one
/// that broke a tool nobody could fix from the outside.
///
/// Refusal is right where a client asks for something and would be
/// misled by silence - a `sql_mode` that would change answers, a charset
/// Pintail does not serve. The distinction is whether the client chose
/// the setting or its driver did.
#[derive(Clone, Debug)]
struct Session {
    time_zone: String,
    calendar_locale: &'static str,
    timestamp_micros: Option<i64>,
    default_week_format: u8,
    sql_mode: String,
    default_sql_mode: String,
    charset_client: String,
    charset_connection: String,
    charset_results: String,
    pending_variable_changes: Vec<(String, String)>,
    tracked_system_variables: String,
    /// The collation id the client negotiated in its handshake. `MySQL`
    /// stamps text results with THIS id - the connection's collation, not
    /// the charset's default - so column metadata must echo it.
    charset_byte: u16,
    group_concat_max_len: usize,
    /// `max_allowed_packet`, the longest string a function builds. Read-only
    /// in a session, as in `MySQL`, where a session copies the global when it
    /// connects; Pintail keeps no global to change, so it is the default.
    max_allowed_packet: usize,
    window_high_precision: bool,
    /// The connection's default collation, from the handshake charset byte:
    /// literal-only comparisons follow it, as they do in `MySQL`. `mysql2`
    /// negotiates `utf8mb4_unicode_ci`, approximated by `general_ci` (both
    /// are case-insensitive PAD SPACE; their UCA weights differ in corners).
    collation_connection: &'static str,
    /// The last statement's conditions, as `SHOW WARNINGS` lists them.
    conditions: Vec<Condition>,
    /// How many conditions the last statement raised, including any past
    /// the listed ones.
    condition_count: u64,
    row_count: i64,
    cte_max_recursion_depth: u64,
    max_execution_time_ms: u64,
    /// Fraction digits division and `AVG` add to the dividend's scale.
    div_precision_increment: u8,
    /// `sql_select_limit`: the most rows a SELECT without its own LIMIT returns.
    sql_select_limit: Option<u64>,
    /// `SET @name = expr` values, each the literal its expression evaluated
    /// to, read by every later statement on this connection.
    user_variables: pintail_sql::UserVariables,
    /// What `CONNECTION_ID()` answers: the id the handshake announced.
    connection_id: u32,
    /// The name the connection logged in under, for `USER()` and
    /// `CURRENT_USER()`.
    user: String,
    /// The address the client connected from, the host half of `USER()`.
    client_host: String,
    /// Set while `COM_STMT_PREPARE` describes a statement: the engine plans
    /// it and answers its columns without running it.
    describing: bool,
}

impl Session {
    fn track_variable(&mut self, name: &str) {
        if !self
            .tracked_system_variables
            .split(',')
            .any(|tracked| tracked.trim() == name || tracked.trim() == "*")
        {
            return;
        }
        let value = match name {
            "character_set_client" => &self.charset_client,
            "character_set_connection" => &self.charset_connection,
            "character_set_results" => &self.charset_results,
            "time_zone" => &self.time_zone,
            _ => return,
        }
        .clone();
        self.pending_variable_changes
            .retain(|(previous, _)| previous != name);
        self.pending_variable_changes.push((name.to_owned(), value));
    }

    fn track_charsets(&mut self) {
        for name in [
            "character_set_client",
            "character_set_connection",
            "character_set_results",
        ] {
            self.track_variable(name);
        }
    }
}

use pintail_sql::DEFAULT_SQL_MODE;

fn configured_sql_mode(value: Option<&str>) -> io::Result<String> {
    let mode = value.unwrap_or(DEFAULT_SQL_MODE);
    reject_unsupported_sql_modes(mode)
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
    Ok(expanded_sql_mode(mode))
}

impl Default for Session {
    fn default() -> Self {
        Self {
            time_zone: "SYSTEM".to_owned(),
            calendar_locale: "en_US",
            timestamp_micros: None,
            default_week_format: 0,
            sql_mode: DEFAULT_SQL_MODE.to_owned(),
            default_sql_mode: DEFAULT_SQL_MODE.to_owned(),
            charset_client: "utf8mb4".to_owned(),
            charset_connection: "utf8mb4".to_owned(),
            charset_results: "utf8mb4".to_owned(),
            pending_variable_changes: Vec::new(),
            tracked_system_variables: "time_zone,autocommit,character_set_client,character_set_results,character_set_connection".to_owned(),
            charset_byte: 255,
            group_concat_max_len: 1024,
            max_allowed_packet: pintail_exec::DEFAULT_MAX_ALLOWED_PACKET,
            window_high_precision: true,
            collation_connection: "utf8mb4_0900_ai_ci",
            conditions: Vec::new(),
            condition_count: 0,
            row_count: 0,
            cte_max_recursion_depth: pintail_exec::DEFAULT_CTE_MAX_RECURSION_DEPTH,
            max_execution_time_ms: 0,
            div_precision_increment: pintail_sql::DEFAULT_DIV_PRECISION_INCREMENT,
            sql_select_limit: None,
            user_variables: pintail_sql::UserVariables::default(),
            connection_id: 0,
            user: String::new(),
            client_host: "localhost".to_owned(),
            describing: false,
        }
    }
}

#[derive(Clone, Debug)]
struct Authenticated {
    database_id: String,
    database_name: String,
    /// Named on every query line, so a session is attributed to a key rather
    /// than only to a database. The key *id* is not carried: the audit row
    /// written at connect time already pins the session to it, and a log line
    /// is read by a human, who wants the name.
    key_name: String,
    /// Whether the connection reached a LOCAL (writable) database. A
    /// replicated database accepts no writes, so a transaction there can
    /// promise nothing it fails to deliver; on a local one the same no-op
    /// would tell a client its writes were transactional when each of them
    /// autocommitted.
    local: bool,
    /// The source's `@@global.time_zone`: a session starts in it, as it
    /// would on the source. Absent for a source probed before it was
    /// recorded, which keeps `SYSTEM`.
    source_time_zone: Option<String>,
}

#[derive(Clone, Debug)]
struct Prepared {
    parse_mode: pintail_sql::ParseMode,
    sql: String,
    parameters: usize,
    /// Types from the last EXECUTE that rebound them, reused when a later
    /// EXECUTE on the same handle does not.
    parameter_types: Option<Vec<pintail_protocol::ParameterType>>,
    /// `COM_STMT_SEND_LONG_DATA` is not implemented: decoding an EXECUTE
    /// body assumes every parameter's value is present in the body itself,
    /// which is false for one a client streamed in over several
    /// long-data chunks. Rather than silently misdecode the following
    /// parameters, EXECUTE on a statement that received one rejects
    /// explicitly.
    used_long_data: bool,
    /// Which parameters sit in a LIMIT or OFFSET, where `MySQL` refuses a
    /// floating-point value.
    limit_parameters: Vec<bool>,
    /// Which parameters are the operand of `CAST(? AS SIGNED|UNSIGNED)`.
    integer_cast_parameters: Vec<bool>,
    /// Result columns that read parameters, by projection position.
    parameter_columns: Vec<Option<ParameterColumn>>,
    /// Each result column's nullability with every parameter NULL: a
    /// column that depends on a parameter is nullable, whatever value a
    /// later EXECUTE binds.
    nullable: Vec<bool>,
}

struct Backend {
    metadata_path: PathBuf,
    /// Network peer of this connection, for the wire.connect audit record.
    client_ip: Option<String>,
    engine: ReplicaEngine,
    authentication: Mutex<Option<Authenticated>>,
    session: Mutex<Session>,
    default_sql_mode: String,
    /// The trace of the statement being answered, from its execution until
    /// its response is encoded (`PINTAIL_QUERY_TRACE`).
    pending_trace: Mutex<Option<crate::trace::Trace>>,
    /// The statement whose result is streaming, until the connection has
    /// written it: its worker, and what the statement holds until then.
    pending_stream: Mutex<Option<PendingStream>>,
    /// Statement shapes the engine declined to run inline, so a statement
    /// that has to go to a worker is offered inline once, not every time.
    inline_declined: Mutex<std::collections::HashSet<u64>>,
    /// Statement shapes a worker ran from a kept plan as a small read: the
    /// next statement of such a shape is offered to this connection's own
    /// thread, which runs it if it is kept and still small.
    small_read_shapes: Mutex<std::collections::HashSet<u64>>,
    prepared: BTreeMap<u32, Prepared>,
    named_prepared: BTreeMap<String, std::sync::Arc<sql_prepare::NamedStatement>>,
    /// Statement text held by `prepared`, so the byte ceiling is a counter
    /// rather than a walk of the map on every PREPARE.
    prepared_bytes: usize,
    next_statement_id: u32,
    connection_id: u32,
    salt: [u8; 20],
    /// The per-query ceiling, which also bounds the encoded copy of a
    /// result: that copy is built after execution, outside the tracker.
    query_memory_limit: usize,
    limits: WireLimits,
}

/// What a query line needs, captured before the statement moves into the
/// worker thread. Absent when the level is off, so the capture itself is the
/// gate rather than something checked later.
struct RecordedStatement {
    shape: String,
    full: Option<String>,
}

/// What a statement's worker leaves once it is done.
struct Settled {
    variable_writes: pintail_sql::UserVariableWrites,
    row_count: i64,
    conditions: (Vec<Condition>, u64),
    rows: Result<usize, QueryError>,
    trace: Option<crate::trace::Trace>,
    /// What the statement was doing when it was interrupted, when it was.
    interrupted: Option<Box<crate::interruption::InterruptDiagnostics>>,
    /// Whether a worker ran the statement from a kept plan as a small read:
    /// the next one of its shape is offered to the connection's own thread.
    small_read: bool,
}

/// A statement's outcome as its connection sees it.
enum Executed<T> {
    /// The statement is done; here is what its caller made of it.
    Done(T),
    /// The result is streaming and the worker still producing it.
    Streaming(RowStream),
}

/// Adjusts a result's fields before they are described to the client.
type Describe = Box<dyn Fn(&mut [QueryField]) + Send>;

/// How a statement's result is encoded should it grow large enough to
/// stream.
struct StreamRequest {
    encoding: WireEncoding,
    describe: Option<Describe>,
}

/// A statement whose result is streaming: its worker, and what the
/// statement holds - its KILL registration, its cancellation - until the
/// connection has written the result.
struct PendingStream {
    worker: std::pin::Pin<Box<dyn Future<Output = Result<Settled, tokio::task::JoinError>> + Send>>,
    _running: RunningQueryGuard,
    cancel: CancelExecutionOnDrop,
    recorded: Option<RecordedStatement>,
    started: std::time::Instant,
    sql: String,
}

/// Where a statement runs: on a worker thread that may block, or on the
/// connection's own task - there either as a statement that reads no
/// table, or as one already seen to be a small read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Lane {
    Worker,
    Inline,
    SmallRead(SmallReads),
}

/// How a small read runs on the thread that received it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SmallReads {
    /// As it stands, and only while no other statement is being answered.
    Alone,
    /// As it stands, whatever else is being answered.
    Hold,
    /// After the thread has handed the other connections it serves to
    /// another thread, so a read that waits on a file holds up nobody else.
    HandOver,
}

/// How small reads run (`PINTAIL_SMALL_READS`).
///
/// `alone`, the default: on the connection's own thread while no other
/// statement is being answered, and on a worker thread otherwise. `hold`:
/// always on the connection's own thread. `handover`: there too, after
/// handing the thread's other connections to another thread. `worker`: on
/// a worker thread, as every table read ran before.
///
/// Measured at one, eight and thirty-two connections sending one key
/// lookup, each lane with the statement kept prepared. On its own thread a
/// lookup's median fell by a third at every level. But the thread that
/// runs it reads no other connection's command until it is done: at eight
/// connections the time a statement spent inside the server fell (41
/// microseconds at the 99th percentile against a worker's 66) while the
/// time its client waited rose (178 against 109, and 561 against 152 at
/// the 99.9th) - the difference is commands sitting unread in their
/// sockets behind a thread busy with someone else's. Handing the thread's
/// connections over first kept that tail down at eight connections and
/// doubled it at thirty-two, where every hand-over starts a thread and the
/// threads outnumber the processors. So a small read runs in place when
/// nothing else is being answered - there is then nobody to hold up - and
/// goes to a worker when anything is.
fn small_reads() -> Option<SmallReads> {
    static MODE: std::sync::OnceLock<Option<SmallReads>> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        match std::env::var("PINTAIL_SMALL_READS")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "worker" | "0" | "false" | "off" => None,
            "hold" => Some(SmallReads::Hold),
            "handover" => Some(SmallReads::HandOver),
            _ => Some(SmallReads::Alone),
        }
    })
}

/// The small-read mode of this process by its setting's name: `alone`,
/// `hold`, `handover` or `worker`.
#[must_use]
pub fn small_reads_mode() -> &'static str {
    match small_reads() {
        Some(SmallReads::Alone) => "alone",
        Some(SmallReads::Hold) => "hold",
        Some(SmallReads::HandOver) => "handover",
        None => "worker",
    }
}

/// Statements being answered at this moment, on any connection and in any
/// lane.
static STATEMENTS_IN_FLIGHT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// One statement being answered, counted until this drops.
struct InFlight;

impl InFlight {
    fn enter() -> Self {
        STATEMENTS_IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        // Background merges give way while a statement is being answered.
        pintail_store::statement_started();
        Self
    }

    /// Whether this statement is the only one being answered.
    fn alone() -> bool {
        STATEMENTS_IN_FLIGHT.load(std::sync::atomic::Ordering::Acquire) <= 1
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        pintail_store::statement_finished();
        STATEMENTS_IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Whether this thread can hand its other work over: only a thread of a
/// runtime with other threads to hand it to.
fn can_hand_over() -> bool {
    tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
}

/// What [`StatementRun::run`] came to.
enum Ran<T> {
    /// The statement ran: what its caller made of the answer, unless the
    /// result streamed, and what it leaves behind.
    Done(Option<T>, Settled),
    /// The engine declined to run it inline and nothing was executed; the
    /// run is intact. `remember` when the statement's shape is the reason,
    /// so asking again would be declined again.
    Declined { remember: bool },
}

/// How many declined statement shapes one connection remembers.
const MAX_REMEMBERED_SHAPES: usize = 1024;

/// Whether bounded statements run on the connection's task
/// (`PINTAIL_INLINE_STATEMENTS=0` sends every statement to a worker).
#[must_use]
pub fn inline_statements() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        !matches!(
            std::env::var("PINTAIL_INLINE_STATEMENTS")
                .unwrap_or_default()
                .trim(),
            "0" | "false" | "off"
        )
    })
}

/// A hash of a statement with its literals left out, so statements that
/// differ only in their constants share one.
fn shape_hash(sql: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut quote = None;
    let mut escaped = false;
    for byte in sql.bytes() {
        if let Some(open) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == open {
                quote = None;
            }
            continue;
        }
        if byte == b'\'' || byte == b'"' {
            quote = Some(byte);
            continue;
        }
        if byte.is_ascii_digit() {
            continue;
        }
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The session settings one statement reads from its executing thread,
/// installed for exactly that statement and taken down when this drops -
/// also when the statement panics, so nothing of one session is left on a
/// thread the next statement, or another connection's, runs on.
struct SessionInstalls;

impl SessionInstalls {
    fn install(session: &Session) -> Self {
        // The session zone shifts statement-pinned time functions;
        // optimization runs on this thread, so install-and-restore
        // brackets exactly one statement.
        let _ = pintail_exec::set_session_time_zone(Some(&session.time_zone));
        pintail_exec::set_session_timestamp_micros(session.timestamp_micros);
        pintail_exec::set_session_default_week_format(Some(session.default_week_format));
        let _ = pintail_exec::set_session_calendar_locale(Some(session.calendar_locale));
        pintail_sql::set_session_client_character_set(pintail_types::CharacterSet::from_name(
            &session.charset_client,
        ));
        pintail_sql::set_session_binary_literals(session.charset_connection == "binary");
        pintail_sql::set_session_character_set(pintail_types::CharacterSet::from_name(
            &session.charset_connection,
        ));
        pintail_sql::set_session_default_collation(Some(session.collation_connection));
        // A connection character set carried under another's collation
        // has no name to report. utf8mb3 is carried under utf8mb4's and
        // keeps one: the same collation of the narrower set.
        pintail_sql::set_session_collation_named(
            session.charset_connection == "binary"
                || session
                    .collation_connection
                    .strip_prefix(session.charset_connection.as_str())
                    .is_some_and(|rest| rest.starts_with('_'))
                || (matches!(session.charset_connection.as_str(), "utf8" | "utf8mb3")
                    && session.collation_connection.starts_with("utf8mb4_")),
        );
        pintail_sql::set_session_div_precision_increment(Some(session.div_precision_increment));
        pintail_sql::set_session_select_limit(session.sql_select_limit);
        pintail_exec::set_session_window_high_precision(Some(session.window_high_precision));
        pintail_exec::set_session_group_concat_max_len(Some(session.group_concat_max_len));
        pintail_exec::set_session_max_allowed_packet(Some(session.max_allowed_packet));
        pintail_exec::set_session_cte_max_recursion_depth(Some(session.cte_max_recursion_depth));
        Self
    }
}

impl Drop for SessionInstalls {
    fn drop(&mut self) {
        pintail_exec::set_session_window_high_precision(None);
        pintail_exec::set_session_group_concat_max_len(None);
        pintail_exec::set_session_max_allowed_packet(None);
        pintail_exec::set_session_cte_max_recursion_depth(None);
        pintail_sql::set_session_default_collation(None);
        pintail_sql::set_session_collation_named(true);
        pintail_sql::set_session_binary_literals(false);
        pintail_sql::set_session_character_set(None);
        pintail_sql::set_session_client_character_set(None);
        pintail_sql::set_session_div_precision_increment(None);
        pintail_sql::set_session_select_limit(None);
        let _ = pintail_exec::set_session_time_zone(None);
        let _ = pintail_exec::set_session_calendar_locale(None);
        pintail_exec::set_session_default_week_format(None);
        pintail_exec::set_session_timestamp_micros(None);
    }
}

/// One statement ready to execute: everything it needs from its
/// connection, owned, so it can run where it was received or be moved to a
/// worker thread.
struct StatementRun<F> {
    engine: ReplicaEngine,
    database_id: String,
    sql: String,
    session: Session,
    parse_mode: pintail_sql::ParseMode,
    cancellation: pintail_exec::ExecutionCancellation,
    deadline: Option<Instant>,
    sink: Option<WireSink>,
    trace: Option<crate::trace::Trace>,
    /// When the statement arrived.
    received: Instant,
    /// Makes the caller's answer of the result, on the thread that
    /// executed it; taken when the statement completes.
    finish: Option<F>,
}

impl<F> StatementRun<F> {
    /// Executes the statement on this thread and hands its result to
    /// `finish`.
    ///
    /// A result is turned into packets by `finish` here, not afterwards on
    /// the connection's task: encoding a large result is CPU work the size
    /// of the result. In the inline lane the engine runs only a statement
    /// whose work is bounded and declines the rest untouched, leaving this
    /// run as it was for a worker to execute.
    #[allow(clippy::too_many_lines)]
    fn run<T>(&mut self, lane: Lane) -> Ran<T>
    where
        F: FnOnce(Result<QueryOutput, QueryError>) -> T,
    {
        crate::trace::install(self.trace.take());
        crate::trace::mark(match lane {
            Lane::Inline => "inline",
            Lane::SmallRead(_) => "small-read",
            Lane::Worker => "worker",
        });
        let _ = pintail_exec::take_exec_counters();
        let _collecting = crate::interruption::collect();
        let Self {
            engine,
            database_id,
            sql,
            session,
            parse_mode,
            cancellation,
            deadline,
            sink,
            trace,
            received,
            finish,
        } = self;
        let received = *received;
        let (engine, database_id, sql, session, deadline) = (
            &*engine,
            database_id.as_str(),
            sql.as_str(),
            &*session,
            *deadline,
        );
        // A statement being prepared is described, never run.
        let row_ceiling = if session.describing {
            crate::engine::DESCRIBE_ONLY
        } else {
            max_result_rows()
        };
        // On the connection's task text is read only while that takes little;
        // what takes more is declined for a worker to run.
        let briefly = lane != Lane::Worker;
        if briefly
            && sql.len() > crate::engine::INLINE_STATEMENT_BYTES
            && session_expression::may_name_variables(sql)
        {
            return Ran::Declined { remember: true };
        }
        let mut attempt = || {
            pintail_sql::with_parse_mode(*parse_mode, || {
                pintail_exec::with_execution_cancellation(cancellation.clone(), || {
                    let installs = SessionInstalls::install(session);
                    let variable_writes = pintail_sql::UserVariableWrites::default();
                    let answer = pintail_sql::with_user_variable_writes(
                        sql.contains(":=").then(|| variable_writes.clone()),
                        || {
                            pintail_sql::with_user_variables(session.user_variables.clone(), || {
                                let system_variables = session_expression::variables(
                                    sql,
                                    session,
                                    engine.memory_limit(),
                                );
                                if pintail_sql::was_cut_short() {
                                    return Ok(crate::engine::InlineAnswer::NotBounded);
                                }
                                pintail_sql::with_system_variables(
                                    system_variables,
                                    || match lane {
                                        Lane::Inline => engine.execute_answer_inline(
                                            database_id,
                                            sql,
                                            row_ceiling,
                                            deadline,
                                        ),
                                        Lane::SmallRead(how) => engine.execute_answer_in_place(
                                            database_id,
                                            sql,
                                            row_ceiling,
                                            deadline,
                                            &|read: &mut dyn FnMut()| match how {
                                                SmallReads::HandOver => {
                                                    tokio::task::block_in_place(read);
                                                }
                                                SmallReads::Alone | SmallReads::Hold => read(),
                                            },
                                        ),
                                        Lane::Worker => engine
                                            .execute_answer(
                                                database_id,
                                                sql,
                                                row_ceiling,
                                                deadline,
                                                sink.as_mut().map(|sink| {
                                                    sink as &mut dyn crate::engine::RowSink
                                                }),
                                            )
                                            .map(crate::engine::InlineAnswer::Answered),
                                    },
                                )
                            })
                        },
                    );
                    let warnings = (
                        pintail_exec::take_session_group_concat_warnings(),
                        pintail_exec::take_session_division_warnings(),
                        pintail_exec::take_session_conversion_warnings(),
                    );
                    let small_read = crate::engine::take_small_read_seen() && lane == Lane::Worker;
                    drop(installs);
                    let answer = match answer {
                        Ok(crate::engine::InlineAnswer::Answered(answer)) => Ok(answer),
                        Ok(crate::engine::InlineAnswer::NotBounded) => {
                            return Ran::Declined { remember: true };
                        }
                        Ok(crate::engine::InlineAnswer::NotNow) => {
                            return Ran::Declined { remember: false };
                        }
                        Err(error) => Err(error),
                    };
                    // Reading the statement once more can end it as well, so
                    // this comes before the reason of an end is looked for.
                    let answer = answer.and_then(|answer| {
                        if let crate::engine::Answer::Whole(output) = &answer
                            && sql.contains(":=")
                            && crate::engine::read_within(engine.memory_limit(), || {
                                outer_order_by(sql)
                            })?
                        {
                            settle_projected_assignments(output, &variable_writes);
                        }
                        Ok(answer)
                    });
                    crate::trace::label_exec_counters();
                    let interrupted = matches!(answer, Err(QueryError::Interrupted)).then(|| {
                        Box::new(crate::interruption::take(&crate::interruption::Statement {
                            sql,
                            cancelled: cancellation.is_cancelled().then(|| {
                                if cancellation.is_cancelled_for_memory() {
                                    crate::interruption::InterruptCause::MemoryPressure
                                } else {
                                    crate::interruption::InterruptCause::Cancelled
                                }
                            }),
                            received,
                            deadline,
                            limit_ms: (session.max_execution_time_ms > 0)
                                .then_some(session.max_execution_time_ms),
                            concurrent_statements: STATEMENTS_IN_FLIGHT
                                .load(std::sync::atomic::Ordering::Acquire),
                        }))
                    });
                    // Division by zero is a warning only under
                    // ERROR_FOR_DIVISION_BY_ZERO. No statement of this
                    // connection can change the mode while this one runs.
                    let (group_concat, division, conversion) = warnings;
                    let division = if sql_mode_has(&session.sql_mode, "ERROR_FOR_DIVISION_BY_ZERO")
                    {
                        division
                    } else {
                        0
                    };
                    let row_count = match &answer {
                        Ok(crate::engine::Answer::Whole(output)) => output
                            .affected
                            .map_or(-1, |rows| i64::try_from(rows).unwrap_or(i64::MAX)),
                        _ => -1,
                    };
                    let mut finish = || finish.take().expect("a statement is finished once");
                    let (finished, rows) = match answer {
                        Ok(crate::engine::Answer::Whole(output)) => {
                            let result = refuse_truncated(output);
                            let rows = result
                                .as_ref()
                                .map(|output| output.rows.len())
                                .map_err(Clone::clone);
                            (Some(finish()(result)), rows)
                        }
                        Ok(crate::engine::Answer::Streamed { rows, .. }) => {
                            if let Some(sink) = sink.as_ref() {
                                sink.end(Ok(()));
                            }
                            (None, Ok(rows))
                        }
                        // After rows went out the error follows them; before,
                        // it is the whole answer.
                        Err(error) => {
                            let told = told(&error, interrupted.as_deref());
                            match sink.as_ref() {
                                Some(sink) if sink.streaming() => {
                                    sink.end(Err(&told));
                                    (None, Err(error))
                                }
                                _ => (Some(finish()(Err(told))), Err(error)),
                            }
                        }
                    };
                    drop(sink.take());
                    let raised = rows
                        .as_ref()
                        .map(|rows| *rows)
                        .map_err(|error| told(error, interrupted.as_deref()));
                    let (mut listed, mut count) =
                        statement_conditions(&raised, group_concat, division);
                    if rows.is_ok() {
                        count = count.saturating_add(conversion.1);
                        listed.extend(
                            conversion
                                .0
                                .into_iter()
                                .take(MAX_LISTED_CONDITIONS.saturating_sub(listed.len()))
                                .map(|warning| Condition {
                                    level: "Warning",
                                    code: warning.code,
                                    sql_state: warning.sql_state,
                                    message: warning.message,
                                }),
                        );
                    }
                    let conditions = (listed, count);
                    let settled = Settled {
                        variable_writes,
                        row_count,
                        conditions,
                        rows,
                        trace: crate::trace::take(),
                        interrupted,
                        small_read,
                    };
                    Ran::Done(finished, settled)
                })
            })
        };
        let ran = if briefly {
            pintail_sql::reading_briefly(attempt).0
        } else {
            attempt()
        };
        if matches!(ran, Ran::Declined { .. }) {
            // The trace goes on with the statement to its worker.
            *trace = crate::trace::take();
        }
        ran
    }
}

struct CancelExecutionOnDrop(Option<pintail_exec::ExecutionCancellation>);

impl CancelExecutionOnDrop {
    fn new(cancellation: pintail_exec::ExecutionCancellation) -> Self {
        Self(Some(cancellation))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for CancelExecutionOnDrop {
    fn drop(&mut self) {
        if let Some(cancellation) = &self.0 {
            cancellation.cancel();
        }
    }
}

/// A statement the server answers itself, as its text says.
#[derive(Debug)]
enum Read {
    Prepared(Result<pintail_sql::PreparedCommand, String>),
    /// `SELECT .. INTO @a, ..`: the query without the targets, and them.
    Into((String, Vec<String>)),
}

impl Backend {
    fn new(
        data_dir: &Path,
        metadata_path: &Path,
        query_memory_limit: usize,
        limits: WireLimits,
    ) -> Self {
        Self {
            metadata_path: metadata_path.to_path_buf(),
            client_ip: None,
            engine: ReplicaEngine::new(data_dir, metadata_path)
                .with_memory_limit(query_memory_limit),
            authentication: Mutex::new(None),
            session: Mutex::new(Session::default()),
            default_sql_mode: DEFAULT_SQL_MODE.to_owned(),
            pending_trace: Mutex::new(None),
            pending_stream: Mutex::new(None),
            inline_declined: Mutex::new(std::collections::HashSet::new()),
            small_read_shapes: Mutex::new(std::collections::HashSet::new()),
            prepared: BTreeMap::new(),
            named_prepared: BTreeMap::new(),
            prepared_bytes: 0,
            next_statement_id: 1,
            connection_id: NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed),
            salt: random_salt(),
            query_memory_limit,
            limits,
        }
    }

    fn client_single_byte_charset(&self) -> Result<Option<pintail_types::CharacterSet>, String> {
        let session = self.session.lock().map_err(|error| error.to_string())?;
        Ok(single_byte_charset(&session.charset_client))
    }

    fn decode_statement<'a>(&self, sql: &'a [u8]) -> Result<std::borrow::Cow<'a, str>, String> {
        if let Some(charset) = self.client_single_byte_charset()? {
            Ok(std::borrow::Cow::Owned(
                charset
                    .decode(sql)
                    .expect("single-byte input always decodes"),
            ))
        } else {
            std::str::from_utf8(sql)
                .map(std::borrow::Cow::Borrowed)
                .map_err(|_| "statement is not valid UTF-8".to_owned())
        }
    }

    async fn text_answer(
        &self,
        sql: &str,
        mode: Option<pintail_sql::ParseMode>,
        written: &str,
    ) -> Response {
        let Some((group_concat_max_len, charset, negotiated)) = self.session_snapshot() else {
            return Response::Error(
                ErrorKind::ErUnknownError,
                "session state is unavailable".to_owned(),
            );
        };
        let encoded_limit = self.query_memory_limit;
        let stream = StreamRequest {
            encoding: WireEncoding {
                group_concat_max_len,
                charset: charset.clone(),
                negotiated,
                binary: false,
            },
            describe: None,
        };
        self.wire_answer(sql, mode, stream, written, move |result| {
            query_output_to_response(
                result,
                group_concat_max_len,
                &charset,
                negotiated,
                false,
                encoded_limit,
            )
        })
        .await
    }

    fn use_default_sql_mode(&mut self, mode: &str) {
        mode.clone_into(&mut self.default_sql_mode);
        let session = self.session.get_mut().expect("new connection session");
        mode.clone_into(&mut session.sql_mode);
        mode.clone_into(&mut session.default_sql_mode);
    }

    /// Why one more prepared statement cannot be held, or `None` when it
    /// can. Checked before the statement is parsed or previewed: a refused
    /// PREPARE must cost the server nothing, or the ceiling bounds memory
    /// while leaving CPU open.
    fn prepared_statement_refusal(&self, sql_bytes: usize) -> Option<String> {
        let count = self.limits.max_prepared_statements;
        if count > 0 && self.prepared.len() + self.named_prepared.len() >= count {
            return Some(format!(
                "Can't create more than max_prepared_stmt_count statements (current value: {count})"
            ));
        }
        let bytes = self.limits.max_prepared_statement_bytes;
        if bytes > 0 && self.prepared_bytes.saturating_add(sql_bytes) > bytes {
            return Some(format!(
                "Can't create more prepared statements: this session's statement text would \
                 exceed {bytes} bytes; close statements it no longer uses"
            ));
        }
        None
    }

    fn authenticated(&self) -> io::Result<Authenticated> {
        self.authentication
            .lock()
            .map_err(io_other)?
            .clone()
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::PermissionDenied, "authentication required")
            })
    }

    /// Full-authentication admission: the cleartext password recovered by
    /// the exchange, validated against the stored verifiers.
    fn authenticate_wire_cleartext(&self, username: &[u8], password: &[u8]) -> io::Result<bool> {
        let Ok(username_text) = std::str::from_utf8(username) else {
            return Ok(false);
        };
        let Some((database, _)) =
            login_reads(&self.metadata_path, username_text, login_generation())?
        else {
            return Ok(false);
        };
        let key = database
            .keys
            .iter()
            .find(|key| wire_key_matches_cleartext(key, password));
        let Some(key) = key else {
            return Ok(false);
        };
        if connection_worth_recording(&key.id) {
            MetaStore::open(&self.metadata_path)
                .map_err(io_other)?
                .touch_api_key(&key.id, &Utc::now().to_rfc3339())
                .map_err(io_other)?;
        }
        *self.authentication.lock().map_err(io_other)? = Some(database.authenticated(key));
        self.start_in_source_zone();
        Ok(true)
    }

    fn verify_wire_key(
        &self,
        username: &[u8],
        salt: &[u8],
        response: &[u8],
        requested_database: Option<&[u8]>,
    ) -> io::Result<Option<Authenticated>> {
        verify_wire_key_at(
            &self.metadata_path,
            self.client_ip.as_deref(),
            username,
            salt,
            response,
            requested_database,
        )
    }

    /// A new session's state: the defaults, in the source's global time
    /// zone when its probe recorded one.
    fn fresh_session(&self) -> Session {
        let zone = self.authentication.lock().ok().and_then(|current| {
            current
                .as_ref()
                .and_then(|authenticated| authenticated.source_time_zone.clone())
        });
        Session {
            time_zone: zone.unwrap_or_else(|| Session::default().time_zone),
            sql_mode: self.default_sql_mode.clone(),
            default_sql_mode: self.default_sql_mode.clone(),
            ..Session::default()
        }
    }

    /// Starts the session in the source's global time zone, as a new
    /// session on the source would.
    fn start_in_source_zone(&self) {
        let zone = self.fresh_session().time_zone;
        if let Ok(mut session) = self.session.lock() {
            session.time_zone = zone;
        }
    }

    fn reset_session_state(&mut self) -> io::Result<()> {
        let fresh = self.fresh_session();
        *self.session.lock().map_err(io_other)? = fresh;
        self.prepared.clear();
        self.named_prepared.clear();
        self.prepared_bytes = 0;
        self.next_statement_id = 1;
        Ok(())
    }

    /// Records one executed statement.
    ///
    /// Takes what was captured before the statement moved into the worker.
    /// Nothing is computed unless the level is already enabled, so a node
    /// running at `error` pays one atomic load per query: the digest walks the
    /// statement, and that walk must not sit on the hot path when nobody is
    /// reading the result.
    /// Logs what an interrupted statement was doing, as one structured
    /// line at warn: hashes and counts, never the statement's text.
    fn record_interruption(&self, interrupted: &crate::interruption::InterruptDiagnostics) {
        if !pintail_log::enabled(pintail_log::WARN) {
            return;
        }
        let (database, key) = self
            .authentication
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .as_ref()
                    .map(|auth| (auth.database_name.clone(), auth.key_name.clone()))
            })
            .unwrap_or_else(|| ("-".to_owned(), "-".to_owned()));
        pintail_log::log_warn!("wire query interrupted db={database} key={key} {interrupted}");
    }

    fn record_query(
        &self,
        recorded: Option<RecordedStatement>,
        started: std::time::Instant,
        outcome: Result<usize, &QueryError>,
        interrupted: Option<&crate::interruption::InterruptDiagnostics>,
    ) {
        let Some(recorded) = recorded else {
            return;
        };
        let millis = started.elapsed().as_millis();
        let (database, key, database_id) = self
            .authentication
            .lock()
            .ok()
            .and_then(|guard| {
                guard.as_ref().map(|auth| {
                    (
                        auth.database_name.clone(),
                        auth.key_name.clone(),
                        auth.database_id.clone(),
                    )
                })
            })
            .unwrap_or_else(|| ("-".to_owned(), "-".to_owned(), "-".to_owned()));
        match outcome {
            // Through the background writer: this line is written for every
            // statement, and written here it is a system call on the
            // statement's own path.
            Ok(rows) => pintail_log::log_info_deferred!(
                "wire query db={database} key={key} {rows} rows {millis}ms {}",
                recorded.shape,
            ),
            // Why a query failed reached nobody: the client is told and the
            // connection moves on, so an operator reading the log had the
            // word "error" and a statement shape to work from.
            //
            // The line names the database, the key and the statement shape,
            // for the operator's own log. The error tracker gets the
            // failure's code with the statement and database as hashes
            // (`reporting::query_failure`), and nothing for a client's own
            // mistake - an unknown table, a syntax error - which is that
            // client's to see and logged here at info.
            Err(error) => {
                let line = format!(
                    "wire query failed db={database} key={key} {error}: {}",
                    recorded.shape
                );
                match crate::reporting::query_failure(
                    error,
                    interrupted.map(|interrupted| interrupted.cause),
                ) {
                    Some(report) => {
                        // The database is what the failure struck, and so
                        // what repeats are held back by. The statement only
                        // describes it: limited per statement, one database
                        // timing out on a hundred shapes would be a hundred
                        // events where one with a count says as much.
                        let report = report
                            .hashed("statement", &recorded.shape)
                            .hashed("database", &database_id);
                        // What an interrupted statement was doing, as
                        // numbers, flags, words and hashes.
                        match interrupted {
                            Some(interrupted) => report.context(interrupted),
                            None => report,
                        }
                        .emit(&line);
                    }
                    None => pintail_log::log_info!("{line}"),
                }
            }
        }
        if let Some(full) = recorded.full {
            pintail_log::log_debug!("wire query db={database} key={key} statement={full}");
        }
    }

    /// Reads what `sql` asks of the server itself, if it does.
    async fn read_command(
        &self,
        sql: &str,
        mode: pintail_sql::ParseMode,
    ) -> Result<Option<Read>, QueryError> {
        if !pintail_sql::may_be_prepared_command(sql)
            && !pintail_sql::may_select_into_variables(sql)
        {
            return Ok(None);
        }
        self.read_ahead(sql, move |sql| {
            pintail_sql::with_parse_mode(mode, || {
                pintail_sql::parse_prepared_command(sql).map_or_else(
                    || pintail_sql::select_variable_targets(sql).map(Read::Into),
                    |command| Some(Read::Prepared(command)),
                )
            })
        })
        .await
    }

    /// Reads a statement's text before the engine does, for what `read`
    /// looks for in it. Short text that is simple to read is read here, as
    /// going to a worker takes longer; any other on a worker, so that no
    /// other connection waits, and within the statement's memory and time.
    async fn read_ahead<T: Send + 'static>(
        &self,
        sql: &str,
        read: impl Fn(&str) -> T + Send + 'static,
    ) -> Result<T, QueryError> {
        if sql.len() <= crate::engine::INLINE_STATEMENT_BYTES {
            let (answer, cut_short) = pintail_sql::reading_briefly(|| read(sql));
            if !cut_short {
                return Ok(answer);
            }
        }
        let sql = sql.to_owned();
        self.within_limits(move || read(&sql)).await
    }

    /// Does `work` for a statement on a worker, within the memory and time
    /// the statement may take.
    async fn within_limits<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, QueryError> {
        let limit_ms = self
            .session
            .lock()
            .map_or(0, |session| session.max_execution_time_ms);
        let cancellation = pintail_exec::ExecutionCancellation::new();
        if limit_ms > 0
            && let Some(deadline) = Instant::now().checked_add(Duration::from_millis(limit_ms))
        {
            cancellation.limit_to(deadline);
        }
        let _running = RunningQueryGuard::register(self.connection_id, &cancellation);
        let mut cancel_on_drop = CancelExecutionOnDrop::new(cancellation.clone());
        let memory_limit = self.query_memory_limit;
        let statement = cancellation.clone();
        let answer = tokio::task::spawn_blocking(move || {
            pintail_exec::with_execution_cancellation(cancellation, || {
                crate::engine::read_within(memory_limit, work)
            })
        })
        .await
        .map_err(|error| QueryError::Internal(format!("query worker failed: {error}")))?;
        cancel_on_drop.disarm();
        answer.map_err(|error| match error {
            QueryError::Interrupted => interrupted_by(if statement.is_cancelled_for_memory() {
                crate::interruption::InterruptCause::MemoryPressure
            } else if statement.is_cancelled() {
                crate::interruption::InterruptCause::Cancelled
            } else {
                crate::interruption::InterruptCause::Timeout
            }),
            error => error,
        })
    }

    async fn execute(&self, sql: &str) -> Result<QueryOutput, QueryError> {
        self.execute_mode(sql, None).await
    }

    async fn execute_mode(
        &self,
        sql: &str,
        mode: Option<pintail_sql::ParseMode>,
    ) -> Result<QueryOutput, QueryError> {
        match self
            .execute_then(sql, mode, None, sql, |result| result)
            .await?
        {
            Executed::Done(result) => result,
            Executed::Streaming(_) => Err(QueryError::Internal(
                "a result streamed with nowhere to go".to_owned(),
            )),
        }
    }

    /// Runs one statement and hands its result to `finish` on the thread
    /// that executed it, returning what `finish` makes of it.
    ///
    /// A statement whose work the engine can bound - one that reads no
    /// table - runs on the connection's own task. Every other statement runs on a worker thread, and its result
    /// is turned into packets by `finish` there, not on the connection's
    /// I/O task: encoding a large result is CPU work the size of the
    /// result, and on the I/O task it would stall every other connection
    /// that task serves. `shape` is the text whose shape names the
    /// statement among those already found to need a worker: the statement
    /// itself, or the prepared text it was built from. With a `stream`
    /// request a result that
    /// outgrows [`crate::engine::STREAM_AFTER_ROWS`] streams instead, and
    /// this returns as soon as it starts; the statement is settled in
    /// [`Handler::finish_stream`]. `Err` is a failure before the statement
    /// reached a worker, or of the worker itself.
    #[allow(clippy::too_many_lines)]
    async fn execute_then<T, F>(
        &self,
        sql: &str,
        mode: Option<pintail_sql::ParseMode>,
        stream: Option<StreamRequest>,
        shape: &str,
        finish: F,
    ) -> Result<Executed<T>, QueryError>
    where
        T: Send + 'static,
        F: FnOnce(Result<QueryOutput, QueryError>) -> T + Send + 'static,
    {
        let started = std::time::Instant::now();
        let authenticated = self
            .authenticated()
            .map_err(|error| QueryError::Internal(error.to_string()))?;
        let mut session = self
            .session
            .lock()
            .map_err(|error| QueryError::Internal(error.to_string()))?
            .clone();
        if mentions_connection_function(sql) {
            session.connection_id = self.connection_id;
            session.user.clone_from(&authenticated.database_name);
            if let Some(address) = &self.client_ip {
                session.client_host.clone_from(address);
            }
        }
        if let Some(output) = compatibility_query(sql, &authenticated.database_name, &session) {
            let normalized = normalized_command(sql);
            if !normalized.starts_with("show warnings")
                && !normalized.contains("@@warning_count")
                && !normalized.contains("@@error_count")
                && let Ok(mut current) = self.session.lock()
            {
                current.row_count = -1;
                current.conditions.clear();
                current.condition_count = 0;
            }
            return Ok(Executed::Done(finish(Ok(output))));
        }

        let _in_flight = InFlight::enter();
        let deadline = (session.max_execution_time_ms > 0)
            .then(|| {
                Instant::now().checked_add(Duration::from_millis(session.max_execution_time_ms))
            })
            .flatten();
        let cancellation = pintail_exec::ExecutionCancellation::new();
        // From the start, so work done while planning also sees the deadline.
        if let Some(deadline) = deadline {
            cancellation.limit_to(deadline);
        }
        let running_guard = RunningQueryGuard::register(self.connection_id, &cancellation);
        let mut cancel_on_drop = CancelExecutionOnDrop::new(cancellation.clone());
        // The sink hands the stream over when the result starts streaming;
        // it is dropped when the worker ends, so `handed` resolves either way.
        let (sink, handed) = match stream {
            Some(request) => {
                let (handoff, handed) = tokio::sync::oneshot::channel();
                (
                    Some(WireSink::new(request.encoding, request.describe, handoff)),
                    Some(handed),
                )
            }
            None => (None, None),
        };
        // The shape is logged rather than the text: a literal is a row value,
        // and `WHERE email = '...'` would put a real address into whatever
        // consumes the log. The full statement is kept only at `debug`, where
        // an operator has deliberately accepted that.
        let recorded = pintail_log::enabled(pintail_log::INFO).then(|| RecordedStatement {
            shape: crate::observe::truncated(&crate::observe::digest(sql), 200),
            full: pintail_log::enabled(pintail_log::DEBUG).then(|| sql.to_owned()),
        });
        let statement_text = sql.to_owned();
        let parse_mode =
            mode.unwrap_or_else(|| pintail_sql::ParseMode::from_sql_mode(&session.sql_mode));
        // A statement with a deadline keeps its phases even when tracing is
        // off, so an interruption can say which one it was in.
        let mut trace = crate::trace::Trace::start(started)
            .or_else(|| deadline.map(|_| crate::trace::Trace::quiet(started)));
        if let Some(trace) = &mut trace {
            trace.mark("dispatched");
        }
        let mut run = StatementRun {
            engine: self.engine.clone(),
            database_id: authenticated.database_id,
            sql: sql.to_owned(),
            session,
            parse_mode,
            cancellation,
            deadline,
            sink,
            trace,
            received: started,
            finish: Some(finish),
        };
        // A statement whose work is bounded runs here, on the connection's
        // own task: handing it to a worker thread and waiting to be woken
        // with its answer costs more than the statement does. Anything
        // else - and anything the engine declines - goes to a worker as
        // before, from the beginning.
        let shape = shape_hash(shape);
        // A shape a worker has run as a small read is offered here as one:
        // the engine runs it if this statement is kept prepared and still
        // small, and declines it for the price of a lookup if not.
        let small_read = small_reads()
            .filter(|how| match how {
                SmallReads::Alone => InFlight::alone(),
                SmallReads::Hold => true,
                SmallReads::HandOver => can_hand_over(),
            })
            .filter(|_| self.small_read_shape(shape));
        let offered = match small_read {
            Some(how) => Some(Lane::SmallRead(how)),
            None => (!self.declined_inline(shape)).then_some(Lane::Inline),
        };
        if inline_statements()
            && let Some(lane) = offered
        {
            let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run.run(lane)));
            match attempt {
                Ok(Ran::Done(finished, settled)) => {
                    drop(run);
                    cancel_on_drop.disarm();
                    drop(running_guard);
                    self.settle(settled, recorded, started);
                    return finished.map(Executed::Done).ok_or_else(|| {
                        QueryError::Internal("a statement ended without an answer".to_owned())
                    });
                }
                Ok(Ran::Declined { remember }) => {
                    if remember && small_read.is_some() {
                        // No longer a small read: a worker's from here on,
                        // until one sees it small again.
                        self.forget_small_read(shape);
                    } else if remember {
                        self.remember_declined_inline(shape);
                    }
                }
                Err(panic) => {
                    let message = panic
                        .downcast_ref::<&str>()
                        .map(|message| (*message).to_owned())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "panicked".to_owned());
                    return Err(QueryError::Internal(format!(
                        "query worker failed: {message}"
                    )));
                }
            }
        }
        let worker = tokio::task::spawn_blocking(move || match run.run(Lane::Worker) {
            Ran::Done(finished, settled) => (finished, settled),
            // A worker runs every statement it is given.
            Ran::Declined { .. } => (
                None,
                Settled {
                    variable_writes: pintail_sql::UserVariableWrites::default(),
                    row_count: -1,
                    conditions: (Vec::new(), 0),
                    rows: Err(QueryError::Internal(
                        "a worker declined a statement".to_owned(),
                    )),
                    trace: None,
                    interrupted: None,
                    small_read: false,
                },
            ),
        });
        let worker_failed = |error: tokio::task::JoinError| {
            QueryError::Internal(format!("query worker failed: {error}"))
        };
        if let Some(handed) = handed
            && let Ok(stream) = handed.await
        {
            let pending = PendingStream {
                worker: Box::pin(async move { worker.await.map(|(_, settled)| settled) }),
                _running: running_guard,
                cancel: cancel_on_drop,
                recorded,
                started,
                sql: statement_text,
            };
            if let Ok(mut slot) = self.pending_stream.lock() {
                *slot = Some(pending);
            }
            return Ok(Executed::Streaming(stream));
        }
        let (finished, settled) = worker.await.map_err(worker_failed)?;
        cancel_on_drop.disarm();
        drop(running_guard);
        if settled.small_read && small_reads().is_some() {
            self.remember_small_read(shape);
        }
        self.settle(settled, recorded, started);
        finished
            .map(Executed::Done)
            .ok_or_else(|| QueryError::Internal("a statement ended without an answer".to_owned()))
    }

    /// Whether a statement of this shape was declined inline before on this
    /// connection, so the attempt is not paid for again.
    fn declined_inline(&self, shape: u64) -> bool {
        self.inline_declined
            .lock()
            .is_ok_and(|declined| declined.contains(&shape))
    }

    fn remember_declined_inline(&self, shape: u64) {
        if let Ok(mut declined) = self.inline_declined.lock() {
            // A connection that sends more shapes than this is not one a
            // few repeated attempts would slow.
            if declined.len() >= MAX_REMEMBERED_SHAPES {
                declined.clear();
            }
            declined.insert(shape);
        }
    }

    fn small_read_shape(&self, shape: u64) -> bool {
        self.small_read_shapes
            .lock()
            .is_ok_and(|shapes| shapes.contains(&shape))
    }

    fn remember_small_read(&self, shape: u64) {
        if let Ok(mut shapes) = self.small_read_shapes.lock() {
            if shapes.len() >= MAX_REMEMBERED_SHAPES {
                shapes.clear();
            }
            shapes.insert(shape);
        }
    }

    fn forget_small_read(&self, shape: u64) {
        if let Ok(mut shapes) = self.small_read_shapes.lock() {
            shapes.remove(&shape);
        }
    }

    /// Runs a wire statement and answers it: the packets `finish` encodes,
    /// or the stream its result started. `traced` names the statement in
    /// its trace, written once the answer is.
    async fn wire_answer<F>(
        &self,
        sql: &str,
        mode: Option<pintail_sql::ParseMode>,
        stream: StreamRequest,
        traced: &str,
        finish: F,
    ) -> Response
    where
        F: FnOnce(Result<QueryOutput, QueryError>) -> Response + Send + 'static,
    {
        let response = match self
            .execute_then(sql, mode, Some(stream), traced, finish)
            .await
        {
            Ok(Executed::Done(response)) => response,
            // Its trace is written when the stream has been.
            Ok(Executed::Streaming(stream)) => return Response::Stream(Box::new(stream)),
            Err(error) => Response::Error(error_kind(&error), error.to_string()),
        };
        self.finish_trace(traced);
        response
    }

    /// Records a finished statement: its trace for the response, its
    /// diagnostics for `SHOW WARNINGS`, and its query line.
    fn settle(
        &self,
        settled: Settled,
        recorded: Option<RecordedStatement>,
        started: std::time::Instant,
    ) {
        if let Some(mut trace) = settled.trace {
            trace.mark("returned");
            if let Ok(mut pending) = self.pending_trace.lock() {
                *pending = Some(trace);
            }
        }
        if let Ok(mut current) = self.session.lock() {
            (current.conditions, current.condition_count) = settled.conditions;
            current.row_count = settled.row_count;
            let writes = settled.variable_writes.take();
            if !writes.is_empty() {
                let variables = std::sync::Arc::make_mut(&mut current.user_variables);
                for (name, (value, data_type)) in writes {
                    variables.insert(name, user_variable_literal(value, data_type));
                }
            }
        }
        if let Some(interrupted) = &settled.interrupted {
            self.record_interruption(interrupted);
        }
        // Recorded on both outcomes: a query that failed is the one an
        // operator most wants to find, and logging only successes would hide
        // exactly the sessions worth investigating.
        self.record_query(
            recorded,
            started,
            settled.rows.as_ref().copied(),
            settled.interrupted.as_deref(),
        );
    }

    /// Writes the pending statement trace, once its response is encoded.
    fn finish_trace(&self, sql: &str) {
        let pending = self
            .pending_trace
            .lock()
            .ok()
            .and_then(|mut pending| pending.take());
        if let Some(mut trace) = pending {
            trace.mark("encoded");
            trace.finish(sql);
        }
    }

    /// The two session fields every result path needs to render a
    /// `Column`. `None` only on a poisoned lock, meaning a prior panic while
    /// holding it — vanishingly rare, and safer surfaced as an explicit
    /// error to the client than propagated as a connection-ending one.
    fn session_snapshot(&self) -> Option<(usize, String, u16)> {
        let session = self.session.lock().ok()?;
        Some((
            session.group_concat_max_len,
            session.charset_results.clone(),
            session.charset_byte,
        ))
    }

    /// The rejection for a session command that would promise a transaction
    /// guarantee this database does not have, or `None` when the command is
    /// one the session may honor.
    ///
    /// Only LOCAL databases refuse. On a replicated database every statement
    /// is a read, so `BEGIN`/`COMMIT`/`ROLLBACK` and `autocommit=0` claim
    /// nothing that could turn out false, and the drivers and BI tools that
    /// open a transaction before their first `SELECT` keep working.
    fn transaction_guarantee_rejection(&self, sql: &str) -> Option<&'static str> {
        // An unauthenticated connection reaches no database and can write
        // nothing, so it has no guarantee to break.
        if !self.authenticated().is_ok_and(|current| current.local) {
            return None;
        }
        unsupported_transaction_guarantee(sql)
    }

    /// The user variables a `SET` statement assigns, and the rest of its
    /// list.
    ///
    /// `SET` takes a comma-separated list that may mix the two kinds, and
    /// each half has to reach the code that applies it: a list read as one
    /// user-variable assignment swallowed everything after the first comma,
    /// answered OK, and applied none of it.
    ///
    /// Each item keeps its ORIGINAL text. Rendering an expression back from
    /// a parsed form loses backslashes - `'C:\\temp'` came back as
    /// `'C:\temp'` and re-parsed with a tab in it - and the text is handed
    /// to a real SELECT, which parses it in this session's own mode.
    fn user_variable_assignments(sql: &str) -> Option<SetList> {
        let body = set_body(sql)?;
        let mut assignments = Vec::new();
        let mut settings = Vec::new();
        for item in split_top_level(body) {
            match user_variable_item(item) {
                Some(pair) => assignments.push(pair),
                None => settings.push(item.to_owned()),
            }
        }
        (!assignments.is_empty()).then_some((assignments, settings))
    }

    /// Evaluates each assignment in order - a later one reads an earlier one -
    /// and records the value it answered.
    async fn assign_user_variables(
        &self,
        assignments: Vec<(String, String)>,
    ) -> Result<(), QueryError> {
        // sql_select_limit caps what a top-level SELECT returns, and the
        // SELECT below is this connection's own machinery, not one the
        // client asked for. Under `sql_select_limit = 0` it returned no
        // rows at all and every assignment stored NULL.
        let suspended = self
            .session
            .lock()
            .map_err(|error| QueryError::Internal(error.to_string()))?
            .sql_select_limit
            .take();
        let outcome = self.assign_each_user_variable(assignments).await;
        if suspended.is_some() {
            self.session
                .lock()
                .map_err(|error| QueryError::Internal(error.to_string()))?
                .sql_select_limit = suspended;
        }
        outcome
    }

    async fn assign_each_user_variable(
        &self,
        assignments: Vec<(String, String)>,
    ) -> Result<(), QueryError> {
        for (name, expression) in assignments {
            let output = Backend::execute(self, &format!("SELECT {expression}")).await?;
            let field = output.fields.into_iter().next();
            let data_type = field.as_ref().and_then(|field| field.data_type);
            let value = output
                .rows
                .into_values()
                .into_iter()
                .next()
                .and_then(|row| row.into_iter().next())
                .unwrap_or(Value::Null);
            if let Some((_, message)) = field.and_then(|field| below_zero(&field, &value)) {
                return Err(QueryError::Rejected {
                    rejection: SqlRejection::OutOfRange,
                    message,
                });
            }
            let mut session = self
                .session
                .lock()
                .map_err(|error| QueryError::Internal(error.to_string()))?;
            let mut variables = (*session.user_variables).clone();
            variables.insert(name, user_variable_literal(value, data_type));
            session.user_variables = std::sync::Arc::new(variables);
        }
        Ok(())
    }

    /// Clock and SQL mode assignments evaluate expressions against the
    /// current session before applying their normal range and mode checks.
    async fn evaluate_session_command(&self, sql: &str) -> Result<(), (ErrorKind, String)> {
        let refused = |message: String| (session_command_error_kind(&message), message);
        // Out of time or memory, or killed: that has a number of its own.
        // Whatever else is wrong with the value is the assignment's error.
        let failed = |error: QueryError| match &error {
            QueryError::Rejected {
                rejection:
                    SqlRejection::TimedOut | SqlRejection::Killed | SqlRejection::PlanningMemory,
                ..
            } => (error_kind(&error), error.to_string()),
            _ => refused(error.to_string()),
        };
        let command = sql.trim().trim_end_matches(';').trim();
        if let Some((target, expression)) = command.split_once('=') {
            let target = normalized_command(target);
            let variable = target
                .trim_start_matches("set ")
                .trim_start_matches("session ")
                .trim_start_matches("local ")
                .trim_start_matches("@@session.")
                .trim_start_matches("@@");
            let bare_mode = variable == "sql_mode"
                && expression
                    .trim()
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_');
            if matches!(variable, "timestamp" | "sql_mode")
                && !expression.trim().eq_ignore_ascii_case("default")
                && !bare_mode
            {
                let session = self
                    .session
                    .lock()
                    .map_err(|error| refused(error.to_string()))?
                    .clone();
                let mode = pintail_sql::ParseMode::from_sql_mode(&session.sql_mode);
                let select = self
                    .read_ahead(expression, move |expression| {
                        pintail_sql::with_parse_mode(mode, || {
                            session_expression::select(expression, &session)
                        })
                    })
                    .await
                    .map_err(failed)?
                    .map_err(refused)?;
                let output = Backend::execute(self, &select).await.map_err(failed)?;
                if output.fields.len() != 1 || output.rows.len() != 1 {
                    return Err(refused(format!(
                        "{variable} assignment requires one scalar value"
                    )));
                }
                let data_type = output.fields[0].data_type;
                let value = output
                    .rows
                    .into_values()
                    .into_iter()
                    .next()
                    .and_then(|row| row.into_iter().next())
                    .unwrap_or(Value::Null);
                let literal = match value {
                    Value::Float64(number) => {
                        sqlparser::ast::Value::Number(number.get().to_string(), false)
                    }
                    value => user_variable_literal(value, data_type),
                };
                return self
                    .apply_session_command(&format!("SET {variable} = {literal}"))
                    .map_err(refused);
            }
        }
        self.apply_session_command(sql).map_err(refused)
    }

    /// Applies one `SET`/`SET NAMES` session command, or reports why it
    /// cannot be honored.
    // One arm per session command; splitting hides the correspondence.
    #[allow(clippy::too_many_lines)]
    fn apply_session_command(&self, sql: &str) -> Result<(), String> {
        let command = sql.trim().trim_end_matches(';').trim();
        let lowered = command.to_ascii_lowercase();
        let mut session = self.session.lock().map_err(|error| error.to_string())?;
        if let Some(rest) = lowered.strip_prefix("set names ") {
            // SET NAMES replaces the handshake-negotiated collation: with
            // the named one, or with the charset's default, as MySQL does.
            // Literal comparisons collate under it.
            let (names, following) = rest.split_once(',').map_or((rest, None), |(names, _)| {
                // Preserve case in subsequent setting values, including zones.
                (
                    names,
                    command.split_once(',').map(|(_, setting)| setting.trim()),
                )
            });
            if following.is_some_and(str::is_empty) {
                return Err("You have an error in your SQL syntax after SET NAMES".to_owned());
            }
            let (charset, collation) = set_names_target(names)?;
            session.charset_client.clone_from(&charset);
            session.charset_connection.clone_from(&charset);
            session.charset_results = charset;
            session.collation_connection = collation;
            session.charset_byte = collation_byte(collation, &session.charset_connection);
            session.track_charsets();
            drop(session);
            return following.map_or(Ok(()), |setting| {
                self.apply_session_command(&format!("SET {setting}"))
            });
        }
        if let Some(rest) = lowered
            .strip_prefix("set character set ")
            .or_else(|| lowered.strip_prefix("set charset "))
        {
            let (charset, _) = set_names_target(rest)?;
            session.charset_client.clone_from(&charset);
            session.charset_results = charset;
            "utf8mb4".clone_into(&mut session.charset_connection);
            session.collation_connection = "utf8mb4_0900_ai_ci";
            session.charset_byte = 255;
            session.track_charsets();
            return Ok(());
        }
        if let Some(rest) = lowered.strip_prefix("kill ") {
            return apply_kill_command(rest);
        }
        let assignment = lowered.strip_prefix("set ").map(|rest| {
            rest.trim_start_matches("session ")
                .trim_start_matches("local ")
        });
        let Some(assignment) = assignment else {
            return Ok(());
        };
        let Some((name, _)) = assignment.split_once('=') else {
            return Ok(());
        };
        let name = name
            .trim()
            .trim_start_matches("@@session.")
            .trim_start_matches("@@");
        // Values come from the ORIGINAL text to preserve case (zone names).
        let value = command
            .split_once('=')
            .map_or("", |(_, value)| value)
            .trim()
            .trim_matches(['\'', '"'])
            .to_owned();
        // A user variable on the right is the value it holds, so a setting saved
        // with SET @saved = @@name can be put back.
        let value = match value
            .strip_prefix('@')
            .filter(|name| !name.starts_with('@'))
        {
            Some(variable) => match session.user_variables.get(&variable.to_ascii_lowercase()) {
                // A DECIMAL or double variable (its literal has a point or an
                // exponent) is refused by every setting but the ones `MySQL`
                // holds as doubles, and `timestamp`, which takes fractional
                // seconds.
                Some(sqlparser::ast::Value::Number(text, _))
                    if !matches!(
                        name,
                        "timestamp" | "long_query_time" | "secondary_engine_cost_threshold"
                    ) && text.contains(['.', 'e', 'E']) =>
                {
                    return Err(format!("Incorrect argument type to variable '{name}'"));
                }
                Some(
                    sqlparser::ast::Value::Number(text, _)
                    | sqlparser::ast::Value::SingleQuotedString(text),
                ) => text.clone(),
                _ => String::new(),
            },
            None => value,
        };
        match name {
            "timestamp" => {
                let raw = command.split_once('=').map_or("", |(_, rhs)| rhs).trim();
                let quoted = raw.starts_with(['\'', '"'])
                    || raw.strip_prefix('@').is_some_and(|variable| {
                        matches!(
                            session.user_variables.get(&variable.to_ascii_lowercase()),
                            Some(sqlparser::ast::Value::SingleQuotedString(_))
                        )
                    });
                if quoted {
                    return Err("Incorrect argument type to variable 'timestamp'".to_owned());
                }
                let micros = if value.eq_ignore_ascii_case("default") {
                    0
                } else {
                    pintail_types::parse_decimal_rounded(&value, 6).ok_or_else(|| {
                        "Incorrect argument type to variable 'timestamp'".to_owned()
                    })?
                };
                session.timestamp_micros = if micros <= 0 {
                    None
                } else if (1_000_000..=2_147_483_647_000_000).contains(&micros) {
                    Some(i64::try_from(micros).expect("timestamp is bounded"))
                } else {
                    return Err(format!(
                        "Variable 'timestamp' can't be set to the value of '{value}'"
                    ));
                };
                Ok(())
            }
            "time_zone" => {
                // The global zone, or DEFAULT, is the zone a new session starts in.
                let value = if value.eq_ignore_ascii_case("@@global.time_zone")
                    || value.eq_ignore_ascii_case("default")
                {
                    self.fresh_session().time_zone
                } else {
                    value
                };
                if pintail_exec::set_session_time_zone(Some(&value)) {
                    let _ = pintail_exec::set_session_time_zone(None);
                    session.time_zone = value;
                    session.track_variable("time_zone");
                    Ok(())
                } else {
                    Err(format!("Unknown or incorrect time zone: '{value}'"))
                }
            }
            "sql_mode" => {
                let raw = command.split_once('=').map_or("", |(_, rhs)| rhs).trim();
                let value = if raw.eq_ignore_ascii_case("default")
                    || raw.eq_ignore_ascii_case("@@global.sql_mode")
                {
                    self.default_sql_mode.clone()
                } else {
                    value
                };
                reject_unsupported_sql_modes(&value)?;
                session.sql_mode = expanded_sql_mode(&value);
                Ok(())
            }
            name @ ("character_set_client"
            | "character_set_connection"
            | "character_set_results") => {
                let charset = value.to_ascii_lowercase();
                if name == "character_set_connection"
                    && let Some(encoding) = pintail_types::CharacterSet::from_name(&charset)
                {
                    session.charset_connection = charset;
                    session.collation_connection = encoding.default_collation();
                    session.charset_byte =
                        collation_byte(session.collation_connection, &session.charset_connection);
                    session.track_variable(name);
                    return Ok(());
                }
                if matches!(
                    charset.as_str(),
                    "utf8"
                        | "utf8mb3"
                        | "utf8mb4"
                        | "binary"
                        | "latin1"
                        | "latin2"
                        | "tis620"
                        | "koi8r"
                ) || (name == "character_set_results" && charset == "null")
                {
                    match name {
                        "character_set_client" => session.charset_client = charset,
                        "character_set_connection" => session.charset_connection = charset,
                        "character_set_results" => session.charset_results = charset,
                        _ => unreachable!(),
                    }
                    session.track_variable(name);
                    Ok(())
                } else {
                    Err(format!("Unknown character set: '{value}'"))
                }
            }
            "collation_connection" => {
                let collation = connection_collation(&value)?;
                session.collation_connection = collation;
                // A collation belongs to one character set. Changing it also
                // changes how new connection literals are converted to bytes.
                let charset = value
                    .split('_')
                    .next()
                    .unwrap_or(&value)
                    .to_ascii_lowercase();
                session.charset_connection = if charset == "utf8" {
                    "utf8mb3".to_owned()
                } else {
                    charset
                };
                session.charset_byte = collation_byte(collation, &session.charset_connection);
                session.track_variable("character_set_connection");
                Ok(())
            }
            "windowing_use_high_precision" => {
                session.window_high_precision = match value.to_ascii_lowercase().as_str() {
                    "on" | "1" | "default" => true,
                    "off" | "0" => false,
                    _ => {
                        return Err(format!(
                            "Variable 'windowing_use_high_precision' can't be set to the value of '{value}'"
                        ));
                    }
                };
                Ok(())
            }
            "session_track_system_variables" => {
                session.tracked_system_variables = value.to_ascii_lowercase();
                Ok(())
            }
            // A session holds the packet limit the server gave it.
            "max_allowed_packet" => Err(
                "SESSION variable 'max_allowed_packet' is read-only. Use SET GLOBAL to assign the value"
                    .to_owned(),
            ),
            "group_concat_max_len" => {
                let limit = value
                    .parse::<u64>()
                    .ok()
                    .and_then(|limit| usize::try_from(limit).ok())
                    .ok_or_else(|| "group_concat_max_len must be an unsigned integer".to_owned())?;
                session.group_concat_max_len = limit.max(4);
                Ok(())
            }
            "div_precision_increment" => {
                let increment = value
                    .parse::<u8>()
                    .ok()
                    .filter(|increment| *increment <= 30)
                    .ok_or_else(|| {
                        format!("Variable 'div_precision_increment' can't be set to the value of '{value}'")
                    })?;
                session.div_precision_increment = increment;
                Ok(())
            }
            "cte_max_recursion_depth" => {
                let limit = value
                    .parse::<u64>()
                    .map_err(|_| "cte_max_recursion_depth must be a positive integer".to_owned())?;
                if !(1..=1_000_000).contains(&limit) {
                    return Err("cte_max_recursion_depth must be between 1 and 1000000".to_owned());
                }
                session.cte_max_recursion_depth = limit;
                Ok(())
            }
            "max_execution_time" => {
                let limit = value.parse::<u64>().map_err(|_| {
                    "max_execution_time must be an unsigned millisecond count".to_owned()
                })?;
                if limit > u64::from(u32::MAX) {
                    return Err(format!(
                        "max_execution_time must be between 0 and {}",
                        u32::MAX
                    ));
                }
                session.max_execution_time_ms = limit;
                Ok(())
            }
            // BI drivers set this to cap what a statement returns (a JDBC
            // setMaxRows); DEFAULT, or the largest value, removes the cap.
            "sql_select_limit" => {
                if value.eq_ignore_ascii_case("default") {
                    session.sql_select_limit = None;
                    return Ok(());
                }
                let limit = value.trim().parse::<u64>().map_err(|_| {
                    format!("Variable 'sql_select_limit' can't be set to the value of '{value}'")
                })?;
                session.sql_select_limit = (limit < u64::MAX).then_some(limit);
                Ok(())
            }
            "lc_time_names" => {
                let value = if value.eq_ignore_ascii_case("default") {
                    "en_US"
                } else {
                    &value
                };
                session.calendar_locale = pintail_exec::calendar_locale_name(value)
                    .ok_or_else(|| format!("Unknown locale: '{value}'"))?;
                Ok(())
            }
            "default_week_format" => {
                let raw = command.split_once('=').map_or("", |(_, rhs)| rhs).trim();
                let quoted = raw.starts_with(['\'', '"'])
                    || raw.strip_prefix('@').is_some_and(|variable| {
                        matches!(
                            session.user_variables.get(&variable.to_ascii_lowercase()),
                            Some(sqlparser::ast::Value::SingleQuotedString(_))
                        )
                    });
                let mode = if value.eq_ignore_ascii_case("default")
                    || value.eq_ignore_ascii_case("@@global.default_week_format")
                {
                    0
                } else if quoted {
                    return Err(
                        "Incorrect argument type to variable 'default_week_format'".to_owned()
                    );
                } else {
                    value.parse::<i128>().map_err(|_| {
                        "Incorrect argument type to variable 'default_week_format'".to_owned()
                    })?
                };
                session.default_week_format =
                    u8::try_from(mode.clamp(0, 7)).expect("week mode is bounded");
                Ok(())
            }
            // Everything else keeps the accepted-no-op compatibility
            // behavior (isolation levels, probes, and autocommit on a
            // replicated database - a local one refuses it before reaching
            // here, see `unsupported_transaction_guarantee`).
            _ => Ok(()),
        }
    }
}

/// A `SET` list split in two: the user variables it assigns, and the items
/// that are session settings for [`Handler::apply_session_command`].
type SetList = (Vec<(String, String)>, Vec<String>);

/// Everything after the leading `SET` of a `SET` statement, or `None` when
/// the statement is not one.
fn set_body(sql: &str) -> Option<&str> {
    let body = sql.trim().trim_end_matches(';').trim();
    body.get(..3)
        .filter(|head| head.eq_ignore_ascii_case("set"))
        .map(|_| body[3..].trim_start())
        .filter(|rest| !rest.is_empty())
}

/// Splits a `SET` list at its own commas. A comma inside a string, an
/// identifier or a call's arguments belongs to an expression, not to the
/// list, so `SET @a = CONCAT('x, y', 'z'), @b = 2` is two items.
fn split_top_level(body: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut depth = 0_u32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut start = 0;
    for (index, character) in body.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some(open) => match character {
                '\\' if open != '`' => escaped = true,
                _ if character == open => quote = None,
                _ => {}
            },
            None => match character {
                '\'' | '"' | '`' => quote = Some(character),
                '(' => depth += 1,
                ')' => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    items.push(body[start..index].trim());
                    start = index + character.len_utf8();
                }
                _ => {}
            },
        }
    }
    items.push(body[start..].trim());
    items
}

/// One `@name = expression` item of a `SET` list, read from its text. The
/// expression is checked when it is evaluated, so this only has to find
/// where the name ends. `:=` is `MySQL`'s other spelling of the assignment.
fn user_variable_item(item: &str) -> Option<(String, String)> {
    let rest = item
        .strip_prefix('@')
        .filter(|rest| !rest.starts_with('@'))?;
    let name_end = rest
        .find(|character: char| {
            !(character.is_ascii_alphanumeric() || matches!(character, '_' | '$' | '.'))
        })
        .unwrap_or(rest.len());
    let (name, rest) = rest.split_at(name_end);
    let rest = rest.trim_start();
    let expression = rest
        .strip_prefix(":=")
        .or_else(|| rest.strip_prefix('='))?
        .trim();
    (!name.is_empty() && !expression.is_empty())
        .then(|| (name.to_ascii_lowercase(), expression.to_owned()))
}

/// The literal a user variable keeps for a value: a query reading it binds
/// as if this had been written in its place, so a DECIMAL stays exact and a
/// double stays a double. The literal is the variable's type as well as its
/// value - an integer has no point, a DECIMAL always has one (a whole
/// DECIMAL is written `2.`, which `MySQL` and Pintail read as DECIMAL), a
/// double has an exponent - so a copy keeps the type, and `EXECUTE ...
/// USING` can tell a DECIMAL from an integer of the same value. Every
/// writer (SET, `:=`, SELECT ... INTO) stores through here; GET DIAGNOSTICS
/// stores integers and text.
fn user_variable_literal(value: Value, data_type: Option<DataType>) -> sqlparser::ast::Value {
    use sqlparser::ast::Value as Literal;
    let decimal = |text: String| {
        if text.contains('.') {
            text
        } else {
            format!("{text}.")
        }
    };
    match value {
        Value::Null => Literal::Null,
        Value::Boolean(flag) if matches!(data_type, Some(DataType::Decimal { .. })) => {
            Literal::Number(decimal(u8::from(flag).to_string()), false)
        }
        Value::Boolean(flag) => Literal::Number(u8::from(flag).to_string(), false),
        // A whole number typed DECIMAL is a DECIMAL.
        Value::Int64(number) if matches!(data_type, Some(DataType::Decimal { .. })) => {
            Literal::Number(decimal(number.to_string()), false)
        }
        Value::UInt64(number) if matches!(data_type, Some(DataType::Decimal { .. })) => {
            Literal::Number(decimal(number.to_string()), false)
        }
        Value::Int64(number) => Literal::Number(number.to_string(), false),
        Value::UInt64(number) => Literal::Number(number.to_string(), false),
        Value::Float64(number) => {
            let text = number.mysql_text();
            Literal::Number(
                if text.contains(['e', 'E']) {
                    text
                } else {
                    format!("{text}e0")
                },
                false,
            )
        }
        Value::DecimalAverage(average) => Literal::Number(decimal(average.label), false),
        Value::Utf8(text) if matches!(data_type, Some(DataType::Decimal { .. })) => {
            Literal::Number(decimal(text), false)
        }
        Value::Utf8(text) | Value::Enum { label: text, .. } => Literal::SingleQuotedString(text),
        Value::Binary(bytes) => {
            Literal::HexStringLiteral(bytes.iter().fold(String::new(), |mut hex, byte| {
                use std::fmt::Write as _;
                let _ = write!(hex, "{byte:02X}");
                hex
            }))
        }
    }
}

/// The charset and connection collation `SET NAMES charset [COLLATE name]`
/// asks for. Without `COLLATE` the charset's default applies, as in `MySQL`.
fn set_names_target(rest: &str) -> Result<(String, &'static str), String> {
    if rest.trim().eq_ignore_ascii_case("default") {
        return Ok(("utf8mb4".to_owned(), "utf8mb4_0900_ai_ci"));
    }
    let mut words = rest
        .split_whitespace()
        .map(|word| word.trim_matches(['\'', '"', '`']));
    let charset = words.next().unwrap_or("").to_owned();
    let default = match charset.as_str() {
        "utf8mb4" => "utf8mb4_0900_ai_ci",
        "latin1" => "latin1_swedish_ci",
        "koi8r" => "koi8r_general_ci",
        "latin2" => "latin2_general_ci",
        "tis620" => "tis620_thai_ci",
        "utf8" | "utf8mb3" => "utf8mb4_general_ci",
        "binary" => "utf8mb4_bin",
        _ => return Err(format!("Unknown character set: '{charset}'")),
    };
    match (words.next(), words.next(), words.next()) {
        (None, _, _) => Ok((charset, default)),
        (Some("collate"), Some(name), None) => {
            let collation = connection_collation(name)?;
            if ["latin1", "latin2", "tis620", "koi8r"]
                .iter()
                .any(|name| (charset == *name) != collation.starts_with(&format!("{name}_")))
            {
                return Err(format!(
                    "COLLATION '{name}' is not valid for CHARACTER SET '{charset}'"
                ));
            }
            Ok((charset, collation))
        }
        _ => Err(format!(
            "You have an error in your SQL syntax near 'SET NAMES {rest}'"
        )),
    }
}

/// A connection collation Pintail implements. One it does not is refused,
/// not replaced by one that compares differently: a wrong answer is worse
/// than a refusal. `utf8mb3` names mean their `utf8mb4` counterparts.
fn connection_collation(name: &str) -> Result<&'static str, String> {
    let name = name
        .trim()
        .trim_matches(['\'', '"', '`'])
        .to_ascii_lowercase();
    let widened = name
        .strip_prefix("utf8mb3_")
        .or_else(|| name.strip_prefix("utf8_"))
        .map_or_else(|| name.clone(), |rest| format!("utf8mb4_{rest}"));
    match pintail_exec::collation::Collation::from_mysql_name(&widened) {
        Some(collation) if !matches!(collation, pintail_exec::collation::Collation::Json) => {
            Ok(collation.mysql_name())
        }
        _ => Err(format!("Unknown collation: '{name}'")),
    }
}

/// The collation id stamped on text results for a connection collation.
fn collation_byte(collation: &str, charset: &str) -> u16 {
    match (charset, collation) {
        ("tis620", "tis620_bin") => 89,
        ("tis620", _) => 18,
        ("latin2", "latin2_bin") => 77,
        ("latin2", _) => 9,
        ("koi8r", "koi8r_bin") => 74,
        ("koi8r", _) => 7,
        ("latin1", "latin1_bin") => 47,
        ("latin1", _) => 8,
        ("binary", _) => 63,
        ("utf8" | "utf8mb3", _) => 33,
        (_, "utf8mb4_general_ci") => 45,
        (_, "utf8mb4_bin") => 46,
        (_, "utf8mb4_unicode_ci") => 224,
        (_, "utf8mb4_0900_as_cs") => 278,
        _ => 255,
    }
}

/// The version string clients see: the deployed release when the image
/// says which one it is (`PINTAIL_BUILD_VERSION`, set by the compose
/// file from the image tag), else the crate version. A customer had to
/// verify rc1-rc3 were live purely by behavior because every build
/// reported 8.4.0-pintail-0.1.0.
fn reported_server_version() -> String {
    std::env::var("PINTAIL_BUILD_VERSION").map_or_else(
        |_| format!("8.4.0-pintail-{}", env!("CARGO_PKG_VERSION")),
        |build| format!("8.4.0-pintail-{build}"),
    )
}

#[async_trait]
impl Handler for Backend {
    fn take_session_changes(&mut self) -> Vec<(String, String)> {
        self.session
            .lock()
            .map(|mut session| std::mem::take(&mut session.pending_variable_changes))
            .unwrap_or_default()
    }

    fn server_version(&self) -> String {
        reported_server_version()
    }

    fn connection_id(&self) -> u32 {
        self.connection_id
    }

    // caching_sha2_password's fast-auth path (a single round trip against a
    // cached verifier) is what wire_key_is_valid implements; the full
    // RSA-key-exchange path a fresh connection can fall back to is not.
    // mysql_native_password needs no such fallback and every MySQL client
    // library speaks it, so it is the safer plugin to advertise even though
    // the previous implementation defaulted to caching_sha2_password.
    fn auth_plugin(&self) -> &'static str {
        "mysql_native_password"
    }

    async fn authenticate(&mut self, response: &HandshakeResponse, scramble: &[u8]) -> bool {
        // The charset byte names the collation the client will assume for
        // otherwise-unconstrained text; MySQL collates two-literal
        // comparisons under it, so Pintail must too. Ids from MySQL's
        // information_schema.collations: general_ci 45, bin 46, unicode_ci
        // 224, 0900_ai_ci 255. Anything unrecognized keeps the server
        // default. unicode_ci is its own collation: approximating it by
        // general_ci answered 'ß' = 'ss' and 'Æ' = 'ae' wrongly for every
        // client whose driver opens connections as unicode_ci.
        let collation = match response.character_set {
            45 => Some("utf8mb4_general_ci"),
            224 => Some("utf8mb4_unicode_ci"),
            46 => Some("utf8mb4_bin"),
            255 => Some("utf8mb4_0900_ai_ci"),
            _ => None,
        };
        if let Ok(mut session) = self.session.lock() {
            if response
                .capabilities
                .contains(CapabilityFlags::CLIENT_IGNORE_SPACE)
            {
                session.sql_mode.push_str(",IGNORE_SPACE");
            }
            if let Some(collation) = collation {
                session.collation_connection = collation;
            }
            if matches!(response.character_set, 33 | 45 | 46 | 63 | 224 | 255) {
                session.charset_byte = u16::from(response.character_set);
            }
        }
        // Off the runtime thread: the lookup opens the metadata store and may
        // write to it, and a wait there must not stall every other
        // connection the same worker is serving.
        let metadata_path = self.metadata_path.clone();
        let client_ip = self.client_ip.clone();
        let username = response.username.clone();
        let auth_response = response.auth_response.clone();
        let salt = scramble.to_vec();
        let verified = tokio::task::spawn_blocking(move || {
            verify_wire_key_at(
                &metadata_path,
                client_ip.as_deref(),
                &username,
                &salt,
                &auth_response,
                None,
            )
        })
        .await;
        let Ok(Ok(Some(authenticated))) = verified else {
            return false;
        };
        let stored = match self.authentication.lock() {
            Ok(mut current) => {
                *current = Some(authenticated);
                true
            }
            Err(_) => false,
        };
        if stored {
            self.start_in_source_zone();
        }
        stored
    }

    fn full_auth_public_key(&self) -> Option<Vec<u8>> {
        FULL_AUTH_RSA.as_ref().map(|(_, pem)| pem.clone())
    }

    fn decrypt_full_auth_password(&self, encrypted: &[u8]) -> Option<Vec<u8>> {
        let (private, _) = FULL_AUTH_RSA.as_ref()?;
        // OAEP with SHA-1, as MySQL's clients pad toward the key; blinded
        // with fresh randomness on every call.
        private.oaep_decrypt::<Sha1>(encrypted).ok()
    }

    fn authenticate_cleartext(&mut self, username: &[u8], password: &[u8]) -> bool {
        self.authenticate_wire_cleartext(username, password)
            .unwrap_or(false)
    }

    fn first_statement<'a>(&self, sql: &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
        let mode = self
            .session
            .lock()
            .ok()
            .map(|session| pintail_sql::ParseMode::from_sql_mode(&session.sql_mode))
            .unwrap_or_default();
        pintail_sql::first_statement(sql, mode)
    }

    async fn query(&mut self, sql: &[u8]) -> Response {
        let decoded = match self.decode_statement(sql) {
            Ok(decoded) => decoded,
            Err(message) => return Response::Error(ErrorKind::ErParseError, message),
        };
        let sql = decoded.as_ref();
        if let Ok(mut session) = self.session.lock()
            && let Some(result) = diagnostics::apply(sql, &mut session)
        {
            return match result {
                Ok(()) => Response::Ok(OkPacket::default(), String::new()),
                Err(message) => Response::Error(ErrorKind::ErParseError, message),
            };
        }
        let mode = self
            .session
            .lock()
            .map(|session| pintail_sql::ParseMode::from_sql_mode(&session.sql_mode))
            .unwrap_or_default();
        match self.read_command(sql, mode).await {
            Ok(None) => {}
            Ok(Some(Read::Prepared(command))) => return self.named_statement(command, mode).await,
            Ok(Some(Read::Into((query, targets)))) => {
                return diagnostics::select_into(self, &query, targets).await;
            }
            Err(error) => return Response::Error(error_kind(&error), error.to_string()),
        }
        if let Some((assignments, settings)) = Self::user_variable_assignments(sql) {
            if let Ok(mut session) = self.session.lock() {
                session.conditions.clear();
                session.condition_count = 0;
            }
            if let Err(error) = self.assign_user_variables(assignments).await {
                return Response::Error(error_kind(&error), error.to_string());
            }
            // The rest of the list is applied too, in order: a SET that mixes
            // a user variable with a session setting used to answer OK and
            // apply only the variable.
            for item in settings {
                let statement = format!("SET {item}");
                if let Some(rejection) = self.transaction_guarantee_rejection(&statement) {
                    return Response::Error(ErrorKind::ErSyntaxError, rejection.to_owned());
                }
                if let Err(error) = self.apply_session_command(&statement) {
                    return Response::Error(session_command_error_kind(&error), error);
                }
            }
            if let Ok(mut session) = self.session.lock() {
                session.row_count = 0;
            }
            return Response::Ok(OkPacket::default(), String::new());
        }
        if is_session_command(sql) {
            if let Some(rejection) = self.transaction_guarantee_rejection(sql) {
                return Response::Error(ErrorKind::ErSyntaxError, rejection.to_owned());
            }
            return match self.evaluate_session_command(sql).await {
                Ok(()) => {
                    if let Ok(mut session) = self.session.lock() {
                        session.row_count = 0;
                        session.conditions.clear();
                        session.condition_count = 0;
                    }
                    Response::Ok(OkPacket::default(), String::new())
                }
                Err((kind, error)) => Response::Error(kind, error),
            };
        }
        self.text_answer(sql, None, sql).await
    }

    async fn prepare(&mut self, sql: &[u8]) -> Result<PreparedStatement, (ErrorKind, String)> {
        let decoded = self
            .decode_statement(sql)
            .map_err(|message| (ErrorKind::ErParseError, message))?;
        let sql = decoded.as_ref();
        if let Some(refusal) = self.prepared_statement_refusal(sql.len()) {
            record_prepared_refused();
            return Err((ErrorKind::ErMaxPreparedStmtCountReached, refusal));
        }
        let parse_mode = self
            .session
            .lock()
            .map(|session| pintail_sql::ParseMode::from_sql_mode(&session.sql_mode))
            .map_err(|error| (ErrorKind::ErUnknownError, error.to_string()))?;
        let (parameters, preview, limit_parameters, integer_cast_parameters, parameter_columns) =
            self.read_ahead(sql, move |sql| {
                pintail_sql::with_parse_mode(parse_mode, || {
                    let pagination = pagination_placeholders(sql);
                    (
                        pagination.len(),
                        substitute_parameters(sql, &preview_literals(&pagination)),
                        pagination,
                        integer_cast_parameters(sql),
                        parameter_columns(sql),
                    )
                })
            })
            .await
            .map_err(|error| (error_kind(&error), error.to_string()))?;
        let preview = preview.map_err(|error| (ErrorKind::ErParseError, error))?;
        let variables = {
            let mut session = self
                .session
                .lock()
                .map_err(|error| (ErrorKind::ErUnknownError, error.to_string()))?;
            // Preparing plans the statement for its columns; it runs nothing.
            session.describing = true;
            session.user_variables.clone()
        };
        let output = Backend::execute(self, &preview).await;
        // Preparing describes the result without committing expression assignments.
        {
            let mut session = self
                .session
                .lock()
                .map_err(|error| (ErrorKind::ErUnknownError, error.to_string()))?;
            session.describing = false;
            session.user_variables = variables;
        }
        let output = output.map_err(|error| (error_kind(&error), error.to_string()))?;
        let statement_id = self.next_statement_id;
        self.next_statement_id = self.next_statement_id.wrapping_add(1).max(1);
        self.prepared_bytes = self.prepared_bytes.saturating_add(sql.len());
        let counts: Vec<bool> = limit_parameters;
        self.prepared.insert(
            statement_id,
            Prepared {
                parse_mode,
                sql: sql.to_owned(),
                parameters,
                parameter_types: None,
                used_long_data: false,
                limit_parameters: counts.clone(),
                integer_cast_parameters,
                parameter_columns,
                nullable: output.fields.iter().map(|field| field.nullable).collect(),
            },
        );
        let (group_concat_max_len, charset, negotiated) =
            self.session_snapshot().ok_or_else(|| {
                (
                    ErrorKind::ErUnknownError,
                    "session state is unavailable".to_owned(),
                )
            })?;
        let params = (0..parameters)
            .map(|index| {
                let mut column = Column::new(
                    format!("param_{}", index + 1),
                    ColumnType::MysqlTypeVarString,
                );
                // A client may send a number as the type declared here, and
                // as a DOUBLE where that is none, which a LIMIT refuses.
                if counts.get(index) == Some(&true) {
                    column.coltype = ColumnType::MysqlTypeLonglong;
                    column.colflags = ColumnFlags::UNSIGNED_FLAG | ColumnFlags::BINARY_FLAG;
                    column.column_length = 21;
                    column.character_set = 63;
                    return column;
                }
                column.column_length = 1024;
                column.character_set = mysql_text_character_set(&charset, negotiated);
                column
            })
            .collect::<Vec<_>>();
        let columns = output
            .fields
            .iter()
            .map(|field| mysql_column(field, group_concat_max_len, &charset, negotiated))
            .collect::<Vec<_>>();
        Ok(PreparedStatement {
            id: statement_id,
            parameters: params,
            columns,
        })
    }

    async fn execute(&mut self, id: u32, body: &[u8]) -> Response {
        let Some(statement) = self.prepared.get(&id).cloned() else {
            return Response::Error(
                ErrorKind::ErUnknownStmtHandler,
                "unknown prepared statement".to_owned(),
            );
        };
        if statement.used_long_data {
            return Response::Error(
                ErrorKind::ErWrongArguments,
                "COM_STMT_SEND_LONG_DATA is not supported".to_owned(),
            );
        }
        let Some((values, types)) = decode_execute_parameters(
            body,
            statement.parameters,
            statement.parameter_types.as_deref(),
        ) else {
            return Response::Error(
                ErrorKind::ErWrongArguments,
                "malformed EXECUTE parameters".to_owned(),
            );
        };
        if let Some(entry) = self.prepared.get_mut(&id) {
            entry.parameter_types = Some(types.clone());
        }
        let client_charset = self.client_single_byte_charset().unwrap_or(None);
        let literals = match values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                execute_literal(
                    &statement,
                    index,
                    value,
                    types[index].column_type,
                    client_charset.filter(|_| matches!(types[index].column_type, 15 | 253 | 254)),
                )
            })
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(literals) => literals,
            Err(error) => return Response::Error(ErrorKind::ErWrongArguments, error),
        };
        let query = match pintail_sql::with_parse_mode(statement.parse_mode, || {
            substitute_parameters(&statement.sql, &literals)
        }) {
            Ok(query) => query,
            Err(error) => return Response::Error(ErrorKind::ErWrongArguments, error),
        };
        let Some((group_concat_max_len, charset, negotiated)) = self.session_snapshot() else {
            return Response::Error(
                ErrorKind::ErUnknownError,
                "session state is unavailable".to_owned(),
            );
        };
        let encoded_limit = self.query_memory_limit;
        let sql = statement.sql.clone();
        let parse_mode = statement.parse_mode;
        let stream = StreamRequest {
            encoding: WireEncoding {
                group_concat_max_len,
                charset: charset.clone(),
                negotiated,
                binary: true,
            },
            describe: Some(parameter_description(&statement, &values)),
        };
        self.wire_answer(&query, Some(parse_mode), stream, &sql, move |result| {
            let result = result.map(|mut output| {
                describe_parameters(&mut output.fields, &statement, &values);
                output
            });
            query_output_to_response(
                result,
                group_concat_max_len,
                &charset,
                negotiated,
                true,
                encoded_limit,
            )
        })
        .await
    }

    async fn finish_stream(&mut self, delivered: bool) {
        let pending = self
            .pending_stream
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        let Some(pending) = pending else {
            return;
        };
        let PendingStream {
            worker,
            _running,
            cancel,
            recorded,
            started,
            sql,
        } = pending;
        // A stream nobody reads any more stops producing: its cancellation
        // fires, and its worker's next send finds the channel closed.
        let cancel = if delivered {
            Some(cancel)
        } else {
            drop(cancel);
            None
        };
        let settled = worker.await;
        if let Some(mut cancel) = cancel {
            cancel.disarm();
        }
        drop(_running);
        if let Ok(settled) = settled {
            self.settle(settled, recorded, started);
        }
        self.finish_trace(&sql);
    }

    async fn send_long_data(&mut self, statement: u32, _parameter: u16, _data: &[u8]) {
        if let Some(entry) = self.prepared.get_mut(&statement) {
            entry.used_long_data = true;
        }
    }

    async fn close_statement(&mut self, statement: u32) {
        if let Some(closed) = self.prepared.remove(&statement) {
            self.prepared_bytes = self.prepared_bytes.saturating_sub(closed.sql.len());
        }
    }

    async fn reset_statement(&mut self, statement: u32) -> bool {
        let Some(entry) = self.prepared.get_mut(&statement) else {
            return false;
        };
        entry.used_long_data = false;
        true
    }

    async fn reset_connection(&mut self) {
        let _ = self.reset_session_state();
    }

    async fn init_database(&mut self, database: &[u8]) -> Result<(), (ErrorKind, String)> {
        let database = std::str::from_utf8(database).map_err(|_| {
            (
                ErrorKind::ErBadDbError,
                "database name is not valid UTF-8".to_owned(),
            )
        })?;
        let authenticated = self.authenticated().map_err(|_| {
            (
                ErrorKind::ErAccessDeniedError,
                "authentication required".to_owned(),
            )
        })?;
        if authenticated.database_name.eq_ignore_ascii_case(database)
            || database.eq_ignore_ascii_case("information_schema")
        {
            Ok(())
        } else {
            Err((
                ErrorKind::ErDbaccessDeniedError,
                "API key is scoped to another database".to_owned(),
            ))
        }
    }

    async fn change_user(
        &mut self,
        username: &[u8],
        auth_response: &[u8],
        database: &[u8],
    ) -> bool {
        let salt = self.salt;
        let Ok(Some(authenticated)) =
            self.verify_wire_key(username, &salt, auth_response, Some(database))
        else {
            return false;
        };
        if self.reset_session_state().is_err() {
            return false;
        }
        let Ok(mut current) = self.authentication.lock() else {
            return false;
        };
        *current = Some(authenticated);
        drop(current);
        self.start_in_source_zone();
        true
    }
}

/// Builds the response for one completed query, in whichever protocol the
/// command that asked for it uses: text for `COM_QUERY`, binary for
/// `COM_STMT_EXECUTE`.
/// Converts an executed query into wire packets.
///
/// The rows are encoded into a second, wire-ready copy of the result here,
/// after execution has released the query's memory tracker. `encoded_limit`
/// keeps that copy inside the same ceiling: a result whose encoded form
/// alone exceeds the per-query limit is refused with the error the tracker
/// would have raised, rather than being the one allocation the ceiling
/// never saw. Zero disables the bound.
fn query_output_to_response(
    result: Result<QueryOutput, QueryError>,
    group_concat_max_len: usize,
    charset: &str,
    negotiated: u16,
    binary: bool,
    encoded_limit: usize,
) -> Response {
    let output = match result {
        Ok(output) => output,
        Err(error) => return Response::Error(error_kind(&error), error.to_string()),
    };
    // A write answers with an OK packet carrying its affected-row count,
    // not an empty result set: clients read affected_rows from the OK
    // packet, and a zero-column result set would report "0 rows" for an
    // INSERT that changed three.
    if let Some(affected) = output.affected {
        return Response::Ok(
            OkPacket {
                affected_rows: affected,
                ..OkPacket::default()
            },
            String::new(),
        );
    }
    // Nothing is sent yet, so a column declared too narrow for one of its
    // values is declared again and the rows are encoded from the start.
    let mut fields = output.fields;
    loop {
        let columns = fields
            .iter()
            .map(|field| mysql_column(field, group_concat_max_len, charset, negotiated))
            .collect::<Vec<_>>();
        let mut rows = EncodedRows::with_capacity(output.rows.len());
        let encoded = encode_rows(
            &fields,
            &columns,
            &output.rows,
            binary,
            charset,
            &mut rows,
            |rows| {
                if encoded_limit > 0 && rows.resident_bytes() > encoded_limit {
                    return Err((
                        ErrorKind::ErUnknownError,
                        format!(
                            "query memory limit exceeded: the encoded result set alone is over \
                         {encoded_limit} bytes; narrow the projection or add a LIMIT"
                        ),
                    ));
                }
                Ok(())
            },
        );
        match encoded {
            Ok(()) => {
                return Response::Rows(Box::new(ResultSet {
                    columns,
                    rows,
                    binary,
                }));
            }
            Err(Unencoded::Stopped(kind, message)) => return Response::Error(kind, message),
            Err(Unencoded::Misfit { column, value }) => {
                if let Some((kind, message)) =
                    unsigned_refusal(&columns[column], &fields[column].name, &value)
                {
                    return Response::Error(kind, message);
                }
                let declared = fields[column]
                    .wire_column
                    .get_or_insert_with(|| columns[column].clone());
                widen(declared, &value);
            }
        }
    }
}

fn single_byte_charset(name: &str) -> Option<pintail_types::CharacterSet> {
    match name {
        "latin1" => Some(pintail_types::CharacterSet::Latin1),
        "koi8r" => Some(pintail_types::CharacterSet::Koi8R),
        "latin2" => Some(pintail_types::CharacterSet::Latin2),
        "tis620" => Some(pintail_types::CharacterSet::Tis620),
        _ => None,
    }
}

fn wire_text_value<'a>(
    value: &'a Value,
    field: &QueryField,
    charset: &str,
) -> std::borrow::Cow<'a, Value> {
    if let Some(charset) = single_byte_charset(result_charset_name(field, charset)) {
        let text = match value {
            // JSON is carried as text and leaves here as text, so it converts
            // into the connection's character set like any other text. Left
            // out, a document reached a latin1 client still in utf8mb4, and
            // the client read those bytes as latin1: `["ä"]` arrived as
            // `["Ã¤"]`, the same characters encoded a second time.
            Value::Utf8(text)
                if matches!(field.data_type, Some(DataType::Utf8 | DataType::Json)) =>
            {
                Some(text)
            }
            Value::Enum { label, .. } => Some(label),
            _ => None,
        };
        if let Some(text) = text {
            return std::borrow::Cow::Owned(Value::Binary(charset.encode(text)));
        }
    }
    std::borrow::Cow::Borrowed(value)
}

fn put_encoded_text_cell(row: &mut TextRow<'_>, cell: Cell<'_>, field: &QueryField, charset: &str) {
    let charset_name = charset;
    if let Some(charset) = single_byte_charset(result_charset_name(field, charset)) {
        match cell {
            Cell::Text(bytes)
                if matches!(field.data_type, Some(DataType::Utf8 | DataType::Json)) =>
            {
                let text = std::str::from_utf8(bytes).expect("text columns contain Unicode");
                row.bytes(&charset.encode(text));
                return;
            }
            Cell::Value(value) => {
                put_text_value(row, &wire_text_value(value, field, charset_name), field);
                return;
            }
            _ => {}
        }
    }
    put_text_cell(row, cell, field);
}

/// Encodes `rows` into `into` in the text or binary protocol, calling
/// `after_row` after each row - where a caller bounds what it holds, or
/// hands a chunk on - and stopping at the first error either returns.
fn encode_rows(
    fields: &[QueryField],
    columns: &[Column],
    rows: &ResultRows,
    binary: bool,
    charset: &str,
    into: &mut EncodedRows,
    mut after_row: impl FnMut(&mut EncodedRows) -> Result<(), (ErrorKind, String)>,
) -> Result<(), Unencoded> {
    let stopped = |(kind, message)| Unencoded::Stopped(kind, message);
    let mut cells = Vec::new();
    for source in rows.sources() {
        match source {
            RowSource::Values(values) => {
                for row in values {
                    if binary {
                        cells.clear();
                        for (index, (field, value)) in fields.iter().zip(row).enumerate() {
                            let encoded = wire_text_value(value, field, charset);
                            let cell = binary_column_value(&columns[index], &encoded);
                            cells.push(cell.map_err(|Misfit| Unencoded::Misfit {
                                column: index,
                                value: value.clone(),
                            })?);
                        }
                        into.push_binary_row(&cells);
                    } else {
                        let mut text = into.text_row();
                        for (column, (field, value)) in fields.iter().zip(row).enumerate() {
                            if !text_fits(field, &Cell::Value(value)) {
                                let value = value.clone();
                                return Err(Unencoded::Misfit { column, value });
                            }
                            let encoded = wire_text_value(value, field, charset);
                            put_text_value(&mut text, &encoded, field);
                        }
                    }
                    after_row(into).map_err(stopped)?;
                }
            }
            RowSource::Batch(batch) => {
                for row in batch.selection().selected_rows() {
                    if binary {
                        cells.clear();
                        for (index, (field, column)) in
                            fields.iter().zip(batch.columns()).enumerate()
                        {
                            let value = column.value_owned(row).unwrap_or(Value::Null);
                            let encoded = wire_text_value(&value, field, charset);
                            let cell = binary_column_value(&columns[index], &encoded);
                            cells.push(cell.map_err(|Misfit| Unencoded::Misfit {
                                column: index,
                                value: value.clone(),
                            })?);
                        }
                        into.push_binary_row(&cells);
                    } else {
                        let mut text = into.text_row();
                        for (index, (field, column)) in
                            fields.iter().zip(batch.columns()).enumerate()
                        {
                            let mut fits = true;
                            column.with_cell(row, |cell| {
                                fits = text_fits(field, &cell);
                                put_encoded_text_cell(&mut text, cell, field, charset);
                            });
                            if !fits {
                                return Err(Unencoded::Misfit {
                                    column: index,
                                    value: column.value_owned(row).unwrap_or(Value::Null),
                                });
                            }
                        }
                    }
                    after_row(into).map_err(stopped)?;
                }
            }
        }
    }
    Ok(())
}

/// Why rows could not be put into packets.
enum Unencoded {
    /// Column `column` was declared too narrow for `value`.
    Misfit { column: usize, value: Value },
    /// What `after_row` stopped them with.
    Stopped(ErrorKind, String),
}

/// Encoded bytes a streamed result gathers before handing them to the
/// connection: small enough that little waits in memory, large enough that
/// the writer is not woken for every row.
const STREAM_CHUNK_BYTES: usize = 256 * 1024;

/// Chunks a streamed result may have waiting for the socket. With the
/// chunk size, what a stream holds encoded at once.
const STREAM_CHUNKS: usize = 4;

/// How a wire statement's result is put into packets.
struct WireEncoding {
    group_concat_max_len: usize,
    charset: String,
    negotiated: u16,
    binary: bool,
}

/// Where a wire statement's rows go once its result streams: encoded on
/// the worker that produces them, then through a bounded channel to the
/// connection, which writes while the rest is produced.
struct WireSink {
    encoding: WireEncoding,
    /// Adjusts the fields before they are described: a prepared statement's
    /// parameters decide some of its columns' metadata.
    describe: Option<Describe>,
    /// Hands the stream to the connection when the result starts
    /// streaming; gone once it has.
    begin: Option<tokio::sync::oneshot::Sender<RowStream>>,
    fields: Vec<QueryField>,
    /// The declarations the client has been sent.
    columns: Vec<Column>,
    chunks: Option<tokio::sync::mpsc::Sender<RowChunk>>,
}

impl WireSink {
    fn new(
        encoding: WireEncoding,
        describe: Option<Describe>,
        begin: tokio::sync::oneshot::Sender<RowStream>,
    ) -> Self {
        Self {
            encoding,
            describe,
            begin: Some(begin),
            fields: Vec::new(),
            columns: Vec::new(),
            chunks: None,
        }
    }

    /// Whether the result started streaming.
    const fn streaming(&self) -> bool {
        self.chunks.is_some()
    }

    /// Ends a streamed result: its terminator, or the error that stopped
    /// it after the rows already sent.
    fn end(&self, outcome: Result<(), &QueryError>) {
        if let Some(chunks) = &self.chunks {
            let last = match outcome {
                Ok(()) => RowChunk::Done,
                Err(error) => RowChunk::Failed(error_kind(error), error.to_string()),
            };
            let _ = chunks.blocking_send(last);
        }
    }
}

impl crate::engine::RowSink for WireSink {
    fn begin(&mut self, fields: &[QueryField]) -> bool {
        let Some(begin) = self.begin.take() else {
            return false;
        };
        let mut fields = fields.to_vec();
        if let Some(describe) = &self.describe {
            describe(&mut fields);
        }
        let columns = fields
            .iter()
            .map(|field| {
                mysql_column(
                    field,
                    self.encoding.group_concat_max_len,
                    &self.encoding.charset,
                    self.encoding.negotiated,
                )
            })
            .collect::<Vec<_>>();
        let (sender, chunks) = tokio::sync::mpsc::channel(STREAM_CHUNKS);
        self.columns.clone_from(&columns);
        if begin.send(RowStream { columns, chunks }).is_err() {
            return false;
        }
        self.fields = fields;
        self.chunks = Some(sender);
        true
    }

    fn rows(&mut self, rows: ResultRows) -> bool {
        let Some(chunks) = self.chunks.clone() else {
            return false;
        };
        let mut chunk = EncodedRows::default();
        // A send that fails means the connection stopped reading.
        let mut gone = false;
        let encoded = encode_rows(
            &self.fields,
            &self.columns,
            &rows,
            self.encoding.binary,
            &self.encoding.charset,
            &mut chunk,
            |chunk| {
                if chunk.resident_bytes() < STREAM_CHUNK_BYTES {
                    return Ok(());
                }
                chunks
                    .blocking_send(RowChunk::Rows(std::mem::take(chunk)))
                    .map_err(|_| {
                        gone = true;
                        (ErrorKind::ErUnknownError, String::new())
                    })
            },
        );
        match encoded {
            Ok(()) => chunk.is_empty() || chunks.blocking_send(RowChunk::Rows(chunk)).is_ok(),
            Err(_) if gone => false,
            Err(failure) => {
                // The rows could not be put into packets: that is how the
                // result ends, after what was already sent. The client has
                // the declarations, so a value outside its own is refused.
                let (kind, message) = match failure {
                    Unencoded::Stopped(kind, message) => (kind, message),
                    Unencoded::Misfit { column, value } => {
                        let name = &self.fields[column].name;
                        unsigned_refusal(&self.columns[column], name, &value).unwrap_or_else(|| {
                            (
                                ErrorKind::ErUnknownError,
                                format!(
                                    "a value of column '{name}' does not fit the type the \
                                     column was declared with; CAST the column to a wider type"
                                ),
                            )
                        })
                    }
                };
                let _ = chunks.blocking_send(RowChunk::Failed(kind, message));
                self.chunks = None;
                false
            }
        }
    }
}

fn floating_text(value: pintail_types::Float64, field: &QueryField) -> String {
    if let Some(column) = &field.wire_column
        && matches!(
            column.coltype,
            ColumnType::MysqlTypeFloat | ColumnType::MysqlTypeDouble
        )
        && column.decimals < 31
    {
        value.mysql_fixed_text(column.decimals)
    } else if field.data_type == Some(DataType::Float32) {
        value.mysql_float_text()
    } else {
        value.mysql_text()
    }
}

fn is_year_field(field: &QueryField) -> bool {
    field.wire_column.as_ref().is_some_and(|column| {
        column.coltype == ColumnType::MysqlTypeYear && column.colflags.bits() & 64 != 0
    })
}

fn bit_field_bytes(field: &QueryField, value: u64) -> Option<Vec<u8>> {
    let column = field.wire_column.as_ref()?;
    (column.coltype == ColumnType::MysqlTypeBit)
        .then(|| bit_bytes(column, i128::from(value)))
        .flatten()
}

/// The bytes of a BIT column's value, most significant first; `None` where
/// the column is too narrow for it.
fn bit_bytes(column: &Column, value: i128) -> Option<Vec<u8>> {
    let bits = column.column_length.min(64);
    let value = u64::try_from(value).ok()?;
    if bits < 64 && value >> bits != 0 {
        return None;
    }
    let width = usize::try_from(bits.div_ceil(8)).ok()?;
    Some(value.to_be_bytes()[8 - width..].to_vec())
}

/// Whether the text protocol writes `cell` whole under its declaration.
/// Digits are digits whatever integer is declared; only a BIT column's text
/// is bytes of the declared width.
fn text_fits(field: &QueryField, cell: &Cell<'_>) -> bool {
    let number = match cell {
        Cell::Unsigned(number) | Cell::Value(Value::UInt64(number)) => i128::from(*number),
        Cell::Signed(number) | Cell::Value(Value::Int64(number)) => i128::from(*number),
        Cell::Text(digits) => match below_zero_digits(digits) {
            Some(number) => number,
            None => return true,
        },
        Cell::Value(Value::Utf8(digits)) => match below_zero_digits(digits.as_bytes()) {
            Some(number) => number,
            None => return true,
        },
        _ => return true,
    };
    field.wire_column.as_ref().is_none_or(|column| {
        if column.coltype == ColumnType::MysqlTypeBit {
            bit_bytes(column, number).is_some()
        } else {
            !below_unsigned(column, number)
        }
    })
}

/// The number `text` is, where it is a whole one below zero: a DECIMAL's
/// value travels as its digits.
fn below_zero_digits(text: &[u8]) -> Option<i128> {
    if text.first() != Some(&b'-') {
        return None;
    }
    std::str::from_utf8(text).ok()?.parse().ok()
}

/// Whether `number` is negative under a declaration without a sign that a
/// difference of unsigned integers has, a BIGINT or once stored an INT:
/// `MySQL` refuses it.
fn below_unsigned(column: &Column, number: i128) -> bool {
    number < 0
        && column.colflags.contains(ColumnFlags::UNSIGNED_FLAG)
        && matches!(
            column.coltype,
            ColumnType::MysqlTypeLong | ColumnType::MysqlTypeLonglong
        )
}

/// The error `MySQL` ends a statement with whose `column` would hold `value`
/// below zero without a sign.
fn unsigned_refusal(column: &Column, name: &str, value: &Value) -> Option<(ErrorKind, String)> {
    let number = match value {
        Value::Int64(number) => i128::from(*number),
        Value::Utf8(digits) => below_zero_digits(digits.as_bytes())?,
        _ => return None,
    };
    below_unsigned(column, number).then(|| {
        (
            ErrorKind::ErDataOutOfRange,
            format!("BIGINT UNSIGNED value is out of range in '{name}'"),
        )
    })
}

/// [`unsigned_refusal`] of a value that is stored and not sent.
fn below_zero(field: &QueryField, value: &Value) -> Option<(ErrorKind, String)> {
    unsigned_refusal(field.wire_column.as_ref()?, &field.name, value)
}

/// Writes one value as a text-protocol cell, straight into the row: the
/// same bytes [`text_column_value`] renders, without a buffer per cell.
fn put_text_value(row: &mut TextRow<'_>, value: &Value, field: &QueryField) {
    match value {
        Value::Null => row.null(),
        Value::Boolean(value) => row.signed(i64::from(*value)),
        Value::Int64(value) if is_year_field(field) => row.bytes(format!("{value:04}").as_bytes()),
        Value::Int64(value) => {
            if let Some(bytes) = bit_field_bytes(field, u64::from_ne_bytes(value.to_ne_bytes())) {
                row.bytes(&bytes);
            } else {
                row.signed(*value);
            }
        }
        Value::UInt64(value) if is_year_field(field) => row.bytes(format!("{value:04}").as_bytes()),
        Value::UInt64(value) => {
            if let Some(bytes) = bit_field_bytes(field, *value) {
                row.bytes(&bytes);
            } else {
                row.unsigned(*value);
            }
        }
        Value::Float64(value) => row.bytes(floating_text(*value, field).as_bytes()),
        Value::Utf8(value) | Value::Enum { label: value, .. } => row.bytes(value.as_bytes()),
        Value::DecimalAverage(average) => row.bytes(average.label.as_bytes()),
        Value::Binary(value) => row.bytes(value),
    }
}

/// Writes one batch cell as a text-protocol cell: the bytes its value would
/// render as, read from the column without materializing it.
fn put_text_cell(row: &mut TextRow<'_>, cell: Cell<'_>, field: &QueryField) {
    match cell {
        Cell::Null => row.null(),
        Cell::Signed(value) if is_year_field(field) => row.bytes(format!("{value:04}").as_bytes()),
        Cell::Signed(value) => {
            if let Some(bytes) = bit_field_bytes(field, u64::from_ne_bytes(value.to_ne_bytes())) {
                row.bytes(&bytes);
            } else {
                row.signed(value);
            }
        }
        Cell::Unsigned(value) if is_year_field(field) => {
            row.bytes(format!("{value:04}").as_bytes());
        }
        Cell::Unsigned(value) => {
            if let Some(bytes) = bit_field_bytes(field, value) {
                row.bytes(&bytes);
            } else {
                row.unsigned(value);
            }
        }
        Cell::Float(value) => {
            let value = pintail_types::Float64::new(value);
            row.bytes(floating_text(value, field).as_bytes());
        }
        Cell::Text(bytes) => row.bytes(bytes),
        Cell::Value(value) => put_text_value(row, value, field),
    }
}

/// Renders one value in the text protocol: every `MySQL` client reads
/// `COM_QUERY` results as ASCII text regardless of the column's real type,
/// and Pintail's temporal/DECIMAL values already carry their canonical
/// `MySQL` text, so this is just picking the right `Display`.
fn text_column_value(value: &Value) -> Option<Vec<u8>> {
    match value {
        Value::Null => None,
        Value::Boolean(value) => Some(i8::from(*value).to_string().into_bytes()),
        Value::Int64(value) => Some(value.to_string().into_bytes()),
        Value::UInt64(value) => Some(value.to_string().into_bytes()),
        Value::Float64(value) => Some(value.mysql_text().into_bytes()),
        // Clients see an ENUM as its label, exactly as MySQL sends it.
        Value::Utf8(value) | Value::Enum { label: value, .. } => Some(value.clone().into_bytes()),
        Value::DecimalAverage(average) => {
            let value = &average.label;
            Some(value.clone().into_bytes())
        }
        Value::Binary(value) => Some(value.clone()),
    }
}

/// A value that the declaration its column was sent under cannot carry.
struct Misfit;

/// Renders one value in the binary protocol under `column`, the declaration
/// the client decodes it by: fixed-width bytes for numeric and temporal
/// columns, length-encoded text for everything else.
///
/// A binary row does not say what it holds, so a client reads bytes of
/// another width or kind as some other value and reports nothing. This is
/// the one place that writes them, and a value the declaration cannot carry
/// whole is a [`Misfit`] here, never a shortened one.
// One arm per wire type: splitting it hides the correspondence.
#[allow(clippy::too_many_lines)]
fn binary_column_value(column: &Column, value: &Value) -> Result<Option<Vec<u8>>, Misfit> {
    if matches!(value, Value::Null) {
        return Ok(None);
    }
    let length_encoded = |bytes: &[u8]| {
        let mut encoded = Vec::new();
        put_length_encoded_bytes(&mut encoded, bytes);
        encoded
    };
    let integer = match value {
        Value::Int64(number) => Some(i128::from(*number)),
        Value::UInt64(number) => Some(i128::from(*number)),
        Value::Boolean(flag) => Some(i128::from(*flag)),
        // A whole number computed as a DECIMAL: `GREATEST(unsigned_col, 1)`.
        Value::Utf8(digits) => digits.parse().ok(),
        _ => None,
    };
    let text = match value {
        Value::Utf8(text) | Value::Enum { label: text, .. } => Some(text.as_str()),
        _ => None,
    };
    let width = match column.coltype {
        ColumnType::MysqlTypeTiny => Some(IntWidth::Tiny),
        ColumnType::MysqlTypeShort | ColumnType::MysqlTypeYear => Some(IntWidth::Short),
        ColumnType::MysqlTypeLong => Some(IntWidth::Long),
        ColumnType::MysqlTypeLonglong => Some(IntWidth::LongLong),
        _ => None,
    };
    if let Some(width) = width {
        let number = integer.ok_or(Misfit)?;
        let bits = match width {
            IntWidth::Tiny => 8,
            IntWidth::Short => 16,
            IntWidth::Long => 32,
            IntWidth::LongLong => 64,
        };
        let range = if column.colflags.contains(ColumnFlags::UNSIGNED_FLAG) {
            0..1_i128 << bits
        } else {
            -(1_i128 << (bits - 1))..1_i128 << (bits - 1)
        };
        if !range.contains(&number) {
            return Err(Misfit);
        }
        let low = number.to_le_bytes();
        let low = low[..8].try_into().expect("eight of sixteen bytes");
        return Ok(Some(encode_binary_int(i64::from_le_bytes(low), width)));
    }
    Ok(Some(match column.coltype {
        ColumnType::MysqlTypeBit => {
            let number = integer.ok_or(Misfit)?;
            length_encoded(&bit_bytes(column, number).ok_or(Misfit)?)
        }
        ColumnType::MysqlTypeFloat | ColumnType::MysqlTypeDouble => {
            // Doubles count every integer up to 2^53.
            let number = match (value, integer) {
                (Value::Float64(number), _) => number.get(),
                (_, Some(number)) if number.unsigned_abs() <= 1 << 53 => {
                    number.to_string().parse().map_err(|_| Misfit)?
                }
                _ => return Err(Misfit),
            };
            if column.coltype == ColumnType::MysqlTypeDouble {
                number.to_le_bytes().to_vec()
            } else {
                // A FLOAT keeps about seven digits of any number in its
                // range; past that it has none.
                let single = number.to_string().parse::<f32>().map_err(|_| Misfit)?;
                if single.is_infinite() && number.is_finite() {
                    return Err(Misfit);
                }
                single.to_le_bytes().to_vec()
            }
        }
        ColumnType::MysqlTypeDate => {
            let text = text.ok_or(Misfit)?;
            // The all-zero date is a value MySQL returns, and the binary
            // protocol carries it as a zero-length temporal rather than a
            // calendar date.
            if text == "0000-00-00" {
                vec![0]
            } else {
                let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| Misfit)?;
                let (year, month, day) = calendar(date)?;
                encode_binary_datetime(year, month, day, None)
            }
        }
        ColumnType::MysqlTypeDatetime | ColumnType::MysqlTypeTimestamp => {
            let text = text.ok_or(Misfit)?;
            if text.starts_with("0000-00-00") {
                vec![0]
            } else {
                let moment = parse_datetime(text)
                    .or_else(|| {
                        NaiveDate::parse_from_str(text, "%Y-%m-%d")
                            .ok()?
                            .and_hms_opt(0, 0, 0)
                    })
                    .ok_or(Misfit)?;
                let (year, month, day) = calendar(moment.date())?;
                let small = |field: u32| u8::try_from(field).map_err(|_| Misfit);
                let clock = (
                    small(moment.hour())?,
                    small(moment.minute())?,
                    small(moment.second())?,
                    Some(moment.and_utc().timestamp_subsec_micros()),
                );
                encode_binary_datetime(year, month, day, Some(clock))
            }
        }
        ColumnType::MysqlTypeTime => {
            let time = MysqlTimeValue::parse(text.ok_or(Misfit)?).map_err(|_| Misfit)?;
            encode_binary_time(
                time.negative,
                time.days,
                time.hours,
                time.minutes,
                time.seconds,
                Some(time.micros),
            )
        }
        _ => length_encoded(&text_column_value(value).unwrap_or_default()),
    }))
}

fn calendar(date: NaiveDate) -> Result<(u16, u8, u8), Misfit> {
    Ok((
        u16::try_from(date.year()).map_err(|_| Misfit)?,
        u8::try_from(date.month()).map_err(|_| Misfit)?,
        u8::try_from(date.day()).map_err(|_| Misfit)?,
    ))
}

/// Gives `column` a declaration that carries `value`, and whatever it
/// carried before: a wider integer, then DECIMAL, a DOUBLE for a FLOAT, and
/// text for a value of
/// another kind. Each step goes up that ladder, so it ends.
fn widen(column: &mut Column, value: &Value) {
    let whole = matches!(
        value,
        Value::Int64(_) | Value::UInt64(_) | Value::Boolean(_)
    );
    let negative = matches!(value, Value::Int64(number) if *number < 0);
    let decimal = match value {
        Value::Utf8(text) => pintail_types::parse_decimal_wide(text, 30)
            .map(|_| text.split_once('.').map_or(0, |(_, digits)| digits.len())),
        Value::DecimalAverage(average) => Some(usize::from(average.scale)),
        _ => None,
    };
    let number = matches!(
        column.coltype,
        ColumnType::MysqlTypeBit
            | ColumnType::MysqlTypeTiny
            | ColumnType::MysqlTypeShort
            | ColumnType::MysqlTypeYear
            | ColumnType::MysqlTypeLong
            | ColumnType::MysqlTypeLonglong
    );
    let mut flags = ColumnFlags::empty();
    flags.set(
        ColumnFlags::NOT_NULL_FLAG,
        column.colflags.contains(ColumnFlags::NOT_NULL_FLAG),
    );
    if number && whole && column.coltype != ColumnType::MysqlTypeLonglong {
        let unsigned = column.colflags.contains(ColumnFlags::UNSIGNED_FLAG)
            || column.coltype == ColumnType::MysqlTypeBit;
        column.coltype = ColumnType::MysqlTypeLonglong;
        column.column_length = 20;
        column.decimals = 0;
        flags |= ColumnFlags::BINARY_FLAG;
        flags.set(ColumnFlags::UNSIGNED_FLAG, unsigned && !negative);
    } else if number && (whole || decimal.is_some()) {
        column.coltype = ColumnType::MysqlTypeNewdecimal;
        column.column_length = 67;
        column.decimals = u8::try_from(decimal.unwrap_or(0)).unwrap_or(30).min(30);
        flags |= ColumnFlags::BINARY_FLAG;
    } else if column.coltype == ColumnType::MysqlTypeFloat && matches!(value, Value::Float64(_)) {
        column.coltype = ColumnType::MysqlTypeDouble;
        column.column_length = 22;
        flags |= ColumnFlags::BINARY_FLAG;
    } else {
        column.coltype = ColumnType::MysqlTypeVarString;
        column.column_length = 1024;
        column.decimals = 31;
        column.character_set = 224;
    }
    column.colflags = flags;
}

fn parse_datetime(value: &str) -> Option<NaiveDateTime> {
    [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ]
    .iter()
    .find_map(|format| NaiveDateTime::parse_from_str(value, format).ok())
}

struct MysqlTimeValue {
    negative: bool,
    days: u32,
    hours: u8,
    minutes: u8,
    seconds: u8,
    micros: u32,
}

impl MysqlTimeValue {
    fn parse(raw: &str) -> Result<Self, String> {
        let (negative, unsigned) = raw
            .strip_prefix('-')
            .map_or((false, raw), |value| (true, value));
        let (clock, fraction) = unsigned
            .split_once('.')
            .map_or((unsigned, ""), |(clock, fraction)| (clock, fraction));
        let mut parts = clock.split(':');
        let total_hours = parts
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            .ok_or_else(|| format!("invalid canonical MySQL TIME value: {raw}"))?;
        let minutes = parts
            .next()
            .and_then(|value| value.parse::<u8>().ok())
            .filter(|value| *value < 60)
            .ok_or_else(|| format!("invalid canonical MySQL TIME value: {raw}"))?;
        let seconds = parts
            .next()
            .and_then(|value| value.parse::<u8>().ok())
            .filter(|value| *value < 60)
            .ok_or_else(|| format!("invalid canonical MySQL TIME value: {raw}"))?;
        if parts.next().is_some()
            || fraction.len() > 6
            || !fraction.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!("invalid canonical MySQL TIME value: {raw}"));
        }
        let micros = if fraction.is_empty() {
            0
        } else {
            format!("{fraction:0<6}")
                .parse()
                .map_err(|_| format!("invalid canonical MySQL TIME value: {raw}"))?
        };
        Ok(Self {
            negative,
            days: total_hours / 24,
            hours: u8::try_from(total_hours % 24)
                .map_err(|_| format!("invalid canonical MySQL TIME value: {raw}"))?,
            minutes,
            seconds,
            micros,
        })
    }
}

fn mysql_text_character_set(charset: &str, negotiated: u16) -> u16 {
    match charset {
        "tis620" => {
            if negotiated == 89 {
                89
            } else {
                18
            }
        }
        "latin2" => {
            if negotiated == 77 {
                77
            } else {
                9
            }
        }
        "koi8r" => {
            if negotiated == 74 {
                74
            } else {
                7
            }
        }
        "latin1" => {
            if negotiated == 47 {
                47
            } else {
                8
            }
        }
        "utf8mb4" if matches!(negotiated, 7 | 8 | 9 | 18 | 47 | 33 | 63 | 74 | 77 | 89) => 255,
        "utf8" | "utf8mb3" => 33,
        "binary" => 63,
        // The connection's negotiated collation id: measured, MySQL stamps
        // text results with it (a mysql2 client sees 224, the CLI 255).
        _ => negotiated,
    }
}

/// Metadata identifiers use the server's basic-plane Unicode repertoire,
/// independently of the character set used to encode result values.
fn mysql_metadata_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if u32::from(character) > 0xffff {
                '?'
            } else {
                character
            }
        })
        .collect()
}

fn encode_metadata_names(column: &mut Column, charset: &str) {
    column.encoded_names = None;
    if let Some(charset) = single_byte_charset(charset) {
        column.encode_names(|name| charset.encode(name));
    }
}

fn result_charset_name<'a>(field: &'a QueryField, charset: &'a str) -> &'a str {
    if charset == "null" {
        field
            .collation
            .as_deref()
            .and_then(|name| name.split('_').next())
            .unwrap_or("utf8mb4")
    } else {
        charset
    }
}

fn negotiated_column(
    field: &QueryField,
    declared: &Column,
    group_concat_max_len: usize,
    charset: &str,
    negotiated: u16,
) -> Column {
    let mut column = declared.clone();
    column.column = mysql_metadata_name(&field.name);
    if column.character_set != 63 {
        column.character_set =
            mysql_text_character_set(result_charset_name(field, charset), negotiated);
        if column.character_set == 63 {
            column.colflags |= ColumnFlags::BINARY_FLAG;
        }
    }
    if field.group_concat {
        column.coltype = if group_concat_max_len > 512 {
            ColumnType::MysqlTypeLongBlob
        } else {
            ColumnType::MysqlTypeVarString
        };
        column.column_length = u32::try_from(group_concat_max_len)
            .unwrap_or(u32::MAX)
            .saturating_mul(if group_concat_max_len > 512 {
                // The declaration uses the default 1024-byte limit and retains
                // the source version's text-width multiplier.
                declared.column_length / 1024
            } else {
                4
            });
    }
    // Expression declarations use four-byte Unicode widths. Result conversion
    // to a single-byte character set changes the maximum encoded byte count.
    if matches!(column.character_set, 7 | 8 | 47 | 74) {
        column.column_length /= 4;
    }
    encode_metadata_names(&mut column, charset);
    column
}

pub(crate) fn mysql_column(
    field: &QueryField,
    group_concat_max_len: usize,
    charset: &str,
    negotiated: u16,
) -> Column {
    if let Some(column) = &field.wire_column {
        return negotiated_column(field, column, group_concat_max_len, charset, negotiated);
    }
    let (coltype, unsigned) = match (field.wire_hint, field.data_type) {
        // Values stay variable-width text (SEC_TO_TIME's fraction follows
        // its input), but the column TYPE matches what MySQL advertises.
        (Some(crate::engine::WireTypeHint::Time), _) => (ColumnType::MysqlTypeTime, false),
        (Some(crate::engine::WireTypeHint::Datetime), _) => (ColumnType::MysqlTypeDatetime, false),
        (Some(crate::engine::WireTypeHint::JsonText), _) => (ColumnType::MysqlTypeLongBlob, false),
        (None, data_type) => match data_type {
            Some(DataType::Utf8) if field.group_concat && group_concat_max_len > 512 => {
                (ColumnType::MysqlTypeBlob, false)
            }
            Some(DataType::Boolean | DataType::Int8 | DataType::UInt8) => (
                ColumnType::MysqlTypeTiny,
                matches!(field.data_type, Some(DataType::UInt8)),
            ),
            Some(DataType::Int16 | DataType::UInt16) => (
                ColumnType::MysqlTypeShort,
                matches!(field.data_type, Some(DataType::UInt16)),
            ),
            Some(DataType::Int32 | DataType::UInt32) => (
                ColumnType::MysqlTypeLong,
                matches!(field.data_type, Some(DataType::UInt32)),
            ),
            Some(DataType::Int64 | DataType::UInt64) => (
                ColumnType::MysqlTypeLonglong,
                matches!(field.data_type, Some(DataType::UInt64)),
            ),
            Some(DataType::Float32) => (ColumnType::MysqlTypeFloat, false),
            Some(DataType::Float64) => (ColumnType::MysqlTypeDouble, false),
            Some(DataType::Decimal { .. }) => (ColumnType::MysqlTypeNewdecimal, false),
            Some(DataType::Date32) => (ColumnType::MysqlTypeDate, false),
            // A TIMESTAMP column's values are identical canonical text; the type
            // byte is what lets clients apply session-timezone semantics the way
            // they do against MySQL.
            Some(DataType::DateTime64 { .. }) if field.timestamp => {
                (ColumnType::MysqlTypeTimestamp, false)
            }
            Some(DataType::DateTime64 { .. }) => (ColumnType::MysqlTypeDatetime, false),
            Some(DataType::Time64 { .. }) => (ColumnType::MysqlTypeTime, false),
            Some(DataType::Year) => (ColumnType::MysqlTypeYear, true),
            Some(DataType::Binary) if field.geometry => (ColumnType::MysqlTypeGeometry, false),
            Some(DataType::Binary) => (ColumnType::MysqlTypeBlob, false),
            Some(DataType::Json) => (ColumnType::MysqlTypeJson, false),
            Some(DataType::Utf8) | None => (ColumnType::MysqlTypeVarString, false),
        },
    };
    let mut colflags = ColumnFlags::empty();
    colflags.set(ColumnFlags::UNSIGNED_FLAG, unsigned);
    colflags.set(ColumnFlags::NOT_NULL_FLAG, !field.nullable);
    // Binary values and a binary result character set carry both charset 63
    // and the binary flag, matching what clients use for byte-oriented fields.
    colflags.set(
        ColumnFlags::BINARY_FLAG,
        matches!(field.data_type, Some(DataType::Binary))
            || (field.data_type == Some(DataType::Utf8) && charset == "binary"),
    );
    let decimals = match field.data_type {
        Some(
            DataType::Decimal { scale, .. }
            | DataType::DateTime64 { fsp: scale }
            | DataType::Time64 { fsp: scale },
        ) => scale,
        Some(DataType::Float32 | DataType::Float64) => 31,
        _ => 0,
    };
    let column_length = match field.wire_hint {
        // MySQL's own metadata widths for these results.
        Some(crate::engine::WireTypeHint::Time) => 17,
        Some(crate::engine::WireTypeHint::Datetime) => 26,
        Some(crate::engine::WireTypeHint::JsonText) => u32::MAX,
        None => match field.data_type {
            Some(DataType::Boolean | DataType::Int8 | DataType::UInt8 | DataType::Year) => 4,
            Some(DataType::Int16 | DataType::UInt16) => 6,
            Some(DataType::Int32 | DataType::UInt32) => 11,
            Some(DataType::Int64 | DataType::UInt64) => 20,
            Some(DataType::Float32) => 12,
            Some(DataType::Float64) => 22,
            Some(DataType::Decimal { precision, scale }) => {
                u32::from(precision) + 1 + u32::from(scale > 0)
            }
            Some(DataType::Date32) => 10,
            Some(DataType::DateTime64 { fsp }) => 19 + u32::from(fsp > 0) + u32::from(fsp),
            Some(DataType::Time64 { fsp }) => 10 + u32::from(fsp > 0) + u32::from(fsp),
            Some(DataType::Utf8) if field.group_concat => {
                u32::try_from(group_concat_max_len).unwrap_or(u32::MAX)
            }
            Some(DataType::Utf8 | DataType::Binary | DataType::Json) | None => 1024,
        },
    };
    // Text results follow the connection's result charset; numeric, temporal,
    // binary and JSON results use MySQL's binary character set (63). The
    // temporal hints are binary-charset results too. JSON text is the
    // exception MySQL carves out: LONG_BLOB with utf8mb4_bin (46), NOT the
    // binary charset - 63 makes drivers hand back raw Buffers where MySQL's
    // own answer decodes as text (found by a customer's conformance diff:
    // JSON_UNQUOTE('v') arrived base64'd as 'dg==').
    // JSON text is stamped like any text result: the CONNECTION's collation
    // id (measured 224 under mysql2). A fixed 46 was as wrong as the binary
    // 63 before it - the type byte says blob, the charset says decode as
    // text. The temporal hints and non-text results use the binary set.
    let character_set = if matches!(field.wire_hint, Some(crate::engine::WireTypeHint::JsonText))
        || (field.wire_hint.is_none() && matches!(field.data_type, Some(DataType::Utf8)))
    {
        mysql_text_character_set(result_charset_name(field, charset), negotiated)
    } else {
        63
    };
    let mut column = Column::new(mysql_metadata_name(&field.name), coltype);
    column.column_length = column_length;
    column.character_set = character_set;
    column.colflags = colflags;
    column.decimals = decimals;
    encode_metadata_names(&mut column, charset);
    column
}

fn wire_key_is_valid(key: &ApiKeyRecord, salt: &[u8], response: &[u8]) -> bool {
    if !key.enabled
        || key.expires_at.as_deref().is_some_and(is_expired)
        || !key_has_query_scope(key)
    {
        return false;
    }
    match response.len() {
        20 => key
            .mysql_native_password_hash
            .as_deref()
            .is_some_and(|expected| verify_native_password(expected, salt, response)),
        32 => key
            .caching_sha2_password_hash
            .as_deref()
            .is_some_and(|expected| verify_caching_sha2(expected, salt, response)),
        _ => false,
    }
}

fn key_has_query_scope(key: &ApiKeyRecord) -> bool {
    serde_json::from_str::<Vec<String>>(&key.scopes_json).is_ok_and(|scopes| {
        scopes
            .iter()
            .any(|scope| matches!(scope.as_str(), "*" | "query"))
    })
}

/// Whether a cleartext password (recovered by full authentication)
/// matches one of the key's stored verifiers: `SHA256(SHA256(pw))` for
/// `caching_sha2_password`, `SHA1(SHA1(pw))` for `mysql_native_password`.
fn wire_key_matches_cleartext(key: &ApiKeyRecord, password: &[u8]) -> bool {
    if !key.enabled
        || key.expires_at.as_deref().is_some_and(is_expired)
        || !key_has_query_scope(key)
    {
        return false;
    }
    let caching = key
        .caching_sha2_password_hash
        .as_deref()
        .is_some_and(|expected| {
            let candidate = Sha256::digest(Sha256::digest(password));
            constant_time_equal(candidate.as_slice(), expected)
        });
    let native = key
        .mysql_native_password_hash
        .as_deref()
        .is_some_and(|expected| {
            let candidate = Sha1::digest(Sha1::digest(password));
            constant_time_equal(candidate.as_slice(), expected)
        });
    caching || native
}

/// Verifies a `caching_sha2_password` fast-auth response against the stored
/// `SHA256(SHA256(password))` verifier.
///
/// The client sends `XOR(SHA256(password), SHA256(SHA256(SHA256(password)) || nonce))`,
/// so XOR-ing the response with `SHA256(verifier || nonce)` recovers a candidate
/// `SHA256(password)` whose hash must equal the verifier.
fn verify_caching_sha2(expected: &[u8], nonce: &[u8], response: &[u8]) -> bool {
    if expected.len() != 32 || response.len() != 32 {
        return false;
    }
    let challenge = Sha256::digest([expected, nonce].concat());
    let mut stage_one = [0_u8; 32];
    for (index, output) in stage_one.iter_mut().enumerate() {
        *output = response[index] ^ challenge[index];
    }
    let candidate = Sha256::digest(stage_one);
    constant_time_equal(candidate.as_slice(), expected)
}

fn verify_native_password(expected: &[u8], salt: &[u8], response: &[u8]) -> bool {
    if expected.len() != 20 || response.len() != 20 {
        return false;
    }
    let challenge = Sha1::digest([salt, expected].concat());
    let mut stage_one = [0_u8; 20];
    for (index, output) in stage_one.iter_mut().enumerate() {
        *output = response[index] ^ challenge[index];
    }
    let candidate = Sha1::digest(stage_one);
    constant_time_equal(candidate.as_slice(), expected)
}

fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

fn random_salt() -> [u8; 20] {
    let mut salt = [0_u8; 20];
    rand::rng().fill_bytes(&mut salt);
    for byte in &mut salt {
        // The greeting carries an ASCII scramble, terminated by NUL.
        *byte &= 0x7f;
        if matches!(*byte, 0 | b'$') {
            *byte = byte.wrapping_add(1);
        }
    }
    salt
}

fn is_expired(value: &str) -> bool {
    DateTime::parse_from_rfc3339(value).map_or(true, |expires| expires <= Utc::now())
}

/// `error` as the client is told it: a statement that ran out of time has a
/// number of its own, and one that was stopped does not name a time limit.
fn told(
    error: &QueryError,
    interrupted: Option<&crate::interruption::InterruptDiagnostics>,
) -> QueryError {
    let (QueryError::Interrupted, Some(interrupted)) = (error, interrupted) else {
        return error.clone();
    };
    interrupted_by(interrupted.cause)
}

/// The error of a statement that `cause` ended.
fn interrupted_by(cause: crate::interruption::InterruptCause) -> QueryError {
    use crate::interruption::InterruptCause;
    let (rejection, message) = match cause {
        InterruptCause::Timeout => (
            SqlRejection::TimedOut,
            "Query execution was interrupted, maximum statement execution time exceeded; raise \
             max_execution_time to allow it more",
        ),
        InterruptCause::Cancelled => (SqlRejection::Killed, "Query execution was interrupted"),
        InterruptCause::MemoryPressure => (
            SqlRejection::Killed,
            "Query execution was interrupted: the server ran short of memory",
        ),
    };
    QueryError::Rejected {
        rejection,
        message: message.to_owned(),
    }
}

fn error_kind(error: &QueryError) -> ErrorKind {
    match error {
        QueryError::DatabaseNotFound => ErrorKind::ErBadDbError,
        // 1290 is what real MySQL's --read-only mode actually raises.
        QueryError::Invalid(message) if message.contains("read-only") => {
            ErrorKind::ErOptionPreventsStatement
        }
        // 1149 is MySQL's "valid statement, not supported here": the
        // statement parsed, and a prepared BEGIN must not read as a syntax
        // error the client could think it wrote wrong.
        QueryError::Invalid(message)
            if message == TRANSACTION_CONTROL_UNSUPPORTED || message == AUTOCOMMIT_REQUIRED =>
        {
            ErrorKind::ErSyntaxError
        }
        QueryError::Invalid(_) => ErrorKind::ErParseError,
        QueryError::Rejected { rejection, .. } => match rejection {
            SqlRejection::UnknownDatabase => ErrorKind::ErBadDbError,
            SqlRejection::UnknownTable => ErrorKind::ErNoSuchTable,
            SqlRejection::UnknownColumn => ErrorKind::ErBadFieldError,
            SqlRejection::AmbiguousColumn => ErrorKind::ErNonUniqError,
            SqlRejection::UngroupedColumn => ErrorKind::ErWrongFieldWithGroup,
            SqlRejection::MixedAggregateColumn => ErrorKind::ErMixOfGroupFuncAndFields,
            SqlRejection::GroupFunctionMisplaced => ErrorKind::ErInvalidGroupFuncUse,
            SqlRejection::OutOfRange => ErrorKind::ErDataOutOfRange,
            SqlRejection::TableExists => ErrorKind::ErTableExistsError,
            SqlRejection::DuplicateKey => ErrorKind::ErDupEntry,
            SqlRejection::NotNull => ErrorKind::ErBadNullError,
            SqlRejection::DataTooLong => ErrorKind::ErDataTooLong,
            SqlRejection::SubqueryRows => ErrorKind::ErSubqueryNo1Row,
            SqlRejection::InvalidJsonPath => ErrorKind::ErInvalidJsonPath,
            SqlRejection::JsonPathWildcard => ErrorKind::ErInvalidJsonPathWildcard,
            SqlRejection::CharacterConversion => ErrorKind::ErCannotConvertString,
            SqlRejection::WrongArguments => ErrorKind::ErWrongArguments,
            SqlRejection::ParameterCount => ErrorKind::ErWrongParamcountToNativeFct,
            SqlRejection::CollationMixOfTwo => ErrorKind::ErCantAggregate2Collations,
            SqlRejection::CollationMixOfSeveral => ErrorKind::ErCantAggregateNCollations,
            SqlRejection::BinaryBitwiseLength => ErrorKind::ErInvalidBitwiseOperandsSize,
            SqlRejection::BinaryBitwiseAggregateWidth => {
                ErrorKind::ErInvalidBitwiseAggregateOperandsSize
            }
            SqlRejection::Spatial(kind) => match kind {
                SpatialError::DifferentSrids => ErrorKind::ErGisDifferentSrids,
                SpatialError::InvalidData => ErrorKind::ErGisInvalidData,
                SpatialError::UnexpectedType => ErrorKind::ErUnexpectedGeometryType,
                SpatialError::LatitudeRange => ErrorKind::ErLatitudeOutOfRange,
                SpatialError::LongitudeRange => ErrorKind::ErLongitudeOutOfRange,
                SpatialError::NotGeographic => ErrorKind::ErOnlyDefinedForGeographic,
                SpatialError::Unsupported => ErrorKind::ErNotSupportedYet,
            },
            SqlRejection::IncorrectValue => ErrorKind::ErWrongValue,
            SqlRejection::PlanningMemory => ErrorKind::ErUnknownError,
            SqlRejection::TimedOut => ErrorKind::ErQueryTimeout,
            SqlRejection::Killed => ErrorKind::ErQueryInterrupted,
            SqlRejection::TooManyTables => ErrorKind::ErTooManyTables,
            SqlRejection::Regex(kind) => match kind {
                RegexError::IllegalArgument => ErrorKind::ErRegexpIllegalArgument,
                RegexError::InvalidBackReference => ErrorKind::ErRegexpInvalidBackRef,
                RegexError::LookBehindLimit => ErrorKind::ErRegexpLookBehindLimit,
                RegexError::StackOverflow => ErrorKind::ErRegexpStackOverflow,
                RegexError::Timeout => ErrorKind::ErRegexpTimeOut,
                RegexError::NumberTooBig => ErrorKind::ErRegexpNumberTooBig,
                RegexError::IndexOutOfBounds => ErrorKind::ErRegexpIndexOutofboundsError,
                RegexError::InvalidCaptureGroupName => ErrorKind::ErRegexpInvalidCaptureGroupName,
            },
        },
        QueryError::Interrupted => ErrorKind::ErQueryInterrupted,
        QueryError::Overloaded => ErrorKind::ErConCountError,
        QueryError::NotReady(_) | QueryError::Internal(_) => ErrorKind::ErUnknownError,
    }
}

/// Whether `sql` could be a statement the compatibility layer answers: every
/// one names a variable (`@@`), is a `SHOW`, or leads with a function that
/// asks about the server or the connection (`VERSION()`, `DATABASE()`,
/// `USER()`, `CONNECTION_ID()` and their kin). Anything else goes straight
/// to the engine, without the parse and the text scans the answers need.
/// The zero-argument functions that ask about the server or the connection,
/// by lowercase name.
const CONNECTION_FUNCTIONS: [&str; 11] = [
    "version",
    "database",
    "schema",
    "connection_id",
    "user",
    "current_user",
    "session_user",
    "system_user",
    "current_role",
    "row_count",
    "last_insert_id",
];

/// Whether `sql` could call one of [`CONNECTION_FUNCTIONS`]: one of their
/// names stands right before an opening parenthesis, or the statement says
/// `CURRENT_USER`, which is also written bare. A scan of the text, so a
/// statement that names none pays nothing more.
fn mentions_connection_function(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let called = bytes.iter().enumerate().any(|(open, byte)| {
        *byte == b'('
            && CONNECTION_FUNCTIONS.iter().any(|name| {
                open.checked_sub(name.len()).is_some_and(|start| {
                    bytes[start..open].eq_ignore_ascii_case(name.as_bytes())
                        && !start
                            .checked_sub(1)
                            .is_some_and(|before| is_name_byte(bytes[before]))
                })
            })
    });
    called
        || bytes
            .windows("current_user".len())
            .any(|window| window.eq_ignore_ascii_case(b"current_user"))
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80
}

fn may_answer_compatibly(sql: &str) -> bool {
    let text = sql.trim_start();
    let starts = |form: &str| {
        text.get(..form.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(form))
    };
    sql.contains("@@")
        || starts("show ")
        || starts("select version()")
        || starts("select database()")
        || starts("select schema()")
        || starts("select row_count()")
        || starts("select connection_id()")
        || starts("select user()")
        || starts("select current_user")
        || starts("select session_user()")
        || starts("select system_user()")
        || starts("select current_role()")
        || starts("select last_insert_id()")
}

/// The longest list of settings and connection functions answered here.
const COMPATIBLE_BYTES: usize = 16 * 1024;

fn compatibility_query(sql: &str, database: &str, session: &Session) -> Option<QueryOutput> {
    if !may_answer_compatibly(sql) {
        return None;
    }
    // The statement is read under the session's own sql_mode, as the
    // engine reads it. A list of these functions is short and simple, and
    // other connections wait: text that is not either is the engine's.
    let (projection, cut_short) = pintail_sql::reading_briefly(|| {
        pintail_sql::with_parse_mode(
            pintail_sql::ParseMode::from_sql_mode(&session.sql_mode),
            || {
                (sql.len() <= COMPATIBLE_BYTES)
                    .then(|| pintail_sql::connection_projection(sql))
                    .flatten()
            },
        )
    });
    if cut_short {
        return None;
    }
    let Some(projection) = projection else {
        // A SELECT that is more than a list of these functions - one of
        // them beside a column or a literal, or under a clause - is the
        // engine's: answering it here would return its first item alone.
        let select = sql
            .trim_start()
            .get(..6)
            .is_some_and(|head| head.eq_ignore_ascii_case("select"));
        return if select || sql.contains("@@") {
            None
        } else {
            compatibility_single(sql, database, session)
        };
    };
    let mut output = None;
    for (expression, alias) in projection {
        let expression = expression.to_ascii_lowercase().replace("@@session.", "@@");
        let expression = if expression == "@@global.sql_mode" {
            expression
        } else {
            expression.replace("@@global.", "@@")
        };
        let mut item = compatibility_single(&format!("SELECT {expression}"), database, session)?;
        item.fields[0].name = alias;
        if let Some(result) = &mut output {
            let result: &mut QueryOutput = result;
            result.fields.extend(item.fields);
            result.rows[0].append(&mut item.rows[0]);
        } else {
            output = Some(item);
        }
    }
    output
}

#[allow(clippy::too_many_lines)]
fn compatibility_single(sql: &str, database: &str, session: &Session) -> Option<QueryOutput> {
    let normalized = sql.trim().trim_end_matches(';').trim().to_ascii_lowercase();
    if normalized.starts_with("show warnings") {
        return Some(diagnostics_output(session));
    }
    let (name, value) = if matches!(
        normalized.as_str(),
        "show grants" | "show grants for current_user()" | "show grants for current_user"
    ) {
        (
            "Grants for current user",
            Value::Utf8(format!(
                "GRANT SELECT ON `{}`.* TO CURRENT_USER()",
                database.replace('`', "``")
            )),
        )
    } else if normalized == "select @@windowing_use_high_precision" {
        (
            "@@windowing_use_high_precision",
            Value::UInt64(u64::from(session.window_high_precision)),
        )
    } else if normalized == "select @@session_track_system_variables" {
        (
            "@@session_track_system_variables",
            Value::Utf8(session.tracked_system_variables.clone()),
        )
    } else if normalized == "select @@character_set_server" {
        ("@@character_set_server", Value::Utf8("utf8mb4".to_owned()))
    } else if normalized == "select @@collation_server" {
        (
            "@@collation_server",
            Value::Utf8("utf8mb4_0900_ai_ci".to_owned()),
        )
    } else if normalized == "select @@init_connect" {
        ("@@init_connect", Value::Utf8(String::new()))
    } else if normalized == "select @@license" {
        ("@@license", Value::Utf8("Apache-2.0".to_owned()))
    } else if normalized == "select @@performance_schema" {
        ("@@performance_schema", Value::UInt64(0))
    } else if normalized == "select @@net_write_timeout" {
        ("@@net_write_timeout", Value::UInt64(60))
    } else if normalized == "select @@transaction_isolation"
        || normalized == "select @@tx_isolation"
    {
        (
            "@@transaction_isolation",
            Value::Utf8("REPEATABLE-READ".to_owned()),
        )
    } else if normalized == "select @@transaction_read_only" {
        // Transactions start read-write, as MySQL's do; a statement a
        // replicated database cannot take is refused on its own.
        ("@@transaction_read_only", Value::UInt64(0))
    } else if normalized == "select @@tx_read_only" {
        ("@@tx_read_only", Value::UInt64(0))
    } else if normalized.starts_with("select row_count()") {
        ("ROW_COUNT()", Value::Int64(session.row_count))
    } else if normalized.starts_with("select current_role()") {
        // No role is ever granted or activated here.
        ("CURRENT_ROLE()", Value::Utf8("NONE".to_owned()))
    } else if normalized.starts_with("select last_insert_id()") {
        // Nothing generates a key: a local table takes the value of an
        // AUTO_INCREMENT column from the statement, and a mirrored one
        // takes no writes at all.
        ("LAST_INSERT_ID()", Value::UInt64(0))
    } else if normalized.starts_with("select version()") {
        ("VERSION()", Value::Utf8(mysql_compat_version()))
    } else if normalized.starts_with("select database()") {
        ("DATABASE()", Value::Utf8(database.to_owned()))
    } else if normalized.starts_with("select schema()") {
        ("SCHEMA()", Value::Utf8(database.to_owned()))
    } else if normalized.starts_with("select connection_id()") {
        (
            "CONNECTION_ID()",
            Value::UInt64(u64::from(session.connection_id)),
        )
    } else if normalized.starts_with("select current_user") {
        // The account the login matched: any host.
        ("CURRENT_USER()", Value::Utf8(format!("{}@%", session.user)))
    } else if let Some(name) = [
        ("select user()", "USER()"),
        ("select session_user()", "SESSION_USER()"),
        ("select system_user()", "SYSTEM_USER()"),
    ]
    .into_iter()
    .find_map(|(form, name)| normalized.starts_with(form).then_some(name))
    {
        // The name given at login and the host the client came from.
        (
            name,
            Value::Utf8(format!("{}@{}", session.user, session.client_host)),
        )
    } else if normalized == "select @@version_comment" {
        (
            "@@version_comment",
            Value::Utf8("Pintail analytical mirror".to_owned()),
        )
    } else if normalized == "select @@version" {
        ("@@version", Value::Utf8(mysql_compat_version()))
    } else if normalized == "select @@wait_timeout" || normalized == "select @@interactive_timeout"
    {
        (
            "@@wait_timeout",
            Value::UInt64(DEFAULT_WIRE_IDLE_TIMEOUT.as_secs()),
        )
    } else if normalized == "select @@socket" {
        ("@@socket", Value::Utf8(String::new()))
    } else if normalized == "select @@system_time_zone" {
        ("@@system_time_zone", Value::Utf8("UTC".to_owned()))
    } else if normalized == "select @@auto_increment_increment"
        || normalized == "select @@autocommit"
    {
        ("@@auto_increment_increment", Value::UInt64(1))
    } else if normalized == "select @@timestamp" {
        let micros = session
            .timestamp_micros
            .unwrap_or_else(|| chrono::Utc::now().timestamp_micros());
        // The system variable itself is an approximate seconds value.
        #[allow(clippy::cast_precision_loss)]
        let seconds = micros as f64 / 1_000_000.0;
        ("@@timestamp", Value::float64(seconds))
    } else if normalized == "select @@max_allowed_packet" {
        (
            "@@max_allowed_packet",
            Value::UInt64(session.max_allowed_packet as u64),
        )
    } else if normalized == "select @@lower_case_table_names" {
        // Catalog names retain their source spelling but resolve
        // case-insensitively, matching MySQL mode 2.
        ("@@lower_case_table_names", Value::UInt64(2))
    } else if normalized == "select @@group_concat_max_len" {
        (
            "@@group_concat_max_len",
            Value::UInt64(u64::try_from(session.group_concat_max_len).unwrap_or(u64::MAX)),
        )
    } else if normalized == "select @@error_count" {
        (
            "@@error_count",
            Value::UInt64(u64::from(
                session
                    .conditions
                    .iter()
                    .any(|condition| condition.level == "Error"),
            )),
        )
    } else if normalized == "select @@warning_count" {
        ("@@warning_count", Value::UInt64(session.condition_count))
    } else if normalized == "select @@sql_select_limit" {
        (
            "@@sql_select_limit",
            Value::UInt64(session.sql_select_limit.unwrap_or(u64::MAX)),
        )
    } else if normalized == "select @@div_precision_increment" {
        (
            "@@div_precision_increment",
            Value::UInt64(u64::from(session.div_precision_increment)),
        )
    } else if normalized == "select @@cte_max_recursion_depth" {
        (
            "@@cte_max_recursion_depth",
            Value::UInt64(session.cte_max_recursion_depth),
        )
    } else if normalized == "select @@max_execution_time" {
        (
            "@@max_execution_time",
            Value::UInt64(session.max_execution_time_ms),
        )
    } else if normalized == "select @@default_week_format"
        || normalized == "select @@session.default_week_format"
    {
        (
            "@@default_week_format",
            Value::UInt64(u64::from(session.default_week_format)),
        )
    } else if normalized == "select @@lc_time_names"
        || normalized == "select @@session.lc_time_names"
    {
        (
            "@@lc_time_names",
            Value::Utf8(session.calendar_locale.to_owned()),
        )
    } else if normalized == "select @@session.time_zone" || normalized == "select @@time_zone" {
        (
            "@@session.time_zone",
            Value::Utf8(session.time_zone.clone()),
        )
    } else if normalized == "select @@global.sql_mode" {
        (
            "@@global.sql_mode",
            Value::Utf8(session.default_sql_mode.clone()),
        )
    } else if normalized == "select @@sql_mode" {
        ("@@sql_mode", Value::Utf8(session.sql_mode.clone()))
    } else {
        compatibility_charset_query(&normalized, session)?
    };
    Some(QueryOutput {
        fields: vec![QueryField {
            wire_column: None,
            name: name.to_owned(),
            data_type: value.data_type(),
            nullable: false,
            collation: (value.data_type() == Some(DataType::Utf8))
                .then(|| DEFAULT_TEXT_COLLATION.to_owned()),
            group_concat: false,
            geometry: false,
            timestamp: false,
            wire_hint: None,
        }],
        rows: vec![vec![value]].into(),
        stats: QueryStats {
            rows: 1,
            ..QueryStats::default()
        },
        truncated: false,
        affected: None,
    })
}

/// `SHOW WARNINGS`: the last statement's conditions, with `MySQL`'s column
/// metadata (text columns carry 31 decimals; `Code` is an unsigned INT).
fn diagnostics_output(session: &Session) -> QueryOutput {
    let text = |name: &str, characters: u32| {
        let mut column = Column::new(name.to_owned(), ColumnType::MysqlTypeVarString);
        column.column_length = characters * 4;
        // Any text set: the connection's result charset replaces it.
        column.character_set = 255;
        column.decimals = 31;
        column.colflags.set(ColumnFlags::NOT_NULL_FLAG, true);
        QueryField {
            wire_column: Some(column),
            name: name.to_owned(),
            data_type: Some(DataType::Utf8),
            nullable: false,
            collation: Some(DEFAULT_TEXT_COLLATION.to_owned()),
            group_concat: false,
            geometry: false,
            timestamp: false,
            wire_hint: None,
        }
    };
    QueryOutput {
        fields: vec![
            text("Level", 7),
            QueryField {
                wire_column: None,
                name: "Code".to_owned(),
                data_type: Some(DataType::UInt32),
                nullable: false,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: None,
            },
            text("Message", 512),
        ],
        rows: session
            .conditions
            .iter()
            .map(|condition| {
                vec![
                    Value::Utf8(condition.level.to_owned()),
                    Value::UInt64(u64::from(condition.code)),
                    Value::Utf8(condition.message.clone()),
                ]
            })
            .collect(),
        stats: QueryStats {
            rows: session.conditions.len(),
            ..QueryStats::default()
        },
        truncated: false,
        affected: None,
    }
}

fn mysql_compat_version() -> String {
    reported_server_version()
}

fn compatibility_charset_query(
    normalized: &str,
    session: &Session,
) -> Option<(&'static str, Value)> {
    if normalized == "select @@character_set_results"
        && session.charset_results.eq_ignore_ascii_case("null")
    {
        return Some(("@@character_set_results", Value::Null));
    }
    let (name, value) = if normalized == "select @@character_set_client" {
        ("@@character_set_client", session.charset_client.clone())
    } else if normalized == "select @@character_set_connection" {
        (
            "@@character_set_connection",
            session.charset_connection.clone(),
        )
    } else if normalized == "select @@character_set_results" {
        ("@@character_set_results", session.charset_results.clone())
    } else if normalized == "select @@collation_connection" {
        let collation = match session.charset_connection.as_str() {
            "utf8" | "utf8mb3" => "utf8mb3_general_ci",
            "binary" => "binary",
            _ => session.collation_connection,
        };
        ("@@collation_connection", collation.to_owned())
    } else {
        return None;
    };
    Some((name, Value::Utf8(value)))
}

/// `KILL QUERY <id>`. Bare KILL and KILL CONNECTION terminate the whole
/// session in `MySQL`; only the query form is meaningful on a read-only
/// replica, and pretending otherwise would leave the client believing a
/// connection died that did not.
fn apply_kill_command(rest: &str) -> Result<(), String> {
    let rest = rest.trim();
    let Some(id_text) = rest.strip_prefix("query ") else {
        return Err(
            "KILL CONNECTION is not supported on a read-only replica; use KILL QUERY".to_owned(),
        );
    };
    let id: u32 = id_text
        .trim()
        .parse()
        .map_err(|_| format!("Unknown thread id: {}", id_text.trim()))?;
    if kill_query(id) {
        Ok(())
    } else {
        Err(format!("Unknown thread id: {id}"))
    }
}

/// Whether one session command asks for a transaction guarantee Pintail
/// cannot keep, and the message saying so.
///
/// Transaction control and `autocommit=0` are the two ways a client asks for
/// atomicity across statements. Pintail's write path is autocommit-only
/// (`docs/design/writable-mode.md`, phase 4), so honoring either as a no-op
/// lets a client believe a `ROLLBACK` undid an `INSERT` that is durably
/// stored. Refusing is the honest answer until the transaction phase lands.
///
/// `SET TRANSACTION ISOLATION LEVEL` stays accepted: it names how a
/// transaction would see other writers, not whether one exists, and every
/// isolation level describes an autocommitted statement correctly.
fn unsupported_transaction_guarantee(sql: &str) -> Option<&'static str> {
    let command = normalized_command(sql);
    let starts_with_word = |word: &str| {
        command == word
            || command
                .strip_prefix(word)
                .is_some_and(|rest| rest.starts_with(' '))
    };
    if ["begin", "start transaction", "commit", "rollback"]
        .iter()
        .any(|word| starts_with_word(word))
    {
        return Some(TRANSACTION_CONTROL_UNSUPPORTED);
    }
    // A SET may carry several assignments; MySQL applies every one of them,
    // so autocommit anywhere in the list counts.
    command
        .strip_prefix("set ")?
        .split(',')
        .filter_map(|assignment| {
            let (name, value) = assignment.split_once('=')?;
            // GLOBAL included: Pintail keeps no such global, so accepting it
            // would promise every later session a mode none of them have.
            let name = name
                .trim()
                .trim_start_matches("session ")
                .trim_start_matches("local ")
                .trim_start_matches("global ")
                .trim_start_matches("@@session.")
                .trim_start_matches("@@local.")
                .trim_start_matches("@@global.")
                .trim_start_matches("@@")
                .trim();
            (name == "autocommit").then(|| value.trim().trim_matches(['\'', '"']))
        })
        // Only turning it OFF is a false promise; autocommit=1 is what every
        // statement already does.
        .find(|value| matches!(*value, "0" | "off" | "false"))
        .map(|_| AUTOCOMMIT_REQUIRED)
}

/// One statement lowercased, unterminated and with its whitespace runs
/// collapsed, so `START   TRANSACTION;` and `start transaction` compare
/// alike.
fn normalized_command(sql: &str) -> String {
    let mut command = String::with_capacity(sql.len());
    for word in sql.trim().trim_end_matches(';').split_whitespace() {
        if !command.is_empty() {
            command.push(' ');
        }
        command.push_str(&word.to_ascii_lowercase());
    }
    command
}

/// The code a refused session command answers with: a read-only variable
/// has its own, every other refusal the wrong-arguments one.
fn session_command_error_kind(message: &str) -> ErrorKind {
    if message.ends_with("is read-only. Use SET GLOBAL to assign the value") {
        ErrorKind::ErVariableIsReadonly
    } else {
        ErrorKind::ErWrongArguments
    }
}

fn is_session_command(sql: &str) -> bool {
    // Normalized rather than merely lowercased, so `START   TRANSACTION` is
    // classified as the same command as `start transaction` - and therefore
    // reaches the same rejection on a local database.
    // Every statement is asked this; one that does not open with a letter
    // one of these commands opens with is answered without being copied.
    if !sql
        .trim_start()
        .bytes()
        .next()
        .is_some_and(|first| matches!(first.to_ascii_lowercase(), b's' | b'b' | b'c' | b'r' | b'k'))
    {
        return false;
    }
    let command = normalized_command(sql);
    [
        "set ",
        "begin",
        "start transaction",
        "commit",
        "rollback",
        "kill ",
    ]
    .iter()
    .any(|prefix| command.starts_with(prefix))
}

/// Prepared-statement metadata is derived before parameter types or values are
/// available. `NULL` is the least opinionated preview literal for ordinary
/// expressions, but `MySQL` requires `LIMIT`/`OFFSET` to be integer-valued even at
/// prepare time. Track clause context at each nesting depth so only pagination
/// placeholders receive a zero preview.
fn preview_literals(pagination: &[bool]) -> Vec<String> {
    pagination
        .iter()
        .map(|counts_rows| if *counts_rows { "0" } else { "NULL" }.to_owned())
        .collect()
}

/// The placeholders of a statement by where the parser says a token is, its
/// line and its character in that line, both from one: found in one walk
/// through the text, however many there are.
fn placeholder_positions(sql: &str) -> std::collections::HashMap<(u64, u64), usize> {
    let mut offsets = placeholder_offsets(sql).into_iter().enumerate().peekable();
    let mut positions = std::collections::HashMap::with_capacity(offsets.len());
    let (mut line, mut column) = (1, 1);
    for (at, character) in sql.char_indices() {
        let Some((index, offset)) = offsets.peek() else {
            break;
        };
        if *offset == at {
            pintail_sql::planning::visit();
            positions.insert((line, column), *index);
            offsets.next();
        }
        if character == '\n' {
            (line, column) = (line + 1, 1);
        } else {
            column += 1;
        }
    }
    positions
}

/// For each placeholder whether it is a LIMIT or OFFSET count, read from the
/// parsed statement's own LIMIT and OFFSET nodes, in every query block. A
/// name that spells a pagination keyword (`t.offset`, `AS offset`,
/// `docs.limit`) is never one; a statement that does not parse has none.
fn pagination_placeholders(sql: &str) -> Vec<bool> {
    use sqlparser::ast::{Expr, LimitClause, Query, Value, Visit, Visitor};
    struct Pagination {
        positions: std::collections::HashMap<(u64, u64), usize>,
        counts_rows: Vec<bool>,
    }
    impl Visitor for Pagination {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> std::ops::ControlFlow<()> {
            pintail_sql::planning::visit();
            let counts: Vec<&Expr> = match &query.limit_clause {
                Some(LimitClause::LimitOffset { limit, offset, .. }) => limit
                    .iter()
                    .chain(offset.as_ref().map(|offset| &offset.value))
                    .collect(),
                Some(LimitClause::OffsetCommaLimit { offset, limit }) => vec![offset, limit],
                None => Vec::new(),
            };
            for count in counts {
                if let Expr::Value(value) = count
                    && matches!(value.value, Value::Placeholder(_))
                    && let Some(index) = self
                        .positions
                        .get(&(value.span.start.line, value.span.start.column))
                {
                    self.counts_rows[*index] = true;
                }
            }
            std::ops::ControlFlow::Continue(())
        }
    }
    let positions = placeholder_positions(sql);
    let mut pagination = Pagination {
        counts_rows: vec![false; positions.len()],
        positions,
    };
    if !pagination.positions.is_empty()
        && let Ok(statement) = pintail_sql::parse_statement(sql)
    {
        let _ = statement.visit(&mut pagination);
    }
    pagination.counts_rows
}

/// The width `MySQL` gives a string parameter it has no declared type for:
/// `VARCHAR(16383)`, in characters.
const STRING_PARAMETER_CHARACTERS: u64 = 16_383;

/// A prepared statement's result column that reads parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ParameterColumn {
    /// The parameters it reads, by position.
    parameters: Vec<usize>,
    /// The maximum width `MySQL` derives for it, in characters, when its
    /// parameters are strings; `None` where no rule here derives one.
    width: Option<u64>,
}

/// The result columns of a prepared `SELECT` that read parameters, by
/// projection position. Empty when the projection's positions are unknown
/// (a wildcard) or the statement is not a plain `SELECT`.
fn parameter_columns(sql: &str) -> Vec<Option<ParameterColumn>> {
    use sqlparser::ast::{Expr, SelectItem, SetExpr, Statement, Value, visit_expressions};
    let Ok(Statement::Query(query)) = pintail_sql::parse_statement(sql) else {
        return Vec::new();
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Vec::new();
    };
    let positions = placeholder_positions(sql);
    let mut columns = Vec::new();
    for item in &select.projection {
        let (SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) = item else {
            return Vec::new();
        };
        let mut parameters = Vec::new();
        let _ = visit_expressions(expr, |expr| {
            pintail_sql::planning::visit();
            if let Expr::Value(value) = expr
                && matches!(value.value, Value::Placeholder(_))
                && let Some(index) =
                    positions.get(&(value.span.start.line, value.span.start.column))
            {
                parameters.push(*index);
            }
            std::ops::ControlFlow::<()>::Continue(())
        });
        columns.push((!parameters.is_empty()).then(|| ParameterColumn {
            parameters,
            width: parameter_width(expr),
        }));
    }
    columns
}

/// `MySQL`'s character width for an expression over string parameters, for
/// the handful of functions whose width follows their arguments.
fn parameter_width(expr: &sqlparser::ast::Expr) -> Option<u64> {
    use sqlparser::ast::{Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Value};
    match expr {
        Expr::Value(value) => match &value.value {
            Value::Placeholder(_) => Some(STRING_PARAMETER_CHARACTERS),
            Value::SingleQuotedString(text) | Value::DoubleQuotedString(text) => {
                u64::try_from(text.chars().count()).ok()
            }
            _ => None,
        },
        Expr::Nested(inner) => parameter_width(inner),
        Expr::Function(function) => {
            let FunctionArguments::List(list) = &function.args else {
                return None;
            };
            let arguments = list
                .args
                .iter()
                .map(|argument| match argument {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Some(expr),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            let name = function.name.to_string().to_ascii_uppercase();
            match (name.as_str(), arguments.as_slice()) {
                ("HEX", [argument]) => parameter_width(argument)?.checked_mul(2),
                (
                    "UPPER" | "UCASE" | "LOWER" | "LCASE" | "LTRIM" | "RTRIM" | "REVERSE",
                    [argument],
                ) => parameter_width(argument),
                ("CONCAT", arguments) if !arguments.is_empty() => arguments
                    .iter()
                    .map(|argument| parameter_width(argument))
                    .sum(),
                ("LEFT" | "RIGHT", [argument, Expr::Value(length)]) => {
                    let Value::Number(length, _) = &length.value else {
                        return None;
                    };
                    Some(parameter_width(argument)?.min(length.parse().ok()?))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Which parameters are the direct operand of `CAST(? AS SIGNED|UNSIGNED)`.
/// `MySQL` types such a parameter as BIGINT, so a string bound to it becomes
/// an integer before the cast applies.
fn integer_cast_parameters(sql: &str) -> Vec<bool> {
    fn keyword<'a>(text: &'a [u8], word: &[u8]) -> Option<&'a [u8]> {
        let rest = text.strip_prefix(word)?;
        if rest
            .first()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        {
            return None;
        }
        Some(rest.trim_ascii_start())
    }
    let code = sql_code_only(sql).to_ascii_lowercase();
    placeholder_offsets(sql)
        .into_iter()
        .map(|offset| {
            let Some(before) = code[..offset].trim_ascii_end().strip_suffix(b"(") else {
                return false;
            };
            let Some(head) = before.trim_ascii_end().strip_suffix(b"cast") else {
                return false;
            };
            if head
                .last()
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            {
                return false;
            }
            let Some(target) = keyword(code[offset + 1..].trim_ascii_start(), b"as") else {
                return false;
            };
            let Some(rest) = keyword(target, b"unsigned").or_else(|| keyword(target, b"signed"))
            else {
                return false;
            };
            let rest = keyword(rest, b"integer")
                .or_else(|| keyword(rest, b"int"))
                .unwrap_or(rest);
            rest.starts_with(b")")
        })
        .collect()
}

/// One EXECUTE parameter as the SQL text substituted for it, from its value
/// and the wire type the client declared for it.
fn execute_literal(
    statement: &Prepared,
    index: usize,
    value: &BinaryValue,
    column_type: u8,
    text_charset: Option<pintail_types::CharacterSet>,
) -> Result<String, String> {
    if statement.limit_parameters.get(index) == Some(&true) {
        // MySQL reads NULL as no rows (or no offset), whatever type the
        // client declared for it, and refuses a floating-point or DECIMAL
        // value (DECIMAL arrives as text, so the declared type tells it
        // apart). The NULL bit is read first, as MySQL reads it.
        if matches!(value, BinaryValue::Null) {
            return Ok("0".to_owned());
        }
        if matches!(value, BinaryValue::Float(_) | BinaryValue::Double(_))
            || matches!(column_type, 0 | 246)
        {
            return Err("Incorrect arguments to mysqld_stmt_execute".to_owned());
        }
    }
    match value {
        BinaryValue::Bytes(bytes)
            if statement.integer_cast_parameters.get(index) == Some(&true) =>
        {
            Ok(parameter_integer(&String::from_utf8_lossy(bytes)).to_string())
        }
        // A text LIMIT or OFFSET is the count MySQL reads from it; quoted,
        // it would be no count at all.
        BinaryValue::Bytes(bytes) if statement.limit_parameters.get(index) == Some(&true) => {
            Ok(parameter_count(&String::from_utf8_lossy(bytes)).to_string())
        }
        value => pintail_sql::with_parse_mode(statement.parse_mode, || {
            encoded_parameter_literal(value, text_charset)
        }),
    }
}

/// The row count `MySQL` reads from a text parameter bound to LIMIT or
/// OFFSET: spaces and tabs skipped (any other blank, a line feed among
/// them, ends the number before it starts), then an optional sign and the
/// digits that follow, the rest ignored (`' 2 '`, `'2.9'` and `'2abc'` are
/// 2; `''`, `'abc'` and `'\n2'` are 0). A negative count wraps to the largest
/// unsigned count and one past the range saturates there, so both mean
/// every row.
fn parameter_count(text: &str) -> u64 {
    let text = text.trim_start_matches([' ', '\t']);
    let (negative, rest) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let digits = &rest[..rest.bytes().take_while(u8::is_ascii_digit).count()];
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        0
    } else if negative {
        u64::MAX
    } else {
        digits.parse().unwrap_or(u64::MAX)
    }
}

/// A string converted to BIGINT the way `MySQL` converts a string parameter:
/// its leading number, rounded half away from zero and saturated at the
/// signed range. Text with no leading number is 0.
fn parameter_integer(text: &str) -> i64 {
    let text = text.trim_start();
    let bytes = text.as_bytes();
    let digits = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let mut end = digits;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    let integer_end = end;
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
    }
    if end == digits || text[digits..end] == *"." {
        return 0;
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let mut exponent = end + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        let exponent_digits = exponent;
        while bytes.get(exponent).is_some_and(u8::is_ascii_digit) {
            exponent += 1;
        }
        if exponent > exponent_digits {
            let value = text[..exponent].parse::<f64>().unwrap_or(0.0).round();
            // The saturating float-to-integer conversion is MySQL's.
            #[allow(clippy::cast_possible_truncation)]
            return value as i64;
        }
    }
    let negative = bytes.first() == Some(&b'-');
    let mut magnitude = 0_i128;
    for digit in &bytes[digits..integer_end] {
        magnitude = (magnitude * 10 + i128::from(digit - b'0')).min(i128::from(u64::MAX));
    }
    if bytes.get(integer_end) == Some(&b'.')
        && bytes
            .get(integer_end + 1)
            .is_some_and(|digit| *digit >= b'5')
    {
        magnitude += 1;
    }
    let value = if negative { -magnitude } else { magnitude };
    i64::try_from(value).unwrap_or(if negative { i64::MIN } else { i64::MAX })
}

/// Result metadata as `MySQL` reports it for a prepared statement: a column
/// that depends on a parameter is nullable, and a text column over string
/// parameters carries the width `MySQL` derives from them, which decides
/// between `VARCHAR` and `MEDIUMBLOB`.
/// [`describe_parameters`] for one execution, to run where the result's
/// fields are described.
fn parameter_description(statement: &Prepared, values: &[BinaryValue]) -> Describe {
    let (statement, values) = (statement.clone(), values.to_vec());
    Box::new(move |fields: &mut [QueryField]| {
        describe_parameters(fields, &statement, &values);
    })
}

fn describe_parameters(fields: &mut [QueryField], statement: &Prepared, values: &[BinaryValue]) {
    if fields.len() == statement.nullable.len() {
        for (field, nullable) in fields.iter_mut().zip(&statement.nullable) {
            if *nullable && !field.nullable {
                field.nullable = true;
                if let Some(column) = &mut field.wire_column {
                    column.colflags.set(ColumnFlags::NOT_NULL_FLAG, false);
                }
            }
        }
    }
    for (field, column) in fields.iter_mut().zip(&statement.parameter_columns) {
        let Some(ParameterColumn {
            parameters,
            width: Some(width),
        }) = column
        else {
            continue;
        };
        let text = parameters.iter().all(|index| {
            matches!(
                values.get(*index),
                Some(BinaryValue::Bytes(_) | BinaryValue::Null)
            )
        });
        // What the parameters make the column replaces what presentation
        // declared for the placeholder's preview value.
        if !text
            || field.wire_hint.is_some()
            || field.group_concat
            || !matches!(field.data_type, None | Some(DataType::Utf8))
        {
            continue;
        }
        let bytes = width.saturating_mul(4);
        let coltype = if bytes <= 65_535 {
            ColumnType::MysqlTypeVarString
        } else if bytes <= 16_777_215 {
            ColumnType::MysqlTypeMediumBlob
        } else {
            ColumnType::MysqlTypeLongBlob
        };
        let mut wire = Column::new(mysql_metadata_name(&field.name), coltype);
        wire.column_length = u32::try_from(bytes).unwrap_or(u32::MAX);
        // Any text set: the connection's result charset replaces it.
        wire.character_set = 255;
        wire.decimals = 31;
        wire.colflags
            .set(ColumnFlags::NOT_NULL_FLAG, !field.nullable);
        field.data_type = Some(DataType::Utf8);
        field.wire_column = Some(wire);
    }
}

fn substitute_parameters(sql: &str, parameters: &[String]) -> Result<String, String> {
    let offsets = placeholder_offsets(sql);
    if offsets.len() != parameters.len() {
        return Err("prepared statement parameter count does not match".to_owned());
    }
    let mut output =
        String::with_capacity(sql.len() + parameters.iter().map(String::len).sum::<usize>());
    // All of the text is taken here, and nothing of it written yet.
    pintail_sql::planning::check();
    let mut start = 0;
    for (offset, value) in offsets.into_iter().zip(parameters) {
        pintail_sql::planning::visit();
        output.push_str(&sql[start..offset]);
        output.push_str(value);
        start = offset + 1;
    }
    output.push_str(&sql[start..]);
    Ok(output)
}

/// Blanks every byte that is not executable SQL — string literals, quoted
/// identifiers and comments — while preserving byte length so offsets into
/// the result still index the original statement.
///
/// `MySQL` executes the body of a version comment (`/*! ... */`), so it is
/// read as the SQL it is: a `?` in there is a parameter, one inside a string
/// literal in there is not.
///
/// The first `*/` ends the comment, so an executable comment opened inside
/// that body ends where the body does. One pass therefore reads any nesting,
/// with no call and no buffer for each level.
fn sql_code_only(sql: &str) -> Vec<u8> {
    let whole = sql.as_bytes();
    let mut code = vec![b' '; whole.len()];
    let mut index = 0;
    // What is being read, and inside an executable comment where the
    // statement goes on after it.
    let mut bytes = whole;
    let mut after = None;
    loop {
        if index >= bytes.len() {
            let Some(next) = after.take() else {
                break;
            };
            index = next;
            bytes = whole;
            continue;
        }
        match bytes[index] {
            delimiter @ (b'\'' | b'"' | b'`') => {
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == b'\\'
                        && delimiter != b'`'
                        && !pintail_sql::session_parse_mode().no_backslash_escapes
                        && !(delimiter == b'"' && pintail_sql::session_parse_mode().ansi_quotes)
                    {
                        index += 2;
                        continue;
                    }
                    if bytes[index] == delimiter {
                        if bytes.get(index + 1) == Some(&delimiter) {
                            index += 2;
                            continue;
                        }
                        index += 1;
                        break;
                    }
                    index += 1;
                }
            }
            b'#' => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'-' if bytes.get(index + 1) == Some(&b'-')
                && matches!(
                    bytes.get(index + 2),
                    None | Some(b' ' | b'\t' | b'\n' | b'\r')
                ) =>
            {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                let start = index + 2;
                let end = if after.is_some() {
                    bytes.len()
                } else {
                    bytes[start..]
                        .windows(2)
                        .position(|pair| pair == b"*/")
                        .map_or(bytes.len(), |length| start + length)
                };
                if let Some(body) = pintail_sql::executable_comment_body(&bytes[start..end]) {
                    index = end - body.len();
                    after.get_or_insert(end + 2);
                    bytes = &whole[..end];
                } else {
                    index = end + 2;
                }
            }
            byte => {
                code[index] = byte;
                index += 1;
            }
        }
    }
    code
}

fn placeholder_offsets(sql: &str) -> Vec<usize> {
    sql_code_only(sql)
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'?')
        .map(|(index, _)| index)
        .collect()
}

fn encoded_parameter_literal(
    value: &BinaryValue,
    charset: Option<pintail_types::CharacterSet>,
) -> Result<String, String> {
    if let Some(charset) = charset
        && let BinaryValue::Bytes(bytes) = value
    {
        let text = charset
            .decode(bytes)
            .expect("single-byte parameter decodes");
        parameter_literal(&BinaryValue::Bytes(text.into_bytes()))
    } else {
        parameter_literal(value)
    }
}

/// Renders one decoded EXECUTE parameter as a `SQL` literal, substituted
/// directly into the prepared statement's text.
///
/// `DateTime`/`Time` need no re-parsing of the raw binary payload here: the
/// crate's own decoder already rendered exact `MySQL` text for them —
/// including the length-dependent shape and fractional seconds — so this is
/// just quoting a string that is already correct, not a second
/// implementation of the same layout rules that could drift from the first.
fn parameter_literal(value: &BinaryValue) -> Result<String, String> {
    match value {
        BinaryValue::Null => Ok("NULL".to_owned()),
        BinaryValue::Int(value) => Ok(value.to_string()),
        BinaryValue::UInt(value) => Ok(value.to_string()),
        BinaryValue::Float(value) if value.is_finite() => Ok(value.to_string()),
        BinaryValue::Double(value) if value.is_finite() => Ok(value.to_string()),
        BinaryValue::Float(_) | BinaryValue::Double(_) => {
            Err("non-finite prepared parameters are unsupported".to_owned())
        }
        BinaryValue::Bytes(value) => std::str::from_utf8(value).map_or_else(
            |_| Ok(format!("X'{}'", encode_hex(value))),
            |value| {
                Ok(format!(
                    "'{}'",
                    if pintail_sql::session_parse_mode().no_backslash_escapes {
                        value.replace('\'', "''")
                    } else {
                        value.replace('\\', "\\\\").replace('\'', "''")
                    }
                ))
            },
        ),
        BinaryValue::DateTime(text) | BinaryValue::Time(text) => Ok(format!("'{text}'")),
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

fn io_other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

/// How often one key's connections are written down. Inside the window a
/// connection is authenticated from the same reads and writes nothing.
const CONNECTION_RECORD_INTERVAL: Duration = Duration::from_secs(60);

static CONNECTIONS_RECORDED: std::sync::LazyLock<
    Mutex<std::collections::HashMap<String, Instant>>,
> = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// Whether this connection is the one that writes the key's bookkeeping -
/// `last_used_at` and the `wire.connect` audit row - for the current window.
///
/// Both are `SQLite` writes, and `SQLite` has one writer: under a
/// connection storm every connection queued behind the replication
/// applier's own metadata writes, on the runtime thread that was
/// accepting it, and the dashboard and HTTP queries stalled with it. One
/// row a minute says the same thing the trail needs - this key was in use,
/// from this peer - without putting a write on every connection.
fn connection_worth_recording(key_id: &str) -> bool {
    let mut recorded = CONNECTIONS_RECORDED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    match recorded.get(key_id) {
        Some(last) if now.duration_since(*last) < CONNECTION_RECORD_INTERVAL => false,
        _ => {
            recorded.insert(key_id.to_owned(), now);
            true
        }
    }
}

/// The source's `@@global.time_zone` from its stored probe report.
fn source_time_zone(probe_json: Option<&str>) -> Option<String> {
    let report: serde_json::Value = serde_json::from_str(probe_json?).ok()?;
    report
        .get("server")?
        .get("time_zone")?
        .as_str()
        .map(str::to_owned)
}

/// What a wire login reads from the metadata store: the database its user
/// name names, and that database's keys.
struct LoginReads {
    database_id: String,
    database_name: String,
    workspace_id: Option<String>,
    local: bool,
    source_time_zone: Option<String>,
    keys: Vec<ApiKeyRecord>,
}

impl LoginReads {
    fn authenticated(&self, key: &ApiKeyRecord) -> Authenticated {
        Authenticated {
            database_id: self.database_id.clone(),
            database_name: self.database_name.clone(),
            key_name: key.name.clone(),
            local: self.local,
            source_time_zone: self.source_time_zone.clone(),
        }
    }
}

/// A login's reads, and the store they were read from at which write
/// generation.
struct StandingLogin {
    metadata_path: PathBuf,
    generation: u64,
    read_at: Instant,
    reads: std::sync::Arc<LoginReads>,
}

/// How long a login's reads are reused before the store is read again
/// whatever its generation says: what bounds a change made to the file by
/// another process.
const LOGIN_READS_LAPSE: Duration = Duration::from_secs(5);

/// User names whose reads are kept before all are dropped and read again.
const LOGIN_READS_KEPT: usize = 1024;

/// The reads of recent logins, by the user name presented.
static LOGIN_READS: std::sync::LazyLock<Mutex<std::collections::HashMap<String, StandingLogin>>> =
    std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// What a login as `username` reads from the store, and whether it was
/// answered without the store.
///
/// Every connection read every database's row - its probe report with it,
/// parsed again for the source's time zone - and every key of the one it
/// named. An application that connects per request did that per request,
/// and it was most of what the server spent on the connection. In the
/// only writer of the store, `generation` is the store's write generation
/// taken by the caller before this is called, and reads made under it
/// stand until it moves: a key created, disabled or deleted, a database
/// renamed or removed, is a commit that moves it, so the login after one
/// reads the store. A key's expiry is checked against the clock on every
/// login, kept reads or not. Any other process passes `None` and reads
/// the store every time. An unknown user name is never kept.
fn login_reads(
    metadata_path: &Path,
    username: &str,
    generation: Option<u64>,
) -> io::Result<Option<(std::sync::Arc<LoginReads>, bool)>> {
    if let Some(generation) = generation {
        let kept = LOGIN_READS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(standing) = kept.get(username)
            && standing.generation == generation
            && standing.metadata_path == metadata_path
            && standing.read_at.elapsed() < LOGIN_READS_LAPSE
        {
            return Ok(Some((std::sync::Arc::clone(&standing.reads), true)));
        }
    }
    let metadata = MetaStore::open(metadata_path).map_err(io_other)?;
    let Some(database) = metadata
        .databases()
        .map_err(io_other)?
        .into_iter()
        .find(|database| database.name.eq_ignore_ascii_case(username))
    else {
        return Ok(None);
    };
    let keys = metadata.api_keys(&database.id).map_err(io_other)?;
    let reads = std::sync::Arc::new(LoginReads {
        source_time_zone: source_time_zone(database.probe_json.as_deref()),
        local: database.kind == "local",
        database_id: database.id,
        database_name: database.name,
        workspace_id: database.workspace_id,
        keys,
    });
    if let Some(generation) = generation {
        let mut kept = LOGIN_READS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if kept.len() >= LOGIN_READS_KEPT {
            kept.clear();
        }
        kept.insert(
            username.to_owned(),
            StandingLogin {
                metadata_path: metadata_path.to_path_buf(),
                generation,
                read_at: Instant::now(),
                reads: std::sync::Arc::clone(&reads),
            },
        );
    }
    Ok(Some((reads, false)))
}

/// The store's write generation where it can stand in for reading the
/// store: in the only writer of the data directory.
fn login_generation() -> Option<u64> {
    pintail_store::writer_locks_retained().then(pintail_meta::write_generation)
}

/// Resolves a scrambled wire login against the keys of the database named
/// by `username`. Free of the connection so the handshake can run it on a
/// blocking thread: it reads the metadata store, and on the first
/// connection of a key's window writes to it.
fn verify_wire_key_at(
    metadata_path: &Path,
    client_ip: Option<&str>,
    username: &[u8],
    salt: &[u8],
    response: &[u8],
    requested_database: Option<&[u8]>,
) -> io::Result<Option<Authenticated>> {
    let Ok(username) = std::str::from_utf8(username) else {
        return Ok(None);
    };
    let Some((database, _)) = login_reads(metadata_path, username, login_generation())? else {
        return Ok(None);
    };
    if requested_database.is_some_and(|requested| {
        !requested.is_empty()
            && !database
                .database_name
                .as_bytes()
                .eq_ignore_ascii_case(requested)
            && !requested.eq_ignore_ascii_case(b"information_schema")
    }) {
        return Ok(None);
    }
    let key = database
        .keys
        .iter()
        .find(|key| wire_key_is_valid(key, salt, response));
    let Some(key) = key else {
        return Ok(None);
    };
    if !connection_worth_recording(&key.id) {
        return Ok(Some(database.authenticated(key)));
    }
    let metadata = MetaStore::open(metadata_path).map_err(io_other)?;
    metadata
        .touch_api_key(&key.id, &Utc::now().to_rfc3339())
        .map_err(io_other)?;
    // The connection is recorded before it can run anything, once per key
    // per minute rather than per connection: a BI tool issues thousands
    // of queries an hour and a pooled application tier reconnects for
    // every one of them, and a row each would grow this table without
    // bound, contend with the control plane on the query path, and bury
    // the invite and key events this trail exists for. Query detail goes
    // to the log stream, which is built for that volume.
    let now = Utc::now().to_rfc3339();
    let detail = serde_json::json!({
        "database": database.database_name,
        "key": key.name,
    })
    .to_string();
    if let Err(error) = metadata.record_audit_event(&pintail_meta::NewAuditEvent {
        id: &format!("aud_wire_{}_{}", key.id, now),
        workspace_id: database.workspace_id.as_deref().unwrap_or_default(),
        actor_type: "api_key",
        actor_id: &key.id,
        actor_label: &key.name,
        action: "wire.connect",
        target_type: Some("database"),
        target_id: Some(&database.database_id),
        detail_json: Some(&detail),
        created_at: &now,
        client_ip,
    }) {
        // A failure to record must not refuse a valid connection.
        pintail_log::log_error!("wire audit: could not record connection: {error}");
    }
    Ok(Some(database.authenticated(key)))
}

#[cfg(test)]
mod login_reads_tests {
    use pintail_meta::{MetaStore, NewApiKey};

    use super::login_reads;

    const NOW: &str = "2026-10-03T00:00:00Z";

    fn store_with_a_key(directory: &std::path::Path) -> std::path::PathBuf {
        let path = directory.join("pintail-meta.db");
        let store = MetaStore::open(&path).expect("open");
        store
            .upsert_database("db", "shop", b"dsn", NOW)
            .expect("database");
        store
            .create_api_key(&NewApiKey {
                id: "key",
                database_id: "db",
                name: "reader",
                sha256: &[7; 32],
                mysql_native_password_hash: None,
                caching_sha2_password_hash: None,
                scopes_json: "[\"query\"]",
                expires_at: None,
                now: NOW,
            })
            .expect("key");
        path
    }

    /// Under one write generation a login's reads are made once; under the
    /// next they are made again, and show what was committed in between.
    #[test]
    fn a_logins_reads_stand_for_one_write_generation() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = store_with_a_key(directory.path());

        let (first, kept) = login_reads(&path, "SHOP", Some(41))
            .expect("read")
            .expect("the database");
        assert!(!kept, "read from the store");
        assert_eq!(first.database_id, "db");
        assert!(first.keys[0].enabled);
        let (_, kept) = login_reads(&path, "SHOP", Some(41))
            .expect("read")
            .expect("the database");
        assert!(kept, "answered without the store");

        MetaStore::open(&path)
            .expect("open")
            .set_api_key_enabled("key", false)
            .expect("disable");
        let (after, kept) = login_reads(&path, "SHOP", Some(42))
            .expect("read")
            .expect("the database");
        assert!(!kept, "the generation moved: read from the store");
        assert!(!after.keys[0].enabled, "and the disabled key is seen");
    }

    /// A process that is not the store's only writer keeps nothing, and a
    /// user name that names no database is never kept.
    #[test]
    fn nothing_is_kept_without_a_generation_or_a_database() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = store_with_a_key(directory.path());
        for _ in 0..2 {
            let (_, kept) = login_reads(&path, "shop", None)
                .expect("read")
                .expect("the database");
            assert!(!kept);
        }
        assert!(
            login_reads(&path, "nobody", Some(41))
                .expect("read")
                .is_none()
        );
        MetaStore::open(&path)
            .expect("open")
            .upsert_database("other", "nobody", b"dsn", NOW)
            .expect("database");
        let (found, kept) = login_reads(&path, "nobody", Some(41))
            .expect("read")
            .expect("the database created since");
        assert!(!kept);
        assert_eq!(found.database_id, "other");
    }
}

#[cfg(test)]
mod tests {
    use super::{QueryError, SqlRejection, error_kind};

    #[test]
    fn connection_probe_returns_every_requested_variable() {
        let output = compatibility_query("SELECT @@max_allowed_packet AS packet, @@system_time_zone AS zone, @@session.time_zone AS session_zone, @@auto_increment_increment AS step", "analytics", &Session::default()).unwrap();
        assert_eq!(
            output
                .fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            ["packet", "zone", "session_zone", "step"]
        );
        assert_eq!(output.rows[0].len(), 4);
        assert_eq!(
            output.rows[0][1],
            pintail_types::Value::Utf8("UTC".to_owned())
        );
    }

    #[test]
    fn greeting_scrambles_are_ascii_without_terminators() {
        for _ in 0..64 {
            assert!(
                super::random_salt()
                    .iter()
                    .all(|byte| byte.is_ascii() && !matches!(*byte, 0 | b'$'))
            );
        }
    }

    #[test]
    fn a_local_session_refuses_the_transaction_guarantees_it_cannot_keep() {
        use super::{
            AUTOCOMMIT_REQUIRED, TRANSACTION_CONTROL_UNSUPPORTED, is_session_command,
            unsupported_transaction_guarantee as rejected,
        };

        for command in [
            "BEGIN",
            "begin;",
            "START TRANSACTION",
            "start   transaction read only",
            "COMMIT",
            "commit and chain;",
            "ROLLBACK",
            "ROLLBACK TO SAVEPOINT s1",
        ] {
            assert_eq!(
                rejected(command),
                Some(TRANSACTION_CONTROL_UNSUPPORTED),
                "{command} promises atomicity across statements"
            );
            // Every one of them must still reach the rejection: the server
            // consults it only for statements it treats as session commands.
            assert!(
                is_session_command(command),
                "{command} is a session command"
            );
        }

        for command in [
            "SET autocommit=0",
            "set autocommit = 0;",
            "SET @@session.autocommit = OFF",
            "SET SESSION autocommit=false",
            "SET autocommit=0, time_zone='+00:00'",
        ] {
            assert_eq!(
                rejected(command),
                Some(AUTOCOMMIT_REQUIRED),
                "{command} asks for a transaction that spans statements"
            );
        }

        // Accepted: these describe an autocommitted statement correctly, and
        // refusing them would break clients that write nothing.
        for command in [
            "SET autocommit=1",
            "SET autocommit = ON",
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
            "SET NAMES utf8mb4",
            "SET time_zone = '+00:00'",
            "SELECT 1",
            // Substring matches must not be mistaken for the command.
            "SELECT * FROM begin_events",
            "SET committed_at = 1",
        ] {
            assert_eq!(rejected(command), None, "{command} promises nothing false");
        }
    }

    #[test]
    fn set_names_sets_the_collation_literal_comparisons_use() {
        use super::{collation_byte, connection_collation, set_names_target};

        // The charset's default collation, as MySQL applies it.
        assert_eq!(
            set_names_target("utf8mb4"),
            Ok(("utf8mb4".to_owned(), "utf8mb4_0900_ai_ci"))
        );
        assert_eq!(
            set_names_target("'utf8mb4'"),
            Ok(("utf8mb4".to_owned(), "utf8mb4_0900_ai_ci"))
        );
        assert_eq!(
            set_names_target("utf8"),
            Ok(("utf8".to_owned(), "utf8mb4_general_ci"))
        );
        // An explicit COLLATE wins, including the utf8mb3 spelling.
        assert_eq!(
            set_names_target("utf8mb4 collate utf8mb4_unicode_ci"),
            Ok(("utf8mb4".to_owned(), "utf8mb4_unicode_ci"))
        );
        assert_eq!(
            set_names_target("utf8 collate utf8_general_ci"),
            Ok(("utf8".to_owned(), "utf8mb4_general_ci"))
        );
        // Unknown names are refused, never replaced by a different collation.
        assert_eq!(
            set_names_target("latin1"),
            Ok(("latin1".to_owned(), "latin1_swedish_ci"))
        );
        assert!(set_names_target("latin1 collate utf8mb4_bin").is_err());
        // A language-specific collation or a character set that is not
        // carried leaves the connection as it was: the statement fails,
        // and nothing after it compares under a stand-in.
        assert!(set_names_target("latin2 collate latin2_czech_cs").is_err());
        assert!(set_names_target("cp1250 collate cp1250_czech_cs").is_err());
        assert!(set_names_target("cp1250").is_err());
        assert!(connection_collation("latin2_czech_cs").is_err());
        assert!(connection_collation("utf8mb4_czech_ci").is_err());
        assert!(set_names_target("utf8mb4 collate latin1_bin").is_err());
        assert_eq!(
            set_names_target("koi8r"),
            Ok(("koi8r".to_owned(), "koi8r_general_ci"))
        );
        assert!(set_names_target("koi8u").is_err());
        assert!(set_names_target("utf8mb4 collate utf8mb4_de_pb_0900_ai_ci").is_err());
        assert!(set_names_target("utf8mb4 collate").is_err());
        assert_eq!(connection_collation("'UTF8MB4_BIN'"), Ok("utf8mb4_bin"));
        assert!(connection_collation("json").is_err());
        // Result metadata carries the collation's own id.
        assert_eq!(collation_byte("utf8mb4_unicode_ci", "utf8mb4"), 224);
        assert_eq!(collation_byte("utf8mb4_0900_ai_ci", "utf8mb4"), 255);
        assert_eq!(collation_byte("utf8mb4_general_ci", "utf8"), 33);
    }

    #[test]
    fn collation_connection_reports_the_session_collation() {
        let session = Session {
            collation_connection: "utf8mb4_unicode_ci",
            ..Session::default()
        };
        let output = compatibility_query("SELECT @@collation_connection", "analytics", &session)
            .expect("compatibility response");
        assert_eq!(
            output.rows[0][0],
            pintail_types::Value::Utf8("utf8mb4_unicode_ci".to_owned())
        );
    }

    #[test]
    fn a_refused_transaction_guarantee_is_not_reported_as_a_syntax_mistake() {
        use super::{AUTOCOMMIT_REQUIRED, TRANSACTION_CONTROL_UNSUPPORTED};

        for message in [TRANSACTION_CONTROL_UNSUPPORTED, AUTOCOMMIT_REQUIRED] {
            let kind = error_kind(&QueryError::Invalid(message.to_owned()));
            assert_eq!(kind.code(), 1149, "{message}");
        }
    }

    #[test]
    fn rejections_map_to_mysql_errno_and_sqlstate() {
        let expectations = [
            (SqlRejection::UnknownDatabase, 1049, *b"42000"),
            (SqlRejection::UnknownTable, 1146, *b"42S02"),
            (SqlRejection::UnknownColumn, 1054, *b"42S22"),
            (SqlRejection::AmbiguousColumn, 1052, *b"23000"),
            (SqlRejection::UngroupedColumn, 1055, *b"42000"),
            (SqlRejection::MixedAggregateColumn, 1140, *b"42000"),
            (SqlRejection::GroupFunctionMisplaced, 1111, *b"HY000"),
            (SqlRejection::ParameterCount, 1582, *b"42000"),
            (SqlRejection::OutOfRange, 1690, *b"22003"),
            (SqlRejection::CollationMixOfTwo, 1267, *b"HY000"),
            (SqlRejection::CollationMixOfSeveral, 1271, *b"HY000"),
            (
                SqlRejection::Regex(pintail_exec::RegexError::IllegalArgument),
                3685,
                *b"HY000",
            ),
            (
                SqlRejection::Regex(pintail_exec::RegexError::InvalidBackReference),
                3694,
                *b"HY000",
            ),
            (
                SqlRejection::Regex(pintail_exec::RegexError::LookBehindLimit),
                3695,
                *b"HY000",
            ),
            (
                SqlRejection::Regex(pintail_exec::RegexError::StackOverflow),
                3698,
                *b"HY000",
            ),
            (
                SqlRejection::Regex(pintail_exec::RegexError::Timeout),
                3699,
                *b"HY000",
            ),
            (
                SqlRejection::Regex(pintail_exec::RegexError::NumberTooBig),
                4007,
                *b"HY000",
            ),
            (SqlRejection::IncorrectValue, 1525, *b"HY000"),
        ];
        for (rejection, errno, sqlstate) in expectations {
            let kind = error_kind(&QueryError::Rejected {
                rejection,
                message: String::new(),
            });
            assert_eq!(kind.code(), errno, "{rejection:?}");
            assert_eq!(kind.sql_state(), &sqlstate, "{rejection:?}");
        }
    }
    use pintail_protocol::value::decode_binary_value;
    use pintail_protocol::{ColumnFlags, ColumnType, ParameterType};
    use pintail_sql::DEFAULT_TEXT_COLLATION;
    use pintail_types::DataType;
    use sha1::{Digest as _, Sha1};

    use super::{
        LOGIN_TIMEOUT, RunningQueryGuard, Session, Sha256, compatibility_query, kill_query,
        mysql_column, placeholder_offsets, substitute_parameters, verify_caching_sha2,
        verify_native_password, wire_key_matches_cleartext,
    };
    use crate::QueryField;

    #[test]
    fn json_results_advertise_mysql_json_metadata() {
        let column = mysql_column(
            &QueryField {
                wire_column: None,
                name: "document".to_owned(),
                data_type: Some(DataType::Json),
                nullable: true,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: None,
            },
            1024,
            "utf8mb4",
            255,
        );
        assert_eq!(column.coltype, ColumnType::MysqlTypeJson);
    }

    #[test]
    fn a_timestamp_column_advertises_mysql_type_timestamp() {
        // Same values as a DATETIME on the wire; the type byte is what lets
        // clients apply session-timezone semantics the way MySQL's own
        // TIMESTAMP does. Without the flag this advertised DATETIME (12).
        let stamped = mysql_column(
            &QueryField {
                wire_column: None,
                name: "updated_at".to_owned(),
                data_type: Some(DataType::DateTime64 { fsp: 6 }),
                nullable: true,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: true,
                wire_hint: None,
            },
            1024,
            "utf8mb4",
            255,
        );
        assert_eq!(stamped.coltype, ColumnType::MysqlTypeTimestamp);
        let plain = mysql_column(
            &QueryField {
                wire_column: None,
                name: "created_at".to_owned(),
                data_type: Some(DataType::DateTime64 { fsp: 0 }),
                nullable: false,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: None,
            },
            1024,
            "utf8mb4",
            255,
        );
        assert_eq!(plain.coltype, ColumnType::MysqlTypeDatetime);
    }

    #[test]
    fn result_columns_preserve_numeric_binary_and_nullability_flags() {
        let unsigned = mysql_column(
            &QueryField {
                wire_column: None,
                name: "ordinal_position".to_owned(),
                data_type: Some(DataType::UInt64),
                nullable: false,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: None,
            },
            1024,
            "utf8mb4",
            255,
        );
        assert_eq!(unsigned.coltype, ColumnType::MysqlTypeLonglong);
        assert!(unsigned.colflags.contains(ColumnFlags::UNSIGNED_FLAG));
        assert!(unsigned.colflags.contains(ColumnFlags::NOT_NULL_FLAG));

        let nullable_text = mysql_column(
            &QueryField {
                wire_column: None,
                name: "column_default".to_owned(),
                data_type: Some(DataType::Utf8),
                nullable: true,
                collation: Some(DEFAULT_TEXT_COLLATION.to_owned()),
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: None,
            },
            1024,
            "utf8mb4",
            255,
        );
        assert_eq!(nullable_text.coltype, ColumnType::MysqlTypeVarString);
        assert!(!nullable_text.colflags.contains(ColumnFlags::NOT_NULL_FLAG));

        let binary = mysql_column(
            &QueryField {
                wire_column: None,
                name: "payload".to_owned(),
                data_type: Some(DataType::Binary),
                nullable: true,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: None,
            },
            1024,
            "utf8mb4",
            255,
        );
        assert_eq!(binary.coltype, ColumnType::MysqlTypeBlob);
        assert!(binary.colflags.contains(ColumnFlags::BINARY_FLAG));
        assert_eq!(nullable_text.character_set, 255);
        assert_eq!(binary.character_set, 63);
    }

    #[test]
    fn result_columns_report_decimal_and_temporal_scale() {
        let decimal = mysql_column(
            &QueryField {
                wire_column: None,
                name: "amount".to_owned(),
                data_type: Some(DataType::Decimal {
                    precision: 18,
                    scale: 4,
                }),
                nullable: false,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: None,
            },
            1024,
            "utf8mb4",
            255,
        );
        assert_eq!(decimal.decimals, 4);
        assert_eq!(decimal.column_length, 20);
        assert_eq!(decimal.character_set, 63);

        let datetime = mysql_column(
            &QueryField {
                wire_column: None,
                name: "created_at".to_owned(),
                data_type: Some(DataType::DateTime64 { fsp: 6 }),
                nullable: false,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: None,
            },
            1024,
            "utf8mb4",
            255,
        );
        assert_eq!(datetime.decimals, 6);
        assert_eq!(datetime.column_length, 26);
    }

    #[test]
    fn connection_settings_keep_socket_a_string_for_tcp_only_servers() {
        use pintail_types::Value;
        let output = compatibility_query(
            "SELECT @@socket, @@max_allowed_packet, @@wait_timeout",
            "analytics",
            &Session::default(),
        )
        .unwrap();
        assert_eq!(output.fields.len(), 3);
        assert_eq!(output.fields[0].name, "@@socket");
        assert_eq!(output.rows[0][0], Value::Utf8(String::new()));
        assert!(matches!(output.rows[0][1], Value::UInt64(_)));
        assert!(matches!(output.rows[0][2], Value::UInt64(_)));
        let versions = compatibility_query(
            "SELECT @@version, @@GLOBAL.version",
            "analytics",
            &Session::default(),
        )
        .unwrap();
        assert_eq!(versions.fields.len(), 2);
        assert_eq!(versions.rows[0][0], versions.rows[0][1]);
    }

    #[test]
    fn wire_hints_advertise_mysqls_own_types() {
        // The values stay variable-width text; the advertised column type,
        // width, and binary charset match what MySQL reports for these
        // functions (measured: TIME 11, DATETIME 12, LONG_BLOB 251).
        for (hint, coltype, length) in [
            (
                crate::engine::WireTypeHint::Time,
                ColumnType::MysqlTypeTime,
                17,
            ),
            (
                crate::engine::WireTypeHint::Datetime,
                ColumnType::MysqlTypeDatetime,
                26,
            ),
        ] {
            let column = mysql_column(
                &QueryField {
                    wire_column: None,
                    name: "value".to_owned(),
                    data_type: Some(DataType::Utf8),
                    nullable: true,
                    collation: None,
                    group_concat: false,
                    geometry: false,
                    timestamp: false,
                    wire_hint: Some(hint),
                },
                1024,
                "utf8mb4",
                255,
            );
            assert_eq!(column.coltype, coltype);
            assert_eq!(column.column_length, length);
            assert_eq!(column.character_set, 63);
        }
        // JSON text is LONG_BLOB stamped with the CONNECTION's collation id,
        // like any text result (measured: a mysql2 client that negotiated
        // 224 sees 224). The binary charset here turned every JSON_UNQUOTE
        // answer into a raw Buffer; a fixed 46 diverged the same way for
        // any client that negotiated something else.
        let column = mysql_column(
            &QueryField {
                wire_column: None,
                name: "value".to_owned(),
                data_type: Some(DataType::Utf8),
                nullable: true,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: Some(crate::engine::WireTypeHint::JsonText),
            },
            1024,
            "utf8mb4",
            224,
        );
        assert_eq!(column.coltype, ColumnType::MysqlTypeLongBlob);
        assert_eq!(column.column_length, u32::MAX);
        assert_eq!(column.character_set, 224);
    }

    #[test]
    fn group_concat_metadata_follows_the_session_limit_threshold() {
        let field = QueryField {
            wire_column: None,
            name: "labels".to_owned(),
            data_type: Some(DataType::Utf8),
            nullable: true,
            collation: Some(DEFAULT_TEXT_COLLATION.to_owned()),
            group_concat: true,
            geometry: false,
            timestamp: false,
            wire_hint: None,
        };
        assert_eq!(
            mysql_column(&field, 512, "utf8mb4", 255).coltype,
            ColumnType::MysqlTypeVarString
        );
        assert_eq!(
            mysql_column(&field, 513, "utf8mb4", 255).coltype,
            ColumnType::MysqlTypeBlob
        );
    }

    #[test]
    fn text_result_metadata_follows_the_session_charset() {
        let field = QueryField {
            wire_column: None,
            name: "label".to_owned(),
            data_type: Some(DataType::Utf8),
            nullable: false,
            collation: Some(DEFAULT_TEXT_COLLATION.to_owned()),
            group_concat: false,
            geometry: false,
            timestamp: false,
            wire_hint: None,
        };
        assert_eq!(mysql_column(&field, 1024, "utf8mb3", 255).character_set, 33);
        let binary = mysql_column(&field, 1024, "binary", 255);
        assert_eq!(binary.character_set, 63);
        assert!(binary.colflags.contains(ColumnFlags::BINARY_FLAG));
        assert_eq!(
            mysql_column(&field, 1024, "utf8mb4", 255).character_set,
            255
        );
        // The handshake-negotiated collation id travels into text metadata:
        // a mysql2 client that negotiated 224 sees 224, as MySQL answers.
        assert_eq!(
            mysql_column(&field, 1024, "utf8mb4", 224).character_set,
            224
        );
    }

    #[test]
    fn renders_temporal_prepared_parameters_as_mysql_literals() {
        // Decodes the same raw EXECUTE-parameter bytes the wire actually
        // sends, through the crate's own decoder, then through
        // parameter_literal — the full path pintail-wire uses, not a
        // reimplementation of the byte layout to test against itself.
        let literal = |tag, body: &[u8]| {
            let parameter = ParameterType {
                column_type: tag,
                unsigned: false,
            };
            let (value, _) = decode_binary_value(parameter, body).expect("decode");
            super::parameter_literal(&value).expect("literal")
        };
        let date_tag = ColumnType::MysqlTypeDate as u8;
        let time_tag = ColumnType::MysqlTypeTime as u8;

        assert_eq!(literal(date_tag, &[4, 0xE8, 0x07, 2, 29]), "'2024-02-29'");
        assert_eq!(
            literal(date_tag, &[7, 0xE8, 0x07, 2, 29, 12, 34, 56]),
            "'2024-02-29 12:34:56'"
        );
        assert_eq!(
            literal(
                date_tag,
                &[11, 0xE8, 0x07, 2, 29, 12, 34, 56, 0x40, 0xE2, 0x01, 0]
            ),
            "'2024-02-29 12:34:56.123456'"
        );
        assert_eq!(literal(date_tag, &[0]), "'0000-00-00'");
        assert_eq!(
            literal(time_tag, &[8, 1, 2, 0, 0, 0, 3, 4, 5]),
            "'-51:04:05'"
        );
        assert_eq!(
            literal(time_tag, &[12, 0, 0, 0, 0, 0, 2, 3, 4, 0x40, 0xE2, 0x01, 0]),
            "'02:03:04.123456'"
        );
    }

    #[test]
    fn verifies_mysql_native_password_challenges() {
        let password = b"pk_wire_secret";
        let salt = b"12345678901234567890";
        let stage_one = Sha1::digest(password);
        let stage_two = Sha1::digest(stage_one);
        let challenge = Sha1::digest([salt.as_slice(), stage_two.as_slice()].concat());
        let response = stage_one
            .iter()
            .zip(challenge)
            .map(|(left, right)| left ^ right)
            .collect::<Vec<_>>();
        assert!(verify_native_password(&stage_two, salt, &response));
        assert!(!verify_native_password(&stage_two, salt, &[0; 20]));
    }

    fn stub_query_key() -> pintail_meta::ApiKeyRecord {
        pintail_meta::ApiKeyRecord {
            id: "key_test".to_owned(),
            database_id: "db_test".to_owned(),
            name: "test".to_owned(),
            sha256: Vec::new(),
            mysql_native_password_hash: None,
            caching_sha2_password_hash: None,
            enabled: true,
            scopes_json: "[\"query\"]".to_owned(),
            expires_at: None,
            last_used_at: None,
            created_at: String::new(),
        }
    }

    #[test]
    fn cleartext_full_auth_matches_stored_verifiers() {
        let password = b"pt_key_secret_0123456789";
        let caching = Sha256::digest(Sha256::digest(password)).to_vec();
        let native = Sha1::digest(Sha1::digest(password)).to_vec();
        let key = pintail_meta::ApiKeyRecord {
            caching_sha2_password_hash: Some(caching),
            mysql_native_password_hash: None,
            ..stub_query_key()
        };
        assert!(wire_key_matches_cleartext(&key, password));
        assert!(!wire_key_matches_cleartext(&key, b"wrong"));
        let key = pintail_meta::ApiKeyRecord {
            caching_sha2_password_hash: None,
            mysql_native_password_hash: Some(native),
            ..stub_query_key()
        };
        assert!(wire_key_matches_cleartext(&key, password));
        let key = pintail_meta::ApiKeyRecord {
            enabled: false,
            ..stub_query_key()
        };
        assert!(!wire_key_matches_cleartext(&key, password));
    }

    #[test]
    fn kill_query_cancels_only_registered_connections() {
        let cancellation = pintail_exec::ExecutionCancellation::new();
        {
            let _guard = RunningQueryGuard::register(913, &cancellation);
            assert!(kill_query(913));
        }
        // The guard dropped with the statement: the id is gone.
        assert!(!kill_query(913));
        assert!(!kill_query(914));
    }

    #[test]
    fn verifies_caching_sha2_fast_auth_responses() {
        let password = b"pk_wire_secret";
        let nonce = b"12345678901234567890";
        // Client-side scramble per mysql_common:
        // XOR(SHA256(password), SHA256(SHA256(SHA256(password)) || nonce)).
        let stage_one = Sha256::digest(password);
        let verifier = Sha256::digest(stage_one);
        let challenge = Sha256::digest([verifier.as_slice(), nonce.as_slice()].concat());
        let response = stage_one
            .iter()
            .zip(challenge)
            .map(|(left, right)| left ^ right)
            .collect::<Vec<_>>();
        assert!(verify_caching_sha2(&verifier, nonce, &response));
        assert!(!verify_caching_sha2(&verifier, nonce, &[0; 32]));
        assert!(!verify_caching_sha2(
            &verifier,
            b"09876543210987654321",
            &response
        ));
    }

    #[test]
    fn substitutes_only_unquoted_placeholders() {
        let sql = "SELECT '?', `?`, value FROM events WHERE id = ? AND name = ?";
        assert_eq!(placeholder_offsets(sql).len(), 2);
        assert_eq!(
            substitute_parameters(sql, &["7".to_owned(), "'launch'".to_owned()]).unwrap(),
            "SELECT '?', `?`, value FROM events WHERE id = 7 AND name = 'launch'"
        );
    }

    #[test]
    fn a_text_parameter_in_limit_or_offset_is_the_count_mysql_reads() {
        // Measured against MySQL 8.4 over the binary protocol.
        for (text, count) in [
            ("20", 20),
            (" 2 ", 2),
            ("2.9", 2),
            ("2abc", 2),
            ("+3", 3),
            ("003", 3),
            ("", 0),
            ("abc", 0),
            ("-0", 0),
            ("-1", u64::MAX),
            ("99999999999999999999999", u64::MAX),
            ("\t2", 2),
            ("\n2", 0),
            ("\r2", 0),
        ] {
            assert_eq!(super::parameter_count(text), count, "{text:?}");
        }
    }

    /// What EXECUTE substitutes for a binary parameter, by its value and
    /// declared wire type. Measured against MySQL 8.4: a text count is
    /// read, a NULL count is 0, a DECIMAL or floating-point count is
    /// refused, and the same text outside LIMIT stays text.
    #[test]
    fn an_execute_parameter_in_limit_is_a_count_or_refused() {
        use pintail_protocol::BinaryValue;
        const VARCHAR: u8 = 253;
        const NEWDECIMAL: u8 = 246;
        const NULL: u8 = 6;
        const DOUBLE: u8 = 5;
        let sql = "SELECT ? AS code FROM t LIMIT ?";
        let statement = super::Prepared {
            parse_mode: pintail_sql::ParseMode::default(),
            sql: sql.to_owned(),
            parameters: 2,
            parameter_types: None,
            used_long_data: false,
            limit_parameters: placeholder_preview_literals(sql)
                .iter()
                .map(|preview| preview == "0")
                .collect(),
            integer_cast_parameters: vec![false, false],
            parameter_columns: Vec::new(),
            nullable: vec![true],
        };
        let literal = |index, value: &BinaryValue, column_type| {
            super::execute_literal(&statement, index, value, column_type, None)
        };
        let text = |value: &str| BinaryValue::Bytes(value.as_bytes().to_vec());
        assert_eq!(literal(1, &text(" 2 "), VARCHAR), Ok("2".to_owned()));
        assert_eq!(literal(0, &text("002"), VARCHAR), Ok("'002'".to_owned()));
        assert_eq!(literal(1, &BinaryValue::Null, NULL), Ok("0".to_owned()));
        assert_eq!(
            literal(1, &BinaryValue::Null, NEWDECIMAL),
            Ok("0".to_owned())
        );
        assert!(literal(1, &text("2.5"), NEWDECIMAL).is_err());
        assert!(literal(1, &BinaryValue::Double(2.0), DOUBLE).is_err());
    }

    fn placeholder_preview_literals(sql: &str) -> Vec<String> {
        super::preview_literals(&super::pagination_placeholders(sql))
    }

    /// Each parameter is found where it is, over lines and characters of
    /// several bytes, and a hundred thousand take no longer than their
    /// text.
    #[test]
    fn many_parameters_are_found_in_one_walk() {
        let list = |count: usize| {
            (0..count)
                .map(|id| match id % 3 {
                    0 => "?",
                    1 => "'\u{e9}?\u{1f600}', ?",
                    _ => "\n CONCAT(?, '\u{e9}')",
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let sql = format!("SELECT {} FROM t\nLIMIT ?, ?", list(9));
        let columns = super::parameter_columns(&sql);
        let found = columns
            .iter()
            .flatten()
            .flat_map(|column| column.parameters.clone())
            .collect::<Vec<_>>();
        assert_eq!(found, (0..9).collect::<Vec<_>>());
        assert_eq!(columns.len(), 12);
        let mut expected = vec!["NULL"; 9];
        expected.extend(["0", "0"]);
        assert_eq!(placeholder_preview_literals(&sql), expected);

        let sql = format!("SELECT {} FROM t", list(100_000));
        let started = std::time::Instant::now();
        assert_eq!(super::pagination_placeholders(&sql).len(), 100_000);
        assert_eq!(
            super::parameter_columns(&sql).iter().flatten().count(),
            100_000
        );
        let taken = started.elapsed();
        assert!(taken.as_secs() < 20, "{taken:?}");
    }

    #[test]
    fn only_limit_and_offset_parameters_are_counts() {
        // `offset` qualified, or as a column of its own, is a name: the
        // parameter after it is an ordinary value and keeps its text.
        assert_eq!(
            placeholder_preview_literals("SELECT t.offset, ? AS code FROM t"),
            vec!["NULL"]
        );
        assert_eq!(
            placeholder_preview_literals("SELECT offset, ? AS code FROM t LIMIT ?"),
            vec!["NULL", "0"]
        );
        assert_eq!(
            placeholder_preview_literals("SELECT t.limit, ? FROM t LIMIT ? OFFSET ?"),
            vec!["NULL", "0", "0"]
        );
        assert_eq!(
            placeholder_preview_literals("SELECT id FROM t WHERE offset = ? AND code = ?"),
            vec!["NULL", "NULL"]
        );
        assert_eq!(
            placeholder_preview_literals("SELECT id FROM docs WHERE docs.limit = ? LIMIT ?, ?"),
            vec!["NULL", "0", "0"]
        );
    }

    #[test]
    fn prepared_preview_uses_integers_only_for_limit_and_offset() {
        assert_eq!(
            placeholder_preview_literals("SELECT * FROM events WHERE name = ? LIMIT ? OFFSET ?"),
            vec!["NULL", "0", "0"]
        );
        assert_eq!(
            placeholder_preview_literals(
                "SELECT (SELECT id FROM events LIMIT ?) AS picked, ? AS label LIMIT ?, ?"
            ),
            vec!["0", "NULL", "0", "0"]
        );
        assert_eq!(
            placeholder_preview_literals("SELECT '?' AS literal LIMIT ?"),
            vec!["0"]
        );
    }

    #[test]
    fn sql_mode_refuses_modes_that_would_change_results() {
        assert!(super::reject_unsupported_sql_modes("REAL_AS_FLOAT").is_ok());
        assert!(super::reject_unsupported_sql_modes("HIGH_NOT_PRECEDENCE").is_ok());
        // ANSI expands into the supported parsing and numeric flags.
        assert!(super::reject_unsupported_sql_modes("ANSI").is_ok());
        // Refusal must survive being buried in a list, which is how clients
        // actually send sql_mode.
        assert!(
            super::reject_unsupported_sql_modes("STRICT_TRANS_TABLES,DB2,NO_ZERO_DATE").is_err()
        );
    }

    #[test]
    fn sql_mode_accepts_modes_that_are_genuinely_inert_here() {
        // Write and DDL modes have nothing to act on in a read-only
        // replica, so accepting them is honest rather than a silent no-op.
        for mode in [
            "",
            "STRICT_TRANS_TABLES",
            "ANSI_QUOTES,PIPES_AS_CONCAT,NO_BACKSLASH_ESCAPES",
            "ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,\
ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION",
        ] {
            assert!(
                super::reject_unsupported_sql_modes(mode).is_ok(),
                "{mode} is inert on a read-only replica and must be accepted"
            );
        }
        // The default session value must not refuse itself.
        assert!(
            super::reject_unsupported_sql_modes(&super::Session::default().sql_mode).is_ok(),
            "the default sql_mode must be settable"
        );
    }

    #[test]
    fn placeholder_scanning_ignores_comments() {
        // A comment must not contribute placeholders, and a keyword inside
        // one must not flip clause context. Both scanners share one view of
        // what is executable, so they cannot disagree on the count.
        assert_eq!(
            placeholder_offsets("SELECT ? FROM t -- ? trailing\nWHERE x = ?").len(),
            2
        );
        assert_eq!(placeholder_offsets("SELECT ? FROM t # ? trailing").len(), 1);
        assert_eq!(placeholder_offsets("SELECT /* ? */ ? FROM t").len(), 1);
        // MySQL executes a version comment, so a parameter inside one counts.
        assert_eq!(placeholder_offsets("SELECT /*!40001 ? */ FROM t").len(), 1);
        assert_eq!(placeholder_offsets("SELECT 1 /*!999999 + ? */").len(), 0);
        // The comment's body is SQL, so a quoted '?' in there is text.
        for sql in [
            "SELECT ?, /*! '?' */ FROM t",
            "SELECT /*!80000 \"?\", ? */ AS `a?` FROM t",
            "SELECT ? /*! AS `a?` */ FROM t",
        ] {
            assert_eq!(placeholder_offsets(sql).len(), 1, "{sql}");
        }

        // Nested comments are read without a call for each: a statement of
        // nothing but openings neither runs out of stack nor takes long.
        for (opening, seen) in [("/*!", 1), ("/*!80000 ", 1), ("/*! /* ", 0)] {
            let sql = format!("SELECT {}?", opening.repeat((1 << 20) / opening.len()));
            assert_eq!(placeholder_offsets(&sql).len(), seen, "{opening}");
        }
        assert_eq!(
            placeholder_offsets("SELECT /*! /*! ? '?' */ ? */ FROM t").len(),
            2
        );

        // "limit" inside a comment previously flipped the clause context and
        // produced an integer preview for an ordinary expression parameter.
        assert_eq!(
            placeholder_preview_literals("SELECT /* limit */ ? FROM t"),
            vec!["NULL"]
        );
        assert_eq!(
            placeholder_preview_literals("SELECT ? FROM t -- limit\nLIMIT ?"),
            vec!["NULL", "0"]
        );
    }

    #[test]
    fn version_system_variable_matches_mysql_client_probes() {
        let output = compatibility_query("SELECT @@version", "analytics", &Session::default())
            .expect("compatibility response");
        assert_eq!(output.fields[0].name, "@@version");
        assert!(matches!(
            &output.rows[0][0],
            pintail_types::Value::Utf8(value) if value.starts_with("8.4.0-pintail-")
        ));
        let casing = compatibility_query(
            "SELECT @@lower_case_table_names",
            "analytics",
            &Session::default(),
        )
        .expect("compatibility response");
        assert_eq!(casing.rows, vec![vec![pintail_types::Value::UInt64(2)]]);
        assert!(
            compatibility_query("SELECT 1, @@version", "analytics", &Session::default()).is_none(),
            "a mixed projection is the engine's to answer, not one column of it"
        );
    }

    /// A peer that opens a socket and then says nothing must be let go.
    ///
    /// This is the half-open socket a firewall leaves behind when it drops an
    /// idle flow. Before the pre-authentication exchange had a deadline the
    /// task blocked on that read forever, holding its descriptors, and enough
    /// of them stopped the server accepting anybody at all.
    /// Statements that differ only in their constants are one shape, so a
    /// shape found to need a worker is not offered inline again under a
    /// different literal.
    #[test]
    fn a_shape_ignores_literals_and_nothing_else() {
        use super::shape_hash;
        assert_eq!(
            shape_hash("SELECT a FROM t WHERE id = 1 AND name = 'x'"),
            shape_hash("SELECT a FROM t WHERE id = 99 AND name = 'it''s \\' y'"),
        );
        assert_ne!(
            shape_hash("SELECT a FROM t WHERE id = 1"),
            shape_hash("SELECT a FROM t WHERE id > 1"),
        );
        assert_ne!(
            shape_hash("SELECT a FROM t WHERE id = 1"),
            shape_hash("SELECT b FROM t WHERE id = 1"),
        );
    }

    #[tokio::test]
    async fn a_client_that_never_finishes_the_handshake_is_dropped() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            // The read the pre-auth path performs, under a deadline short
            // enough to assert on.
            super::within(std::time::Duration::from_millis(50), async move {
                let mut byte = [0_u8; 1];
                loop {
                    stream.readable().await?;
                    match stream.try_read(&mut byte) {
                        Ok(0) => return Ok(()),
                        Ok(_) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(error) => return Err(error),
                    }
                }
            })
            .await
        });
        // Connect, then hold the socket open without ever writing.
        let _client = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect");
        let outcome = server.await.expect("server task");
        assert_eq!(
            outcome.expect_err("the silent client must time out").kind(),
            std::io::ErrorKind::TimedOut,
        );
    }

    #[test]
    fn the_login_deadline_is_more_generous_than_mysql_but_still_bounded() {
        // Generous enough for a TLS handshake on a slow link, short enough
        // that a stalled peer cannot hold descriptors for long.
        assert!(LOGIN_TIMEOUT >= std::time::Duration::from_secs(10));
        assert!(LOGIN_TIMEOUT <= std::time::Duration::from_secs(60));
    }
}

/// Rows one wire result may carry. A `MySQL` client has no way to learn that
/// a result stopped short - the protocol has no "and more" marker - so a
/// capped result read as a complete one: a report over 43,000 rows arrived
/// with 10,000 and no error. Unset, or zero, leaves a result bounded by the
/// per-query memory ceiling alone, which already holds the encoded copy;
/// `PINTAIL_MAX_RESULT_ROWS` sets a row ceiling, and a result that reaches
/// it is refused rather than cut.
fn max_result_rows() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        max_result_rows_from(std::env::var("PINTAIL_MAX_RESULT_ROWS").ok().as_deref())
    })
}

fn max_result_rows_from(value: Option<&str>) -> usize {
    match value.and_then(|value| value.trim().parse::<usize>().ok()) {
        Some(0) | None => usize::MAX,
        Some(rows) => rows,
    }
}

/// A result the row ceiling stopped is an error, never a shorter answer.
fn refuse_truncated(output: QueryOutput) -> Result<QueryOutput, QueryError> {
    if output.truncated {
        return Err(crate::engine::result_ceiling_error(output.rows.len()));
    }
    Ok(output)
}

#[cfg(test)]
mod result_ceiling_tests {
    use super::max_result_rows_from;

    #[test]
    fn an_unset_or_zero_ceiling_leaves_results_whole() {
        assert_eq!(max_result_rows_from(None), usize::MAX);
        assert_eq!(max_result_rows_from(Some("0")), usize::MAX);
        assert_eq!(max_result_rows_from(Some("not a number")), usize::MAX);
        assert_eq!(max_result_rows_from(Some(" 250000 ")), 250_000);
    }

    /// A composite mode names a set of members, and both the set and the
    /// reported list are `MySQL` 8.4's own, captured from the server.
    #[test]
    fn a_composite_sql_mode_expands_to_the_members_it_names() {
        assert_eq!(
            super::expanded_sql_mode("TRADITIONAL"),
            "STRICT_TRANS_TABLES,STRICT_ALL_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,\
             ERROR_FOR_DIVISION_BY_ZERO,TRADITIONAL,NO_ENGINE_SUBSTITUTION"
        );
        // The members it names are the ones that take effect - reading only
        // the composite's name for strictness left zero dates permitted.
        let mode = pintail_sql::ParseMode::from_sql_mode(&super::expanded_sql_mode("TRADITIONAL"));
        assert!(mode.strict && mode.no_zero_date && mode.no_zero_in_date);
        // A mode naming no composite is passed through as written.
        assert_eq!(
            super::expanded_sql_mode("NO_ENGINE_SUBSTITUTION"),
            "NO_ENGINE_SUBSTITUTION"
        );
        assert_eq!(super::expanded_sql_mode(""), "");
        // ANSI keeps its own expansion, and its name, unchanged.
        assert_eq!(
            super::expanded_sql_mode("ANSI"),
            "REAL_AS_FLOAT,PIPES_AS_CONCAT,ANSI_QUOTES,IGNORE_SPACE,ONLY_FULL_GROUP_BY,ANSI"
        );
    }

    #[test]
    fn max_allowed_packet_is_read_only_in_a_session() {
        let directory = tempfile::tempdir().unwrap();
        let backend = super::Backend::new(
            directory.path(),
            &directory.path().join("meta.db"),
            1024,
            super::WireLimits::default(),
        );
        for statement in [
            "SET max_allowed_packet = 1024",
            "SET SESSION max_allowed_packet = 1024",
            "SET @@session.max_allowed_packet = 1024",
            "SET @@max_allowed_packet = 1024",
        ] {
            let error = backend.apply_session_command(statement).unwrap_err();
            assert_eq!(
                error,
                "SESSION variable 'max_allowed_packet' is read-only. Use SET GLOBAL to assign the value",
                "{statement}"
            );
            assert_eq!(super::session_command_error_kind(&error).code(), 1621);
        }
        assert_eq!(
            super::session_command_error_kind("Unknown or incorrect time zone: 'x'").code(),
            1210
        );
        let session = backend.session.lock().unwrap().clone();
        let output = super::compatibility_query(
            "SELECT @@max_allowed_packet, @@session.max_allowed_packet",
            "local",
            &session,
        )
        .unwrap();
        assert_eq!(
            output.rows[0],
            vec![pintail_types::Value::UInt64(67_108_864); 2]
        );
    }

    #[test]
    fn configured_sql_mode_survives_session_changes_and_reset() {
        let mode = super::configured_sql_mode(Some("NO_ENGINE_SUBSTITUTION")).unwrap();
        assert!(super::configured_sql_mode(Some("DB2")).is_err());
        assert_eq!(
            super::configured_sql_mode(None).unwrap(),
            super::DEFAULT_SQL_MODE
        );
        assert_eq!(super::configured_sql_mode(Some("")).unwrap(), "");
        let directory = tempfile::tempdir().unwrap();
        let mut backend = super::Backend::new(
            directory.path(),
            &directory.path().join("meta.db"),
            1024,
            super::WireLimits::default(),
        );
        backend.use_default_sql_mode(&mode);
        backend
            .apply_session_command("SET sql_mode='STRICT_ALL_TABLES'")
            .unwrap();
        let session = backend.session.lock().unwrap().clone();
        let output = super::compatibility_query(
            "SELECT @@global.sql_mode,@@session.sql_mode",
            "local",
            &session,
        )
        .unwrap();
        assert_eq!(
            output.rows[0],
            vec![
                pintail_types::Value::Utf8(mode.clone()),
                pintail_types::Value::Utf8("STRICT_ALL_TABLES".into())
            ]
        );
        backend
            .apply_session_command("SET sql_mode=DEFAULT")
            .unwrap();
        assert_eq!(backend.session.lock().unwrap().sql_mode, mode);
        backend
            .apply_session_command("SET sql_mode='STRICT_ALL_TABLES'")
            .unwrap();
        backend
            .apply_session_command("SET sql_mode=@@global.sql_mode")
            .unwrap();
        assert_eq!(backend.session.lock().unwrap().sql_mode, mode);
        assert_eq!(backend.fresh_session().sql_mode, mode);
    }

    #[test]
    fn a_session_starts_in_the_sources_global_time_zone() {
        assert_eq!(
            super::source_time_zone(Some(
                r#"{"server":{"version":"8.4.0","time_zone":"+00:00"}}"#
            )),
            Some("+00:00".to_owned())
        );
        assert_eq!(
            super::source_time_zone(Some(r#"{"server":{"version":"8.4.0"}}"#)),
            None
        );
        assert_eq!(super::source_time_zone(None), None);
    }

    #[test]
    fn a_string_cast_to_an_integer_parameter_converts_as_mysql_does() {
        assert_eq!(super::parameter_integer("18446744073709551615"), i64::MAX);
        assert_eq!(super::parameter_integer("-99999999999999999999"), i64::MIN);
        assert_eq!(super::parameter_integer("-1"), -1);
        assert_eq!(super::parameter_integer("1.5"), 2);
        assert_eq!(super::parameter_integer(" 5"), 5);
        assert_eq!(super::parameter_integer("2.5e1"), 25);
        assert_eq!(super::parameter_integer("abc"), 0);
        assert_eq!(
            super::integer_cast_parameters(
                "SELECT CAST(? AS UNSIGNED), cast( ? as signed integer ), ?, CAST(? AS DECIMAL(5,2)), ?"
            ),
            [true, true, false, false, false]
        );
    }

    #[test]
    fn prepared_text_columns_carry_mysqls_parameter_widths() {
        let columns = super::parameter_columns(
            "SELECT ? AS value, HEX(?), UPPER(?), CONCAT(?, 'x'), LEFT(?, 2), id FROM t WHERE id = ?",
        );
        let described = columns
            .iter()
            .map(|column| {
                column
                    .as_ref()
                    .map(|column| (column.parameters.clone(), column.width))
            })
            .collect::<Vec<_>>();
        assert_eq!(
            described,
            [
                Some((vec![0], Some(16_383))),
                Some((vec![1], Some(32_766))),
                Some((vec![2], Some(16_383))),
                Some((vec![3], Some(16_384))),
                Some((vec![4], Some(2))),
                None,
            ]
        );
        assert!(super::parameter_columns("SELECT * FROM t WHERE id = ?").is_empty());
    }

    #[test]
    fn a_statement_leaves_its_error_or_its_warnings_in_the_diagnostics_area() {
        let failed: Result<super::QueryOutput, super::QueryError> =
            Err(super::QueryError::Rejected {
                rejection: super::SqlRejection::OutOfRange,
                message: "BIGINT UNSIGNED value is out of range in '(cast(0 as unsigned) - 1)'"
                    .to_owned(),
            });
        let (conditions, count) = super::statement_conditions(&failed, 0, 1);
        assert_eq!(count, 1);
        assert_eq!(
            conditions,
            [super::Condition {
                level: "Error",
                code: 1690,
                sql_state: b"22003",
                message: "BIGINT UNSIGNED value is out of range in '(cast(0 as unsigned) - 1)'"
                    .to_owned(),
            }]
        );
        let (conditions, count) = super::statement_conditions(
            &Ok(super::diagnostics_output(&super::Session::default())),
            1,
            2,
        );
        assert_eq!(count, 3);
        assert_eq!(
            conditions
                .iter()
                .map(|condition| (condition.code, condition.message.as_str()))
                .collect::<Vec<_>>(),
            [
                (1365, "Division by 0"),
                (1365, "Division by 0"),
                (1260, "Row 1 was cut by GROUP_CONCAT()"),
            ]
        );
        assert!(super::sql_mode_has(
            "STRICT_TRANS_TABLES, error_for_division_by_zero",
            "ERROR_FOR_DIVISION_BY_ZERO"
        ));
        assert!(!super::sql_mode_has("", "ERROR_FOR_DIVISION_BY_ZERO"));
    }

    #[test]
    fn parameter_metadata_replaces_what_presentation_declared() {
        use pintail_protocol::{BinaryValue, Column, ColumnType};
        use pintail_types::DataType;

        let sql = "SELECT ? AS value, HEX(?)";
        let statement = super::Prepared {
            parse_mode: pintail_sql::ParseMode::default(),
            sql: sql.to_owned(),
            parameters: 2,
            parameter_types: None,
            used_long_data: false,
            limit_parameters: vec![false, false],
            integer_cast_parameters: vec![false, false],
            parameter_columns: super::parameter_columns(sql),
            nullable: vec![true, true],
        };
        let declared = |name: &str, coltype, character_set| {
            let mut column = Column::new(name.to_owned(), coltype);
            column.character_set = character_set;
            super::QueryField {
                wire_column: Some(column),
                name: name.to_owned(),
                data_type: None,
                nullable: true,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: None,
            }
        };
        let mut hex = declared("HEX(?)", ColumnType::MysqlTypeVarString, 255);
        hex.data_type = Some(DataType::Utf8);
        let mut output = super::QueryOutput {
            fields: vec![declared("value", ColumnType::MysqlTypeNull, 63), hex],
            rows: crate::ResultRows::default(),
            stats: super::QueryStats::default(),
            truncated: false,
            affected: None,
        };
        super::describe_parameters(
            &mut output.fields,
            &statement,
            &[BinaryValue::Null, BinaryValue::Bytes(vec![0, 255])],
        );
        let described = output
            .fields
            .iter()
            .map(|field| {
                let column = field.wire_column.as_ref().expect("described");
                (column.coltype, column.decimals, column.character_set)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            described,
            [
                (ColumnType::MysqlTypeVarString, 31, 255),
                (ColumnType::MysqlTypeMediumBlob, 31, 255),
            ]
        );
    }

    #[test]
    fn role_row_count_and_insert_id_answer_alone_and_inside_a_statement() {
        use pintail_types::Value;
        let session = super::Session {
            row_count: -1,
            ..super::Session::default()
        };
        let output = super::compatibility_query(
            "SELECT CURRENT_ROLE(), last_insert_id(), ROW_COUNT() AS changed",
            "analytics",
            &session,
        )
        .expect("answered by the compatibility layer");
        assert_eq!(
            output
                .fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            ["CURRENT_ROLE()", "last_insert_id()", "changed"]
        );
        assert_eq!(
            output.rows[0],
            vec![
                Value::Utf8("NONE".to_owned()),
                Value::UInt64(0),
                Value::Int64(-1)
            ]
        );
        let pinned = super::session_expression::variables(
            "SELECT id FROM t WHERE ROW_COUNT() < 0 AND LAST_INSERT_ID() = 0 AND CURRENT_ROLE() = 'NONE'",
            &session,
            usize::MAX,
        );
        for (call, answer) in [
            ("row_count()", "-1"),
            ("last_insert_id()", "0"),
            ("current_role()", "'NONE'"),
        ] {
            assert_eq!(
                pinned.get(call).map(ToString::to_string).as_deref(),
                Some(answer),
                "{call}"
            );
        }
        // The form that sets the value is not this function.
        assert!(
            super::compatibility_query("SELECT LAST_INSERT_ID(5)", "analytics", &session).is_none()
        );
    }

    /// What a statement names many times is looked up once, and the walk
    /// through a long one ends when the statement's time does.
    #[test]
    fn a_setting_named_many_times_is_looked_up_once_and_in_time() {
        let session = super::Session::default();
        let sql = format!("SELECT {}", vec!["@@version"; 200_000].join(", "));
        let pinned = super::session_expression::variables(&sql, &session, 1 << 30);
        assert!(pinned.contains_key("@@version"));

        // As many different ones, of which none is known.
        let names = (0..200_000)
            .map(|id| format!("@@none_{id}"))
            .collect::<Vec<_>>();
        let sql = format!("SELECT {}", names.join(", "));
        let parsing = std::time::Instant::now();
        drop(pintail_sql::parse_statement(&sql));
        let time = parsing.elapsed() * 2;
        let cancellation = pintail_exec::ExecutionCancellation::new();
        let started = std::time::Instant::now();
        cancellation.limit_to(started + time);
        pintail_exec::with_execution_cancellation(cancellation, || {
            super::session_expression::variables(&sql, &session, 1 << 30)
        });
        let taken = started.elapsed();
        assert!(
            taken < time * 2 + std::time::Duration::from_millis(500),
            "{taken:?} with a limit of {time:?}"
        );
    }

    #[test]
    fn connection_functions_answer_from_the_session_and_only_whole_projections() {
        use pintail_types::Value;
        let session = super::Session {
            connection_id: 41,
            user: "analytics".to_owned(),
            client_host: "10.1.2.3".to_owned(),
            ..super::Session::default()
        };
        let output = super::compatibility_query(
            "select connection_id(), user(), CURRENT_USER(), current_user, session_user(), \
             SYSTEM_USER() AS su, database(), SCHEMA() from dual limit 1",
            "analytics",
            &session,
        )
        .expect("answered by the compatibility layer");
        assert_eq!(
            output
                .fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            [
                "connection_id()",
                "user()",
                "CURRENT_USER()",
                "current_user",
                "session_user()",
                "su",
                "database()",
                "SCHEMA()"
            ]
        );
        let text = |value: &str| Value::Utf8(value.to_owned());
        assert_eq!(
            output.rows[0],
            vec![
                Value::UInt64(41),
                text("analytics@10.1.2.3"),
                text("analytics@%"),
                text("analytics@%"),
                text("analytics@10.1.2.3"),
                text("analytics@10.1.2.3"),
                text("analytics"),
                text("analytics"),
            ]
        );
        // One of them beside anything else is the engine's statement: the
        // layer once answered its first item alone.
        for engine in [
            "SELECT DATABASE(), 1",
            "SELECT USER(), name FROM t",
            "SELECT DATABASE() FROM t",
            "SELECT VERSION() LIMIT 0",
            "SELECT CONNECTION_ID() > 0",
        ] {
            assert!(
                super::compatibility_query(engine, "analytics", &session).is_none(),
                "{engine}"
            );
        }
        for (sql, mentions) in [
            ("SELECT user()", true),
            ("select Connection_Id ()", false),
            ("SELECT CURRENT_USER", true),
            ("SELECT id FROM t WHERE owner = SESSION_USER()", true),
            ("SELECT my_user(id), reuser(1), superuser FROM t", false),
            ("SELECT schema_name FROM information_schema.schemata", false),
            ("SELECT 'user()' FROM t", true),
        ] {
            assert_eq!(super::mentions_connection_function(sql), mentions, "{sql}");
        }
        // Inside a larger statement each call is pinned to its answer.
        let pinned = super::session_expression::variables(
            "SELECT id FROM t WHERE owner = USER() AND CONNECTION_ID() > 0 AND note <> current_user",
            &session,
            usize::MAX,
        );
        assert_eq!(
            pinned.get("user()").map(ToString::to_string).as_deref(),
            Some("'analytics@10.1.2.3'")
        );
        assert_eq!(
            pinned
                .get("connection_id()")
                .map(ToString::to_string)
                .as_deref(),
            Some("41")
        );
        assert!(pinned.contains_key("current_user()"));
    }

    #[test]
    fn only_statements_the_compatibility_layer_answers_skip_the_engine_check() {
        for answered in [
            "SELECT @@version",
            "select @@session.time_zone, @@sql_mode",
            "  SHOW WARNINGS",
            "show grants",
            "SELECT VERSION()",
            "select database()",
        ] {
            assert!(super::may_answer_compatibly(answered), "{answered}");
        }
        for engine in [
            "SELECT 1",
            "SELECT id FROM t WHERE note = 'show me'",
            "SELECT version FROM releases",
            "WITH v AS (SELECT 1) SELECT * FROM v",
        ] {
            assert!(!super::may_answer_compatibly(engine), "{engine}");
        }
    }
    /// A JSON document is text on the wire and converts like text.
    ///
    /// Left in utf8mb4 for a latin1 client, the client reads those bytes as
    /// latin1 and every non-ASCII character arrives encoded a second time:
    /// `["ä"]` becomes `["Ã¤"]`. The binary charset is the one case that must
    /// NOT convert - bytes asked for as bytes stay as they are.
    #[test]
    fn a_json_document_converts_into_the_connection_character_set() {
        let field = super::QueryField {
            wire_column: Some(super::Column::new("doc", super::ColumnType::MysqlTypeJson)),
            name: "doc".to_owned(),
            data_type: Some(super::DataType::Json),
            nullable: false,
            collation: Some("utf8mb4_bin".to_owned()),
            group_concat: false,
            geometry: false,
            timestamp: false,
            wire_hint: None,
        };
        let document = super::Value::Utf8("[\"ä\"]".to_owned());
        // latin1 holds this character in one byte, and that is what goes out.
        assert_eq!(
            super::wire_text_value(&document, &field, "latin1").into_owned(),
            super::Value::Binary(vec![b'[', b'"', 0xE4, b'"', b']']),
        );
        // A utf8mb4 client keeps the document's own bytes untouched.
        assert_eq!(
            super::wire_text_value(&document, &field, "utf8mb4").into_owned(),
            document,
        );
        let mut encoded = super::EncodedRows::with_capacity(1);
        super::put_encoded_text_cell(
            &mut encoded.text_row(),
            super::Cell::Text("[\"ä\"]".as_bytes()),
            &field,
            "latin1",
        );
        for row in encoded.iter() {
            assert_eq!(&row[1..], &[b'[', b'"', 0xE4, b'"', b']']);
        }
    }

    #[test]
    fn bit_cells_use_big_endian_bytes_in_both_protocols() {
        let mut declaration = super::Column::new("flags", super::ColumnType::MysqlTypeBit);
        declaration.column_length = 16;
        let field = super::QueryField {
            wire_column: Some(declaration),
            name: "flags".to_owned(),
            data_type: Some(super::DataType::UInt64),
            nullable: false,
            collation: None,
            group_concat: false,
            geometry: false,
            timestamp: false,
            wire_hint: None,
        };
        let value = super::Value::UInt64(0x12ff);
        let mut encoded = super::EncodedRows::with_capacity(2);
        super::put_text_value(&mut encoded.text_row(), &value, &field);
        super::put_text_cell(
            &mut encoded.text_row(),
            super::Cell::Unsigned(0x12ff),
            &field,
        );
        for row in encoded.iter() {
            assert_eq!(&row[1..], &[0x12, 0xff]);
        }
        assert_eq!(
            super::binary_column_value(field.wire_column.as_ref().unwrap(), &value)
                .ok()
                .unwrap(),
            Some(vec![2, 0x12, 0xff])
        );
    }

    /// Whatever a column was declared as, a value it cannot carry is never
    /// sent cut: before anything is sent the column is declared wider, and
    /// after that the result ends with an error.
    #[test]
    #[allow(clippy::too_many_lines)] // one table of declarations and values
    fn a_value_outside_its_declaration_is_never_sent_cut() {
        use super::{ColumnFlags, ColumnType, DataType, Value};
        let field = |coltype, length, unsigned, data_type| {
            let mut declaration = super::Column::new("x", coltype);
            declaration.column_length = length;
            declaration
                .colflags
                .set(ColumnFlags::UNSIGNED_FLAG, unsigned);
            super::QueryField {
                wire_column: Some(declaration),
                name: "x".to_owned(),
                data_type: Some(data_type),
                nullable: true,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: None,
            }
        };
        let text = |digits: &str| Value::Utf8(digits.to_owned());
        let tiny = ColumnType::MysqlTypeTiny;
        let big = ColumnType::MysqlTypeLonglong;
        for (declared, value, data_type, expected) in [
            ((tiny, 4, false), Value::Int64(300), DataType::Int64, big),
            ((tiny, 3, true), Value::Int64(-1), DataType::Int64, big),
            (
                (big, 20, false),
                Value::UInt64(u64::MAX),
                DataType::UInt64,
                ColumnType::MysqlTypeNewdecimal,
            ),
            (
                (big, 20, false),
                text("1.5"),
                DataType::Decimal {
                    precision: 2,
                    scale: 1,
                },
                ColumnType::MysqlTypeNewdecimal,
            ),
            (
                (big, 20, false),
                text("abc"),
                DataType::Utf8,
                ColumnType::MysqlTypeVarString,
            ),
            (
                (ColumnType::MysqlTypeBit, 8, true),
                Value::UInt64(300),
                DataType::UInt64,
                big,
            ),
            (
                (ColumnType::MysqlTypeDate, 10, false),
                text("2024-01-02 03:04:05"),
                DataType::Utf8,
                ColumnType::MysqlTypeVarString,
            ),
        ] {
            let fields = vec![field(declared.0, declared.1, declared.2, data_type)];
            // A row that fits comes first: it is encoded again too.
            let rows = vec![vec![Value::Null], vec![value.clone()]];
            let output = super::QueryOutput {
                fields,
                rows: rows.into(),
                stats: super::QueryStats::default(),
                truncated: false,
                affected: None,
            };
            let response =
                super::query_output_to_response(Ok(output), 1024, "utf8mb4", 224, true, 0);
            let super::Response::Rows(result) = response else {
                panic!("{value:?} was not answered");
            };
            assert_eq!(result.columns[0].coltype, expected, "{value:?}");
            assert_eq!(result.rows.iter().count(), 2, "{value:?}");
            assert!(
                super::binary_column_value(&result.columns[0], &value).is_ok(),
                "{value:?}"
            );
        }
        // What fits stays as it was declared.
        for value in [Value::Int64(-128), Value::Int64(127), text("5")] {
            let column = field(tiny, 4, false, DataType::Int64).wire_column.unwrap();
            assert!(super::binary_column_value(&column, &value).is_ok_and(|cell| cell.is_some()));
        }
        // A streamed result has been declared before its rows are read.
        let (begin, stream) = tokio::sync::oneshot::channel();
        let encoding = super::WireEncoding {
            group_concat_max_len: 1024,
            charset: "utf8mb4".to_owned(),
            negotiated: 224,
            binary: true,
        };
        let mut sink = super::WireSink::new(encoding, None, begin);
        let fields = [field(tiny, 4, false, DataType::Int64)];
        assert!(crate::engine::RowSink::begin(&mut sink, &fields));
        let rows = vec![vec![Value::Int64(300)]].into();
        assert!(!crate::engine::RowSink::rows(&mut sink, rows));
        let mut stream = stream.blocking_recv().unwrap();
        match stream.chunks.blocking_recv() {
            Some(super::RowChunk::Failed(_, message)) => {
                assert!(message.contains("does not fit the type"), "{message}");
            }
            _ => panic!("the stream did not end with an error"),
        }
    }

    /// `MySQL` 8.4 refuses `u8_col - u16_col` below zero, unless the
    /// session has `NO_UNSIGNED_SUBTRACTION`, which declares it signed.
    #[test]
    fn a_negative_difference_of_unsigned_columns_is_refused_as_mysql_does() {
        for (coltype, binary, unsigned) in [
            (super::ColumnType::MysqlTypeLong, true, true),
            (super::ColumnType::MysqlTypeLonglong, true, true),
            (super::ColumnType::MysqlTypeLonglong, false, true),
            (super::ColumnType::MysqlTypeLonglong, true, false),
            (super::ColumnType::MysqlTypeLonglong, false, false),
        ] {
            let mut column = super::Column::new("u - v", coltype);
            column
                .colflags
                .set(super::ColumnFlags::UNSIGNED_FLAG, unsigned);
            let field = super::QueryField {
                wire_column: Some(column),
                name: "u - v".to_owned(),
                data_type: Some(super::DataType::Int64),
                nullable: true,
                collation: None,
                group_concat: false,
                geometry: false,
                timestamp: false,
                wire_hint: None,
            };
            let rows = || vec![vec![super::Value::Int64(4)], vec![super::Value::Int64(-4)]].into();
            let output = super::QueryOutput {
                fields: vec![field.clone()],
                rows: rows(),
                stats: super::QueryStats::default(),
                truncated: false,
                affected: None,
            };
            let refusal = "BIGINT UNSIGNED value is out of range in 'u - v'";
            match super::query_output_to_response(Ok(output), 1024, "utf8mb4", 224, binary, 0) {
                super::Response::Error(kind, message) if unsigned => {
                    assert_eq!((kind.code(), message.as_str()), (1690, refusal));
                }
                super::Response::Rows(_) if !unsigned => {}
                _ => panic!("binary {binary}, unsigned {unsigned}"),
            }
            let (begin, stream) = tokio::sync::oneshot::channel();
            let encoding = super::WireEncoding {
                group_concat_max_len: 1024,
                charset: "utf8mb4".to_owned(),
                negotiated: 224,
                binary,
            };
            let mut sink = super::WireSink::new(encoding, None, begin);
            assert!(crate::engine::RowSink::begin(&mut sink, &[field]));
            assert_eq!(crate::engine::RowSink::rows(&mut sink, rows()), !unsigned);
            match stream.blocking_recv().unwrap().chunks.blocking_recv() {
                Some(super::RowChunk::Failed(kind, message)) if unsigned => {
                    assert_eq!((kind.code(), message.as_str()), (1690, refusal));
                }
                Some(super::RowChunk::Rows(_)) if !unsigned => {}
                _ => panic!("streamed, binary {binary}, unsigned {unsigned}"),
            }
        }
    }

    #[test]
    fn fixed_float_text_keeps_declared_zeros_without_changing_binary_values() {
        let mut declaration = super::Column::new("reading", super::ColumnType::MysqlTypeDouble);
        declaration.decimals = 30;
        let field = super::QueryField {
            wire_column: Some(declaration),
            name: "reading".to_owned(),
            data_type: Some(super::DataType::Float64),
            nullable: false,
            collation: None,
            group_concat: false,
            geometry: false,
            timestamp: false,
            wire_hint: None,
        };
        let number = 10.34999_f64;
        let value = super::Value::float64(number);
        let mut encoded = super::EncodedRows::with_capacity(2);
        super::put_text_value(&mut encoded.text_row(), &value, &field);
        super::put_text_cell(&mut encoded.text_row(), super::Cell::Float(number), &field);
        for row in encoded.iter() {
            assert_eq!(&row[1..], b"10.349990000000000000000000000000");
        }
        assert_eq!(
            super::binary_column_value(field.wire_column.as_ref().unwrap(), &value)
                .ok()
                .unwrap(),
            Some(number.to_le_bytes().to_vec())
        );
    }
    #[test]
    fn year_cells_use_four_text_digits_and_two_binary_bytes() {
        let mut declaration = super::Column::new("year_value", super::ColumnType::MysqlTypeYear);
        declaration.colflags = super::ColumnFlags::from_bits(32 | 64);
        let field = super::QueryField {
            wire_column: Some(declaration),
            name: "year_value".into(),
            data_type: Some(super::DataType::Year),
            nullable: false,
            collation: None,
            group_concat: false,
            geometry: false,
            timestamp: false,
            wire_hint: None,
        };
        let mut encoded = super::EncodedRows::with_capacity(2);
        super::put_text_value(&mut encoded.text_row(), &super::Value::UInt64(0), &field);
        super::put_text_cell(&mut encoded.text_row(), super::Cell::Unsigned(0), &field);
        for row in encoded.iter() {
            assert_eq!(&row[1..], b"0000");
        }
        let mut computed = field.clone();
        computed.wire_column.as_mut().unwrap().colflags = super::ColumnFlags::from_bits(32 | 128);
        let mut plain = super::EncodedRows::with_capacity(1);
        super::put_text_value(&mut plain.text_row(), &super::Value::UInt64(0), &computed);
        assert_eq!(&plain.iter().next().unwrap()[1..], b"0");
        assert_eq!(
            super::binary_column_value(
                field.wire_column.as_ref().unwrap(),
                &super::Value::UInt64(2001)
            )
            .ok()
            .unwrap(),
            Some(2001_u16.to_le_bytes().to_vec())
        );
    }
}

/// Gives each top-level `@name := expr` in a held, ordered answer the value
/// of the last row the client receives.
///
/// `MySQL` evaluates the assignment as it reads each row, so without ORDER BY
/// the variable holds the last row read - grouping included. An ORDER BY
/// evaluates the select list again as the sorted rows are sent, so the
/// variable holds the last row sent instead; Pintail evaluates it once,
/// before the sort, and this puts the sent row's value back.
/// `SELECT @v := f2 FROM t GROUP BY f1 ORDER BY f2 DESC LIMIT 1` must leave
/// `@v` holding the one row returned, as `MySQL` does. A streamed answer
/// keeps the executor's value: its rows are gone by the time it settles.
fn settle_projected_assignments(
    output: &crate::engine::QueryOutput,
    writes: &pintail_sql::UserVariableWrites,
) {
    let Some(last) = output.rows.last_row() else {
        return;
    };
    for (field, value) in output.fields.iter().zip(last) {
        if let Some(name) = projected_assignment(&field.name) {
            writes.set(name, value.clone(), field.data_type);
        }
    }
}

/// The variable a result column assigns when the column is itself an
/// assignment - its name is the expression, `@v:=f2` - lowercased as the
/// binder stores it.
fn projected_assignment(column: &str) -> Option<String> {
    let rest = column.trim().strip_prefix('@')?;
    if rest.starts_with('@') {
        return None;
    }
    let end = rest
        .find(|character: char| character.is_whitespace() || character == ':')
        .unwrap_or(rest.len());
    let (name, tail) = rest.split_at(end);
    (!name.is_empty() && tail.trim_start().starts_with(":=")).then(|| name.to_ascii_lowercase())
}

/// Whether the statement is a query with an ORDER BY of its own.
fn outer_order_by(sql: &str) -> bool {
    matches!(
        pintail_sql::parse_statement(sql),
        Ok(sqlparser::ast::Statement::Query(query)) if query.order_by.is_some()
    )
}

#[cfg(test)]
mod required_tls_tests {
    use std::time::Duration;

    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::{TcpListener, TcpStream},
    };

    use super::{Backend, ConnectionEnd, WireLimits, WireOptions, serve_connection};

    /// A plaintext login for `analytics` in the 4.1 protocol: the packet a
    /// client sends when it has not asked for TLS.
    fn plaintext_login() -> Vec<u8> {
        // CLIENT_PROTOCOL_41 | CLIENT_SECURE_CONNECTION | CLIENT_PLUGIN_AUTH.
        let capabilities: u32 = 0x0000_0200 | 0x0000_8000 | 0x0008_0000;
        let mut payload = Vec::new();
        payload.extend_from_slice(&capabilities.to_le_bytes());
        payload.extend_from_slice(&0x0100_0000_u32.to_le_bytes());
        payload.push(45);
        payload.extend_from_slice(&[0; 23]);
        payload.extend_from_slice(b"analytics\0");
        payload.push(20);
        payload.extend_from_slice(&[7; 20]);
        payload.extend_from_slice(b"mysql_native_password\0");
        let length = u32::try_from(payload.len()).expect("a short packet");
        let mut packet = length.to_le_bytes()[..3].to_vec();
        packet.push(1);
        packet.extend_from_slice(&payload);
        packet
    }

    /// The requirement holds on its own. A connection that reaches the login
    /// step unencrypted is closed without an answer even when the listener
    /// has no certificate at all - the state in which nothing else stood
    /// between a plaintext client and a session.
    #[tokio::test]
    async fn a_required_tls_connection_without_a_certificate_never_logs_in() {
        let directory = tempfile::tempdir().expect("wire data directory");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let address = listener.local_addr().expect("listener address");
        let backend = Backend::new(
            directory.path(),
            &directory.path().join("meta.db"),
            1024,
            WireLimits::default(),
        );
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            serve_connection(stream, backend, None, true, Duration::from_secs(5)).await
        });

        let mut client = TcpStream::connect(address).await.expect("connect");
        // The greeting: one packet, read whole before answering it.
        let mut header = [0_u8; 4];
        client
            .read_exact(&mut header)
            .await
            .expect("greeting header");
        let length =
            usize::from(header[0]) | (usize::from(header[1]) << 8) | (usize::from(header[2]) << 16);
        let mut greeting = vec![0_u8; length];
        client.read_exact(&mut greeting).await.expect("greeting");
        client
            .write_all(&plaintext_login())
            .await
            .expect("send the plaintext login");

        let end = server.await.expect("connection task").expect("connection");
        assert_eq!(end, ConnectionEnd::TlsRequired);
        // Nothing follows the greeting: no OK packet, no auth exchange.
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).await.expect("read to close");
        assert!(rest.is_empty(), "the server answered a plaintext login");
    }

    /// A listener told to require TLS and given no certificate cannot serve
    /// anyone correctly, so it refuses to run rather than accept.
    #[tokio::test]
    async fn a_required_tls_listener_without_a_certificate_does_not_start() {
        let directory = tempfile::tempdir().expect("wire data directory");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let outcome = super::serve_until_configured(
            listener,
            directory.path(),
            directory.path().join("meta.db"),
            WireOptions {
                query_memory_limit: 1024,
                tls: None,
                require_tls: true,
                idle_timeout: Duration::from_secs(5),
                limits: WireLimits::default(),
            },
            std::future::pending(),
        )
        .await;
        let error = outcome.expect_err("the listener must not start");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
}

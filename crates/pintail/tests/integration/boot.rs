use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::Path,
    process::{Child, ChildStderr, Command, Stdio},
    time::Duration,
};

#[test]
fn binary_boots_serves_health_and_prints_secrets_only_once() {
    let data_dir = tempfile::tempdir().expect("temporary data directory");

    let first_boot = run_until_healthy(data_dir.path());
    assert!(first_boot.contains("PINTAIL_JWT_SECRET="));
    assert!(first_boot.contains("PINTAIL_DSN_ENCRYPTION_KEY="));
    assert!(data_dir.path().join("pintail-meta.db").exists());
    let metadata = rusqlite::Connection::open(data_dir.path().join("pintail-meta.db"))
        .expect("inspect metadata");
    let jwt_secret: String = metadata
        .query_row(
            "SELECT value FROM settings WHERE key = 'jwt_secret'",
            [],
            |row| row.get(0),
        )
        .expect("persisted JWT secret");
    assert_eq!(jwt_secret.len(), 64);
    drop(metadata);

    let restart = run_until_healthy(data_dir.path());
    assert!(!restart.contains("PINTAIL_JWT_SECRET="));
    assert!(!restart.contains("PINTAIL_DSN_ENCRYPTION_KEY="));
}

/// The server was stopped inside a CREATE TABLE of a local database: the
/// next start removes the half of it, and leaves the finished table.
#[test]
fn a_start_removes_a_local_table_left_half_created() {
    let data_dir = tempfile::tempdir().expect("temporary data directory");
    run_until_healthy(data_dir.path());
    let open = || {
        pintail_meta::MetaStore::open(&data_dir.path().join("pintail-meta.db")).expect("metadata")
    };
    let metadata = open();
    metadata
        .create_local_database("db_local", "scratch", "2026-09-11T00:00:00Z")
        .expect("local database");
    for table in ["finished", "half"] {
        metadata
            .begin_local_table("db_local", table, r#"["id"]"#)
            .expect("row");
    }
    metadata
        .finish_local_table("db_local", "finished")
        .expect("finished");
    let tables = data_dir.path().join("databases/db_local/tables");
    let half = pintail_store::table_directory(&tables, "half");
    std::fs::create_dir_all(&half).expect("directory");
    drop(metadata);

    run_until_healthy(data_dir.path());
    let names = open().tables("db_local").expect("tables");
    let names = names.iter().map(|table| table.name.as_str());
    assert_eq!(names.collect::<Vec<_>>(), ["finished"]);
    assert!(!half.exists());
}

#[test]
fn a_second_server_on_one_data_directory_is_refused_and_a_killed_owner_leaves_no_lock() {
    let data_dir = tempfile::tempdir().expect("temporary data directory");
    let mut owner = Server::start(data_dir.path());
    owner.assert_healthy();

    let second = Command::new(env!("CARGO_BIN_EXE_pintail"))
        .arg("--data-dir")
        .arg(data_dir.path())
        .arg("--http-bind")
        .arg("127.0.0.1:0")
        .arg("--wire-bind")
        .arg("127.0.0.1:0")
        .env("PINTAIL_DATA_DIR_LOCK_WAIT_SECONDS", "0.5")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("run a second pintail");
    assert!(!second.status.success(), "the second server must not start");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains("in use by another pintail process"),
        "{stderr}"
    );

    // SIGKILL gives the owner no chance to clean up; the kernel still drops
    // its lock, so the next boot takes the directory without waiting.
    owner.kill();
    Server::start(data_dir.path()).assert_healthy();
}

/// Boots on `data_dir`, stops once healthy, and returns what was printed.
fn run_until_healthy(data_dir: &Path) -> String {
    let mut server = Server::start(data_dir);
    server.assert_healthy();
    server.kill();
    server
        .stderr
        .read_to_string(&mut server.printed)
        .expect("read pintail stderr");
    std::mem::take(&mut server.printed)
}

/// A running server on a port it took itself. A port picked here and handed
/// over could be taken by another process before the server binds it.
struct Server {
    process: Child,
    stderr: BufReader<ChildStderr>,
    /// What the server printed so far.
    printed: String,
    address: SocketAddr,
}

impl Server {
    /// Starts a server on `data_dir` and waits for the address it prints
    /// once it has bound its listeners.
    fn start(data_dir: &Path) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_pintail"))
            .arg("--data-dir")
            .arg(data_dir)
            .arg("--http-bind")
            .arg("127.0.0.1:0")
            .arg("--wire-bind")
            .arg("127.0.0.1:0")
            .env("PINTAIL_DATA_DIR_LOCK_WAIT_SECONDS", "0")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start pintail");
        let stderr = BufReader::new(process.stderr.take().expect("pintail stderr"));
        let mut server = Self {
            process,
            stderr,
            printed: String::new(),
            address: SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        loop {
            let mut line = String::new();
            let read = server.stderr.read_line(&mut line).expect("read stderr");
            server.printed.push_str(&line);
            assert!(
                read > 0,
                "pintail ended before it listened:\n{}",
                server.printed
            );
            if let Some(address) = line.trim().strip_prefix("pintail listening on http://") {
                server.address = address.parse().expect("the printed address");
                return server;
            }
        }
    }

    fn assert_healthy(&self) {
        let mut stream = TcpStream::connect(self.address).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("read timeout");
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .expect("health request");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("health response");
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains(r#"{"status":"ok"}"#), "{response}");
    }

    fn kill(&mut self) {
        self.process.kill().expect("kill pintail");
        let status = self.process.wait().expect("reap pintail");
        assert!(!status.success(), "the test ends the running server");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.process.try_wait().ok().flatten().is_none() {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }
}

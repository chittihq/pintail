//! Text that takes long to read, on every way it can come in, is read where
//! no other connection waits for it, and within the statement's time.

use std::time::{Duration, Instant};

use super::diagnostics::tests::local_backend;
use pintail_protocol::{ErrorKind, Handler, Response};

/// Words that can each be read in two ways, inside each other.
fn hard(depth: usize) -> String {
    format!("{}1{}", "CAST(".repeat(depth), ")".repeat(depth))
}

/// Runs `work` beside a task that wants to run every few milliseconds, on
/// one thread, and returns the longest that task had to wait.
async fn beside_another<T>(work: impl Future<Output = T>) -> (T, Duration) {
    let longest = std::cell::Cell::new(Duration::ZERO);
    let other = async {
        loop {
            let before = Instant::now();
            tokio::time::sleep(Duration::from_millis(2)).await;
            longest.set(longest.get().max(before.elapsed()));
        }
    };
    let answer = tokio::select! {
        biased;
        () = other => unreachable!("it has no end"),
        answer = work => answer,
    };
    (answer, longest.get())
}

#[tokio::test]
async fn text_that_is_hard_to_read_holds_up_no_connection() {
    let (_directory, mut backend) = local_backend();
    assert!(matches!(
        backend.query(b"SET max_execution_time = 300").await,
        Response::Ok(..)
    ));
    let hard = hard(45);
    let texts = [
        format!("SELECT {hard}"),
        format!("SELECT /* @@ */ {hard}"),
        format!("/* */ SELECT {hard}"),
        format!("SELECT {hard} INTO @a"),
        format!("SET @a = {hard}"),
        format!("SET timestamp = {hard}"),
        format!("PREPARE s FROM 'SELECT {hard}'"),
        format!("GET DIAGNOSTICS @a = {hard}"),
    ];
    for text in texts {
        let started = Instant::now();
        let (answer, waited) = beside_another(backend.query(text.as_bytes())).await;
        let Response::Error(kind, message) = answer else {
            panic!("{text} answers");
        };
        assert!(
            matches!(kind, ErrorKind::ErQueryTimeout) || text.starts_with("GET"),
            "{kind:?} {message}: {text}"
        );
        println!("{:?}, {waited:?}: {kind:?} {message}", started.elapsed());
        assert!(waited < Duration::from_millis(150), "{waited:?}: {text}");
        assert!(started.elapsed() < Duration::from_secs(2), "{text}");
    }
    let sql = format!("SELECT {hard}, ?");
    let (answer, waited) = beside_another(backend.prepare(sql.as_bytes())).await;
    let Err((kind, _)) = answer else {
        panic!("prepares");
    };
    assert!(matches!(kind, ErrorKind::ErQueryTimeout), "{kind:?}");
    assert!(waited < Duration::from_millis(150), "{waited:?}");
}

/// What is read on a worker is what would be read here.
#[tokio::test]
async fn long_text_is_read_as_short_text_is() {
    let (_directory, mut backend) = local_backend();
    let long = " ".repeat(5_000);
    for space in ["", long.as_str()] {
        for sql in [
            format!("SELECT 41 + 1{space} INTO @a"),
            format!("PREPARE s FROM 'SELECT @a + ?{space} LIMIT ?'"),
            "SET @one = 1".to_owned(),
        ] {
            let answer = backend.query(sql.as_bytes()).await;
            assert!(matches!(answer, Response::Ok(..)), "{sql}");
        }
        let answer = backend.query(b"EXECUTE s USING @one, @one").await;
        assert!(matches!(answer, Response::Rows(_)));
        let sql = format!("SELECT ?{space}, CAST(? AS SIGNED) LIMIT ?");
        let prepared = backend.prepare(sql.as_bytes()).await.expect("prepares");
        assert_eq!(prepared.parameters.len(), 3);
    }
}

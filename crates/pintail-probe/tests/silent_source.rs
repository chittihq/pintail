//! A source that takes the connection and then says nothing.

use std::time::Duration;

/// A stream waits for the shapes at the schema statements it reads. The clock
/// goes on by itself while nothing but it is waited for.
#[tokio::test(start_paused = true)]
async fn a_source_that_says_nothing_is_not_waited_for_without_end() {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let at = silent.local_addr().expect("its address");
    // The system takes the connection; nobody ever answers it.
    let pool = mysql_async::Pool::new(format!("mysql://reader@{at}/shop").as_str());
    let asked = pintail_probe::probe_shapes(&pool, "db-1", "shop", Vec::new());
    let answer = tokio::time::timeout(Duration::from_hours(1), asked).await;
    let error = answer.expect("it ends").expect_err("without an answer");
    assert!(error.source_unavailable(), "{error}");
    assert!(error.to_string().contains("did not say in time"), "{error}");
}

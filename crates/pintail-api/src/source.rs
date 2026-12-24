//! The way from a job to its source.
//!
//! A job that changes anything here on the strength of what a server says
//! gets its connections from [`ApiState::admitted_source`], which asks the
//! guard first and leads to no other server than the one that passed. The
//! test below lists every other way to a source, and every place that
//! empties, retires, marks or stores: one more has to be written down here,
//! with the reason why it needs no guard.

use std::time::Duration;

use pintail_cdc::{Admission, Source, SourceWait};
use pintail_meta::DatabaseRecord;

use crate::{
    ApiState,
    controls::{CopyFailure, Unbegun},
    error::ApiError,
};

/// How long the guard may take. A server that takes the connection and then
/// says nothing would hold the job, or the request of an operator, for good.
const ANSWERS_WITHIN: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 30 });

/// What a failure of a source means. A connection to a server that did not
/// pass is refused by a statement whose own error says nothing of that.
pub(crate) fn in_words(error: String) -> String {
    if !error.contains("Subquery returns more than 1 row") {
        return error;
    }
    "another server answered at the source's address than the one this began with. Nothing was \
     taken from it: it is asked first which server it is"
        .to_owned()
}

/// Why a job has no source to read.
pub(crate) enum NoSource {
    /// It could not be asked.
    Failed(CopyFailure),
    /// It is not the one an operator named, as this says.
    NotConfirmed(String),
    /// It is not the one, or not yet.
    Stands(Box<SourceWait>),
}

impl From<NoSource> for CopyFailure {
    fn from(refused: NoSource) -> Self {
        match refused {
            NoSource::Failed(failure) => failure,
            NoSource::NotConfirmed(message) => Self {
                message,
                unbegun: Some(Unbegun::Refused),
                ..Self::default()
            },
            NoSource::Stands(wait) => Self {
                message: wait.to_string(),
                unbegun: Some(Unbegun::Refused),
                ..Self::default()
            },
        }
    }
}

impl NoSource {
    /// The answer to an operator who asked for `operation`.
    pub(crate) fn refuses(self, operation: &str) -> ApiError {
        match self {
            Self::Failed(failure) => {
                ApiError::unavailable(format!("could not ask the source: {failure}"))
            }
            Self::NotConfirmed(message) => ApiError::conflict(message),
            Self::Stands(wait) => ApiError::conflict(format!("{operation} has to wait: {wait}")),
        }
    }
}

impl ApiState {
    /// The source of `database`, once the guard has let it pass. `confirmed`
    /// names the server an operator has called the right one.
    pub(crate) async fn admitted_source(
        &self,
        database: &DatabaseRecord,
        confirmed: Option<&str>,
    ) -> Result<Source, NoSource> {
        let failed = |message: String| {
            NoSource::Failed(CopyFailure {
                message,
                source_unavailable: false,
                changed: false,
                ..CopyFailure::default()
            })
        };
        let dsn = self
            .decrypt_dsn(&database.encrypted_dsn)
            .map_err(|error| failed(error.to_string()))?;
        let path = self
            .metadata_path()
            .map_err(|error| failed(error.to_string()))?
            .to_path_buf();
        let asked = tokio::time::timeout(ANSWERS_WITHIN, async {
            let pool = crate::dsn::source_pool(&dsn).await.map_err(failed)?;
            let admission =
                pintail_cdc::admit(&pool, &path, &database.id, &database.name, confirmed).await;
            let _ = pool.disconnect().await;
            Ok(admission)
        });
        let Ok(admission) = asked.await else {
            return Err(NoSource::Failed(CopyFailure {
                message: format!(
                    "the source did not say within {} seconds which server it is",
                    ANSWERS_WITHIN.as_secs()
                ),
                source_unavailable: true,
                ..CopyFailure::default()
            }));
        };
        let admission = admission?;
        match admission {
            Ok(Admission::Passes(source)) => Ok(source),
            Ok(Admission::Stands(wait)) => Err(NoSource::Stands(wait)),
            Err(error @ pintail_cdc::CdcError::NotConfirmed { .. }) => {
                Err(NoSource::NotConfirmed(error.to_string()))
            }
            Err(error) => Err(NoSource::Failed(CopyFailure {
                message: error.to_string(),
                source_unavailable: error.source_unavailable(),
                changed: false,
                ..CopyFailure::default()
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    /// How often each crate's code, less its tests, says `what`.
    fn said(what: &str) -> Vec<String> {
        fn walk(directory: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(directory).expect("read").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, files);
                } else if path.extension().is_some_and(|kind| kind == "rs") {
                    files.push(path);
                }
            }
        }
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = Vec::new();
        for entry in std::fs::read_dir(crates).expect("the crates").flatten() {
            let source = entry.path().join("src");
            if source.is_dir() {
                walk(&source, &mut files);
            }
        }
        let mut found = Vec::new();
        for path in files {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if name.ends_with("tests.rs") || path.ends_with("source.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("source");
            // Up to the first test module written out here.
            let tests = text.match_indices("#[cfg(test)]\nmod ").find(|(at, _)| {
                let line = text[*at..].lines().nth(1).unwrap_or_default();
                line.ends_with('{')
            });
            let code = &text[..tests.map_or(text.len(), |(at, _)| at)];
            let times = code
                .match_indices(what)
                .filter(|(at, _)| !code[..*at].ends_with("fn "))
                .count();
            if times > 0 {
                let mut parts = path.components().rev();
                let mut part = || {
                    let part = parts.next().expect("a crate's source");
                    part.as_os_str().to_string_lossy().into_owned()
                };
                let (file, _, owner) = (part(), part(), part());
                found.push(format!("{owner}/{file} x{times}"));
            }
        }
        found.sort();
        found
    }

    /// Every way to a source but the guard's, and every step that changes
    /// something here because of what a source said. One that is not in this
    /// list has to go through the guard, or to say here why it need not.
    #[test]
    fn nothing_goes_round_the_guard() {
        let steps: [(&str, &[&str]); 11] = [
            (
                "source_pool(",
                &[
                    // Whether a connection works at all; nothing is stored.
                    "pintail-api/databases.rs x1",
                    // The stream, which asks on the connection it reads.
                    "pintail-api/supervisor.rs x1",
                    // The list of tables an operator looks at.
                    "pintail-api/upstream.rs x1",
                ],
            ),
            (
                ".begin_resnapshot(",
                &[
                    "pintail-api/snapshot.rs x1",
                    // Begins again what a restart cut short, before it asks.
                    "pintail-api/supervisor.rs x1",
                    "pintail-cdc/lib.rs x1",
                ],
            ),
            (
                ".begin_table_resnapshot(",
                &[
                    "pintail-api/controls.rs x2",
                    "pintail-api/snapshot.rs x1",
                    "pintail-cdc/lib.rs x1",
                ],
            ),
            (
                ".fail_table_copy(",
                &[
                    // A copy that had begun.
                    "pintail-api/controls.rs x1",
                    // Behind the open stream: the copies it makes, and a fence
                    // it has measured.
                    "pintail-cdc/lib.rs x3",
                ],
            ),
            (
                ".forget_snapshot_chunks(",
                // Within a copy that has begun, of what an earlier release
                // had copied of the table.
                &["pintail-snapshot/lib.rs x1"],
            ),
            (".start_table_copy_over(", &["pintail-snapshot/lib.rs x1"]),
            (
                "recopy_where_the_fence_is_lost(",
                &["pintail-cdc/lib.rs x1"],
            ),
            (
                ".mark_table_orphaned(",
                &[
                    "pintail-api/controls.rs x1",
                    "pintail-api/snapshot.rs x1",
                    // A copy of everything, and a DROP in the stream.
                    "pintail-cdc/lib.rs x2",
                    "pintail-poll/lib.rs x1",
                ],
            ),
            (".mark_database_needs_resync(", &["pintail-cdc/lib.rs x1"]),
            (
                "store_live_probe(",
                &[
                    "pintail-api/controls.rs x1",
                    "pintail-api/supervisor.rs x1",
                    "pintail-api/upstream.rs x1",
                    // A copy of everything, and statements in the stream.
                    "pintail-cdc/lib.rs x5",
                ],
            ),
            (
                "run_poll_cycle(",
                &[
                    "pintail-api/controls.rs x1",
                    "pintail-api/snapshot.rs x1",
                    "pintail-api/supervisor.rs x1",
                ],
            ),
        ];
        for (step, places) in steps {
            assert_eq!(said(step), places, "{step}");
        }
    }
}

//! The manifests this process holds decoded, one per table directory.
//!
//! A manifest names every segment of its table, with the keys, the filter
//! and the aggregates of each, so decoding one costs what the table's file
//! count makes it. Replication opens every table once a cycle and a replica
//! reopens each table that changed, and each open used to decode the file
//! again - a reader twice - although the writer that published it had held
//! the very same thing in memory a moment before. Here the writer leaves
//! what it published, an open takes it after one look at the file, and the
//! next manifest shares every entry the change left alone, along with what
//! is known of that segment's file.
//!
//! What is held is the current manifest only, and only of tables that are
//! still there: it is replaced by each publication and dropped with its
//! directory.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use super::{FILE_NAME, Manifest, checksum_of, decode};
use crate::StoreError;

/// A file changed twice within the file system's clock tick keeps the time
/// of the first change. One looked at this long after its last change has a
/// time no later change can share.
const CLOCK_TICK: Duration = Duration::from_millis(20);

/// Directories held before the ones that are gone are looked for; the look
/// is repeated each time their number has doubled since.
const SWEEP_FROM: usize = 1024;

struct Held {
    file: FileState,
    checksum: u64,
    /// The table's lineage when the file was looked at.
    lineage: Option<u64>,
    manifest: Arc<Manifest>,
}

#[derive(Default)]
struct Manifests {
    by_directory: HashMap<PathBuf, Held>,
    sweep_at: usize,
}

static HELD: LazyLock<Mutex<Manifests>> = LazyLock::new(Mutex::default);

fn held() -> MutexGuard<'static, Manifests> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A manifest file as the file system describes it. Every publication
/// renames a new file into place while the one before still exists, so two
/// consecutive manifests never share a file number.
#[derive(Clone, Copy)]
struct FileState {
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    number: (u64, u64),
    /// When the file or its name last changed, which nothing can set back.
    #[cfg(unix)]
    changed: (i64, i64),
    /// Whether it was looked at more than [`CLOCK_TICK`] after its last
    /// change, so the times above tell any later change apart.
    settled: bool,
}

impl FileState {
    fn of(path: &Path) -> std::io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        let modified = metadata.modified()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let changed = (metadata.ctime(), metadata.ctime_nsec());
            let since = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .ok()
                .zip(
                    u64::try_from(changed.0)
                        .ok()
                        .zip(u32::try_from(changed.1).ok()),
                )
                .and_then(|(now, (seconds, nanos))| now.checked_sub(Duration::new(seconds, nanos)));
            Ok(Self {
                length: metadata.len(),
                modified,
                number: (metadata.dev(), metadata.ino()),
                changed,
                settled: since.is_some_and(|since| since > CLOCK_TICK),
            })
        }
        #[cfg(not(unix))]
        Ok(Self {
            length: metadata.len(),
            modified,
            settled: modified.elapsed().is_ok_and(|since| since > CLOCK_TICK),
        })
    }

    fn same_file(&self, other: &Self) -> bool {
        #[cfg(unix)]
        if self.number != other.number || self.changed != other.changed {
            return false;
        }
        self.length == other.length && self.modified == other.modified
    }
}

/// The manifest published in `directory`, or `None` when there is none:
/// the one held when the file is still the one it was read from or written
/// to, and otherwise the file's, checked and decoded.
pub(super) fn current(directory: &Path) -> Result<Option<Arc<Manifest>>, StoreError> {
    let path = directory.join(FILE_NAME);
    let failed = |error| StoreError::io(format!("read manifest {}", path.display()), error);
    let lineage = crate::publication::lineage(directory);
    let file = match FileState::of(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            held().by_directory.remove(directory);
            return Ok(None);
        }
        Err(error) => return Err(failed(error)),
    };
    let known = held()
        .by_directory
        .get(directory)
        .filter(|held| held.file.same_file(&file))
        .map(|held| {
            // While the process has held the table's lock since, only its
            // writers changed the file, and each leaves its manifest here.
            let proven = held.file.settled || (held.lineage.is_some() && held.lineage == lineage);
            (Arc::clone(&held.manifest), held.checksum, proven)
        });
    if let Some((manifest, _, true)) = &known {
        return Ok(Some(Arc::clone(manifest)));
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(error)),
    };
    let checksum = checksum_of(&bytes)?;
    let manifest = match known {
        Some((manifest, held, _)) if held == checksum => manifest,
        _ => Arc::new(decode(&bytes)?),
    };
    let mut held = held();
    // Kept only if it is still the published one: a writer that replaced
    // the file meanwhile has left its own, or does so after this.
    if let Ok(now) = FileState::of(&path)
        && now.same_file(&file)
    {
        held.keep(directory, now, checksum, lineage, &manifest);
    }
    Ok(Some(manifest))
}

/// Leaves `manifest`, just published in `directory`, for the opens that
/// follow.
pub(super) fn published(directory: &Path, checksum: u64, manifest: &Arc<Manifest>) {
    let lineage = crate::publication::lineage(directory);
    let mut held = held();
    match FileState::of(&directory.join(FILE_NAME)) {
        Ok(file) => held.keep(directory, file, checksum, lineage, manifest),
        Err(_) => {
            held.by_directory.remove(directory);
        }
    }
}

/// Lets go of the manifests of every table at or below `path`.
pub(crate) fn forget_under(path: &Path) {
    held()
        .by_directory
        .retain(|directory, _| !directory.starts_with(path));
}

impl Manifests {
    fn keep(
        &mut self,
        directory: &Path,
        file: FileState,
        checksum: u64,
        lineage: Option<u64>,
        manifest: &Arc<Manifest>,
    ) {
        if self.by_directory.len() >= self.sweep_at.max(SWEEP_FROM) {
            self.by_directory
                .retain(|directory, _| directory.join(FILE_NAME).exists());
            self.sweep_at = self.by_directory.len().saturating_mul(2);
        }
        self.by_directory.insert(
            directory.to_path_buf(),
            Held {
                file,
                checksum,
                lineage,
                manifest: Arc::clone(manifest),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pintail_types::{Column, DataType, TableSchema};

    /// The file changed again within the clock tick of the change it was
    /// last looked at after: same file, length and times, other bytes.
    #[test]
    fn a_change_the_file_times_cannot_show_is_read_from_the_bytes() {
        let scratch = tempfile::tempdir().unwrap();
        let schema =
            TableSchema::new(1, vec![Column::new(1, "id", DataType::UInt64, false)]).unwrap();
        let publish = |generation| {
            let manifest = Arc::new(Manifest {
                generation,
                ..Manifest::empty(&schema)
            });
            super::super::publish(scratch.path(), &manifest).unwrap();
            manifest
        };
        let earlier = publish(1);
        let checksum = held().by_directory[scratch.path()].checksum;
        publish(2);
        let look = |settled| FileState {
            settled,
            ..FileState::of(&scratch.path().join(FILE_NAME)).unwrap()
        };
        held().keep(scratch.path(), look(false), checksum, None, &earlier);
        let read = current(scratch.path()).unwrap().unwrap();
        assert_eq!(read.generation, 2);
        // What it takes to be told apart is having looked too soon.
        held().keep(scratch.path(), look(true), checksum, None, &earlier);
        assert!(Arc::ptr_eq(
            &current(scratch.path()).unwrap().unwrap(),
            &earlier
        ));
    }
}

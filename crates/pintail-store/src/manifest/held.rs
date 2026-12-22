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
//! directory. All of them together stay under [`MOST_HELD_BYTES`]. What
//! scans resolve and keep with a manifest is not held: it goes with the
//! last snapshot or writer that uses the manifest, as it did before.

use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use super::{FILE_NAME, Manifest, Published, checksum_of, decode};
use crate::{StoreError, file_identity::FileIdentity};

/// A file changed twice within the file system's clock tick keeps the time
/// of the first change. One looked at this long after its last change has a
/// time no later change can share.
const CLOCK_TICK: Duration = Duration::from_millis(20);

/// The manifests held for tables nothing has open, together, by the length
/// of their files; decoded they take less than twice that (209 MB for one of
/// 114 MB, 74,000 segments of 13 columns).
/// Past it the ones used longest ago go, all but the last one used: a table
/// too large to share the bound is the one that costs most to decode.
const MOST_HELD_BYTES: u64 = 256 * 1024 * 1024;

/// Directories held before the ones that are gone are looked for; the look
/// is repeated each time their number has doubled since.
const SWEEP_FROM: usize = 1024;

struct Held {
    file: FileIdentity,
    /// Whether the file was looked at more than [`CLOCK_TICK`] after its
    /// last change, so its times tell any later change apart.
    settled: bool,
    checksum: u64,
    /// The table's lineage when the file was looked at.
    lineage: Option<u64>,
    generation: u64,
    /// The manifest without anything a scan keeps with it. `None` once it
    /// gave way to others.
    kept: Option<Manifest>,
    /// The manifest as whoever has the table open shares it.
    shared: Weak<Manifest>,
    /// When it was last asked for, counted in uses.
    used: u64,
}

impl Held {
    /// The manifest, shared with whoever has it open.
    fn share(&mut self) -> Option<Arc<Manifest>> {
        self.shared.upgrade().or_else(|| {
            let manifest = Arc::new(self.kept.clone()?);
            self.shared = Arc::downgrade(&manifest);
            Some(manifest)
        })
    }
}

#[derive(Default)]
struct Manifests {
    by_directory: HashMap<PathBuf, Held>,
    sweep_at: usize,
    uses: u64,
}

static HELD: LazyLock<Mutex<Manifests>> = LazyLock::new(Mutex::default);

fn held() -> MutexGuard<'static, Manifests> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The manifest published in `directory` with what names its file, or
/// `None` when there is none: the one held when the file is still the one
/// it was read from or written to, and otherwise the file's, checked and
/// decoded.
pub(super) fn current(directory: &Path) -> Result<Option<(Arc<Manifest>, Published)>, StoreError> {
    let path = directory.join(FILE_NAME);
    let failed = |error| StoreError::io(format!("read manifest {}", path.display()), error);
    let lineage = crate::publication::lineage(directory);
    let known = match std::fs::metadata(&path).and_then(|metadata| FileIdentity::of(&metadata)) {
        Ok(file) => {
            let known = held().find(directory, &file, lineage);
            if let Some((manifest, checksum, true)) = &known {
                return Ok(Some((Arc::clone(manifest), (file, *checksum))));
            }
            known
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            held().by_directory.remove(directory);
            return Ok(None);
        }
        Err(error) => return Err(failed(error)),
    };
    let mut open = match File::open(&path) {
        Ok(open) => open,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(error)),
    };
    // Of the file being read, whatever the name leads to by now, and taken
    // before its bytes: a change while they are read is a change after it.
    let looked = |open: &File| {
        open.metadata()
            .and_then(|metadata| FileIdentity::of(&metadata))
            .map_err(failed)
    };
    let file = looked(&open)?;
    let settled = file.settled(CLOCK_TICK);
    let mut bytes = Vec::new();
    open.read_to_end(&mut bytes).map_err(failed)?;
    let checksum = checksum_of(&bytes)?;
    let manifest = match known {
        Some((manifest, held, _)) if held == checksum => manifest,
        _ => Arc::new(decode(&bytes)?),
    };
    if looked(&open)? == file {
        held().keep(
            directory, file, settled, checksum, lineage, &manifest, false,
        );
    }
    Ok(Some((manifest, (file, checksum))))
}

/// Leaves `manifest`, just published in `directory` as the file `open`, for
/// the opens that follow.
pub(super) fn published(directory: &Path, open: &File, checksum: u64, manifest: &Arc<Manifest>) {
    let lineage = crate::publication::lineage(directory);
    let looked = open
        .metadata()
        .and_then(|metadata| FileIdentity::of(&metadata));
    let mut held = held();
    match looked {
        Ok(file) => {
            let settled = file.settled(CLOCK_TICK);
            held.keep(directory, file, settled, checksum, lineage, manifest, true);
        }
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
    /// The manifest held of `file`, its checksum, and whether that is proof
    /// enough without reading the file.
    fn find(
        &mut self,
        directory: &Path,
        file: &FileIdentity,
        lineage: Option<u64>,
    ) -> Option<(Arc<Manifest>, u64, bool)> {
        self.uses += 1;
        let held = self.by_directory.get_mut(directory)?;
        if held.file != *file {
            return None;
        }
        held.used = self.uses;
        // While the process has held the table's lock since, only its
        // writers changed the file, and each leaves its manifest here.
        let proven = held.settled || (held.lineage.is_some() && held.lineage == lineage);
        Some((held.share()?, held.checksum, proven))
    }

    #[allow(clippy::too_many_arguments)] // one record, spelled out once
    fn keep(
        &mut self,
        directory: &Path,
        file: FileIdentity,
        settled: bool,
        checksum: u64,
        lineage: Option<u64>,
        manifest: &Arc<Manifest>,
        written: bool,
    ) {
        // Generations only grow within a lineage. A reader that was slow to
        // decode does not put back what a writer has since replaced, which
        // a file number used again could otherwise pass off as current.
        if !written
            && let Some(held) = self.by_directory.get(directory)
            && lineage.is_some()
            && held.lineage == lineage
            && held.generation > manifest.generation
        {
            return;
        }
        if self.by_directory.len() >= self.sweep_at.max(SWEEP_FROM) {
            self.by_directory
                .retain(|directory, _| directory.join(FILE_NAME).exists());
            self.sweep_at = self.by_directory.len().saturating_mul(2);
        }
        let mut kept = manifest.as_ref().clone();
        kept.layer_index = crate::store::LayerIndexSlot::default();
        self.uses += 1;
        self.by_directory.insert(
            directory.to_path_buf(),
            Held {
                file,
                settled,
                checksum,
                lineage,
                generation: manifest.generation,
                kept: Some(kept),
                shared: Arc::downgrade(manifest),
                used: self.uses,
            },
        );
        self.fit(MOST_HELD_BYTES);
    }

    /// Lets the manifests used longest ago go until the rest fit `most`
    /// bytes, or one is left. One still open elsewhere stays shared.
    fn fit(&mut self, most: u64) {
        let mut held = self
            .by_directory
            .values_mut()
            .filter(|held| held.kept.is_some())
            .collect::<Vec<_>>();
        let mut bytes = held.iter().map(|held| held.file.length).sum::<u64>();
        if bytes <= most {
            return;
        }
        held.sort_unstable_by_key(|held| std::cmp::Reverse(held.used));
        while bytes > most
            && held.len() > 1
            && let Some(oldest) = held.pop()
        {
            oldest.kept = None;
            bytes -= oldest.file.length;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pintail_types::{Column, DataType, TableSchema};

    fn schema() -> TableSchema {
        TableSchema::new(1, vec![Column::new(1, "id", DataType::UInt64, false)]).unwrap()
    }

    fn publish(directory: &Path, generation: u64) -> Arc<Manifest> {
        let manifest = Arc::new(Manifest {
            generation,
            ..Manifest::empty(&schema())
        });
        super::super::publish(directory, &manifest).unwrap();
        manifest
    }

    fn identity(directory: &Path) -> FileIdentity {
        FileIdentity::of(&std::fs::metadata(directory.join(FILE_NAME)).unwrap()).unwrap()
    }

    fn generation_read(directory: &Path) -> u64 {
        current(directory).unwrap().unwrap().0.generation
    }

    /// The file changed again within the clock tick of the change it was
    /// last looked at after: same file, length and times, other bytes.
    #[test]
    fn a_change_the_file_times_cannot_show_is_read_from_the_bytes() {
        let scratch = tempfile::tempdir().unwrap();
        let earlier = publish(scratch.path(), 1);
        let checksum = held().by_directory[scratch.path()].checksum;
        publish(scratch.path(), 2);
        let file = identity(scratch.path());
        held().keep(scratch.path(), file, false, checksum, None, &earlier, true);
        assert_eq!(generation_read(scratch.path()), 2);
        // What it takes to be told apart is having looked too soon.
        held().keep(scratch.path(), file, true, checksum, None, &earlier, true);
        assert_eq!(generation_read(scratch.path()), 1);
    }

    /// Two publications while a reader decodes: its file number is free
    /// again and the newest manifest can have it, with the same length and
    /// times. What the reader brings back is the older manifest all the
    /// same.
    #[test]
    fn a_slow_reader_does_not_put_an_older_manifest_back() {
        let scratch = tempfile::tempdir().unwrap();
        let read = publish(scratch.path(), 1);
        publish(scratch.path(), 3);
        let file = identity(scratch.path());
        held().by_directory.get_mut(scratch.path()).unwrap().lineage = Some(7);
        held().keep(scratch.path(), file, true, 0, Some(7), &read, false);
        assert_eq!(held().by_directory[scratch.path()].generation, 3);
        // Under another lineage it is another table's, and newer.
        held().keep(scratch.path(), file, true, 0, Some(8), &read, false);
        assert_eq!(held().by_directory[scratch.path()].generation, 1);
    }

    /// The name leads to another file by the time the publication is done:
    /// what is held is held of the file that was written.
    #[test]
    fn a_file_put_over_a_publication_is_not_taken_for_it() {
        let scratch = tempfile::tempdir().unwrap();
        publish(scratch.path(), 5);
        let path = scratch.path().join(FILE_NAME);
        let foreign = scratch.path().join("foreign");
        std::fs::copy(&path, &foreign).unwrap();
        let ours = publish(scratch.path(), 6);
        let written = File::open(&path).unwrap();
        std::fs::rename(&foreign, &path).unwrap();
        // Long enough after that a look at the name would call the foreign
        // file settled and take it for the one written.
        std::thread::sleep(CLOCK_TICK * 3);
        published(scratch.path(), &written, 0, &ours);
        assert_eq!(generation_read(scratch.path()), 5);
    }

    /// Through [`Manifests::keep`], which every manifest comes in by.
    #[test]
    fn the_manifests_used_longest_ago_give_way_and_the_last_one_stays() {
        let tables = (0..4)
            .map(|_| tempfile::tempdir().unwrap())
            .collect::<Vec<_>>();
        let manifest_files = tables
            .iter()
            .zip([
                MOST_HELD_BYTES / 2,
                MOST_HELD_BYTES / 2,
                MOST_HELD_BYTES / 2,
                MOST_HELD_BYTES + 1,
            ])
            .map(|(table, length)| {
                let manifest = publish(table.path(), 1);
                // As the file of a table of a great many segments.
                let mut file = identity(table.path());
                file.length = length;
                (table.path(), file, manifest)
            })
            .collect::<Vec<_>>();
        let mut manifests = Manifests::default();
        let keep = |manifests: &mut Manifests, table: usize| {
            let (path, file, manifest) = &manifest_files[table];
            manifests.keep(path, *file, true, 0, None, manifest, true);
        };
        let find = |manifests: &mut Manifests, table: usize| {
            let (path, file, _) = &manifest_files[table];
            manifests.find(path, file, None).is_some()
        };
        let kept = |manifests: &Manifests| {
            manifest_files
                .iter()
                .map(|(path, ..)| {
                    let held = manifests.by_directory.get(*path);
                    held.is_some_and(|held| held.kept.is_some())
                })
                .collect::<Vec<_>>()
        };
        keep(&mut manifests, 0);
        keep(&mut manifests, 1);
        assert_eq!(kept(&manifests), [true, true, false, false]);
        assert!(find(&mut manifests, 0));
        keep(&mut manifests, 2);
        assert_eq!(kept(&manifests), [true, false, true, false]);
        // Open elsewhere, the one that gave way is still shared.
        assert!(find(&mut manifests, 1));
        // One larger than the bound is held, and it alone.
        keep(&mut manifests, 3);
        assert_eq!(kept(&manifests), [false, false, false, true]);
        let files = manifest_files
            .into_iter()
            .map(|(path, file, _)| (path, file))
            .collect::<Vec<_>>();
        let found = files
            .iter()
            .map(|(path, file)| manifests.find(path, file, None).is_some())
            .collect::<Vec<_>>();
        assert_eq!(found, [false, false, false, true]);
    }

    /// The index scans resolve can be hundreds of megabytes: it goes with
    /// the last user of the manifest.
    #[test]
    fn what_scans_keep_with_a_manifest_is_not_held() {
        let scratch = tempfile::tempdir().unwrap();
        let manifest = publish(scratch.path(), 1);
        let shared = Arc::downgrade(&manifest);
        assert!(Arc::ptr_eq(
            &current(scratch.path()).unwrap().unwrap().0,
            &manifest
        ));
        drop(manifest);
        assert!(shared.upgrade().is_none());
        assert_eq!(generation_read(scratch.path()), 1);
    }
}

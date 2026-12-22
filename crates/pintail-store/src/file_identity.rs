//! What tells one file from another under the same name.

use std::{fs::Metadata, io, time::Duration};

/// A file as the file system describes it. A table dropped and created
/// again, copied again from its source or restored from a backup has other
/// files under the names the old ones had, and what the manifest says of a
/// segment (id, row count, versions, schema) can be the same for both; this
/// is what tells the two apart. A copy can carry the length and the
/// modification time of the original, so where the system numbers files and
/// keeps the time of their last change of any kind, those count too:
/// nothing can set that time back.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct FileIdentity {
    pub(crate) length: u64,
    /// Nanoseconds since the epoch.
    modified: i128,
    /// Device and file number.
    #[cfg(unix)]
    number: (u64, u64),
    /// When the file, its name or its attributes last changed, in
    /// nanoseconds since the epoch.
    #[cfg(unix)]
    changed: i128,
}

impl FileIdentity {
    /// A file that differs from any other `number`.
    #[cfg(test)]
    pub(crate) const fn numbered(number: i128) -> Self {
        Self {
            length: 64,
            modified: number,
            #[cfg(unix)]
            number: (0, 0),
            #[cfg(unix)]
            changed: 0,
        }
    }

    pub(crate) fn of(metadata: &Metadata) -> io::Result<Self> {
        let modified = match metadata.modified()?.duration_since(std::time::UNIX_EPOCH) {
            Ok(since) => nanos(since),
            Err(before) => -nanos(before.duration()),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok(Self {
                length: metadata.len(),
                modified,
                number: (metadata.dev(), metadata.ino()),
                changed: i128::from(metadata.ctime()) * 1_000_000_000
                    + i128::from(metadata.ctime_nsec()),
            })
        }
        #[cfg(not(unix))]
        Ok(Self {
            length: metadata.len(),
            modified,
        })
    }

    /// Whether the last change lies more than `tick` before now, so that a
    /// change made from now on shows in the times above.
    pub(crate) fn settled(&self, tick: Duration) -> bool {
        #[cfg(unix)]
        let changed = self.changed;
        #[cfg(not(unix))]
        let changed = self.modified;
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .is_ok_and(|now| nanos(now) > changed + nanos(tick))
    }
}

fn nanos(duration: Duration) -> i128 {
    i128::try_from(duration.as_nanos()).unwrap_or(i128::MAX)
}

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

const MAX_RECORD: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Version {
    modified: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    identity: (u64, u64),
}

impl Version {
    pub(super) fn read(path: &Path) -> Option<Self> {
        use std::fs::Metadata;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;

        let metadata = fs::symlink_metadata(path).ok().filter(Metadata::is_file)?;
        Some(Self {
            modified: metadata.modified().ok(),
            len: metadata.len(),
            #[cfg(unix)]
            identity: (metadata.dev(), metadata.ino()),
        })
    }

    pub(super) fn modified(self) -> Option<SystemTime> {
        self.modified
    }
}

#[derive(Default)]
pub(super) struct Cursor {
    version: Option<Version>,
    offset: u64,
    skipping: bool,
}

impl Cursor {
    pub(super) fn replaced(&self, version: Version) -> bool {
        self.version.is_some_and(|previous| {
            #[cfg(unix)]
            if previous.identity != version.identity {
                return true;
            }
            version.len < previous.len
                || (version.len == previous.len && version.modified != previous.modified)
        })
    }

    pub(super) fn read(
        &mut self,
        path: &Path,
        version: Version,
        mut visit: impl FnMut(&[u8]),
    ) -> io::Result<()> {
        if self.version == Some(version) {
            return Ok(());
        }
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::with_capacity(
            64 * 1024,
            file.take(version.len.saturating_sub(self.offset)),
        );
        let mut line = Vec::new();
        let mut position = self.offset;
        loop {
            let buffer = reader.fill_buf()?;
            if buffer.is_empty() {
                break;
            }
            let newline = buffer.iter().position(|&byte| byte == b'\n');
            let length = newline.map_or(buffer.len(), |index| index + 1);
            if !self.skipping && line.len() + length <= MAX_RECORD {
                line.extend_from_slice(&buffer[..length]);
            } else {
                self.skipping = true;
                line.clear();
            }
            reader.consume(length);
            position += length as u64;
            if newline.is_some() {
                if !self.skipping {
                    visit(&line);
                    line.clear();
                }
                self.skipping = false;
                self.offset = position;
            } else if self.skipping {
                self.offset = position;
            }
        }
        self.version = Some(version);
        Ok(())
    }
}

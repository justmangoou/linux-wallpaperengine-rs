//! `.pkg` archive: `sized_string("PKGV....")`, u32 count, then
//! `(sized_string name, u32 offset, u32 length)` entries; offsets are relative to the
//! end of the header.

use crate::{Error, Reader, Result};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

/// A file inside a package. `offset` counts from the end of the file table.
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub offset: u32,
    pub length: u32,
}

/// A `.pkg` archive. Entries are read from the open file on demand.
pub struct Package {
    file: File,
    base: u64,
    pub version: String,
    pub entries: Vec<Entry>,
}

impl Package {
    /// Open a package and read its file table.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::open(path)?;
        // Header is small; read a generous prefix and grow if the file list is longer.
        let mut cap = 64 * 1024usize;
        loop {
            let mut buf = vec![0u8; cap];
            let n = file.read_at(&mut buf, 0)?;
            buf.truncate(n);
            match Self::parse_header(&buf) {
                Ok((version, entries, base)) => {
                    return Ok(Self { file, base: base as u64, version, entries });
                }
                Err(Error::Format(m)) if m.starts_with("unexpected end") && n == cap => cap *= 8,
                Err(e) => return Err(e),
            }
        }
    }

    fn parse_header(buf: &[u8]) -> Result<(String, Vec<Entry>, usize)> {
        let mut r = Reader::new(buf);
        let version = r.sized_string()?;
        if !version.starts_with("PKGV") {
            return Err(Error::Format(format!("expected PKGV header, got {version:?}")));
        }
        let count = r.u32()?;
        let mut entries = Vec::with_capacity(count.min(1 << 20) as usize);
        for _ in 0..count {
            entries.push(Entry { name: r.sized_string()?, offset: r.u32()?, length: r.u32()? });
        }
        Ok((version, entries, r.position()))
    }

    /// A handle to the archive file and the byte range of an entry, for reading it without loading it.
    pub fn locate(&self, name: &str) -> Option<(File, u64, u64)> {
        let e = self.entries.iter().find(|e| e.name == name)?;
        Some((self.file.try_clone().ok()?, self.base + e.offset as u64, e.length as u64))
    }

    /// Read one entry into memory. `name` is matched exactly, including case.
    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let e = self.entries.iter().find(|e| e.name == name).ok_or_else(|| Error::NotFound(name.to_string()))?;
        let mut out = vec![0u8; e.length as usize];
        self.file.read_exact_at(&mut out, self.base + e.offset as u64)?;
        Ok(out)
    }
}

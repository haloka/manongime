#![allow(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

use memmap2::{Mmap, MmapOptions};

pub(crate) enum Storage {
    Owned(Box<[u8]>),
    Mapped {
        // Keep the restrictive read handle alive for the entire mapping.
        _file: File,
        mapping: Mmap,
    },
}

impl Storage {
    pub(crate) fn owned(bytes: Vec<u8>) -> Self {
        Self::Owned(bytes.into_boxed_slice())
    }

    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ only: an installed, versioned lexicon cannot be
            // modified, truncated, renamed, or deleted while this mapping is
            // live. This is part of the safety contract for Mmap::map.
            options.share_mode(0x0000_0001);
        }
        let file = options.open(path)?;
        let length = file.metadata()?.len();
        if length == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "lexicon file is empty",
            ));
        }
        // SAFETY: the mapping is read-only, the restrictive source handle is
        // retained in the same owner, and product updates use immutable
        // versioned files instead of modifying an active mapping.
        let mapping = unsafe { MmapOptions::new().map(&file)? };
        Ok(Self::Mapped {
            _file: file,
            mapping,
        })
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Mapped { mapping, .. } => mapping,
        }
    }

    pub(crate) const fn is_mapped(&self) -> bool {
        matches!(self, Self::Mapped { .. })
    }
}

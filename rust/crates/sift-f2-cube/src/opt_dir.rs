//! Directories of the optional scope streams: where the restart offsets and frame lengths are.
use crate::host_abi_types::SiftScopeOptStreamFooterC;
use sift_f2_wire::abi_consts::derived_cube::{
    SIFT_OPT_DIR_MAGIC, SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_RESTART, SIFT_OPT_STREAM_VER_V2,
};

/// The frames of one stream.
#[derive(Copy, Clone, Debug)]
pub struct OptFrames {
    pub magic: u32,
    pub nframes: u32,
    pub nrestarts: u32,
}

impl SiftScopeOptStreamFooterC {
    const fn restarts_len(&self) -> u64 {
        self.nrestarts as u64 * size_of::<u64>() as u64
    }

    /// Where the frame lengths, which follow the restarts, end.
    pub const fn end(&self) -> u64 {
        self.lengths_off + self.nframes as u64 * size_of::<u32>() as u64
    }

    /// Whether this describes a stream of `magic` whose restarts and lengths are in `start..end`.
    pub fn is_valid(&self, magic: u32, version: u16, start: u64, end: u64) -> bool {
        self.magic == magic
            && self.version == version
            && self.flags == 0
            && self.nframes > 0
            && self.nrestarts == self.nframes.div_ceil(SIFT_OPT_STREAM_RESTART)
            && (start..=end).contains(&self.restarts_off)
            && self.lengths_off == self.restarts_off + self.restarts_len()
            && self.end() <= end
    }
}

/// The header of `SEC_SCOPE_OPT_DIR`, which holds the restarts and lengths of both streams.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct OptDirHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub dset: SiftScopeOptStreamFooterC,
    pub group: SiftScopeOptStreamFooterC,
}

impl OptDirHeader {
    const LEN: u64 = size_of::<Self>() as u64;

    pub fn plan(dset: OptFrames, group: OptFrames) -> Self {
        let mut end = Self::LEN;
        let mut place = |OptFrames { magic, nframes, nrestarts }: OptFrames| {
            if nframes == 0 {
                return SiftScopeOptStreamFooterC::default();
            }
            let restarts_off = end.next_multiple_of(8);
            let lengths_off = restarts_off + u64::from(nrestarts) * 8;
            let version = SIFT_OPT_STREAM_VER_V2;
            let ft =
                SiftScopeOptStreamFooterC { magic, version, flags: 0, nframes, nrestarts, restarts_off, lengths_off };
            end = ft.end();
            ft
        };
        let (dset, group) = (place(dset), place(group));
        Self { magic: SIFT_OPT_DIR_MAGIC, version: SIFT_OPT_STREAM_VER_V2, flags: 0, dset, group }
    }

    /// The footer of the `magic` stream in a directory section of `dir_len` bytes.
    pub fn footer(&self, magic: u32, dir_len: u64) -> Option<SiftScopeOptStreamFooterC> {
        let ft = if magic == SIFT_OPT_STREAM_MAGIC_DSET { self.dset } else { self.group };
        let known = self.magic == SIFT_OPT_DIR_MAGIC && self.version == SIFT_OPT_STREAM_VER_V2 && self.flags == 0;
        (known && ft.is_valid(magic, SIFT_OPT_STREAM_VER_V2, Self::LEN, dir_len)).then_some(ft)
    }
}

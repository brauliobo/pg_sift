use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use core::ffi::c_char;
use sift_ht::distinct::{DICTSEEN_MAX_BYTES, DICTSEEN_MAX_CODES, DictSeen, DictSrc};
const DICTSEEN_MIN_CAP_PG: usize = 256 * 1024;
const DICTSEEN_MAX_CAP_PG: usize = PG_MAX_ALLOC_SIZE / 4;
/// C-ABI mirror of `SiftDictSrc` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDictSrc {
    pub r#gen: u64,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
}
impl CSiftDictSrc {
    /// # Safety
    /// The offsets and byte storage must stay live for the borrow.
    pub fn view(&self) -> Option<DictSrc<'_>> {
        unsafe {
            if self.off.is_null() {
                return None;
            }
            let n = self.n as usize;
            let offsets = crate::guard::opt_slice(self.off, n + 1);
            let total = offsets[n] as usize;
            let bytes = if self.bytes.is_null() { &[] } else { crate::guard::opt_slice(self.bytes.cast(), total) };
            Some(DictSrc { gen_id: self.r#gen, offsets, bytes })
        }
    }
}

#[derive(Default, Debug)]
struct Pending {
    data: Vec<u8>,
    lens: Vec<u32>,
}

impl Pending {
    fn writer(&mut self) -> impl FnMut(&[u8]) + '_ {
        self.data.clear();
        self.lens.clear();
        |bytes| {
            self.data.extend_from_slice(bytes);
            self.lens.push(bytes.len() as u32);
        }
    }
}

#[derive(Debug)]
pub struct SiftRsDictSeen {
    inner: DictSeen,
    pending: Pending,
}

impl SiftRsDictSeen {
    pub fn new(cap_bytes: u64) -> Self {
        let cap = (cap_bytes as usize).clamp(DICTSEEN_MIN_CAP_PG, DICTSEEN_MAX_CAP_PG);
        Self { inner: DictSeen::with_exact_cap(cap), pending: Pending::default() }
    }

    pub fn batch(&mut self, src: &DictSrc<'_>, codes: &[u32], take: &[u64], valid: Option<&[u64]>) -> bool {
        self.inner.add_batch(src, codes, take, valid, codes.len(), self.pending.writer())
    }

    pub fn part(&mut self, src: &DictSrc<'_>) {
        self.inner.add_whole_part(src, self.pending.writer());
    }

    pub fn exact(&mut self) -> Option<u64> {
        self.inner.exact(self.pending.writer())
    }

    pub fn drain(&mut self) {
        self.inner.drain(self.pending.writer());
    }

    pub fn pending(&self) -> impl Iterator<Item = &[u8]> {
        let mut data = self.pending.data.as_slice();
        self.pending.lens.iter().map(move |&len| {
            let (key, rest) = data.split_at(len as usize);
            data = rest;
            key
        })
    }

    pub fn count(&self) -> u64 {
        self.inner.count()
    }

    pub fn bytes(&self) -> u64 {
        self.inner.memory_bytes() as u64
    }
}

pub unsafe fn sift_dictseen_fits(src: *const CSiftDictSrc) -> bool {
    unsafe {
        let Some(s) = src.as_ref() else {
            return false;
        };
        if s.off.is_null() {
            return false;
        }
        let n = s.n as usize;
        let total = (*s.off.add(n)) as usize;
        n <= DICTSEEN_MAX_CODES && total <= DICTSEEN_MAX_BYTES
    }
}

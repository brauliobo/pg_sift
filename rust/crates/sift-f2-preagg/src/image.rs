#![forbid(unsafe_code)]

//! Safe provisional image-dictionary interner backing `src/col/f2/preagg/image.c`.

use std::collections::HashMap;

use crate::fold::SIFT_PAG_AGG_CAP;

/// Maximum dictionary entries per part (`SIFT_DICT_PART_MAX`).
pub const SIFT_DICT_PART_MAX: u32 = 1 << 20;

/// One leaf's provisional string interner.
#[derive(Clone, Debug, Default)]
pub struct ImageLeafDict {
    pub bytes: Vec<u8>,
    pub offsets: Vec<u32>,
    index: HashMap<Vec<u8>, u32>,
}

impl ImageLeafDict {
    pub fn new() -> Self {
        Self {
            bytes: Vec::new(),
            offsets: vec![0u32],
            index: HashMap::new(),
        }
    }

    #[inline]
    pub fn len(&self) -> u32 {
        self.offsets.len().saturating_sub(1) as u32
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn entry(&self, code: u32) -> Option<&[u8]> {
        let i = code as usize;
        if i + 1 >= self.offsets.len() {
            return None;
        }
        let s = self.offsets[i] as usize;
        let e = self.offsets[i + 1] as usize;
        self.bytes.get(s..e)
    }

    pub fn approx_bytes(&self) -> u64 {
        (self.bytes.len() + self.offsets.len() * 4 + self.index.len() * 48) as u64
    }

    /// Interns `val` returning its provisional code, or `None` if cap/dict limit exceeded.
    pub fn intern(&mut self, val: &[u8]) -> Option<u32> {
        if let Some(&code) = self.index.get(val) {
            return Some(code);
        }
        let n = self.len();
        if n >= SIFT_DICT_PART_MAX {
            return None;
        }
        if (self.bytes.len() as u64).saturating_add(val.len() as u64) > SIFT_PAG_AGG_CAP {
            return None;
        }
        let new_end = u32::try_from(self.bytes.len().checked_add(val.len())?).ok()?;
        self.bytes.extend_from_slice(val);
        self.offsets.push(new_end);
        self.index.insert(val.to_vec(), n);
        if self.approx_bytes() > SIFT_PAG_AGG_CAP {
            return None;
        }
        Some(n)
    }

    /// Produces lexicographically sorted dictionary bytes, offsets, and `old_code -> new_code` map.
    pub fn into_sorted(&self) -> (Vec<u8>, Vec<u32>, Vec<u32>) {
        let n = self.len() as usize;
        if n == 0 {
            return (Vec::new(), vec![0u32], Vec::new());
        }
        let mut order: Vec<u32> = (0..n as u32).collect();
        order.sort_unstable_by(|&a, &b| {
            let sa = self.entry(a).unwrap_or(&[]);
            let sb = self.entry(b).unwrap_or(&[]);
            sa.cmp(sb)
        });
        let mut sorted_bytes = Vec::with_capacity(self.bytes.len());
        let mut sorted_off = Vec::with_capacity(n + 1);
        let mut remap = vec![0u32; n];
        sorted_off.push(0u32);
        for (new_code, &old_code) in order.iter().enumerate() {
            remap[old_code as usize] = new_code as u32;
            if let Some(s) = self.entry(old_code) {
                sorted_bytes.extend_from_slice(s);
            }
            sorted_off.push(sorted_bytes.len() as u32);
        }
        (sorted_bytes, sorted_off, remap)
    }
}

/// Collection of provisional image dictionaries indexed by leaf column.
#[derive(Clone, Debug)]
pub struct PreaggImageSet {
    pub leaves: Vec<Option<ImageLeafDict>>,
}

impl PreaggImageSet {
    pub fn new(ncols: usize, active_leaves: &[usize]) -> Self {
        let mut leaves = vec![None; ncols];
        for &c in active_leaves {
            if c < ncols {
                leaves[c] = Some(ImageLeafDict::new());
            }
        }
        Self { leaves }
    }

    pub fn intern(&mut self, leaf: usize, val: &[u8]) -> Option<u32> {
        let slot = self.leaves.get_mut(leaf)?;
        let dict = slot.get_or_insert_with(ImageLeafDict::new);
        dict.intern(val)
    }

    pub fn add_dict(&mut self, leaf: usize, entries: &[&[u8]]) -> Option<Vec<u32>> {
        let mut remap = Vec::with_capacity(entries.len());
        for &e in entries {
            remap.push(self.intern(leaf, e)?);
        }
        Some(remap)
    }
}

/// Strips a PostgreSQL varlena header from raw bytea bytes when `strip_header` is true.
#[inline]
pub fn strip_pg_varlena(bytes: &[u8], strip_header: bool) -> &[u8] {
    if !strip_header || bytes.is_empty() {
        return bytes;
    }
    // Little-endian PostgreSQL `VARATT_IS_SHORT`: `(b[0] & 0x01) != 0` -> 1-byte header, else 4-byte.
    let hdr = if (bytes[0] & 0x01) != 0 {
        1usize
    } else {
        4usize
    };
    bytes.get(hdr..).unwrap_or(&[])
}

/// Binary searches a sorted dictionary entry table (`sift_dict_find`).
#[inline]
pub fn dict_find_sorted(entries: &[&[u8]], needle: &[u8]) -> Option<u32> {
    entries
        .binary_search_by(|&e| e.cmp(needle))
        .ok()
        .map(|i| i as u32)
}

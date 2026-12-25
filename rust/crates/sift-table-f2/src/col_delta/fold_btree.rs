//! Safe `#![forbid(unsafe_code)]` spill-capable B+ tree replacing the C
//! `FoldStore` implementation in `src/table/f2/col_delta/fold_store.h`.
//!
//! Keeps up to `cap` 8 KiB pages in RAM and spills overflow pages to a
//! caller-provided [`FoldSpillBackend`] (PostgreSQL `BufFile` in FFI, or an
//! in-memory mock in unit tests).

use sift_abi::bytes::put_u16_at;
use sift_abi::bytes::put_u32_at;
use sift_abi::bytes::put_u64_at;
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_host::SiftError;

use crate::col_delta::chain_ops::{PlacedRow, resolve_placed_rows};

/// Number of entries per B+ tree page (matching `BLCKSZ / sizeof(FoldEntry) - 1 = 255`).
pub const FOLD_PAGE_ITEMS: usize = 255;
/// Serialized byte size of one spilled B+ tree page (`12 + 255 * 32 = 8172`).
pub const FOLD_PAGE_WIRE_BYTES: usize = 12 + FOLD_PAGE_ITEMS * 32;

/// B+ tree key (`FoldKey`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct BTreeKey {
    pub gen_id: u64,
    pub start: u64,
}

/// B+ tree leaf/internal value (`FoldValue`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BTreeVal {
    pub gen_or_child: u64,
    pub granule: u32,
    pub row: u16,
    pub placed: bool,
}

/// One B+ tree entry (`FoldEntry`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BTreeEntry {
    pub key: BTreeKey,
    pub val: BTreeVal,
}

/// One B+ tree page (`FoldPage`).
#[derive(Clone, Debug)]
pub struct BTreePage {
    pub n: usize,
    pub next: u32,
    pub leaf: bool,
    pub items: [BTreeEntry; FOLD_PAGE_ITEMS],
}

impl Default for BTreePage {
    fn default() -> Self {
        Self {
            n: 0,
            next: 0,
            leaf: false,
            items: [BTreeEntry::default(); FOLD_PAGE_ITEMS],
        }
    }
}

impl BTreePage {
    pub fn encode_wire(&self, dst: &mut [u8]) {
        put_u32_at(dst, 0, self.n as u32);
        put_u32_at(dst, 4, self.next);
        put_u32_at(dst, 8, u32::from(self.leaf));
        for (i, e) in self.items.iter().enumerate() {
            let off = 12 + i * 32;
            put_u64_at(dst, off, e.key.gen_id);
            put_u64_at(dst, off + 8, e.key.start);
            put_u64_at(dst, off + 16, e.val.gen_or_child);
            put_u32_at(dst, off + 24, e.val.granule);
            put_u16_at(dst, off + 28, e.val.row);
            dst[off + 30] = u8::from(e.val.placed);
            dst[off + 31] = 0;
        }
    }

    pub fn decode_wire(src: &[u8]) -> Self {
        let mut pg = Self {
            n: (u32_at(src, 0) as usize).min(FOLD_PAGE_ITEMS),
            next: u32_at(src, 4),
            leaf: u32_at(src, 8) != 0,
            items: [BTreeEntry::default(); FOLD_PAGE_ITEMS],
        };
        for (i, e) in pg.items.iter_mut().enumerate() {
            let off = 12 + i * 32;
            e.key.gen_id = u64_at(src, off);
            e.key.start = u64_at(src, off + 8);
            e.val.gen_or_child = u64_at(src, off + 16);
            e.val.granule = u32_at(src, off + 24);
            e.val.row = u16_at(src, off + 28);
            e.val.placed = src[off + 30] != 0;
        }
        pg
    }

    #[inline]
    fn lower_bound(&self, key: BTreeKey) -> usize {
        let mut lo = 0usize;
        let mut hi = self.n;
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.items[mid].key < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    #[inline]
    fn insert_at(&mut self, at: usize, entry: BTreeEntry) {
        self.items.copy_within(at..self.n, at + 1);
        self.items[at] = entry;
        self.n += 1;
    }
}

/// Abstract spill-file backend for pages `>= cap`.
pub trait FoldSpillBackend {
    fn write_page(&mut self, spill_idx: u32, raw: &[u8]) -> Result<(), SiftError>;
    fn read_page(&mut self, spill_idx: u32, raw: &mut [u8]) -> Result<(), SiftError>;
}

/// In-memory [`FoldSpillBackend`] for unit tests.
#[derive(Default, Debug)]
pub struct MemSpillBackend {
    pages: Vec<Vec<u8>>,
}

impl FoldSpillBackend for MemSpillBackend {
    fn write_page(&mut self, spill_idx: u32, raw: &[u8]) -> Result<(), SiftError> {
        let idx = spill_idx as usize;
        if idx >= self.pages.len() {
            self.pages
                .resize_with(idx + 1, || vec![0u8; FOLD_PAGE_WIRE_BYTES]);
        }
        self.pages[idx].copy_from_slice(raw);
        Ok(())
    }

    fn read_page(&mut self, spill_idx: u32, raw: &mut [u8]) -> Result<(), SiftError> {
        let idx = spill_idx as usize;
        if let Some(p) = self.pages.get(idx) {
            raw.copy_from_slice(p);
            Ok(())
        } else {
            Err(crate::corrupt_data("missing spilled fold page"))
        }
    }
}

/// Safe B+ tree fold store with bounded in-memory page table and single-page spill buffer.
#[derive(Debug)]
pub struct FoldBTree<B: FoldSpillBackend> {
    root: u32,
    count: u32,
    cap: u32,
    current: u32,
    dirty: bool,
    pages: Vec<BTreePage>,
    buffer: Box<BTreePage>,
    wire_scratch: Vec<u8>,
    pub searches: u64,
    pub splits: u64,
    pub backend: B,
}

impl<B: FoldSpillBackend> FoldBTree<B> {
    pub fn new(cap: u32, backend: B) -> Self {
        let root_page = BTreePage {
            leaf: true,
            ..BTreePage::default()
        };
        let cap = cap.max(1);
        let mut pages = Vec::with_capacity((cap as usize).min(16));
        pages.push(root_page);
        Self {
            root: 0,
            count: 1,
            cap,
            current: u32::MAX,
            dirty: false,
            pages,
            buffer: Box::new(BTreePage::default()),
            wire_scratch: vec![0u8; FOLD_PAGE_WIRE_BYTES],
            searches: 0,
            splits: 0,
            backend,
        }
    }

    fn load_page_mut(&mut self, id: u32, write: bool) -> Result<&mut BTreePage, SiftError> {
        let fresh = id == self.count;
        if fresh {
            self.count += 1;
        }
        if id < self.cap {
            let idx = id as usize;
            while self.pages.len() <= idx {
                self.pages.push(BTreePage::default());
            }
            return Ok(&mut self.pages[idx]);
        }
        if self.current == id {
            self.dirty |= write;
            return Ok(&mut self.buffer);
        }
        if self.dirty && self.current >= self.cap && self.current != u32::MAX {
            self.buffer.encode_wire(&mut self.wire_scratch);
            self.backend
                .write_page(self.current - self.cap, &self.wire_scratch)?;
        }
        self.current = id;
        self.dirty = write;
        if fresh {
            *self.buffer = BTreePage::default();
        } else {
            self.backend
                .read_page(id - self.cap, &mut self.wire_scratch)?;
            *self.buffer = BTreePage::decode_wire(&self.wire_scratch);
        }
        Ok(&mut self.buffer)
    }

    fn split(
        &mut self,
        parent: u32,
        at: usize,
        left: u32,
        key: BTreeKey,
    ) -> Result<u32, SiftError> {
        self.splits += 1;
        let right = self.count;
        let (copy, bound) = {
            let p = self.load_page_mut(left, true)?;
            let mut copy = BTreePage {
                leaf: p.leaf,
                next: p.next,
                n: p.n / 2,
                ..BTreePage::default()
            };
            p.n -= copy.n;
            p.next = right;
            copy.items[..copy.n].copy_from_slice(&p.items[p.n..p.n + copy.n]);
            let bound = p.items[p.n - 1].key;
            (copy, bound)
        };
        *self.load_page_mut(right, true)? = copy;
        let par = self.load_page_mut(parent, true)?;
        par.items[at].val.gen_or_child = u64::from(right);
        par.insert_at(
            at,
            BTreeEntry {
                key: bound,
                val: BTreeVal {
                    gen_or_child: u64::from(left),
                    ..BTreeVal::default()
                },
            },
        );
        Ok(if bound < key { right } else { left })
    }

    fn descend(&mut self, key: BTreeKey, create: bool) -> Result<(u32, usize, bool), SiftError> {
        let mut id = self.root;
        let root_full = {
            let p = self.load_page_mut(id, create)?;
            create && p.n == FOLD_PAGE_ITEMS
        };
        if root_full {
            let old_root = id;
            self.root = self.count;
            let new_root = self.root;
            {
                let p = self.load_page_mut(new_root, true)?;
                p.insert_at(
                    0,
                    BTreeEntry {
                        key: BTreeKey {
                            gen_id: u64::MAX,
                            start: u64::MAX,
                        },
                        val: BTreeVal {
                            gen_or_child: u64::from(old_root),
                            ..BTreeVal::default()
                        },
                    },
                );
            }
            id = self.split(new_root, 0, old_root, key)?;
        }
        loop {
            self.searches += 1;
            let (at, child_id) = {
                let p = self.load_page_mut(id, create)?;
                if p.leaf {
                    let at = p.lower_bound(key);
                    let found = at < p.n && p.items[at].key == key;
                    return Ok((id, at, found));
                }
                let at = p.lower_bound(key);
                (at, p.items[at].val.gen_or_child as u32)
            };
            let parent = id;
            id = child_id;
            let need_split = {
                let p = self.load_page_mut(id, create)?;
                create && p.n == FOLD_PAGE_ITEMS
            };
            if need_split {
                id = self.split(parent, at, id, key)?;
            }
        }
    }

    /// Marks `tid` as wanted (key `(0, tid)` with `placed = true`). Returns `true` if newly added.
    pub fn want_add(&mut self, tid: u64) -> Result<bool, SiftError> {
        let key = BTreeKey {
            gen_id: 0,
            start: tid,
        };
        let (leaf_id, at, found) = self.descend(key, true)?;
        let p = self.load_page_mut(leaf_id, true)?;
        if !found {
            p.insert_at(
                at,
                BTreeEntry {
                    key,
                    val: BTreeVal {
                        placed: true,
                        ..BTreeVal::default()
                    },
                },
            );
            return Ok(true);
        }
        if !p.items[at].val.placed {
            p.items[at].val.placed = true;
            return Ok(true);
        }
        Ok(false)
    }

    /// Looks up the placed target for `tid` (`fo_pl_at`).
    pub fn lookup_placed(&mut self, tid: u64) -> Result<Option<(u64, u32, u16)>, SiftError> {
        let key = BTreeKey {
            gen_id: 0,
            start: tid,
        };
        let (leaf_id, at, found) = self.descend(key, false)?;
        if !found {
            return Ok(None);
        }
        let p = self.load_page_mut(leaf_id, false)?;
        let v = p.items[at].val;
        if !v.placed {
            return Ok(None);
        }
        Ok(Some((v.gen_or_child, v.granule, v.row)))
    }

    /// Reads the sorted `want` keys and `next` leaf id of leaf page `leaf_id`.
    pub fn leaf_keys(&mut self, leaf_id: u32) -> Result<(Vec<u64>, u32), SiftError> {
        let p = self.load_page_mut(leaf_id, false)?;
        let mut keys = Vec::with_capacity(p.n);
        for e in &p.items[..p.n] {
            keys.push(e.key.start);
        }
        Ok((keys, p.next))
    }

    /// Resolves `placed` against leaf page `leaf_id`, updates each entry's `FoldValue`,
    /// and returns `true` iff a duplicate TID was detected (`twice`).
    pub fn leaf_apply_placed(
        &mut self,
        leaf_id: u32,
        placed: &mut [PlacedRow],
    ) -> Result<bool, SiftError> {
        let (keys, _) = self.leaf_keys(leaf_id)?;
        let (twice, matched) = resolve_placed_rows(&keys, placed);
        let p = self.load_page_mut(leaf_id, true)?;
        for (i, m) in matched.into_iter().enumerate() {
            if let Some(r) = m {
                p.items[i].val = BTreeVal {
                    gen_or_child: r.part_gen,
                    granule: r.granule_id,
                    row: r.row,
                    placed: true,
                };
            } else {
                p.items[i].val.placed = false;
            }
        }
        Ok(twice)
    }
}

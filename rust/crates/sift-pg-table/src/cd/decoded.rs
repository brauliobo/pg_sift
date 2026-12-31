//! Column delta pages decoded once for the lookups of many rows.
use crate::cd::dir_cov_pg::{CSiftCdCoverage, CSiftColDeltaDirEntry};
use crate::host::sift_cache_scan_bytes;
use crate::types::CSiftColDeltaTarget;
use core::cell::RefCell;
use sift_abi::pg::BLCKSZ;
use sift_shm::RelFileLocator;
use sift_table_f2::col_delta::page::{HeadPageStamp, decode_head_page_stamp};
use std::collections::VecDeque;
use std::rc::Rc;

/// The aligned bytes of one page.
#[repr(C, align(8))]
#[derive(Clone, Debug)]
pub struct PageCopy(pub [u8; BLCKSZ]);
impl PageCopy {
    pub const ZERO: Self = Self([0; BLCKSZ]);
}
/// One change record: the row it belongs to, its writer, and the heap address the row moved to (0: it did not move).
#[derive(Copy, Clone, Debug)]
pub struct PointRec {
    pub part_gen: u64,
    pub move_tid: u64,
    pub granule_id: u32,
    pub xmin: u32,
    pub cid: u32,
    pub row_ordinal: u16,
}
impl PointRec {
    const fn row(&self) -> (u64, u32, u16) {
        (self.part_gen, self.granule_id, self.row_ordinal)
    }
}
#[derive(Debug)]
pub struct DecodedPage {
    recs: Vec<PointRec>,
    by_row: Vec<u16>,
    by_tid: Vec<u16>,
}
impl DecodedPage {
    pub fn new(recs: Vec<PointRec>) -> Self {
        let mut by_row: Vec<u16> = (0..recs.len() as u16).collect();
        let mut by_tid: Vec<u16> = by_row.iter().copied().filter(|&i| recs[i as usize].move_tid != 0).collect();
        sift_host::sort::sort_unstable_by_key(&mut by_row, |&i| (recs[i as usize].row(), i));
        sift_host::sort::sort_unstable_by_key(&mut by_tid, |&i| (recs[i as usize].move_tid, i));
        Self { recs, by_row, by_tid }
    }
    pub fn recs(&self) -> &[PointRec] {
        &self.recs
    }
    /// The records of the row that `target` names, or that moved to its address; oldest first.
    pub fn matches(&self, reverse: bool, target: &CSiftColDeltaTarget) -> impl Iterator<Item = &PointRec> {
        let row = (target.part_gen, target.granule_id, target.row_ordinal);
        let order = if reverse { &self.by_tid } else { &self.by_row };
        let cmp = move |i: &u16| {
            let rec = &self.recs[*i as usize];
            if reverse { rec.move_tid.cmp(&target.tid) } else { rec.row().cmp(&row) }
        };
        let first = order.partition_point(|i| cmp(i).is_lt());
        order[first..].iter().take_while(move |i| cmp(i).is_eq()).map(|&i| &self.recs[i as usize])
    }
}
/// The directory of a chain of column delta pages, oldest page first, and the granules that every page changes.
#[derive(Debug)]
pub struct ChainDir {
    pub entries: Vec<CSiftColDeltaDirEntry>,
    pub cov: Vec<CSiftCdCoverage>,
    pub cov_complete: bool,
}
pub trait Decoded: Sized + 'static {
    /// The part of the scan budget that the kept values may use.
    const SHARE: usize;
    fn bytes(&self) -> usize;
    fn with_recent<R>(f: impl FnOnce(&mut Recent<Self>) -> R) -> R;
}
impl Decoded for DecodedPage {
    const SHARE: usize = 8;
    fn bytes(&self) -> usize {
        size_of_val(&self.recs[..]) + size_of_val(&self.by_row[..]) + size_of_val(&self.by_tid[..]) + 128
    }
    fn with_recent<R>(f: impl FnOnce(&mut Recent<Self>) -> R) -> R {
        PAGES.with_borrow_mut(f)
    }
}
impl Decoded for ChainDir {
    const SHARE: usize = 8;
    fn bytes(&self) -> usize {
        size_of_val(&self.entries[..]) + size_of_val(&self.cov[..]) + 128
    }
    fn with_recent<R>(f: impl FnOnce(&mut Recent<Self>) -> R) -> R {
        DIRS.with_borrow_mut(f)
    }
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PageKey {
    pub blk: u32,
    pub loc: RelFileLocator,
    pub stamp: HeadPageStamp,
}
impl PageKey {
    pub fn new(loc: RelFileLocator, blk: u32, page: &PageCopy) -> Self {
        Self { blk, loc, stamp: decode_head_page_stamp(&page.0).unwrap_or_default() }
    }
}
/// Values decoded from pages, the one used last at the front.
#[derive(Debug)]
pub struct Recent<T> {
    items: VecDeque<(PageKey, Rc<T>)>,
    bytes: usize,
}
impl<T> Recent<T> {
    const EMPTY: Self = Self { items: VecDeque::new(), bytes: 0 };
}
sift_pg_base::pg_backend_local! {
    static PAGES: RefCell<Recent<DecodedPage>> = const { RefCell::new(Recent::EMPTY) };
    static DIRS: RefCell<Recent<ChainDir>> = const { RefCell::new(Recent::EMPTY) };
}
pub fn cached<T: Decoded>(key: &PageKey) -> Option<Rc<T>> {
    T::with_recent(|c| {
        let at = c.items.iter().position(|(k, _)| k == key)?;
        if at != 0 {
            let item = c.items.remove(at)?;
            c.items.push_front(item);
        }
        c.items.front().map(|(_, value)| Rc::clone(value))
    })
}
/// Keeps `value` in its share of the scan budget, and drops the values used longest ago.
pub fn keep<T: Decoded>(key: PageKey, value: &Rc<T>) {
    let max = sift_cache_scan_bytes() / T::SHARE;
    T::with_recent(|c| {
        if let Some(at) = c.items.iter().position(|(k, _)| k.blk == key.blk && k.loc == key.loc) {
            c.bytes -= c.items.remove(at).map_or(0, |(_, old)| old.bytes());
        }
        c.bytes += value.bytes();
        c.items.push_front((key, Rc::clone(value)));
        while c.bytes > max {
            let Some((_, old)) = c.items.pop_back() else { break };
            c.bytes -= old.bytes();
        }
    });
}

//! What a VACUUM notes about the parts of one partition: in memory up to a fixed budget, then in a temporary file.
//!
//! Nothing here needs `Drop`: after an error the memory goes with its context and the files with the transaction.

use crate::common::sift_tbl_f2_pg_log;
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::marker::PhantomData;
use sift_abi::handles::SiftSpool;
use sift_f2_manifest::wire::SiftPartDesc;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SEEK_SET;
use sift_pg_base::pg::{PgError, check_interrupts, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::runtime::spool::{
    CSiftSpoolPool, sift_spool_close, sift_spool_pool, sift_spool_read, sift_spool_rewind, sift_spool_seek,
    sift_spool_write,
};
use sift_pg_sys::pg;
use sift_table_am::vac_order::SIFT_COMPACT_STRAY_BYTES;
use sift_table_am::vac_runs_engine::{
    StrayRangeNode, VacItemMeta, VacRunStream, VacSortKey, VacSpoolHost, vac_runs_finish_engine,
};
use std::ffi::CString;
use std::rc::Rc;

const DEBUG_LEVEL: i32 = pg::DEBUG1;
/// What the spools of one partition keep in memory at most.
const POOL_BYTES: usize = 112 * 1024;
/// A tree of key ranges up to this size stays in memory.
const TREE_MEMORY_BYTES: usize = 16 * 1024;

pub fn log_debug(text: &str) -> Result<(), PgError> {
    log(DEBUG_LEVEL, text)
}

pub fn log(level: i32, text: &str) -> Result<(), PgError> {
    let text = CString::new(text).map_err(|_| SiftError::invariant("a VACUUM message holds a zero byte"))?;
    // SAFETY: the text outlives the call.
    guard(|| unsafe { sift_tbl_f2_pg_log(level, text.as_ptr()) })
}

/// The memory that the spools of one partition share.
#[derive(Clone, Debug)]
pub struct SpoolPool(Rc<UnsafeCell<CSiftSpoolPool>>);

impl SpoolPool {
    /// `available` is the memory of the whole VACUUM.
    pub fn new(available: usize) -> Self {
        let budget = POOL_BYTES.min(available / 8);
        Self(Rc::new(UnsafeCell::new(CSiftSpoolPool { budget, used: 0 })))
    }

    pub fn spool<T: Copy + FromZeros>(&self) -> Result<Spool<T>, PgError> {
        // SAFETY: the pool stays at its address as long as a spool of it.
        let raw = guard(|| unsafe { sift_spool_pool(self.0.get()) })?;
        Ok(Spool { raw, len: 0, at: 0, _pool: self.clone(), items: PhantomData })
    }
}

/// Items written one after the other, then read again.
#[derive(Debug)]
pub struct Spool<T> {
    raw: *mut SiftSpool,
    len: u64,
    at: u64,
    _pool: SpoolPool,
    items: PhantomData<T>,
}

impl<T: Copy + FromZeros> Spool<T> {
    const ITEM: usize = size_of::<T>();

    pub const fn len(&self) -> u64 {
        self.len
    }

    /// For a reader outside this module, which takes the items in order from the current position.
    pub const fn as_raw(&self) -> *mut c_void {
        self.raw.cast()
    }

    pub fn push(&mut self, item: &T) -> Result<(), PgError> {
        // SAFETY: the spool is open, and copies the bytes of the item.
        guard(|| unsafe { sift_spool_write(self.raw, core::ptr::from_ref(item).cast(), Self::ITEM) })?;
        self.len += 1;
        Ok(())
    }

    pub fn rewind(&mut self) -> Result<(), PgError> {
        self.at = 0;
        // SAFETY: the spool is open.
        guard(|| unsafe { sift_spool_rewind(self.raw) })
    }

    pub fn seek(&mut self, at: u64) -> Result<(), PgError> {
        self.at = at;
        // SAFETY: the spool is open.
        guard(|| unsafe { sift_spool_seek(self.raw.cast(), at * Self::ITEM as u64) })
    }

    pub fn read(&mut self) -> Result<Option<T>, PgError> {
        if self.at >= self.len {
            return Ok(None);
        }
        let mut item = T::new_zeroed();
        // SAFETY: the spool holds a whole item at this position, and `push` wrote its bytes from a `T`.
        guard(|| unsafe { sift_spool_read(self.raw, (&raw mut item).cast(), Self::ITEM) })?;
        self.at += 1;
        Ok(Some(item))
    }

    pub fn close(self) -> Result<(), PgError> {
        // SAFETY: the spool is open, and nothing reaches it any more.
        guard(|| unsafe { sift_spool_close(self.raw) })
    }
}

/// Key ranges of the small parts, by their position in the tree.
#[derive(Debug)]
enum RangeTree {
    Memory(Vec<StrayRangeNode>),
    File(*mut pg::BufFile),
}

impl RangeTree {
    const NODE: usize = size_of::<StrayRangeNode>();

    fn new(nodes: u64) -> Result<Self, PgError> {
        if nodes as usize <= TREE_MEMORY_BYTES / Self::NODE {
            return Ok(Self::Memory(vec![StrayRangeNode::default(); nodes as usize]));
        }
        // SAFETY: the file belongs to the transaction.
        guard(|| unsafe { pg::BufFileCreateTemp(false) }).map(Self::File)
    }

    fn read(&self, at: u64) -> Result<StrayRangeNode, PgError> {
        match self {
            Self::Memory(nodes) => Ok(nodes[at as usize]),
            &Self::File(file) => {
                let mut node = StrayRangeNode::default();
                // SAFETY: the merge writes a node before it reads it, so the file holds the bytes of one here.
                guard(|| unsafe {
                    pg::BufFileSeek(file, 0, at as i64 * Self::NODE as i64, SEEK_SET);
                    pg::BufFileReadExact(file, (&raw mut node).cast(), Self::NODE);
                })?;
                Ok(node)
            }
        }
    }

    fn write(&mut self, at: u64, node: StrayRangeNode) -> Result<(), PgError> {
        match self {
            Self::Memory(nodes) => nodes[at as usize] = node,
            // SAFETY: the file is open, and copies the bytes of the node.
            &mut Self::File(file) => guard(|| unsafe {
                pg::BufFileSeek(file, 0, at as i64 * Self::NODE as i64, SEEK_SET);
                pg::BufFileWrite(file, (&raw const node).cast(), Self::NODE);
            })?,
        }
        Ok(())
    }

    fn close(self) -> Result<(), PgError> {
        match self {
            Self::Memory(_) => Ok(()),
            // SAFETY: the file is open, and nothing reaches it any more.
            Self::File(file) => guard(|| unsafe { pg::BufFileClose(file) }),
        }
    }
}

/// A part to rewrite, with the transaction and generation it is ordered by.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub part: SiftPartDesc,
    xid: u64,
    generation: u64,
}

sift_pg_base::from_zeros!(Item);

impl Item {
    fn new(part: SiftPartDesc) -> Self {
        Self { part, xid: part.min_xid, generation: part.part_gen }
    }

    /// Whether the part starts a group. Otherwise it goes with the part before it.
    pub const fn leads(&self) -> bool {
        self.generation == self.part.part_gen
    }

    fn meta(&self) -> VacItemMeta {
        let part = &self.part;
        VacItemMeta {
            nbytes: part.nbytes,
            key: VacSortKey {
                xid: self.xid,
                gen_id: self.generation,
                part_xid: part.min_xid,
                part_gen: part.part_gen,
                lo: part.key_lo,
            },
            key_hi: part.key_hi,
        }
    }
}

/// Puts the parts to rewrite in order: the oldest first, and a small one with a large one that it overlaps.
#[derive(Debug)]
pub struct Runs {
    stream: VacRunStream,
    large: bool,
    small: bool,
    files: Files,
}

impl Runs {
    pub fn new(pool: SpoolPool) -> Self {
        let files = Files { pool, spools: Vec::new(), tree: None };
        Self { stream: VacRunStream::default(), large: false, small: false, files }
    }

    pub fn add(&mut self, parts: &mut [SiftPartDesc]) -> Result<(), PgError> {
        sift_host::sort::sort_by_key(&mut *parts, |part| (part.min_xid, part.part_gen));
        parts.iter().try_for_each(|&part| {
            let small = part.nbytes < SIFT_COMPACT_STRAY_BYTES;
            self.small |= small;
            self.large |= !small;
            let item = Item::new(part);
            self.stream.append(&mut self.files, &item, item.meta().key)
        })
    }

    pub const fn count(&self) -> u32 {
        self.stream.runs
    }

    /// The parts in order, ready to be read.
    pub fn finish(mut self) -> Result<Spool<Item>, PgError> {
        let ordered = vac_runs_finish_engine(&mut self.files, self.stream, self.large && self.small)?;
        self.files.take(ordered)
    }

    pub fn close(self) -> Result<(), PgError> {
        self.files.spools.into_iter().flatten().try_for_each(Spool::close)
    }
}

/// The files of a merge. A handle is the position plus one.
#[derive(Debug)]
struct Files {
    pool: SpoolPool,
    spools: Vec<Option<Spool<Item>>>,
    tree: Option<RangeTree>,
}

fn not_open() -> PgError {
    SiftError::invariant("the merge of a VACUUM uses a file that is not open").into()
}

impl Files {
    fn spool(&mut self, handle: usize) -> Result<&mut Spool<Item>, PgError> {
        self.spools.get_mut(handle.wrapping_sub(1)).and_then(Option::as_mut).ok_or_else(not_open)
    }

    fn take(&mut self, handle: usize) -> Result<Spool<Item>, PgError> {
        self.spools.get_mut(handle.wrapping_sub(1)).and_then(Option::take).ok_or_else(not_open)
    }

    fn tree(&mut self) -> Result<&mut RangeTree, PgError> {
        self.tree.as_mut().ok_or_else(not_open)
    }
}

impl VacSpoolHost for Files {
    type Err = PgError;
    type Item = Item;

    fn pool_open(&mut self) -> Result<usize, PgError> {
        let spool = self.pool.spool()?;
        let free = self.spools.iter().position(Option::is_none);
        let at = free.unwrap_or(self.spools.len());
        if free.is_none() {
            self.spools.push(None);
        }
        self.spools[at] = Some(spool);
        Ok(at + 1)
    }

    fn spool_close(&mut self, handle: usize) -> Result<(), PgError> {
        self.take(handle)?.close()
    }

    fn spool_rewind(&mut self, handle: usize) -> Result<(), PgError> {
        self.spool(handle)?.rewind()
    }

    fn spool_len_items(&mut self, handle: usize) -> Result<u64, PgError> {
        Ok(self.spool(handle)?.len())
    }

    fn spool_seek_item(&mut self, handle: usize, at: u64) -> Result<(), PgError> {
        self.spool(handle)?.seek(at)
    }

    fn spool_read_item(&mut self, handle: usize) -> Result<(Item, VacItemMeta), PgError> {
        let item = self.spool(handle)?.read()?.ok_or_else(|| SiftError::invariant("a VACUUM file ends early"))?;
        Ok((item, item.meta()))
    }

    fn spool_write_item(&mut self, handle: usize, item: &Item, xid: u64, generation: u64) -> Result<(), PgError> {
        self.spool(handle)?.push(&Item { xid, generation, ..*item })
    }

    fn check_interrupts(&mut self) -> Result<(), PgError> {
        Ok(check_interrupts()?)
    }

    fn log_merge_passes(&mut self, passes: u32) -> Result<(), PgError> {
        log_debug(&format!("sift vacuum merge: passes={passes}"))
    }

    fn log_host_attached(&mut self, generation: u64, attached: u64) -> Result<(), PgError> {
        log_debug(&format!("sift vacuum host: generation={generation} attached={attached}"))
    }

    fn log_total_attached(&mut self, strays: u64, attached: u64) -> Result<(), PgError> {
        log_debug(&format!("sift vacuum attachments: strays={strays} attached={attached}"))
    }

    fn tree_open(&mut self, nodes: u64) -> Result<usize, PgError> {
        self.tree = Some(RangeTree::new(nodes)?);
        Ok(1)
    }

    fn tree_close(&mut self, _: usize) -> Result<(), PgError> {
        self.tree.take().map_or(Ok(()), RangeTree::close)
    }

    fn tree_read(&mut self, _: usize, at: u64) -> Result<StrayRangeNode, PgError> {
        self.tree()?.read(at)
    }

    fn tree_write(&mut self, _: usize, at: u64, node: StrayRangeNode) -> Result<(), PgError> {
        self.tree()?.write(at, node)
    }
}

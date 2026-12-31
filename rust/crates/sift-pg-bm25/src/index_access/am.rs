use crate::SiftQuery;
use crate::entry::misc_api::sift_am_column_query;
use crate::eval::sift_state_close;
use crate::eval_abi::{CSiftIndexState, CSiftMatchIter, CSiftPageMatch};
use crate::eval_api::{sift_iter_begin, sift_plan_bind, sift_state_open, sift_state_query};
use crate::index_access::host::system::{Bm25aIndexInfo, bm25a_index_info, bm25a_now_us};
use crate::index_access::requests::{IndexFlags, Request};
use crate::index_access::{create_sub_mcxt, unique, unpack_tid, with_errctx};
use crate::iter::{iter_next_rs, sift_iter_end};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::{
    IndexScan, McxtOps, McxtRef, NewKeys, Pg, PgError, PgMemCtx, RelFields, SqlState, StartedScan, TidBitmap, guard,
    guard_with, pg_entry,
};
use sift_pg_base::sys::pg::{
    self, BlockIdData, ItemPointerData, ItemPointerSet, SK_ISNULL, ScanDirection, ScanKeyData, VARDATA_ANY,
    VARSIZE_ANY_EXHDR,
};

const SIFT_STRATEGY_MATCH: u16 = 1;
const NO_ROW: ItemPointerData = ItemPointerData { ip_blkid: BlockIdData { bi_hi: 0, bi_lo: 0 }, ip_posid: 0 };

/// The rows that hold the searched unique key, once the first of them was asked for.
#[derive(Default)]
struct KeyScan(Option<std::vec::IntoIter<u64>>);

#[pg_entry(relation = index)]
pub(crate) fn sift_ambeginscan(index: &HostRel, keys: i32, _order_bys: i32) -> Result<StartedScan, PgError> {
    StartedScan::new(index, keys, KeyScan::default())
}

#[pg_entry]
pub(crate) fn sift_amrescan(
    mut scan: IndexScan<'_>,
    keys: NewKeys<'_>,
    _key_count: i32,
    _order_bys: NewKeys<'_>,
    _order_by_count: i32,
) -> Result<(), PgError> {
    scan.set_keys(keys);
    *scan.state()? = KeyScan::default();
    Ok(())
}

#[pg_entry]
pub(crate) fn sift_amgettuple(mut scan: IndexScan<'_>, _direction: ScanDirection) -> Result<bool, PgError> {
    if scan.state::<KeyScan>()?.0.is_none() {
        let rows = in_work_context(|_| unique::rows_with_key(&scan))?;
        scan.state::<KeyScan>()?.0 = Some(rows.into_iter());
    }
    let Some(row) = scan.state::<KeyScan>()?.0.as_mut().and_then(Iterator::next) else {
        return Ok(false);
    };
    let (block, offset) = unpack_tid(row);
    scan.set_row(block, offset, false);
    Ok(true)
}

#[pg_entry]
pub(crate) fn sift_amgetbitmap(mut scan: IndexScan<'_>, mut bitmap: TidBitmap<'_>) -> Result<i64, PgError> {
    // SAFETY: reads the clock.
    let began = unsafe { bm25a_now_us() };
    let found = in_work_context(|work| search(&mut scan, &mut bitmap, work));
    // SAFETY: as above.
    let elapsed = unsafe { bm25a_now_us() } - began;
    let noted = guard(|| crate::bm25::sift_pacer_note_foreground(elapsed));
    found.and_then(|rows| noted.map(|()| rows))
}

#[pg_entry]
pub(crate) fn sift_amendscan(mut scan: IndexScan<'_>) -> Result<(), PgError> {
    scan.end::<KeyScan>()
}

/// Runs `body` in a memory context of its own, which is gone afterwards.
fn in_work_context<T>(body: impl FnOnce(McxtRef<'_>) -> Result<T, PgError>) -> Result<T, PgError> {
    let context = create_sub_mcxt(c"sift scan", true)?;
    // SAFETY: nothing else owns the new context, and its parent is current for the whole callback.
    let context = unsafe { PgMemCtx::from_owned(context) }
        .ok_or_else(|| SiftError::invariant("PostgreSQL created no memory context"))?;
    context.mcxt().switch(|| body(context.mcxt()))
}

enum Search {
    Nothing,
    Everything,
    Queries(Vec<*mut SiftQuery>),
}

fn search(scan: &mut IndexScan<'_>, bitmap: &mut TidBitmap<'_>, work: McxtRef<'_>) -> Result<i64, PgError> {
    let state = SearchState::open(scan, work)?;
    let index = scan.index()?;
    let mut info = Bm25aIndexInfo::default();
    // SAFETY: the index is open.
    unsafe { bm25a_index_info(index.as_ptr(), &raw mut info) };
    let columns = info.nkeyatts > 1;
    let found = with_errctx(index.oid(), || {
        let found = state.compile(scan.keys(), columns).and_then(|search| match search {
            Search::Nothing => Ok(0),
            Search::Everything => add_every_page(info.heap_relid, bitmap),
            Search::Queries(queries) => state.add_matches(queries, columns, bitmap),
        });
        found.map_err(PgError::in_current_context)
    });
    let closed = state.close();
    found.and_then(|rows| closed.map(|()| rows))
}

/// An open index with its directory and segments, in the work context of one search.
struct SearchState(*mut CSiftIndexState);

impl SearchState {
    /// Counts the search and opens the index.
    fn open(scan: &mut IndexScan<'_>, work: McxtRef<'_>) -> Result<Self, PgError> {
        let (index, work): (_, *mut HostMemCtx) = (scan.index()?.as_ptr(), work.as_ptr());
        // SAFETY: the index is open, the state lives in the work context, and only plain values are live here.
        unsafe {
            guard_with(|pg| {
                scan.count_search(pg);
                let state = sift_state_open(index, work);
                let flags = IndexFlags::run_checked(|request| request.state = state.cast()).flags;
                crate::bm25::sift_quarantine_net(index, flags as u32);
                Self(state)
            })
        }
    }

    fn compile(&self, keys: &[ScanKeyData], columns: bool) -> Result<Search, PgError> {
        let mut queries = Vec::with_capacity(keys.len());
        for key in keys {
            if key.sk_strategy != SIFT_STRATEGY_MATCH {
                return Err(equality_is_no_search());
            }
            if key.sk_flags & SK_ISNULL != 0 {
                return Ok(Search::Nothing);
            }
            let query = self.compile_key(key, columns)?;
            if query.is_null() {
                return Ok(Search::Everything);
            }
            queries.push(query);
        }
        Ok(Search::Queries(queries))
    }

    fn compile_key(&self, key: &ScanKeyData, columns: bool) -> Result<*mut SiftQuery, PgError> {
        // SAFETY: the operator takes a text that is not null, and the state is open.
        guard(|| unsafe {
            let text = pg::pg_detoast_datum_packed(core::ptr::with_exposed_provenance_mut(key.sk_argument)).cast();
            let (bytes, len) = (VARDATA_ANY(text), VARSIZE_ANY_EXHDR(text) as i32);
            if columns {
                sift_am_column_query(self.0, key.sk_attno.into(), bytes, len)
            } else {
                sift_state_query(self.0, bytes, len).cast()
            }
        })
    }

    fn add_matches(
        &self,
        mut queries: Vec<*mut SiftQuery>,
        recheck: bool,
        bitmap: &mut TidBitmap<'_>,
    ) -> Result<i64, PgError> {
        let mut matches = core::ptr::null_mut();
        // SAFETY: the plan and the iterator live in the work context and borrow the queries until they end. Only
        // plain values are live inside the guards.
        unsafe {
            let added = guard_with(|pg| {
                let plan = sift_plan_bind(self.0, queries.as_mut_ptr().cast(), queries.len() as i32, 0);
                matches = sift_iter_begin(plan);
                add_pages(pg, &mut *matches, recheck, bitmap)
            });
            let ended = if matches.is_null() { Ok(()) } else { guard(|| sift_iter_end(matches)) };
            let added = added??;
            ended.map(|()| added)
        }
    }

    fn close(self) -> Result<(), PgError> {
        // SAFETY: the state is open, and this is its last use.
        guard(|| unsafe { sift_state_close(self.0) })
    }
}

/// # Safety
/// The plan of the iterator is alive.
unsafe fn add_pages(
    pg: Pg<'_>,
    matches: &mut CSiftMatchIter,
    recheck: bool,
    bitmap: &mut TidBitmap<'_>,
) -> Result<i64, SiftError> {
    let mut page = CSiftPageMatch {
        blk: 0,
        offmask: [0; SIFT_OFFMASK_WORDS],
        sure: [0; SIFT_OFFMASK_WORDS],
        attr_sure: [0; SIFT_OFFMASK_WORDS],
        recheck: false,
    };
    let mut rows = [NO_ROW; SIFT_OFFMASK_WORDS * 64];
    let mut added = 0;
    // SAFETY: the plan is alive, and the token shows a guard.
    while unsafe { iter_next_rs(matches, &mut page) }? {
        let mut count = 0;
        for (word, &bits) in page.offmask.iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                let offset = word * 64 + bits.trailing_zeros() as usize + 1;
                ItemPointerSet(&mut rows[count], page.blk, offset as u16);
                count += 1;
                bits &= bits - 1;
            }
        }
        bitmap.add_rows(pg, &mut rows[..count], page.recheck || recheck);
        added += count as i64;
    }
    Ok(added)
}

/// The executor then checks the condition on every row of the table.
fn add_every_page(table: u32, bitmap: &mut TidBitmap<'_>) -> Result<i64, PgError> {
    // SAFETY: the table of an open index exists, and only plain values are live here.
    unsafe {
        guard_with(|token| {
            let table = pg::table_open(table, pg::AccessShareLock);
            let blocks = crate::pg::server::sift_vis_nblocks(table.cast());
            (0..blocks).for_each(|block| bitmap.add_page(token, block));
            pg::table_close(table, pg::AccessShareLock);
            i64::from(blocks)
        })
    }
}

#[cold]
fn equality_is_no_search() -> PgError {
    PgError::new(
        SqlState::new(b"0A000"),
        "sift.=== is the equality of a UNIQUE sift key, for INSERT ... ON CONFLICT: it is not a query operator",
    )
    .hint("Search with col @@> 'query'.")
}

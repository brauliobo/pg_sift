pub(crate) use crate::abi::pg_req::F1A_FIRST_LOW_INVALID_ATTNO as FIRST_LOW_INVALID_ATTNO;
pub(crate) use crate::abi::pg_req::F1A_TAG_CONST as TAG_CONST;
pub(crate) use crate::abi::pg_req::F1A_TAG_OPER_EXPR as TAG_OPER_EXPR;
pub(crate) use crate::abi::pg_req::F1A_TAG_PARAM as TAG_PARAM;
pub(crate) use crate::abi::pg_req::F1A_TAG_SAO_EXPR as TAG_SAO_EXPR;
pub(crate) use crate::abi::pg_req::F1A_TAG_VAR as TAG_VAR;
use crate::abi::pg_req::{ParallelPlanner, RootDescriptor, RootPage};
pub(crate) use crate::abi::ws::{COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_TYPE, SIFT_CRUN_HEAD_MAX};
use crate::amscan::SiftOrdBoundC;
use crate::core::store_card::SiftSrcLayoutC;
pub(crate) use crate::engine::BT_EQUAL;
use crate::engine::pg::preagg_pred::binary_args;
use crate::leaf::pg;
pub(crate) use crate::scan::SIFT_CORDER_MAX_ROWS;
use crate::scan::{SIFT_GORD_PIN_MAX, SiftColZoneTestC};
use crate::store_run::indexed_leaf;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicI64, Ordering};
use sift_abi::ffi::CItemPointerData;
pub(crate) use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostMemCtx, HostRel, HostSlot};
use sift_f1_col::engine::gorder::UnitColumns;
use sift_host::SiftError;
pub(crate) use sift_pg_agg_exec::compat::agg_pwt_ffi::abi_par::SIFT_CMP_GT;
pub(crate) use sift_pg_agg_exec::compat::agg1_exec_ffi::SIFT_AGG_MAX_KEYS;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::Node;
pub(crate) const GORD_ZONE_TESTS: usize = 8;
pub(crate) const GORD_SCAN_MIN: u64 = 4096;
pub(crate) const GORD_SCAN_MULT: u64 = 64;
#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_col_gorder_answered: AtomicI64;
}
pub(crate) fn gord_answered(yes: bool) {
    #[cfg(feature = "testing")]
    if yes {
        unsafe { sift_col_gorder_answered.fetch_add(1, Ordering::Relaxed) };
    }
    #[cfg(not(feature = "testing"))]
    let _ = yes;
}
/// The order that a scan asks for: its keys, the one that the index keeps, and how many rows.
#[derive(Copy, Clone, Debug)]
pub(crate) struct WalkShape<'a> {
    pub(crate) keys: &'a [CSiftAggCol],
    pub(crate) lead: usize,
    pub(crate) collid: u32,
    pub(crate) desc: bool,
    pub(crate) nulls_first: bool,
    pub(crate) ties: bool,
    pub(crate) rows: u64,
    pub(crate) skip: u64,
    pub(crate) clauses: PgListRef<'a, Node>,
    pub(crate) relid: u32,
}
/// The first rows of an order. A value that is not in its datum lies in the memory context of the walk.
#[derive(Default, Debug)]
pub(crate) struct Winners {
    pub(crate) values: Vec<usize>,
    pub(crate) nulls: Vec<bool>,
    pub(crate) tids: Vec<u64>,
    pub(crate) skipped: u64,
    pub(crate) examined: u64,
    pub(crate) fetched: u64,
}
impl Winners {
    /// The address of each row with its keys and which of them are null.
    pub(crate) fn rows(&self, nkeys: usize) -> impl Iterator<Item = (u64, &[usize], &[bool])> {
        let keys = self.values.chunks(nkeys).zip(self.nulls.chunks(nkeys));
        self.tids.iter().zip(keys).map(|(&tid, (values, nulls))| (tid, values, nulls))
    }
}
/// A slot for rows of a table. Dropping it gives it back.
#[derive(Debug)]
pub(crate) struct HeapRowSlot(NonNull<HostSlot>);
pub(crate) fn run_root_page(op: RootPage) -> Result<RootPage, SiftError> {
    op.try_run()
}
impl HeapRowSlot {
    /// # Safety
    /// `heap` is open and stays so, like the current context, until the slot is dropped.
    pub(crate) fn for_table(heap: &HostRel) -> Result<Self, SiftError> {
        let slot = run_root_page(pg_leaf!(RootPage; i32s_0: 8, p0: heap.as_ptr(), b1: true))?;
        Ok(Self(NonNull::new(slot.p1.cast()).ok_or_else(|| SiftError::invariant("missing heap row slot"))?))
    }
    /// A slot for values that no heap row holds.
    ///
    /// # Safety
    /// As for `for_table`.
    pub(crate) fn for_values(heap: &HostRel) -> Result<Self, SiftError> {
        let slot =
            super::cube_rd::run_planner(pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: heap.as_ptr(), b0: true))?;
        Ok(Self(NonNull::new(slot.p1.cast()).ok_or_else(|| SiftError::invariant("missing heap row slot"))?))
    }
    /// The value of a column of the row in the slot, none when it is null.
    pub(crate) fn attribute(&self, att: i16) -> Result<Option<u64>, SiftError> {
        let value = run_root_page(pg_leaf!(RootPage; i32s_0: 10, p0: self.0.as_ptr(), i32s_2: i32::from(att)))?;
        Ok((!value.b0).then_some(value.u64s_0))
    }
    /// Stores a row whose columns are null but for those that `fill` sets. Only for a slot for values.
    fn store(&self, fill: impl FnOnce(&mut [usize], &mut [bool])) -> Result<(), SiftError> {
        unsafe {
            let row = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: self.0.as_ptr()).try_run()?;
            let columns = row.i32s_2 as usize;
            let nulls = opt_slice_mut(row.p2.cast::<bool>(), columns);
            nulls.fill(true);
            fill(opt_slice_mut(row.p1.cast(), columns), nulls);
            pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: self.0.as_ptr(), b2: true).try_run()?;
        }
        Ok(())
    }
}
impl Drop for HeapRowSlot {
    fn drop(&mut self) {
        sift_pg_base::kept::keep_err(run_root_page(pg_leaf!(RootPage; i32s_0: 7, p0: self.0.as_ptr(), b1: true)));
    }
}
/// Reads rows of a table by their address. Dropping it ends the reads.
#[derive(Debug)]
pub(crate) struct RowReader<'a> {
    fetch: NonNull<sift_pg_base::sys::pg::IndexFetchTableData>,
    snapshot: Option<&'a sift_abi::HostSnap>,
}
impl<'a> RowReader<'a> {
    /// # Safety
    /// `heap` is open and `snapshot` live, like the current context, until the reader is dropped.
    pub(crate) fn open(heap: &HostRel, snapshot: Option<&'a sift_abi::HostSnap>) -> Result<Self, SiftError> {
        let fetch = run_root_page(pg_leaf!(RootPage; i32s_0: 8, p0: heap.as_ptr()))?;
        Ok(Self {
            fetch: NonNull::new(fetch.p1.cast()).ok_or_else(|| SiftError::invariant("missing heap row reader"))?,
            snapshot,
        })
    }
    /// Puts the row at `tid` into `slot`. False when the snapshot sees none there.
    pub(crate) fn read(&self, tid: &CItemPointerData, slot: &HeapRowSlot) -> Result<bool, SiftError> {
        let (block, offset) = (entry_block(tid), u32::from(tid.ip_posid));
        Ok(run_root_page(pg_leaf!(RootPage; i32s_0: 9, p0: self.fetch.as_ptr(), p1: self.snapshot.map_or(ptr::null_mut(),sift_abi::HostSnap::as_ptr), p2: slot.0.as_ptr(), u32s_0: block, u32s_1: offset))?.b0)
    }
}
impl Drop for RowReader<'_> {
    fn drop(&mut self) {
        sift_pg_base::kept::keep_err(run_root_page(pg_leaf!(RootPage; i32s_0: 7, p0: self.fetch.as_ptr(), b0: true)));
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRowsKeepC {
    pub cx: NonNull<HostMemCtx>,
    pub(crate) state: Option<NonNull<SiftF1GOrdKeepC>>,
}
#[repr(C)]
pub(crate) struct SiftF1GOrdKeepC {
    pub cx: NonNull<HostMemCtx>,
    pub reader: Option<NonNull<c_void>>,
    pub index: u32,
    pub snapshot: Option<NonNull<sift_abi::HostSnap>>,
}
#[repr(C)]
pub(crate) struct SiftStoreQualsC {
    pub clauses: Option<NonNull<sift_abi::PgList>>,
    pub estate: Option<NonNull<sift_abi::PgExecutorState>>,
}
pub(crate) struct WalkHost<'a> {
    pub sh: WalkShape<'a>,
    pub lay: &'a SiftSrcLayoutC,
    pub heap: &'a HostRel,
    pub index: &'a HostRel,
    pub heap_att: i16,
    pub typid: u32,
    pub collid: u32,
    pub bound: SiftOrdBoundC,
    pub bounded: Vec<PgRef<'a, Node>>,
    pub pinned: Vec<PgRef<'a, Node>>,
    pub zone: [SiftColZoneTestC; GORD_ZONE_TESTS],
    pub nzone: c_int,
    pub att: [i16; SIFT_AGG_MAX_KEYS],
    pub byval: [bool; SIFT_AGG_MAX_KEYS],
    pub typlen: [i16; SIFT_AGG_MAX_KEYS],
    pub ucol: UnitColumns,
    pub ukeys: bool,
    pub uquals: bool,
    pub quals: Option<PgRef<'a, sift_abi::PgList>>,
    pub econtext: Option<PgRef<'a, sift_abi::PgExprContext>>,
    /// The row of a unit, made of stored values.
    pub stored: HeapRowSlot,
    /// The row that was read to confirm an entry.
    pub confirmed: HeapRowSlot,
    /// The row of an exact entry.
    pub exact: HeapRowSlot,
    pub reader: RowReader<'a>,
    pub nblocks: u32,
}
fn oid_is_int(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}
pub(crate) fn int_key_type(t: u32) -> bool {
    oid_is_int(t) || t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID
}
fn key_of(t: u32, d: u64) -> i64 {
    match t {
        INT2OID => (d as i16) as i64,
        INT4OID | DATEOID => (d as i32) as i64,
        _ => d as i64,
    }
}
fn bt_commute(strat: i32) -> i32 {
    if (1..=5).contains(&strat) { 6 - strat } else { 0 }
}
pub(crate) fn int_leaf(lay: &SiftSrcLayoutC, index: &HostRel, att: i16) -> c_int {
    (0..index.column_count())
        .find(|&c| index.index_attno(c) == Some(att))
        .and_then(|c| indexed_leaf(lay, (c + 1) as i32, false))
        .filter(|(_, l)| int_key_type(l.typid))
        .map_or(-1, |(idx, _)| idx)
}
pub(crate) fn btree_strategy(opno: u32, typid: u32) -> Result<i32, SiftError> {
    let opf = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 1, u32s_0: opno, u32s_2: typid).try_run()?.u32s_1;
    Ok(pg::get_op_opfamily_strategy(opno, opf)? as i32)
}
pub(crate) fn cmp_clause(n: PgRef<'_, Node>, relid: u32, att: &mut i16, val: &mut i64) -> Result<i32, SiftError> {
    let ni = pg::inspect_node(Some(n))?;
    if ni.0 != TAG_OPER_EXPR || ni.args().len() != 2 {
        return Ok(0);
    }
    let (i0, i1) = binary_args(ni.args())?;
    let swap = i0.0 == TAG_CONST;
    let (vi, ci) = if swap { (&i1, &i0) } else { (&i0, &i1) };
    if vi.0 != TAG_VAR
        || ci.0 != TAG_CONST
        || vi.7 != relid as i32
        || vi.9 != 0
        || ci.4
        || !int_key_type(vi.1)
        || !(ci.1 == vi.1 || (oid_is_int(ci.1) && oid_is_int(vi.1)))
    {
        return Ok(0);
    }
    let strat = btree_strategy(ni.1, vi.1)?;
    *att = vi.8 as i16;
    *val = key_of(ci.1, ci.6);
    Ok(if strat != 0 && swap { bt_commute(strat) } else { strat })
}
pub(crate) fn pin_values(
    n: PgRef<'_, Node>,
    relid: u32,
    strat: i32,
    att: &mut i16,
    vals: &mut [i64; SIFT_GORD_PIN_MAX],
) -> Result<usize, SiftError> {
    let ni = pg::inspect_node(Some(n))?;
    if ni.0 != TAG_SAO_EXPR {
        return Ok(usize::from(strat == BT_EQUAL));
    }
    let (vi, ci) = binary_args(ni.args())?;
    if !ni.4 || vi.0 != TAG_VAR || ci.0 != TAG_CONST || vi.7 != relid as i32 || vi.9 != 0 || ci.4 || !int_key_type(vi.1)
    {
        return Ok(0);
    }
    unsafe {
        let ret = pg::get_element_type(ci.1)?;
        if ret != vi.1 || btree_strategy(ni.1, vi.1)? != BT_EQUAL {
            return Ok(0);
        }
        let rd = pg::datum_get_array_type_p(ci.6, true)?;
        let nel = rd.6.max(0) as usize;
        if nel == 0 || nel > SIFT_GORD_PIN_MAX {
            return Ok(0);
        }
        let el: *const u64 = rd.4.cast();
        let nl: *const bool = rd.5.cast();
        for (i, (&is_null, &ev)) in opt_slice(nl, nel).iter().zip(opt_slice(el, nel)).enumerate() {
            if is_null {
                return Ok(0);
            }
            vals[i] = key_of(vi.1, ev);
        }
        *att = vi.8 as i16;
        Ok(nel)
    }
}
pub(crate) fn ucol_add(p: &mut WalkHost<'_>, att: i16) -> Result<bool, SiftError> {
    p.ucol.add(att, || {
        let leaf = int_leaf(p.lay, p.index, att);
        if leaf < 0 {
            return Ok(None);
        }
        let rtd = crate::build::pg::ops::run_root_desc(
            pg_leaf!(RootDescriptor; i32s_0: i32::from(att), p0: p.heap.as_ptr()),
        )?;
        Ok(Some((leaf, rtd.u32s_0)))
    })
}
pub(crate) fn walk_shape_init<'a>(
    sh: &WalkShape<'_>,
    index: &'a HostRel,
) -> Result<Option<(&'a SiftSrcLayoutC, c_int, i16, u32)>, SiftError> {
    let lead = &sh.keys[sh.lead];
    let text = lead.typid == TEXTOID && sh.collid != 0;
    if sh.rows == 0 || sh.rows > u64::from(SIFT_CORDER_MAX_ROWS) || !(int_key_type(lead.typid) || text) {
        return Ok(None);
    }
    unsafe {
        let rnh = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 0, i32s_2: 0, p0: sh.clauses.as_ptr(), u32s_0: sh.relid)
            .try_run()?;
        if rnh.b0 {
            return Ok(None);
        }
        for k in sh.keys {
            if k.attno <= 0
                || k.jleaf != 0
                || k.jmember != 0
                || k.derive != 0
                || matches!(index.index_attno((k.attno - 1) as usize), None | Some(0))
            {
                return Ok(None);
            }
        }
        let rlay =
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: index.as_ptr(), b0: false).try_run()?;
        let lay = &*rlay.p3.cast::<SiftSrcLayoutC>();
        let Some((leaf, _)) = indexed_leaf(lay, lead.attno, false) else { return Ok(None) };
        let Some(hatt) = index.index_attno((lead.attno - 1) as usize) else { return Ok(None) };
        let coll = if text { sh.collid } else { 0 };
        Ok(Some((lay, leaf, hatt, coll)))
    }
}
impl WalkHost<'_> {
    pub(crate) fn prepare_quals(&mut self, grouped: c_int) -> Result<(), SiftError> {
        let sh = self.sh;
        let mut rest: *mut c_void = ptr::null_mut();
        unsafe {
            for q in sh.clauses.iter().flatten() {
                let mut said = self.bounded.contains(&q);
                for i in 0..self.bound.npin as usize {
                    if !said && self.bound.pinleaf[i] == grouped && self.pinned[i] == q {
                        said = true;
                    }
                }
                if !said {
                    rest = sift_pg_base::pg::pg_try_call(|| {
                        sift_pg_base::pg::server::lappend(rest.cast(), q.as_ptr().cast())
                    })?
                    .cast();
                }
            }
            if !rest.is_null() {
                let atts = pg::pull_varattnos(None, rest.cast::<sift_abi::PgNode>().as_ref(), sh.relid)?;
                for a in sift_pg_base::pg::ast::bms_iter(atts.cast()) {
                    let att = (a + FIRST_LOW_INVALID_ATTNO) as i16;
                    if att != self.heap_att {
                        self.uquals &= ucol_add(self, att)?;
                    }
                }
                let req = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 0, p0: rest).try_run()?;
                self.quals = PgRef::from_raw(req.p1.cast());
                self.econtext = PgRef::from_raw(req.p2.cast());
            }
        }
        Ok(())
    }
    /// Reads the row of an entry that may be stale: whether there is one, and whether it still has the key of the entry.
    pub(crate) fn confirm(
        &self,
        entry: &CItemPointerData,
        isnull: bool,
        key: i64,
        check: bool,
        text: &[u8],
    ) -> Result<(bool, bool), SiftError> {
        if !self.read(entry, &self.confirmed)? {
            return Ok((false, false));
        }
        let holds = unsafe {
            match self.confirmed.attribute(self.heap_att)? {
                None => isnull,
                Some(_) if isnull => false,
                Some(value) if self.collid != 0 => {
                    let (data, len) = pg::scan_datum_get_text_pp(value)?;
                    opt_slice(data.cast::<u8>(), len as usize) == text
                }
                Some(_) if !check => true,
                Some(value) => pg::int_key(self.typid, value)? == key,
            }
        };
        Ok((true, holds))
    }
    /// The row of an entry that is known to be current.
    pub(crate) fn exact_row(&self, t: &CItemPointerData) -> Result<&HeapRowSlot, SiftError> {
        if self.read(t, &self.exact)? {
            return Ok(&self.exact);
        }
        let index = self.index.oid();
        Err(SiftError::invariant(format!(
            "the heap holds no row at the address ({},{}) of an exact entry of index {index}",
            entry_block(t),
            t.ip_posid
        )))
    }
    pub(crate) fn passes(&self, row: &HeapRowSlot) -> Result<bool, SiftError> {
        Ok(super::cube_rd::run_planner(pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 1, p0: self.quals.as_ptr(), p1: self.econtext.as_ptr(), p2: row.0.as_ptr()))?.b0)
    }
    /// The row of a unit from the lead value and the stored value of each other column, none for null.
    pub(crate) fn stored_row(
        &self,
        lead: Option<usize>,
        value: impl Fn(usize) -> Option<i64>,
    ) -> Result<&HeapRowSlot, SiftError> {
        self.stored.store(|values, nulls| {
            let at = (self.heap_att - 1) as usize;
            (nulls[at], values[at]) = (lead.is_none(), lead.unwrap_or(0));
            for (c, column) in self.ucol.as_slice().iter().enumerate() {
                let (at, value) = ((column.att - 1) as usize, value(c));
                nulls[at] = value.is_none();
                values[at] = value.map_or(0, |value| sift_abi::datum::from_int(column.typid, value));
            }
        })?;
        Ok(&self.stored)
    }
    /// Adds the keys of a row, copied into the current context.
    pub(crate) fn push_keys(
        &self,
        row: &HeapRowSlot,
        values: &mut Vec<usize>,
        nulls: &mut Vec<bool>,
    ) -> Result<(), SiftError> {
        for j in 0..self.sh.keys.len() {
            let value = row.attribute(self.att[j])?;
            nulls.push(value.is_none());
            values.push(match value {
                None => 0,
                Some(value) => {
                    let (byval, len) = (self.byval[j], i32::from(self.typlen[j]));
                    unsafe { pg::f4_datum(value, false, 0.0, false, ptr::null_mut(), 0, byval, len) }? as usize
                }
            });
        }
        Ok(())
    }
    pub(crate) fn lead_datum(&self, key: i64, text: &[u8]) -> Result<usize, SiftError> {
        if self.collid == 0 {
            return Ok(sift_abi::datum::from_int(self.typid, key));
        }
        Ok(unsafe { pg::f4_datum(0, false, 0.0, true, text.as_ptr().cast(), text.len() as u32, false, 0)? } as usize)
    }
    fn read(&self, t: &CItemPointerData, slot: &HeapRowSlot) -> Result<bool, SiftError> {
        Ok(entry_block(t) < self.nblocks && self.reader.read(t, slot)?)
    }
}
fn entry_block(t: &CItemPointerData) -> u32 {
    (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo)
}

use crate::abi::engine::CErrCtx;
use crate::abi::pg_req::{RootPage, RootRelation};
use crate::abi::ws::{SiftColSelC, SiftColUnitC, SiftColVecC};
use crate::amscan::core as access;
use crate::amscan::pg::{
    SIFT_COLO_NOCHECKS, SIFT_COLO_NOWBUF, SIFT_COLO_POINT_LAZY, SIFT_COLO_POINT_TIDS, SIFT_COLO_POINTS,
    SIFT_TOMB_DELETES, SIFT_TOMB_LOCK, UUID_LEN, col_rel_scan_info, fetch_heap_tuple, form_index_tuple, inv_err,
    ord_index_rel, scan_fields, tdesc_attr,
};
use crate::amscan::{AmScan, INDEX_MAX_KEYS, key_to_tid_d, tid_to_key_d};
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::host::{sift_errctx_pop, sift_errctx_push, sift_index_known_out};
use crate::leaf::pg;
use crate::root::pg_callbacks::rel_meta_info;
use crate::root::tomblog::sift_rs_col_log;
use crate::scan::point_scope::{
    sift_col_point_lazy, sift_col_point_tids, sift_col_wbuf_lookup_ok, sift_rs_col_wbuf_lookup,
};
use crate::scan::read::ops::{sift_rs_col_read, sift_rs_col_read_text};
use crate::scan::source::ColumnScanSource;
use crate::store::eng_tbl::sift_col_key_range;
use crate::table::col::api::SiftColDef;
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::runtime::sift_tomb_empty;
use crate::tomb::verdict::tomb_verdict;
use crate::track::track::sift_rs_col_track_own;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostIndexScan;
use sift_abi::HostRel;
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLT_DATE, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8,
    SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_NUMERIC, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP,
    SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_UUID,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{TEXTOID, UUIDOID, VARCHAROID};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::pg_leaf;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::types::{sift_flip7_types_key_numeric, sift_flip7_types_nan_numeric};
fn am_scan_source(
    so: &mut AmScan,
    idx: &HostRel,
    snap: &sift_abi::HostSnap,
    flags: u32,
    keys: Option<&SiftKeyRangeC>,
) -> Result<(), SiftError> {
    unsafe {
        if so.source.reuse(snap, flags, keys)? {
            return Ok(());
        }
        if so.source.close()?.is_some() {
            crate::pg::mcxt::host_mcxt_reset(so.scx)?;
        }
        so.source = ColumnScanSource::open(so.heap()?, idx, snap, &*so.scx, flags, keys)?;
        Ok(())
    }
}
pub(crate) fn scan_begin_pg_try(scan: &HostIndexScan, so: &mut AmScan, lazy: bool) -> Result<(), SiftError> {
    let fields = scan_fields(scan);
    let snap = fields.snapshot()?;
    let crate::amscan::pg::ScanFields { idx, nkeys, want_itup, is_mvcc, .. } = fields;
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(so.cxt);
        let info = col_rel_scan_info(idx)?;
        let (natts, ncols, rowkey) = (info.natts, info.defs.len() as c_int, info.rowkey);
        let rm = rel_meta_info(idx)?;
        so.first.clear();
        so.first.extend_from_slice(info.first);
        so.natts = natts;
        so.defs.clear();
        so.defs.extend_from_slice(info.defs);
        so.preds.clear();
        so.preds.resize(nkeys as usize, SiftColPredC::default());
        so.open_heap(rm.indrelid)?;
        pg::invalidate(idx)?;
        let rp = pg::scan_preds(
            so.defs.as_mut_ptr().cast(),
            ncols,
            so.first.as_mut_ptr().cast(),
            idx.as_ptr(),
            scan.as_ptr(),
            so.preds.as_mut_ptr().cast(),
        )?;
        let sat = rp.0;
        let mut recheck = rp.1;
        so.preds.retain(|p| sat && p.col >= 0);
        let lookup = so
            .preds
            .iter()
            .enumerate()
            .filter(|(_, p)| !want_itup && sift_col_wbuf_lookup_ok(&so.defs[p.col as usize], p.op as u32, p.nvals))
            .min_by_key(|(_, p)| p.nvals)
            .map(|(i, _)| i);
        so.log = ptr::null_mut();
        if !pg::no_hide() && rowkey && is_mvcc {
            let log_p = sift_rs_col_log(idx, true)?;
            if let Some(log_p) = log_p
                && !sift_tomb_empty(&*log_p.as_ptr().cast())
                && !sift_rs_col_track_own(log_p)
            {
                so.log = log_p.as_ptr();
            }
        }
        let flags = SIFT_COLO_NOCHECKS
            | SIFT_COLO_POINTS
            | if lookup.is_some() { SIFT_COLO_NOWBUF } else { 0 }
            | if want_itup { 0 } else { SIFT_COLO_POINT_TIDS | if lazy { SIFT_COLO_POINT_LAZY } else { 0 } };
        let mut keys = SiftKeyRangeC::new_zeroed();
        let bounded = sat
            && sift_col_key_range(
                idx,
                sift_pg_base::pg::borrow::PgRef::from_raw(so.preds.as_mut_ptr().cast()),
                so.preds.len() as c_int,
                Some(&mut *(&raw mut keys).cast()),
            );
        am_scan_source(so, idx, snap, flags, bounded.then_some(&keys))?;
        if sat {
            let src = so.source.get()?;
            let pending = match lookup {
                Some(i) => sift_rs_col_wbuf_lookup(src, &so.preds[i])?,
                None => Vec::new(),
            };
            crate::scan::source::ops::sift_rs_col_begin_zones(src, &so.preds, &[], 0, u32::MAX)?;
            so.tids.clear();
            let tids = sift_col_point_tids(src);
            let count = u32::try_from(tids.len() + pending.len())
                .map_err(|_| SiftError::oom("column scan point TID buffer overflow", "Narrow scan predicates."))?;
            so.tids.reserve(count as usize)?;
            for tid in tids.iter().copied().map(key_to_tid_d).chain(pending) {
                so.tids.push(tid)?;
            }
            so.lazy = sift_col_point_lazy(src).then_some(0);
            recheck |= !so.tids.is_empty() || so.lazy.is_some();
        } else {
            so.unsat = true;
        }
        recheck |= so.preds.iter().any(|p| so.defs[p.col as usize].col_type == SIFT_COLT_NUMERIC);
        so.recheck = recheck;
        so.started = true;
        drop(_old_mcxt);
        pg::pgstat_count_index_scan(idx, &mut *core::ptr::from_mut(so.source.get()?).cast(), scan)?;
    }
    Ok(())
}
pub(crate) fn tomb_hides_pg_try(
    so: &AmScan,
    snap: &sift_abi::HostSnap,
    tid: &CItemPointerData,
) -> Result<bool, SiftError> {
    if so.log.is_null() {
        return Ok(false);
    }
    unsafe {
        for e in (*so.log.cast::<CSiftTombLog>()).find(tid_to_key_d(tid))? {
            if e.kind != SIFT_TOMB_LOCK && tomb_verdict(&*snap.as_ptr(), e)? == SIFT_TOMB_DELETES {
                let _ = pg::count_hidden();
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub(crate) fn tbm_add_tuples_try(
    tbm: &mut sift_pg_base::sys::pg::TIDBitmap,
    tids: &[CItemPointerData],
    recheck: bool,
) -> Result<(), SiftError> {
    let n = c_int::try_from(tids.len()).map_err(|_| SiftError::invariant("too many TIDs for TIDBitmap"))?;
    let tbm = ptr::from_mut(tbm).cast();
    let tids = tids.as_ptr().cast_mut();
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::externs::tbm_add_tuples(tbm, tids.cast(), n, recheck)) }
}
pub(crate) fn returns_str_pg(desc: &sift_abi::PgTupleDesc, a: c_int, nleaves: c_int, json: bool) -> bool {
    let (t, _, _, _) = tdesc_attr(desc, a - 1, 0);
    !json && nleaves == 1 && (t == TEXTOID || t == VARCHAROID || t == UUIDOID)
}
fn fixed(def: &SiftColDef) -> bool {
    matches!(
        def.col_type,
        SIFT_COLT_INT2
            | SIFT_COLT_INT4
            | SIFT_COLT_INT8
            | SIFT_COLT_BOOL
            | SIFT_COLT_DATE
            | SIFT_COLT_TIMESTAMP
            | SIFT_COLT_TIMESTAMPTZ
            | SIFT_COLT_FLOAT4
            | SIFT_COLT_FLOAT8
    )
}
pub(crate) fn amcanreturn_pg_try(index: &HostRel, attno: c_int) -> Result<bool, SiftError> {
    if unsafe { sift_index_known_out(index.as_ptr()) } {
        return Ok(false);
    }
    let info = col_rel_scan_info(index)?;
    let a = attno as usize;
    let Some([def]) = info.leaves(a) else { return Ok(false) };
    Ok(!info.name[a]
        && def.path_bytes().is_empty()
        && def.flags & SIFT_COLD_LOSSY == 0
        && match def.col_type {
            SIFT_COLT_NUMERIC => def.store == SIFT_COLS_INT,
            SIFT_COLT_TEXT | SIFT_COLT_UUID => info.ret[a] && def.store == SIFT_COLS_STR,
            _ => fixed(def),
        })
}
struct IndexTupleValues<'a> {
    ints: &'a [i64],
    floats: &'a [f64],
    nulls: &'a [u64],
    overflow: &'a [u64],
    offsets: &'a [u64],
    bytes: &'a [u8],
}
impl<'a> IndexTupleValues<'a> {
    fn read(v: &'a SiftColVecC) -> Self {
        use sift_pg_base::guard::opt_slice;
        let n = v.n as usize;
        unsafe {
            let offsets = opt_slice(v.voff, n + 1);
            Self {
                ints: opt_slice(v.i, n),
                floats: opt_slice(v.f, n),
                nulls: opt_slice(v.nulls, n.div_ceil(64)),
                overflow: opt_slice(v.ovf, n.div_ceil(64)),
                offsets,
                bytes: opt_slice(v.vbytes.cast(), offsets.last().copied().unwrap_or(0) as usize),
            }
        }
    }
    fn is_null(&self, k: usize) -> bool {
        !self.nulls.is_empty() && sift_abi::bits::bit_test(self.nulls, k)
    }
    fn datum(&self, def: &SiftColDef, k: usize) -> Result<usize, SiftError> {
        unsafe {
            Ok(match def.col_type {
                SIFT_COLT_INT2 => sift_abi::datum::from_i16(self.ints[k] as i16),
                SIFT_COLT_INT4 | SIFT_COLT_DATE => sift_abi::datum::from_i32(self.ints[k] as i32),
                SIFT_COLT_INT8 | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ => self.ints[k] as usize,
                SIFT_COLT_BOOL => usize::from(self.ints[k] != 0),
                SIFT_COLT_FLOAT4 => {
                    pg::f4_datum(0, true, self.floats[k], false, ptr::null_mut(), 0, false, 0)? as usize
                }
                SIFT_COLT_FLOAT8 => self.floats[k].to_bits() as usize,
                SIFT_COLT_NUMERIC => sift_flip7_types_key_numeric(c_int::from(def.scale), self.ints[k])?,
                SIFT_COLT_TEXT | SIFT_COLT_UUID => {
                    let bytes = &self.bytes[self.offsets[k] as usize..self.offsets[k + 1] as usize];
                    if def.col_type == SIFT_COLT_UUID {
                        if bytes.len() != UUID_LEN {
                            return Err(inv_err(&format!(
                                "sift_col: the uuid of a dictionary holds {} bytes",
                                bytes.len()
                            )));
                        }
                        McxtRef::from_raw(ptr::null_mut()).alloc_slice(bytes)?.as_ptr() as usize
                    } else {
                        pg::f4_datum(0, false, 0.0, true, bytes.as_ptr().cast(), bytes.len() as u32, false, 0)? as usize
                    }
                }
                t => return Err(inv_err(&format!("sift_col: no value of type {t} to return"))),
            })
        }
    }
    fn put(&self, dst: &mut [u8], def: &SiftColDef, k: usize) {
        match def.col_type {
            SIFT_COLT_INT2 => dst[..2].copy_from_slice(&(self.ints[k] as i16).to_ne_bytes()),
            SIFT_COLT_INT4 | SIFT_COLT_DATE => dst[..4].copy_from_slice(&(self.ints[k] as i32).to_ne_bytes()),
            SIFT_COLT_BOOL => dst[0] = u8::from(self.ints[k] != 0),
            SIFT_COLT_FLOAT4 => dst[..4].copy_from_slice(&(self.floats[k] as f32).to_ne_bytes()),
            SIFT_COLT_FLOAT8 => dst[..8].copy_from_slice(&self.floats[k].to_ne_bytes()),
            _ => dst[..8].copy_from_slice(&self.ints[k].to_ne_bytes()),
        }
    }
}
fn am_heap_str(
    scan: &HostIndexScan,
    so: &mut AmScan,
    attno: c_int,
    tid: &CItemPointerData,
) -> Result<(usize, bool), SiftError> {
    unsafe {
        let fields = scan_fields(scan);
        let snap = fields.snapshot()?;
        let idx = fields.idx;
        let desc = fields.desc;
        let rm = rel_meta_info(idx)?;
        let (_, attlen, attbyval, _) = tdesc_attr(desc, attno - 1, 0);
        let hattr = (rm.indkey[(attno - 1) as usize]) as i32;
        if !fetch_heap_tuple(so, &*snap, tid)? {
            return Ok((0, true));
        }
        let rg = pg_leaf!(RootPage; i32s_0: 10, p0:  so.slot , i32s_2: hattr).try_run()?;
        let isn = rg.b0;
        let mut v = rg.u64s_0 as usize;
        if !isn {
            let rc = pg::f4_datum(v as u64, false, 0.0, false, core::ptr::null_mut(), 0, attbyval, attlen)?;
            v = rc as usize;
        }
        pg::exec_clear_tuple(&*so.slot.cast())?;
        Ok((v, isn))
    }
}
fn am_fast_init(scan: &HostIndexScan, so: &mut AmScan) -> Result<(), SiftError> {
    let crate::amscan::pg::ScanFields { idx, desc, .. } = scan_fields(scan);
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(so.cxt);
        let vals = [0usize; INDEX_MAX_KEYS];
        let mut chk = [0usize; INDEX_MAX_KEYS];
        let mut nulls = [true; INDEX_MAX_KEYS];
        let mut fast = true;
        for a in 1..=so.natts {
            if !amcanreturn_pg_try(idx, a)?
                || (so.project && !sift_pg_base::pg::externs::bms_is_member(a, so.want.cast()))
            {
                continue;
            }
            let col = so.first[a as usize] as usize;
            fast &= fixed(&so.defs[col]) && tdesc_attr(desc, a - 1, 0).2;
            so.columns.push(super::FastColumn { attno: a, col, ..Default::default() });
            nulls[(a - 1) as usize] = false;
        }
        so.fast = Some(false);
        if !fast {
            return Ok(());
        }
        let (ftup, mut off) = form_index_tuple(desc, &vals, &nulls)?;
        let mut tmp = ftup.to_vec();
        so.ftup = Some(ptr::NonNull::from(&mut *ftup));
        for (j, column) in so.columns.iter_mut().enumerate() {
            let attno = column.attno;
            let (_, attlen, _, aligned) = tdesc_attr(desc, attno - 1, off);
            off = aligned;
            column.offset = off;
            let fill = (j + 1) as u8;
            tmp[off..off + attlen as usize].fill(fill);
            chk[(attno - 1) as usize] = usize::from_ne_bytes([fill; size_of::<usize>()]);
            off += attlen as usize;
        }
        let (probe, _) = form_index_tuple(desc, &chk, &nulls)?;
        if *probe == *tmp {
            so.fast = Some(true);
        }
        crate::pg::externs::pfree(probe.as_mut_ptr().cast());
    }
    Ok(())
}
pub(crate) fn fill_batch_itup_pg_try(
    scan: &HostIndexScan,
    so: &mut AmScan,
    unit: &SiftColUnitC,
    sel: &SiftColSelC,
) -> Result<(), SiftError> {
    {
        if so.fast.is_none() {
            am_fast_init(scan, so)?;
        }
        if so.fast == Some(true) {
            let mut ovf = false;
            for column in &mut so.columns {
                sift_rs_col_read(unit, column.col as i32, Some(sel), &mut column.vector)?;
                ovf |= !column.vector.ovf.is_null();
            }
            so.funit = !ovf;
        }
        if !so.funit {
            let total = so.tids.len() * so.natts as usize;
            so.vals.clear();
            so.vals.resize(total, 0)?;
            so.nulls.clear();
            so.nulls.resize(total, true)?;
            for j in 0..so.columns.len() {
                let a = so.columns[j].attno;
                let col = so.columns[j].col as i32;
                let def = so.defs[col as usize];
                let isstr = def.store == SIFT_COLS_STR;
                let mut vec = SiftColVecC::default();
                if isstr {
                    sift_rs_col_read_text(unit, col, sel, &mut vec)?;
                } else {
                    sift_rs_col_read(unit, col, Some(sel), &mut vec)?;
                }
                let values = IndexTupleValues::read(&vec);
                for k in 0..so.tids.len() {
                    let isnull = values.is_null(k);
                    let ovf = !values.overflow.is_empty() && sift_abi::bits::bit_test(values.overflow, k);
                    let slot_i = k * so.natts as usize + (a - 1) as usize;
                    so.nulls[slot_i] = isnull && !ovf;
                    if ovf && isstr {
                        let tid = so.tids[k];
                        let (v, hnull) = am_heap_str(scan, so, a, &tid)?;
                        so.vals[slot_i] = v;
                        so.nulls[slot_i] = hnull;
                    } else if ovf {
                        if def.col_type != SIFT_COLT_NUMERIC {
                            return Err(inv_err(&format!("sift_col: a value of column {a} overflowed the index")));
                        }
                        so.vals[slot_i] = sift_flip7_types_nan_numeric()?;
                    } else if !isnull {
                        so.vals[slot_i] = values.datum(&def, k)?;
                    }
                }
            }
        }
    }
    Ok(())
}
pub(crate) fn emit_tuple_pg_try(scan: &HostIndexScan, so: &mut AmScan) -> Result<(), SiftError> {
    let crate::amscan::pg::ScanFields { desc, want_itup, .. } = scan_fields(scan);
    unsafe {
        let tid = so.tids[so.pos];
        let blk = ((tid.bi_hi as u32) << 16) | (tid.bi_lo as u32);
        let k = so.pos;
        let itup = if !want_itup {
            ptr::null_mut()
        } else if so.funit && so.columns.iter().all(|c| !IndexTupleValues::read(&c.vector).is_null(k)) {
            let ftup = so.ftup.as_mut().ok_or_else(|| inv_err("missing fixed index tuple"))?.as_mut();
            for column in &so.columns {
                IndexTupleValues::read(&column.vector).put(&mut ftup[column.offset..], &so.defs[column.col], k);
            }
            ftup.as_mut_ptr().cast()
        } else {
            if !so.itup.is_null() {
                crate::pg::externs::pfree(core::mem::replace(&mut so.itup, ptr::null_mut()));
            }
            let (t, _) = if so.funit {
                let mut vals = [0usize; INDEX_MAX_KEYS];
                let mut nulls = [true; INDEX_MAX_KEYS];
                for column in &so.columns {
                    let v = IndexTupleValues::read(&column.vector);
                    let att = (column.attno - 1) as usize;
                    nulls[att] = v.is_null(k);
                    if !nulls[att] {
                        vals[att] = v.datum(&so.defs[column.col], k)?;
                    }
                }
                form_index_tuple(desc, &vals, &nulls)?
            } else {
                let n = so.natts as usize;
                let row = k * n..(k + 1) * n;
                form_index_tuple(desc, &so.vals[row.clone()], &so.nulls[row])?
            };
            so.itup = t.as_mut_ptr().cast();
            so.itup
        };
        pg::scan_tuple(
            scan,
            blk,
            u32::from(tid.ip_posid),
            so.recheck,
            want_itup,
            itup.cast::<sift_pg_sys::pg::IndexTupleData>().as_mut(),
        );
    }
    Ok(())
}
pub extern "C" fn sift_col_ambeginscan(index: &HostRel, nkeys: c_int, norderbys: c_int) -> *mut HostIndexScan {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let scan = pg::scan_begin(index.as_ptr().cast(), nkeys, norderbys)?;
            let header = &mut *pg::scan_fields(&*scan).0.cast::<super::ColScanOpaqueC>();
            let cx = McxtRef::from_raw(ptr::null_mut());
            header.state = cx.own(AmScan::new(header, cx))?.as_opaque();
            *out = scan;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_amrescan(
    scan: &HostIndexScan,
    keys: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::ScanKeyData>>,
    nkeys: c_int,
    _orderbys: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::ScanKeyData>>,
    _norderbys: c_int,
) {
    unsafe {
        let keys = crate::guard::opt_slice(
            keys.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr).cast_const(),
            nkeys.max(0) as usize,
        );
        pg_global::result(|| access::rescan(scan, keys));
    }
}
pub extern "C" fn sift_col_amendscan(scan: &HostIndexScan) {
    crate::common::global_result(|| access::end_scan(scan));
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_amcanreturn(index: &HostRel, attno: c_int) -> bool {
    crate::common::global_result_out(false, |out| {
        *out = crate::amscan::amcanreturn_pg_try(index, attno)?;
        Ok(())
    })
}
pub extern "C" fn sift_col_ammarkpos(scan: &HostIndexScan) {
    crate::common::global_result(|| access::position(scan, false));
}
pub extern "C" fn sift_col_amrestrpos(scan: &HostIndexScan) {
    crate::common::global_result(|| access::position(scan, true));
}
fn scan_with_context<T: Default>(scan: &HostIndexScan, run: impl FnOnce() -> Result<T, SiftError>) -> T {
    unsafe {
        let oid = pg_global::result_out(0u32, |out| {
            let mut relation = pg_leaf!(RootRelation; p0: ord_index_rel(scan).as_ptr());
            relation.try_call()?;
            *out = relation.u32s_0;
            Ok(())
        });
        let mut ctx: CErrCtx = FromZeros::new_zeroed();
        sift_errctx_push(&mut ctx, oid);
        let value = pg_global::result_out(T::default(), |out| {
            *out = run()?;
            Ok(())
        });
        sift_errctx_pop(&mut ctx);
        value
    }
}
pub extern "C" fn sift_col_amgetbitmap(scan: &HostIndexScan, tbm: &mut sift_pg_base::sys::pg::TIDBitmap) -> i64 {
    scan_with_context(scan, || access::bitmap(scan, tbm))
}
pub extern "C" fn sift_col_amgettuple(scan: &HostIndexScan, dir: c_int) -> bool {
    scan_with_context(scan, || access::next_tuple(scan, dir))
}

use crate::abi::bm::{SIFT_COL_MAX_COLS, SIFT_SCOPE_MAX};
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::abi::pg_req::{RootArgument, RootOptions, RootOwner, RootStats, RootVerify};
use crate::bm25::SiftSegEntry;
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::root::pg_callbacks::{dir_read_snap, mcxt_create, pg_corrupt};
use crate::root::verify::{RowHashC, vfy_row_hash_impl};
use crate::root::verify_orch::{
    SiftDirPartC, VfyHost, vfy_collect_all_keys_impl, vfy_step_part_bounds_impl, vfy_step_scope_impl,
    vfy_step_segment_impl,
};
use crate::scan::SIFT_COL_META_FLAG;
use crate::seg::segment::Segment;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::track::tid_to_key;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::SIFT_COL_MAX_LANES;
use sift_pg_core::sys::root::range::SiftBound;
pub(super) enum VerifyShell {}
pub(crate) enum VerifyCheck {}
struct ColVerifyRs<'a> {
    owner: *mut c_void,
    index: &'a HostRel,
    rel: *mut HostRel,
    schema: *const SiftColSchema,
    nscope: c_int,
    ncut: c_int,
    scope_leaf: *const c_int,
    scope_cols: *const bool,
    segcx: *mut HostMemCtx,
    batch: *mut SiftColBatchC,
    parts: *mut SiftDirPartC,
    nparts: c_int,
    keys: *mut c_void,
    rows: *mut c_void,
    put: *mut c_void,
    get: *mut c_void,
    img: *mut c_void,
    nscope_rows: u64,
    ndocs: u64,
    hashes: bool,
    scoped: bool,
    heapallindexed: bool,
    sorted: bool,
}
pub(super) struct HeapCheckRs<'a> {
    cv: *mut ColVerifyRs<'a>,
    tmp: *mut HostMemCtx,
    winblk: u32,
    win: Vec<RowHashC>,
    ahead: RowHashC,
    have_ahead: bool,
    eof: bool,
    checked: i64,
}
struct ShellInfo<'a> {
    cv: *mut ColVerifyRs<'a>,
    snap: *mut sift_abi::HostSnap,
    seg: *const SiftSegEntry,
    cxt: *mut HostMemCtx,
    snapshot: *mut sift_abi::HostSnap,
    owner: *mut c_void,
}
fn read_shell<'a>(sh: PgRef<'_, VerifyShell>) -> Result<ShellInfo<'a>, SiftError> {
    let r = unsafe { pg_leaf!(RootVerify; i32s_0: 1, p0: sh.as_ptr()).try_run()? };
    Ok(ShellInfo {
        cv: r.p1.cast(),
        snap: r.p2.cast(),
        seg: r.p3.cast(),
        cxt: r.p4.cast(),
        snapshot: r.p5.cast(),
        owner: r.p6,
    })
}
fn snap_details(
    s: &sift_pg_base::abi::engine::CSiftDirSnapshot,
) -> (*const SiftSegEntry, c_int, u32, u32, u64, c_int, u32) {
    let chain0 = if s.nchain > 0 { unsafe { *s.chain } } else { sift_abi::pg::INVALID_BLOCK_NUMBER };
    (
        unsafe { s.segs_ptr().cast() },
        s.nsegs,
        s.version,
        s.meta_u32(crate::consts::SIFT_META_OFF_FLAGS),
        s.meta_u64(32),
        s.nchain,
        chain0,
    )
}
fn keys_begin(cv: &mut ColVerifyRs<'_>) -> Result<(), SiftError> {
    let r = unsafe { pg_leaf!(RootOwner; i32s_0: 0, p0: cv.owner).try_run()? };
    cv.keys = r.p1.cast();
    Ok(())
}
fn keys_end(cv: &mut ColVerifyRs<'_>) {
    if !cv.keys.is_null() {
        let mut r = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner, p1: cv.keys, b1: true);
        unsafe {
            let _ = r.try_call();
        };
        cv.keys = ptr::null_mut();
    }
}
fn rows_begin(cv: &mut ColVerifyRs<'_>) -> Result<(), SiftError> {
    let mut r = pg_leaf!(RootOwner; i32s_0: 4, p0: cv.owner, u64s_0: size_of::<RowHashC>() as u64, b0: cv.heapallindexed && cv.scoped);
    unsafe { r.try_call()? };
    cv.rows = r.p1.cast();
    cv.put = r.p2.cast();
    cv.get = r.p3;
    cv.img = r.p4;
    Ok(())
}
fn sort_rows(cv: &mut ColVerifyRs<'_>) -> Result<(), SiftError> {
    if !cv.sorted {
        unsafe { pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner, p1: cv.rows).try_run()? };
        cv.sorted = true;
    }
    Ok(())
}
fn next_row_raw(cv: &ColVerifyRs<'_>, rh: &mut RowHashC) -> Result<bool, SiftError> {
    let mut r = pg_leaf!(RootOwner; i32s_0: 6, p0: cv.owner, p1: cv.rows, p2: cv.get, p3: ptr::from_mut(rh), u64s_0: size_of::<RowHashC>() as u64);
    unsafe { r.try_call()? };
    Ok(r.b0)
}
fn dup_key(cv: &ColVerifyRs<'_>) -> Result<Option<i64>, SiftError> {
    unsafe {
        let _r = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner, p1: cv.keys).try_run()?;
        let (mut prev, mut first) = (0i64, true);
        loop {
            let mut g = pg_leaf!(RootOwner; i32s_0: 3, p0: cv.owner, p1: cv.keys);
            g.try_call()?;
            if !g.b0 {
                return Ok(None);
            }
            if !first && g.i64s_0 == prev {
                return Ok(Some(g.i64s_0));
            }
            prev = g.i64s_0;
            first = false;
        }
    }
}
impl VfyHost for ColVerifyRs<'_> {
    fn put_key(&self, key: u64) -> Result<(), SiftError> {
        let mut r = RootOwner {
            i32s_0: 1,
            p0: self.owner.cast(),
            p1: self.keys.cast(),
            i64s_0: key as i64,
            ..Default::default()
        };
        unsafe { r.try_call() }
    }
    fn put_row(&self, rh: &RowHashC) -> Result<(), SiftError> {
        let mut r = RootOwner {
            i32s_0: 5,
            p0: self.owner.cast(),
            p1: self.rows.cast(),
            p2: self.put.cast(),
            p3: self.img,
            p4: ptr::from_ref(rh).cast::<c_void>().cast_mut(),
            i64s_0: rh.key as i64,
            i64s_1: rh.skey,
            i32s_2: rh.sleaf,
            u64s_0: size_of::<RowHashC>() as u64,
            ..Default::default()
        };
        unsafe { r.try_call() }
    }
    fn next_row(&self, rh: &mut RowHashC) -> Result<bool, SiftError> {
        next_row_raw(self, rh)
    }
    fn check_shape_wide(
        &self,
        idx: &HostRel,
        def: &SiftColDef,
        row: &SiftColRowC,
        col: c_int,
    ) -> Result<(), SiftError> {
        unsafe {
            let v = &*row.val.add(col as usize);
            let lanes = def.lanes as usize;
            if !v.isnull {
                let mut lane = [<SiftColValueC as FromZeros>::new_zeroed(); SIFT_COL_MAX_LANES];
                let mut r = RootVerify {
                    i32s_0: 4,
                    p0: ptr::from_ref(def).cast::<c_void>().cast_mut(),
                    p1: lane.as_mut_ptr().cast(),
                    p2: v.v as *mut c_void,
                    u64s_0: u64::from(v.len),
                    ..Default::default()
                };
                r.try_call()?;
                for j in 1..lanes {
                    let (rv, lj) = (&*row.val.add(col as usize + j), lane[j]);
                    if rv.isnull != lj.isnull
                        || rv.overflow != lj.overflow
                        || (!lj.isnull && (rv.v as i64) != (lj.v as i64))
                    {
                        let msg = format!("Lane {j} of leaf {col} is not what the value gives.");
                        return pg_corrupt(idx, &msg);
                    }
                }
            } else {
                for j in 1..lanes {
                    let rv = &*row.val.add(col as usize + j);
                    if !rv.isnull {
                        let msg = format!("Lane {j} of leaf {col} holds a value for a NULL.");
                        return pg_corrupt(idx, &msg);
                    }
                }
            }
            Ok(())
        }
    }
    fn check_interval_wide(&self, hi: i64, lo: i64, months: i64) -> bool {
        let mut r = pg_leaf!(RootVerify; i32s_0: 5, i64s_0: hi, i64s_1: lo, i64s_2: months);
        unsafe {
            let _ = r.try_call();
            r.b0
        }
    }
    fn rows_within(&self, seg: Segment<'_>, lo: &SiftBound, hi: Option<&SiftBound>) -> Result<bool, SiftError> {
        let hi_p = hi.map_or(ptr::null(), ptr::from_ref);
        Ok(unsafe {
            crate::store::eng::sift_colk_rows_within(core::ptr::from_ref(seg.record()).cast_mut().cast(), lo, hi_p)
        })
    }
}
pub(super) fn vfy_step_store(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let info = read_shell(sh)?;
        let cv = &mut *info.cv;
        cv.owner = info.owner;
        let r_rel = pg_leaf!(RootOptions; i32s_0: 2, p0: cv.index.as_ptr(), p1: info.cxt, b0: true).try_run()?;
        cv.rel = r_rel.p2.cast();
        cv.schema = r_rel.p3.cast();
        cv.nscope = r_rel.i32s_3;
        cv.ncut = r_rel.u32s_0 as i32;
        cv.scope_leaf = r_rel.p9.cast();
        cv.scope_cols = r_rel.p10.cast();
        cv.batch = crate::core::batch::sift_cbatch_create(info.cxt, cv.schema);
        let _r_v = pg_leaf!(RootStats; i32s_0: 2, p0: cv.index.as_ptr(), b0: true).try_run()?;
        let (snap, _, _, ver, flags, _, nchain, chain0, _) = dir_read_snap(cv.index, 0, false, false)?;
        let _r_set = pg_leaf!(RootVerify; i32s_0: 7, p0: sh.as_ptr(), p1: snap).try_run()?;
        let hash = (*cv.schema).hash;
        let r_ld = pg_leaf!(RootStats; i32s_0: 3, p0: snap, u32s_0: hash, b1: false).try_run()?;
        if (flags & SIFT_COL_META_FLAG) == 0 || r_ld.b0 {
            return pg_corrupt(cv.index, "The metapage does not describe this column layout.");
        }
        if nchain > 0 {
            let r_dc = pg_leaf!(RootStats; i32s_0: 4, p0: cv.index.as_ptr(), u32s_0: chain0, u32s_1: ver).try_run()?;
            cv.parts = r_dc.p1.cast();
            cv.nparts = r_dc.i32s_2;
        }
        Ok(())
    }
}
pub(super) fn vfy_after_store(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let info = read_shell(sh)?;
        let cv = &mut *info.cv;
        cv.segcx = crate::root::pg_callbacks::mcxt_create_mem(
            sift_pg_base::pg::context(info.cxt),
            c"sift_col verify segment",
        )?;
        let (segs, nsegs, _, _, _, _, _) = snap_details(&*info.snap.cast());
        let slice = crate::guard::opt_slice(segs, nsegs.max(0) as usize);
        cv.scoped = slice.iter().any(|e| (e.flags & SIFT_SEG_SCOPE) != 0);
        cv.hashes = cv.heapallindexed || cv.scoped;
        keys_begin(cv)?;
        if cv.hashes {
            rows_begin(cv)?;
        }
        Ok(())
    }
}
fn scope_columns<'a>(ns: usize, read: impl Fn(usize) -> &'a [bool]) -> Result<[&'a [bool]; SIFT_SCOPE_MAX], SiftError> {
    let mut scols: [&[bool]; SIFT_SCOPE_MAX] = [&[]; SIFT_SCOPE_MAX];
    let columns = scols.get_mut(..ns).ok_or_else(|| SiftError::corrupt_index("too many scopes"))?;
    for (s, cols) in columns.iter_mut().enumerate() {
        *cols = read(s * SIFT_COL_MAX_COLS);
    }
    Ok(scols)
}
pub(super) fn vfy_step_segment(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let info = read_shell(sh)?;
        let cv = &mut *info.cv;
        let (segs, _, _, _, _, _, _) = snap_details(&*info.snap.cast());
        let seg_at = info.seg.offset_from(segs) as i32;
        let ns = cv.nscope.max(0) as usize;
        let scols = scope_columns(ns, |offset| opt_slice(cv.scope_cols.add(offset), (*cv.schema).ncols()))?;
        let (mut ndocs, mut nscope_rows) = (cv.ndocs, cv.nscope_rows);
        let batch_ptr = cv.batch;
        let mut segcx = core::mem::ManuallyDrop::new(
            sift_pg_base::pg::PgMemCtx::from_owned(cv.segcx)
                .ok_or_else(|| SiftError::invariant("missing verify segment context"))?,
        );
        let res = vfy_step_segment_impl(
            cv,
            cv.index,
            &*cv.schema,
            opt_slice(cv.scope_leaf, ns),
            &scols[..ns],
            &mut segcx,
            &mut *batch_ptr,
            &*info.seg,
            seg_at,
            opt_slice(cv.parts, cv.nparts.max(0) as usize),
            cv.hashes,
            &mut ndocs,
            &mut nscope_rows,
        );
        cv.ndocs = ndocs;
        cv.nscope_rows = nscope_rows;
        res
    }
}
pub(super) fn vfy_step_totals(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let info = read_shell(sh)?;
        let cv = &*info.cv;
        let (_, _, _, _, meta_ndocs, _, _) = snap_details(&*info.snap.cast());
        if cv.ndocs != meta_ndocs {
            let msg = format!("Metapage totals {meta_ndocs} rows, segments {}.", cv.ndocs);
            return pg_corrupt(cv.index, &msg);
        }
        Ok(())
    }
}
pub(super) fn vfy_step_part_bounds(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let info = read_shell(sh)?;
        let cv = &*info.cv;
        vfy_step_part_bounds_impl(opt_slice(cv.parts, cv.nparts.max(0) as usize), cv.ncut)
    }
}
pub(super) fn vfy_step_duplicates(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let info = read_shell(sh)?;
        let cv = &mut *info.cv;
        if dup_key(cv)?.is_none() {
            return Ok(());
        }
        keys_end(cv);
        keys_begin(cv)?;
        crate::table::f2::pg::lock_page(
            cv.index.as_ptr(),
            crate::abi::consts::SIFT_MAINT_LOCK_BLKNO,
            crate::abi::consts::SHARE_LOCK,
        )?;
        let res = (|| -> Result<(), SiftError> {
            let (view, segs, nsegs, _, _, _, _, _, _) = dir_read_snap(cv.index, 0, false, false)?;
            let batch_ptr = cv.batch;
            let mut segcx = core::mem::ManuallyDrop::new(
                sift_pg_base::pg::PgMemCtx::from_owned(cv.segcx)
                    .ok_or_else(|| SiftError::invariant("missing verify segment context"))?,
            );
            let col_res = vfy_collect_all_keys_impl(
                cv,
                cv.index,
                &*cv.schema,
                &mut segcx,
                &mut *batch_ptr,
                opt_slice(segs, nsegs.max(0) as usize),
            );
            crate::execution_kernels::sift_dir_free(view.cast());
            col_res
        })();
        let _ = crate::table::f2::pg::unlock_page(
            cv.index.as_ptr(),
            crate::abi::consts::SIFT_MAINT_LOCK_BLKNO,
            crate::abi::consts::SHARE_LOCK,
        );
        res?;
        if let Some(dup) = dup_key(cv)? {
            let blk = ((dup as u64) >> 16) as u32;
            let off = (dup as u64) & 0xFFFF;
            let msg = format!("Row ({blk},{off}) is live in the index twice.");
            return pg_corrupt(cv.index, &msg);
        }
        Ok(())
    }
}
pub(super) fn vfy_step_scope(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let info = read_shell(sh)?;
        let cv = &mut *info.cv;
        let ns = cv.nscope.max(0) as usize;
        let scols = scope_columns(ns, |offset| opt_slice(cv.scope_cols.add(offset), (*cv.schema).ncols()))?;
        sort_rows(cv)?;
        vfy_step_scope_impl(cv, opt_slice(cv.scope_leaf, ns), &scols[..ns])
    }
}
pub(super) fn vfy_step_extra(
    ck: Option<PgRef<'_, VerifyCheck>>,
    sh: PgRef<'_, VerifyShell>,
) -> Result<bool, SiftError> {
    let ck_p = ck.map_or(ptr::null_mut(), PgRef::as_ptr);
    unsafe {
        let info = read_shell(sh)?;
        let cv = &*info.cv;
        let r = pg_leaf!(RootVerify; i32s_0: 2, p0: ck_p, p1: sh.as_ptr(), i32s_2: 0).try_run()?;
        let mut ok = r.b0;
        if ok {
            let r2 = pg_leaf!(RootVerify; i32s_0: 2, p0: ck_p, p1: sh.as_ptr(), i32s_2: 1).try_run()?;
            ok = r2.b0;
        }
        if ok && cv.nscope_rows > 0 {
            let r3 = pg_leaf!(RootVerify; i32s_0: 2, p0: ck_p, p1: sh.as_ptr(), i32s_2: 2).try_run()?;
            ok = r3.b0;
        }
        Ok(ok)
    }
}
fn heap_window(hc: &mut HeapCheckRs<'_>, blk: u32) -> Result<(), SiftError> {
    unsafe {
        hc.win.clear();
        hc.winblk = blk;
        let cv = &*hc.cv;
        while !hc.eof {
            if !hc.have_ahead {
                if !next_row_raw(cv, &mut hc.ahead)? {
                    hc.eof = true;
                    break;
                }
                hc.have_ahead = true;
            }
            let ablk = (hc.ahead.key >> 16) as u32;
            if ablk > blk {
                break;
            }
            hc.have_ahead = false;
            if ablk < blk || hc.ahead.sleaf >= 0 {
                continue;
            }
            hc.win.push(hc.ahead);
        }
        Ok(())
    }
}
pub(super) unsafe fn vfy_heap_cb(
    hc: &mut HeapCheckRs<'_>,
    tid: &CItemPointerData,
    values: Option<PgRef<'_, c_void>>,
    isnull: Option<PgRef<'_, c_void>>,
) -> Result<(), SiftError> {
    unsafe {
        let cv = &*hc.cv;
        let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
        let off = tid.ip_posid;
        let key = tid_to_key(blk, off);
        if blk != hc.winblk {
            if hc.winblk != u32::MAX && blk <= hc.winblk {
                return Err(SiftError::invariant(format!(
                    "sift_col: the heap scan of a verification went back from block {} to {blk}",
                    hc.winblk
                )));
            }
            heap_window(hc, blk)?;
        }
        let found = match hc.win.binary_search_by_key(&key, |h| h.key) {
            Ok(i) => hc.win[i],
            Err(_) => {
                let msg = format!("Heap tuple ({blk},{off}) is not in the index.");
                return pg_corrupt(cv.index, &msg);
            }
        };
        let mut row = SiftColRowC::default();
        let values_p = values.map_or(ptr::null_mut(), PgRef::as_ptr);
        let isnull_p = isnull.map_or(ptr::null_mut(), PgRef::as_ptr);
        let _r_mr = pg_leaf!(RootVerify; i32s_0: 6, p0: cv.index.as_ptr(), p1: cv.rel, p2: ptr::from_ref(tid).cast_mut(), p3: values_p, p4: isnull_p, p5: &raw mut row, p6: hc.tmp).try_run()?;
        let heap_rh = vfy_row_hash_impl(&*cv.schema, &row, key, None);
        let diff = if found.strovf { found.rest != heap_rh.rest } else { found.hash != heap_rh.hash };
        if diff {
            let msg = format!("The values of heap tuple ({blk},{off}) differ from the index's.");
            return pg_corrupt(cv.index, &msg);
        }
        if found.known && found.tags != heap_rh.tags {
            let msg = format!("The types of the overflow values of heap tuple ({blk},{off}) differ from the index's.");
            return pg_corrupt(cv.index, &msg);
        }
        hc.checked += 1;
        let _ = crate::pg::mcxt::host_mcxt_reset(hc.tmp);
        Ok(())
    }
}
pub(super) fn vfy_step_heap(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let info = read_shell(sh)?;
        let cv = &mut *info.cv;
        let rel = super::pg_callbacks::rel_meta_info(cv.index)?;
        let heap = sift_pg_base::pg::OpenRel::<sift_pg_base::pg::TableRel>::open(
            rel.indrelid,
            sift_pg_base::pg::LockMode::ACCESS_SHARE,
        )?;
        let res = (|| -> Result<(), SiftError> {
            let tmp = mcxt_create(info.cxt.as_ref(), c"sift_col verify tuple", false)?;
            sort_rows(cv)?;
            if cv.nscope_rows > 0 {
                let _r_rs = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner, p1: cv.rows, b0: true).try_run()?;
            }
            let mut hc = HeapCheckRs {
                cv,
                tmp,
                winblk: u32::MAX,
                win: Vec::new(),
                ahead: RowHashC::default(),
                have_ahead: false,
                eof: false,
                checked: 0,
            };
            let mut r_sc = pg_leaf!(RootVerify; i32s_0: 3, p0: heap.as_ptr(), p1: cv.index.as_ptr(), p2: info.snapshot, p3: (&raw mut hc));
            r_sc.try_call()
        })();
        drop(heap);
        res
    }
}
pub(super) fn vfy_cleanup(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let info = read_shell(sh)?;
        let cv = &mut *info.cv;
        keys_end(cv);
        if !cv.rows.is_null() {
            let mut r = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner, p1: cv.rows, b1: true);
            let _ = r.try_call();
            cv.rows = ptr::null_mut();
        }
        Ok(())
    }
}
pub(crate) fn run_col_f1_verify(
    ck: Option<PgRef<'_, VerifyCheck>>,
    index: &HostRel,
    heapallindexed: bool,
) -> Result<(), SiftError> {
    let mut cv = ColVerifyRs {
        owner: ptr::null_mut(),
        index,
        rel: ptr::null_mut(),
        schema: ptr::null(),
        nscope: 0,
        ncut: 0,
        scope_leaf: ptr::null(),
        scope_cols: ptr::null(),
        segcx: ptr::null_mut(),
        batch: ptr::null_mut(),
        parts: ptr::null_mut(),
        nparts: 0,
        keys: ptr::null_mut(),
        rows: ptr::null_mut(),
        put: ptr::null_mut(),
        get: ptr::null_mut(),
        img: ptr::null_mut(),
        nscope_rows: 0,
        ndocs: 0,
        hashes: false,
        scoped: false,
        heapallindexed,
        sorted: false,
    };
    let mut r = pg_leaf!(RootVerify; i32s_0: 0, p0: ck.map_or(ptr::null_mut(), PgRef::as_ptr), p1: index.as_ptr(), p2: (&raw mut cv), b0: heapallindexed);
    unsafe { r.try_call() }
}
fn verify_open_and_run(
    ck: Option<PgRef<'_, VerifyCheck>>,
    indexoid: u32,
    heapallindexed: bool,
) -> Result<(), SiftError> {
    unsafe {
        let index = super::pg_callbacks::col_open_inspect(indexoid)?;
        let res = (|| -> Result<(), SiftError> {
            crate::pg::pg_try_call(|| crate::bm25::bm25::sift_check_maintain(indexoid))?;
            run_col_f1_verify(ck, &index, heapallindexed)
        })();
        drop(index);
        res
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_verify(fcinfo: *mut sift_abi::HostCallInfo) -> u64 {
    unsafe {
        pg_global::result(|| {
            let r = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo, b0: true, b3: true).try_run()?;
            verify_open_and_run(None, r.u32s_0, r.b4)
        });
    }
    0
}
pub unsafe extern "C" fn sift_col_f1_check(ck: *mut c_void, indexoid: u32, heapallindexed: bool) {
    unsafe {
        pg_global::result(|| verify_open_and_run(PgRef::from_raw(ck.cast()), indexoid, heapallindexed));
    }
}

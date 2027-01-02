use crate::abi::bm::SIFT_SCOPE_MAX;
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::abi::pg_req::{RootArgument, RootOwner, RootStats, RootVerify};
use crate::bm25::SiftSegEntry;
use crate::build::pg::ops::{ColRelInfo, col_rel_info};
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::root::pg_callbacks::pg_corrupt;
use crate::root::verify::{RowHashC, vfy_row_hash_impl};
use crate::root::verify_orch::{
    SiftDirPartC, VfyHost, vfy_collect_all_keys_impl, vfy_step_part_bounds_impl, vfy_step_scope_impl,
    vfy_step_segment_impl,
};
use crate::scan::SIFT_COL_META_FLAG;
use crate::seg::segment::Segment;
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColValueC;
use crate::track::tid_to_key;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::HostRel;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtRef, PgMemCtx};
use sift_pg_base::pg_leaf;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::SIFT_COL_MAX_LANES;
use sift_pg_core::sys::root::range::SiftBound;
pub(super) enum VerifyShell {}
pub(crate) enum VerifyCheck {}
struct ColVerifyRs<'a> {
    index: &'a HostRel,
    layout: Option<ColRelInfo>,
    batch: Option<&'a mut SiftColBatchC>,
    parts: &'a [SiftDirPartC],
    owner: Option<PgRef<'a, c_void>>,
    keys: Option<PgRef<'a, c_void>>,
    rows: Option<PgRef<'a, c_void>>,
    put: Option<PgRef<'a, c_void>>,
    get: Option<PgRef<'a, c_void>>,
    img: Option<PgRef<'a, c_void>>,
    nscope_rows: u64,
    ndocs: u64,
    hashes: bool,
    scoped: bool,
    heapallindexed: bool,
    sorted: bool,
}
pub(super) struct HeapCheckRs<'a> {
    cv: &'a ColVerifyRs<'a>,
    tmp: PgMemCtx<'a>,
    winblk: u32,
    win: Vec<RowHashC>,
    ahead: RowHashC,
    have_ahead: bool,
    eof: bool,
    checked: i64,
}
impl<'a> ColVerifyRs<'a> {
    fn layout(&self) -> Result<ColRelInfo, SiftError> {
        self.layout.ok_or_else(|| SiftError::invariant("missing verification layout"))
    }
    fn take_batch(&mut self) -> Result<&'a mut SiftColBatchC, SiftError> {
        self.batch.take().ok_or_else(|| SiftError::invariant("missing verification batch"))
    }
}
struct ShellInfo<'a> {
    cv: NonNull<ColVerifyRs<'a>>,
    snap: Option<&'a sift_pg_base::abi::engine::CSiftDirSnapshot>,
    seg: Option<&'a SiftSegEntry>,
    cxt: McxtRef<'a>,
    snapshot: Option<PgRef<'a, sift_abi::HostSnap>>,
    owner: Option<PgRef<'a, c_void>>,
}
impl ShellInfo<'_> {
    fn snapshot_dir(&self) -> Result<&sift_pg_base::abi::engine::CSiftDirSnapshot, SiftError> {
        self.snap.ok_or_else(|| SiftError::invariant("missing verification directory"))
    }
}
fn read_shell<'a>(sh: PgRef<'a, VerifyShell>) -> Result<ShellInfo<'a>, SiftError> {
    unsafe {
        let r = pg_leaf!(RootVerify; i32s_0: 1, p0: sh.as_ptr()).try_run()?;
        Ok(ShellInfo {
            cv: NonNull::new(r.p1.cast()).ok_or_else(|| SiftError::invariant("missing verification state"))?,
            snap: r.p2.cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>().as_ref(),
            seg: r.p3.cast::<SiftSegEntry>().as_ref(),
            cxt: sift_pg_base::pg::context(r.p4.cast()),
            snapshot: PgRef::from_raw(r.p5.cast()),
            owner: PgRef::from_raw(r.p6),
        })
    }
}
fn keys_begin(cv: &mut ColVerifyRs<'_>) -> Result<(), SiftError> {
    unsafe {
        let r = pg_leaf!(RootOwner; i32s_0: 0, p0: cv.owner.as_ptr()).try_run()?;
        cv.keys = PgRef::from_raw(r.p1.cast());
    }
    Ok(())
}
fn keys_end(cv: &mut ColVerifyRs<'_>) -> Result<(), SiftError> {
    if cv.keys.is_some() {
        let mut r = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner.as_ptr(), p1: cv.keys.as_ptr(), b1: true);
        cv.keys = None;
        unsafe { r.try_call()? };
    }
    Ok(())
}
fn rows_begin(cv: &mut ColVerifyRs<'_>) -> Result<(), SiftError> {
    unsafe {
        let mut r = pg_leaf!(RootOwner; i32s_0: 4, p0: cv.owner.as_ptr(), u64s_0: size_of::<RowHashC>() as u64, b0: cv.heapallindexed && cv.scoped);
        r.try_call()?;
        cv.rows = PgRef::from_raw(r.p1.cast());
        cv.put = PgRef::from_raw(r.p2.cast());
        cv.get = PgRef::from_raw(r.p3.cast());
        cv.img = PgRef::from_raw(r.p4.cast());
    }
    Ok(())
}
fn sort_rows(cv: &mut ColVerifyRs<'_>) -> Result<(), SiftError> {
    if !cv.sorted {
        unsafe { pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner.as_ptr(), p1: cv.rows.as_ptr()).try_run()? };
        cv.sorted = true;
    }
    Ok(())
}
fn next_row_raw(cv: &ColVerifyRs<'_>, rh: &mut RowHashC) -> Result<bool, SiftError> {
    let mut r = pg_leaf!(RootOwner; i32s_0: 6, p0: cv.owner.as_ptr(), p1: cv.rows.as_ptr(), p2: cv.get.as_ptr(), p3: ptr::from_mut(rh), u64s_0: size_of::<RowHashC>() as u64);
    unsafe { r.try_call()? };
    Ok(r.b0)
}
fn dup_key(cv: &ColVerifyRs<'_>) -> Result<Option<i64>, SiftError> {
    unsafe {
        let _r = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner.as_ptr(), p1: cv.keys.as_ptr()).try_run()?;
        let (mut prev, mut first) = (0i64, true);
        loop {
            let mut g = pg_leaf!(RootOwner; i32s_0: 3, p0: cv.owner.as_ptr(), p1: cv.keys.as_ptr());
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
            p0: self.owner.as_ptr().cast(),
            p1: self.keys.as_ptr().cast(),
            i64s_0: key as i64,
            ..Default::default()
        };
        unsafe { r.try_call() }
    }
    fn put_row(&self, rh: &RowHashC) -> Result<(), SiftError> {
        let mut r = RootOwner {
            i32s_0: 5,
            p0: self.owner.as_ptr().cast(),
            p1: self.rows.as_ptr().cast(),
            p2: self.put.as_ptr().cast(),
            p3: self.img.as_ptr(),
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
        unsafe {
            crate::common::global_result_out(false, |out| {
                *out = pg_leaf!(RootVerify; i32s_0: 5, i64s_0: hi, i64s_1: lo, i64s_2: months).try_run()?.b0;
                Ok(())
            })
        }
    }
    fn rows_within(&self, seg: Segment<'_>, lo: &SiftBound, hi: Option<&SiftBound>) -> Result<bool, SiftError> {
        let (from, below) = crate::store::eng::rows_within(seg, lo, hi)?;
        Ok(from && below)
    }
}
pub(super) fn vfy_step_store(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let mut info = read_shell(sh)?;
        let cv = info.cv.as_mut();
        cv.owner = info.owner;
        let layout = col_rel_info(cv.index, Some(info.cxt))?;
        cv.layout = Some(layout);
        cv.batch = crate::core::batch::sift_cbatch_create(info.cxt.as_ptr(), layout.schema.as_ptr()).as_mut();
        let _r_v = pg_leaf!(RootStats; i32s_0: 2, p0: cv.index.as_ptr(), b0: true).try_run()?;
        let dir = crate::store::ops::Directory::read(cv.index)?;
        let header = dir.header();
        let flags = header.meta_u32(crate::consts::SIFT_META_OFF_FLAGS);
        let ver = header.version;
        let nchain = header.nchain;
        let chain0 = if nchain > 0 { *header.chain } else { sift_abi::pg::INVALID_BLOCK_NUMBER };
        let snap = core::mem::ManuallyDrop::new(dir).0.as_ptr().cast::<c_void>();
        let _r_set = pg_leaf!(RootVerify; i32s_0: 7, p0: sh.as_ptr(), p1: snap).try_run()?;
        let hash = layout.schema.as_ref().hash;
        let r_ld = pg_leaf!(RootStats; i32s_0: 3, p0: snap, u32s_0: hash, b1: false).try_run()?;
        if (flags & SIFT_COL_META_FLAG) == 0 || r_ld.b0 {
            return pg_corrupt(cv.index, "The metapage does not describe this column layout.");
        }
        if nchain > 0 {
            let r_dc = pg_leaf!(RootStats; i32s_0: 4, p0: cv.index.as_ptr(), u32s_0: chain0, u32s_1: ver).try_run()?;
            cv.parts = opt_slice(r_dc.p1.cast(), r_dc.i32s_2.max(0) as usize);
        }
        Ok(())
    }
}
pub(super) fn vfy_after_store(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let mut info = read_shell(sh)?;
        let cv = info.cv.as_mut();
        let snap = info.snapshot_dir()?;
        let slice: &[SiftSegEntry] = opt_slice(snap.segs_ptr().cast(), snap.nsegs.max(0) as usize);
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
        *cols = read(s);
    }
    Ok(scols)
}
pub(super) fn vfy_step_segment(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let mut info = read_shell(sh)?;
        let cv = info.cv.as_mut();
        let seg = info.seg.ok_or_else(|| SiftError::invariant("missing verification segment"))?;
        let seg_at = ptr::from_ref(seg).offset_from(info.snapshot_dir()?.segs_ptr().cast()) as i32;
        let layout = cv.layout()?;
        let leaves = layout.scope_leaf.as_ref();
        let ns = leaves.len();
        let scols = scope_columns(ns, |i| &layout.scope_cols.as_ref()[i][..layout.schema.as_ref().ncols()])?;
        let (mut ndocs, mut nscope_rows) = (cv.ndocs, cv.nscope_rows);
        let batch = cv.take_batch()?;
        let mut segcx = PgMemCtx::small(info.cxt, c"sift_col verify segment")?;
        let res = vfy_step_segment_impl(
            cv,
            cv.index,
            cv.layout()?.schema.as_ref(),
            leaves,
            &scols[..ns],
            &mut segcx,
            batch,
            seg,
            seg_at,
            cv.parts,
            cv.hashes,
            &mut ndocs,
            &mut nscope_rows,
        );
        cv.batch = Some(batch);
        cv.ndocs = ndocs;
        cv.nscope_rows = nscope_rows;
        res
    }
}
pub(super) fn vfy_step_totals(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let info = read_shell(sh)?;
        let cv = info.cv.as_ref();
        let meta_ndocs = info.snapshot_dir()?.meta_u64(32);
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
        let cv = info.cv.as_ref();
        vfy_step_part_bounds_impl(cv.parts, cv.layout()?.ncut)
    }
}
pub(super) fn vfy_step_duplicates(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let mut info = read_shell(sh)?;
        let cv = info.cv.as_mut();
        if dup_key(cv)?.is_none() {
            return Ok(());
        }
        keys_end(cv)?;
        keys_begin(cv)?;
        crate::table::f2::pg::lock_page(
            cv.index.as_ptr(),
            crate::abi::consts::SIFT_MAINT_LOCK_BLKNO,
            crate::abi::consts::SHARE_LOCK,
        )?;
        let res = (|| -> Result<(), SiftError> {
            let view = crate::store::ops::Directory::read(cv.index)?;
            let batch = cv.take_batch()?;
            let mut segcx = PgMemCtx::small(info.cxt, c"sift_col verify segment")?;
            let col_res = vfy_collect_all_keys_impl(
                cv,
                cv.index,
                cv.layout()?.schema.as_ref(),
                &mut segcx,
                batch,
                view.columns(),
            );
            cv.batch = Some(batch);
            drop(view);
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
        let mut info = read_shell(sh)?;
        let cv = info.cv.as_mut();
        let layout = cv.layout()?;
        let leaves = layout.scope_leaf.as_ref();
        let ns = leaves.len();
        let scols = scope_columns(ns, |i| &layout.scope_cols.as_ref()[i][..layout.schema.as_ref().ncols()])?;
        sort_rows(cv)?;
        vfy_step_scope_impl(cv, leaves, &scols[..ns])
    }
}
pub(super) fn vfy_step_extra(
    ck: Option<PgRef<'_, VerifyCheck>>,
    sh: PgRef<'_, VerifyShell>,
) -> Result<bool, SiftError> {
    let ck_p = ck.map_or(ptr::null_mut(), PgRef::as_ptr);
    unsafe {
        let info = read_shell(sh)?;
        let cv = info.cv.as_ref();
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
    hc.win.clear();
    hc.winblk = blk;
    let cv = hc.cv;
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
pub(super) fn vfy_heap_cb(
    hc: &mut HeapCheckRs<'_>,
    tid: &CItemPointerData,
    values: Option<PgRef<'_, c_void>>,
    isnull: Option<PgRef<'_, c_void>>,
) -> Result<(), SiftError> {
    unsafe {
        let cv = hc.cv;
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
        let _r_mr = pg_leaf!(RootVerify; i32s_0: 6, p0: cv.index.as_ptr(), p1: cv.layout()?.cr.as_ptr(), p2: ptr::from_ref(tid).cast_mut(), p3: values_p, p4: isnull_p, p5: &raw mut row, p6: hc.tmp.mcxt().as_ptr()).try_run()?;
        let heap_rh = vfy_row_hash_impl(cv.layout()?.schema.as_ref(), &row, key, None);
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
        hc.tmp.reset()
    }
}
pub(super) fn vfy_step_heap(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let mut info = read_shell(sh)?;
        let cv = info.cv.as_mut();
        let rel = super::pg_callbacks::rel_meta_info(cv.index)?;
        let heap = sift_pg_base::pg::OpenRel::<sift_pg_base::pg::TableRel>::open(
            rel.indrelid,
            sift_pg_base::pg::LockMode::ACCESS_SHARE,
        )?;
        let res = (|| -> Result<(), SiftError> {
            let tmp = PgMemCtx::small(info.cxt, c"sift_col verify tuple")?;
            sort_rows(cv)?;
            if cv.nscope_rows > 0 {
                let _r_rs =
                    pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner.as_ptr(), p1: cv.rows.as_ptr(), b0: true).try_run()?;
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
            let mut r_sc = pg_leaf!(RootVerify; i32s_0: 3, p0: heap.as_ptr(), p1: cv.index.as_ptr(), p2: info.snapshot.as_ptr(), p3: (&raw mut hc));
            r_sc.try_call()
        })();
        drop(heap);
        res
    }
}
pub(super) fn vfy_cleanup(sh: PgRef<'_, VerifyShell>) -> Result<(), SiftError> {
    unsafe {
        let mut info = read_shell(sh)?;
        let cv = info.cv.as_mut();
        let k_res = keys_end(cv);
        let r_res = if cv.rows.is_some() {
            let mut r = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner.as_ptr(), p1: cv.rows.as_ptr(), b1: true);
            cv.rows = None;
            r.try_call()
        } else {
            Ok(())
        };
        k_res.and(r_res)
    }
}
pub(crate) fn run_col_f1_verify(
    ck: Option<PgRef<'_, VerifyCheck>>,
    index: &HostRel,
    heapallindexed: bool,
) -> Result<(), SiftError> {
    let mut cv = ColVerifyRs {
        owner: None,
        index,
        layout: None,
        batch: None,
        parts: &[],
        keys: None,
        rows: None,
        put: None,
        get: None,
        img: None,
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
pub extern "C" fn sift_col_f1_verify(fcinfo: &sift_abi::HostCallInfo) -> u64 {
    unsafe {
        crate::common::global_result(|| {
            let r = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.as_ptr(), b0: true, b3: true).try_run()?;
            verify_open_and_run(None, r.u32s_0, r.b4)
        });
    }
    0
}
pub extern "C" fn sift_col_f1_check(ck: Option<PgRef<'_, c_void>>, indexoid: u32, heapallindexed: bool) {
    unsafe {
        crate::common::global_result(|| {
            verify_open_and_run(ck.and_then(|p| PgRef::from_raw(p.as_ptr().cast())), indexoid, heapallindexed)
        });
    }
}

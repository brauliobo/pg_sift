use core::cell::RefCell;
use core::ffi::{c_int, c_void};
pub use sift_abi::ffi::CSiftExtent as CExtent;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_am::ddl_vac_engine::{
    CurColSpec, F2SnapKey, F2VacDeadBatch, PartColId, SIFT_DV_MASK_WORDS, VacPartInput,
    analyze_block_granule_range, build_col_map_plan, coalesce_tid_block_runs, ddl_is_time_oid,
    filter_vblock_granule_rows, plan_compact_chunks, scan_next_selected, slice_blob_extents,
    snap_key_matches,
};
use std::collections::HashMap;
/// C-ABI mirror of `SiftPartColIdentity` (`src/col/f2/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPartColId {
    pub attnum: i16,
    pub phys_kind: u8,
    pub phys_hint: u8,
    pub phys_scale: u8,
    pub flags: u8,
    pub path_hash16: u16,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCurColSpec {
    pub attnum: i16,
    pub kind: u8,
    pub hint: u8,
    pub scale: u8,
    pub is_path: bool,
    pub path_flags: u8,
    pub _pad: u8,
    pub path_hash16: u16,
    pub _pad2: u16,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColMapEntry {
    pub phys_col: i16,
    pub phys_kind: u8,
    pub old_scale: u8,
    pub mode: c_int,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVacPartInput {
    pub part_gen: u64,
    pub nbytes: u64,
    pub part_mem: u64,
    pub min_xid: u64,
    pub key_lo: [u8; 40],
    pub key_hi: [u8; 40],
}
impl From<&CPartColId> for PartColId {
    fn from(p: &CPartColId) -> Self {
        Self {
            attnum: p.attnum,
            phys_kind: p.phys_kind,
            phys_hint: p.phys_hint,
            phys_scale: p.phys_scale,
            flags: p.flags,
            path_hash16: p.path_hash16,
        }
    }
}
impl From<&CCurColSpec> for CurColSpec {
    fn from(c: &CCurColSpec) -> Self {
        Self {
            attnum: c.attnum,
            kind: c.kind,
            hint: c.hint,
            scale: c.scale,
            is_path: c.is_path,
            path_flags: c.path_flags,
            path_hash16: c.path_hash16,
        }
    }
}
impl From<&CVacPartInput> for VacPartInput {
    fn from(p: &CVacPartInput) -> Self {
        Self {
            part_gen: p.part_gen,
            nbytes: p.nbytes,
            part_mem: p.part_mem,
            min_xid: p.min_xid,
            key_lo: p.key_lo,
            key_hi: p.key_hi,
        }
    }
}
sift_pg_base::pg_backend_local! {
    static F2_SNAP_KEYS: RefCell<HashMap<usize, F2SnapKey>> = RefCell::new(HashMap::new());
}
pub unsafe fn sift_rs_f2_ddl_col_map_plan(
    ids: &[CPartColId],
    nids: c_int,
    cur: &[CCurColSpec],

    entries_out: &mut [CColMapEntry],
    leaf_of_phys_out: *mut i16,
    has_missing_out: *mut bool,
) {
    unsafe {
        let (ids_s, cur_s, ent_out, lop_out) = (
            ids,
            cur,
            entries_out,
            opt_slice_mut(leaf_of_phys_out, nids.max(0) as usize),
        );
        let pids: Vec<PartColId> = ids_s.iter().map(PartColId::from).collect();
        let cspecs: Vec<CurColSpec> = cur_s.iter().map(CurColSpec::from).collect();
        let (entries, lop, has_missing) = build_col_map_plan(&pids, &cspecs);
        for (d, s) in ent_out.iter_mut().zip(&entries) {
            *d = CColMapEntry {
                phys_col: s.phys_col,
                phys_kind: s.phys_kind,
                old_scale: s.old_scale,
                mode: s.mode,
            };
        }
        lop_out.copy_from_slice(&lop);
        sift_pg_base::guard::write_opt(has_missing_out, has_missing);
    }
}
pub fn sift_rs_f2_ddl_is_time(typid: u32) -> bool {
    ddl_is_time_oid(typid)
}
pub fn sift_rs_f2_vac_batch_new() -> *mut c_void {
    Box::into_raw(Box::new(F2VacDeadBatch::default())).cast::<c_void>()
}
pub unsafe fn sift_rs_f2_vac_batch_free(b: *mut c_void) {
    if !b.is_null() {
        let _ = unsafe { Box::from_raw(b.cast::<F2VacDeadBatch>()) };
    }
}
pub unsafe fn sift_rs_f2_vac_batch_push(b: *mut c_void, tids: &[u64], max_tids: u32) -> u32 {
    if b.is_null() {
        return 0;
    }
    let (batch, slice) = unsafe { (&mut *b.cast::<F2VacDeadBatch>(), tids) };
    batch.push_slice(slice, max_tids as usize) as u32
}
pub unsafe fn sift_rs_f2_vac_batch_stats(
    b: *const c_void,
    ntids_out: *mut u32,
    total_out: *mut u64,
    batches_out: *mut c_int,
) {
    unsafe {
        if b.is_null() {
            return;
        }
        let batch = &*b.cast::<F2VacDeadBatch>();
        if !ntids_out.is_null() {
            *ntids_out = batch.tids.len() as u32;
        }
        sift_pg_base::guard::write_opt(total_out, batch.total_dead);
        sift_pg_base::guard::write_opt(batches_out, batch.batches);
    }
}
pub unsafe extern "C" fn sift_rs_f2_vac_batch_drain(
    b: *mut c_void,
    max_per_block: c_int,
    emit_blk: Option<unsafe extern "C" fn(*mut c_void, u32, *const u16, c_int)>,
    ctx: *mut c_void,
) {
    unsafe {
        if b.is_null() {
            return;
        }
        let batch = &mut *b.cast::<F2VacDeadBatch>();
        let runs = batch.drain_block_runs(max_per_block.max(1) as usize);
        if let Some(cb) = emit_blk {
            for (blk, offs) in runs {
                cb(ctx, blk, offs.as_ptr(), offs.len() as i32);
            }
        }
    }
}
pub unsafe fn sift_rs_f2_vac_plan_chunks(
    parts: &[CVacPartInput],

    wanted: &[u64],

    out_budget: u64,
    mem_budget: u64,
    run_grp: Option<unsafe fn(*mut c_void, *const u64, c_int, u64) -> bool>,
    ctx: *mut c_void,
) {
    unsafe {
        let (ps, ws) = (parts, wanted);
        let inputs: Vec<VacPartInput> = ps.iter().map(VacPartInput::from).collect();
        let groups = plan_compact_chunks(&inputs, ws, out_budget, mem_budget);
        if let Some(cb) = run_grp {
            for g in groups {
                if !cb(ctx, g.gens.as_ptr(), g.gens.len() as i32, g.out_bytes) {
                    break;
                }
            }
        }
    }
}
#[derive(Debug)]
pub struct SiftRsF2SnapKeyCheckArgs {
    pub fetch_ptr: *const c_void,
    pub has_vis: bool,
    pub snap_type: c_int,
    pub snap_any: c_int,
    pub snap_mvcc: c_int,
    pub xmin: u32,
    pub xmax: u32,
    pub curcid: u32,
    pub xcnt: u32,
    pub subxcnt: i32,
    pub nsub: c_int,
    pub suboverflowed: bool,
    pub own_xid: bool,
    pub serializable: bool,
    pub subid: u32,
    pub xip: *const u32,
    pub subxip: *const u32,
}
pub unsafe fn sift_rs_f2_snap_key_check(
    SiftRsF2SnapKeyCheckArgs {
        fetch_ptr,
        has_vis,
        snap_type,
        snap_any,
        snap_mvcc,
        xmin,
        xmax,
        curcid,
        xcnt,
        subxcnt,
        nsub,
        suboverflowed,
        own_xid,
        serializable,
        subid,
        xip,
        subxip,
    }: SiftRsF2SnapKeyCheckArgs,
) -> bool {
    let mvcc = snap_type == snap_mvcc;
    let mut xids = Vec::new();
    if mvcc {
        let (xs, sxs) = unsafe {
            (
                opt_slice(xip, xcnt as usize),
                opt_slice(subxip, nsub.max(0) as usize),
            )
        };
        xids.reserve(xs.len() + sxs.len());
        xids.extend_from_slice(xs);
        xids.extend_from_slice(sxs);
    }
    let cur = F2SnapKey {
        snap_type,
        xmin: if mvcc { xmin } else { 0 },
        xmax: if mvcc { xmax } else { 0 },
        curcid: if mvcc { curcid } else { 0 },
        xcnt: if mvcc { xcnt } else { 0 },
        subxcnt: if mvcc { subxcnt } else { 0 },
        suboverflowed: mvcc && suboverflowed,
        own_xid: mvcc && own_xid,
        serializable: mvcc && serializable,
        subid: if mvcc { subid } else { 0 },
        xids,
    };
    F2_SNAP_KEYS.with(|m| {
        let mut map = m.borrow_mut();
        let key = fetch_ptr as usize;
        if has_vis && snap_key_matches(map.get(&key), &cur, snap_any, snap_mvcc) {
            return true;
        }
        map.insert(key, cur);
        false
    })
}
pub fn sift_rs_f2_snap_key_drop(fetch_ptr: *const c_void) {
    if !fetch_ptr.is_null() {
        F2_SNAP_KEYS.with(|m| {
            m.borrow_mut().remove(&(fetch_ptr as usize));
        });
    }
}
pub unsafe fn sift_rs_f2_scan_next_sel(
    sel: *const u64,
    nrows: c_int,
    cur_r: c_int,
    step: c_int,
) -> c_int {
    if sel.is_null() {
        return -1;
    }
    let mut arr = [0u64; SIFT_DV_MASK_WORDS];
    arr.copy_from_slice(unsafe { opt_slice(sel, SIFT_DV_MASK_WORDS) });
    scan_next_selected(&arr, nrows, cur_r, step)
}
pub fn sift_rs_f2_analyze_blk_range(
    total: u64,
    blk: u32,
    nblocks: u32,
    lo_out: &mut u64,
    hi_out: &mut u64,
) -> bool {
    let (lo, hi) = analyze_block_granule_range(total, blk, nblocks);
    *lo_out = lo;
    *hi_out = hi;
    lo < hi
}
#[derive(Debug)]
pub struct SiftRsF2PageFilterRowsArgs {
    pub tids: *const u64,
    pub nrows: u16,
    pub tids_sorted: bool,
    pub vb: u32,
    pub offs: *const u16,
    pub no: c_int,
    pub rows_out: *mut u16,
    pub offs_out: *mut u16,
}
pub unsafe fn sift_rs_f2_page_filter_rows(
    SiftRsF2PageFilterRowsArgs {
        tids,
        nrows,
        tids_sorted,
        vb,
        offs,
        no,
        rows_out,
        offs_out,
    }: SiftRsF2PageFilterRowsArgs,
) -> c_int {
    let (ts, want, r_out, o_out) = unsafe {
        (
            opt_slice(tids, usize::from(nrows)),
            if offs.is_null() {
                None
            } else {
                Some(opt_slice(offs, no.max(0) as usize))
            },
            opt_slice_mut(rows_out, usize::from(nrows)),
            opt_slice_mut(offs_out, usize::from(nrows)),
        )
    };
    let hits = filter_vblock_granule_rows(ts, tids_sorted, vb, want);
    for (i, &(r, o)) in hits.iter().enumerate() {
        r_out[i] = r;
        o_out[i] = o;
    }
    hits.len() as i32
}
pub fn sift_rs_f2_blob_slice_extents(
    ext: &[CExtent],
    ei: &mut c_int,
    off: &mut u32,
    need: u64,
    cut_out: &mut [CExtent],
) -> c_int {
    let (es, ei_r, off_r, out) = (ext, &mut *ei, &mut *off, cut_out);
    let pairs: Vec<(u32, u32)> = es.iter().map(|e| (e.start, e.nblocks)).collect();
    let mut ei_u = (*ei_r).max(0) as usize;
    let sliced = slice_blob_extents(&pairs, &mut ei_u, off_r, need);
    *ei_r = ei_u as i32;
    let n = sliced.len().min(out.len());
    for (d, &(start, nblocks)) in out.iter_mut().zip(&sliced[..n]) {
        *d = CExtent { start, nblocks };
    }
    n as i32
}
pub fn sift_rs_f2_dml_coalesce_tids(
    tids: &[u64],
    n: c_int,
    lo_out: &mut [u64],
    hi_out: &mut [u64],
) -> c_int {
    let _nu = n.max(0) as usize;
    let (ts, lo, hi) = (tids, lo_out, hi_out);
    let runs = coalesce_tid_block_runs(ts);
    for (i, &(l, h)) in runs.iter().enumerate() {
        lo[i] = l;
        hi[i] = h;
    }
    runs.len() as i32
}

//! C-ABI FFI cutover for `src/col/f2/sink/ext_table.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_f2_agg::scan::{
    SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE, SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_UNKNOWN, elem_kind_val,
    elem_unheld, pull_array_unheld, push_unique_leaf,
};
use sift_vec::{VEC_ALIGN, VEC_PAD, VEC_WORDS};

use crate::agg_core::exec::f2_bridge_stream::sift_f2_pull_nan_reset;
use crate::agg_core::exec::f2_bridge_stream::sift_f2_pull_put_nan;
use crate::agg_core::exec::f2_proj::{CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT};
use crate::agg_core::exec::{CSiftStrView, CSiftVec, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use crate::f2_source::err_failed;
use crate::f2_source::pg_leaf::{
    CF2Batch, CSiftStoreScanOpts, sift_f2as_pg_err_raise, sift_f2as_pg_path_key_leaves,
    sift_f2as_pg_store_open, sift_f2as_pg_store_scan_close, sift_f2as_pg_store_scan_next,
    sift_f2as_pg_store_scan_open, sift_r3_pg_mcxt_switch,
};
use crate::f2_source::sink_ext_child::sift_f2_pull_child_ints;
use crate::f2_source::sink_ext_core::{pull_no_layout_impl, pull_reset_granule_impl};
use crate::f2_source::sink_ext_slice::{
    CPullGroup, CSiftArrayLayout, CSiftF2PullHost, OFF_BOOLS, OFF_GCX, OFF_GRP, OFF_HOST,
    OFF_INDEX, OFF_KEY_LEAF, OFF_KINDS, OFF_LIVE, OFF_N, OFF_OFF, OFF_POISON, OFF_SNAP, OFF_TBL,
    OFF_TIDS, OFF_VALID, OFF_VEC, SIFT_F2_PULL_MAX_CHILD, STAT_GRANULES_READ, pull_field,
    pull_field_mut, pull_put_cell_impl, pull_spec, pull_stat_add, sift_f2_pull_jtype_view,
};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::sink_ext_image::CSiftStrCell;
use crate::f2e_f2agg_ffi::sink_ext_image::sift_f2_pull_image_elems;
use sift_abi::SiftErrBuf;

#[repr(C)]
struct CPullTable {
    o: CSiftStoreScanOpts,
    scan: *mut c_void,
    run: *mut c_void,
    at: c_int,
    _pad0: u32,
    part: *mut c_void,
    b: CF2Batch,
}

#[inline]
unsafe fn sift_array_layout_from_lengths(
    lens: *const i64,
    isnull: *const bool,
    n: u32,
    out: *mut CSiftArrayLayout,
) {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_array_layout_from_lengths(
            lens,
            isnull,
            n,
            out.cast(),
        )
    };
}

/* ---- ext_table.c ---- */

#[inline]
unsafe fn view_cell(cv: &CColView, at: usize) -> CSiftCell {
    match cv.kind {
        SIFT_CELL_INT => {
            // SAFETY: `at` indexes `cv.i`.
            let iv = unsafe { *cv.i.add(at) };
            CSiftCell {
                isnull: false,
                tag: 0,
                i: iv,
                f: iv as f64,
                s: ptr::null(),
                slen: 0,
                xp: ptr::null(),
                xplen: 0,
            }
        }
        SIFT_CELL_F8 => CSiftCell {
            isnull: false,
            tag: 0,
            i: 0,
            // SAFETY: `at` indexes `cv.f`.
            f: unsafe { *cv.f.add(at) },
            s: ptr::null(),
            slen: 0,
            xp: ptr::null(),
            xplen: 0,
        },
        _ => CSiftCell {
            isnull: false,
            tag: 0,
            i: 0,
            f: 0.0,
            // SAFETY: `at` indexes `cv.s` and `cv.slen`.
            s: unsafe { *cv.s.add(at) },
            // SAFETY: `at` indexes `cv.slen`.
            slen: unsafe { *cv.slen.add(at) },
            xp: ptr::null(),
            xplen: 0,
        },
    }
}

/// Internal Rust helper replacing `table_fill_slice` (`ext_table.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn pull_table_fill_slice_impl(
    p: *mut c_void,
    off: u16,
    cnt: u16,
    err: *mut SiftErrBuf,
) {
    // SAFETY: reads `p->spec`, `p->vec`, `p->valid`, `p->bools`, and current table batch views.
    let spec = unsafe { pull_spec(p) };
    let vec_arr = unsafe { pull_field::<*mut CSiftVec>(p, OFF_VEC) };
    let valid_arr = unsafe { pull_field::<*mut *mut u64>(p, OFF_VALID) };
    let bools_arr = unsafe { pull_field::<*mut *mut i64>(p, OFF_BOOLS) };
    let tbl = unsafe { &*pull_field::<*const CPullTable>(p, OFF_TBL) };
    let views = tbl.b.views.cast::<CColView>();

    for i in 0..spec.ncols.max(0) {
        let idx = i as usize;
        let col_spec = unsafe { *spec.col.add(idx) };
        let cv = unsafe { &*views.add(col_spec.leaf as usize) };
        let v = unsafe { &mut *vec_arr.add(idx) };
        let p_valid = unsafe { *valid_arr.add(idx) };
        let is_bools = unsafe { !(*bools_arr.add(idx)).is_null() };

        unsafe {
            ptr::write_bytes(p_valid, 0, VEC_WORDS);
            sift_f2_pull_nan_reset(p, i);
        }
        let mut nulls = false;
        for j in 0..u32::from(cnt) {
            let ju = j as usize;
            let row_at = usize::from(off) + ju;
            let isnull = unsafe { *cv.isnull.add(row_at) };
            let tag = if cv.tag.is_null() {
                0
            } else {
                unsafe { *cv.tag.add(row_at) }
            };
            if col_spec.jtype {
                let mut ok_tag = false;
                let sv =
                    unsafe { sift_f2_pull_jtype_view(tag, isnull, col_spec.jbase, &mut ok_tag) };
                unsafe { *v.data.cast::<CSiftStrView>().add(ju) = sv };
                if ok_tag {
                    unsafe { *p_valid.add(ju >> 6) |= 1u64 << (ju & 63) };
                } else {
                    nulls = true;
                }
                continue;
            }
            if !isnull {
                unsafe { *p_valid.add(ju >> 6) |= 1u64 << (ju & 63) };
            } else {
                nulls = true;
            }
            unsafe { sift_f2_pull_put_nan(p, i, j, isnull, tag) };
            if !isnull {
                let cell = unsafe { view_cell(cv, row_at) };
                unsafe { pull_put_cell_impl(p, v.r#type, v.data, j, &cell, is_bools, err) };
                if err_failed(err) {
                    return;
                }
            }
        }
        v.valid = if nulls { p_valid } else { ptr::null_mut() };
        v.all_valid = !nulls;
        v.len = cnt;
        v.dense = true;
        v.sel = ptr::null_mut();
    }
}

/// Direct helper for `table_payload` (`ext_table.c`).
///
/// # Safety
/// `p` and `len` must be valid pointers.
pub(crate) unsafe fn pull_table_payload_impl(
    p: *mut c_void,
    i: c_int,
    at: u32,
    len: *mut u32,
) -> *const c_char {
    let spec = unsafe { pull_spec(p) };
    let leaf = unsafe { (*spec.col.add(i as usize)).leaf };
    let tbl = unsafe { &*pull_field::<*const CPullTable>(p, OFF_TBL) };
    let views = tbl.b.views.cast::<CColView>();
    let cv = unsafe { &*views.add(leaf as usize) };
    if cv.xpay.is_null() {
        return ptr::null();
    }
    let xp = unsafe { *cv.xpay.add(at as usize) };
    if xp.is_null() {
        return ptr::null();
    }
    unsafe { *len = *cv.xplen.add(at as usize) };
    xp
}

unsafe fn table_granule(
    p: *mut c_void,
    views: *const CColView,
    tid: *const u64,
    live: *const u64,
    bn: u32,
    err: *mut SiftErrBuf,
) {
    // SAFETY: resets granule context and switches into `p->gcx`.
    unsafe { pull_reset_granule_impl(p, err) };
    if err_failed(err) {
        return;
    }
    // SAFETY: reads `p->gcx` and switches into it.
    let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
    // SAFETY: switches context.
    let old = unsafe { sift_r3_pg_mcxt_switch(gcx) };

    let words = (bn as usize).div_ceil(64) + 1;
    // SAFETY: populates `p->n`, `p->off`, `p->tids`, `p->live`, `p->poison`.
    let p_live =
        unsafe { host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, true) }.cast::<u64>();
    // SAFETY: allocates zeroed `p->poison`.
    let p_poison =
        unsafe { host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, true) }.cast::<u64>();
    if !p_live.is_null() && !live.is_null() && bn > 0 {
        // SAFETY: copies `(bn + 63) / 64` words of `live`.
        unsafe { ptr::copy_nonoverlapping(live, p_live, (bn as usize).div_ceil(64)) };
    }
    // SAFETY: writes `p->n`, `p->off`, `p->tids`, `p->live`, `p->poison`.
    unsafe {
        *pull_field_mut::<u32>(p, OFF_N) = bn;
        *pull_field_mut::<u32>(p, OFF_OFF) = 0;
        *pull_field_mut::<*const u64>(p, OFF_TIDS) = tid;
        *pull_field_mut::<*mut u64>(p, OFF_LIVE) = p_live;
        *pull_field_mut::<*mut u64>(p, OFF_POISON) = p_poison;
    }

    // SAFETY: reads `p->spec`, `p->grp`, `p->key_leaf`.
    let spec = unsafe { pull_spec(p) };
    // SAFETY: reads `p->grp`.
    let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
    for g in 0..spec.ngroups.max(0) {
        let gu = g as usize;
        // SAFETY: `gu < spec.ngroups`.
        let sg = unsafe { &*spec.group.add(gu) };
        if sg.image != 0 {
            // SAFETY: `sg.leaf` indexes `views`.
            let cv = unsafe { &*views.add(sg.leaf as usize) };
            // SAFETY: allocates temporary `img` and `tag` arrays in `gcx`.
            let img = unsafe {
                host_alloc_in(
                    ptr::null_mut(),
                    (bn as usize).max(1) * size_of::<CSiftStrCell>(),
                    8,
                    false,
                )
            }
            .cast::<CSiftStrCell>();
            // SAFETY: allocates temporary `tag` array.
            let tag = unsafe { host_alloc_in(ptr::null_mut(), (bn as usize).max(1), 1, false) }
                .cast::<u8>();
            if !img.is_null() && !tag.is_null() {
                for r in 0..bn as usize {
                    // SAFETY: `r < bn`.
                    let isnull = unsafe { *cv.isnull.add(r) };
                    // SAFETY: writes `CSiftStrCell` and `tag`.
                    unsafe {
                        *img.add(r) = CSiftStrCell {
                            p: if isnull { ptr::null() } else { *cv.s.add(r) },
                            len: if isnull { 0 } else { *cv.slen.add(r) },
                            isnull,
                        };
                        *tag.add(r) = if cv.tag.is_null() { 0 } else { *cv.tag.add(r) };
                    }
                }
                // SAFETY: decodes image group elements via `f2e_f2agg_ffi::sink_ext_image`.
                unsafe { sift_f2_pull_image_elems(p, g, img, tag) };
            }
            continue;
        }
        // `table_layout(p, g)`
        // SAFETY: `gu < spec.ngroups`.
        let gr = unsafe { &mut *grp_arr.add(gu) };
        if sg.leaf < 0 {
            // SAFETY: marks group without layout.
            unsafe { pull_no_layout_impl(p, g) };
            continue;
        }
        // SAFETY: `sg.leaf` indexes `views`.
        let lcv = unsafe { &*views.add(sg.leaf as usize) };
        // SAFETY: allocates `doc_valid` bitmap.
        gr.doc_valid = unsafe { host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, true) }
            .cast::<u64>();
        gr.has_layout = true;
        for r in 0..bn as usize {
            if !lcv.tag.is_null() {
                // SAFETY: `r < bn`.
                let tg = unsafe { *lcv.tag.add(r) };
                if pull_array_unheld(
                    tg,
                    sg.absent_empty,
                    SIFT_COLTAG_UNKNOWN,
                    SIFT_COLTAG_NONE,
                    SIFT_COLTAG_ROOTKEY,
                ) {
                    // SAFETY: sets poison bit `r`.
                    unsafe { *p_poison.add(r >> 6) |= 1u64 << (r & 63) };
                }
            }
            // SAFETY: `r < bn`.
            if unsafe { !*lcv.isnull.add(r) } {
                // SAFETY: sets `doc_valid` bit `r`.
                unsafe { *gr.doc_valid.add(r >> 6) |= 1u64 << (r & 63) };
            }
        }
        // SAFETY: computes prefix-sum array layout from lengths.
        unsafe { sift_array_layout_from_lengths(lcv.i, lcv.isnull, bn, &mut gr.lay) };
        gr.n_elems = gr.lay.n_elems;

        // `table_child(p, g, c)` for each child column
        for c in 0..sg.nchild.max(0) {
            let cu = c as usize;
            let pc = sg.child[cu];
            // SAFETY: `pc.leaf` indexes `views`.
            let ccv = unsafe { &*views.add(pc.leaf as usize) };
            let ne = gr.n_elems as usize;
            let vt = if pc.kind {
                SVEC_I64
            } else if pc.vec_type == SVEC_DICT32 {
                SVEC_STRVIEW
            } else {
                pc.vec_type
            };
            gr.child_type[cu] = vt;
            gr.child_dict[cu] = ptr::null_mut();
            let ewords = ne.div_ceil(64) + 1;
            // SAFETY: allocates element validity bitmap.
            gr.child_valid[cu] =
                unsafe { host_alloc_in(ptr::null_mut(), ewords * size_of::<u64>(), 8, true) }
                    .cast::<u64>();
            // SAFETY: reads cell width for `vt`.
            let es = crate::f2_source::sink_ext_slice::vec_cell_size(vt);
            // SAFETY: allocates aligned element data buffer.
            gr.child_data[cu] = unsafe {
                host_alloc_in(ptr::null_mut(), (ne * es).max(1) + VEC_PAD, VEC_ALIGN, true)
            };
            for r in 0..bn as usize {
                // SAFETY: `r + 1 <= bn` within `gr.lay.offsets`.
                let lo = unsafe { *gr.lay.offsets.add(r) } as usize;
                // SAFETY: `r + 1 <= bn`.
                let hi = unsafe { *gr.lay.offsets.add(r + 1) } as usize;
                for e in lo..hi {
                    // SAFETY: `e < ne` within `ccv.isnull`.
                    let isnull = unsafe { *ccv.isnull.add(e) };
                    let tg = if ccv.tag.is_null() {
                        0
                    } else {
                        // SAFETY: `e < ne`.
                        unsafe { *ccv.tag.add(e) }
                    };
                    if pc.kind {
                        // SAFETY: writes element kind i64.
                        unsafe {
                            *gr.child_data[cu].cast::<i64>().add(e) =
                                elem_kind_val(isnull, tg, SIFT_COLTAG_JNULL);
                        }
                    } else if !isnull {
                        // SAFETY: extracts cell from `ccv`.
                        let cell = unsafe { view_cell(ccv, e) };
                        // SAFETY: writes typed element cell.
                        unsafe {
                            pull_put_cell_impl(
                                p,
                                vt,
                                gr.child_data[cu],
                                e as u32,
                                &cell,
                                false,
                                err,
                            );
                        }
                        if err_failed(err) {
                            break;
                        }
                    }
                    if !pc.kind && elem_unheld(isnull, tg, SIFT_COLTAG_JNULL) {
                        // SAFETY: poisons parent row `r`.
                        unsafe { *p_poison.add(r >> 6) |= 1u64 << (r & 63) };
                    }
                    if pc.kind || !isnull {
                        // SAFETY: sets element validity bit `e`.
                        unsafe { *gr.child_valid[cu].add(e >> 6) |= 1u64 << (e & 63) };
                    }
                }
                if err_failed(err) {
                    break;
                }
            }
            if err_failed(err) {
                break;
            }
            // SAFETY: applies optional int-cast conversion & null-raises poisoning.
            unsafe { sift_f2_pull_child_ints(p, g, c) };
        }
        if err_failed(err) {
            break;
        }
    }

    if !err_failed(err) && spec.ngroups > 0 {
        // `poison_key_rows(p)`
        // SAFETY: reads `p->key_leaf`.
        let key_leaf = unsafe { pull_field::<*const bool>(p, OFF_KEY_LEAF) };
        for i in 0..spec.ncols.max(0) as usize {
            // SAFETY: `i < spec.ncols`.
            let leaf = unsafe { (*spec.col.add(i)).leaf } as usize;
            // SAFETY: `leaf` indexes `key_leaf` and `views`.
            if unsafe { !*key_leaf.add(leaf) } {
                continue;
            }
            // SAFETY: `leaf` indexes `views`.
            let cv = unsafe { &*views.add(leaf) };
            if cv.tag.is_null() {
                continue;
            }
            for r in 0..bn as usize {
                // SAFETY: `r < bn`.
                let tg = unsafe { *cv.tag.add(r) };
                if tg != 0 && tg != SIFT_COLTAG_JNULL {
                    // SAFETY: poisons row `r`.
                    unsafe { *p_poison.add(r >> 6) |= 1u64 << (r & 63) };
                }
            }
        }
    }
    // SAFETY: increments `stats.granules_read` and restores context.
    unsafe {
        pull_stat_add(p, STAT_GRANULES_READ, 1);
        sift_r3_pg_mcxt_switch(old);
    }
}

/// Internal Rust helper replacing `table_advance` (`ext_table.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn pull_table_advance_impl(p: *mut c_void, err: *mut SiftErrBuf) -> bool {
    let tbl = unsafe { &mut *pull_field::<*mut CPullTable>(p, OFF_TBL) };
    let got = unsafe {
        sift_f2as_pg_store_scan_next(
            tbl.scan,
            &mut tbl.part,
            &mut tbl.run,
            &mut tbl.at,
            ptr::from_mut(&mut tbl.b).cast(),
            err,
        )
    };
    if err_failed(err) || !got {
        return false;
    }
    let views = tbl.b.views.cast::<CColView>();
    let tid = tbl.b.tid;
    let live = tbl.b.live;
    let bn = tbl.b.n.max(0) as u32;
    unsafe { table_granule(p, views, tid, live, bn, err) };
    !err_failed(err)
}

/// Internal Rust helper replacing `table_end` (`ext_table.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn pull_table_end_impl(p: *mut c_void, err: *mut SiftErrBuf) {
    let tbl = unsafe { &*pull_field::<*const CPullTable>(p, OFF_TBL) };
    if !tbl.scan.is_null() {
        unsafe { sift_f2as_pg_store_scan_close(tbl.scan, err) };
    }
}

static TABLE_HOST: CSiftF2PullHost = CSiftF2PullHost {
    advance: None,
    fill_slice: None,
    payload: None,
    end: None,
    visible: true,
};

/// Internal Rust helper replacing `sift_f2_pull_table_begin` (`ext_table.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn pull_table_begin_impl(p: *mut c_void, err: *mut SiftErrBuf) {
    let spec = unsafe { pull_spec(p) };
    if spec.nmasks != 0 {
        unsafe {
            sift_f2as_pg_err_raise(
                2,
                ptr::null_mut(),
                0,
                c"the pull of a sift_table reads no mask".as_ptr(),
                c"".as_ptr(),
                err,
            );
        }
        return;
    }
    let max_leaves = ((spec.ncols.max(0) as usize)
        + (spec.ngroups.max(0) as usize) * (1 + SIFT_F2_PULL_MAX_CHILD))
        .max(1);
    let mut leaves = vec![0i32; max_leaves];
    let mut nleaves = 0usize;
    for i in 0..spec.ncols.max(0) as usize {
        let leaf = unsafe { (*spec.col.add(i)).leaf };
        push_unique_leaf(&mut leaves, &mut nleaves, leaf);
    }
    for g in 0..spec.ngroups.max(0) as usize {
        let sg = unsafe { &*spec.group.add(g) };
        if sg.leaf >= 0 {
            push_unique_leaf(&mut leaves, &mut nleaves, sg.leaf);
            for c in 0..sg.nchild.max(0) as usize {
                push_unique_leaf(&mut leaves, &mut nleaves, sg.child[c].leaf);
            }
        }
    }
    let rel = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
    let snap = unsafe { pull_field::<*mut c_void>(p, OFF_SNAP) };
    let store = unsafe { sift_f2as_pg_store_open(rel, err) };
    if err_failed(err) || store.is_null() {
        return;
    }
    let t = unsafe { host_alloc_in(ptr::null_mut(), size_of::<CPullTable>(), 8, true) }
        .cast::<CPullTable>();
    let lbuf = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            nleaves.max(1) * size_of::<c_int>(),
            4,
            false,
        )
    }
    .cast::<c_int>();
    if nleaves > 0 {
        unsafe { ptr::copy_nonoverlapping(leaves.as_ptr(), lbuf, nleaves) };
    }
    let ncols = unsafe { (*store).ncols }.max(1) as usize;
    let nan = unsafe { host_alloc_in(ptr::null_mut(), ncols, 1, true) }.cast::<bool>();
    for i in 0..spec.ncols.max(0) as usize {
        let cs = unsafe { *spec.col.add(i) };
        if cs.nan && cs.leaf >= 0 && (cs.leaf as usize) < ncols {
            unsafe { *nan.add(cs.leaf as usize) = true };
        }
    }
    unsafe {
        let o = &mut (*t).o;
        o.rel = rel;
        o.store = store;
        o.snap = snap;
        o.leaves = lbuf;
        o.nleaves = nleaves as c_int;
        o.gran_sink = spec.gran_sink.map_or(ptr::null(), |f| f as *const c_void);
        o.gran_arg = spec.gran_arg;
        o.gran_flush = spec.gran_flush.map_or(ptr::null(), |f| f as *const c_void);
        o.zones = spec.zones.cast();
        o.nzones = spec.nzones;
        o.nan_leaves = nan;
        o.skip_gens = spec.skip_gens;
        o.nskip_gens = spec.nskip_gens;
        o.plan = spec.plan;
        (*t).scan = sift_f2as_pg_store_scan_open(o, err);
    }
    if err_failed(err) {
        return;
    }
    unsafe {
        *pull_field_mut::<*mut CPullTable>(p, OFF_TBL) = t;
        *pull_field_mut::<*const CSiftF2PullHost>(p, OFF_HOST) = &TABLE_HOST;
        *pull_field_mut::<*const u32>(p, OFF_KINDS) = (*store).kinds.cast();
        *pull_field_mut::<*const bool>(p, OFF_KEY_LEAF) = sift_f2as_pg_path_key_leaves(store);
    }
}

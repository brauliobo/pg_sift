use crate::common::{call_eb, host_alloc_in};
use crate::leaf::pg::{
    CF2Batch, CSiftStoreScanOpts, sift_f2as_pg_err_raise, sift_f2as_pg_store_open,
    sift_f2as_pg_store_scan_close, sift_f2as_pg_store_scan_next, sift_f2as_pg_store_scan_open,
};
use crate::sink::child::sift_f2_pull_child_ints;
use crate::sink::core::{pull_no_layout_impl, pull_reset_granule_impl};
use crate::sink::image::{CSiftStrCell, sift_f2_pull_image_elems};
use crate::sink::slice::{
    CPullGroup, CSiftArrayLayout, CSiftF2PullHost, OFF_BOOLS, OFF_GCX, OFF_GRP, OFF_HOST,
    OFF_INDEX, OFF_KEY_LEAF, OFF_KINDS, OFF_LIVE, OFF_N, OFF_OFF, OFF_POISON, OFF_SNAP, OFF_TBL,
    OFF_TIDS, OFF_VALID, OFF_VEC, SIFT_F2_PULL_MAX_CHILD, STAT_GRANULES_READ, pf, pf_mut, pspec,
    pull_field, pull_field_mut, pull_put_cell_impl, pull_spec, pull_stat_add,
    sift_f2_pull_jtype_view,
};
use crate::source::pred::CColView;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_f2_agg::scan::{
    SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE, SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_UNKNOWN, elem_kind_val,
    elem_unheld, pull_array_unheld, push_unique_leaf,
};
use sift_pg_agg_exec::f2_bridge_stream::{
    CSiftF2Pull, sift_f2_pull_nan_reset, sift_f2_pull_put_nan,
};
use sift_pg_agg_exec::f2_proj::{CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT};
use sift_pg_agg_exec::{CSiftStrView, CSiftVec, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::{VEC_ALIGN, VEC_PAD, VEC_WORDS};
#[repr(C)]
struct CPullTable {
    o: CSiftStoreScanOpts,
    scan: *mut c_void,
    run: *mut sift_abi::PgList,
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
        sift_pg_col::gran::tramps_b::sift_array_layout_from_lengths(lens, isnull, n, out.cast())
    };
}
/* ---- ext_table.c ---- */
#[inline]
fn view_cell(cv: &CColView, at: usize) -> CSiftCell {
    let mut cell = CSiftCell {
        isnull: false, tag: 0, i: 0, f: 0.0, s: ptr::null(), slen: 0, xp: ptr::null(), xplen: 0,
    };
    unsafe {
        match cv.kind {
            SIFT_CELL_INT => {
                let iv = opt_slice(cv.i, at + 1)[at];
                cell.i = iv;
                cell.f = iv as f64;
            }
            SIFT_CELL_F8 => cell.f = opt_slice(cv.f, at + 1)[at],
            _ => {
                cell.s = opt_slice(cv.s, at + 1)[at];
                cell.slen = opt_slice(cv.slen, at + 1)[at];
            }
        }
    }
    cell
}
pub(crate) unsafe fn pull_table_fill_slice_impl(
    p: *mut CSiftF2Pull,
    off: u16,
    cnt: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let spec = pspec(p);
        let ncols = spec.ncols.max(0) as usize;
        let cols = opt_slice(spec.col, ncols);
        let vec_arr = pf::<*mut CSiftVec>(p, OFF_VEC);
        let valid_sl = opt_slice(pf::<*const *mut u64>(p, OFF_VALID), ncols);
        let bools_sl = opt_slice(pf::<*const *mut i64>(p, OFF_BOOLS), ncols);
        let tbl = &*pf::<*const CPullTable>(p, OFF_TBL);
        let views = tbl.b.views;
        let end = usize::from(off) + usize::from(cnt);
        for (idx, &col_spec) in cols.iter().enumerate() {
            let i = idx as c_int;
            let leaf = col_spec.leaf as usize;
            let cv = &opt_slice(views, leaf + 1)[leaf];
            let p_valid = valid_sl[idx];
            let is_bools = !bools_sl[idx].is_null();
            let (v_type, v_data) = {
                let v = &opt_slice(vec_arr, ncols)[idx];
                (v.r#type, v.data)
            };
            let valid_words = opt_slice_mut(p_valid, VEC_WORDS);
            valid_words.fill(0);
            sift_f2_pull_nan_reset(p.cast(), i);
            let isnull_sl = opt_slice(cv.isnull, end);
            let tag_sl = opt_slice(cv.tag, end);
            let sv_ptr: *mut MaybeUninit<CSiftStrView> = v_data.cast();
            let mut nulls = false;
            for j in 0..u32::from(cnt) {
                let ju = j as usize;
                let row_at = usize::from(off) + ju;
                let isnull = isnull_sl[row_at];
                let tag = tag_sl.get(row_at).copied().unwrap_or(0);
                if col_spec.jtype {
                    let mut ok_tag = false;
                    let sv = sift_f2_pull_jtype_view(tag, isnull, col_spec.jbase, &mut ok_tag);
                    opt_slice_mut(sv_ptr, usize::from(cnt))[ju].write(sv);
                    if ok_tag {
                        valid_words[ju >> 6] |= 1u64 << (ju & 63);
                    } else {
                        nulls = true;
                    }
                    continue;
                }
                if !isnull {
                    valid_words[ju >> 6] |= 1u64 << (ju & 63);
                } else {
                    nulls = true;
                }
                sift_f2_pull_put_nan(p, i, j, isnull, tag);
                if !isnull {
                    let cell = view_cell(cv, row_at);
                    pull_put_cell_impl(p, v_type, v_data, j, &cell, is_bools)?;
                }
            }
            let v = &mut opt_slice_mut(vec_arr, ncols)[idx];
            v.valid = if nulls { p_valid } else { ptr::null_mut() };
            v.all_valid = !nulls;
            v.len = cnt;
            v.dense = true;
            v.sel = ptr::null_mut();
        }
        Ok(())
    }
}
pub(crate) unsafe fn pull_table_payload_impl(
    p: *mut CSiftF2Pull,
    i: c_int,
    at: u32,
    len: *mut u32,
) -> *const c_char {
    unsafe {
        let idx = i as usize;
        let leaf = opt_slice(pspec(p).col, idx + 1)[idx].leaf as usize;
        let tbl = &*pf::<*const CPullTable>(p, OFF_TBL);
        let cv = &opt_slice(tbl.b.views, leaf + 1)[leaf];
        let au = at as usize;
        let xp = opt_slice(cv.xpay, au + 1)
            .get(au)
            .copied()
            .unwrap_or(ptr::null());
        if xp.is_null() {
            return ptr::null();
        }
        *len = opt_slice(cv.xplen, au + 1)[au];
        xp
    }
}
pub(crate) unsafe fn pull_table_tag_impl(p: *mut u8, i: c_int, at: u32) -> u8 {
    unsafe {
        let p: *mut CSiftF2Pull = p.cast();
        let idx = i as usize;
        let leaf = opt_slice(pspec(p).col, idx + 1)[idx].leaf as usize;
        let tbl = &*pf::<*const CPullTable>(p, OFF_TBL);
        let cv = &opt_slice(tbl.b.views, leaf + 1)[leaf];
        let au = at as usize;
        opt_slice(cv.tag, au + 1)
            .get(au)
            .copied()
            .unwrap_or(SIFT_COLTAG_UNKNOWN)
    }
}
unsafe fn table_granule(
    p: *mut CSiftF2Pull,
    views: *const CColView,
    tid: *const u64,
    live: *const u64,
    bn: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pull_reset_granule_impl(p.cast())?;
        let gcx = pf::<*mut HostMemCtx>(p, OFF_GCX);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
        let bnu = bn as usize;
        let words = bnu.div_ceil(64) + 1;
        let p_live =
            host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, true).cast::<u64>();
        let p_poison =
            host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, true).cast::<u64>();
        if !p_live.is_null() && !live.is_null() && bn > 0 {
            sift_pg_base::guard::copy_opt(live, p_live, bnu.div_ceil(64));
        }
        *pf_mut::<u32>(p, OFF_N) = bn;
        *pf_mut::<u32>(p, OFF_OFF) = 0;
        *pf_mut::<*const u64>(p, OFF_TIDS) = tid;
        *pf_mut::<*mut u64>(p, OFF_LIVE) = p_live;
        *pf_mut::<*mut u64>(p, OFF_POISON) = p_poison;
        let spec = pspec(p);
        let ngroups = spec.ngroups.max(0) as usize;
        let groups = opt_slice(spec.group, ngroups);
        let grp_arr = pf::<*mut CPullGroup>(p, OFF_GRP);
        for (gu, sg) in groups.iter().enumerate() {
            let g = gu as c_int;
            if sg.image != 0 {
                let leaf = sg.leaf as usize;
                let cv = &opt_slice(views, leaf + 1)[leaf];
                let img = host_alloc_in(
                    ptr::null_mut(),
                    bnu.max(1) * size_of::<CSiftStrCell>(),
                    8,
                    false,
                )
                .cast::<CSiftStrCell>();
                let tag = host_alloc_in(ptr::null_mut(), bnu.max(1), 1, false);
                if !img.is_null() && !tag.is_null() {
                    let img_mu: *mut MaybeUninit<CSiftStrCell> = img.cast();
                    let tag_mu: *mut MaybeUninit<u8> = tag.cast();
                    let (img_sl, tag_sl) = (opt_slice_mut(img_mu, bnu), opt_slice_mut(tag_mu, bnu));
                    let (s_sl, slen_sl, cv_tag) =
                        (opt_slice(cv.s, bnu), opt_slice(cv.slen, bnu), opt_slice(cv.tag, bnu));
                    for (r, &isnull) in opt_slice(cv.isnull, bnu).iter().enumerate() {
                        img_sl[r].write(CSiftStrCell {
                            p: if isnull { ptr::null() } else { s_sl[r] },
                            len: if isnull { 0 } else { slen_sl[r] },
                            isnull,
                        });
                        tag_sl[r].write(cv_tag.get(r).copied().unwrap_or(0));
                    }
                    sift_f2_pull_image_elems(p.cast(), g, img, tag);
                }
                continue;
            }
            if sg.leaf < 0 {
                pull_no_layout_impl(p.cast(), g);
                continue;
            }
            let leaf = sg.leaf as usize;
            let lcv = &opt_slice(views, leaf + 1)[leaf];
            let (ne, lay_offsets) = {
                let gr = &mut opt_slice_mut(grp_arr, ngroups)[gu];
                gr.doc_valid =
                    host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, true).cast::<u64>();
                gr.has_layout = true;
                let poison_sl = opt_slice_mut(p_poison, words);
                let dv_sl = opt_slice_mut(gr.doc_valid, words);
                let lcv_isnull = opt_slice(lcv.isnull, bnu);
                let lcv_tag = opt_slice(lcv.tag, bnu);
                for r in 0..bnu {
                    if let Some(&tg) = lcv_tag.get(r) {
                        if pull_array_unheld(
                            tg,
                            sg.absent_empty,
                            SIFT_COLTAG_UNKNOWN,
                            SIFT_COLTAG_NONE,
                            SIFT_COLTAG_ROOTKEY,
                        ) {
                            poison_sl[r >> 6] |= 1u64 << (r & 63);
                        }
                    }
                    if !lcv_isnull[r] {
                        dv_sl[r >> 6] |= 1u64 << (r & 63);
                    }
                }
                sift_array_layout_from_lengths(lcv.i, lcv.isnull, bn, &mut gr.lay);
                gr.n_elems = gr.lay.n_elems;
                (gr.n_elems as usize, gr.lay.offsets)
            };
            let offs = opt_slice(lay_offsets, bnu + 1);
            for c in 0..sg.nchild.max(0) {
                let cu = c as usize;
                let pc = sg.child[cu];
                let cleaf = pc.leaf as usize;
                let ccv = &opt_slice(views, cleaf + 1)[cleaf];
                let vt = if pc.kind {
                    SVEC_I64
                } else if pc.vec_type == SVEC_DICT32 {
                    SVEC_STRVIEW
                } else {
                    pc.vec_type
                };
                let ewords = ne.div_ceil(64) + 1;
                let cvalid = host_alloc_in(ptr::null_mut(), ewords * size_of::<u64>(), 8, true)
                    .cast::<u64>();
                let es = crate::sink::slice::vec_cell_size(vt);
                let cdata =
                    host_alloc_in(ptr::null_mut(), (ne * es).max(1) + VEC_PAD, VEC_ALIGN, true);
                {
                    let gr = &mut opt_slice_mut(grp_arr, ngroups)[gu];
                    gr.child_type[cu] = vt;
                    gr.child_dict[cu] = ptr::null_mut();
                    gr.child_valid[cu] = cvalid;
                    gr.child_data[cu] = cdata.cast();
                }
                let ccv_isnull = opt_slice(ccv.isnull, ne);
                let ccv_tag = opt_slice(ccv.tag, ne);
                let cvalid_sl = opt_slice_mut(cvalid, ewords);
                for r in 0..bnu {
                    let lo = offs[r] as usize;
                    let hi = offs[r + 1] as usize;
                    for e in lo..hi {
                        let isnull = ccv_isnull[e];
                        let tg = ccv_tag.get(e).copied().unwrap_or(0);
                        if pc.kind {
                            ptr::write_unaligned(
                                cdata.cast::<i64>().add(e),
                                elem_kind_val(isnull, tg, SIFT_COLTAG_JNULL),
                            );
                        } else if !isnull {
                            let cell = view_cell(ccv, e);
                            pull_put_cell_impl(p, vt, cdata, e as u32, &cell, false)?;
                        }
                        if !pc.kind && elem_unheld(isnull, tg, SIFT_COLTAG_JNULL) {
                            opt_slice_mut(p_poison, words)[r >> 6] |= 1u64 << (r & 63);
                        }
                        if pc.kind || !isnull {
                            cvalid_sl[e >> 6] |= 1u64 << (e & 63);
                        }
                    }
                }
                sift_f2_pull_child_ints(p.cast(), g, c);
            }
        }
        if spec.ngroups > 0 {
            let key_leaf = pf::<*const bool>(p, OFF_KEY_LEAF);
            let poison_sl = opt_slice_mut(p_poison, words);
            for cs in opt_slice(spec.col, spec.ncols.max(0) as usize) {
                let leaf = cs.leaf as usize;
                if !opt_slice(key_leaf, leaf + 1)[leaf] {
                    continue;
                }
                let cv = &opt_slice(views, leaf + 1)[leaf];
                for (r, &tg) in opt_slice(cv.tag, bnu).iter().enumerate() {
                    if tg != 0 && tg != SIFT_COLTAG_JNULL {
                        poison_sl[r >> 6] |= 1u64 << (r & 63);
                    }
                }
            }
        }
        pull_stat_add(p, STAT_GRANULES_READ, 1);
        drop(_old_mcxt);
        Ok(())
    }
}
pub(crate) unsafe fn pull_table_advance_impl(p: *mut CSiftF2Pull) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let tbl = &mut *pf::<*mut CPullTable>(p, OFF_TBL);
        let got = call_eb(|eb| {
            sift_f2as_pg_store_scan_next(
                tbl.scan,
                &mut tbl.part,
                &mut tbl.run,
                &mut tbl.at,
                ptr::from_mut(&mut tbl.b),
                eb,
            )
        })?;
        if !got {
            return Ok(false);
        }
        let (views, tid, live) = (tbl.b.views, tbl.b.tid, tbl.b.live);
        let bn = tbl.b.n.max(0) as u32;
        table_granule(p, views, tid, live, bn)?;
        Ok(true)
    }
}
pub(crate) unsafe fn pull_table_end_impl(p: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe {
        let tbl = &*pull_field::<*const CPullTable>(p, OFF_TBL);
        if !tbl.scan.is_null() {
            call_eb(|eb| sift_f2as_pg_store_scan_close(tbl.scan, eb))?;
        }
        Ok(())
    }
}
static TABLE_HOST: CSiftF2PullHost = CSiftF2PullHost {
    advance: None,
    fill_slice: None,
    payload: None,
    end: None,
    visible: true,
};
pub(crate) unsafe fn pull_table_begin_impl(p: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe {
        let spec = pull_spec(p);
        if spec.nmasks != 0 {
            return call_eb(|eb| {
                sift_f2as_pg_err_raise(
                    2,
                    ptr::null_mut(),
                    0,
                    c"the pull of a sift_table reads no mask".as_ptr(),
                    c"".as_ptr(),
                    eb,
                );
            });
        }
        let max_leaves = ((spec.ncols.max(0) as usize)
            + (spec.ngroups.max(0) as usize) * (1 + SIFT_F2_PULL_MAX_CHILD))
            .max(1);
        let mut leaves = vec![0i32; max_leaves];
        let mut nleaves = 0usize;
        let cols = opt_slice(spec.col, spec.ncols.max(0) as usize);
        for cs in cols {
            push_unique_leaf(&mut leaves, &mut nleaves, cs.leaf);
        }
        for sg in opt_slice(spec.group, spec.ngroups.max(0) as usize) {
            if sg.leaf >= 0 {
                push_unique_leaf(&mut leaves, &mut nleaves, sg.leaf);
                for c in 0..sg.nchild.max(0) as usize {
                    push_unique_leaf(&mut leaves, &mut nleaves, sg.child[c].leaf);
                }
            }
        }
        let rel = pull_field::<*mut HostRel>(p, OFF_INDEX);
        let snap = pull_field::<*mut HostSnap>(p, OFF_SNAP);
        let store = call_eb(|eb| sift_f2as_pg_store_open(rel, eb))?;
        if store.is_null() {
            return Ok(());
        }
        let t =
            host_alloc_in(ptr::null_mut(), size_of::<CPullTable>(), 8, true).cast::<CPullTable>();
        let lbuf = host_alloc_in(
            ptr::null_mut(),
            nleaves.max(1) * size_of::<c_int>(),
            4,
            false,
        )
        .cast::<c_int>();
        if nleaves > 0 {
            sift_pg_base::guard::copy_opt(leaves.as_ptr(), lbuf, nleaves);
        }
        let store_ref = &*store;
        let ncols = store_ref.ncols.max(1) as usize;
        let nan = host_alloc_in(ptr::null_mut(), ncols, 1, true).cast::<bool>();
        let nan_sl = opt_slice_mut(nan, ncols);
        for cs in cols {
            if cs.nan && cs.leaf >= 0 && (cs.leaf as usize) < ncols {
                nan_sl[cs.leaf as usize] = true;
            }
        }
        let tbl = &mut *t;
        let o = &mut tbl.o;
        o.rel = rel;
        o.store = store;
        o.snap = snap;
        o.leaves = lbuf;
        o.nleaves = nleaves as c_int;
        o.gran_sink = spec
            .gran_sink
            .map_or(ptr::null_mut(), |f| (f as *mut u8).cast());
        o.gran_arg = spec.gran_arg;
        o.gran_flush = spec
            .gran_flush
            .map_or(ptr::null_mut(), |f| (f as *mut u8).cast());
        o.zones = spec.zones.cast();
        o.nzones = spec.nzones;
        o.nan_leaves = nan;
        o.skip_gens = spec.skip_gens;
        o.nskip_gens = spec.nskip_gens;
        o.plan = spec.plan.cast();
        tbl.scan = call_eb(|eb| sift_f2as_pg_store_scan_open(o, eb))?;
        *pull_field_mut::<*mut CPullTable>(p, OFF_TBL) = t;
        *pull_field_mut::<*const CSiftF2PullHost>(p, OFF_HOST) = &TABLE_HOST;
        *pull_field_mut::<*const u32>(p, OFF_KINDS) = store_ref.kinds.cast();
        *pull_field_mut::<*const bool>(p, OFF_KEY_LEAF) =
            sift_pg_f2_storage::storage::store::sift_f2_path_key_leaves(store);
        Ok(())
    }
}

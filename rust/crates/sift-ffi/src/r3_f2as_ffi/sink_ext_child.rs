//! C-ABI FFI cutover for:
//! - `src/col/f2/sink/ext_child.c`
//! - `src/col/f2/sink/ext_table.c`
//! - `src/col/f2/sink/ext_ahead.c`

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_f2_agg::scan::{PrefetchSpans, SIFT_COLTAG_JNULL, elem_kind_val, poison_parents_from_exc};
use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS};

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use crate::agg2_planner_ffi::unnest_core::sift_unnest_int_cells;
use crate::f2d_storage_ffi::abi_structs::{CSiftF2Rel, CSiftPartitionEntry, CSiftRowBuf};
use crate::f2d_storage_ffi::pull_prune_ffi::sift_rs_f2_pull_prune_next;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::r3_f2as_ffi::err_failed;
use crate::r3_f2as_ffi::pg_leaf::{
    CSiftLazyGranule, sift_f2as_pg_call_void_cb, sift_f2as_pg_gran_read,
    sift_f2as_pg_gran_str_codes, sift_f2as_pg_l0_slab_read, sift_f2as_pg_lazy_gran_load,
    sift_f2as_pg_vec_cursor_decode, sift_f2as_pg_vec_cursor_open,
};
use crate::r3_f2as_ffi::sink_ext_patch::{
    child_can_dict, pull_granule_answered, pull_read_ahead_prefetch,
};
use crate::r3_f2as_ffi::sink_ext_slice::{
    CPullGroup, CSiftArrayLayout, OFF_AHEAD, OFF_AHEAD_AT, OFF_AHEAD_N, OFF_CHILD_CUR, OFF_CHUNKS,
    OFF_E, OFF_G, OFF_GCX, OFF_GCX_GEN, OFF_GRP, OFF_GV, OFF_INDEX, OFF_L0_HEAD, OFF_LG, OFF_N,
    OFF_NCHILD_CUR, OFF_POISON, OFF_PRUNE, OFF_RB, OFF_SNAP, OFF_STATS, SIFT_GRAN_VEC_CURSOR_SIZE,
    STAT_AIO_BATCHES, STAT_AIO_BLOCKS, STAT_CHILD_CHUNKS, STAT_CHILD_DICT_GRANULES,
    STAT_CHILD_DICT_SPARSE, STAT_CHILD_STR_GRANULES, STAT_CHILD_STREAMS_SKIPPED, pull_field,
    pull_field_mut, pull_spec, pull_stat_add,
};
use sift_abi::SiftErrBuf;

const SIFT_PF_WINDOW_GRANULES: usize = 8;

/// Direct export of `sift_f2_pull_child_ints` (`ext_child.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub unsafe fn sift_f2_pull_child_ints(p: *mut c_void, g: c_int, c: c_int) {
    let gu = g as usize;
    let cu = c as usize;
    // SAFETY: reads `p->spec.group[g].child[c]`, `p->grp[g]`, `p->poison`.
    let spec = unsafe { pull_spec(p) };
    // SAFETY: `gu` indexes `spec.group`.
    let pc = unsafe { (*spec.group.add(gu)).child[cu] };
    // SAFETY: reads `p->grp[g]`.
    let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
    // SAFETY: `gu` indexes `grp_arr`.
    let gr = unsafe { &mut *grp_arr.add(gu) };
    if pc.int_bits > 0 {
        gr.child_type[cu] = SVEC_I64;
    }
    if pc.int_bits > 0 || pc.null_raises {
        // SAFETY: reads `p->poison`.
        let poison = unsafe { pull_field::<*mut u64>(p, OFF_POISON) };
        // SAFETY: pure int-cast cell conversion.
        unsafe {
            sift_unnest_int_cells(
                ptr::from_ref(&gr.lay).cast(),
                c_int::from(pc.int_bits),
                pc.null_raises,
                gr.child_data[cu],
                gr.child_valid[cu],
                poison,
            );
        }
    }
}

/// Direct export of `sift_f2_pull_empty_children` (`ext_child.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub unsafe fn sift_f2_pull_empty_children(p: *mut c_void, g: c_int) {
    let gu = g as usize;
    // SAFETY: reads `p->spec.group[g]`, `p->grp[g]`, `p->gcx`.
    let spec = unsafe { pull_spec(p) };
    // SAFETY: `gu` indexes `spec.group`.
    let sg = unsafe { &*spec.group.add(gu) };
    // SAFETY: reads `p->grp[g]`.
    let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
    // SAFETY: `gu` indexes `grp_arr`.
    let gr = unsafe { &mut *grp_arr.add(gu) };
    // SAFETY: reads `p->gcx`.
    let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };

    for c in 0..sg.nchild.max(0) as usize {
        let pc = sg.child[c];
        gr.child_dict[c] = ptr::null_mut();
        gr.child_type[c] = if pc.kind || pc.int_bits > 0 {
            SVEC_I64
        } else if pc.vec_type == SVEC_DICT32 {
            SVEC_STRVIEW
        } else {
            pc.vec_type
        };
        // SAFETY: allocates aligned zero-padded empty vector data in `gcx`.
        gr.child_data[c] = unsafe { host_alloc_in(gcx, VEC_PAD, VEC_ALIGN, true) };
        // SAFETY: allocates zeroed 1-word validity bitmap in `gcx`.
        gr.child_valid[c] = unsafe { host_alloc_in(gcx, size_of::<u64>(), 8, true) }.cast::<u64>();
    }
}

unsafe fn decode_child_codes(p: *mut c_void, g: c_int, c: c_int, err: *mut SiftErrBuf) -> bool {
    let gu = g as usize;
    let cu = c as usize;
    // SAFETY: reads `p->spec.group[g].child[c].leaf`, `p->grp[g]`, `p->gcx`, `p->gcx_gen`.
    let spec = unsafe { pull_spec(p) };
    // SAFETY: `gu` indexes `spec.group`.
    let leaf = unsafe { (*spec.group.add(gu)).child[cu].leaf };
    // SAFETY: checks chunk flags and col-delta patches on `leaf`.
    if unsafe { !child_can_dict(p, leaf) } {
        return false;
    }
    // SAFETY: reads `p->grp[g]`, `p->gcx`, `p->gcx_gen`.
    let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
    // SAFETY: `gu` indexes `grp_arr`.
    let gr = unsafe { &mut *grp_arr.add(gu) };
    // SAFETY: reads `p->gcx`.
    let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
    // SAFETY: reads `p->gcx_gen`.
    let gcx_gen = unsafe { pull_field::<u64>(p, OFF_GCX_GEN) };
    let n = gr.n_elems;

    let mut run_elems = 0u32;
    if !gr.every_elem {
        for k in 0..gr.nruns.max(0) as usize {
            // SAFETY: `k < gr.nruns`.
            let run = unsafe { *gr.runs.add(k) };
            run_elems = run_elems.saturating_add(run[1].saturating_sub(run[0]));
        }
    }
    let code_bytes = ((n as usize) * size_of::<u32>()).max(1) + VEC_PAD;
    // SAFETY: allocates aligned codes buffer in `gcx`.
    let codes = unsafe { host_alloc_in(gcx, code_bytes, VEC_ALIGN, true) }.cast::<u32>();
    // SAFETY: allocates `SiftGranuleDict` in current context (`gcx`).
    let dict = unsafe { host_alloc_in(ptr::null_mut(), size_of::<CSiftGranuleDict>(), 8, true) }
        .cast::<CSiftGranuleDict>();
    if codes.is_null() || dict.is_null() {
        return false;
    }
    let vwords = (n as usize).div_ceil(64) + 1;
    // SAFETY: allocates zeroed validity bitmap in current context.
    let valid =
        unsafe { host_alloc_in(ptr::null_mut(), vwords * size_of::<u64>(), 8, true) }.cast::<u64>();
    if valid.is_null() {
        return false;
    }
    let gv = unsafe { p.cast::<u8>().add(OFF_GV).cast::<c_void>() };
    if !gr.every_elem && run_elems.saturating_mul(2) < n {
        // SAFETY: guarded sparse-run string-code decode.
        let ok = unsafe {
            sift_f2as_pg_gran_str_codes(gv, leaf, gr.runs, gr.nruns, codes, valid.cast(), dict, err)
        };
        if err_failed(err) || !ok {
            return false;
        }
        // SAFETY: `dict` is valid.
        unsafe { (*dict).gcx_gen = gcx_gen };
        gr.child_valid[cu] = valid;
        gr.child_data[cu] = codes.cast::<c_void>();
        gr.child_dict[cu] = dict;
        gr.child_type[cu] = SVEC_DICT32;
        // SAFETY: increments `stats.child_dict_sparse`.
        unsafe { pull_stat_add(p, STAT_CHILD_DICT_SPARSE, 1) };
        return true;
    }
    // SAFETY: allocates temporary `isnull` buffer.
    let isnull =
        unsafe { host_alloc_in(ptr::null_mut(), (n as usize).max(1), 1, false) }.cast::<bool>();
    if isnull.is_null() {
        return false;
    }
    // SAFETY: guarded dense string-code decode.
    let ok = unsafe {
        sift_f2as_pg_gran_str_codes(gv, leaf, ptr::null(), 0, codes, isnull.cast(), dict, err)
    };
    if err_failed(err) || !ok {
        return false;
    }
    // SAFETY: `dict` is valid.
    unsafe { (*dict).gcx_gen = gcx_gen };
    for e in 0..n as usize {
        // SAFETY: `e < n` within `isnull` and `e >> 6 < vwords` within `valid`.
        if unsafe { !*isnull.add(e) } {
            // SAFETY: sets validity bit `e`.
            unsafe { *valid.add(e >> 6) |= 1u64 << (e & 63) };
        }
    }
    gr.child_valid[cu] = valid;
    gr.child_data[cu] = codes.cast::<c_void>();
    gr.child_dict[cu] = dict;
    gr.child_type[cu] = SVEC_DICT32;
    true
}

unsafe fn decode_child_vec(p: *mut c_void, g: c_int, c: c_int, vtype: u32, err: *mut SiftErrBuf) {
    let gu = g as usize;
    let cu = c as usize;
    // SAFETY: reads `p->spec.group[g].child[c]`, `p->grp[g]`, `p->n`, `p->poison`.
    let spec = unsafe { pull_spec(p) };
    // SAFETY: `gu` indexes `spec.group`.
    let child_spec = unsafe { (*spec.group.add(gu)).child[cu] };
    // SAFETY: reads `p->grp[g]`.
    let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
    // SAFETY: `gu` indexes `grp_arr`.
    let gr = unsafe { &mut *grp_arr.add(gu) };
    // SAFETY: reads cell width for `vtype`.
    let es = crate::r3_f2as_ffi::sink_ext_slice::vec_cell_size(vtype);
    let n = gr.n_elems as usize;
    let vwords = n.div_ceil(64) + 1;

    // SAFETY: allocates temporary scratch vector buffer + output arrays in current context.
    let tmp_data =
        unsafe { host_alloc_in(ptr::null_mut(), VEC_LEN * es + VEC_PAD, VEC_ALIGN, false) };
    // SAFETY: allocates whole-granule child data buffer.
    let out_data =
        unsafe { host_alloc_in(ptr::null_mut(), (n * es).max(1) + VEC_PAD, VEC_ALIGN, true) };
    // SAFETY: allocates whole-granule child validity bitmap.
    let out_valid =
        unsafe { host_alloc_in(ptr::null_mut(), vwords * size_of::<u64>(), 8, true) }.cast::<u64>();
    if tmp_data.is_null() || out_data.is_null() || out_valid.is_null() {
        return;
    }
    gr.child_data[cu] = out_data;
    gr.child_valid[cu] = out_valid;
    gr.child_type[cu] = vtype;

    let mut tv = [0u64; VEC_WORDS];
    let mut tmp = CSiftVec {
        data: tmp_data,
        valid: tv.as_mut_ptr(),
        nan: ptr::null(),
        len: 0,
        all_valid: false,
        dense: false,
        sel: ptr::null_mut(),
        r#type: vtype,
        scale: child_spec.scale,
        dict: ptr::null(),
        typid: 0,
        typlen: 0,
        typbyval: false,
    };

    if gr.nruns > 0 {
        let ncur_ptr = unsafe { pull_field_mut::<c_int>(p, OFF_NCHILD_CUR) };
        let cur_idx = unsafe { *ncur_ptr };
        unsafe { *ncur_ptr = cur_idx + 1 };
        let ccur = unsafe {
            pull_field::<*mut u8>(p, OFF_CHILD_CUR)
                .add((cur_idx as usize) * SIFT_GRAN_VEC_CURSOR_SIZE)
                .cast::<c_void>()
        };
        let gv = unsafe { p.cast::<u8>().add(OFF_GV).cast::<c_void>() };
        unsafe {
            sift_f2as_pg_vec_cursor_open(
                gv,
                ptr::null_mut(),
                child_spec.leaf,
                vtype,
                ccur,
                false,
                err,
            );
        }
        if err_failed(err) {
            return;
        }
        let p_n = unsafe { pull_field::<u32>(p, OFF_N) };
        let p_poison = unsafe { pull_field::<*mut u64>(p, OFF_POISON) };
        let pwords = (p_n as usize).div_ceil(64) + 1;

        for k in 0..gr.nruns as usize {
            let run = unsafe { *gr.runs.add(k) };
            let mut at = run[0];
            while at < run[1] {
                let cnt = (run[1] - at).min(VEC_LEN as u32) as u16;
                let mut exc_mask: *const u64 = ptr::null();
                unsafe {
                    sift_f2as_pg_vec_cursor_decode(
                        ccur,
                        at,
                        cnt,
                        &mut tmp,
                        &mut exc_mask,
                        ptr::null_mut(),
                        err,
                    );
                }
                if err_failed(err) {
                    return;
                }
                if !exc_mask.is_null() && k == 0 && at == run[0] {
                    // SAFETY: `gr.lay.offsets` has `n_parents + 1` entries, `exc_mask` covers `gr.n_elems`.
                    let offs = unsafe {
                        slice::from_raw_parts(gr.lay.offsets, (gr.lay.n_parents as usize) + 1)
                    };
                    // SAFETY: `exc_mask` covers `gr.n_elems` bits.
                    let em = unsafe {
                        slice::from_raw_parts(exc_mask, (gr.n_elems as usize).div_ceil(64))
                    };
                    // SAFETY: `p_poison` covers `p_n` bits.
                    let pm = unsafe { slice::from_raw_parts_mut(p_poison, pwords) };
                    poison_parents_from_exc(offs, gr.lay.n_parents, em, gr.n_elems, pm);
                }
                // SAFETY: copies decoded batch cells into `out_data[at..]`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        tmp.data.cast::<u8>(),
                        out_data.cast::<u8>().add((at as usize) * es),
                        usize::from(cnt) * es,
                    );
                }
                for i in 0..usize::from(cnt) {
                    let is_ok = tmp.all_valid || ((tv[i >> 6] >> (i & 63)) & 1) != 0;
                    if is_ok {
                        let dst_i = (at as usize) + i;
                        // SAFETY: `dst_i < n`.
                        unsafe { *out_valid.add(dst_i >> 6) |= 1u64 << (dst_i & 63) };
                    }
                }
                at += VEC_LEN as u32;
            }
        }
    }
    // SAFETY: applies optional int-cast conversion & null-raises poisoning.
    unsafe { sift_f2_pull_child_ints(p, g, c) };
}

unsafe fn decode_child_kinds(p: *mut c_void, g: c_int, c: c_int, err: *mut SiftErrBuf) {
    let gu = g as usize;
    let cu = c as usize;
    // SAFETY: reads `p->spec.group[g]` and `p->grp[g]`.
    let spec = unsafe { pull_spec(p) };
    // SAFETY: `gu` indexes `spec.group`.
    let sg = unsafe { &*spec.group.add(gu) };
    // SAFETY: reads `p->grp[g]`.
    let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
    // SAFETY: `gu` indexes `grp_arr`.
    let gr = unsafe { &mut *grp_arr.add(gu) };
    let n = gr.n_elems as usize;
    let leaf = sg.child[cu].leaf;

    let mut value: *const u64 = ptr::null();
    for v in 0..cu {
        if sg.child[v].leaf == leaf && !sg.child[v].kind {
            value = gr.child_valid[v];
        }
    }
    if value.is_null() {
        return;
    }
    // SAFETY: allocates output kind i64 buffer and temporary tags buffer.
    let kind = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            (n * size_of::<i64>()).max(1) + VEC_PAD,
            VEC_ALIGN,
            true,
        )
    }
    .cast::<i64>();
    // SAFETY: allocates temporary tag array.
    let tag = unsafe { host_alloc_in(ptr::null_mut(), n.max(1), 1, false) }.cast::<u8>();
    if kind.is_null() || tag.is_null() {
        return;
    }
    // SAFETY: guarded granule tag reader.
    let gv = unsafe { p.cast::<u8>().add(OFF_GV).cast::<c_void>() };
    unsafe { sift_f2as_pg_gran_read(gv, leaf, 2, tag.cast(), ptr::null_mut(), 0, err) };
    if err_failed(err) {
        return;
    }
    for e in 0..n {
        // SAFETY: `e < n` within `value` and `tag`.
        let is_val = unsafe { ((*value.add(e >> 6) >> (e & 63)) & 1) != 0 };
        // SAFETY: `e < n`.
        let tg = unsafe { *tag.add(e) };
        // SAFETY: `e < n`.
        unsafe { *kind.add(e) = elem_kind_val(!is_val, tg, SIFT_COLTAG_JNULL) };
    }
    let words = n.div_ceil(64);
    // SAFETY: allocates aligned validity bitmap filled with 1s.
    let valid = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            (words + 1) * size_of::<u64>(),
            VEC_ALIGN,
            true,
        )
    }
    .cast::<u64>();
    if !valid.is_null() && words > 0 {
        // SAFETY: fills `words` u64s with 0xff.
        unsafe { ptr::write_bytes(valid.cast::<u8>(), 0xff, words * size_of::<u64>()) };
    }
    gr.child_data[cu] = kind.cast::<c_void>();
    gr.child_valid[cu] = valid;
    gr.child_type[cu] = SVEC_I64;
}

/// Internal Rust helper replacing `sift_f2_pull_decode_children` (`ext_child.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn pull_decode_children_impl(p: *mut c_void, g: c_int, err: *mut SiftErrBuf) {
    let gu = g as usize;
    let spec = unsafe { pull_spec(p) };
    let sg = unsafe { &*spec.group.add(gu) };
    let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
    let gr = unsafe { &mut *grp_arr.add(gu) };

    for c in 0..sg.nchild.max(0) {
        let cu = c as usize;
        let dict = sg.child[cu].vec_type == SVEC_DICT32;
        gr.child_dict[cu] = ptr::null_mut();
        if gr.n_elems == 0 {
            unsafe { sift_f2_pull_empty_children(p, g) };
            return;
        } else if sg.child[cu].kind {
            unsafe { decode_child_kinds(p, g, c, err) };
        } else if dict && unsafe { decode_child_codes(p, g, c, err) } {
            unsafe { pull_stat_add(p, STAT_CHILD_DICT_GRANULES, 1) };
        } else if !err_failed(err) {
            let vt = if dict {
                SVEC_STRVIEW
            } else {
                sg.child[cu].vec_type
            };
            unsafe { decode_child_vec(p, g, c, vt, err) };
            if dict {
                unsafe { pull_stat_add(p, STAT_CHILD_STR_GRANULES, 1) };
            }
        }
        if err_failed(err) {
            return;
        }
    }
}

/// Internal Rust helper replacing `sift_f2_pull_decode_groups` (`ext_child.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn pull_decode_groups_impl(p: *mut c_void, err: *mut SiftErrBuf) {
    let spec = unsafe { pull_spec(p) };
    let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
    let chunks = unsafe { pull_field::<*mut c_int>(p, OFF_CHUNKS) };
    let p_n = unsafe { pull_field::<u32>(p, OFF_N) };

    let mut nc = 0i32;
    for g in 0..spec.ngroups.max(0) as usize {
        let gr = unsafe { &*grp_arr.add(g) };
        let sg = unsafe { &*spec.group.add(g) };
        if gr.has_layout && sg.image == 0 && gr.n_elems > 0 && gr.nruns > 0 {
            for c in 0..sg.nchild.max(0) as usize {
                unsafe { *chunks.add(nc as usize) = sg.child[c].leaf + 1 };
                nc += 1;
            }
        }
    }
    if nc > 0 {
        let index = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
        let lg = unsafe { p.cast::<u8>().add(OFF_LG).cast::<CSiftLazyGranule>() };
        unsafe { sift_f2as_pg_lazy_gran_load(index, lg, chunks, nc, err) };
        if err_failed(err) {
            return;
        }
    }
    for g in 0..spec.ngroups.max(0) {
        let gu = g as usize;
        let gr = unsafe { &mut *grp_arr.add(gu) };
        let sg = unsafe { &*spec.group.add(gu) };
        if gr.has_layout && sg.image == 0 && gr.n_elems > 0 && gr.nruns == 0 && sg.nchild > 0 {
            unsafe { pull_stat_add(p, STAT_CHILD_STREAMS_SKIPPED, 1) };
            let offs = unsafe {
                host_alloc_in(
                    ptr::null_mut(),
                    ((p_n as usize) + 1) * size_of::<u32>(),
                    4,
                    true,
                )
            }
            .cast::<u32>();
            gr.lay = CSiftArrayLayout {
                n_parents: p_n,
                n_elems: 0,
                block_elem_off: ptr::null(),
                lengths: ptr::null(),
                offsets: offs,
            };
            gr.n_elems = 0;
            unsafe { sift_f2_pull_empty_children(p, g) };
        } else {
            if gr.n_elems > 0 {
                unsafe { pull_stat_add(p, STAT_CHILD_CHUNKS, i64::from(sg.nchild)) };
            }
            if gr.has_layout && sg.image == 0 {
                unsafe { pull_decode_children_impl(p, g, err) };
                if err_failed(err) {
                    return;
                }
            }
        }
    }
}

/// Internal Rust helper replacing `sift_f2_pull_read_slab` (`ext_child.c`).
///
/// # Safety
/// `p` and `f` must be valid pointers.
pub(crate) unsafe fn pull_read_slab_impl(
    p: *mut c_void,
    f: *const CSiftF2Rel,
    err: *mut SiftErrBuf,
) -> bool {
    let ncols = unsafe { (*f).ncols }.max(1) as usize;
    let mut want = vec![false; ncols];
    unsafe { crate::r3_f2as_ffi::sink_ext_patch::mark_spec_col_mask_leaves(p, &mut want) };
    let index = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
    let e = unsafe { pull_field::<*const CSiftPartitionEntry>(p, OFF_E) };
    let l0_head = unsafe { pull_field::<u32>(p, OFF_L0_HEAD) };
    let snap = unsafe { pull_field::<*mut c_void>(p, OFF_SNAP) };
    let rb_ptr = unsafe { pull_field_mut::<*mut CSiftRowBuf>(p, OFF_RB) };
    unsafe {
        sift_f2as_pg_l0_slab_read(
            index,
            (*e).part_id,
            ptr::null(),
            l0_head,
            rb_ptr,
            &(*f).spec,
            snap,
            want.as_ptr(),
            false,
            err,
        )
    }
}

/* ---- ext_ahead.c ---- */

/// Resets lookahead buffer (`ext_ahead.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn sift_f2_pull_ahead_reset(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    unsafe {
        *pull_field_mut::<c_int>(p, OFF_AHEAD_N) = 0;
        *pull_field_mut::<c_int>(p, OFF_AHEAD_AT) = 0;
    }
}

/// Internal Rust helper replacing `sift_f2_pull_next_granule` (`ext_ahead.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn pull_next_granule_impl(p: *mut c_void, err: *mut SiftErrBuf) -> bool {
    let ahead_n_ptr = unsafe { pull_field_mut::<c_int>(p, OFF_AHEAD_N) };
    let ahead_at_ptr = unsafe { pull_field_mut::<c_int>(p, OFF_AHEAD_AT) };
    let ahead_arr = unsafe { pull_field_mut::<u32>(p, OFF_AHEAD) };
    let spec = unsafe { pull_spec(p) };
    let prune = unsafe { p.cast::<u8>().add(OFF_PRUNE).cast::<c_void>() };
    let stats = unsafe { p.cast::<u8>().add(OFF_STATS).cast::<c_void>() };

    if unsafe { *ahead_at_ptr == *ahead_n_ptr } {
        unsafe {
            *ahead_at_ptr = 0;
            *ahead_n_ptr = 0;
        }
        let mut g = 0u32;
        while unsafe { *ahead_n_ptr < (SIFT_PF_WINDOW_GRANULES as c_int) } {
            let mut has_next = false;
            let _ = unsafe { sift_rs_f2_pull_prune_next(prune, &mut g, stats, &mut has_next, err) };
            if err_failed(err) || !has_next {
                break;
            }
            let answered = unsafe { pull_granule_answered(p, g, err) };
            if err_failed(err) {
                return false;
            }
            if !answered {
                unsafe {
                    let idx = *ahead_n_ptr as usize;
                    *ahead_arr.add(idx) = g;
                    *ahead_n_ptr = (idx + 1) as c_int;
                }
            }
            if !spec.gran_bail.is_null() && unsafe { *spec.gran_bail } {
                return false;
            }
        }
        if err_failed(err) {
            return false;
        }
        if spec.gran_flush.is_some() {
            unsafe { sift_f2as_pg_call_void_cb(spec.gran_flush, spec.gran_arg, err) };
            if err_failed(err) {
                return false;
            }
        }
        if !spec.gran_bail.is_null() && unsafe { *spec.gran_bail } {
            return false;
        }
        let an = unsafe { *ahead_n_ptr };
        if an == 0 {
            return false;
        }
        let mut spans = PrefetchSpans::<SIFT_PF_WINDOW_GRANULES>::new();
        for i in 0..an as usize {
            spans.push(unsafe { *ahead_arr.add(i) });
        }
        let pf =
            unsafe { pull_read_ahead_prefetch(p, spans.spans.as_ptr(), spans.len as c_int, err) };
        if err_failed(err) {
            return false;
        }
        if pf > 0 {
            unsafe {
                pull_stat_add(p, STAT_AIO_BATCHES, 1);
                pull_stat_add(p, STAT_AIO_BLOCKS, pf as i64);
            }
        }
    }
    unsafe {
        let idx = *ahead_at_ptr as usize;
        *ahead_at_ptr = (idx + 1) as c_int;
        *pull_field_mut::<u32>(p, OFF_G) = *ahead_arr.add(idx);
    }
    true
}

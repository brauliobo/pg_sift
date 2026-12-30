use crate::common::{call_eb, host_alloc_in};
use crate::consts::SIFT_PF_WINDOW_GRANULES;
use crate::leaf::pg::{
    CSiftLazyGranule, sift_f2as_pg_call_void_cb, sift_f2as_pg_gran_read,
    sift_f2as_pg_gran_str_codes, sift_f2as_pg_l0_slab_read, sift_f2as_pg_lazy_gran_load,
    sift_f2as_pg_vec_cursor_decode, sift_f2as_pg_vec_cursor_open,
};
use crate::sink::patch::{child_can_dict, pull_granule_answered, pull_read_ahead_prefetch};
use crate::sink::slice::{
    CPullGroup, CSiftArrayLayout, OFF_AHEAD, OFF_AHEAD_AT, OFF_AHEAD_N, OFF_CHILD_CUR, OFF_CHUNKS,
    OFF_E, OFF_G, OFF_GCX, OFF_GCX_GEN, OFF_GRP, OFF_GV, OFF_INDEX, OFF_L0_HEAD, OFF_LG, OFF_N,
    OFF_NCHILD_CUR, OFF_POISON, OFF_PRUNE, OFF_RB, OFF_SNAP, OFF_STATS, SIFT_F2_PULL_MAX_CHILD,
    SIFT_GRAN_VEC_CURSOR_SIZE, STAT_AIO_BATCHES, STAT_AIO_BLOCKS, STAT_CHILD_CHUNKS,
    STAT_CHILD_DICT_GRANULES, STAT_CHILD_DICT_SPARSE, STAT_CHILD_STR_GRANULES,
    STAT_CHILD_STREAMS_SKIPPED, pf, pf_mut, pspec, pull_field, pull_spec, pull_stat_add,
};
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_f2_agg::scan::{PrefetchSpans, SIFT_COLTAG_JNULL, elem_kind_val, poison_parents_from_exc};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_bridge_stream::CSiftF2Pull;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftVec, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use sift_pg_agg_plan::plan::unnest::cursor::sift_unnest_int_cells;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::storage::abi::structs::{CSiftF2Rel, CSiftPartitionEntry, CSiftRowBuf};
use sift_pg_f2_storage::storage::part::pull_prune::sift_rs_f2_pull_prune_next;
use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS};
pub unsafe fn sift_f2_pull_child_ints(p: *mut c_void, g: c_int, c: c_int) {
    unsafe {
        let (gu, cu) = (g as usize, c as usize);
        let spec = pull_spec(p);
        let pc = opt_slice(spec.group, gu + 1)[gu].child[cu];
        let gr = &mut opt_slice_mut(pull_field::<*mut CPullGroup>(p, OFF_GRP), gu + 1)[gu];
        if pc.int_bits > 0 {
            gr.child_type[cu] = SVEC_I64;
        }
        if pc.int_bits > 0 || pc.null_raises {
            let poison = pull_field::<*mut u64>(p, OFF_POISON);
            sift_unnest_int_cells(
                ptr::from_ref(&gr.lay),
                c_int::from(pc.int_bits),
                pc.null_raises,
                gr.child_data[cu].cast(),
                gr.child_valid[cu],
                poison,
            );
        }
    }
}
pub unsafe fn sift_f2_pull_empty_children(p: *mut c_void, g: c_int) {
    unsafe {
        let gu = g as usize;
        let spec = pull_spec(p);
        let sg = &opt_slice(spec.group, gu + 1)[gu];
        let gr = &mut opt_slice_mut(pull_field::<*mut CPullGroup>(p, OFF_GRP), gu + 1)[gu];
        let gcx = pull_field::<*mut HostMemCtx>(p, OFF_GCX);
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
            gr.child_data[c] = host_alloc_in(gcx, VEC_PAD, VEC_ALIGN, true).cast();
            gr.child_valid[c] = host_alloc_in(gcx, size_of::<u64>(), 8, true).cast::<u64>();
        }
    }
}
unsafe fn decode_child_codes(p: *mut CSiftF2Pull, g: c_int, c: c_int) -> Result<bool, SiftError> {
    unsafe {
        let (gu, cu) = (g as usize, c as usize);
        let leaf = opt_slice(pspec(p).group, gu + 1)[gu].child[cu].leaf;
        if !child_can_dict(p, leaf) {
            return Ok(false);
        }
        let gr = &mut opt_slice_mut(pf::<*mut CPullGroup>(p, OFF_GRP), gu + 1)[gu];
        let (gcx, gcx_gen) = (pf::<*mut HostMemCtx>(p, OFF_GCX), pf::<u64>(p, OFF_GCX_GEN));
        let (n, mut run_elems) = (gr.n_elems, 0u32);
        if !gr.every_elem {
            for &run in opt_slice(gr.runs, gr.nruns.max(0) as usize) {
                run_elems = run_elems.saturating_add(run[1].saturating_sub(run[0]));
            }
        }
        let code_bytes = ((n as usize) * size_of::<u32>()).max(1) + VEC_PAD;
        let codes = host_alloc_in(gcx, code_bytes, VEC_ALIGN, true).cast::<u32>();
        let dict = host_alloc_in(ptr::null_mut(), size_of::<CSiftGranuleDict>(), 8, true)
            .cast::<CSiftGranuleDict>();
        if codes.is_null() || dict.is_null() {
            return Ok(false);
        }
        let vwords = (n as usize).div_ceil(64) + 1;
        let valid =
            host_alloc_in(ptr::null_mut(), vwords * size_of::<u64>(), 8, true).cast::<u64>();
        if valid.is_null() {
            return Ok(false);
        }
        let gv = p.byte_add(OFF_GV).cast();
        if !gr.every_elem && run_elems.saturating_mul(2) < n {
            if !call_eb(|eb| {
                sift_f2as_pg_gran_str_codes(gv, leaf, gr.runs, gr.nruns, codes, valid.cast(), dict, eb)
            })? {
                return Ok(false);
            }
            let dict_ref = &mut *dict;
            dict_ref.gcx_gen = gcx_gen;
            (gr.child_valid[cu], gr.child_data[cu], gr.child_dict[cu], gr.child_type[cu]) =
                (valid, codes.cast(), dict, SVEC_DICT32);
            pull_stat_add(p, STAT_CHILD_DICT_SPARSE, 1);
            return Ok(true);
        }
        let isnull = host_alloc_in(ptr::null_mut(), (n as usize).max(1), 1, false).cast::<bool>();
        if isnull.is_null() {
            return Ok(false);
        }
        if !call_eb(|eb| {
            sift_f2as_pg_gran_str_codes(gv, leaf, ptr::null(), 0, codes, isnull.cast(), dict, eb)
        })? {
            return Ok(false);
        }
        let dict_ref = &mut *dict;
        dict_ref.gcx_gen = gcx_gen;
        let valid_sl = opt_slice_mut(valid, vwords);
        for (e, &is_null) in opt_slice(isnull, n as usize).iter().enumerate() {
            if !is_null {
                valid_sl[e >> 6] |= 1u64 << (e & 63);
            }
        }
        (gr.child_valid[cu], gr.child_data[cu], gr.child_dict[cu], gr.child_type[cu]) =
            (valid, codes.cast(), dict, SVEC_DICT32);
        Ok(true)
    }
}
unsafe fn decode_child_vec(
    p: *mut CSiftF2Pull,
    g: c_int,
    c: c_int,
    vtype: u32,
) -> Result<(), SiftError> {
    unsafe {
        let (gu, cu) = (g as usize, c as usize);
        let child_spec = opt_slice(pspec(p).group, gu + 1)[gu].child[cu];
        let grp_arr = pf::<*mut CPullGroup>(p, OFF_GRP);
        let es = crate::sink::slice::vec_cell_size(vtype);
        let (n, nruns, runs, lay) = {
            let gr = &mut opt_slice_mut(grp_arr, gu + 1)[gu];
            let n = gr.n_elems as usize;
            let vwords = n.div_ceil(64) + 1;
            let tmp_data = host_alloc_in(ptr::null_mut(), VEC_LEN * es + VEC_PAD, VEC_ALIGN, false);
            let out_data = host_alloc_in(ptr::null_mut(), n * es + VEC_PAD, VEC_ALIGN, false);
            let out_valid =
                host_alloc_in(ptr::null_mut(), vwords * size_of::<u64>(), 8, true).cast::<u64>();
            if tmp_data.is_null() || out_data.is_null() || out_valid.is_null() {
                return Ok(());
            }
            gr.child_data[cu] = out_data.cast();
            gr.child_valid[cu] = out_valid;
            gr.child_type[cu] = vtype;
            (n, gr.nruns, gr.runs, (gr.lay, tmp_data, out_data, out_valid, vwords))
        };
        let (lay, tmp_data, out_data, out_valid, vwords) = lay;
        let zero_cells = |from: usize, to: usize, pad: usize| {
            opt_slice_mut(
                out_data.add(from * es),
                to.saturating_sub(from) * es + pad,
            )
            .fill(0);
        };
        let mut filled = 0usize;
        let mut tv = [0u64; VEC_WORDS];
        let mut tmp = CSiftVec {
            data: tmp_data.cast(),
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
        if nruns > 0 {
            let ncur_ptr = pf_mut::<c_int>(p, OFF_NCHILD_CUR);
            let cur_idx = *ncur_ptr;
            *ncur_ptr = cur_idx + 1;
            let ccur = pf::<*mut u8>(p, OFF_CHILD_CUR)
                .add((cur_idx as usize) * SIFT_GRAN_VEC_CURSOR_SIZE)
                .cast();
            let gv = p.byte_add(OFF_GV).cast();
            call_eb(|eb| {
                sift_f2as_pg_vec_cursor_open(gv, ptr::null_mut(), child_spec.leaf, vtype, ccur, false, eb);
            })?;
            let (p_n, p_poison) = (pf::<u32>(p, OFF_N), pf::<*mut u64>(p, OFF_POISON));
            let pwords = (p_n as usize).div_ceil(64) + 1;
            let valid_sl = opt_slice_mut(out_valid, vwords);
            for (k, &run) in opt_slice(runs, nruns as usize).iter().enumerate() {
                zero_cells(filled, run[0] as usize, 0);
                filled = filled.max(run[1] as usize);
                for at in (run[0]..run[1]).step_by(VEC_LEN) {
                    let cnt = (run[1] - at).min(VEC_LEN as u32) as u16;
                    let mut exc_mask = ptr::null();
                    call_eb(|eb| {
                        sift_f2as_pg_vec_cursor_decode(ccur, at, cnt, &mut tmp, &mut exc_mask, ptr::null_mut(), eb);
                    })?;
                    if !exc_mask.is_null() && k == 0 && at == run[0] {
                        let offs = opt_slice(lay.offsets, (lay.n_parents as usize) + 1);
                        let em = opt_slice(exc_mask, n.div_ceil(64));
                        let pm = opt_slice_mut(p_poison, pwords);
                        poison_parents_from_exc(offs, lay.n_parents, em, n as u32, pm);
                    }
                    sift_pg_base::guard::copy_opt(
                        tmp.data.cast::<u8>(),
                        out_data.add((at as usize) * es),
                        usize::from(cnt) * es,
                    );
                    for i in 0..usize::from(cnt) {
                        let is_ok = tmp.all_valid || ((tv[i >> 6] >> (i & 63)) & 1) != 0;
                        if is_ok {
                            let dst_i = (at as usize) + i;
                            valid_sl[dst_i >> 6] |= 1u64 << (dst_i & 63);
                        }
                    }
                }
            }
        }
        zero_cells(filled, n, VEC_PAD);
        sift_f2_pull_child_ints(p.cast(), g, c);
        Ok(())
    }
}
unsafe fn decode_child_kinds(p: *mut CSiftF2Pull, g: c_int, c: c_int) -> Result<(), SiftError> {
    unsafe {
        let (gu, cu) = (g as usize, c as usize);
        let sg = &opt_slice(pspec(p).group, gu + 1)[gu];
        let gr = &mut opt_slice_mut(pf::<*mut CPullGroup>(p, OFF_GRP), gu + 1)[gu];
        let n = gr.n_elems as usize;
        let leaf = sg.child[cu].leaf;
        let mut value: *const u64 = ptr::null();
        for v in 0..cu {
            if sg.child[v].leaf == leaf && !sg.child[v].kind {
                value = gr.child_valid[v];
            }
        }
        if value.is_null() {
            return Ok(());
        }
        let kind = host_alloc_in(
            ptr::null_mut(),
            (n * size_of::<i64>()).max(1) + VEC_PAD,
            VEC_ALIGN,
            true,
        )
        .cast::<i64>();
        let tag = host_alloc_in(ptr::null_mut(), n.max(1), 1, false);
        if kind.is_null() || tag.is_null() {
            return Ok(());
        }
        let gv = p.byte_add(OFF_GV).cast();
        call_eb(|eb| sift_f2as_pg_gran_read(gv, leaf, 2, tag.cast(), ptr::null_mut(), 0, eb))?;
        let (val_sl, tag_sl, kind_sl) = (
            opt_slice(value, n.div_ceil(64)),
            opt_slice(tag, n),
            opt_slice_mut(kind, n),
        );
        for e in 0..n {
            let is_val = ((val_sl[e >> 6] >> (e & 63)) & 1) != 0;
            kind_sl[e] = elem_kind_val(!is_val, tag_sl[e], SIFT_COLTAG_JNULL);
        }
        let words = n.div_ceil(64);
        let valid = host_alloc_in(
            ptr::null_mut(),
            (words + 1) * size_of::<u64>(),
            VEC_ALIGN,
            true,
        )
        .cast::<u64>();
        if !valid.is_null() && words > 0 {
            opt_slice_mut(valid.cast::<u8>(), words * size_of::<u64>()).fill(0xff);
        }
        gr.child_data[cu] = kind.cast();
        gr.child_valid[cu] = valid;
        gr.child_type[cu] = SVEC_I64;
        Ok(())
    }
}
pub(crate) unsafe fn pull_decode_children_impl(
    p: *mut CSiftF2Pull,
    g: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let gu = g as usize;
        let sg = &opt_slice(pspec(p).group, gu + 1)[gu];
        let grp_arr = pf::<*mut CPullGroup>(p, OFF_GRP);
        for c in 0..sg.nchild.max(0) {
            let cu = c as usize;
            let dict = sg.child[cu].vec_type == SVEC_DICT32;
            let n_elems = {
                let gr = &mut opt_slice_mut(grp_arr, gu + 1)[gu];
                gr.child_dict[cu] = ptr::null_mut();
                gr.n_elems
            };
            if n_elems == 0 {
                sift_f2_pull_empty_children(p.cast(), g);
                return Ok(());
            } else if sg.child[cu].kind {
                decode_child_kinds(p, g, c)?;
            } else if dict && decode_child_codes(p, g, c)? {
                pull_stat_add(p, STAT_CHILD_DICT_GRANULES, 1);
            } else {
                let vt = if dict {
                    SVEC_STRVIEW
                } else {
                    sg.child[cu].vec_type
                };
                decode_child_vec(p, g, c, vt)?;
                if dict {
                    pull_stat_add(p, STAT_CHILD_STR_GRANULES, 1);
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn pull_decode_groups_impl(p: *mut CSiftF2Pull) -> Result<(), SiftError> {
    unsafe {
        let spec = pspec(p);
        let ngroups = spec.ngroups.max(0) as usize;
        let groups = opt_slice(spec.group, ngroups);
        let (grp_arr, chunks, p_n) = (
            pf::<*mut CPullGroup>(p, OFF_GRP),
            pf::<*mut c_int>(p, OFF_CHUNKS),
            pf::<u32>(p, OFF_N),
        );
        let chunks_mu: *mut MaybeUninit<c_int> = chunks.cast();
        let chunks_sl = opt_slice_mut(chunks_mu, ngroups * SIFT_F2_PULL_MAX_CHILD);
        let mut nc = 0i32;
        for (gr, sg) in opt_slice(grp_arr, ngroups).iter().zip(groups) {
            if gr.has_layout && sg.image == 0 && gr.n_elems > 0 && gr.nruns > 0 {
                for c in 0..sg.nchild.max(0) as usize {
                    chunks_sl[nc as usize].write(sg.child[c].leaf + 1);
                    nc += 1;
                }
            }
        }
        if nc > 0 {
            let index = pf::<*mut HostRel>(p, OFF_INDEX);
            let lg = p.byte_add(OFF_LG).cast::<CSiftLazyGranule>();
            call_eb(|eb| sift_f2as_pg_lazy_gran_load(index, lg, chunks, nc, eb))?;
        }
        for (gu, sg) in groups.iter().enumerate() {
            let g = gu as c_int;
            let (has_layout, n_elems, nruns) = {
                let gr = &opt_slice(grp_arr, ngroups)[gu];
                (gr.has_layout, gr.n_elems, gr.nruns)
            };
            if has_layout && sg.image == 0 && n_elems > 0 && nruns == 0 && sg.nchild > 0 {
                pull_stat_add(p, STAT_CHILD_STREAMS_SKIPPED, 1);
                let offs = host_alloc_in(
                    ptr::null_mut(),
                    ((p_n as usize) + 1) * size_of::<u32>(),
                    4,
                    true,
                )
                .cast::<u32>();
                let gr = &mut opt_slice_mut(grp_arr, ngroups)[gu];
                gr.lay = CSiftArrayLayout {
                    n_parents: p_n,
                    n_elems: 0,
                    block_elem_off: ptr::null(),
                    lengths: ptr::null(),
                    offsets: offs,
                };
                gr.n_elems = 0;
                sift_f2_pull_empty_children(p.cast(), g);
            } else {
                if n_elems > 0 {
                    pull_stat_add(p, STAT_CHILD_CHUNKS, i64::from(sg.nchild));
                }
                if has_layout && sg.image == 0 {
                    pull_decode_children_impl(p, g)?;
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn pull_read_slab_impl(
    p: *mut CSiftF2Pull,
    f: &CSiftF2Rel,
) -> Result<bool, SiftError> {
    unsafe {
        let ncols = f.ncols.max(1) as usize;
        let mut want = vec![false; ncols];
        crate::sink::patch::mark_spec_col_mask_leaves(p, &mut want);
        let (index, e, l0_head, snap) = (
            pf::<*mut HostRel>(p, OFF_INDEX),
            &*pf::<*const CSiftPartitionEntry>(p, OFF_E),
            pf::<u32>(p, OFF_L0_HEAD),
            pf::<*mut HostSnap>(p, OFF_SNAP),
        );
        let rb_ptr = pf_mut::<*mut CSiftRowBuf>(p, OFF_RB);
        call_eb(|eb| {
            sift_f2as_pg_l0_slab_read(
                index,
                e.part_id,
                ptr::null(),
                l0_head,
                rb_ptr,
                &f.spec,
                snap,
                want.as_ptr(),
                false,
                eb,
            )
        })
    }
}
/* ---- ext_ahead.c ---- */
pub(crate) unsafe fn sift_f2_pull_ahead_reset(p: *mut CSiftF2Pull) {
    if p.is_null() {
        return;
    }
    unsafe {
        *pf_mut::<c_int>(p, OFF_AHEAD_N) = 0;
        *pf_mut::<c_int>(p, OFF_AHEAD_AT) = 0;
    }
}
pub(crate) unsafe fn pull_next_granule_impl(p: *mut CSiftF2Pull) -> Result<bool, SiftError> {
    unsafe {
        let mut ahead_n = pf::<c_int>(p, OFF_AHEAD_N);
        let mut ahead_at = pf::<c_int>(p, OFF_AHEAD_AT);
        let ahead_arr = pf_mut::<u32>(p, OFF_AHEAD);
        let spec = pspec(p);
        let (prune, stats) = (p.byte_add(OFF_PRUNE), p.byte_add(OFF_STATS));
        if ahead_at == ahead_n {
            ahead_at = 0;
            ahead_n = 0;
            *pf_mut::<c_int>(p, OFF_AHEAD_AT) = 0;
            *pf_mut::<c_int>(p, OFF_AHEAD_N) = 0;
            let mut g = 0u32;
            loop {
                if ahead_n >= (SIFT_PF_WINDOW_GRANULES as i32) {
                    break;
                }
                let mut has_next = false;
                sift_rs_f2_pull_prune_next(prune.cast(), &mut g, stats.cast(), &mut has_next)?;
                if !has_next {
                    break;
                }
                if !pull_granule_answered(p, g)? {
                    let idx = ahead_n as usize;
                    opt_slice_mut(ahead_arr, SIFT_PF_WINDOW_GRANULES)[idx] = g;
                    ahead_n = (idx + 1) as i32;
                    *pf_mut::<c_int>(p, OFF_AHEAD_N) = ahead_n;
                }
                if !spec.gran_bail.is_null() && *spec.gran_bail {
                    return Ok(false);
                }
            }
            if spec.gran_flush.is_some() {
                call_eb(|eb| sift_f2as_pg_call_void_cb(spec.gran_flush, spec.gran_arg, eb))?;
            }
            if !spec.gran_bail.is_null() && *spec.gran_bail {
                return Ok(false);
            }
            if ahead_n == 0 {
                return Ok(false);
            }
            let mut spans = PrefetchSpans::<SIFT_PF_WINDOW_GRANULES>::new();
            for &gran in opt_slice(ahead_arr, ahead_n as usize) {
                spans.push(gran);
            }
            let pf_blks = pull_read_ahead_prefetch(p, spans.spans.as_ptr(), spans.len as i32)?;
            if pf_blks > 0 {
                pull_stat_add(p, STAT_AIO_BATCHES, 1);
                pull_stat_add(p, STAT_AIO_BLOCKS, pf_blks as i64);
            }
        }
        let idx = ahead_at as usize;
        *pf_mut::<c_int>(p, OFF_AHEAD_AT) = (idx + 1) as i32;
        *pf_mut::<u32>(p, OFF_G) = opt_slice(ahead_arr, SIFT_PF_WINDOW_GRANULES)[idx];
        Ok(true)
    }
}

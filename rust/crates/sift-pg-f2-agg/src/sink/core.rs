use crate::common::{
    call_eb, err_status, finish_out, host_alloc_in, result_to_status, sift_host_pg_mcxt_reset,
};
use crate::leaf::pg::{
    RELKIND_INDEX, sift_f2agg_mcxt_create, sift_f2as_pg_err_raise, sift_f2as_pg_rel_kind,
    sift_f2as_pg_xid_cache_init, sift_r3_pg_cache_delete_context,
};
use crate::sink::child::sift_f2_pull_empty_children;
use crate::sink::patch::{pull_close_cursors, pull_index_begin, pull_release_pin, pull_unit_impl};
use crate::sink::slice::{
    CPullGroup, CSiftArrayLayout, CSiftF2ElemStream, CSiftF2PullHost, CSiftF2PullSpec, OFF_BOOLS,
    OFF_CHILD_CUR, OFF_CHUNKS, OFF_CUR, OFF_CUR_ON, OFF_CX, OFF_ECX, OFF_ES, OFF_GCX, OFF_GCX_GEN,
    OFF_GRP, OFF_INDEX, OFF_KINDS, OFF_MASKS, OFF_MBITS, OFF_MCUR, OFF_MCUR_ON, OFF_N, OFF_NAN,
    OFF_PCX, OFF_POISON, OFF_SNAP, OFF_STATS, OFF_TBL, OFF_VALID, OFF_VEC, OFF_XC, OFF_XTAG,
    SIFT_F2_PULL_MAX_CHILD, SIFT_F2_PULL_SIZE, SIFT_GRAN_VEC_CURSOR_SIZE, pull_field,
    pull_field_mut, pull_spec, pull_spec_mut_ptr,
};
use crate::sink::table::{pull_table_begin_impl, pull_table_end_impl};
use crate::source::small::CSiftVexprMaskIn;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::f2_proj::SIFT_CELL_INT;
use sift_pg_agg_exec::{CSiftVec, SVEC_STRVIEW};
use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS};
static LAST_GCX_GEN: AtomicU64 = AtomicU64::new(0);
static INDEX_HOST: CSiftF2PullHost = CSiftF2PullHost {
    advance: None,
    fill_slice: None,
    payload: None,
    end: None,
    visible: false,
};
unsafe fn dup_host_array<T>(
    cx: *mut HostMemCtx,
    src: *const T,
    count: c_int,
    align: usize,
) -> *mut T {
    if count <= 0 {
        return ptr::null_mut();
    }
    let n = count as usize;
    unsafe {
        let dst = host_alloc_in(cx, n * size_of::<T>(), align, false).cast::<T>();
        sift_pg_base::guard::copy_opt(src, dst, n);
        dst
    }
}
unsafe fn alloc_pull_field<T>(
    p: *mut c_void,
    off: usize,
    cx: *mut HostMemCtx,
    n: usize,
    align: usize,
    zero: bool,
) {
    unsafe {
        *pull_field_mut::<*mut T>(p, off) =
            host_alloc_in(cx, n * size_of::<T>(), align, zero).cast::<T>();
    }
}
unsafe fn pull_new(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    spec_in: &CSiftF2PullSpec,
) -> Result<*mut c_void, sift_host::SiftError> {
    unsafe {
        let cx =
            call_eb(|eb| sift_f2agg_mcxt_create(ptr::null_mut(), c"sift f2 pull".as_ptr(), eb))?;
        if cx.is_null() {
            return Ok(ptr::null_mut());
        }
        let p = host_alloc_in(cx, SIFT_F2_PULL_SIZE, 8, true).cast::<u8>();
        if p.is_null() {
            return Ok(ptr::null_mut());
        }
        let sp_in = *spec_in;
        let nc = sp_in.ncols.max(1) as usize;
        let nm = sp_in.nmasks.max(1) as usize;
        let ng = sp_in.ngroups.max(1) as usize;
        let nchunks = 2
            + (sp_in.ngroups.max(0) as usize)
            + (sp_in.ncols.max(0) as usize)
            + (sp_in.nmasks.max(0) as usize)
            + (sp_in.ngroups.max(0) as usize) * SIFT_F2_PULL_MAX_CHILD;
        *pull_field_mut::<*mut c_void>(p.cast(), OFF_INDEX) = rel.cast();
        *pull_field_mut::<*mut sift_abi::HostSnap>(p.cast(), OFF_SNAP) = snap;
        sift_f2as_pg_xid_cache_init(p.byte_add(OFF_XC).cast(), snap);
        let sp = &mut *pull_spec_mut_ptr(p.cast());
        *sp = sp_in;
        sp.col = dup_host_array(cx, sp_in.col, sp_in.ncols, 8);
        sp.mask = dup_host_array(cx, sp_in.mask, sp_in.nmasks, 4);
        sp.group = dup_host_array(cx, sp_in.group, sp_in.ngroups, 8);
        alloc_pull_field::<CPullGroup>(p.cast(), OFF_GRP, cx, ng, 8, true);
        *pull_field_mut::<*mut u8>(p.cast(), OFF_CUR) =
            host_alloc_in(cx, nc * SIFT_GRAN_VEC_CURSOR_SIZE, 8, true);
        alloc_pull_field::<bool>(p.cast(), OFF_CUR_ON, cx, nc, 1, true);
        *pull_field_mut::<*mut u8>(p.cast(), OFF_CHILD_CUR) = host_alloc_in(
            cx,
            ng * SIFT_F2_PULL_MAX_CHILD * SIFT_GRAN_VEC_CURSOR_SIZE,
            8,
            true,
        );
        alloc_pull_field::<CSiftVec>(p.cast(), OFF_VEC, cx, nc, 8, true);
        alloc_pull_field::<*mut u64>(p.cast(), OFF_VALID, cx, nc, 8, true);
        alloc_pull_field::<*mut u64>(p.cast(), OFF_NAN, cx, nc, 8, true);
        alloc_pull_field::<*mut i64>(p.cast(), OFF_BOOLS, cx, nc, 8, true);
        alloc_pull_field::<CSiftVexprMaskIn>(p.cast(), OFF_MASKS, cx, nm, 8, true);
        alloc_pull_field::<*mut u64>(p.cast(), OFF_MBITS, cx, nm, 8, true);
        *pull_field_mut::<*mut u8>(p.cast(), OFF_MCUR) =
            host_alloc_in(cx, nm * SIFT_GRAN_VEC_CURSOR_SIZE, 8, true);
        alloc_pull_field::<bool>(p.cast(), OFF_MCUR_ON, cx, nm, 1, true);
        alloc_pull_field::<CSiftF2ElemStream>(p.cast(), OFF_ES, cx, ng, 8, true);
        alloc_pull_field::<*mut u8>(p.cast(), OFF_XTAG, cx, nc, 8, true);
        alloc_pull_field::<c_int>(p.cast(), OFF_CHUNKS, cx, nchunks, 4, false);
        *pull_field_mut::<*mut HostMemCtx>(p.cast(), OFF_CX) = cx;
        for (off, name) in [
            (OFF_ECX, c"sift f2 pull partition"),
            (OFF_PCX, c"sift f2 pull part"),
            (OFF_GCX, c"sift f2 pull granule"),
        ] {
            let child = call_eb(|eb| sift_f2agg_mcxt_create(cx, name.as_ptr(), eb))?;
            *pull_field_mut::<*mut HostMemCtx>(p.cast(), off) = child;
        }
        Ok(p.cast())
    }
}
unsafe fn pull_vectors(p: *mut c_void) {
    unsafe {
        let cx = pull_field::<*mut HostMemCtx>(p, OFF_CX);
        let spec = pull_spec(p);
        let (vec_arr, valid_arr, nan_arr, bools_arr) = (
            pull_field::<*mut CSiftVec>(p, OFF_VEC),
            pull_field::<*mut *mut u64>(p, OFF_VALID),
            pull_field::<*mut *mut u64>(p, OFF_NAN),
            pull_field::<*mut *mut i64>(p, OFF_BOOLS),
        );
        let (kinds, mbits_arr) = (
            pull_field::<*const u32>(p, OFF_KINDS),
            pull_field::<*mut *mut u64>(p, OFF_MBITS),
        );
        for (i, &cs) in sift_pg_base::guard::opt_slice(spec.col, spec.ncols.max(0) as usize)
            .iter()
            .enumerate()
        {
            let es = crate::sink::slice::vec_cell_size(cs.vec_type);
            let data = host_alloc_in(cx, VEC_LEN * es + VEC_PAD, VEC_ALIGN, false);
            let val = host_alloc_in(cx, VEC_WORDS * size_of::<u64>(), 8, true).cast::<u64>();
            *valid_arr.add(i) = val;
            *vec_arr.add(i) = CSiftVec {
                data: data.cast(),
                valid: val,
                nan: ptr::null(),
                len: 0,
                all_valid: false,
                dense: false,
                sel: ptr::null_mut(),
                r#type: cs.vec_type,
                scale: cs.scale,
                dict: ptr::null(),
                typid: 0,
                typlen: 0,
                typbyval: false,
            };
            if cs.nan {
                *nan_arr.add(i) =
                    host_alloc_in(cx, VEC_WORDS * size_of::<u64>(), 8, true).cast::<u64>();
            }
            if cs.vec_type == SVEC_STRVIEW
                && !cs.jtype
                && *kinds.add(cs.leaf as usize) == SIFT_CELL_INT
            {
                *bools_arr.add(i) =
                    host_alloc_in(cx, VEC_LEN * size_of::<i64>() + VEC_PAD, VEC_ALIGN, false)
                        .cast::<i64>();
            }
        }
        for m in 0..spec.nmasks.max(0) as usize {
            *mbits_arr.add(m) =
                host_alloc_in(cx, VEC_WORDS * size_of::<u64>(), 8, true).cast::<u64>();
        }
    }
}
pub unsafe fn sift_r3_rs_pull_begin(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    spec: *const CSiftF2PullSpec,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<*mut c_void, sift_host::SiftError> {
            let p = pull_new(rel, snap, &*spec)?;
            if p.is_null() {
                return Ok(ptr::null_mut());
            }
            let cx = pull_field::<*mut HostMemCtx>(p, OFF_CX);
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let init_res = if sift_f2as_pg_rel_kind(rel) == RELKIND_INDEX as core::ffi::c_char {
                pull_index_begin(p, &INDEX_HOST, false, ptr::null())
            } else {
                pull_table_begin_impl(p)
            };
            drop(_old_mcxt);
            init_res?;
            pull_vectors(p);
            Ok(p)
        })();
        match res {
            Ok(p) => finish_out(out, err, p),
            Err(e) => result_to_status(err, Err(e)),
        }
    }
}
pub unsafe fn sift_r3_rs_pull_begin_units(
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    spec: *const CSiftF2PullSpec,
    staged: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<*mut c_void, sift_host::SiftError> {
            let p = pull_new(index, snap, &*spec)?;
            if p.is_null() {
                return Ok(ptr::null_mut());
            }
            let cx = pull_field::<*mut HostMemCtx>(p, OFF_CX);
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let init_res = pull_index_begin(p, &INDEX_HOST, true, staged);
            drop(_old_mcxt);
            init_res?;
            pull_vectors(p);
            Ok(p)
        })();
        match res {
            Ok(p) => finish_out(out, err, p),
            Err(e) => result_to_status(err, Err(e)),
        }
    }
}
pub unsafe fn sift_f2_pull_stats(p: *const c_void) -> *const c_void {
    if p.is_null() {
        return ptr::null();
    }
    unsafe { p.byte_add(OFF_STATS) }
}
pub unsafe fn sift_r3_rs_pull_end(p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        if p.is_null() {
            return err_status(err);
        }
        let cx = pull_field::<*mut HostMemCtx>(p, OFF_CX);
        if let Err(e) = pull_close_cursors(p) {
            let _ = result_to_status(err, Err(e));
        }
        if let Err(e) = pull_release_pin(p) {
            let _ = result_to_status(err, Err(e));
        }
        if !pull_field::<*mut c_void>(p, OFF_TBL).is_null() {
            if let Err(e) = pull_table_end_impl(p) {
                let _ = result_to_status(err, Err(e));
            }
        }
        sift_r3_pg_cache_delete_context(cx, err);
        err_status(err)
    }
}
pub unsafe fn sift_r3_rs_pull_unit(
    p: *mut c_void,
    ref_p: *const c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { result_to_status(err, pull_unit_impl(p, &*ref_p.cast(), first, n)) }
}
unsafe fn poison_granule(p: *mut c_void) {
    unsafe {
        let n = (pull_field::<u32>(p, OFF_N)) as usize;
        let poison = pull_field::<*mut u64>(p, OFF_POISON);
        let words = n.div_ceil(64);
        if !poison.is_null() && words > 0 {
            sift_pg_base::guard::opt_slice_mut(poison.cast::<u8>(), words * size_of::<u64>())
                .fill(0xff);
        }
    }
}
pub(crate) unsafe fn pull_reset_granule_impl(p: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe {
        pull_close_cursors(p)?;
        let gcx = pull_field::<*mut HostMemCtx>(p, OFF_GCX);
        sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(gcx, eb))?;
        let gcx_gen = LAST_GCX_GEN.fetch_add(1, Ordering::Relaxed) + 1;
        *pull_field_mut::<u64>(p, OFF_GCX_GEN) = gcx_gen;
        let spec = pull_spec(p);
        let ng = spec.ngroups.max(1) as usize;
        let nc = spec.ncols.max(1) as usize;
        unsafe fn zero_slice<T>(p: *mut T, n: usize) {
            unsafe {
                sift_pg_base::guard::opt_slice_mut(p.cast::<u8>(), n * size_of::<T>()).fill(0)
            };
        }
        zero_slice(pull_field::<*mut CPullGroup>(p, OFF_GRP), ng);
        zero_slice(pull_field::<*mut CSiftF2ElemStream>(p, OFF_ES), ng);
        zero_slice(pull_field::<*mut *mut u8>(p, OFF_XTAG), nc);
        let vec_arr = pull_field::<*mut CSiftVec>(p, OFF_VEC);
        for i in 0..spec.ncols.max(0) as usize {
            (*vec_arr.add(i)).dict = ptr::null();
        }
        Ok(())
    }
}
pub(crate) unsafe fn zero_layout(p: *mut c_void) -> CSiftArrayLayout {
    unsafe {
        let (gcx, n) = (
            pull_field::<*mut HostMemCtx>(p, OFF_GCX),
            pull_field::<u32>(p, OFF_N),
        );
        let zeros =
            host_alloc_in(gcx, ((n as usize) + 2) * size_of::<u32>(), 4, true).cast::<u32>();
        CSiftArrayLayout {
            n_parents: n,
            n_elems: 0,
            block_elem_off: zeros,
            lengths: zeros,
            offsets: zeros,
        }
    }
}
pub(crate) unsafe fn pull_no_layout_impl(p: *mut c_void, g: c_int) {
    unsafe {
        let gu = g as usize;
        let grp_arr = pull_field::<*mut CPullGroup>(p, OFF_GRP);
        let gr = &mut *grp_arr.add(gu);
        let gcx = pull_field::<*mut HostMemCtx>(p, OFF_GCX);
        let n = (pull_field::<u32>(p, OFF_N)) as usize;
        gr.has_layout = false;
        gr.lay = zero_layout(p);
        gr.n_elems = 0;
        gr.doc_valid =
            (host_alloc_in(gcx, (n.div_ceil(64) + 1) * size_of::<u64>(), 8, true)).cast::<u64>();
        sift_f2_pull_empty_children(p, g);
        poison_granule(p);
    }
}
pub(crate) unsafe fn pull_unholdable_impl(p: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ngroups = pull_spec(p).ngroups;
        if ngroups == 0 {
            return call_eb(|eb| {
                sift_f2as_pg_err_raise(
                    0,
                    ptr::null_mut(),
                    0,
                    c"a column of the index holds a value its vector cannot".as_ptr(),
                    c"Read the column through a scan that decodes exceptions.".as_ptr(),
                    eb,
                );
            });
        }
        poison_granule(p);
        Ok(())
    }
}

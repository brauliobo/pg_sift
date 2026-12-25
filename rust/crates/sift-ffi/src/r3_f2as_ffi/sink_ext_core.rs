//! C-ABI FFI cutover for `src/col/f2/sink/ext.c` (`col/f2/sink/ext.h`, `ext_int.h`):
//! Pull lifecycle (`begin`, `begin_units`, `unit`, `next`, `payload`, `stats`, `end`),
//! granule/slab/part/partition iteration, live/poison bitmap orchestration, and slice framing.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::HostMemCtx;
use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS};

use crate::agg_exec_f2_ffi::f2_proj::SIFT_CELL_INT;
use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_STRVIEW};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::r3_f2as_ffi::agg_small::CSiftVexprMaskIn;
use crate::r3_f2as_ffi::pg_leaf::{
    RELKIND_INDEX, sift_f2agg_mcxt_create, sift_f2as_pg_err_raise, sift_f2as_pg_rel_kind,
    sift_f2as_pg_xid_cache_init, sift_r3_pg_cache_delete_context, sift_r3_pg_mcxt_switch,
};
use crate::r3_f2as_ffi::sink_ext_child::sift_f2_pull_empty_children;
use crate::r3_f2as_ffi::sink_ext_patch::{
    pull_close_cursors, pull_index_begin, pull_release_pin, pull_unit_impl,
};
use crate::r3_f2as_ffi::sink_ext_slice::{
    CPullGroup, CSiftArrayLayout, CSiftF2ElemStream, CSiftF2PullHost, CSiftF2PullSpec, OFF_BOOLS,
    OFF_CHILD_CUR, OFF_CHUNKS, OFF_CUR, OFF_CUR_ON, OFF_CX, OFF_ECX, OFF_ES, OFF_GCX, OFF_GCX_GEN,
    OFF_GRP, OFF_INDEX, OFF_KINDS, OFF_MASKS, OFF_MBITS, OFF_MCUR, OFF_MCUR_ON, OFF_N, OFF_NAN,
    OFF_PCX, OFF_POISON, OFF_SNAP, OFF_STATS, OFF_TBL, OFF_VALID, OFF_VEC, OFF_XTAG,
    SIFT_F2_PULL_MAX_CHILD, SIFT_F2_PULL_SIZE, SIFT_GRAN_VEC_CURSOR_SIZE, pull_field,
    pull_field_mut, pull_spec, pull_spec_mut_ptr,
};
use crate::r3_f2as_ffi::sink_ext_table::{pull_table_begin_impl, pull_table_end_impl};
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out, sift_host_pg_mcxt_reset};
use sift_abi::{SiftErrBuf, SiftStatus};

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
    // SAFETY: allocates `n` elements in `cx` and copies from valid `src`.
    unsafe {
        let dst = host_alloc_in(cx, n * size_of::<T>(), align, false).cast::<T>();
        ptr::copy_nonoverlapping(src, dst, n);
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
    // SAFETY: allocates `n` elements in `cx` and stores pointer into `p + off`.
    unsafe {
        *pull_field_mut::<*mut T>(p, off) =
            host_alloc_in(cx, n * size_of::<T>(), align, zero).cast::<T>();
    }
}

unsafe fn pull_new(
    rel: *mut c_void,
    snap: *mut c_void,
    spec_in: *const CSiftF2PullSpec,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: creates root pull memory context.
    let cx = unsafe { sift_f2agg_mcxt_create(ptr::null_mut(), c"sift f2 pull".as_ptr(), err) };
    if err_failed(err) || cx.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: allocates zeroed `SiftF2Pull` in `cx`.
    let p = unsafe { host_alloc_in(cx, SIFT_F2_PULL_SIZE, 8, true) };
    if p.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `spec_in` is valid.
    let sp_in = unsafe { *spec_in };
    let nc = sp_in.ncols.max(1) as usize;
    let nm = sp_in.nmasks.max(1) as usize;
    let ng = sp_in.ngroups.max(1) as usize;
    let nchunks = 2
        + (sp_in.ngroups.max(0) as usize)
        + (sp_in.ncols.max(0) as usize)
        + (sp_in.nmasks.max(0) as usize)
        + (sp_in.ngroups.max(0) as usize) * SIFT_F2_PULL_MAX_CHILD;

    // SAFETY: initializes `index`, `snap`, `xc`, and copies `spec`.
    unsafe {
        *pull_field_mut::<*mut c_void>(p, OFF_INDEX) = rel;
        *pull_field_mut::<*mut c_void>(p, OFF_SNAP) = snap;
        sift_f2as_pg_xid_cache_init(p.cast::<u8>().add(48).cast(), snap);
        let sp = &mut *pull_spec_mut_ptr(p);
        *sp = sp_in;
        sp.col = dup_host_array(cx, sp_in.col, sp_in.ncols, 8);
        sp.mask = dup_host_array(cx, sp_in.mask, sp_in.nmasks, 4);
        sp.group = dup_host_array(cx, sp_in.group, sp_in.ngroups, 8);
        alloc_pull_field::<CPullGroup>(p, OFF_GRP, cx, ng, 8, true);
        *pull_field_mut::<*mut c_void>(p, OFF_CUR) =
            host_alloc_in(cx, nc * SIFT_GRAN_VEC_CURSOR_SIZE, 8, true);
        alloc_pull_field::<bool>(p, OFF_CUR_ON, cx, nc, 1, true);
        *pull_field_mut::<*mut c_void>(p, OFF_CHILD_CUR) = host_alloc_in(
            cx,
            ng * SIFT_F2_PULL_MAX_CHILD * SIFT_GRAN_VEC_CURSOR_SIZE,
            8,
            true,
        );
        alloc_pull_field::<CSiftVec>(p, OFF_VEC, cx, nc, 8, true);
        alloc_pull_field::<*mut u64>(p, OFF_VALID, cx, nc, 8, true);
        alloc_pull_field::<*mut u64>(p, OFF_NAN, cx, nc, 8, true);
        alloc_pull_field::<*mut i64>(p, OFF_BOOLS, cx, nc, 8, true);
        alloc_pull_field::<CSiftVexprMaskIn>(p, OFF_MASKS, cx, nm, 8, true);
        alloc_pull_field::<*mut u64>(p, OFF_MBITS, cx, nm, 8, true);
        *pull_field_mut::<*mut c_void>(p, OFF_MCUR) =
            host_alloc_in(cx, nm * SIFT_GRAN_VEC_CURSOR_SIZE, 8, true);
        alloc_pull_field::<bool>(p, OFF_MCUR_ON, cx, nm, 1, true);
        alloc_pull_field::<CSiftF2ElemStream>(p, OFF_ES, cx, ng, 8, true);
        alloc_pull_field::<*mut u8>(p, OFF_XTAG, cx, nc, 8, true);
        alloc_pull_field::<c_int>(p, OFF_CHUNKS, cx, nchunks, 4, false);
        *pull_field_mut::<*mut HostMemCtx>(p, OFF_CX) = cx;
    }

    for (off, name) in [
        (OFF_ECX, c"sift f2 pull partition"),
        (OFF_PCX, c"sift f2 pull part"),
        (OFF_GCX, c"sift f2 pull granule"),
    ] {
        // SAFETY: creates child memory context under `cx` and stores it in `p`.
        let child = unsafe { sift_f2agg_mcxt_create(cx, name.as_ptr(), err) };
        if err_failed(err) {
            return ptr::null_mut();
        }
        // SAFETY: `off` is a valid `HostMemCtx` pointer slot in `p`.
        unsafe { *pull_field_mut::<*mut HostMemCtx>(p, off) = child };
    }
    p
}

unsafe fn pull_vectors(p: *mut c_void) {
    // SAFETY: reads `cx`, `spec`, `vec`, `valid`, `nan`, `bools`, `kinds`, `mbits`.
    let cx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_CX) };
    // SAFETY: reads `spec`.
    let spec = unsafe { pull_spec(p) };
    // SAFETY: reads `vec`.
    let vec_arr = unsafe { pull_field::<*mut CSiftVec>(p, OFF_VEC) };
    // SAFETY: reads `valid`.
    let valid_arr = unsafe { pull_field::<*mut *mut u64>(p, OFF_VALID) };
    // SAFETY: reads `nan`.
    let nan_arr = unsafe { pull_field::<*mut *mut u64>(p, OFF_NAN) };
    // SAFETY: reads `bools`.
    let bools_arr = unsafe { pull_field::<*mut *mut i64>(p, OFF_BOOLS) };
    // SAFETY: reads `kinds`.
    let kinds = unsafe { pull_field::<*const u32>(p, OFF_KINDS) };
    // SAFETY: reads `mbits`.
    let mbits_arr = unsafe { pull_field::<*mut *mut u64>(p, OFF_MBITS) };

    for i in 0..spec.ncols.max(0) as usize {
        // SAFETY: `i < spec.ncols`.
        let cs = unsafe { *spec.col.add(i) };
        // SAFETY: reads cell width for `cs.vec_type`.
        let es = crate::r3_f2as_ffi::sink_ext_slice::vec_cell_size(cs.vec_type);
        // SAFETY: allocates aligned vector data and valid bitmap in `cx`.
        let data = unsafe { host_alloc_in(cx, VEC_LEN * es + VEC_PAD, VEC_ALIGN, false) };
        // SAFETY: allocates zeroed valid bitmap.
        let val = unsafe { host_alloc_in(cx, VEC_WORDS * size_of::<u64>(), 8, true) }.cast::<u64>();
        // SAFETY: populates `p->valid[i]` and `p->vec[i]`.
        unsafe {
            *valid_arr.add(i) = val;
            *vec_arr.add(i) = CSiftVec {
                data,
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
        }
        if cs.nan {
            // SAFETY: allocates zeroed NaN bitmap.
            unsafe {
                *nan_arr.add(i) =
                    host_alloc_in(cx, VEC_WORDS * size_of::<u64>(), 8, true).cast::<u64>();
            }
        }
        // SAFETY: checks whether string column comes from bool leaf (`SIFT_CELL_INT`).
        if cs.vec_type == SVEC_STRVIEW
            && !cs.jtype
            // SAFETY: `kinds.add` is valid and within bounds per caller contract.
            && unsafe { *kinds.add(cs.leaf as usize) } == SIFT_CELL_INT
        {
            // SAFETY: allocates aligned i64 scratch buffer for bool-to-text conversion.
            unsafe {
                *bools_arr.add(i) =
                    host_alloc_in(cx, VEC_LEN * size_of::<i64>() + VEC_PAD, VEC_ALIGN, false)
                        .cast::<i64>();
            }
        }
    }
    for m in 0..spec.nmasks.max(0) as usize {
        // SAFETY: allocates zeroed mask bitmap in `cx`.
        unsafe {
            *mbits_arr.add(m) =
                host_alloc_in(cx, VEC_WORDS * size_of::<u64>(), 8, true).cast::<u64>();
        }
    }
}

/// Rust worker behind `sift_f2_pull_begin` (`ext.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_pull_begin(
    rel: *mut c_void,
    snap: *mut c_void,
    spec: *const CSiftF2PullSpec,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: *mut c_void = 'body: {
        // SAFETY: allocates `SiftF2Pull` and child contexts.
        let p = unsafe { pull_new(rel, snap, spec, err) };
        if err_failed(err) || p.is_null() {
            break 'body ptr::null_mut();
        }
        // SAFETY: reads `p->cx` and switches into it.
        let cx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_CX) };
        // SAFETY: switches into `cx`.
        let old = unsafe { sift_r3_pg_mcxt_switch(cx) };
        // SAFETY: checks `rel->rd_rel->relkind == RELKIND_INDEX`.
        if unsafe { sift_f2as_pg_rel_kind(rel) == RELKIND_INDEX } {
            // SAFETY: initializes index pull state.
            unsafe { pull_index_begin(p, &INDEX_HOST, false, ptr::null(), err) };
        } else {
            // SAFETY: initializes `sift_table` pull state.
            unsafe { pull_table_begin_impl(p, err) };
        }
        // SAFETY: restores caller memory context.
        unsafe { sift_r3_pg_mcxt_switch(old) };
        if err_failed(err) {
            break 'body ptr::null_mut();
        }
        // SAFETY: allocates per-column vector buffers.
        unsafe { pull_vectors(p) };
        p
    };
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust worker behind `sift_f2_pull_begin_units` (`ext.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_pull_begin_units(
    index: *mut c_void,
    snap: *mut c_void,
    spec: *const CSiftF2PullSpec,
    staged: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: *mut c_void = 'body: {
        // SAFETY: allocates `SiftF2Pull` and child contexts.
        let p = unsafe { pull_new(index, snap, spec, err) };
        if err_failed(err) || p.is_null() {
            break 'body ptr::null_mut();
        }
        // SAFETY: reads `p->cx` and switches into it.
        let cx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_CX) };
        // SAFETY: switches into `cx`.
        let old = unsafe { sift_r3_pg_mcxt_switch(cx) };
        // SAFETY: initializes unit-mode index pull state.
        unsafe { pull_index_begin(p, &INDEX_HOST, true, staged, err) };
        // SAFETY: restores caller context.
        unsafe { sift_r3_pg_mcxt_switch(old) };
        if err_failed(err) {
            break 'body ptr::null_mut();
        }
        // SAFETY: allocates per-column vector buffers.
        unsafe { pull_vectors(p) };
        p
    };
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Direct export of `sift_f2_pull_stats` (`ext.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_stats(p: *const c_void) -> *const c_void {
    if p.is_null() {
        return ptr::null();
    }
    // SAFETY: `OFF_STATS` points to `p->stats`.
    unsafe { p.cast::<u8>().add(OFF_STATS).cast::<c_void>() }
}

/// Rust worker behind `sift_f2_pull_end` (`ext.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_pull_end(p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    'body: {
        if p.is_null() {
            break 'body;
        }
        // SAFETY: reads `p->cx` before deleting it.
        let cx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_CX) };
        // SAFETY: closes cursors, releases pin, calls table end if table, deletes context.
        unsafe {
            pull_close_cursors(p, err);
            pull_release_pin(p, err);
            if !pull_field::<*mut c_void>(p, OFF_TBL).is_null() {
                pull_table_end_impl(p, err);
            }
            sift_r3_pg_cache_delete_context(cx, err);
        }
    };
    err_status(err)
}

/// Rust worker behind `sift_f2_pull_unit` (`ext.c`).
///
/// # Safety
/// `p` and `ref_p` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_pull_unit(
    p: *mut c_void,
    ref_p: *const c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: guarded unit setup helper.
    unsafe { pull_unit_impl(p, ref_p, first, n, err) };
    err_status(err)
}

unsafe fn poison_granule(p: *mut c_void) {
    // SAFETY: reads `p->n` and `p->poison`.
    let n = unsafe { pull_field::<u32>(p, OFF_N) } as usize;
    // SAFETY: reads `p->poison`.
    let poison = unsafe { pull_field::<*mut u64>(p, OFF_POISON) };
    let words = n.div_ceil(64);
    if !poison.is_null() && words > 0 {
        // SAFETY: sets all `words` u64s to 0xff.
        unsafe { ptr::write_bytes(poison.cast::<u8>(), 0xff, words * size_of::<u64>()) };
    }
}

/// Internal Rust helper replacing `sift_f2_pull_reset_granule` (`ext.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn pull_reset_granule_impl(p: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: closes cursors and resets `p->gcx`.
    unsafe { pull_close_cursors(p, err) };
    if err_failed(err) {
        return;
    }
    // SAFETY: reads `p->gcx`.
    let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
    // SAFETY: resets `p->gcx`.
    unsafe { sift_host_pg_mcxt_reset(gcx, err) };
    if err_failed(err) {
        return;
    }
    let gcx_gen = LAST_GCX_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    // SAFETY: updates `gcx_gen`, zeroes `grp`, `es`, `xtag`, clears `vec[i].dict`.
    unsafe {
        *pull_field_mut::<u64>(p, OFF_GCX_GEN) = gcx_gen;
        let spec = pull_spec(p);
        let ng = spec.ngroups.max(1) as usize;
        let nc = spec.ncols.max(1) as usize;
        ptr::write_bytes(pull_field::<*mut CPullGroup>(p, OFF_GRP), 0, ng);
        ptr::write_bytes(pull_field::<*mut CSiftF2ElemStream>(p, OFF_ES), 0, ng);
        ptr::write_bytes(pull_field::<*mut *mut u8>(p, OFF_XTAG), 0, nc);
        let vec_arr = pull_field::<*mut CSiftVec>(p, OFF_VEC);
        for i in 0..spec.ncols.max(0) as usize {
            (*vec_arr.add(i)).dict = ptr::null();
        }
    }
}

pub(super) unsafe fn zero_layout(p: *mut c_void) -> CSiftArrayLayout {
    // SAFETY: reads `p->gcx` and `p->n`.
    let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
    // SAFETY: reads `p->n`.
    let n = unsafe { pull_field::<u32>(p, OFF_N) };
    // SAFETY: allocates `(n + 2)` zeroed u32s in `gcx`.
    let zeros =
        unsafe { host_alloc_in(gcx, ((n as usize) + 2) * size_of::<u32>(), 4, true) }.cast::<u32>();
    CSiftArrayLayout {
        n_parents: n,
        n_elems: 0,
        block_elem_off: zeros,
        lengths: zeros,
        offsets: zeros,
    }
}

/// Internal Rust helper replacing `sift_f2_pull_no_layout` (`ext.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn pull_no_layout_impl(p: *mut c_void, g: c_int) {
    let gu = g as usize;
    // SAFETY: reads `p->grp[g]`, `p->gcx`, `p->n`.
    let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
    let gr = unsafe { &mut *grp_arr.add(gu) };
    let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
    let n = unsafe { pull_field::<u32>(p, OFF_N) } as usize;
    gr.has_layout = false;
    gr.lay = unsafe { zero_layout(p) };
    gr.n_elems = 0;
    gr.doc_valid = unsafe { host_alloc_in(gcx, (n.div_ceil(64) + 1) * size_of::<u64>(), 8, true) }
        .cast::<u64>();
    unsafe {
        sift_f2_pull_empty_children(p, g);
        poison_granule(p);
    }
}

/// Internal Rust helper replacing `sift_f2_pull_unholdable` (`ext.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn pull_unholdable_impl(p: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: reads `p->spec.ngroups`.
    let ngroups = unsafe { pull_spec(p) }.ngroups;
    if ngroups == 0 {
        // SAFETY: guarded `ereport(ERROR)` leaf.
        unsafe {
            sift_f2as_pg_err_raise(
                0,
                ptr::null_mut(),
                0,
                c"a column of the index holds a value its vector cannot".as_ptr(),
                c"Read the column through a scan that decodes exceptions.".as_ptr(),
                err,
            );
        }
        return;
    }
    // SAFETY: poisons all rows of the granule.
    unsafe { poison_granule(p) };
}

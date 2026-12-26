//! Pure-Rust coded-member keystore/keymap and column-delta replacement runtime
//! hooks (replaces part 2 of `src/host_pg/f2_scope_pg_refresh.c`).

use super::pg_host::{
    sift_pg_call_entity_owns, sift_pg_keymap_bytes, sift_pg_keystore_close,
    sift_pg_keystore_open_refresh, sift_pg_keystore_word_codes, sift_pg_mem_bytes_raw,
    sift_pg_mem_code_lookup_raw, sift_pg_mem_open_rel, sift_pg_mem_read_strs,
    sift_pg_replace_delta_close, sift_pg_replace_delta_next, sift_pg_replace_delta_open,
    sift_pg_replace_gran_patches, sift_pg_replace_patch_rb, sift_pg_replace_xs_fb,
};
use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::cfg_hooks::sift_rs_f2b_cfg_is_mem_leaf;
use super::cfg_rt::col_meta;
use super::cfg_structs::{CColDef, CF2Store, CRowBuf, CScopeCfgFull};
use super::map_cells::CSiftStrCell;
use super::mem_replace::CSiftF2Mem;
#[cfg(feature = "testing")]
use super::pg_leaf::sift_pg_debug1;
use super::structs::{CScopeHandle, CScopeParts};

#[inline]
pub(crate) unsafe fn sift_mem_init(
    t: *mut c_void,
    name: *const c_char,
    cx: *mut c_void,
    own: bool,
    cls: i32,
    np: i32,
    no: i32,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::sys::crt::host::runtime_ext::sift_mem_init(t.cast(), name, cx, own, cls, np, no)
    }
}

pub(crate) unsafe fn sift_f2b_hook_mem_leaf(d: *const c_void) -> bool {
    let m = unsafe { col_meta(&*d.cast::<CColDef>(), false, false) };
    unsafe { sift_rs_f2b_cfg_is_mem_leaf(&m) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_mem(sc: *const c_void) -> *mut CSiftF2Mem {
    unsafe { (*sc.cast::<CScopeCfgFull>()).mem.cast() }
}

pub(crate) unsafe fn sift_f2b_hook_owns_cell_info(
    sc_ptr: *const c_void,
    mem_out: *mut *mut CSiftF2Mem,
) {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let p = unsafe { &*sc.entity.arg.cast::<CScopeParts>() };
    unsafe { *mem_out = (*p.sc).mem.cast() };
}

pub(crate) unsafe fn sift_f2b_hook_sc_entity_owns(
    sc: *mut c_void,
    code: i64,
    key: i64,
    owns: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_call_entity_owns(sc, code, key, owns, err) }
}

pub(crate) unsafe fn sift_f2b_hook_mem_hold_open(
    oid: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_keystore_open_refresh(oid, out, err) }
}

pub(crate) unsafe fn sift_f2b_hook_mem_release_close(
    s: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_keystore_close(s, err) }
}

pub(crate) unsafe fn sift_f2b_hook_mem_bytes_run(
    m_ptr: *mut CSiftF2Mem,
    code: i64,
    len: *mut u32,
    ptr_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let m = unsafe { &*m_ptr };
    unsafe { sift_pg_mem_bytes_raw(m.map, m.store, code, len, ptr_out, err) }
}

pub(crate) unsafe fn sift_f2b_hook_mem_code_lookup(
    m_ptr: *const CSiftF2Mem,
    s: *const c_char,
    len: u32,
    code: *mut i64,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let m = unsafe { &*m_ptr };
    unsafe { sift_pg_mem_code_lookup_raw(m.map, m.store, s, len, code, found, err) }
}

pub(crate) unsafe fn sift_f2b_hook_mem_read_strs(
    v: *const c_void,
    leaf: i32,
    at: *const u16,
    n: u32,
    cells: *mut CSiftStrCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_mem_read_strs(v, leaf, at, n, cells, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_keystore_word_codes(
    st: *mut c_void,
    w: *const i64,
    nw: u32,
    m: *mut *mut i64,
    n: *mut u32,
    cap: *mut u32,
    mt: *mut bool,
    lim: u32,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_keystore_word_codes(st, w, nw, m, n, cap, mt, lim, ok, err) }
}

pub(crate) unsafe fn sift_f2b_hook_keymap_bytes(
    map: *const c_void,
    code: i64,
    len: *mut u32,
    ptr_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_keymap_bytes(map, code, len, ptr_out, err) }
}

pub(crate) unsafe fn sift_f2b_hook_mem_log_cache(_n: u32, _lookups: u32, _hits: u32) {
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_debug1(c"scope mem str cache".as_ptr());
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_mem_open_init(
    heap: *mut c_void,
    index: *mut c_void,
    store_ptr: *const c_void,
    sc_ptr: *const c_void,
    write: bool,
    map: *mut *mut c_void,
    oid: *mut u32,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok = false };
    let sc = unsafe { &*sc_ptr.cast::<CScopeCfgFull>() };
    if !store_ptr.is_null() {
        let st = unsafe { &*store_ptr.cast::<CF2Store>() };
        let col = unsafe { (*st.schema).cols.add(sc.member_leaf as usize) };
        if !unsafe { sift_f2b_hook_mem_leaf(col.cast()) } {
            return SiftStatus::Ok;
        }
    }
    let rs = unsafe { sift_pg_mem_open_rel(heap, index, sc.spec.cast(), write, map, oid, err) };
    if rs == SiftStatus::Ok {
        unsafe { *ok = true };
    }
    rs
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_mem_slab_cell(
    sc_ptr: *const c_void,
    rb_ptr: *const c_void,
    r: i32,
    nl: *mut bool,
    iv: *mut i64,
    sp: *mut *const c_char,
    sl: *mut u32,
    mem: *mut *mut CSiftF2Mem,
) {
    let sc = unsafe { &*sc_ptr.cast::<CScopeCfgFull>() };
    let rb = unsafe { &*rb_ptr.cast::<CRowBuf>() };
    let ml = sc.member_leaf as usize;
    let is_null = unsafe { *(*rb.isnull.add(ml)).add(r as usize) };
    unsafe {
        *nl = is_null;
        *mem = sc.mem.cast();
        *iv = 0;
        *sp = ptr::null();
        *sl = 0;
        if !is_null {
            if sc.mem.is_null() {
                *iv = *(*rb.i.add(ml)).add(r as usize);
            } else {
                *sp = *(*rb.s.add(ml)).add(r as usize);
                *sl = *(*rb.slen.add(ml)).add(r as usize);
            }
        }
    }
}

const OFF_PARTS_CD_CX: usize = 7512;
const OFF_PARTS_HAS_REPL: usize = 7552;
const OFF_PARTS_PATCHED: usize = 7560;
use crate::abi::consts::{SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_MEM_HARD};
use crate::f2::consts::SIFT_F2S_SRC_PART;
use crate::f2::scope::common::SIFT_F2S_NEED_ALL;

unsafe fn replace_rows_rust(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut super::structs::CScopeSlot,
    gm: *const c_void,
    want: *const bool,
    rows: *mut u16,
    n: u32,
    owner: *mut c_void,
) -> bool {
    let p = unsafe { &mut *p_ptr };
    let s = unsafe { &mut *s_ptr.cast::<super::w5a_structs::CScopeSlotFull>() };
    let g = unsafe { *gm.cast::<u32>() };
    let dv = unsafe { super::slot_meta_rt::sift_f2s_slot_dv(p_ptr, s_ptr, g) };
    let mut dead = [0u16; sift_abi::format::SIFT_GRANULE_ROWS];
    let mut nd = 0u32;
    if !dv.is_null() {
        unsafe {
            crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                super::w5a_structs::sift_pg_w5a_dv_visible_rows(
                    dv,
                    p.snap,
                    dead.as_mut_ptr(),
                    dead.len() as u32,
                    &mut nd,
                    eb,
                )
            });
        }
    }
    let mut gd: sift_abi::ffi::CSiftGranuleDesc = unsafe { core::mem::zeroed() };
    let rec = unsafe { super::slot_rt::sift_f2s_slot_granule_cols(p_ptr, s_ptr, g, want, &mut gd) };
    let mut rb: *mut CRowBuf = ptr::null_mut();
    let xmin = unsafe { super::query_rt::sift_pg_vis_snap_xmin(p.snap) };
    let mut vers: *mut [u32; 2] = ptr::null_mut();
    unsafe {
        if !super::w5a_structs::sift_pg_w5a_vis_granule_inserts_settled(&s.d, &gd, xmin) {
            let gdir = super::slot_meta_rt::sift_f2s_slot_gdir(p_ptr, s_ptr);
            crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                super::w5a_structs::sift_pg_w5a_part_read_vers(
                    p.rel, s.part, gdir, g, &mut vers, eb,
                )
            });
        }
        super::absorb_rt::sift_pg_phase_visit_abs(22);
        crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
            sift_pg_replace_patch_rb(p_ptr, s_ptr, gm, want, rows, n, rec, &gd, &mut rb, eb)
        });
    }
    if !unsafe { super::over_delta_rt::sift_f2s_rows_exact(p_ptr, rb) } {
        unsafe {
            sift_pg_replace_xs_fb(
                0,
                0,
                c"delta_unsupported_patch".as_ptr(),
                c"patched columns cannot be decoded exactly".as_ptr(),
            )
        };
        return false;
    }
    let mut ins_vec = if !vers.is_null() {
        vec![false; (n as usize).max(1)]
    } else {
        Vec::new()
    };
    if !vers.is_null() {
        let xc = unsafe {
            super::w5a_structs::parts_field::<c_void>(p_ptr, super::w5a_structs::OFF_PARTS_XC)
        };
        for i in 0..n as usize {
            let r = usize::from(unsafe { *rows.add(i) });
            let rv = unsafe { *vers.add(r) };
            ins_vec[i] =
                unsafe { super::w5a_structs::sift_pg_w5a_vis_inserted_cached(xc, rv[0], rv[1]) };
        }
    }
    let ins_ptr = if vers.is_null() {
        ptr::null()
    } else {
        ins_vec.as_ptr()
    };
    let live = unsafe {
        super::cfg_hooks::sift_rs_f2b_filter_live_replaced(
            g,
            rows,
            n,
            dead.as_ptr(),
            nd,
            ins_ptr,
            s.replaced.add(s.nreplaced as usize),
            rows,
        )
    };
    s.nreplaced += n;
    let old = unsafe { super::pg_leaf::sift_pg_mcxt_switch(owner) };
    if p.added.is_null() {
        p.added = unsafe { super::over_rt::sift_f2s_rowset_new(p_ptr, true).cast() };
    }
    let s_idx = unsafe { s_ptr.offset_from(p.s) } as u32;
    unsafe {
        super::over_rt::sift_f2s_added_rows(
            p.added.cast(),
            p_ptr,
            rb,
            s.px,
            SIFT_F2S_SRC_PART | s_idx,
            g,
            rows,
            live,
        );
        let _ = super::pg_leaf::sift_pg_mcxt_switch(old);
    }
    true
}

/// Replaces `sift_f2s_replacements` (`src/col/f2/scope/replace.c`).
pub(crate) unsafe fn sift_f2s_replacements(
    p_ptr: *mut CScopeParts,
    cap: u64,
    eligible: u64,
) -> bool {
    let p = unsafe { &mut *p_ptr };
    let limit = super::cfg_hooks::sift_rs_f2b_replacement_row_limit(cap, eligible);
    let mut rem = limit;
    let owner = unsafe { super::delta_rt::sift_pg_mcxt_of(p_ptr.cast()) };
    let mut mt: crate::sys::crt::memtrack::CMemTracker = unsafe { core::mem::zeroed() };
    let mut ok = true;
    let mut read = vec![false; p.mr_n.max(1) as usize];
    unsafe {
        super::absorb_rt::sift_pg_phase_visit_abs(23);
        crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
            super::store_structs::sift_pg_f2_gate(7, eb)
        });
        sift_mem_init(
            (&raw mut mt).cast(),
            c"scope column delta".as_ptr(),
            owner,
            false,
            0,
            1,
            1,
        );
        crate::sys::crt::memtrack::sift_mem_rebase(&mut mt);
    }
    let total_slots = (p.n + p.nadd).max(0) as usize;
    for i in 0..total_slots {
        if !ok {
            break;
        }
        let s_ptr = unsafe { p.s.add(i) };
        let s = unsafe { &mut *s_ptr.cast::<super::w5a_structs::CScopeSlotFull>() };
        let k = s.partition;
        if k < 0
            || s.pruned
            || s.part_gen == 0
            || !unsafe { (*p.tails.add(k as usize)).has_col_delta }
        {
            continue;
        }
        let patched_slot =
            unsafe { super::w5a_structs::parts_field::<*mut bool>(p_ptr, OFF_PARTS_PATCHED) };
        if unsafe { *patched_slot }.is_null() {
            let ncols = unsafe { (*p.store.cast::<CF2Store>()).ncols }.max(1) as usize;
            let mut pl: *mut c_void = ptr::null_mut();
            unsafe {
                crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                    pl = crate::c_host::sift_host_alloc(
                        owner.cast(),
                        ptr::null_mut(),
                        ncols,
                        0,
                        true,
                        eb,
                    );
                    if pl.is_null() {
                        SiftStatus::ErrOom
                    } else {
                        SiftStatus::Ok
                    }
                });
                *patched_slot = pl.cast();
            }
        }
        if !read[k as usize] {
            unsafe { sift_pg_replace_xs_fb(1, 1, ptr::null(), ptr::null()) };
            read[k as usize] = true;
        }
        let mut cd_cx: *mut c_void = ptr::null_mut();
        unsafe {
            crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                match super::w5a_structs::ensure_parts_cx(
                    p_ptr,
                    OFF_PARTS_CD_CX,
                    c"sift scope column delta",
                    eb,
                ) {
                    Ok(c) => {
                        cd_cx = c;
                        SiftStatus::Ok
                    }
                    Err(st) => st,
                }
            });
        }
        let old = unsafe { super::pg_leaf::sift_pg_mcxt_switch(cd_cx) };
        unsafe { super::absorb_rt::sift_pg_phase_visit_abs(24) };
        let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
        let part = unsafe { super::w5a_structs::slot_part_open(p_ptr, s_ptr) };
        let wex = if sc.nrings > 1 {
            ((1u32 << (sc.nrings - 1)) - 1) as u8
        } else {
            0
        };
        let cd_flags = unsafe { *(p.tails.add(k as usize).cast::<u8>().add(76).cast::<u16>()) };
        let td = sc.time_leaf >= 0
            && if !unsafe { super::cfg_structs::sift_pg_rel_is_index(p.rel) } {
                (cd_flags & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1)) != 0
            } else {
                let (mut tc0, mut tc1, mut _tc) = (0i32, 0i32, 0i32);
                unsafe {
                    super::w5a_structs::sift_pg_w5a_store_time_cols(
                        p.store.cast(),
                        &mut tc0,
                        &mut tc1,
                        &mut _tc,
                    )
                };
                (tc0 - 1 == sc.time_leaf && (cd_flags & SIFT_CDLA_DIRTY_TIME0) != 0)
                    || (tc1 - 1 == sc.time_leaf && (cd_flags & SIFT_CDLA_DIRTY_TIME1) != 0)
            };
        let mask = if !td && !p.meta.is_null() && (p.nfkeys > 0 || !p.added_span.all) {
            unsafe { super::delta_api::sift_f2s_keys_mask(p_ptr.cast(), &p.added_span) }
        } else {
            ptr::null()
        };
        let mut rdr = [0u64; 3];
        let mut map: *const c_void = ptr::null();
        unsafe {
            crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                sift_pg_replace_delta_open(
                    p_ptr,
                    k,
                    part,
                    &mut mt,
                    rdr.as_mut_ptr().cast(),
                    &mut map,
                    eb,
                )
            });
        }
        if mt.peak_bytes > mt.budget || mt.admit_denied {
            ok = false;
        } else if !map.is_null() {
            let _ =
                unsafe { super::slot_meta_rt::sift_f2s_slot_phys(p_ptr, s_ptr, sc.member_leaf) };
            if !s.map.is_null() {
                unsafe {
                    sift_pg_replace_xs_fb(
                        0,
                        0,
                        c"delta_schema_conversion".as_ptr(),
                        c"column delta requires schema conversion".as_ptr(),
                    )
                };
                ok = false;
            } else {
                let part_ncols =
                    unsafe { (*part.cast::<super::store_structs::CSiftPart>()).hdr.ncols } as usize;
                let mut want = vec![false; part_ncols.max(1)];
                unsafe {
                    super::ent_rt::sift_f2s_project_want(
                        p_ptr,
                        s_ptr,
                        p.sc.cast(),
                        p.need,
                        SIFT_F2S_NEED_ALL,
                        wex,
                        p.excl_leaf,
                        want.as_mut_ptr(),
                    );
                    if !p.predicate.is_null() {
                        super::cfg_api::sift_f2s_predicate_want(
                            p_ptr.cast(),
                            s_ptr.cast(),
                            want.as_mut_ptr(),
                        );
                    }
                    let npatches = *(map.cast::<u8>().add(64).cast::<u32>());
                    let alloc_n =
                        u64::from(npatches).min(rem).max(1) as usize * core::mem::size_of::<u64>();
                    let mut rp: *mut c_void = ptr::null_mut();
                    crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                        rp = crate::c_host::sift_host_alloc(
                            owner.cast(),
                            ptr::null_mut(),
                            alloc_n,
                            0,
                            false,
                            eb,
                        );
                        if rp.is_null() {
                            SiftStatus::ErrOom
                        } else {
                            SiftStatus::Ok
                        }
                    });
                    s.replaced = rp.cast();
                }
                while ok {
                    let mut gm: *const c_void = ptr::null();
                    unsafe {
                        crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                            sift_pg_replace_delta_next(rdr.as_mut_ptr().cast(), &mut gm, eb)
                        });
                    }
                    if gm.is_null() {
                        break;
                    }
                    let g = unsafe { *gm.cast::<u32>() };
                    if g < s.phys_first || g >= s.phys_first + s.ng {
                        continue;
                    }
                    if !mask.is_null()
                        && !unsafe {
                            crate::f2::cube::mask::sift_rmask_want_span(
                                mask.cast(),
                                s.base + (g - s.phys_first),
                                1,
                            )
                        }
                    {
                        continue;
                    }
                    let gd = unsafe { &*super::slot_meta_rt::sift_f2s_slot_gdesc(p_ptr, s_ptr, g) };
                    let mut gcx: *mut c_void = ptr::null_mut();
                    unsafe {
                        crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                            match super::w5a_structs::reset_parts_gcx(p_ptr, eb) {
                                Ok(c) => {
                                    gcx = c;
                                    SiftStatus::Ok
                                }
                                Err(st) => st,
                            }
                        });
                    }
                    let g_old = unsafe { super::pg_leaf::sift_pg_mcxt_switch(gcx) };
                    if usize::from(gd.nrows) > sift_abi::format::SIFT_GRANULE_ROWS {
                        let msg =
                            std::ffi::CString::new(format!("Granule {} has {} rows.", g, gd.nrows))
                                .unwrap_or_default();
                        unsafe {
                            crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                                super::pg_leaf::sift_pg_seg_corrupt(
                                    p.rel,
                                    s.part_gen,
                                    msg.as_ptr(),
                                    eb,
                                )
                            })
                        };
                    }
                    unsafe { super::absorb_rt::sift_pg_phase_visit_abs(25) };
                    let (mut patts, mut prows, mut npat) = (ptr::null_mut(), ptr::null_mut(), 0u32);
                    unsafe {
                        crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                            sift_pg_replace_gran_patches(gm, &mut patts, &mut prows, &mut npat, eb)
                        });
                    }
                    let mut rows = [0u16; sift_abi::format::SIFT_GRANULE_ROWS];
                    let (mut n, mut bad_row) = (0u32, 0u32);
                    let store = unsafe { &*p.store.cast::<CF2Store>() };
                    if !unsafe {
                        super::cfg_hooks::sift_rs_f2b_select_delta_patch_rows(
                            patts,
                            prows,
                            npat,
                            u32::from(gd.nrows),
                            super::cfg_structs::sift_pg_store_is_table(p.store.cast()),
                            store.att_first,
                            (store.natts + 1) as u32,
                            store.ncols as u32,
                            !s.px.is_null(),
                            want.as_ptr(),
                            *patched_slot,
                            rows.as_mut_ptr(),
                            &mut n,
                            &mut bad_row,
                        )
                    } {
                        let msg = std::ffi::CString::new(format!(
                            "Column delta row {} is outside granule {}.",
                            bad_row, g
                        ))
                        .unwrap_or_default();
                        unsafe {
                            crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                                super::pg_leaf::sift_pg_corrupt(p.rel, msg.as_ptr(), eb)
                            })
                        };
                    }
                    if s.px.is_null()
                        && unsafe {
                            super::ops_api::sift_f2s_gran_counted(p_ptr.cast(), s_ptr.cast(), gm)
                        }
                    {
                        n = 0;
                    }
                    if u64::from(n) > rem {
                        unsafe {
                            sift_pg_replace_xs_fb(
                                0,
                                0,
                                c"delta_row_limit".as_ptr(),
                                c"column delta row limit exceeded".as_ptr(),
                            )
                        };
                        ok = false;
                    } else if n > 0 {
                        rem -= u64::from(n);
                        if unsafe {
                            crate::sys::crt::memtrack::sift_mem_would_exceed(
                                &mut mt,
                                gd.data_len as usize,
                            )
                        } || !unsafe {
                            replace_rows_rust(
                                p_ptr,
                                s_ptr,
                                gm,
                                want.as_ptr(),
                                rows.as_mut_ptr(),
                                n,
                                owner,
                            )
                        } {
                            ok = false;
                        }
                    }
                    let _ = unsafe { super::pg_leaf::sift_pg_mcxt_switch(g_old) };
                    if ok
                        && unsafe { crate::sys::crt::memtrack::sift_mem_pressure(&mut mt, true) }
                            == SIFT_MEM_HARD
                    {
                        ok = false;
                    }
                }
                if ok {
                    s.unseen |= s.nreplaced != 0;
                    let hr = unsafe {
                        super::w5a_structs::parts_field::<bool>(p_ptr, OFF_PARTS_HAS_REPL)
                    };
                    unsafe { *hr |= s.nreplaced != 0 };
                }
            }
        }
        unsafe {
            sift_pg_replace_delta_close(rdr.as_mut_ptr().cast());
            let _ = super::pg_leaf::sift_pg_mcxt_switch(old);
            crate::f2::storage::common::pg_rs_call(p.rel, |eb| {
                super::delta_rt::sift_host_pg_mcxt_reset(cd_cx.cast(), eb)
            });
        }
    }
    unsafe {
        if !ok {
            sift_pg_replace_xs_fb(
                0,
                0,
                c"delta_overlay_memory_limit".as_ptr(),
                c"column delta memory limit exceeded".as_ptr(),
            );
        } else {
            sift_pg_replace_xs_fb(2, limit - rem, ptr::null(), ptr::null());
        }
        sift_pg_replace_xs_fb(3, mt.peak_bytes as u64, ptr::null(), ptr::null());
        crate::sys::crt::memtrack::sift_mem_end(&mut mt);
    }
    ok
}

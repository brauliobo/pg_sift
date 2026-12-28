use super::mem_replace::CSiftF2Mem;
#[cfg(feature = "testing")]
use super::pg_leaf::debug2_str;
use super::structs::{CScopeHandle, CScopeParts};
use crate::scope::store::Phase;
use crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_is_mem_leaf;
use crate::scope::store::cfg::rt::col_meta;
use crate::scope::store::cfg::structs::{CColDef, CF2Store, CRowBuf, CScopeCfgFull};
use crate::scope::store::pg::{
    count_replace_updates, count_replaced_partitions, raise_replace_peak, record_replace_fallback,
    sift_pg_mem_bytes_raw, sift_pg_mem_code_lookup_raw, sift_pg_mem_open_rel,
    sift_pg_replace_delta_close, sift_pg_replace_delta_next, sift_pg_replace_delta_open,
    sift_pg_replace_gran_patches, sift_pg_replace_patch_rb,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
#[inline]
pub(crate) unsafe fn sift_mem_init(
    t: *mut c_void,
    name: *const c_char,
    cx: *mut HostMemCtx,
    own: bool,
    cls: i32,
    np: i32,
    no: i32,
) {
    unsafe { crate::host::sift_mem_init(t.cast(), name, cx, own, cls, np, no) }
}
pub(crate) unsafe fn sift_f2b_hook_mem_leaf(d: *const CColDef) -> bool {
    let m = unsafe { col_meta(&*d, false, false) };
    sift_rs_f2b_cfg_is_mem_leaf(&m)
}
pub(crate) unsafe fn sift_f2b_hook_cfg_mem(sc: *const CScopeCfgFull) -> *mut CSiftF2Mem {
    unsafe { (*sc).mem.cast() }
}
pub(crate) unsafe fn sift_f2b_hook_owns_cell_info(
    sc_ptr: *const CScopeHandle,
    mem_out: &mut *mut CSiftF2Mem,
) {
    let sc = unsafe { &*sc_ptr };
    let p = unsafe { &*sc.entity.arg };
    unsafe { *mem_out = (*p.sc).mem.cast() };
}
pub(crate) use crate::scope::store::pg::sift_pg_call_entity_owns as sift_f2b_hook_sc_entity_owns;
pub(crate) use crate::scope::store::pg::sift_pg_keystore_close as sift_f2b_hook_mem_release_close;
pub(crate) use crate::scope::store::pg::sift_pg_keystore_open_refresh as sift_f2b_hook_mem_hold_open;
pub(crate) unsafe fn sift_f2b_hook_mem_bytes_run(
    m_ptr: *mut CSiftF2Mem,
    code: i64,
    len: &mut u32,
    ptr_out: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let m = unsafe { &*m_ptr };
    unsafe { sift_pg_mem_bytes_raw(m.map, m.store.cast(), code, len, ptr_out, err) }
}
pub(crate) unsafe fn sift_f2b_hook_mem_code_lookup(
    m: &CSiftF2Mem,
    s: *const c_char,
    len: u32,
    code: &mut i64,
    found: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_mem_code_lookup_raw(m.map, m.store.cast(), s, len, code, found, err) }
}
pub(crate) use crate::scope::store::pg::sift_pg_keymap_bytes as sift_f2b_hook_keymap_bytes;
pub(crate) use crate::scope::store::pg::sift_pg_keystore_word_codes as sift_f2b_hook_keystore_word_codes;
pub(crate) use crate::scope::store::pg::sift_pg_mem_read_strs as sift_f2b_hook_mem_read_strs;
pub(crate) fn sift_f2b_hook_mem_log_cache(_n: u32, _lookups: u32, _hits: u32) {
    #[cfg(feature = "testing")]
    debug2_str(&format!(
        "scope mem str cache: n={_n} lookups={_lookups} hits={_hits}"
    ));
}
pub(crate) struct SiftF2bHookMemOpenInitArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) store_ptr: *const CF2Store,
    pub(crate) sc_ptr: *const CScopeCfgFull,
    pub(crate) write: bool,
    pub(crate) map: *mut *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) oid: *mut u32,
    pub(crate) ok: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_mem_open_init(
    SiftF2bHookMemOpenInitArgs {
        heap,
        index,
        store_ptr,
        sc_ptr,
        write,
        map,
        oid,
        ok,
        err,
    }: SiftF2bHookMemOpenInitArgs<'_>,
) -> SiftStatus {
    unsafe { *ok = false };
    let sc = unsafe { &*sc_ptr };
    if !store_ptr.is_null() {
        let st = unsafe { &*store_ptr };
        let col = unsafe { (*st.schema).cols.add(sc.member_leaf as usize) };
        if !unsafe { sift_f2b_hook_mem_leaf(col) } {
            return SiftStatus::Ok;
        }
    }
    let rs = unsafe { sift_pg_mem_open_rel(heap, index, sc.spec.cast(), write, map, oid, err) };
    if rs == SiftStatus::Ok {
        unsafe { *ok = true };
    }
    rs
}
pub(crate) struct SiftF2bHookMemSlabCellArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) sc_ptr: *const CScopeCfgFull,
    pub(crate) rb_ptr: *const CRowBuf,
    pub(crate) r: i32,
    pub(crate) nl: &'a0 mut bool,
    pub(crate) iv: &'a1 mut i64,
    pub(crate) sp: &'a2 mut *const c_char,
    pub(crate) sl: &'a3 mut u32,
    pub(crate) mem: &'a4 mut *mut CSiftF2Mem,
}
pub(crate) unsafe fn sift_f2b_hook_mem_slab_cell(
    SiftF2bHookMemSlabCellArgs {
        sc_ptr,
        rb_ptr,
        r,
        nl,
        iv,
        sp,
        sl,
        mem,
    }: SiftF2bHookMemSlabCellArgs<'_, '_, '_, '_, '_>,
) {
    let (sc, rb) = unsafe { (&*sc_ptr, &*rb_ptr) };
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
    owner: *mut HostMemCtx,
) -> bool {
    unsafe {
        let (p, s, g) = (
            &mut *p_ptr,
            &mut *s_ptr.cast::<super::slot_abi::CScopeSlotFull>(),
            *gm.cast::<u32>(),
        );
        let dv = super::slot_meta_rt::sift_f2s_slot_dv(p_ptr, s_ptr, g);
        let mut dead = [0u16; sift_abi::format::SIFT_GRANULE_ROWS];
        let mut nd = 0u32;
        if !dv.is_null() {
            sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
                super::slot_abi::sift_pg_w5a_dv_visible_rows(
                    dv,
                    p.snap,
                    dead.as_mut_ptr(),
                    dead.len() as u32,
                    &mut nd,
                    eb,
                )
            });
        }
        let mut gd: sift_abi::ffi::CSiftGranuleDesc = FromZeros::new_zeroed();
        let rec = super::slot_rt::sift_f2s_slot_granule_cols(p_ptr, s_ptr, g, want, &mut gd);
        let mut rb = ptr::null_mut();
        let xmin = super::query_rt::sift_pg_vis_snap_xmin(p.snap);
        let mut vers: *mut [u32; 2] = ptr::null_mut();
        if !super::slot_abi::sift_pg_w5a_vis_granule_inserts_settled(&s.d, &gd, xmin) {
            let gdir = super::slot_meta_rt::sift_f2s_slot_gdir(p_ptr, s_ptr);
            sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
                super::slot_abi::sift_pg_w5a_part_read_vers(p.rel, s.part, gdir, g, &mut vers, eb)
            });
        }
        Phase::ReplaceRows.visit();
        sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
            sift_pg_replace_patch_rb(
                crate::scope::store::pg::abs::rowbuf::SiftPgReplacePatchRbArgs {
                    p: p_ptr,
                    s: s_ptr,
                    gm,
                    want,
                    rows,
                    n,
                    rec,
                    gd: &gd,
                    rb_out: &mut rb,
                    err: eb,
                },
            )
        });
        if !crate::scope::store::over::delta_rt::sift_f2s_rows_exact(p_ptr, rb) {
            record_replace_fallback(
                c"delta_unsupported_patch".as_ptr(),
                c"patched columns cannot be decoded exactly".as_ptr(),
            );
            return false;
        }
        let mut ins_vec = if !vers.is_null() {
            vec![false; (n as usize).max(1)]
        } else {
            Vec::new()
        };
        if !vers.is_null() {
            let xc = super::slot_abi::parts_field::<c_void>(p_ptr, super::slot_abi::OFF_PARTS_XC);
            for i in 0..n as usize {
                let r = usize::from(*rows.add(i));
                let rv = *vers.add(r);
                ins_vec[i] =
                    super::slot_abi::sift_pg_w5a_vis_inserted_cached(xc.cast(), rv[0], rv[1]);
            }
        }
        let ins_ptr = if vers.is_null() {
            ptr::null()
        } else {
            ins_vec.as_ptr()
        };
        let live = crate::scope::store::cfg::hooks::sift_rs_f2b_filter_live_replaced(
            g,
            rows,
            n,
            &dead[..nd as usize],
            ins_ptr,
            s.replaced.add(s.nreplaced as usize),
            rows,
        );
        s.nreplaced += n;
        let old = super::pg_leaf::sift_pg_mcxt_switch(owner);
        if p.added.is_null() {
            p.added = crate::scope::store::over::rt::sift_f2s_rowset_new(p_ptr, true).cast();
        }
        let s_idx = s_ptr.offset_from(p.s) as u32;
        crate::scope::store::over::rt::sift_f2s_added_rows(
            crate::scope::store::over::rt::SiftF2sAddedRowsArgs {
                a_ptr: p.added.cast(),
                p_ptr,
                rb_ptr: rb,
                px: s.px,
                buf: SIFT_F2S_SRC_PART | s_idx,
                g,
                rows,
                n: live,
            },
        );
        let _ = super::pg_leaf::sift_pg_mcxt_switch(old);
        true
    }
}
pub(crate) unsafe fn sift_f2s_replacements(
    p_ptr: *mut CScopeParts,
    cap: u64,
    eligible: u64,
) -> bool {
    unsafe {
        let p = &mut *p_ptr;
        let limit = sift_f2_scope_store::hooks_exec2::replacement_row_limit(cap, eligible);
        let mut rem = limit;
        let owner = crate::scope::store::delta::rt::sift_pg_mcxt_of(p_ptr);
        let mut mt: sift_pg_base::abi::engine::CMemTracker = FromZeros::new_zeroed();
        let mut ok = true;
        let mut read = vec![false; p.mr_n.max(1) as usize];
        Phase::Replacements.visit();
        sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
            crate::scope::store::types::gate_scope_deltas(eb)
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
        crate::host::sift_mem_rebase(&mut mt);
        let total_slots = (p.n + p.nadd).max(0) as usize;
        for i in 0..total_slots {
            if !ok {
                break;
            }
            let s_ptr = p.s.add(i);
            let s = &mut *s_ptr.cast::<super::slot_abi::CScopeSlotFull>();
            let k = s.partition;
            if k < 0 || s.pruned || s.part_gen == 0 || !(*p.tails.add(k as usize)).has_col_delta {
                continue;
            }
            let patched_slot = super::slot_abi::parts_field::<*mut bool>(p_ptr, OFF_PARTS_PATCHED);
            if (*patched_slot).is_null() {
                let ncols = (*p.store.cast::<CF2Store>()).ncols.max(1) as usize;
                let mut pl: *mut u8 = ptr::null_mut();
                sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
                    pl = crate::c::sift_host_alloc(owner, ptr::null_mut(), ncols, 0, true, eb);
                    if pl.is_null() {
                        SiftStatus::ErrOom
                    } else {
                        SiftStatus::Ok
                    }
                });
                *patched_slot = pl.cast();
            }
            if !read[k as usize] {
                count_replaced_partitions(1);
                read[k as usize] = true;
            }
            let mut cd_cx: *mut HostMemCtx = ptr::null_mut();
            sift_pg_base::pg::frame::pg_rs_call(
                p.rel,
                |eb| match super::slot_abi::ensure_parts_cx(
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
                },
            );
            let old = super::pg_leaf::sift_pg_mcxt_switch(cd_cx);
            Phase::ReplacePart.visit();
            let sc = &*p.sc.cast::<CScopeCfgFull>();
            let part = super::slot_abi::slot_part_open(p_ptr, s_ptr);
            let wex = if sc.nrings > 1 {
                ((1u32 << (sc.nrings - 1)) - 1) as u8
            } else {
                0
            };
            let cd_flags = *(p.tails.add(k as usize).byte_add(76).cast::<u16>());
            let td = sc.time_leaf >= 0
                && if !crate::scope::store::cfg::structs::sift_pg_rel_is_index(p.rel) {
                    (cd_flags & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1)) != 0
                } else {
                    let (mut tc0, mut tc1, mut _tc) = (0i32, 0i32, 0i32);
                    super::slot_abi::sift_pg_w5a_store_time_cols(
                        p.store.cast(),
                        &mut tc0,
                        &mut tc1,
                        &mut _tc,
                    );
                    (tc0 - 1 == sc.time_leaf && (cd_flags & SIFT_CDLA_DIRTY_TIME0) != 0)
                        || (tc1 - 1 == sc.time_leaf && (cd_flags & SIFT_CDLA_DIRTY_TIME1) != 0)
                };
            let mask = if !td && !p.meta.is_null() && (p.nfkeys > 0 || !p.added_span.all) {
                crate::scope::store::delta::api::sift_f2s_keys_mask(p_ptr, &p.added_span)
            } else {
                ptr::null()
            };
            let mut rdr = [0u64; 3];
            let mut map = ptr::null();
            sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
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
            if mt.peak_bytes > mt.budget || mt.admit_denied {
                ok = false;
            } else if !map.is_null() {
                let _ = super::slot_meta_rt::sift_f2s_slot_phys(p_ptr, s_ptr, sc.member_leaf);
                if !s.map.is_null() {
                    record_replace_fallback(
                        c"delta_schema_conversion".as_ptr(),
                        c"column delta requires schema conversion".as_ptr(),
                    );
                    ok = false;
                } else {
                    let part_ncols = (*part).hdr.ncols as usize;
                    let mut want = vec![false; part_ncols.max(1)];
                    super::ent_rt::sift_f2s_project_want(
                        crate::scope::store::ent_rt::SiftF2sProjectWantArgs {
                            p_ptr,
                            s_ptr,
                            sc_ptr: p.sc.cast(),
                            mask: p.need,
                            need: SIFT_F2S_NEED_ALL,
                            want_extra: wex,
                            excl_phys: p.excl_leaf,
                            want: want.as_mut_ptr(),
                        },
                    );
                    if !p.predicate.is_null() {
                        crate::scope::store::cfg::api::sift_f2s_predicate_want(
                            p_ptr,
                            s_ptr.cast(),
                            want.as_mut_ptr(),
                        );
                    }
                    let npatches = *(map.byte_add(64).cast::<u32>());
                    let alloc_n =
                        u64::from(npatches).min(rem).max(1) as usize * core::mem::size_of::<u64>();
                    let mut rp: *mut u8 = ptr::null_mut();
                    sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
                        rp = crate::c::sift_host_alloc(
                            owner,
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
                    while ok {
                        let mut gm = ptr::null();
                        sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
                            sift_pg_replace_delta_next(rdr.as_mut_ptr().cast(), &mut gm, eb)
                        });
                        if gm.is_null() {
                            break;
                        }
                        let g = *gm.cast::<u32>();
                        if g < s.phys_first || g >= s.phys_first + s.ng {
                            continue;
                        }
                        if !mask.is_null()
                            && !crate::f2::cube::mask::sift_rmask_want_span(
                                mask.cast(),
                                s.base + (g - s.phys_first),
                                1,
                            )
                        {
                            continue;
                        }
                        let gd = &*super::slot_meta_rt::sift_f2s_slot_gdesc(p_ptr, s_ptr, g);
                        let mut gcx: *mut HostMemCtx = ptr::null_mut();
                        sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
                            match super::slot_abi::reset_parts_gcx(p_ptr, eb) {
                                Ok(c) => {
                                    gcx = c;
                                    SiftStatus::Ok
                                }
                                Err(st) => st,
                            }
                        });
                        let g_old = super::pg_leaf::sift_pg_mcxt_switch(gcx);
                        if usize::from(gd.nrows) > sift_abi::format::SIFT_GRANULE_ROWS {
                            let msg = std::ffi::CString::new(format!(
                                "Granule {} has {} rows.",
                                g, gd.nrows
                            ))
                            .unwrap_or_default();
                            sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
                                super::pg_leaf::sift_pg_seg_corrupt(
                                    p.rel,
                                    s.part_gen,
                                    msg.as_ptr(),
                                    eb,
                                )
                            });
                        }
                        Phase::SelectedRows.visit();
                        let (mut patts, mut prows, mut npat) =
                            (ptr::null_mut(), ptr::null_mut(), 0u32);
                        sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
                            sift_pg_replace_gran_patches(gm, &mut patts, &mut prows, &mut npat, eb)
                        });
                        let mut rows = [0u16; sift_abi::format::SIFT_GRANULE_ROWS];
                        let (mut n, mut bad_row) = (0u32, 0u32);
                        let store = &*p.store.cast::<CF2Store>();
                        if !crate::scope::store::cfg::hooks::sift_rs_f2b_select_delta_patch_rows(
                            crate::scope::store::cfg::hooks::SiftRsF2bSelectDeltaPatchRowsArgs {
                                patch_atts: opt_slice(patts, npat as usize),
                                patch_rows: opt_slice(prows, npat as usize),
                                npatches: npat,
                                nrows: u32::from(gd.nrows),
                                is_table: crate::scope::store::cfg::structs::sift_pg_store_is_table(
                                    p.store,
                                ),
                                att_first: opt_slice(
                                    store.att_first,
                                    ((store.natts + 1) as u32) as usize,
                                ),
                                ncols: store.ncols as u32,
                                has_px: !s.px.is_null(),
                                want: opt_slice(want.as_ptr(), (store.ncols as u32) as usize),
                                patched_leaves: opt_slice_mut(
                                    *patched_slot,
                                    (store.ncols as u32) as usize,
                                ),
                                rows_out: rows.as_mut_ptr(),
                                nrows_out: &mut n,
                                bad_row_out: &mut bad_row,
                            },
                        ) {
                            let msg = std::ffi::CString::new(format!(
                                "Column delta row {} is outside granule {}.",
                                bad_row, g
                            ))
                            .unwrap_or_default();
                            sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
                                super::pg_leaf::sift_pg_corrupt(p.rel, msg.as_ptr(), eb)
                            });
                        }
                        if s.px.is_null()
                            && super::ops_api::sift_f2s_gran_counted(p_ptr.cast(), s_ptr.cast(), gm)
                        {
                            n = 0;
                        }
                        if u64::from(n) > rem {
                            record_replace_fallback(
                                c"delta_row_limit".as_ptr(),
                                c"column delta row limit exceeded".as_ptr(),
                            );
                            ok = false;
                        } else if n > 0 {
                            rem -= u64::from(n);
                            if crate::host::sift_mem_would_exceed(&mut mt, gd.data_len as usize)
                                || !replace_rows_rust(
                                    p_ptr,
                                    s_ptr,
                                    gm,
                                    want.as_ptr(),
                                    rows.as_mut_ptr(),
                                    n,
                                    owner,
                                )
                            {
                                ok = false;
                            }
                        }
                        let _ = super::pg_leaf::sift_pg_mcxt_switch(g_old);
                        if ok && crate::host::sift_mem_pressure(&mut mt, true) == SIFT_MEM_HARD {
                            ok = false;
                        }
                    }
                    if ok {
                        s.unseen |= s.nreplaced != 0;
                        let hr = super::slot_abi::parts_field::<bool>(p_ptr, OFF_PARTS_HAS_REPL);
                        *hr |= s.nreplaced != 0;
                    }
                }
            }
            sift_pg_replace_delta_close(rdr.as_mut_ptr().cast());
            let _ = super::pg_leaf::sift_pg_mcxt_switch(old);
            sift_pg_base::pg::frame::pg_rs_call(p.rel, |eb| {
                crate::scope::store::delta::rt::sift_host_pg_mcxt_reset(cd_cx, eb)
            });
        }
        if !ok {
            record_replace_fallback(
                c"delta_overlay_memory_limit".as_ptr(),
                c"column delta memory limit exceeded".as_ptr(),
            );
        } else {
            count_replace_updates(limit - rem);
        }
        raise_replace_peak(mt.peak_bytes as u64);
        crate::host::sift_mem_end(&mut mt);
        ok
    }
}

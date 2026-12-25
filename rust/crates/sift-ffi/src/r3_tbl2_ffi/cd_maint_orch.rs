//! Rust orchestration for `col_delta` mapcache slot building (`mc_build_slot`),
//! replacing the 140-line C loop from `src/table/f2/col_delta/maint_pg_ext.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::ffi_guard;
use crate::flip4_table_f2::cd_bridge::{
    sift_rs_mc_gens_find, sift_rs_mc_gens_free, sift_rs_mc_gens_insert, sift_rs_mc_gens_len,
    sift_rs_mc_gens_new, sift_rs_mc_gens_snapshot,
};
use crate::flip4_table_f2::cd_maint_ffi::sift_rs_mc_collect_page;
use crate::flip4_table_f2::cd_watch::{
    CSiftColDeltaWatchRead, sift_col_delta_watch_cover, sift_col_delta_watch_release,
};
use crate::guard::host_try;
use crate::r3_f2_fm_ffi::col_delta_overlay::{
    CSiftColDeltaCollector, sift_col_delta_collected, sift_col_delta_collector_free,
};
use crate::r3_tbl2_ffi::cd_api_ext::{sift_col_delta_watch_read, sift_col_delta_watch_set};
use crate::r3_tbl2_ffi::cd_dir_cov::{CSiftColDeltaDirEntry, CSiftColDeltaPrune};
use crate::r3_tbl2_ffi::cd_mapcache::{
    CMapGenResult, CSiftColDeltaWatch, sift_col_delta_part_map_unref, sift_r3_mc_map_ref,
};
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;

const SIFT_CD_ATT_TID_REMAP: i16 = 0;

#[repr(C)]
struct McNews {
    vis: *mut c_void,
    sk_ctx: *mut c_void,
    sk_fn: unsafe extern "C" fn(*mut c_void, u32) -> bool,
    settled_through: u32,
    own: bool,
    c: *mut c_void,
    tail: *mut c_void,
    gens: *mut c_void,
    ops: [usize; 5],
    tail_ops: [usize; 5],
    spg: u64,
    rpg: u64,
    rng: u32,
    g: u32,
    sg: u32,
    cut_pg: *mut c_char,
    cut_blk: u32,
    cut_used: u32,
}

use crate::r3_tbl2_ffi::pg_leaf::cd_maint::{
    cd_collector_new as sift_pg_cd_collector_new, cd_mc_map_with_try as sift_pg_cd_mc_map_with_try,
    cd_mc_vis_init as sift_pg_cd_mc_vis_init, cd_mc_watch_read_try as sift_pg_cd_mc_watch_read_try,
    cd_mem_release_os as sift_pg_cd_mem_release_os, cd_mem_trim as sift_pg_cd_mem_trim,
    cd_page_chain_pages as sift_pg_cd_page_chain_pages, cd_pm_info as sift_pg_cd_pm_info,
    cd_vt_entries as sift_pg_cd_vt_entries,
};

unsafe extern "C" fn mc_for_gen_cb(ctx: *mut c_void, pg: u64, gid: u32) -> *mut c_void {
    // SAFETY: `ctx` points to active stack `McNews`.
    unsafe {
        let n = &mut *ctx.cast::<McNews>();
        let mut col = sift_rs_mc_gens_find(n.gens, pg, gid);
        if col.is_null() {
            col = sift_pg_cd_collector_new();
            sift_rs_mc_gens_insert(n.gens, pg, col, gid);
        }
        col
    }
}

unsafe extern "C" fn mc_collect_cb(
    arg: *mut c_void,
    blk: u32,
    pg: *const c_char,
    from: u32,
) -> bool {
    // SAFETY: `arg` points to active stack `McNews`.
    unsafe {
        let n = &mut *arg.cast::<McNews>();
        let mut ok = false;
        crate::r3_tbl2_ffi::rs_void(ptr::null_mut(), |eb| {
            sift_rs_mc_collect_page(
                blk,
                pg,
                from,
                n.spg,
                n.rpg,
                n.rng,
                n.g,
                n.sg,
                n.sk_fn as *const () as *const c_void,
                n.sk_ctx,
                n.c.cast(),
                n.tail.cast(),
                n.ops.as_ptr().cast(),
                n.tail_ops.as_ptr().cast(),
                mc_for_gen_cb as *const () as *const c_void,
                arg,
                &mut n.cut_pg,
                &mut n.cut_blk,
                &mut n.cut_used,
                &mut ok,
                eb,
            )
        });
        ok
    }
}

unsafe fn collector_free_release(c: *mut c_void) {
    if c.is_null() {
        return;
    }
    // SAFETY: queries collected count and frees collector.
    unsafe {
        let n = sift_col_delta_collected(c.cast::<CSiftColDeltaCollector>());
        sift_col_delta_collector_free(c.cast::<CSiftColDeltaCollector>());
        if n >= 2048 {
            sift_pg_cd_mem_release_os((n as usize) * 32);
            sift_pg_cd_mem_trim(256 * 1024);
        }
    }
}

/// Rust implementation of `sift_r3_mc_build_slot_try`.
///
/// # Safety
/// All pointers must match `cd_mapcache_ops.rs` contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn mc_build_slot_rs(
    rel: *mut c_void,
    e: *const c_void,
    vt: *const c_void,
    ver: u64,
    vis: *mut c_void,
    a: *const CSiftColDeltaAnchor,
    spg: u64,
    rpg: u64,
    ng: u32,
    g: u32,
    sg: u32,
    bbloom: u64,
    w: *mut CSiftColDeltaWatch,
    bmap: *mut c_void,
    bgens: *const CMapGenResult,
    nbgens: c_int,
    bst: u32,
    sk_ctx: *mut c_void,
    sk_fn: unsafe extern "C" fn(*mut c_void, u32) -> bool,
    og: *mut *mut CMapGenResult,
    ong: *mut c_int,
    oskip: *mut u64,
    ocut: *mut bool,
    ost: *mut u32,
    oown: *mut bool,
    osm: *mut *mut c_void,
    oadv: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = (sift_col_delta_watch_read, sift_pg_cd_vt_entries);
    ffi_guard!(err, {
        // SAFETY: trims free pages before allocating collector/part-map buffers.
        unsafe { sift_pg_cd_mem_trim(256 * 1024) };
        let mc_gens = if spg == 0 {
            sift_rs_mc_gens_new()
        } else {
            ptr::null_mut()
        };
        struct GensGuard(*mut c_void);
        impl Drop for GensGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: frees boxed `McGens` map on exit or error.
                    unsafe { sift_rs_mc_gens_free(self.0) };
                }
            }
        }
        let _gg = GensGuard(mc_gens);

        // SAFETY: allocates collectors in current PG context.
        let (c_col, tail_col) = unsafe {
            (
                if spg != 0 {
                    sift_pg_cd_collector_new()
                } else {
                    ptr::null_mut()
                },
                sift_pg_cd_collector_new(),
            )
        };
        let mut n = McNews {
            vis,
            sk_ctx,
            sk_fn,
            settled_through: bst,
            own: false,
            c: c_col,
            tail: tail_col,
            gens: mc_gens,
            ops: [0; 5],
            tail_ops: [0; 5],
            spg,
            rpg,
            rng: ng,
            g,
            sg,
            cut_pg: ptr::null_mut(),
            cut_blk: 0,
            cut_used: 0,
        };
        // SAFETY: initializes `SiftColDeltaOps` callbacks pointing to `n` and `vis`.
        unsafe {
            sift_pg_cd_mc_vis_init(
                n.ops.as_mut_ptr().cast(),
                n.tail_ops.as_mut_ptr().cast(),
                (&raw mut n).cast(),
                vis,
            );
        }
        let tid_bit = 1u64 << ((SIFT_CD_ATT_TID_REMAP as i32) & 63);
        let pr = CSiftColDeltaPrune {
            part_gen: spg,
            attnum_bloom: if bbloom == u64::MAX {
                0
            } else {
                bbloom | tid_bit
            },
            by_granule: sg != u32::MAX,
            granule_lo: sg,
            granule_hi: sg,
        };
        let mut r =
            unsafe { core::mem::MaybeUninit::<CSiftColDeltaWatchRead>::zeroed().assume_init() };
        let mut adv = false;
        host_try(|eb| {
            // SAFETY: reads watch pages inside `SIFT_HOST_TRY`.
            unsafe {
                sift_pg_cd_mc_watch_read_try(
                    rel,
                    e,
                    vt,
                    ver,
                    a,
                    w,
                    &pr,
                    mc_collect_cb,
                    (&raw mut n).cast(),
                    &mut r,
                    &mut adv,
                    eb,
                )
            }
        })?;
        // SAFETY: initializes caller output pointers.
        unsafe {
            *og = ptr::null_mut();
            *ong = 0;
            *osm = ptr::null_mut();
            *oskip = 0;
            *ocut = false;
            *ost = n.settled_through;
            *oown = false;
        }
        let n_gens = unsafe { sift_rs_mc_gens_len(mc_gens) }.max(0) as usize;
        let mut g_pgs = vec![0u64; n_gens];
        let mut g_cols = vec![ptr::null_mut::<c_void>(); n_gens];
        let mut g_mgs = vec![0u32; n_gens];
        if n_gens > 0 {
            // SAFETY: copies snapshot into Vecs of exact capacity `n_gens`.
            unsafe {
                let _ = sift_rs_mc_gens_snapshot(
                    mc_gens,
                    g_pgs.as_mut_ptr(),
                    g_cols.as_mut_ptr(),
                    g_mgs.as_mut_ptr(),
                    n_gens as c_int,
                );
            }
        }
        let mut res: Result<(), sift_host::SiftError> = Ok(());
        if adv {
            let mut req_base = bmap;
            let has_cut = !n.cut_pg.is_null();
            // SAFETY: updates watch cover or watch set and releases watch read buffer.
            unsafe {
                if has_cut {
                    let cp = sift_pg_cd_page_chain_pages(n.cut_pg);
                    sift_col_delta_watch_cover(w.cast(), &r, cp, n.cut_blk, n.cut_pg, n.cut_used);
                    sift_host_free(n.cut_pg.cast());
                    n.cut_pg = ptr::null_mut();
                } else {
                    sift_col_delta_watch_set(w, a, &r);
                }
                *oskip = r.skipped_bloom;
                *ocut = has_cut;
                *ost = n.settled_through;
                sift_col_delta_watch_release(&mut r);
            }
            if spg != 0 {
                let mut m = ptr::null_mut();
                let st = host_try(|eb| {
                    // SAFETY: merges collector into part map inside `SIFT_HOST_TRY`.
                    unsafe {
                        sift_pg_cd_mc_map_with_try(bmap, !bmap.is_null(), n.c, spg, ng, &mut m, eb)
                    }
                });
                match st {
                    Ok(()) => {
                        // SAFETY: frees collector and allocates 1-element `CMapGenResult` in PG context.
                        unsafe {
                            collector_free_release(n.c);
                            n.c = ptr::null_mut();
                            let mut eb = SiftErrBuf::zeroed();
                            let arr = sift_host_alloc(
                                ptr::null_mut(),
                                ptr::null_mut(),
                                size_of::<CMapGenResult>(),
                                8,
                                false,
                                &mut eb,
                            )
                            .cast::<CMapGenResult>();
                            let mut m_ng = 0u32;
                            let mut m_bytes = 0usize;
                            if !m.is_null() {
                                sift_pg_cd_pm_info(m, &mut m_ng, &mut m_bytes);
                            }
                            *arr = CMapGenResult {
                                part_gen: spg,
                                map: m,
                                map_bytes: m_bytes,
                            };
                            *og = arr;
                            *ong = 1;
                            req_base = m;
                        }
                    }
                    Err(err_v) => res = Err(err_v),
                }
            } else if n_gens > 0 {
                // SAFETY: allocates `CMapGenResult[n_gens]` in PG context.
                let arr = unsafe {
                    let mut eb = SiftErrBuf::zeroed();
                    sift_host_alloc(
                        ptr::null_mut(),
                        ptr::null_mut(),
                        n_gens * size_of::<CMapGenResult>(),
                        8,
                        true,
                        &mut eb,
                    )
                    .cast::<CMapGenResult>()
                };
                // SAFETY: caller provides readable `bgens[0..nbgens]` when non-null.
                let bg_slice = unsafe { crate::guard::opt_slice(bgens, nbgens.max(0) as usize) };
                unsafe {
                    *og = arr;
                    *ong = n_gens as c_int;
                }
                for i in 0..n_gens {
                    let pg_i = g_pgs[i];
                    let mut ob = if pg_i == rpg { bmap } else { ptr::null_mut() };
                    if ob.is_null() {
                        if let Some(bg) = bg_slice.iter().find(|x| x.part_gen == pg_i) {
                            ob = bg.map;
                        }
                    }
                    let mut ob_ng = 0u32;
                    let mut ob_bytes = 0usize;
                    if !ob.is_null() {
                        // SAFETY: reads `ngranules` of existing part map.
                        unsafe { sift_pg_cd_pm_info(ob, &mut ob_ng, &mut ob_bytes) };
                    }
                    let gng = ob_ng.max(g_mgs[i] + 1);
                    let mut m = ptr::null_mut();
                    let st = host_try(|eb| {
                        // SAFETY: merges collector into part map inside `SIFT_HOST_TRY`.
                        unsafe {
                            sift_pg_cd_mc_map_with_try(
                                ob,
                                !ob.is_null(),
                                g_cols[i],
                                pg_i,
                                gng,
                                &mut m,
                                eb,
                            )
                        }
                    });
                    if let Err(err_v) = st {
                        res = Err(err_v);
                        break;
                    }
                    // SAFETY: frees collector and stores result entry.
                    unsafe {
                        collector_free_release(g_cols[i]);
                        g_cols[i] = ptr::null_mut();
                        let mut m_ng = 0u32;
                        let mut m_bytes = 0usize;
                        if !m.is_null() {
                            sift_pg_cd_pm_info(m, &mut m_ng, &mut m_bytes);
                        }
                        *arr.add(i) = CMapGenResult {
                            part_gen: pg_i,
                            map: m,
                            map_bytes: m_bytes,
                        };
                        if pg_i == rpg {
                            req_base = m;
                        }
                    }
                }
            }
            if res.is_ok() {
                let mut rb_ng = 0u32;
                let mut rb_bytes = 0usize;
                if !req_base.is_null() {
                    // SAFETY: reads `ngranules` of `req_base`.
                    unsafe { sift_pg_cd_pm_info(req_base, &mut rb_ng, &mut rb_bytes) };
                }
                if !req_base.is_null() && rb_ng > ng {
                    adv = false;
                    // SAFETY: unrefs any maps built in `*og` and frees `*og`.
                    unsafe {
                        if !(*og).is_null() {
                            let cnt = (*ong).max(0) as usize;
                            for i in 0..cnt {
                                sift_col_delta_part_map_unref((*(*og).add(i)).map);
                            }
                            sift_host_free((*og).cast());
                            *og = ptr::null_mut();
                            *ong = 0;
                        }
                    }
                } else {
                    let mut sm = ptr::null_mut();
                    let st = host_try(|eb| {
                        // SAFETY: merges tail collector into `req_base` inside `SIFT_HOST_TRY`.
                        unsafe {
                            if sift_col_delta_collected(n.tail.cast::<CSiftColDeltaCollector>())
                                == 0
                            {
                                sm = sift_r3_mc_map_ref(req_base);
                                SiftStatus::Ok
                            } else {
                                sift_pg_cd_mc_map_with_try(
                                    req_base, false, n.tail, rpg, ng, &mut sm, eb,
                                )
                            }
                        }
                    });
                    match st {
                        Ok(()) => unsafe { *osm = sm },
                        Err(err_v) => res = Err(err_v),
                    }
                }
            }
        }
        // SAFETY: cleans up remaining collectors and cut page.
        unsafe {
            for col in g_cols {
                collector_free_release(col);
            }
            if !n.cut_pg.is_null() {
                sift_host_free(n.cut_pg.cast());
            }
            collector_free_release(n.c);
            collector_free_release(n.tail);
            *oadv = adv;
        }
        res
    })
}

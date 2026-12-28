use crate::cd::bridge::{
    sift_rs_mc_gens_find, sift_rs_mc_gens_free, sift_rs_mc_gens_insert, sift_rs_mc_gens_len,
    sift_rs_mc_gens_new, sift_rs_mc_gens_snapshot,
};
use crate::cd::delta_events::{sift_col_delta_watch_read, sift_col_delta_watch_set};
use crate::cd::dir_cov_pg::CSiftColDeltaPrune;
use crate::cd::maint::{SiftRsMcCollectPageArgs, sift_rs_mc_collect_page};
use crate::cd::mapcache::{
    CMapGenResult, CSiftColDeltaWatch, sift_col_delta_part_map_unref, sift_r3_mc_map_ref,
};
use crate::cd::watch::{
    CSiftColDeltaWatchRead, sift_col_delta_watch_cover, sift_col_delta_watch_release,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::SIFT_CD_ATT_TID_REMAP;
use crate::guard::opt_slice;
use crate::host::{sift_col_delta_collected, sift_col_delta_collector_free};
use crate::types::CSiftColDeltaCollector;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::c::{sift_host_alloc, sift_host_free};
use sift_pg_base::guard::call_host;
use sift_pg_base::guard::opt_slice_mut;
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
use crate::leaf::cd_maint::{
    CdMcWatchReadTryArgs, cd_collector_new, cd_mc_map_with_try, cd_mc_vis_init,
    cd_mc_watch_read_try, cd_mem_trim, cd_page_chain_pages, cd_pm_info, cd_vt_entries,
};
unsafe extern "C" fn mc_for_gen_cb(ctx: *mut c_void, pg: u64, gid: u32) -> *mut c_void {
    unsafe {
        let n = &mut *ctx.cast::<McNews>();
        let mut col = sift_rs_mc_gens_find(n.gens.cast(), pg, gid);
        if col.is_null() {
            col = cd_collector_new();
            sift_rs_mc_gens_insert(n.gens.cast(), pg, col, gid);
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
    unsafe {
        let n = &mut *arg.cast::<McNews>();
        let mut ok = false;
        crate::common::rs_void(ptr::null_mut(), |eb| {
            sift_rs_mc_collect_page(SiftRsMcCollectPageArgs {
                blk,
                pg,
                from,
                spg: n.spg,
                rpg: n.rpg,
                rng: n.rng,
                g: n.g,
                sg: n.sg,
                sk_fn: n.sk_fn as *const () as *const c_void,
                sk_ctx: n.sk_ctx,
                c: n.c.cast(),
                tail: n.tail.cast(),
                ops: n.ops.as_ptr().cast(),
                tail_ops: n.tail_ops.as_ptr().cast(),
                for_gen_fn: mc_for_gen_cb as *const () as *const c_void,
                for_gen_ctx: arg,
                cut_pg_io: &mut n.cut_pg,
                cut_blk_io: &mut n.cut_blk,
                cut_used_io: &mut n.cut_used,
                ok_out: &mut ok,
                err: eb,
            })
        });
        ok
    }
}
unsafe fn collector_free_release(c: *mut CSiftColDeltaCollector) {
    if c.is_null() {
        return;
    }
    unsafe {
        let n = sift_col_delta_collected(c.cast::<CSiftColDeltaCollector>());
        sift_col_delta_collector_free(c.cast::<CSiftColDeltaCollector>());
        if n >= 2048 {
            crate::host::sift_mem_release_os((n as usize) * 32);
            cd_mem_trim(256 * 1024);
        }
    }
}
pub struct McBuildSlotRsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub rel: *mut HostRel,
    pub e: *const c_void,
    pub vt: *const c_void,
    pub ver: u64,
    pub vis: *mut c_void,
    pub a: *const CSiftColDeltaAnchor,
    pub spg: u64,
    pub rpg: u64,
    pub ng: u32,
    pub g: u32,
    pub sg: u32,
    pub bbloom: u64,
    pub w: *mut CSiftColDeltaWatch,
    pub bmap: *mut c_void,
    pub bgens: *const CMapGenResult,
    pub nbgens: c_int,
    pub bst: u32,
    pub sk_ctx: *mut c_void,
    pub sk_fn: unsafe extern "C" fn(*mut c_void, u32) -> bool,
    pub og: &'a0 mut *mut CMapGenResult,
    pub ong: &'a1 mut c_int,
    pub oskip: &'a2 mut u64,
    pub ocut: &'a3 mut bool,
    pub ost: &'a4 mut u32,
    pub oown: &'a5 mut bool,
    pub osm: &'a6 mut *mut c_void,
    pub oadv: &'a7 mut bool,
    pub err: &'a8 mut SiftErrBuf,
}
impl core::fmt::Debug for McBuildSlotRsArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("McBuildSlotRsArgs").finish_non_exhaustive()
    }
}
pub unsafe fn mc_build_slot_rs(
    McBuildSlotRsArgs {
        rel,
        e,
        vt,
        ver,
        vis,
        a,
        spg,
        rpg,
        ng,
        g,
        sg,
        bbloom,
        w,
        bmap,
        bgens,
        nbgens,
        bst,
        sk_ctx,
        sk_fn,
        og,
        ong,
        oskip,
        ocut,
        ost,
        oown,
        osm,
        oadv,
        err,
    }: McBuildSlotRsArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let _ = (sift_col_delta_watch_read, cd_vt_entries);
        {
            let _f = || {
                cd_mem_trim(256 * 1024);
                let mc_gens = if spg == 0 {
                    sift_rs_mc_gens_new()
                } else {
                    ptr::null_mut()
                };
                struct GensGuard(*mut c_void);
                impl Drop for GensGuard {
                    fn drop(&mut self) {
                        if !self.0.is_null() {
                            unsafe { sift_rs_mc_gens_free(self.0.cast()) };
                        }
                    }
                }
                let _gg = GensGuard(mc_gens);
                let (c_col, tail_col) = (
                    if spg != 0 {
                        cd_collector_new()
                    } else {
                        ptr::null_mut()
                    },
                    cd_collector_new(),
                );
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
                cd_mc_vis_init(
                    n.ops.as_mut_ptr().cast(),
                    n.tail_ops.as_mut_ptr().cast(),
                    (&raw mut n).cast(),
                    vis,
                );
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
                let mut r = CSiftColDeltaWatchRead::default();
                let mut adv = false;
                cd_mc_watch_read_try(CdMcWatchReadTryArgs {
                    rel,
                    e,
                    vt: vt.cast(),
                    ver,
                    a,
                    w,
                    pr: &pr,
                    v: mc_collect_cb,
                    arg: (&raw mut n).cast(),
                    r: &mut r,
                    out_adv: &mut adv,
                })?;
                *og = ptr::null_mut();
                *ong = 0;
                *osm = ptr::null_mut();
                *oskip = 0;
                *ocut = false;
                *ost = n.settled_through;
                *oown = false;
                let n_gens = sift_rs_mc_gens_len(mc_gens.cast()).max(0) as usize;
                let mut g_pgs = vec![0u64; n_gens];
                let mut g_cols = vec![ptr::null_mut(); n_gens];
                let mut g_mgs = vec![0u32; n_gens];
                if n_gens > 0 {
                    {
                        let _ = sift_rs_mc_gens_snapshot(
                            mc_gens,
                            opt_slice_mut(g_pgs.as_mut_ptr(), (n_gens as c_int).max(0) as usize),
                            g_cols.as_mut_ptr(),
                            opt_slice_mut(g_mgs.as_mut_ptr(), (n_gens as c_int).max(0) as usize),
                            n_gens as c_int,
                        );
                    }
                }
                let mut res: Result<(), sift_host::SiftError> = Ok(());
                if adv {
                    let mut req_base = bmap;
                    let has_cut = !n.cut_pg.is_null();
                    if has_cut {
                        let cp = cd_page_chain_pages(n.cut_pg);
                        sift_col_delta_watch_cover(w, &r, cp, n.cut_blk, n.cut_pg, n.cut_used);
                        sift_host_free(n.cut_pg);
                        n.cut_pg = ptr::null_mut();
                    } else {
                        sift_col_delta_watch_set(w, a, &r);
                    }
                    *oskip = r.skipped_bloom;
                    *ocut = has_cut;
                    *ost = n.settled_through;
                    sift_col_delta_watch_release(&mut r);
                    if spg != 0 {
                        let mut m = ptr::null_mut();
                        let st =
                            cd_mc_map_with_try(bmap.cast(), !bmap.is_null(), n.c, spg, ng, &mut m);
                        match st {
                            Ok(()) => {
                                collector_free_release(n.c.cast());
                                n.c = ptr::null_mut();
                                let mut eb = SiftErrBuf::default();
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
                                    cd_pm_info(m, &mut m_ng, &mut m_bytes);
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
                            Err(err_v) => res = Err(err_v),
                        }
                    } else if n_gens > 0 {
                        let arr = {
                            let mut eb = SiftErrBuf::default();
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
                        let bg_slice = opt_slice(bgens, nbgens.max(0) as usize);
                        *og = arr;
                        *ong = n_gens as c_int;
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
                                cd_pm_info(ob, &mut ob_ng, &mut ob_bytes);
                            }
                            let gng = ob_ng.max(g_mgs[i] + 1);
                            let mut m = ptr::null_mut();
                            let st = cd_mc_map_with_try(
                                ob.cast(),
                                !ob.is_null(),
                                g_cols[i],
                                pg_i,
                                gng,
                                &mut m,
                            );
                            if let Err(err_v) = st {
                                res = Err(err_v);
                                break;
                            }
                            {
                                collector_free_release(g_cols[i].cast());
                                g_cols[i] = ptr::null_mut();
                                let mut m_ng = 0u32;
                                let mut m_bytes = 0usize;
                                if !m.is_null() {
                                    cd_pm_info(m, &mut m_ng, &mut m_bytes);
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
                            cd_pm_info(req_base, &mut rb_ng, &mut rb_bytes);
                        }
                        if !req_base.is_null() && rb_ng > ng {
                            adv = false;
                            if !(*og).is_null() {
                                let cnt = (*ong).max(0) as usize;
                                for i in 0..cnt {
                                    sift_col_delta_part_map_unref((*(*og).add(i)).map.cast());
                                }
                                sift_host_free(*og);
                                *og = ptr::null_mut();
                                *ong = 0;
                            }
                        } else {
                            let mut sm = ptr::null_mut();
                            let st = call_host(|eb| {
                                if sift_col_delta_collected(n.tail.cast::<CSiftColDeltaCollector>())
                                    == 0
                                {
                                    sm = sift_r3_mc_map_ref(req_base.cast());
                                    SiftStatus::Ok
                                } else {
                                    crate::guard::run_ffi(eb, || {
                                        cd_mc_map_with_try(
                                            req_base.cast(),
                                            false,
                                            n.tail,
                                            rpg,
                                            ng,
                                            &mut sm,
                                        )
                                    })
                                }
                            });
                            match st {
                                Ok(()) => *osm = sm,
                                Err(err_v) => res = Err(err_v),
                            }
                        }
                    }
                }
                for col in g_cols {
                    collector_free_release(col.cast());
                }
                if !n.cut_pg.is_null() {
                    sift_host_free(n.cut_pg);
                }
                collector_free_release(n.c.cast());
                collector_free_release(n.tail.cast());
                *oadv = adv;
                res
            };
            crate::guard::run_ffi(err, _f)
        }
    }
}

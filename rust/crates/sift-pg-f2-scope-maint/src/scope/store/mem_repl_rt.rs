use super::mem_replace::CSiftF2Mem;
#[cfg(feature = "testing")]
use super::pg_leaf::debug2_str;
use super::structs::{CScopeParts, CScopeSlot};
use crate::scope::store::Phase;
use crate::scope::store::absorb_delta_rt::granule_counted;
use crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_is_mem_leaf;
use crate::scope::store::cfg::rt::col_meta;
use crate::scope::store::cfg::structs::{CColDef, CF2Store, CRowBuf, CScopeCfgFull};
use crate::scope::store::pg::{
    count_replace_updates, count_replaced_pages, count_replaced_partitions, raise_replace_peak,
    record_replace_fallback, sift_pg_mem_bytes_raw, sift_pg_mem_code_lookup_raw, sift_pg_mem_open_rel,
    sift_pg_replace_patch_rb,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftStatus};
use sift_f2_scope_store::hooks_exec2::{filter_live_replaced_rows, select_delta_patch_rows};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::col_delta::srv_scan::part_deltas;
use sift_pg_f2_storage::storage::col_delta::view::{GranuleDeltas, PartDeltas};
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
pub(crate) fn sift_f2b_hook_mem_leaf(d: &CColDef) -> bool {
    let m = col_meta(d, false, false);
    sift_rs_f2b_cfg_is_mem_leaf(&m)
}
pub(crate) use crate::scope::store::pg::sift_pg_keystore_close as sift_f2b_hook_mem_release_close;
pub(crate) use crate::scope::store::pg::sift_pg_keystore_open_refresh as sift_f2b_hook_mem_hold_open;
pub(crate) fn sift_f2b_hook_mem_bytes_run(
    m_ptr: &mut CSiftF2Mem,
    code: i64,
    len: &mut u32,
    ptr_out: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    let m = &*m_ptr;
    unsafe {
        sift_pg_mem_bytes_raw(
            m.map.as_mut(),
            m.store.cast::<sift_abi::handles::SiftF2Store>().as_mut(),
            code,
            len,
            ptr_out,
        )
    }
}
pub(crate) fn sift_f2b_hook_mem_code_lookup(m: &CSiftF2Mem, bytes: &[u8]) -> Result<(bool, i64), sift_host::SiftError> {
    let mut code = 0;
    let mut found = false;
    unsafe {
        sift_pg_mem_code_lookup_raw(
            m.map.as_mut(),
            m.store.cast::<sift_abi::handles::SiftF2Store>().as_mut(),
            bytes,
            &mut code,
            &mut found,
        )
    }?;
    Ok((found, code))
}
pub(crate) use crate::scope::store::pg::sift_pg_keymap_bytes as sift_f2b_hook_keymap_bytes;
pub(crate) use crate::scope::store::pg::sift_pg_keystore_word_codes as sift_f2b_hook_keystore_word_codes;
pub(crate) use crate::scope::store::pg::sift_pg_mem_read_strs as sift_f2b_hook_mem_read_strs;
pub(crate) fn sift_f2b_hook_mem_log_cache(_n: u32, _lookups: u32, _hits: u32) {
    #[cfg(feature = "testing")]
    debug2_str(&format!("scope mem str cache: n={_n} lookups={_lookups} hits={_hits}"));
}
pub(crate) fn sift_f2b_hook_mem_open_init(
    heap: &HostRel,
    index: &HostRel,
    store: Option<&CF2Store>,
    sc_ptr: &CScopeCfgFull,
    write: bool,
    map: &mut *mut sift_pg_base::abi::engine::CSiftKeyMap,
    oid: &mut u32,
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok = false;
        let sc = sc_ptr;
        if let Some(st) = store {
            let col = { (*st.schema).cols.add(sc.member_leaf as usize) };
            if !{ sift_f2b_hook_mem_leaf(&*col) } {
                return Ok(());
            }
        }
        let rs = { sift_pg_mem_open_rel(heap.as_ptr(), index.as_ptr(), sc.spec.cast(), write, map, oid) };
        if rs.is_ok() {
            *ok = true;
        }
        rs
    }
}
pub(crate) fn sift_f2b_hook_mem_slab_cell(
    sc_ptr: &CScopeCfgFull,
    rb_ptr: &CRowBuf,
    r: i32,
    nl: &mut bool,
    iv: &mut i64,
    sp: &mut *const c_char,
    sl: &mut u32,
    mem: &mut *mut CSiftF2Mem,
) {
    unsafe {
        let (sc, rb) = (&*sc_ptr, &*rb_ptr);
        let ml = sc.member_leaf as usize;
        let is_null = { *(*rb.isnull.add(ml)).add(r as usize) };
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
use crate::abi::consts::{SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_MEM_HARD};
use crate::f2::consts::SIFT_F2S_SRC_PART;
use crate::f2::scope::common::SIFT_F2S_NEED_ALL;
fn replace_rows_inner(
    p_ptr: &CScopeParts,
    s: &CScopeSlot,
    changed: GranuleDeltas<'_>,
    want: &[bool],
    rows: &[u16],
    owner: &HostMemCtx,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (p, g, n) = (p_ptr, changed.id(), rows.len() as u32);
        let dv = super::slot_meta_rt::sift_f2s_slot_dv(p_ptr, s, g);
        let mut dead = [0u16; sift_abi::format::SIFT_GRANULE_ROWS];
        let mut nd = 0u32;
        if !dv.is_null() {
            super::slot_abi::sift_pg_w5a_dv_visible_rows(dv, p.snap, dead.as_mut_ptr(), dead.len() as u32, &mut nd)?;
        }
        let mut gd: sift_abi::ffi::CSiftGranuleDesc = FromZeros::new_zeroed();
        let rec = super::slot_rt::sift_f2s_slot_granule_cols(p_ptr, s, g, &want, &mut gd);
        let xmin = super::query_rt::sift_pg_vis_snap_xmin(p.snap);
        let mut vers: *mut [u32; 2] = ptr::null_mut();
        if !super::slot_abi::sift_pg_w5a_vis_granule_inserts_settled(
            &*(&raw const s.d).cast(),
            &*(&raw const gd).cast(),
            xmin,
        ) {
            let gdir = super::slot_meta_rt::sift_f2s_slot_gdir(p_ptr, s);
            super::slot_abi::sift_pg_w5a_part_read_vers(
                p.base_relation(),
                &mut *s.part.get(),
                gdir.as_ref(),
                g,
                &mut vers,
            )?;
        }
        Phase::ReplaceRows.visit();
        let rec_bytes = sift_pg_base::guard::opt_slice(rec.cast::<u8>(), gd.data_len as usize);
        let rb =
            sift_pg_replace_patch_rb(p_ptr, s, Some(changed.map()), &want, Some(&rows[..n as usize]), rec_bytes, &gd)?;
        if !crate::scope::store::over::delta_rt::sift_f2s_rows_exact(p_ptr, &*rb) {
            record_replace_fallback(c"delta_unsupported_patch", c"patched columns cannot be decoded exactly");
            return Ok(false);
        }
        let inserted: Option<Vec<bool>> = (!vers.is_null()).then(|| {
            let xc = p_ptr.xc.as_ptr().cast();
            let versions = rows.iter().map(|&r| *vers.add(usize::from(r)));
            versions.map(|v| super::slot_abi::sift_pg_w5a_vis_inserted_cached(xc, v[0], v[1])).collect()
        });
        let (encoded, live) = filter_live_replaced_rows(g, rows, &dead[..nd as usize], inserted.as_deref());
        opt_slice_mut(s.replaced.get().add(s.nreplaced.get() as usize), encoded.len()).copy_from_slice(&encoded);
        s.nreplaced.set(s.nreplaced.get() + (n));
        let _mcxt_old = sift_pg_base::pg::PgMcxtGuard::switch(owner.as_ptr());
        if p.added.get().is_null() {
            p.added.set(crate::scope::store::over::rt::sift_f2s_rowset_new(p_ptr, true).cast());
        }
        let s_idx = p.slot_index(s) as u32;
        crate::scope::store::over::rt::sift_f2s_added_rows(
            &mut *p.added.get(),
            p_ptr,
            &*rb,
            s.px.get().cast::<crate::shared::CSiftPendDelIndex>().as_ref(),
            SIFT_F2S_SRC_PART | s_idx,
            g,
            Some(&live),
        );
        drop(_mcxt_old);
        Ok(true)
    }
}
fn replacements_inner(p: &CScopeParts, cap: u64, eligible: u64) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let limit = sift_f2_scope_store::hooks_exec2::replacement_row_limit(cap, eligible);
        let mut rem = limit;
        let owner = p.cx;
        let mut mt: sift_pg_base::abi::engine::CMemTracker = FromZeros::new_zeroed();
        let mut ok = true;
        let mut read = vec![false; p.mr.n.max(1) as usize];
        Phase::Replacements.visit();
        crate::scope::store::types::gate_scope_deltas()?;
        sift_mem_init((&raw mut mt).cast(), c"scope column delta".as_ptr(), owner, false, 0, 1, 1);
        crate::host::sift_mem_rebase(&mut mt);
        let total_slots = (p.n.get() + p.nadd).max(0) as usize;
        for i in 0..total_slots {
            if !ok {
                break;
            }
            let s = &p.slots()[i];
            let k = s.partition.get();
            if k < 0 || s.pruned.get() || s.part_gen == 0 || !(*p.tails.add(k as usize)).has_col_delta {
                continue;
            }
            let patched_slot = p.patched_leaves.as_ptr();
            if (*patched_slot).is_null() {
                let ncols = p.f2_store().ncols.max(1) as usize;
                let mut pl: *mut u8 = ptr::null_mut();
                crate::call_host_ptr(|eb| {
                    pl = crate::c::sift_host_alloc(owner, ptr::null_mut(), ncols, 0, true, eb);
                    if pl.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
                })?;
                *patched_slot = pl.cast();
            }
            if !read[k as usize] {
                count_replaced_partitions(1);
                read[k as usize] = true;
            }
            let cd_cx = p.cd_cx.get(p, c"sift scope column delta")?;
            {
                let _mcxt_old = sift_pg_base::pg::PgMcxtGuard::switch(cd_cx);
                Phase::ReplacePart.visit();
                let sc = p.cfg();
                let part = super::slot_abi::slot_part_open(p, s);
                let wex = if sc.nrings > 1 { ((1u32 << (sc.nrings - 1)) - 1) as u8 } else { 0 };
                let cd_flags = (*p.tails.add(k as usize)).col_delta.flags;
                let td = sc.time_leaf >= 0
                    && if !crate::scope::store::cfg::structs::sift_pg_rel_is_index(p.relation().as_ptr()) {
                        (cd_flags & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1)) != 0
                    } else {
                        let [tc0, tc1] = p.store().spec.time_cols;
                        (tc0 - 1 == sc.time_leaf && (cd_flags & SIFT_CDLA_DIRTY_TIME0) != 0)
                            || (tc1 - 1 == sc.time_leaf && (cd_flags & SIFT_CDLA_DIRTY_TIME1) != 0)
                    };
                let mask = if !td && !p.meta.is_null() && (!p.keys.is_empty() || !p.added_span.all) {
                    p.keys_mask(&p.added_span)?
                } else {
                    crate::f2::cube::abi::SiftScopeReadMaskC::default()
                };
                let tracker = &raw mut mt;
                let deltas = part_deltas(
                    sift_pg_base::pg::context(cd_cx),
                    p.relation(),
                    &p.mr.entries()[k as usize],
                    p.tails.add(k as usize).as_ref(),
                    p.mr.version,
                    &*part,
                    &mut *p.xc.as_ptr().cast(),
                    |pages| {
                        count_replaced_pages(pages as u64);
                        Phase::MapPeak.visit();
                        crate::host::sift_mem_used(tracker);
                        Ok(())
                    },
                )?;
                if mt.peak_bytes > mt.budget || mt.admit_denied {
                    ok = false;
                } else if let Some(deltas) = deltas.as_deref().map(|m| PartDeltas::new(m)) {
                    s.column(p, sc.member_leaf)?;
                    if s.map.get().is_some() {
                        record_replace_fallback(c"delta_schema_conversion", c"column delta requires schema conversion");
                        ok = false;
                    } else {
                        let store = p.f2_store();
                        let part_ncols = (*part).hdr().ncols as usize;
                        let mut want = vec![false; part_ncols.max(store.ncols.max(1) as usize)];
                        super::ent_rt::sift_f2s_project_want(
                            p,
                            s,
                            p.cfg(),
                            p.need,
                            SIFT_F2S_NEED_ALL,
                            wex,
                            p.excl_leaf,
                            &mut want,
                        );
                        if let Some(predicate) = p.predicate() {
                            predicate.mark_read(p, s, &mut want)?;
                        }
                        let alloc_n = deltas.npatches().min(rem).max(1) as usize * core::mem::size_of::<u64>();
                        let mut rp: *mut u8 = ptr::null_mut();
                        crate::call_host_ptr(|eb| {
                            rp = crate::c::sift_host_alloc(owner, ptr::null_mut(), alloc_n, 0, false, eb);
                            if rp.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
                        })?;
                        s.replaced.set(rp.cast());
                        for changed in deltas.granules() {
                            if !ok {
                                break;
                            }
                            let g = changed.id();
                            if g < s.phys_first || g >= s.phys_first + s.ng {
                                continue;
                            }
                            if !crate::f2::cube::mask::sift_rmask_want_span(&mask, s.base + (g - s.phys_first), 1) {
                                continue;
                            }
                            let gd = super::slot_meta_rt::sift_f2s_slot_gdesc(p, s, g);
                            let gcx = p.granule_cx()?;
                            let _mcxt_g_old = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
                            if usize::from(gd.nrows) > sift_abi::format::SIFT_GRANULE_ROWS {
                                let msg = std::ffi::CString::new(format!("Granule {} has {} rows.", g, gd.nrows))
                                    .unwrap_or_default();
                                super::pg_leaf::sift_pg_seg_corrupt(p.relation().as_ptr(), s.part_gen, msg.as_ptr())?;
                            }
                            Phase::SelectedRows.visit();
                            let patches: Vec<(i16, u32)> =
                                changed.patches().map(|patch| (patch.attnum(), u32::from(patch.row()))).collect();
                            let selected = select_delta_patch_rows(
                                &patches,
                                u32::from(gd.nrows),
                                crate::scope::store::cfg::structs::sift_pg_store_is_table(p.store_ptr()),
                                opt_slice(store.att_first, store.natts as usize + 1),
                                store.ncols as usize,
                                !s.px.get().is_null(),
                                &want,
                                opt_slice_mut(*patched_slot, store.ncols as usize),
                            );
                            let mut rows = match selected {
                                Ok(rows) => rows,
                                Err(row) => {
                                    let msg = format!("Column delta row {row} is outside granule {g}.");
                                    let msg = std::ffi::CString::new(msg).unwrap_or_default();
                                    super::pg_leaf::sift_pg_corrupt(p.relation().as_ptr(), msg.as_ptr())?;
                                    Vec::new()
                                }
                            };
                            if s.px.get().is_null() && granule_counted(p, s, changed) {
                                rows.clear();
                            }
                            let n = rows.len() as u32;
                            if u64::from(n) > rem {
                                record_replace_fallback(c"delta_row_limit", c"column delta row limit exceeded");
                                ok = false;
                            } else if n > 0 {
                                rem -= u64::from(n);
                                if crate::host::sift_mem_would_exceed(&mut mt, gd.data_len as usize)
                                    || !replace_rows_inner(
                                        p,
                                        s,
                                        changed,
                                        &want,
                                        &rows,
                                        sift_pg_base::pg::context(owner),
                                    )?
                                {
                                    ok = false;
                                }
                            }
                            drop(_mcxt_g_old);
                            if ok && crate::host::sift_mem_pressure(&mut mt, true) == SIFT_MEM_HARD {
                                ok = false;
                            }
                        }
                        if ok {
                            s.unseen.set(s.unseen.get() | (s.nreplaced.get() != 0));
                            let hr = p.has_replacements.as_ptr();
                            *hr |= s.nreplaced.get() != 0;
                        }
                    }
                }
            }
            p.cd_cx.reset(p, c"sift scope column delta")?;
        }
        if !ok {
            record_replace_fallback(c"delta_overlay_memory_limit", c"column delta memory limit exceeded");
        } else {
            count_replace_updates(limit - rem);
        }
        raise_replace_peak(mt.peak_bytes as u64);
        crate::host::sift_mem_end(&mut mt);
        Ok(ok)
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_replacements(p_ptr: &CScopeParts, cap: u64, eligible: u64) -> bool => { crate::pg_result_val(Some(p_ptr.relation()), || replacements_inner(p_ptr, cap, eligible)) };
}

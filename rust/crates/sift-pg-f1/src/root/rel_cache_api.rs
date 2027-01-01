use super::rel_cache::*;
use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::abi::ws::SiftColLeafMemoC;
use crate::bm25::SiftSegEntry;
use crate::root::pg_callbacks::{dir_read_snap, mcxt_delete};
use crate::root::relation_access::{SiftColPreStatsC, rc_index_meta_read_rs};
use crate::seg::SiftColLeafStatsC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::prune::gorder_chunks;
use crate::seg::segment::Segment;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) unsafe fn col_gorder_chunks_impl(
    index: &HostRel,
    leaf: c_int,
    flags: u32,
    complete_only: bool,
) -> Result<f64, SiftError> {
    unsafe {
        let RcFoldCtx { cx, .. } = rc_fold_begin_ctx(index, 0)?;
        let res: Result<f64, SiftError> = (|| {
            let (snap, segs, nsegs, _, _, _, _, _, _) = dir_read_snap(index, 1, false, false)?;
            let mut total = 0.0f64;
            let loop_res: Result<(), SiftError> = (|| {
                if nsegs > 0 && !segs.is_null() {
                    let slice = crate::guard::opt_slice(segs, nsegs.max(0) as usize);
                    for e in slice {
                        if e.kind == SIFT_SEG_IMMUTABLE {
                            let seg = cseg_open_impl(
                                index.as_ptr(),
                                e as *const SiftSegEntry,
                                sift_pg_base::pg::context(cx),
                            )?;
                            let r = gorder_chunks(Segment::from_raw(seg), leaf, flags, complete_only);
                            let cr = cseg_close_impl(seg);
                            let c = r?;
                            cr?;
                            total += c;
                        }
                    }
                }
                Ok(())
            })();
            if !snap.is_null() {
                crate::execution_kernels::sift_dir_free(snap.cast());
            }
            loop_res?;
            Ok(total)
        })();
        mcxt_delete(cx);
        res
    }
}
pub unsafe fn col_pre_stats_impl(index: &HostRel, scope: bool) -> Result<*const c_void, SiftError> {
    unsafe {
        let _ = leaf_cache_entry(index, None)?;
        let (key, _, _, _) = rc_index_info(index)?;
        let cls_i = usize::from(scope);
        let existing = with_cache_state(|st| st.entries.get(&key).map_or(ptr::null_mut(), |e| e.cls[cls_i].pre));
        if !existing.is_null() {
            return Ok(existing.cast_const().cast());
        }
        let sz = size_of::<SiftColPreStatsC>();
        let mut pre_buf = SiftColPreStatsC {
            units: 0.0,
            dim: [0.0; crate::abi::consts::SIFT_COL_MAX_COLS],
            mm: [0.0; crate::abi::consts::SIFT_COL_MAX_COLS],
            roll: [0.0; crate::abi::consts::SIFT_COL_MAX_COLS],
            rows: 0.0,
            gunits: 0.0,
            rgroups: 0.0,
            sunits: 0.0,
            sgroups: 0.0,
        };
        let (snap, segs, nsegs, _, _, _, _, _, _) = dir_read_snap(index, 1, scope, false)?;
        let fold_r =
            fold_segments(index, crate::guard::opt_slice(segs, nsegs.max(0) as usize), FoldTarget::Pre(&mut pre_buf));
        if !snap.is_null() {
            crate::execution_kernels::sift_dir_free(snap.cast());
        }
        fold_r?;
        let _ = leaf_cache_entry(index, None)?;
        let Some(entry_cx) = with_cache_state(|st| st.entries.get(&key).map(|e| e.cx)) else {
            return Err(SiftError::invalid("leaf cache entry missing"));
        };
        let pre_ptr = {
            let p = crate::common::alloc_huge_in(entry_cx, sz, false)?;
            p.cast::<SiftColPreStatsC>().write(pre_buf);
            p
        };
        with_cache_state(|st| {
            if let Some(e) = st.entries.get_mut(&key)
                && e.cx == entry_cx
            {
                e.cls[cls_i].pre = pre_ptr.cast();
            }
        });
        Ok(pre_ptr.cast_const().cast())
    }
}
unsafe fn col_index_meta_impl(
    index: &HostRel,
    mut memo: Option<&mut SiftColLeafMemoC>,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut plan = 0u64;
        let cx = sift_col_plan_memo(&mut plan);
        let (key, _, _, _) = rc_index_info(index)?;
        let has_memo = memo.is_some();
        if cx.is_null() {
            let (meta, snap) = rc_index_meta_read_rs(index)?;
            let lres = if has_memo {
                leaf_cache_entry(index, snap.cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>().as_ref())
                    .map(|(l0, _, l1, _)| (l0, l1))
            } else {
                Ok((ptr::null(), ptr::null()))
            };
            if !snap.is_null() {
                crate::execution_kernels::sift_dir_free(snap.cast());
            }
            let (l0, l1) = lres?;
            if let Some(m) = memo.as_deref_mut() {
                m.leaves = l0.cast();
                m.scope_leaves = l1.cast();
            }
            return Ok(meta);
        }
        let cached = with_cache_state(|st| {
            if st.meta_plan != plan {
                st.meta_memo.clear();
                st.meta_plan = plan;
            }
            st.meta_memo.get(&key).map(|m| (m.meta, m.leaves, m.scope_leaves))
        });
        if let Some((meta, leaves, scope_leaves)) = cached {
            if let Some(m) = memo.as_deref_mut() {
                m.leaves = leaves.cast();
                m.scope_leaves = scope_leaves.cast();
            }
            return Ok(meta);
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let read_r = rc_index_meta_read_rs(index);
        let (meta, lres) = match read_r {
            Ok((meta, snap)) => {
                let lr = if has_memo {
                    leaf_cache_entry(index, snap.cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>().as_ref())
                        .map(|(l0, _, l1, _)| (l0, l1))
                } else {
                    Ok((ptr::null(), ptr::null()))
                };
                if !snap.is_null() {
                    crate::execution_kernels::sift_dir_free(snap.cast());
                }
                (meta, lr)
            }
            Err(e) => (ptr::null_mut(), Err(e)),
        };
        drop(_old_mcxt);
        let (l0, l1) = lres?;
        with_cache_state(|st| {
            if st.meta_plan == plan {
                st.meta_memo.insert(key, MetaMemoEntry { meta, leaves: l0, scope_leaves: l1 });
            }
        });
        if let Some(m) = memo.as_deref_mut() {
            m.leaves = l0.cast();
            m.scope_leaves = l1.cast();
        }
        Ok(meta)
    }
}
pub unsafe extern "C" fn sift_col_leaf_stats(index: *mut HostRel, scope: bool) -> *const SiftColLeafStatsC {
    cache_value(|| {
        let (ls0, _, ls1, _) = leaf_cache_entry(unsafe { &*index }, None)?;
        Ok(if scope { ls1 } else { ls0 })
    })
}
pub unsafe extern "C" fn sift_col_zones(index: *mut HostRel, scope: bool) -> *const c_void {
    cache_value(|| {
        let (_, z0, _, z1) = leaf_cache_entry(unsafe { &*index }, None)?;
        Ok(if scope { z1 } else { z0 })
    })
}
pub unsafe extern "C" fn sift_col_index_meta(index: *mut HostRel, memo: *mut SiftColLeafMemoC) -> *mut c_void {
    unsafe { cache_value(|| col_index_meta_impl(&*index, memo.as_mut())) }
}
#[cfg(feature = "testing")]
pub unsafe fn col_leaf_fold_check_impl(index: &HostRel) -> Result<(c_int, c_int, bool), SiftError> {
    unsafe {
        let (snap, segs, nsegs, _, _, _, _, _, _) = dir_read_snap(index, 1, false, false)?;
        let n = crate::guard::opt_slice(segs, nsegs.max(0) as usize)
            .iter()
            .filter(|e| e.kind == SIFT_SEG_IMMUTABLE)
            .count() as i32;
        crate::execution_kernels::sift_dir_free(snap.cast());
        let _ = leaf_cache_entry(index, None)?;
        let _ = col_pre_stats_impl(index, false)?;
        Ok((n, n, true))
    }
}
fn cache_value<T: Default>(read: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut out = T::default();
    unsafe {
        pg_global::result(|| {
            out = read()?;
            Ok(())
        });
    }
    out
}

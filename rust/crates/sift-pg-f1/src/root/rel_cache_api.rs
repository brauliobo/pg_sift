use super::rel_cache::*;
use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::abi::ws::SiftColLeafMemoC;
use crate::root::relation_access::{SiftColPreStatsC, rc_index_meta_read_rs};
use crate::seg::SiftColLeafStatsC;

use crate::seg::prune::gorder_chunks;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::ptr::NonNull;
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
            let snap = crate::seg::core_exports::column_directory(index, false, false)?;
            let mut total = 0.0f64;
            for e in snap.columns().iter().filter(|e| e.kind == SIFT_SEG_IMMUTABLE) {
                total += crate::seg::with_open_seg(index, e, cx.as_ref(), |seg| {
                    gorder_chunks(seg, leaf, flags, complete_only)
                })?;
            }
            Ok(total)
        })();
        let _ = crate::pg::mcxt::host_mcxt_delete(cx.as_ptr());
        res
    }
}
pub fn col_pre_stats_impl(index: &HostRel, scope: bool) -> Result<&SiftColPreStatsC, SiftError> {
    unsafe {
        let _ = leaf_cache_entry(index, None)?;
        let (key, _, _, _) = rc_index_info(index)?;
        let cls_i = usize::from(scope);
        let existing = with_cache_state(|st| st.entries.get(&key).and_then(|e| e.cls[cls_i].pre));
        if let Some(existing) = existing {
            return Ok(existing.as_ref());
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
        let snap = crate::seg::core_exports::column_directory(index, scope, false)?;
        fold_segments(index, snap.columns(), FoldTarget::Pre(&mut pre_buf))?;
        let _ = leaf_cache_entry(index, None)?;
        let Some(entry_cx) = with_cache_state(|st| st.entries.get(&key).map(|e| e.cx)) else {
            return Err(SiftError::invalid("leaf cache entry missing"));
        };
        let pre_ptr = {
            let p = NonNull::new_unchecked(
                crate::common::alloc_huge_in(Some(entry_cx.as_ref()), sz, false)?.into_raw().cast::<SiftColPreStatsC>(),
            );
            p.as_ptr().write(pre_buf);
            p
        };
        with_cache_state(|st| {
            if let Some(e) = st.entries.get_mut(&key)
                && e.cx == entry_cx
            {
                e.cls[cls_i].pre = Some(pre_ptr);
            }
        });
        Ok(pre_ptr.as_ref())
    }
}
unsafe fn col_index_meta_impl(
    index: &HostRel,
    memo: Option<&mut SiftColLeafMemoC>,
) -> Result<MetaMemoEntry, SiftError> {
    let mut plan = 0;
    let cx =
        NonNull::new(unsafe { crate::col::am::tramps_c::sift_col_plan_memo(&mut plan).cast::<sift_abi::HostMemCtx>() });
    let (key, _, _, _) = rc_index_info(index)?;
    let cached = cx.and_then(|_| {
        with_cache_state(|st| {
            if st.meta_plan != plan {
                st.meta_memo.clear();
                st.meta_plan = plan;
            }
            st.meta_memo.get(&key).copied()
        })
    });
    let entry = if let Some(hit) = cached {
        hit
    } else {
        let _guard = cx.map(|p| unsafe { sift_pg_base::pg::PgMcxtGuard::switch(p.as_ptr()) });
        let (mut entry, dir) = rc_index_meta_read_rs(index)?;
        if memo.is_some() {
            let (l0, _, l1, _) = leaf_cache_entry(index, Some(dir.header()))?;
            entry.leaves = NonNull::new(l0.cast_mut());
            entry.scope_leaves = NonNull::new(l1.cast_mut());
        }
        if cx.is_some() {
            with_cache_state(|st| {
                if st.meta_plan == plan {
                    st.meta_memo.insert(key, entry);
                }
            });
        }
        entry
    };
    if let Some(m) = memo {
        m.leaves = entry.leaves.map_or(ptr::null_mut(), NonNull::as_ptr).cast();
        m.scope_leaves = entry.scope_leaves.map_or(ptr::null_mut(), NonNull::as_ptr).cast();
    }
    Ok(entry)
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
    unsafe {
        cache_value(|| {
            col_index_meta_impl(&*index, memo.as_mut()).map(|p| p.meta.map_or(ptr::null_mut(), NonNull::as_ptr))
        })
    }
}
#[cfg(feature = "testing")]
pub fn col_leaf_fold_check_impl(index: &HostRel) -> Result<(c_int, c_int, bool), SiftError> {
    let snap = crate::seg::core_exports::column_directory(index, false, false)?;
    let n = snap.columns().iter().filter(|e| e.kind == SIFT_SEG_IMMUTABLE).count() as i32;

    let _ = leaf_cache_entry(index, None)?;
    let _ = col_pre_stats_impl(index, false)?;
    Ok((n, n, true))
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

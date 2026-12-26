//! Direct crate-internal Rust calls into `r3_aex_ffi` / `agg1_exec_ffi` for `agg_pwt_ffi`.
//! Replaces C `SIFT_RS_CALL` bounce wrappers from retired `agg_exec_leaf_api.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::agg1_exec_ffi::group_rec::CSiftAggStrIn;
use crate::agg1_exec_ffi::{CAggAcc, CSiftHugeBytes};
use crate::flip5_agg_exec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::guard::host_try;
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, CSiftAggSpec};
use crate::r3_aex_ffi::group_abi::{CAggSet, CSiftAggGroup, CSiftBytes};
use crate::r3_aex_ffi::win_partsort::CSiftAggSource;

#[inline]
pub(crate) unsafe fn group_sets_settle(g: *mut CSiftAggGroup) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::leaf::grp_compact::sift_rs_group_sets_settle(g.cast(), eb)
    })
}

#[inline]
pub(crate) unsafe fn group_sets_unfold(g: *mut CSiftAggGroup) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::leaf::grp_compact::sift_rs_group_sets_unfold(g.cast(), eb)
    })
}

#[inline]
pub(crate) unsafe fn group_compact_flush(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::leaf::grp_compact::sift_rs_group_compact_flush(g.cast(), set.cast(), eb)
    })
}

#[inline]
pub(crate) unsafe fn group_reset_state(g: *mut CSiftAggGroup, mode: u32) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_spill::sift_rs_group_reset_state(g.cast(), mode as c_int, eb)
    })
}

#[inline]
pub(crate) unsafe fn group_spill_if_over(g: *mut CSiftAggGroup) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_spill_ops::sift_rs_group_spill_if_over(g.cast(), eb)
    })
}

#[inline]
pub(crate) unsafe fn group_table_only(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_cells::sift_rs_group_table_only(g.cast(), set.cast(), eb)
    })
}

#[inline]
pub(crate) unsafe fn group_ext_merge(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    d: *mut CAggAcc,
    s: *const CAggAcc,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::agg1_exec_ffi::group_ext::sift_rs_group_ext_merge(
            g.cast(),
            a.cast(),
            d.cast(),
            s.cast(),
            eb,
        )
    })
}

#[inline]
pub(crate) unsafe fn group_ext_merge_text(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    d: *mut CAggAcc,
    s: *const CAggAcc,
    bytes: *const c_char,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::agg1_exec_ffi::group_ext::sift_rs_group_ext_merge_text(
            g.cast(),
            a.cast(),
            d.cast(),
            s.cast(),
            bytes.cast(),
            eb,
        )
    })
}

#[inline]
pub(crate) unsafe fn group_keys_put(
    g: *mut CSiftAggGroup,
    set: *const CAggSet,
    ky: *const i64,
    st: *const CSiftAggStrIn,
    nl: u64,
    out: *mut CSiftHugeBytes,
) -> Result<u64, SiftError> {
    let mut h = 0u64;
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_spill::sift_rs_group_keys_put(
            g.cast(),
            set.cast(),
            ky,
            st.cast(),
            nl,
            out.cast(),
            &raw mut h,
            eb,
        )
    })?;
    Ok(h)
}

#[inline]
pub(crate) unsafe fn group_keys_take(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    ht: *mut CSiftSaltedHT,
    nl: u64,
    tail: *mut *const c_char,
) -> Result<*mut CSiftAggSlot64, SiftError> {
    let mut sl: *mut c_void = ptr::null_mut();
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_spill::sift_rs_group_keys_take(
            g.cast(),
            set.cast(),
            ht.cast(),
            nl,
            tail,
            &raw mut sl,
            eb,
        )
    })?;
    Ok(sl.cast())
}

#[inline]
pub(crate) unsafe fn group_dist_flush_set(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_dist_tiered::sift_rs_group_dist_flush_set(g.cast(), set.cast(), eb)
    })
}

#[inline]
pub(crate) unsafe fn group_dist_dict_drain(
    g: *mut CSiftAggGroup,
    put: unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u32),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_dist::sift_rs_group_dist_dict_drain(g.cast(), put, arg, eb)
    })
}

#[inline]
pub(crate) unsafe fn group_dist_add(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    bytes: *const u8,
    len: u32,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_dist_ops::sift_rs_group_dist_add(
            g.cast(),
            set.cast(),
            slot,
            bytes.cast(),
            len,
            eb,
        )
    })
}

#[inline]
pub(crate) unsafe fn group_dist_add_dkey(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    key: *const CSiftBytes,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_dist_ops::sift_rs_group_dist_add_dkey(
            g.cast(),
            set.cast(),
            slot,
            key.cast(),
            eb,
        )
    })
}

#[inline]
pub(crate) unsafe fn group_dist_count(
    g: *const CSiftAggGroup,
    slot: u32,
) -> Result<u64, SiftError> {
    let mut cnt = 0u64;
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_dist_ops::sift_rs_group_dist_count(
            g.cast_mut().cast(),
            slot,
            &raw mut cnt,
            eb,
        )
    })?;
    Ok(cnt)
}

#[inline]
pub(crate) unsafe fn group_dist_put_slot_prefix(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    out: *mut CSiftBytes,
    s: *const CSiftAggSlot64,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::leaf::dist_tiered::sift_rs_group_dist_put_slot_prefix(
            g.cast(),
            set.cast(),
            out.cast(),
            s.cast(),
            eb,
        )
    })
}

#[inline]
pub(crate) unsafe fn group_dist_gflat_flush(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_dist_ops::sift_rs_group_dist_gflat_flush(g.cast(), set.cast(), eb)
    })
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn group_dist_fused_merge_batch(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: c_int,
    gid: *const u32,
    val: *const u64,
    mask: *const u64,
    prefix: *const u8,
    off: *const u32,
    plen: *const u32,
    n: u32,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_dist_fused::sift_rs_group_dist_fused_merge_batch(
            g.cast(),
            set.cast(),
            f,
            gid,
            val,
            mask,
            prefix,
            off,
            plen,
            n,
            eb,
        )
    })
}

#[inline]
pub(crate) unsafe fn group_dist_tiered_finish(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::group_dist_tiered::sift_rs_group_dist_tiered_finish(
            g.cast(),
            set.cast(),
            eb,
        )
    })
}

#[inline]
unsafe fn host_try_ptr<T, F>(f: F) -> Result<*mut T, SiftError>
where
    F: FnOnce(*mut *mut c_void, *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
{
    let mut out = ptr::null_mut();
    host_try(|eb| f(&raw mut out, eb))?;
    Ok(out.cast())
}

#[inline]
pub(crate) unsafe fn sift_agg_topk_run_new(
    cx: *mut HostMemCtx,
    sp: *const CSiftAggSpec,
    desc: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        host_try_ptr(|out, eb| {
            crate::r3_aex_ffi::topn_topk_run::sift_rs_topk_run_new(
                cx,
                sp.cast(),
                desc,
                out.cast(),
                eb,
            )
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_topk_run_finish(r: *mut c_void) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::topn_topk_run::sift_rs_topk_run_finish(r.cast(), eb)
    })
}

#[inline]
pub(crate) unsafe fn sift_agg_topk_run_next(
    r: *mut c_void,
    v: *mut u64,
    nl: *mut bool,
) -> Result<bool, SiftError> {
    let mut got = false;
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::topn_topk_run::sift_rs_topk_run_next(r.cast(), v, nl, &raw mut got, eb)
    })?;
    Ok(got)
}

#[inline]
pub(crate) unsafe fn sift_agg_topk_run_offer_groups(
    tk: *mut c_void,
    g: *mut CSiftAggGroup,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_aex_ffi::topn_topk_run::sift_rs_topk_run_offer_groups(
            tk.cast(),
            g.cast(),
            a,
            b,
            c,
            eb,
        )
    })
}

#[inline]
pub(crate) unsafe fn sift_win_partsort_open(
    cx: *mut HostMemCtx,
    in_: *mut CSiftAggSource,
    ps: *const crate::r3_aex_ffi::win_partsort::CSiftWinPsSpec,
) -> Result<*mut CSiftAggSource, SiftError> {
    unsafe {
        host_try_ptr(|out, eb| {
            crate::r3_aex_ffi::win_partsort_exec::sift_rs_win_partsort_open(
                cx,
                in_.cast(),
                ps,
                out.cast(),
                eb,
            )
        })
    }
}

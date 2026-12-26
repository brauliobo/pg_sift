//! Format 2 metapage validation, upgrades, maintenance notes, and deferred concurrent track seals
//! (replaces the non-shim logic of `src/host_pg/f2_root_pg_meta.c`).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{
    SIFT_FIRST_SLAB_BLKNO, SIFT_META_INLINE_MAGIC, SIFT_META_INLINE_MAX_PARTS,
    SIFT_META_INLINE_VERSION, SIFT_OWNER_HEIGHT, SIFT_OWNER_LAYOUT, SIFT_PARTDIR_MAX_LEVEL,
    SIFT_PARTENTRY_SIZE, SiftColMetaPageData, SiftMetaInlineHeader, SiftOwnerRoot,
};
use sift_f2_wire::caps::{
    SIFT_COMPAT_PACK_OWNERS, SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_4, SIFT_F21_DERIVED_INDEX,
    SIFT_FORMAT2_MAJOR, SIFT_FORMAT2_MINOR, SIFT_KNOWN_COMPAT_MASK, SIFT_META_TAIL_SYNOPSIS_MASK,
    SIFT_ROCOMPAT_META_INLINE, SIFT_ROCOMPAT_PREAGG_EXTREMA,
};
use sift_f2_wire::page::SIFT_FSM_BLKNO;

use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, unsupported_err};
use crate::guard::run_ffi;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

use crate::abi::XACT_EVENT_ABORT;
use crate::abi::XACT_EVENT_PRE_COMMIT;

#[derive(Copy, Clone)]
struct PendingTrackSeal {
    index: u32,
    witness: u32,
    reindex: bool,
}

thread_local! {
    static PENDING_SEALS: RefCell<(Vec<PendingTrackSeal>, bool)> = const { RefCell::new((Vec::new(), false)) };
}

use super::prims::{
    sift_f2s3_meta_maybe_24_info_try, sift_f2s3_meta_read_direct_try, sift_f2s3_meta_reg_seal_xact,
    sift_f2s3_meta_rel_id, sift_f2s3_meta_run_seal_one_try, sift_f2s3_meta_upgrade_apply_try,
};

#[inline]
const fn meta_size(m: &SiftColMetaPageData) -> usize {
    let base = size_of::<SiftColMetaPageData>();
    if (m.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 {
        base + size_of::<SiftOwnerRoot>()
    } else {
        base
    }
}

/// Validates Block 0 `SiftColMetaPageData`, `SiftOwnerRoot`, and `SiftMetaInlineHeader`.
///
/// # Safety
/// `page_data` points to `SiftPageGetData(page)` (`SIFT_PAGE_PAYLOAD` bytes).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_meta_validate_rs(
    page_data: *const u8,
    is_derived: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let m = &*page_data.cast::<SiftColMetaPageData>();
            let msz = meta_size(m);
            let allow_tail = (m.common.compat_flags & SIFT_META_TAIL_SYNOPSIS_MASK) != 0;
            if (m.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 {
                let root = &*page_data
                    .add(size_of::<SiftColMetaPageData>())
                    .cast::<SiftOwnerRoot>();
                let base_end = msz + usize::from(m.inline_len);
                let sz_bad = if allow_tail {
                    usize::from(m.common.struct_size) < base_end
                } else {
                    usize::from(m.common.struct_size) != base_end
                };
                let blk_bad = if root.blk == INVALID_BLOCK_NUMBER {
                    root.generation != 0
                } else {
                    root.generation == 0
                        || root.blk < SIFT_FIRST_SLAB_BLKNO
                        || root.blk >= m.high_water
                };
                if sz_bad
                    || root.layout != SIFT_OWNER_LAYOUT
                    || root.height != SIFT_OWNER_HEIGHT
                    || root.reserved != 0
                    || blk_bad
                {
                    return Err(corrupt_err("The packed ownership root is invalid."));
                }
            }
            if m.inline_len == 0 && m.inline_off != 0 {
                return Err(corrupt_err(
                    "The absent inline summary has a nonzero offset.",
                ));
            }
            if m.inline_len != 0 {
                let ih_sz = size_of::<SiftMetaInlineHeader>();
                if usize::from(m.inline_off) != msz || usize::from(m.inline_len) < ih_sz {
                    return Err(corrupt_err(
                        "The inline summary offset or length is invalid.",
                    ));
                }
                let h = &*page_data
                    .add(usize::from(m.inline_off))
                    .cast::<SiftMetaInlineHeader>();
                let base_end = usize::from(m.inline_off) + usize::from(m.inline_len);
                let sz_bad = if allow_tail {
                    usize::from(m.common.struct_size) < base_end
                } else {
                    usize::from(m.common.struct_size) != base_end
                };
                if (m.common.ro_compat_flags & SIFT_ROCOMPAT_META_INLINE) == 0
                    || sz_bad
                    || h.magic != SIFT_META_INLINE_MAGIC
                    || h.version != SIFT_META_INLINE_VERSION
                    || (h.parts_off as usize) != ih_sz
                    || usize::from(h.n_inline_parts) > SIFT_META_INLINE_MAX_PARTS
                    || usize::from(m.inline_len)
                        != ih_sz + usize::from(h.n_inline_parts) * SIFT_PARTENTRY_SIZE
                    || u32::from(h.n_inline_parts) != m.npartitions
                {
                    return Err(corrupt_err(format!(
                        "The inline summary of the metapage is damaged ({} bytes at {}, {} partitions of {}).",
                        m.inline_len, m.inline_off, h.n_inline_parts, m.npartitions
                    )));
                }
            }
            if m.partdir_level > SIFT_PARTDIR_MAX_LEVEL
                || m.fsm_meta_blk != SIFT_FSM_BLKNO
                || m.high_water < SIFT_FIRST_SLAB_BLKNO
                || m.meta_slab_end > m.high_water
                || m.partdir_root_blk == INVALID_BLOCK_NUMBER
                || m.partdir_root_blk >= m.high_water
            {
                return Err(corrupt_err(format!(
                    "The metapage anchors are out of range (partition directory {} at level {}, allocator {}, high water {}).",
                    m.partdir_root_blk, m.partdir_level, m.fsm_meta_blk, m.high_water
                )));
            }
            if is_derived {
                let link_bad = if m.derived_link_blk == INVALID_BLOCK_NUMBER {
                    m.nderived_links != 0 || m.derived_link_gen != 0
                } else {
                    m.derived_link_blk >= m.high_water || m.derived_link_gen == 0
                };
                if (m.common.compat_flags & SIFT_F21_DERIVED_INDEX) == 0 || link_bad {
                    return Err(corrupt_err("The derived link ledger anchor is invalid."));
                }
            } else if m.derived_link_blk != INVALID_BLOCK_NUMBER
                || m.nderived_links != 0
                || m.derived_link_gen != 0
            {
                return Err(corrupt_err(format!(
                    "The derived link ledger anchor is set on a non-derived relation ({} links, ledger {}).",
                    m.nderived_links, m.derived_link_blk
                )));
            }
            if m.jrnl_blk != INVALID_BLOCK_NUMBER && m.jrnl_blk >= m.high_water {
                return Err(corrupt_err(format!(
                    "The key journal anchor is out of range (block {}, high water {}).",
                    m.jrnl_blk, m.high_water
                )));
            }
            let _ = SIFT_PAGE_PAYLOAD;
            Ok(())
        })
    }
}

/// # Safety
/// `rel` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_preagg_extrema(rel: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                let mut m: SiftColMetaPageData = core::mem::zeroed();
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_meta_read_direct_try(rel, &mut m, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                *out = (m.common.ro_compat_flags & SIFT_ROCOMPAT_PREAGG_EXTREMA) != 0;
                Ok(())
            })
        })
    }
}

pub(crate) unsafe fn upgrade_minor_inner(
    rel: *mut c_void,
    target_minor: u16,
    add_compat_flags: u64,
) -> Result<(), sift_host::SiftError> {
    if target_minor > SIFT_FORMAT2_MINOR {
        return Err(unsupported_err(
            format!(
                "sift: target format minor {target_minor} exceeds supported {SIFT_FORMAT2_MAJOR}.{SIFT_FORMAT2_MINOR}"
            ),
            format!(
                "Upgrade pg_sift or pass a supported Format Major {SIFT_FORMAT2_MAJOR} minor up to {SIFT_FORMAT2_MINOR}."
            ),
        ));
    }
    let unknown = add_compat_flags & !SIFT_KNOWN_COMPAT_MASK;
    if unknown != 0 {
        return Err(unsupported_err(
            format!("sift: unknown format capability bits 0x{unknown:x}"),
            "Pass only capability bits supported by this pg_sift release.",
        ));
    }
    let mut ceb = SiftErrBuf::zeroed();
    let st =
        unsafe { sift_f2s3_meta_upgrade_apply_try(rel, target_minor, add_compat_flags, &mut ceb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &ceb));
    }
    Ok(())
}

/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_upgrade_minor(
    rel: *mut c_void,
    target_minor: u16,
    add_compat_flags: u64,
) {
    unsafe {
        pg_rs_call(rel, |eb| {
            run_ffi(eb, || {
                upgrade_minor_inner(rel, target_minor, add_compat_flags)
            })
        });
    }
}

/// # Safety
/// `rel` may be null or a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_maybe_upgrade_24(rel: *mut c_void) {
    if rel.is_null() {
        return;
    }
    unsafe {
        pg_rs_call(rel, |eb| {
            run_ffi(eb, || {
                let mut elig = false;
                let mut minor = 0u16;
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_meta_maybe_24_info_try(rel, &mut elig, &mut minor, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                if elig && minor >= SIFT_F2_FMT_2_1 && minor < SIFT_F2_FMT_2_4 {
                    let st = sift_f2s3_meta_upgrade_apply_try(rel, SIFT_F2_FMT_2_4, 0, &mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                }
                Ok(())
            })
        });
    }
}

/// # Safety
/// Called by PostgreSQL XactCallback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_meta_seal_xact_cb_rs(event: c_int) {
    if event == XACT_EVENT_PRE_COMMIT {
        let items = PENDING_SEALS.with(|c| core::mem::take(&mut c.borrow_mut().0));
        if !items.is_empty() {
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    run_ffi(eb, || {
                        let mut ceb = SiftErrBuf::zeroed();
                        let mut has_top = true;
                        let mut keep = false;
                        for (idx, p) in items.iter().enumerate() {
                            let st = sift_f2s3_meta_run_seal_one_try(
                                p.index,
                                p.witness,
                                p.reindex,
                                &mut has_top,
                                &mut keep,
                                &mut ceb,
                            );
                            if st != SiftStatus::Ok {
                                return Err(err_from_buf(st, &ceb));
                            }
                            if !has_top {
                                PENDING_SEALS.with(|c| {
                                    c.borrow_mut().0.extend_from_slice(&items[idx..]);
                                });
                                break;
                            }
                            if keep {
                                PENDING_SEALS.with(|c| c.borrow_mut().0.push(*p));
                            }
                        }
                        Ok(())
                    })
                });
            }
        }
    }
    let should_unreg = PENDING_SEALS.with(|c| {
        let mut st = c.borrow_mut();
        if event == XACT_EVENT_ABORT || st.0.is_empty() {
            st.0.clear();
            let was = st.1;
            st.1 = false;
            was
        } else {
            false
        }
    });
    if should_unreg {
        unsafe { sift_f2s3_meta_reg_seal_xact(true) };
    }
}

/// # Safety
/// `index` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_defer_seal(index: *mut c_void, witness: u32, reindex: bool) {
    let oid = unsafe { sift_f2s3_meta_rel_id(index) };
    let need_reg = PENDING_SEALS.with(|c| {
        let mut st = c.borrow_mut();
        st.0.push(PendingTrackSeal {
            index: oid,
            witness,
            reindex,
        });
        if !st.1 {
            st.1 = true;
            true
        } else {
            false
        }
    });
    if need_reg {
        unsafe { sift_f2s3_meta_reg_seal_xact(false) };
    }
}

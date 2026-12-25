//! Format 1 relation ops & options initialization (`src/col/f1/rel_ops.c` cutover).

use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_STR, SIFT_COLT_TEXT, SiftColDef, SiftColSchema};
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_CUT_MAX, SIFT_COL_MAX_COLS, SIFT_SEG_IMMUTABLE, SIFT_SUPER_MIN_FAN,
};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl};

const SIFT_COL_META_FLAG: u32 = 0x0001_0000;
const SIFT_COL_DICT_AUTO: c_int = 0;
const SIFT_COL_DICT_ON: c_int = 1;
const SIFT_COL_DICT_OFF: c_int = 2;
const SIFT_CGORD_OL_AUTO: u8 = 0;
const SIFT_CGORD_OL_WHOLE: u8 = 1;

use sift_abi::pg::DATEOID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;
use sift_abi::pg::UUIDOID;
use sift_abi::pg::VARCHAROID;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F1RelOptViewC {
    pub ncols: c_int,
    pub natts: c_int,
    pub nscope: c_int,
    pub dict_lookup: c_int,
    pub cube_minmax: bool,
    pub key_table: bool,
    pub superunit: u16,
    pub ko_n: c_int,
    pub ko_flags: [u8; 4],
    pub ko_lead_str: *const c_char,
    pub ko_last_str: *const c_char,
    pub count_cols_off: bool,
    pub _pad: [u8; 7],
    pub first: *const c_int,
    pub ret: *const bool,
    pub schema: *const SiftColSchema,
    pub pagg: *mut SiftCPaggSpecC,
    pub cut: *mut c_int,
    pub ncut: *mut c_int,
}

struct RollupSkipSaid {
    relid: u32,
    xid: u32,
}

struct SyncSaid(UnsafeCell<RollupSkipSaid>);
// SAFETY: Postgres backend is single-threaded.
unsafe impl Sync for SyncSaid {}

static ROLLUP_SAID: SyncSaid = SyncSaid(UnsafeCell::new(RollupSkipSaid { relid: 0, xid: 0 }));

unsafe extern "C" {
    fn sift_r3_relops_derived_leaves(
        index: *mut c_void,
        r: *mut c_void,
        defs: *mut SiftColDef,
        n: c_int,
        max: c_int,
        out_n: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_init_prepare(
        index: *mut c_void,
        r: *mut c_void,
        names: *mut *mut c_char,
        out_view: *mut F1RelOptViewC,
        out_building: *mut u32,
        out_relid: *mut u32,
        out_top_xid: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_say_skipped(
        index: *mut c_void,
        skipped: *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_ko_err(
        kind: c_int,
        ko_n: c_int,
        index: *mut c_void,
        col_name: *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_init_specs_part2(
        index: *mut c_void,
        r: *mut c_void,
        defs: *const SiftColDef,
        names: *mut *mut c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_att_info(
        index: *mut c_void,
        attno: i16,
        out_typid: *mut u32,
        out_det_coll: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_hll_err(
        index: *mut c_void,
        kind: c_int,
        name: *const c_char,
        typid: u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_count_not_text_err(
        index: *mut c_void,
        name: *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_parse_key_cut(
        index: *mut c_void,
        schema: *const SiftColSchema,
        names: *mut *mut c_char,
        ncols: c_int,
        cut: *mut c_int,
        ncut: *mut c_int,
        max_cut: c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_stored_layout(
        index: *mut c_void,
        hash: *mut u32,
        flags: *mut u32,
        out_ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_acct_dir_read(
        index: *mut c_void,
        out_snap: *mut *mut c_void,
        out_segs: *mut *const SiftSegEntry,
        out_n: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_same_leaves(
        seg_schema: *const SiftColSchema,
        cur_schema: *const SiftColSchema,
        index: *mut c_void,
        out_same: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_rekey_store(index: *mut c_void, hash: u32, eb: *mut SiftErrBuf)
    -> SiftStatus;
    fn sift_r3_relops_alter_check(index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_relops_check_build_features(
        heap: *mut c_void,
        index: *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_relops_pagg_hash(
        index: *mut c_void,
        out_h: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_max_leaves() -> c_int {
    // SAFETY: reads `sift_limit(col_leaves, SIFT_COL_MAX_COLS)`.
    unsafe { crate::c_host::sift_host_limit_get(c"col_leaves".as_ptr(), 128) as c_int }
}

/// # Safety
/// `index`, `r`, `defs`, `out_n`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_derived_leaves(
    index: *mut c_void,
    r: *mut c_void,
    defs: *mut SiftColDef,
    n: c_int,
    max: c_int,
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: allocates `r->f1` and computes derived connection leaves.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_relops_derived_leaves(index, r, defs, n, max, out_n, heb)
        })
    })
}

/// # Safety
/// `index`, `r`, `defs`, `names`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_init_rel(
    index: *mut c_void,
    r: *mut c_void,
    defs: *const SiftColDef,
    names: *mut *mut c_char,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut view = F1RelOptViewC::default();
        let mut building = 0u32;
        let mut relid = 0u32;
        let mut top_xid = 0u32;
        crate::guard::host_try(|heb| {
            // SAFETY: parses compression/rollups/calendar/key_columns and populates `view`.
            unsafe {
                sift_r3_relops_init_prepare(
                    index,
                    r,
                    names,
                    &mut view,
                    &mut building,
                    &mut relid,
                    &mut top_xid,
                    heb,
                )
            }
        })?;

        // SAFETY: `view.pagg` and `view.schema` are valid.
        let pagg = unsafe { &mut *view.pagg };
        if !pagg.skipped.is_null() && relid == building {
            // SAFETY: single-threaded backend state.
            let said = unsafe { &mut *ROLLUP_SAID.0.get() };
            if !(said.relid == building && said.xid == top_xid) {
                said.relid = building;
                said.xid = top_xid;
                crate::guard::host_try(|heb_s| {
                    // SAFETY: emits NOTICE of skipped rollup leaves.
                    unsafe { sift_r3_relops_say_skipped(index, pagg.skipped, heb_s) }
                })?;
            }
        }

        pagg.minmax = view.cube_minmax;
        pagg.key_table = view.key_table;
        pagg.super_fan = view.superunit;
        if view.nscope > 0 && u32::from(pagg.super_fan) >= SIFT_SUPER_MIN_FAN {
            for d in 0..(pagg.ndims.max(0) as usize) {
                let leaf = pagg.dim[d].leaf;
                // SAFETY: `view.schema` is valid.
                let ok = !pagg.dim[d].cal
                    && unsafe {
                        crate::flip2_f1::pagg_types::sift_cdsets_leaf_ok(
                            (view.schema).cast(),
                            i32::from(leaf),
                        )
                    };
                if (leaf as usize) < SIFT_COL_MAX_COLS {
                    pagg.dsets[leaf as usize] = ok;
                }
            }
        }

        // Validate key_order for format major 1.
        if view.ko_n > 2 {
            // SAFETY: raises feature-not-supported error.
            return crate::guard::host_try(|heb_k| unsafe {
                sift_r3_relops_ko_err(0, view.ko_n, index, ptr::null(), heb_k)
            });
        }
        for i in 0..(view.ko_n.max(0) as usize).min(4) {
            if view.ko_flags[i] != 0 {
                // SAFETY: raises DESC/NULLS FIRST unsupported error.
                return crate::guard::host_try(|heb_k| unsafe {
                    sift_r3_relops_ko_err(1, view.ko_n, index, ptr::null(), heb_k)
                });
            }
        }
        let n = view.ncols as usize;
        if !view.ko_lead_str.is_null() {
            for k in 0..2 {
                let cptr = if k == 0 {
                    view.ko_lead_str
                } else {
                    view.ko_last_str
                };
                if cptr.is_null() {
                    continue;
                }
                // SAFETY: `cptr` is a NUL-terminated option string.
                let target = unsafe { CStr::from_ptr(cptr) }.to_bytes();
                let mut found = false;
                for i in 0..n {
                    // SAFETY: `names[i]` is a NUL-terminated column name.
                    let nm = unsafe { CStr::from_ptr(*names.add(i)) }.to_bytes();
                    if nm == target {
                        found = true;
                        break;
                    }
                }
                if !found {
                    // SAFETY: raises option error for unknown key_order column.
                    return crate::guard::host_try(|heb_k| unsafe {
                        sift_r3_relops_ko_err(2, view.ko_n, index, cptr, heb_k)
                    });
                }
            }
        }

        // Parse order_array_columns, order_layout, order_array_group, hll_columns, sketches, point_tid, count_columns.
        crate::guard::host_try(|heb2| {
            // SAFETY: all pointers are valid.
            unsafe { sift_r3_relops_init_specs_part2(index, r, defs, names, heb2) }
        })?;

        // Group order second column whole-chunk default.
        if pagg.gorder_group > 0 {
            let gidx = (pagg.gorder_group - 1) as usize;
            // SAFETY: `gidx < n`.
            if unsafe { (*defs.add(gidx)).attno } == 1 {
                for i in 0..n {
                    // SAFETY: `i < n`.
                    if unsafe { (*defs.add(i)).attno } == 2 && pagg.glayout[i] == SIFT_CGORD_OL_AUTO
                    {
                        pagg.glayout[i] = SIFT_CGORD_OL_WHOLE;
                    }
                }
            }
        }

        // Validate HLL columns.
        for i in 0..n {
            if !pagg.hll[i] {
                continue;
            }
            // SAFETY: `i < n`.
            let attno = unsafe { (*defs.add(i)).attno };
            // SAFETY: `i < n`.
            let col_name = unsafe { *names.add(i) };
            let mut typid = 0u32;
            let mut det_coll = true;
            crate::guard::host_try(|heb_a| {
                // SAFETY: `index` is valid.
                unsafe { sift_r3_relops_att_info(index, attno, &mut typid, &mut det_coll, heb_a) }
            })?;
            let ok_type = matches!(
                typid,
                INT2OID
                    | INT4OID
                    | INT8OID
                    | DATEOID
                    | TIMESTAMPOID
                    | TIMESTAMPTZOID
                    | TEXTOID
                    | VARCHAROID
                    | UUIDOID
            );
            if !ok_type {
                // SAFETY: raises option error for unsupported HLL type.
                return crate::guard::host_try(|heb_e| unsafe {
                    sift_r3_relops_hll_err(index, 0, col_name, typid, heb_e)
                });
            }
            if (typid == TEXTOID || typid == VARCHAROID) && !det_coll {
                // SAFETY: raises option error for nondeterministic collation.
                return crate::guard::host_try(|heb_e| unsafe {
                    sift_r3_relops_hll_err(index, 1, col_name, typid, heb_e)
                });
            }
            if pagg.set[i] && pagg.keyauto {
                pagg.set[i] = false;
                pagg.pres[i] = false;
            } else if pagg.set[i] {
                // SAFETY: raises option error for key_columns conflict.
                return crate::guard::host_try(|heb_e| unsafe {
                    sift_r3_relops_hll_err(index, 2, col_name, typid, heb_e)
                });
            }
        }

        // Validate count_columns, configure dict lookup and default count_columns.
        // SAFETY: `view.schema` is valid.
        let sc = unsafe { &*view.schema };
        for i in 0..n {
            // SAFETY: `i < n`.
            let col = unsafe { &*sc.cols.add(i) };
            if pagg.count[i] && col.store != SIFT_COLS_STR {
                // SAFETY: raises option error for non-text count_columns.
                return crate::guard::host_try(|heb_e| unsafe {
                    sift_r3_relops_count_not_text_err(index, *names.add(i), heb_e)
                });
            }
        }
        pagg.dict_hash = view.dict_lookup != SIFT_COL_DICT_OFF;
        for i in 0..n {
            pagg.lookup[i] = view.dict_lookup == SIFT_COL_DICT_ON
                || pagg.count[i]
                || (view.dict_lookup == SIFT_COL_DICT_AUTO && (pagg.set[i] || pagg.point_tid[i]));
        }
        for a in 1..=(view.natts as usize) {
            // SAFETY: `view.ret` and `view.first` have length `natts + 1`.
            let is_ret = unsafe { *view.ret.add(a) };
            if is_ret && view.dict_lookup == SIFT_COL_DICT_AUTO {
                // SAFETY: `a <= natts`.
                let fid = unsafe { *view.first.add(a) } as usize;
                if fid < SIFT_COL_MAX_COLS {
                    pagg.lookup[fid] = true;
                }
            }
        }
        if !view.count_cols_off {
            for i in 0..n {
                // SAFETY: `i < n`.
                let col = unsafe { &*sc.cols.add(i) };
                if col.store == SIFT_COLS_STR && col.col_type == SIFT_COLT_TEXT && pagg.lookup[i] {
                    pagg.count[i] = true;
                }
            }
        }

        // Parse key_cut.
        // SAFETY: all pointers valid.
        crate::guard::host_try(|heb_kc| unsafe {
            sift_r3_relops_parse_key_cut(
                index,
                view.schema,
                names,
                view.ncols,
                view.cut,
                view.ncut,
                SIFT_COL_CUT_MAX as c_int,
                heb_kc,
            )
        })
    })
}

/// # Safety
/// `index`, `hash`, `flags`, `out_ok`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_stored_layout(
    index: *mut c_void,
    hash: *mut u32,
    flags: *mut u32,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut peek_ok = false;
        crate::guard::host_try(|heb| {
            // SAFETY: `index`, `hash`, `flags` are valid.
            unsafe { sift_r3_relops_stored_layout(index, hash, flags, &mut peek_ok, heb) }
        })?;
        // SAFETY: `flags` and `out_ok` are valid.
        let ok = peek_ok && (unsafe { *flags } & SIFT_COL_META_FLAG) != 0;
        // SAFETY: `out_ok` is non-null.
        unsafe { *out_ok = ok };
        Ok(())
    })
}

/// # Safety
/// `index`, `schema`, `cur_mcxt`, `out_ok`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rekey_layout(
    index: *mut c_void,
    schema: *const SiftColSchema,
    cur_mcxt: *mut HostMemCtx,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut snap: *mut c_void = ptr::null_mut();
        let mut entries_ptr: *const SiftSegEntry = ptr::null();
        let mut nentries: c_int = 0;
        crate::guard::host_try(|heb| {
            // SAFETY: `index` is valid.
            unsafe { sift_r3_acct_dir_read(index, &mut snap, &mut entries_ptr, &mut nentries, heb) }
        })?;

        let same_res: Result<bool, SiftError> = (|| {
            // SAFETY: caller guarantees `entries_ptr` holds `nentries as usize` readable elements when non-null.
            let entries = unsafe { crate::guard::opt_slice(entries_ptr, nentries as usize) };
            let mut same = true;
            for e in entries {
                if !same {
                    break;
                }
                if e.kind == SIFT_SEG_IMMUTABLE {
                    // SAFETY: `index`, `e`, `cur_mcxt` are valid.
                    let seg = unsafe { cseg_open_impl(index, e as *const SiftSegEntry, cur_mcxt)? };
                    let mut heb_s = SiftErrBuf::default();
                    // SAFETY: `seg` and `schema` are valid.
                    let st = unsafe {
                        sift_r3_relops_same_leaves(
                            (*seg).schema,
                            schema,
                            index,
                            &mut same,
                            &mut heb_s,
                        )
                    };
                    // SAFETY: `seg` was opened by `cseg_open_impl`.
                    let close_r = unsafe { cseg_close_impl(seg) };
                    check_host_st(st, &heb_s)?;
                    close_r?;
                }
            }
            Ok(same)
        })();
        if !snap.is_null() {
            // SAFETY: `snap` was returned by `sift_r3_acct_dir_read`.
            unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        }

        let same = same_res?;
        if !same {
            // SAFETY: `out_ok` is non-null.
            unsafe { *out_ok = false };
            return Ok(());
        }
        // SAFETY: `schema` is valid.
        let hash = unsafe { (*schema).hash };
        crate::guard::host_try(|heb_r| {
            // SAFETY: `index` is valid.
            unsafe { sift_r3_relops_rekey_store(index, hash, heb_r) }
        })?;
        // SAFETY: `out_ok` is non-null.
        unsafe { *out_ok = true };
        Ok(())
    })
}

/// # Safety
/// `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_alter_check(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `index` is valid.
        crate::guard::host_try(|heb| unsafe { sift_r3_relops_alter_check(index, heb) })
    })
}

/// # Safety
/// `heap`, `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_check_build_features(
    heap: *mut c_void,
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `heap` (may be null) and `index` are valid.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_relops_check_build_features(heap, index, heb)
        })
    })
}

/// # Safety
/// `index`, `out_h`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_pagg_hash(
    index: *mut c_void,
    out_h: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `index` and `out_h` are valid.
        crate::guard::host_try(|heb| unsafe { sift_r3_relops_pagg_hash(index, out_h, heb) })
    })
}

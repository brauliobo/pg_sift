//! Rust driver for Format 1 index choices derivation, same-layout advisory,
//! `sift.index_choices()`, and `sift.help()` (replaces C orchestration in
//! `src/host_pg/f1_pg_build_choices.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_plan_ffi::shape_refuse::sift_agg_refusal_row;
use crate::am_table_ffi::col_api::SiftColDef;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{CpgCall, cpg_call};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_FORMAT_EXACTSLOT, SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_SCOPEKEY,
    SIFT_COL_FORMAT_TWOHOP,
};
use crate::r3_f1_bm_ffi::build::choices::sift_rs_bld_minor_lib;
use crate::r3_f1_bm_ffi::build::choices_orch::{
    SiftMsgRowC, sift_rs_ch_derive_key_overflow, sift_rs_ch_derive_order_arrays,
    sift_rs_ch_derive_order_layout, sift_rs_ch_find_msg_row, sift_rs_ch_help_run,
};
use crate::r3_f1_bm_ffi::build::ranges::sift_rs_col_volatile_name;
use crate::r3_f1_bm_ffi::build::{SIFT_CHOICE_ALL, SIFT_CHOICE_AUTO, SIFT_CHOICE_CAP};
use crate::r3_f1_bm_ffi::root::am::SIFT_COL_FORMAT_MINOR;
use crate::r3_f1_bm_ffi::root::choices_cube_ffi::{
    sift_rs_ch_after_auto_off, sift_rs_ch_filter_point_tid, sift_rs_ch_format_notice,
    sift_rs_ch_kind_bit, sift_rs_ch_split_paths,
};
use crate::r3_f1_bm_ffi::seg::SiftColLeafStatsC;

unsafe extern "C" {
    fn sift_cpg_ch_op(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_cpg_ch_leaf_name(index: *mut c_void, def: *const SiftColDef) -> *const c_char;
    fn sift_cpg_ch_chunks(index: *mut c_void, col: c_int, flags: u32, any: bool) -> u64;
    fn sift_cpg_ch_grp_reason(
        heap: *mut c_void,
        index: *mut c_void,
        col: *const c_char,
    ) -> *const c_char;
    fn sift_cpg_ch_help_row(rsi: *mut c_void, cells: *const *const c_char, n: c_int);
}

fn ch_op(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    cpg_call(sift_cpg_ch_op, op, c)
}

fn cstr_opt(p: *const c_char) -> &'static str {
    if p.is_null() {
        ""
    } else {
        // SAFETY: caller provides a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
    }
}

fn to_cstring(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

struct FoundItem {
    row: *const SiftMsgRowC,
    value: CString,
    cost: Option<CString>,
}

struct DeriveState {
    index: *mut c_void,
    kinds: c_int,
    mcxt: *mut HostMemCtx,
    rows_ptr: *const SiftMsgRowC,
    nrows: c_int,
    defs_cols: *const SiftColDef,
    defs_ncols: c_int,
    ls: *const SiftColLeafStatsC,
    minor: c_int,
    minor_choice: *const c_char,
    out: Vec<FoundItem>,
}

impl DeriveState {
    fn msg_row(&self, id: &CStr) -> Result<*const SiftMsgRowC, SiftError> {
        // SAFETY: `rows_ptr[..nrows]` is static `sift_msg_rows`.
        let r = unsafe { sift_rs_ch_find_msg_row(self.rows_ptr, self.nrows, id.as_ptr()) };
        if r.is_null() {
            return Err(SiftError::Invariant {
                msg: format!("docs/messages.tsv has no row \"{}\"", id.to_string_lossy()),
            });
        }
        Ok(r)
    }

    fn add(&mut self, id: &CStr, value: CString, cost: Option<CString>) -> Result<(), SiftError> {
        let row = self.msg_row(id)?;
        // SAFETY: `row` is valid.
        let kbit = unsafe { sift_rs_ch_kind_bit((*row).kind) };
        if (self.kinds & kbit) != 0 {
            self.out.push(FoundItem { row, value, cost });
        }
        Ok(())
    }

    fn add_nonempty(&mut self, id: &CStr, p: *const c_char) -> Result<(), SiftError> {
        let s = cstr_opt(p);
        if !s.is_empty() {
            self.add(id, to_cstring(s), None)?;
        }
        Ok(())
    }

    fn need_minor(&mut self, m: c_int, id: &CStr) -> Result<(), SiftError> {
        if m > self.minor {
            self.minor = m;
            let row = self.msg_row(id)?;
            // SAFETY: `row` is valid.
            self.minor_choice = unsafe { (*row).choice };
        }
        Ok(())
    }

    fn stats(&mut self) -> Result<*const SiftColLeafStatsC, SiftError> {
        if self.ls.is_null() {
            let mut c = CpgCall::default();
            c.p[0] = self.index;
            ch_op(1, &mut c)?;
            self.ls = c.p[1].cast();
        }
        Ok(self.ls)
    }

    fn opt_str(&self, which: i64) -> Result<*const c_char, SiftError> {
        let mut c = CpgCall::default();
        c.p[0] = self.index;
        c.i[0] = which;
        ch_op(2, &mut c)?;
        Ok(c.p[1].cast())
    }
}

fn after_auto(opt: *const c_char) -> Option<*const c_char> {
    // SAFETY: `opt` is a valid C string.
    let off = unsafe { sift_rs_ch_after_auto_off(opt) };
    (off >= 0).then(|| unsafe { opt.add(off as usize) })
}

unsafe extern "C" fn caps_add_cb(ctx: *mut c_void, id: *const c_char, val: *const c_char) {
    // SAFETY: `ctx` is `&mut DeriveState`, `id` and `val` are NUL-terminated C strings.
    let d = unsafe { &mut *ctx.cast::<DeriveState>() };
    let id_c = unsafe { CStr::from_ptr(id) };
    let val_c = to_cstring(cstr_opt(val));
    let _ = d.add(id_c, val_c, None);
}

fn derive_all(
    heap: *mut c_void,
    index: *mut c_void,
    kinds: c_int,
) -> Result<(Vec<FoundItem>, c_int, *const c_char), SiftError> {
    let mut init = CpgCall::default();
    init.p[0] = index;
    ch_op(0, &mut init)?;
    let mut d = DeriveState {
        index,
        kinds,
        mcxt: init.p[1].cast(),
        rows_ptr: init.p[2].cast(),
        nrows: init.i[0] as c_int,
        defs_cols: init.p[3].cast(),
        defs_ncols: init.i[1] as c_int,
        ls: ptr::null(),
        minor: 0,
        minor_choice: ptr::null(),
        out: Vec::new(),
    };
    // 1. key_order
    let ko = d.opt_str(0)?;
    if let Some(aa) = after_auto(ko) {
        let aas = cstr_opt(aa);
        let mut sc = CpgCall::default();
        sc.p[0] = heap;
        sc.p[1] = index;
        let scs = if !heap.is_null() {
            ch_op(3, &mut sc)?;
            cstr_opt(sc.p[2].cast())
        } else {
            ""
        };
        let is_scope =
            !scs.is_empty() && aas.starts_with(scs) && aas.as_bytes().get(scs.len()) == Some(&b',');
        d.add(
            if is_scope {
                c"key-order-scope"
            } else {
                c"key-order-auto"
            },
            to_cstring(aas),
            None,
        )?;
    } else {
        let kos = cstr_opt(ko);
        if !kos.is_empty() && kos != "off" {
            d.add(c"key-order", to_cstring(kos), None)?;
        }
    }
    // 2. array_lengths
    let mut al_c = CpgCall::default();
    al_c.p[0] = index;
    ch_op(4, &mut al_c)?;
    d.add_nonempty(c"array-lengths", al_c.p[1].cast())?;
    // 3. paths
    let mut pa_c = CpgCall::default();
    pa_c.p[0] = index;
    ch_op(5, &mut pa_c)?;
    if pa_c.b[0] {
        let paths = pa_c.p[1].cast::<c_char>();
        let (mut js_need, mut ar_need) = (0usize, 0usize);
        // SAFETY: sizes output buffers.
        unsafe {
            sift_rs_ch_split_paths(
                paths,
                ptr::null_mut(),
                0,
                &mut js_need,
                ptr::null_mut(),
                0,
                &mut ar_need,
            );
        }
        let mut js = vec![0u8; js_need.max(1)];
        let mut ar = vec![0u8; ar_need.max(1)];
        // SAFETY: populates `js` and `ar`.
        unsafe {
            sift_rs_ch_split_paths(
                paths,
                js.as_mut_ptr().cast(),
                js.len(),
                &mut js_need,
                ar.as_mut_ptr().cast(),
                ar.len(),
                &mut ar_need,
            );
        }
        d.add_nonempty(c"jsonb-paths", js.as_ptr().cast())?;
        d.add_nonempty(c"array-elements", ar.as_ptr().cast())?;
    }
    // 4-6. key_columns, preagg, rollup
    for (which, id) in [
        (1i64, c"key-lists"),
        (2i64, c"cube-ranking"),
        (3i64, c"rows-rollup"),
    ] {
        let opt = d.opt_str(which)?;
        if let Some(a) = after_auto(opt) {
            d.add(id, to_cstring(cstr_opt(a)), None)?;
        }
    }
    // 7. point_tid
    let mut pt_c = CpgCall::default();
    pt_c.p[0] = index;
    ch_op(6, &mut pt_c)?;
    let pt_opt = cstr_opt(pt_c.p[1].cast());
    if !pt_opt.is_empty() && pt_opt != "off" {
        let list = pt_c.p[2].cast::<c_char>();
        let rk = pt_c.p[3].cast::<c_char>();
        let need = unsafe { sift_rs_ch_filter_point_tid(list, rk, ptr::null_mut(), 0) };
        let mut buf = vec![0u8; need.max(1)];
        unsafe { sift_rs_ch_filter_point_tid(list, rk, buf.as_mut_ptr().cast(), buf.len()) };
        let shown = cstr_opt(buf.as_ptr().cast());
        if !shown.is_empty() {
            if pt_c.b[0] {
                d.add(c"point-directory-auto", to_cstring(shown), None)?;
            } else if pt_c.b[1] {
                d.add(c"point-tid-key-cut", to_cstring(shown), None)?;
            } else {
                let ls = d.stats()?;
                for c in 0..(d.defs_ncols.max(0) as usize) {
                    if unsafe { (*ls.add(c)).point_tid_units } > 0.0 {
                        d.need_minor(i32::from(SIFT_COL_FORMAT_EXACTSLOT), c"point-tid-explicit")?;
                        d.add(c"point-tid-explicit", to_cstring(shown), None)?;
                        break;
                    }
                }
            }
        }
    }
    // 8-9. order_arrays & order_layout
    let mut oa_c = CpgCall::default();
    oa_c.p[0] = index;
    ch_op(7, &mut oa_c)?;
    let oa_opt = cstr_opt(oa_c.p[1].cast());
    let (al, ga, gl, explicit_layout) =
        (oa_c.b[0], oa_c.b[1], oa_c.p[2].cast::<c_char>(), oa_c.b[2]);
    if !oa_opt.is_empty() || al {
        if oa_opt != "off" {
            let ls = d.stats()?;
            let (mut val, mut cost) = (ptr::null_mut(), ptr::null_mut());
            let mut minor: c_int = 0;
            if unsafe {
                sift_rs_ch_derive_order_arrays(
                    d.mcxt,
                    index,
                    heap,
                    d.defs_cols,
                    d.defs_ncols,
                    ls,
                    al,
                    ga,
                    gl,
                    sift_cpg_ch_leaf_name,
                    sift_cpg_ch_chunks,
                    sift_cpg_ch_grp_reason,
                    &mut val,
                    &mut cost,
                    &mut minor,
                )
            } {
                let id = if al {
                    c"order-array-auto"
                } else {
                    c"order-array-listed"
                };
                d.need_minor(minor, id)?;
                d.add(
                    id,
                    to_cstring(cstr_opt(val)),
                    (!cost.is_null()).then(|| to_cstring(cstr_opt(cost))),
                )?;
            }
            if !oa_opt.is_empty() {
                let (mut lval, mut lcost) = (ptr::null_mut(), ptr::null_mut());
                let mut lminor: c_int = 0;
                if unsafe {
                    sift_rs_ch_derive_order_layout(
                        d.mcxt,
                        index,
                        d.defs_cols,
                        d.defs_ncols,
                        ls,
                        explicit_layout,
                        sift_cpg_ch_leaf_name,
                        sift_cpg_ch_chunks,
                        &mut lval,
                        &mut lcost,
                        &mut lminor,
                    )
                } {
                    if lminor > 0 {
                        d.need_minor(lminor, c"order-layout")?;
                    }
                    d.add(
                        c"order-layout",
                        to_cstring(cstr_opt(lval)),
                        (!lcost.is_null()).then(|| to_cstring(cstr_opt(lcost))),
                    )?;
                }
            }
        }
    }
    // 10. track
    let mut tr_c = CpgCall::default();
    tr_c.p[0] = heap;
    tr_c.p[1] = index;
    ch_op(8, &mut tr_c)?;
    let rk_s = cstr_opt(tr_c.p[2].cast());
    if tr_c.b[0] {
        d.add(
            if tr_c.b[1] {
                c"sift-col-index-installed-row-triggers"
            } else {
                c"sift-col-index-installed-two-statement-triggers"
            },
            to_cstring(rk_s),
            None,
        )?;
        if tr_c.b[2] {
            d.add(c"track-changes-concurrent", to_cstring(rk_s), None)?;
        }
    } else if !tr_c.p[3].is_null() {
        d.add(
            c"sift-col-index-does-not-track-changes",
            to_cstring(cstr_opt(tr_c.p[3].cast())),
            None,
        )?;
    }
    // 11. key_cut_advice
    if !heap.is_null() {
        let mut kc_c = CpgCall::default();
        kc_c.p[0] = index;
        ch_op(9, &mut kc_c)?;
        if !kc_c.p[1].is_null() {
            d.add(
                c"key-cut-advised",
                to_cstring(cstr_opt(kc_c.p[1].cast())),
                None,
            )?;
        }
    }
    // 12. key_overflow
    let mut has_wk = false;
    for c in 0..(d.defs_ncols.max(0) as usize) {
        let def = unsafe { &*d.defs_cols.add(c) };
        if def.parent >= 0 && cstr_opt(def.path).ends_with("#key") {
            has_wk = true;
            break;
        }
    }
    if has_wk {
        let ls = d.stats()?;
        let mut val: *mut c_char = ptr::null_mut();
        if unsafe {
            sift_rs_ch_derive_key_overflow(d.mcxt, d.defs_cols, d.defs_ncols, ls, &mut val)
        } {
            d.add(c"wildcard-keys-overflow", to_cstring(cstr_opt(val)), None)?;
        }
    }
    // 13-14. foreign_keys & hot_updates
    if !heap.is_null() {
        let mut fk_c = CpgCall::default();
        fk_c.p[0] = heap;
        fk_c.p[1] = index;
        ch_op(10, &mut fk_c)?;
        d.add_nonempty(c"foreign-key-not-indexed", fk_c.p[2].cast())?;
        let mut hu_c = CpgCall::default();
        hu_c.p[0] = heap;
        hu_c.p[1] = index;
        ch_op(11, &mut hu_c)?;
        let nh = hu_c.i[0].max(0) as usize;
        let names = unsafe { crate::guard::opt_slice(hu_c.p[2].cast::<*const c_char>(), nh) };
        let mut cols = String::new();
        for &nm_p in names {
            if !nm_p.is_null() && unsafe { sift_rs_col_volatile_name(nm_p) } {
                if !cols.is_empty() {
                    cols.push_str(", ");
                }
                cols.push_str(cstr_opt(nm_p));
            }
        }
        if !cols.is_empty() {
            d.add(c"hot-update-columns", to_cstring(&cols), None)?;
        }
    }
    // 15. caps
    if (d.kinds & SIFT_CHOICE_CAP) != 0 {
        let mut cap_c = CpgCall::default();
        cap_c.p[0] = index;
        cap_c.p[1] = (caps_add_cb as *const ()).cast_mut().cast();
        cap_c.p[2] = ptr::from_mut(&mut d).cast();
        ch_op(12, &mut cap_c)?;
    }
    // scope minor
    let mut sm_c = CpgCall::default();
    sm_c.p[0] = index;
    ch_op(13, &mut sm_c)?;
    if sm_c.b[0] {
        let m = if sm_c.b[1] {
            i32::from(SIFT_COL_FORMAT_SCOPEKEY)
        } else if sm_c.b[2] {
            i32::from(SIFT_COL_FORMAT_TWOHOP)
        } else {
            i32::from(SIFT_COL_FORMAT_SCOPE)
        };
        d.need_minor(m, c"scope-format-minor")?;
    }
    Ok((d.out, d.minor, d.minor_choice))
}

pub(crate) fn choices_say_impl(
    heap: *mut c_void,
    index: *mut c_void,
    kinds: c_int,
    build: bool,
) -> Result<(), SiftError> {
    let (found, minor, minor_choice) = derive_all(heap, index, kinds)?;
    if build {
        let mut sl = CpgCall::default();
        sl.p[0] = heap;
        sl.p[1] = index;
        ch_op(14, &mut sl)?;
    }
    if found.is_empty() {
        return Ok(());
    }
    let mut nm_c = CpgCall::default();
    nm_c.p[0] = index;
    ch_op(15, &mut nm_c)?;
    let name = nm_c.p[1].cast::<c_char>();
    let has_scope = nm_c.b[0];
    let cur_minor = nm_c.i[0] as c_int;

    let mut kbits = Vec::with_capacity(found.len());
    let mut chs = Vec::with_capacity(found.len());
    let mut vals = Vec::with_capacity(found.len());
    for f in &found {
        // SAFETY: `f.row` is valid.
        kbits.push(unsafe { sift_rs_ch_kind_bit((*f.row).kind) });
        chs.push(unsafe { (*f.row).choice });
        vals.push(f.value.as_ptr());
    }
    let (mut hneed, mut dneed) = (0usize, 0usize);
    if unsafe {
        sift_rs_ch_format_notice(
            name,
            kbits.as_ptr(),
            chs.as_ptr(),
            vals.as_ptr(),
            found.len() as c_int,
            ptr::null_mut(),
            0,
            &mut hneed,
            ptr::null_mut(),
            0,
            &mut dneed,
        )
    } {
        let mut head = vec![0u8; hneed.max(1)];
        let mut detail = vec![0u8; dneed.max(1)];
        unsafe {
            sift_rs_ch_format_notice(
                name,
                kbits.as_ptr(),
                chs.as_ptr(),
                vals.as_ptr(),
                found.len() as c_int,
                head.as_mut_ptr().cast(),
                head.len(),
                &mut hneed,
                detail.as_mut_ptr().cast(),
                detail.len(),
                &mut dneed,
            );
        }
        let mut say = CpgCall::default();
        say.p[0] = index;
        say.p[1] = name.cast();
        say.p[2] = head.as_mut_ptr().cast();
        say.p[3] = detail.as_mut_ptr().cast();
        say.p[4] = minor_choice.cast_mut().cast();
        say.p[5] = if minor > 0 {
            unsafe { sift_rs_bld_minor_lib(minor) }.cast_mut().cast()
        } else {
            ptr::null_mut()
        };
        say.i[0] = i64::from(minor);
        say.i[1] = i64::from(cur_minor);
        say.i[2] = i64::from(SIFT_COL_FORMAT_MINOR);
        say.i[3] = i64::from(SIFT_COL_FORMAT_SCOPE);
        say.b[0] = build && has_scope;
        say.b[1] = (kinds & SIFT_CHOICE_AUTO) != 0;
        ch_op(16, &mut say)?;
    }
    Ok(())
}

pub(crate) fn index_choices_impl(fcinfo: *mut c_void) -> Result<(), SiftError> {
    let mut op = CpgCall::default();
    op.p[0] = fcinfo;
    ch_op(18, &mut op)?;
    let (index, heap, qname) = (op.p[1], op.p[2], op.p[3]);
    let res = (|| -> Result<(), SiftError> {
        let (found, _, _) = derive_all(heap, index, SIFT_CHOICE_ALL)?;
        for f in &found {
            let mut put = CpgCall::default();
            put.p[0] = fcinfo;
            put.p[1] = f.row.cast_mut().cast();
            put.p[2] = f.value.as_ptr().cast_mut().cast();
            put.p[3] = f
                .cost
                .as_ref()
                .map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
            put.p[4] = qname;
            ch_op(19, &mut put)?;
        }
        Ok(())
    })();
    let mut cl = CpgCall::default();
    cl.p[0] = heap;
    cl.p[1] = index;
    let cl_res = ch_op(20, &mut cl);
    res?;
    cl_res
}

pub(crate) fn help_impl(fcinfo: *mut c_void) -> Result<(), SiftError> {
    let mut h = CpgCall::default();
    h.p[0] = fcinfo;
    ch_op(21, &mut h)?;
    let (rsi, rows_ptr, nrows, all, slug) = (
        h.p[1],
        h.p[2].cast::<SiftMsgRowC>(),
        h.i[0] as c_int,
        h.b[0],
        h.p[3].cast::<c_char>(),
    );
    host_try(|eb| unsafe {
        sift_rs_ch_help_run(
            rsi,
            rows_ptr,
            nrows,
            all,
            slug,
            sift_agg_refusal_row,
            sift_cpg_ch_help_row,
            eb,
        )
    })
}

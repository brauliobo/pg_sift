use crate::abi::bm::{
    SIFT_COL_FORMAT_EXACTSLOT, SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_SCOPEKEY,
    SIFT_COL_FORMAT_TWOHOP,
};
use crate::build::choices::sift_rs_bld_minor_lib;
use crate::build::choices_orch::{
    SiftMsgRowC, SiftRsChDeriveOrderArraysArgs, SiftRsChDeriveOrderLayoutArgs,
    sift_rs_ch_derive_key_overflow, sift_rs_ch_derive_order_arrays, sift_rs_ch_derive_order_layout,
    sift_rs_ch_find_msg_row, sift_rs_ch_help_run,
};
use crate::build::pg::choices_par;
use crate::build::pg::choices_par::{
    sift_cpg_ch_chunks, sift_cpg_ch_grp_reason, sift_cpg_ch_help_row, sift_cpg_ch_leaf_name,
};
use crate::build::ranges::sift_rs_col_volatile_name;
use crate::build::{SIFT_CHOICE_ALL, SIFT_CHOICE_AUTO, SIFT_CHOICE_CAP};
use crate::host::sift_agg_refusal_row;
use crate::root::am::SIFT_COL_FORMAT_MINOR;
use crate::root::choices_cube_exports::{
    SiftRsChFormatNoticeArgs, sift_rs_ch_after_auto_off, sift_rs_ch_filter_point_tid,
    sift_rs_ch_format_notice, sift_rs_ch_kind_bit, sift_rs_ch_split_paths,
};
use crate::seg::SiftColLeafStatsC;
use crate::table::col::api::SiftColDef;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use std::ffi::CString;
fn cstr_opt(p: *const c_char) -> &'static str {
    if p.is_null() {
        ""
    } else {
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
    index: *mut HostRel,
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
        let r = unsafe { sift_rs_ch_find_msg_row(self.rows_ptr, self.nrows, id.as_ptr()) };
        if r.is_null() {
            return Err(SiftError::invariant(format!(
                "docs/messages.tsv has no row \"{}\"",
                id.to_string_lossy()
            )));
        }
        Ok(r)
    }
    fn add(&mut self, id: &CStr, value: CString, cost: Option<CString>) -> Result<(), SiftError> {
        let row = self.msg_row(id)?;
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
            self.minor_choice = unsafe { (*row).choice };
        }
        Ok(())
    }
    fn stats(&mut self) -> Result<*const SiftColLeafStatsC, SiftError> {
        if self.ls.is_null() {
            let mut c = choices_par::Invalidate {
                arg0: self.index.cast(),
                ..Default::default()
            };
            unsafe { c.execute() }?;
            self.ls = c.arg1.cast();
        }
        Ok(self.ls)
    }
    fn opt_str(&self, which: i64) -> Result<*const c_char, SiftError> {
        let mut c = choices_par::LayoutWidth {
            arg0: self.index.cast(),
            number0: which,
            ..Default::default()
        };
        unsafe { c.execute() }?;
        Ok(c.arg1.cast())
    }
}
fn after_auto(opt: *const c_char) -> Option<*const c_char> {
    unsafe {
        let off = sift_rs_ch_after_auto_off(opt);
        (off >= 0).then(|| opt.add(off as usize))
    }
}
unsafe extern "C" fn caps_add_cb(ctx: *mut c_void, id: *const c_char, val: *const c_char) {
    let (d, id_c) = unsafe { (&mut *ctx.cast::<DeriveState>(), CStr::from_ptr(id)) };
    let val_c = to_cstring(cstr_opt(val));
    let _ = d.add(id_c, val_c, None);
}
fn derive_all(
    heap: *mut HostRel,
    index: *mut HostRel,
    kinds: c_int,
) -> Result<(Vec<FoundItem>, c_int, *const c_char), SiftError> {
    unsafe {
        let mut init = choices_par::ReadOptions {
            arg0: index.cast(),
            ..Default::default()
        };
        init.execute()?;
        let mut d = DeriveState {
            index,
            kinds,
            mcxt: init.arg1.cast(),
            rows_ptr: init.arg2.cast(),
            nrows: init.number0 as i32,
            defs_cols: init.arg3.cast(),
            defs_ncols: init.number1 as i32,
            ls: ptr::null(),
            minor: 0,
            minor_choice: ptr::null(),
            out: Vec::new(),
        };
        let ko = d.opt_str(0)?;
        if let Some(aa) = after_auto(ko) {
            let aas = cstr_opt(aa);
            let mut sc = choices_par::ScopeKind {
                arg0: heap.cast(),
                arg1: index.cast(),
                ..Default::default()
            };
            let scs = if !heap.is_null() {
                sc.execute()?;
                cstr_opt(sc.arg2.cast())
            } else {
                ""
            };
            let is_scope = !scs.is_empty()
                && aas.starts_with(scs)
                && aas.as_bytes().get(scs.len()) == Some(&b',');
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
        let mut al_c = choices_par::LayoutOptions {
            arg0: index.cast(),
            ..Default::default()
        };
        al_c.execute()?;
        d.add_nonempty(c"array-lengths", al_c.arg1.cast())?;
        let mut pa_c = choices_par::KeyOptions {
            arg0: index.cast(),
            ..Default::default()
        };
        pa_c.execute()?;
        if pa_c.flag0 {
            let paths = pa_c.arg1.cast::<c_char>();
            let (mut js_need, mut ar_need) = (0usize, 0usize);
            sift_rs_ch_split_paths(
                paths,
                ptr::null_mut(),
                0,
                &mut js_need,
                ptr::null_mut(),
                0,
                &mut ar_need,
            );
            let mut js = vec![0u8; js_need.max(1)];
            let mut ar = vec![0u8; ar_need.max(1)];
            sift_rs_ch_split_paths(
                paths,
                js.as_mut_ptr().cast(),
                js.len(),
                &mut js_need,
                ar.as_mut_ptr().cast(),
                ar.len(),
                &mut ar_need,
            );
            d.add_nonempty(c"jsonb-paths", js.as_ptr().cast())?;
            d.add_nonempty(c"array-elements", ar.as_ptr().cast())?;
        }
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
        let mut pt_c = choices_par::FilterOptions {
            arg0: index.cast(),
            ..Default::default()
        };
        pt_c.execute()?;
        let pt_opt = cstr_opt(pt_c.arg1.cast());
        if !pt_opt.is_empty() && pt_opt != "off" {
            let list = pt_c.arg2.cast::<c_char>();
            let rk = pt_c.arg3.cast::<c_char>();
            let need = sift_rs_ch_filter_point_tid(list, rk, ptr::null_mut(), 0);
            let mut buf = vec![0u8; need.max(1)];
            sift_rs_ch_filter_point_tid(list, rk, buf.as_mut_ptr().cast(), buf.len());
            let shown = cstr_opt(buf.as_ptr().cast());
            if !shown.is_empty() {
                if pt_c.flag0 {
                    d.add(c"point-directory-auto", to_cstring(shown), None)?;
                } else if pt_c.flag1 {
                    d.add(c"point-tid-key-cut", to_cstring(shown), None)?;
                } else {
                    let ls = d.stats()?;
                    for c in 0..(d.defs_ncols.max(0) as usize) {
                        if (*ls.add(c)).point_tid_units > 0.0 {
                            d.need_minor(
                                i32::from(SIFT_COL_FORMAT_EXACTSLOT),
                                c"point-tid-explicit",
                            )?;
                            d.add(c"point-tid-explicit", to_cstring(shown), None)?;
                            break;
                        }
                    }
                }
            }
        }
        let mut oa_c = choices_par::GroupOptions {
            arg0: index.cast(),
            ..Default::default()
        };
        oa_c.execute()?;
        let oa_opt = cstr_opt(oa_c.arg1.cast());
        let (al, ga, gl, explicit_layout) = (
            oa_c.flag0,
            oa_c.flag1,
            oa_c.arg2.cast::<c_char>(),
            oa_c.flag2,
        );
        if !oa_opt.is_empty() || al {
            if oa_opt != "off" {
                let ls = d.stats()?;
                let (mut val, mut cost) = (ptr::null_mut(), ptr::null_mut());
                let mut minor: c_int = 0;
                if sift_rs_ch_derive_order_arrays(SiftRsChDeriveOrderArraysArgs {
                    mcxt: d.mcxt,
                    index,
                    heap,
                    defs: d.defs_cols,
                    ncols: d.defs_ncols,
                    ls,
                    al,
                    ga,
                    gl_raw: gl,
                    leaf_name_cb: sift_cpg_ch_leaf_name,
                    chunks_cb: sift_cpg_ch_chunks,
                    group_reason_cb: sift_cpg_ch_grp_reason,
                    out_val: &mut val,
                    out_cost: &mut cost,
                    out_minor: &mut minor,
                }) {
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
                    if sift_rs_ch_derive_order_layout(SiftRsChDeriveOrderLayoutArgs {
                        mcxt: d.mcxt,
                        index,
                        defs: d.defs_cols,
                        ncols: d.defs_ncols,
                        ls,
                        explicit_opt: explicit_layout,
                        leaf_name_cb: sift_cpg_ch_leaf_name,
                        chunks_cb: sift_cpg_ch_chunks,
                        out_val: &mut lval,
                        out_cost: &mut lcost,
                        out_minor: &mut lminor,
                    }) {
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
        let mut tr_c = choices_par::RowKey {
            arg0: heap.cast(),
            arg1: index.cast(),
            ..Default::default()
        };
        tr_c.execute()?;
        let rk_s = cstr_opt(tr_c.arg2.cast());
        if tr_c.flag0 {
            d.add(
                if tr_c.flag1 {
                    c"sift-col-index-installed-row-triggers"
                } else {
                    c"sift-col-index-installed-two-statement-triggers"
                },
                to_cstring(rk_s),
                None,
            )?;
            if tr_c.flag2 {
                d.add(c"track-changes-concurrent", to_cstring(rk_s), None)?;
            }
        } else if !tr_c.arg3.is_null() {
            d.add(
                c"sift-col-index-does-not-track-changes",
                to_cstring(cstr_opt(tr_c.arg3.cast())),
                None,
            )?;
        }
        if !heap.is_null() {
            let mut kc_c = choices_par::KeyCut {
                arg0: index.cast(),
                ..Default::default()
            };
            kc_c.execute()?;
            if !kc_c.arg1.is_null() {
                d.add(
                    c"key-cut-advised",
                    to_cstring(cstr_opt(kc_c.arg1.cast())),
                    None,
                )?;
            }
        }
        let mut has_wk = false;
        for def in opt_slice(d.defs_cols, d.defs_ncols.max(0) as usize) {
            if def.parent >= 0 && cstr_opt(def.path).ends_with("#key") {
                has_wk = true;
                break;
            }
        }
        if has_wk {
            let ls = d.stats()?;
            let mut val = ptr::null_mut();
            if sift_rs_ch_derive_key_overflow(d.mcxt, d.defs_cols, d.defs_ncols, ls, &mut val) {
                d.add(c"wildcard-keys-overflow", to_cstring(cstr_opt(val)), None)?;
            }
        }
        if !heap.is_null() {
            let mut fk_c = sift_pg_base::pg_leaf!(choices_par::HeapOptions; arg0: heap.cast(), arg1: index.cast());
            fk_c.execute()?;
            d.add_nonempty(c"foreign-key-not-indexed", fk_c.arg2.cast())?;
            let mut hu_c = sift_pg_base::pg_leaf!(choices_par::IndexOptions; arg0: heap.cast(), arg1: index.cast());
            hu_c.execute()?;
            let nh = hu_c.number0.max(0) as usize;
            let names = crate::guard::opt_slice(hu_c.arg2.cast::<*const c_char>(), nh);
            let mut cols = String::new();
            for &nm_p in names {
                if !nm_p.is_null() && sift_rs_col_volatile_name(nm_p) {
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
        if (d.kinds & SIFT_CHOICE_CAP) != 0 {
            let mut cap_c = choices_par::ParallelInfo {
                arg0: index.cast(),
                arg1: ((caps_add_cb as *const ()).cast_mut()).cast(),
                arg2: (ptr::from_mut(&mut d)).cast(),
                ..Default::default()
            };
            cap_c.execute()?;
        }
        let mut sm_c = choices_par::ScopeSpecs {
            arg0: index.cast(),
            ..Default::default()
        };
        sm_c.execute()?;
        if sm_c.flag0 {
            let m = if sm_c.flag1 {
                i32::from(SIFT_COL_FORMAT_SCOPEKEY)
            } else if sm_c.flag2 {
                i32::from(SIFT_COL_FORMAT_TWOHOP)
            } else {
                i32::from(SIFT_COL_FORMAT_SCOPE)
            };
            d.need_minor(m, c"scope-format-minor")?;
        }
        Ok((d.out, d.minor, d.minor_choice))
    }
}
pub(crate) fn choices_say_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
    kinds: c_int,
    build: bool,
) -> Result<(), SiftError> {
    unsafe {
        let (found, minor, minor_choice) = derive_all(heap, index, kinds)?;
        if build {
            let mut sl = choices_par::ExplainLayout {
                arg0: heap.cast(),
                arg1: index.cast(),
                ..Default::default()
            };
            sl.execute()?;
        }
        if found.is_empty() {
            return Ok(());
        }
        let mut nm_c = choices_par::ScopeLayout {
            arg0: index.cast(),
            ..Default::default()
        };
        nm_c.execute()?;
        let name = nm_c.arg1.cast::<c_char>();
        let has_scope = nm_c.flag0;
        let cur_minor = nm_c.number0 as i32;
        let mut kbits = Vec::with_capacity(found.len());
        let mut chs = Vec::with_capacity(found.len());
        let mut vals = Vec::with_capacity(found.len());
        for f in &found {
            kbits.push(sift_rs_ch_kind_bit((*f.row).kind));
            chs.push((*f.row).choice);
            vals.push(f.value.as_ptr());
        }
        let (mut hneed, mut dneed) = (0usize, 0usize);
        if sift_rs_ch_format_notice(SiftRsChFormatNoticeArgs {
            name,
            kind_bits: opt_slice(kbits.as_ptr(), (found.len() as i32).max(0) as usize),
            choices: opt_slice(chs.as_ptr(), (found.len() as i32).max(0) as usize),
            values: opt_slice(vals.as_ptr(), (found.len() as i32).max(0) as usize),
            n: found.len() as i32,
            head_buf: ptr::null_mut(),
            head_cap: 0,
            head_need_out: &mut hneed,
            detail_buf: ptr::null_mut(),
            detail_cap: 0,
            detail_need_out: &mut dneed,
        }) {
            let mut head = vec![0u8; hneed.max(1)];
            let mut detail = vec![0u8; dneed.max(1)];
            sift_rs_ch_format_notice(SiftRsChFormatNoticeArgs {
                name,
                kind_bits: opt_slice(kbits.as_ptr(), (found.len() as i32).max(0) as usize),
                choices: opt_slice(chs.as_ptr(), (found.len() as i32).max(0) as usize),
                values: opt_slice(vals.as_ptr(), (found.len() as i32).max(0) as usize),
                n: found.len() as i32,
                head_buf: head.as_mut_ptr().cast(),
                head_cap: head.len(),
                head_need_out: &mut hneed,
                detail_buf: detail.as_mut_ptr().cast(),
                detail_cap: detail.len(),
                detail_need_out: &mut dneed,
            });
            let mut say = choices_par::FinalLayout {
                arg0: index.cast(),
                arg1: name.cast(),
                arg2: head.as_mut_ptr().cast(),
                arg3: detail.as_mut_ptr().cast(),
                arg4: minor_choice.cast_mut().cast(),
                ..Default::default()
            };
            say.arg5 = if minor > 0 {
                sift_rs_bld_minor_lib(minor).cast_mut().cast()
            } else {
                ptr::null_mut()
            };
            say.number0 = i64::from(minor);
            say.number1 = i64::from(cur_minor);
            say.number2 = i64::from(SIFT_COL_FORMAT_MINOR);
            say.number3 = i64::from(SIFT_COL_FORMAT_SCOPE);
            say.flag0 = build && has_scope;
            say.flag1 = (kinds & SIFT_CHOICE_AUTO) != 0;
            say.execute()?;
        }
        Ok(())
    }
}
pub(crate) fn index_choices_impl(fcinfo: *mut HostCallInfo) -> Result<(), SiftError> {
    let mut op = choices_par::OpenChoices {
        arg0: fcinfo.cast(),
        ..Default::default()
    };
    unsafe { op.execute() }?;
    let (index, heap, qname) = (op.arg1, op.arg2, op.arg3);
    let res = (|| -> Result<(), SiftError> {
        let (found, _, _) = derive_all(heap.cast(), index.cast(), SIFT_CHOICE_ALL)?;
        for f in &found {
            let mut put = choices_par::WriteChoice {
                arg0: fcinfo.cast(),
                arg1: f.row.cast_mut().cast(),
                arg2: (f.value.as_ptr().cast_mut()).cast(),
                arg3: (f
                    .cost
                    .as_ref()
                    .map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut()))
                .cast(),
                arg4: qname,
                ..Default::default()
            };
            unsafe { put.execute() }?;
        }
        Ok(())
    })();
    let mut cl = choices_par::CloseChoices {
        arg0: heap,
        arg1: index,
        ..Default::default()
    };
    let cl_res = unsafe { cl.execute() };
    res?;
    cl_res
}
pub(crate) fn help_impl(fcinfo: *mut HostCallInfo) -> Result<(), SiftError> {
    let mut h = choices_par::ExplainOptions {
        arg0: fcinfo.cast(),
        ..Default::default()
    };
    unsafe { h.execute() }?;
    let (rsi, rows_ptr, nrows, all, slug) = (
        h.arg1,
        h.arg2.cast::<SiftMsgRowC>(),
        h.number0 as i32,
        h.flag0,
        h.arg3.cast::<c_char>(),
    );
    unsafe {
        sift_rs_ch_help_run(
            rsi,
            opt_slice(rows_ptr, nrows.max(0) as usize),
            all,
            slug,
            sift_agg_refusal_row,
            sift_cpg_ch_help_row,
        )
    }
}

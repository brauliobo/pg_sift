use crate::abi::bm::{
    SIFT_COL_FORMAT_EXACTSLOT, SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_SCOPEKEY, SIFT_COL_FORMAT_TWOHOP,
};
use crate::build::choices::sift_rs_bld_minor_lib;
use crate::build::choices_orch::{SiftMsgRowC, key_overflow, order_arrays, order_layout, sift_rs_ch_help_run};
use crate::build::pg::choices_par;
use crate::build::pg::choices_par::sift_cpg_ch_help_row;
use crate::build::ranges::volatile_name;
use crate::build::{SIFT_CHOICE_ALL, SIFT_CHOICE_AUTO, SIFT_CHOICE_CAP};
use crate::host::sift_agg_refusal_row;
use crate::root::am::SIFT_COL_FORMAT_MINOR;
use crate::root::choices_cube_exports::{
    sift_rs_ch_after_auto_off, sift_rs_ch_filter_point_tid, sift_rs_ch_format_notice, sift_rs_ch_kind_bit,
    sift_rs_ch_split_paths,
};
use crate::seg::SiftColLeafStatsC;
use crate::table::col::api::SiftColDef;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::guard::opt_slice;
use std::ffi::CString;
fn to_cstring(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}
struct FoundItem {
    row: SiftMsgRowC,
    value: CString,
    cost: Option<CString>,
}
struct DeriveState<'a> {
    index: &'a HostRel,
    kinds: c_int,
    rows: &'a [SiftMsgRowC],
    defs: &'a [SiftColDef],
    stats: Option<Vec<SiftColLeafStatsC>>,
    minor: c_int,
    minor_choice: *const c_char,
    out: Vec<FoundItem>,
}
impl DeriveState<'_> {
    fn msg_row(&self, id: &CStr) -> Result<SiftMsgRowC, SiftError> {
        let want = id.to_str().unwrap_or("");
        self.rows
            .iter()
            .find(|r| unsafe { cstr_or_empty(r.id) == want })
            .copied()
            .ok_or_else(|| SiftError::invariant(format!("docs/messages.tsv has no row \"{}\"", id.to_string_lossy())))
    }
    fn add(&mut self, id: &CStr, value: CString, cost: Option<CString>) -> Result<(), SiftError> {
        let row = self.msg_row(id)?;
        let kbit = unsafe { sift_rs_ch_kind_bit(row.kind) };
        if (self.kinds & kbit) != 0 {
            self.out.push(FoundItem { row, value, cost });
        }
        Ok(())
    }
    fn add_nonempty(&mut self, id: &CStr, s: &str) -> Result<(), SiftError> {
        if !s.is_empty() {
            self.add(id, to_cstring(s), None)?;
        }
        Ok(())
    }
    fn need_minor(&mut self, m: c_int, id: &CStr) -> Result<(), SiftError> {
        if m > self.minor {
            self.minor = m;
            let row = self.msg_row(id)?;
            self.minor_choice = row.choice;
        }
        Ok(())
    }
    fn stats(&mut self) -> Result<&[SiftColLeafStatsC], SiftError> {
        match self.stats {
            Some(ref stats) => Ok(stats),
            None => {
                let ptr = choices_par::invalidate_and_stats(self.index)?;
                Ok(self.stats.insert(unsafe { opt_slice(ptr, self.defs.len()) }.to_vec()))
            }
        }
    }
    fn opt_str(&self, which: i32) -> &CStr {
        let w = match which {
            0 => 2,
            1 => 10,
            2 => 6,
            _ => 8,
        };
        unsafe {
            let p = crate::root::pg_callbacks::opt_str(self.index.as_ptr(), w);
            if p.is_null() { c"" } else { CStr::from_ptr(p) }
        }
    }
}
fn after_auto(opt: &CStr) -> Option<&str> {
    let off = unsafe { sift_rs_ch_after_auto_off(opt.as_ptr()) };
    opt.to_str().ok()?.get(usize::try_from(off).ok()?..)
}
unsafe extern "C" fn caps_add_cb(ctx: *mut c_void, id: *const c_char, val: *const c_char) {
    if ctx.is_null() || id.is_null() {
        return;
    }
    let (d, id_c, val_c) =
        unsafe { (&mut *ctx.cast::<DeriveState<'_>>(), CStr::from_ptr(id), to_cstring(cstr_or_empty(val))) };
    let _ = d.add(id_c, val_c, None);
}
fn derive_all(
    heap: Option<&HostRel>,
    index: &HostRel,
    kinds: c_int,
) -> Result<(Vec<FoundItem>, c_int, *const c_char), SiftError> {
    unsafe {
        let (rows_ptr, nrows, defs_cols, defs_ncols) = choices_par::read_choices_init(index)?;
        let defs = opt_slice(defs_cols, defs_ncols.max(0) as usize);
        let mut d = DeriveState {
            index,
            kinds,
            rows: opt_slice(rows_ptr, nrows.max(0) as usize),
            defs,
            stats: None,
            minor: 0,
            minor_choice: ptr::null(),
            out: Vec::new(),
        };
        let ko = d.opt_str(0);
        if let Some(aas) = after_auto(ko) {
            let scs = if let Some(heap) = heap {
                let mut out = ptr::null();
                crate::keycols::sift_rs_col_scope_key(heap, index, false, &mut out)?;
                cstr_or_empty(out)
            } else {
                ""
            };
            let is_scope = !scs.is_empty() && aas.starts_with(scs) && aas.as_bytes().get(scs.len()) == Some(&b',');
            d.add(if is_scope { c"key-order-scope" } else { c"key-order-auto" }, to_cstring(aas), None)?;
        } else {
            let kos = ko.to_str().unwrap_or("");
            if !kos.is_empty() && kos != "off" {
                d.add(c"key-order", to_cstring(kos), None)?;
            }
        }
        d.add_nonempty(c"array-lengths", cstr_or_empty(choices_par::array_lengths_names(index)?))?;
        if let Some(paths) = choices_par::auto_paths_opt(index)? {
            let (mut js_need, mut ar_need) = (0usize, 0usize);
            sift_rs_ch_split_paths(paths, ptr::null_mut(), 0, &mut js_need, ptr::null_mut(), 0, &mut ar_need);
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
            d.add_nonempty(c"jsonb-paths", cstr_or_empty(js.as_ptr().cast()))?;
            d.add_nonempty(c"array-elements", cstr_or_empty(ar.as_ptr().cast()))?;
        }
        for (which, id) in [(1, c"key-lists"), (2, c"cube-ranking"), (3, c"rows-rollup")] {
            if let Some(a) = after_auto(d.opt_str(which)) {
                d.add(id, to_cstring(a), None)?;
            }
        }
        let (pt_p, list, rk, pt_auto, pt_kc) = choices_par::point_tid_options(index);
        let pt_opt = cstr_or_empty(pt_p);
        if !pt_opt.is_empty() && pt_opt != "off" {
            let need = sift_rs_ch_filter_point_tid(list, rk, ptr::null_mut(), 0);
            let mut buf = vec![0u8; need.max(1)];
            sift_rs_ch_filter_point_tid(list, rk, buf.as_mut_ptr().cast(), buf.len());
            let shown = cstr_or_empty(buf.as_ptr().cast());
            if !shown.is_empty() {
                if pt_auto {
                    d.add(c"point-directory-auto", to_cstring(shown), None)?;
                } else if pt_kc {
                    d.add(c"point-tid-key-cut", to_cstring(shown), None)?;
                } else {
                    if d.stats()?.iter().any(|s| s.point_tid_units > 0.0) {
                        d.need_minor(i32::from(SIFT_COL_FORMAT_EXACTSLOT), c"point-tid-explicit")?;
                        d.add(c"point-tid-explicit", to_cstring(shown), None)?;
                    }
                }
            }
        }
        let (oa_p, gl, al, ga, explicit_layout) = choices_par::order_array_options(index)?;
        let oa_opt = cstr_or_empty(oa_p);
        if (!oa_opt.is_empty() || al) && oa_opt != "off" {
            let group = ga.then(|| cstr_or_empty(gl));
            if let Some(choice) = order_arrays(index, heap, defs, d.stats()?, group) {
                let id = if al { c"order-array-auto" } else { c"order-array-listed" };
                d.need_minor(choice.minor, id)?;
                d.add(id, to_cstring(&choice.value), choice.cost.as_deref().map(to_cstring))?;
            }
            if !oa_opt.is_empty()
                && let Some(choice) = order_layout(index, defs, d.stats()?, explicit_layout)
            {
                d.need_minor(choice.minor, c"order-layout")?;
                d.add(c"order-layout", to_cstring(&choice.value), choice.cost.as_deref().map(to_cstring))?;
            }
        }
        let (rk_p, rk_on, rk_ctid, rk_inc, rk_why) = choices_par::row_key_choice(heap, index)?;
        let rk_s = cstr_or_empty(rk_p);
        if rk_on {
            d.add(
                if rk_ctid {
                    c"sift-col-index-installed-row-triggers"
                } else {
                    c"sift-col-index-installed-two-statement-triggers"
                },
                to_cstring(rk_s),
                None,
            )?;
            if rk_inc {
                d.add(c"track-changes-concurrent", to_cstring(rk_s), None)?;
            }
        } else if !rk_why.is_null() {
            d.add(c"sift-col-index-does-not-track-changes", to_cstring(cstr_or_empty(rk_why)), None)?;
        }
        if heap.is_some() {
            let note = crate::root::cluster::col_key_cut_note_impl(index.as_ptr())?;
            if !note.is_null() {
                d.add(c"key-cut-advised", to_cstring(cstr_or_empty(note)), None)?;
            }
        }
        let has_wk = defs.iter().any(|def| def.parent >= 0 && cstr_or_empty(def.path).ends_with("#key"));
        if has_wk && let Some(val) = key_overflow(defs, d.stats()?) {
            d.add(c"wildcard-keys-overflow", to_cstring(&val), None)?;
        }
        if let Some(heap_ref) = heap {
            d.add_nonempty(
                c"foreign-key-not-indexed",
                cstr_or_empty(choices_par::unindexed_fk_names(heap_ref, index)?),
            )?;
            let names = choices_par::indexed_att_names(heap_ref, index)?;
            let mut cols = String::new();
            for nm_p in names {
                if nm_p.is_null() {
                    continue;
                }
                let name = CStr::from_ptr(nm_p);
                if volatile_name(name) {
                    if !cols.is_empty() {
                        cols.push_str(", ");
                    }
                    cols.push_str(name.to_str().unwrap_or(""));
                }
            }
            if !cols.is_empty() {
                d.add(c"hot-update-columns", to_cstring(&cols), None)?;
            }
        }
        if (d.kinds & SIFT_CHOICE_CAP) != 0 {
            choices_par::run_col_caps(
                index,
                (caps_add_cb as *const ()).cast::<core::ffi::c_void>().cast_mut(),
                ptr::from_mut(&mut d).cast(),
            )?;
        }
        let (has_scope, coded, two) = choices_par::scope_minor_flags(index)?;
        if has_scope {
            let m = if coded {
                i32::from(SIFT_COL_FORMAT_SCOPEKEY)
            } else if two {
                i32::from(SIFT_COL_FORMAT_TWOHOP)
            } else {
                i32::from(SIFT_COL_FORMAT_SCOPE)
            };
            d.need_minor(m, c"scope-format-minor")?;
        }
        Ok((d.out, d.minor, d.minor_choice))
    }
}
pub(crate) fn choices_say_impl(heap: Option<&HostRel>, index: &HostRel, kinds: c_int) -> Result<(), SiftError> {
    unsafe {
        let (found, minor, minor_choice) = derive_all(heap, index, kinds)?;
        if let Some(heap) = heap {
            choices_par::say_same_layout(heap, index)?;
        }
        if found.is_empty() {
            return Ok(());
        }
        let (name, has_scope, cur_minor) = choices_par::scope_layout_info(index)?;
        let mut kbits = Vec::with_capacity(found.len());
        let mut chs = Vec::with_capacity(found.len());
        let mut vals = Vec::with_capacity(found.len());
        for f in &found {
            kbits.push(sift_rs_ch_kind_bit(f.row.kind));
            chs.push(f.row.choice);
            vals.push(f.value.as_ptr());
        }
        let (mut hneed, mut dneed) = (0usize, 0usize);
        if sift_rs_ch_format_notice(
            name,
            &kbits,
            &chs,
            &vals,
            found.len() as i32,
            ptr::null_mut(),
            0,
            &mut hneed,
            ptr::null_mut(),
            0,
            &mut dneed,
        ) {
            let mut head = vec![0u8; hneed.max(1)];
            let mut detail = vec![0u8; dneed.max(1)];
            sift_rs_ch_format_notice(
                name,
                &kbits,
                &chs,
                &vals,
                found.len() as i32,
                head.as_mut_ptr().cast(),
                head.len(),
                &mut hneed,
                detail.as_mut_ptr().cast(),
                detail.len(),
                &mut dneed,
            );
            let lib = if minor > 0 { sift_rs_bld_minor_lib(minor) } else { ptr::null() };
            choices_par::say_final_layout(
                index,
                cstr_or_empty(name),
                cstr_or_empty(head.as_ptr().cast()),
                cstr_or_empty(detail.as_ptr().cast()),
                cstr_or_empty(minor_choice),
                cstr_or_empty(lib),
                minor,
                cur_minor,
                SIFT_COL_FORMAT_MINOR,
                i32::from(SIFT_COL_FORMAT_SCOPE),
                heap.is_some() && has_scope,
                (kinds & SIFT_CHOICE_AUTO) != 0,
            )?;
        }
        Ok(())
    }
}
pub(crate) fn index_choices_impl(fc: &HostCallInfo) -> Result<(), SiftError> {
    let (index, heap, qname) = choices_par::open_choices_srf(fc)?;
    let res = (|| -> Result<(), SiftError> {
        let (found, _, _) = unsafe { derive_all(Some(&*heap), &*index, SIFT_CHOICE_ALL)? };
        for f in &found {
            unsafe {
                choices_par::write_choice_row(
                    fc,
                    &f.row,
                    f.value.as_ptr(),
                    f.cost.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                    qname,
                )?;
            }
        }
        Ok(())
    })();
    let cl_res = unsafe {
        let r1 = crate::root::pg_callbacks::table_close(heap, crate::abi::consts::ACCESS_SHARE_LOCK);
        let r2 = crate::root::pg_callbacks::index_close(index, crate::abi::consts::ACCESS_SHARE_LOCK);
        r1.and(r2)
    };
    res?;
    cl_res
}
pub(crate) fn help_impl(fcinfo: &HostCallInfo) -> Result<(), SiftError> {
    let (rsi, rows_ptr, nrows, all, slug) = choices_par::explain_options_srf(fcinfo)?;
    unsafe { sift_rs_ch_help_run(rsi.cast(), rows_ptr, nrows, all, slug, sift_agg_refusal_row, sift_cpg_ch_help_row) }
}

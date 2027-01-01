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
use crate::seg::SiftColLeafStatsC;
use crate::table::col::api::SiftColDef;
use core::ffi::{CStr, c_int};
use sift_abi::{HostCallInfo, HostRel};
use sift_f1_col::choices_logic::{
    ChoiceSummaryItem, after_auto as after_auto_str, choice_kind_bit, filter_point_tid_list, format_choices_notice,
    split_auto_paths,
};
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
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
    minor_choice: String,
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
        let kbit = choice_kind_bit(unsafe { cstr_or_empty(row.kind) });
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
            self.minor_choice = unsafe { cstr_or_empty(row.choice) }.to_owned();
        }
        Ok(())
    }
    fn stats(&mut self) -> Result<&[SiftColLeafStatsC], SiftError> {
        match self.stats {
            Some(ref stats) => Ok(stats),
            None => {
                let stats = choices_par::invalidate_and_stats(self.index, self.defs.len())?;
                Ok(self.stats.insert(stats))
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
        choices_par::index_option(self.index, w)
    }
}
fn after_auto(opt: &CStr) -> Option<&str> {
    after_auto_str(opt.to_str().ok()?)
}
fn text(s: &CStr) -> &str {
    s.to_str().unwrap_or("")
}
fn derive_all(
    heap: Option<&HostRel>,
    index: &HostRel,
    kinds: c_int,
) -> Result<(Vec<FoundItem>, c_int, String), SiftError> {
    unsafe {
        let (rows, defs) = choices_par::read_choices_init(index)?;
        let mut d = DeriveState {
            index,
            kinds,
            rows,
            defs,
            stats: None,
            minor: 0,
            minor_choice: String::new(),
            out: Vec::new(),
        };
        let ko = d.opt_str(0);
        if let Some(aas) = after_auto(ko) {
            let scope = heap.map(|heap| crate::keycols::scope_key_impl(heap, index, false)).transpose()?.flatten();
            let scs = scope.as_deref().unwrap_or("");
            let is_scope = !scs.is_empty() && aas.starts_with(scs) && aas.as_bytes().get(scs.len()) == Some(&b',');
            d.add(if is_scope { c"key-order-scope" } else { c"key-order-auto" }, to_cstring(aas), None)?;
        } else {
            let kos = ko.to_str().unwrap_or("");
            if !kos.is_empty() && kos != "off" {
                d.add(c"key-order", to_cstring(kos), None)?;
            }
        }
        d.add_nonempty(c"array-lengths", &choices_par::array_lengths_names(index)?)?;
        if let Some(paths) = choices_par::auto_paths_opt(index)? {
            let (js, ar) = split_auto_paths(text(&paths));
            d.add_nonempty(c"jsonb-paths", &js)?;
            d.add_nonempty(c"array-elements", &ar)?;
        }
        for (which, id) in [(1, c"key-lists"), (2, c"cube-ranking"), (3, c"rows-rollup")] {
            if let Some(a) = after_auto(d.opt_str(which)) {
                d.add(id, to_cstring(a), None)?;
            }
        }
        let (pt_p, list, rk, pt_auto, pt_kc) = choices_par::point_tid_options(index);
        let pt_opt = text(pt_p);
        if !pt_opt.is_empty() && pt_opt != "off" {
            let shown = filter_point_tid_list(text(list), rk.map(text));
            if !shown.is_empty() {
                if pt_auto {
                    d.add(c"point-directory-auto", to_cstring(&shown), None)?;
                } else if pt_kc {
                    d.add(c"point-tid-key-cut", to_cstring(&shown), None)?;
                } else {
                    if d.stats()?.iter().any(|s| s.point_tid_units > 0.0) {
                        d.need_minor(i32::from(SIFT_COL_FORMAT_EXACTSLOT), c"point-tid-explicit")?;
                        d.add(c"point-tid-explicit", to_cstring(&shown), None)?;
                    }
                }
            }
        }
        let (oa_p, gl, al, ga, explicit_layout) = choices_par::order_array_options(index);
        let oa_opt = text(oa_p);
        if (!oa_opt.is_empty() || al) && oa_opt != "off" {
            let group = ga.then(|| text(gl));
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
        let rk_s = text(rk_p);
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
        } else if let Some(why) = rk_why {
            d.add(c"sift-col-index-does-not-track-changes", why.to_owned(), None)?;
        }
        if heap.is_some() {
            let note = crate::root::cluster::col_key_cut_note_impl(index)?;
            if !note.is_null() {
                d.add(c"key-cut-advised", to_cstring(cstr_or_empty(note)), None)?;
            }
        }
        let has_wk = defs
            .iter()
            .any(|def| def.parent >= 0 && def.path().and_then(|p| p.to_str().ok()).unwrap_or("").ends_with("#key"));
        if has_wk && let Some(val) = key_overflow(defs, d.stats()?) {
            d.add(c"wildcard-keys-overflow", to_cstring(&val), None)?;
        }
        if let Some(heap_ref) = heap {
            d.add_nonempty(c"foreign-key-not-indexed", &choices_par::unindexed_fk_names(heap_ref, index)?)?;
            let names = choices_par::indexed_att_names(heap_ref, index)?;
            let volatile: Vec<&str> = names.iter().filter(|n| volatile_name(n)).map(|n| text(n)).collect();
            if !volatile.is_empty() {
                d.add(c"hot-update-columns", to_cstring(&volatile.join(", ")), None)?;
            }
        }
        if (d.kinds & SIFT_CHOICE_CAP) != 0 {
            choices_par::run_col_caps(index, &mut |id, val| {
                let _ = d.add(id, val, None);
            })?;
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
        let items: Vec<ChoiceSummaryItem<'_>> = found
            .iter()
            .map(|f| ChoiceSummaryItem {
                kind_bit: choice_kind_bit(cstr_or_empty(f.row.kind)),
                choice: cstr_or_empty(f.row.choice),
                value: f.value.to_str().unwrap_or(""),
            })
            .collect();
        if let Some((head, detail)) = format_choices_notice(text(&name), &items) {
            let lib = if minor > 0 { sift_rs_bld_minor_lib(minor) } else { c"" };
            choices_par::say_final_layout(
                index,
                text(&name),
                &head,
                &detail,
                &minor_choice,
                text(lib),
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
    let (found, _, _) = derive_all(Some(&heap), &index, SIFT_CHOICE_ALL)?;
    for f in &found {
        choices_par::write_choice_row(fc, &f.row, &f.value, f.cost.as_deref(), &qname)?;
    }
    Ok(())
}
pub(crate) fn help_impl(fcinfo: &HostCallInfo) -> Result<(), SiftError> {
    let call = choices_par::explain_options_srf(fcinfo)?;
    unsafe {
        sift_rs_ch_help_run(call.rsi, call.rows, call.all, text(call.slug), sift_agg_refusal_row, sift_cpg_ch_help_row)
    }
}

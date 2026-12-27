use crate::guard::opt_slice_mut;
use core::ffi::{c_char, c_int};
use sift_f1_col::choices_logic::{
    ChoiceSummaryItem, after_auto, choice_kind_bit, filter_point_tid_list, format_choices_notice,
    format_col_caps, select_order_minor, split_auto_paths,
};
unsafe fn write_cstr(s: &str, dst: *mut c_char, cap: usize) -> usize {
    let bytes = s.as_bytes();
    let need = bytes.len() + 1;
    if !dst.is_null() && cap >= need {
        let out = unsafe { opt_slice_mut(dst.cast::<u8>(), need) };
        out[..bytes.len()].copy_from_slice(bytes);
        out[bytes.len()] = 0;
    }
    need
}
use sift_pg_base::guard::opt_cstr;
pub(crate) unsafe extern "C" fn sift_rs_ch_kind_bit(kind: *const c_char) -> c_int {
    choice_kind_bit(unsafe { opt_cstr(kind) }.unwrap_or(""))
}
pub(crate) unsafe fn sift_rs_ch_after_auto_off(opt: *const c_char) -> c_int {
    let Some(s) = (unsafe { opt_cstr(opt) }) else {
        return -1;
    };
    match after_auto(s) {
        Some(rest) => (s.len() - rest.len()) as c_int,
        None => -1,
    }
}
pub(crate) unsafe fn sift_rs_ch_split_paths(
    paths: *const c_char,
    js_buf: *mut c_char,
    js_cap: usize,
    js_need_out: &mut usize,
    ar_buf: *mut c_char,
    ar_cap: usize,
    ar_need_out: &mut usize,
) {
    unsafe {
        let raw = opt_cstr(paths).unwrap_or("");
        let (js, ar) = split_auto_paths(raw);
        *js_need_out = write_cstr(&js, js_buf, js_cap);
        *ar_need_out = write_cstr(&ar, ar_buf, ar_cap);
    }
}
pub(crate) unsafe fn sift_rs_ch_filter_point_tid(
    list: *const c_char,
    row_key: *const c_char,
    out: *mut c_char,
    cap: usize,
) -> usize {
    unsafe {
        let (ls, rk) = (opt_cstr(list).unwrap_or(""), opt_cstr(row_key));
        let shown = filter_point_tid_list(ls, rk);
        write_cstr(&shown, out, cap)
    }
}
pub(crate) fn sift_rs_ch_order_minor(
    has_seek: bool,
    has_perm: bool,
    has_compact: bool,
    has_ends: bool,
) -> c_int {
    select_order_minor(has_seek, has_perm, has_compact, has_ends)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_ch_format_notice(
    name: *const c_char,
    kind_bits: &[c_int],
    choices: &[*const c_char],
    values: &[*const c_char],
    n: c_int,
    head_buf: *mut c_char,
    head_cap: usize,
    head_need_out: &mut usize,
    detail_buf: *mut c_char,
    detail_cap: usize,
    detail_need_out: &mut usize,
) -> bool {
    unsafe {
        let nu = n.max(0) as usize;
        let (nm, kbs, chs, vls) = (opt_cstr(name).unwrap_or(""), kind_bits, choices, values);
        let mut items = Vec::with_capacity(nu);
        for i in 0..nu {
            let (ch, vl) = (
                opt_cstr(chs[i]).unwrap_or(""),
                opt_cstr(vls[i]).unwrap_or(""),
            );
            items.push(ChoiceSummaryItem {
                kind_bit: kbs[i],
                choice: ch,
                value: vl,
            });
        }
        let Some((head, detail)) = format_choices_notice(nm, &items) else {
            return false;
        };
        *head_need_out = write_cstr(&head, head_buf, head_cap);
        *detail_need_out = write_cstr(&detail, detail_buf, detail_cap);
        true
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_format_caps(
    units: u32,
    sets_units: u32,
    pres_units: u32,
    rows_units: u32,
    fixed: bool,
    keyauto: bool,
    ndims: c_int,
    dim_labels: &[*const c_char],
    with_dim: &[u32],
    ncols: c_int,
    col_labels: &[*const c_char],
    col_pres: &[bool],
    bloom: &[u32],
    no_set: &[u32],
    no_pres: &[u32],
    nrolls: c_int,
    roll_labels: &[*const c_char],
    roll_is_rows: &[bool],
    with_roll: &[u32],
    out_buf: *mut c_char,
    out_cap: usize,
) -> usize {
    unsafe {
        let _nd = ndims.max(0) as usize;
        let _nc = ncols.max(0) as usize;
        let _nr = nrolls.max(0) as usize;
        let (dls_p, wd, cls_p, cpr, bl, ns, np, rls_p, rir, wr) = (
            dim_labels,
            with_dim,
            col_labels,
            col_pres,
            bloom,
            no_set,
            no_pres,
            roll_labels,
            roll_is_rows,
            with_roll,
        );
        let to_strs = |ptrs: &[*const c_char]| -> Vec<&str> {
            ptrs.iter().map(|&p| opt_cstr(p).unwrap_or("")).collect()
        };
        let (dls, cls, rls) = (to_strs(dls_p), to_strs(cls_p), to_strs(rls_p));
        let pairs = format_col_caps(
            units, sets_units, pres_units, rows_units, fixed, keyauto, &dls, wd, &cls, cpr, bl, ns,
            np, &rls, rir, wr,
        );
        let mut flat = Vec::new();
        for (id, val) in &pairs {
            flat.extend_from_slice(id.as_bytes());
            flat.push(0);
            flat.extend_from_slice(val.as_bytes());
            flat.push(0);
        }
        flat.push(0);
        if !out_buf.is_null() && out_cap >= flat.len() {
            opt_slice_mut(out_buf.cast::<u8>(), flat.len()).copy_from_slice(&flat);
        }
        flat.len()
    }
}

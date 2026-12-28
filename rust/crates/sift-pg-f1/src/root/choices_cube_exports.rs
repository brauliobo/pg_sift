use crate::guard::opt_slice_mut;
use core::ffi::{c_char, c_int};
use sift_f1_col::choices_logic::{
    ChoiceSummaryItem, after_auto, choice_kind_bit, filter_point_tid_list, format_choices_notice,
    format_col_caps, split_auto_paths,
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
pub(crate) unsafe fn sift_rs_ch_kind_bit(kind: *const c_char) -> c_int {
    choice_kind_bit(unsafe { opt_cstr(kind) }.unwrap_or(""))
}
pub(crate) unsafe fn sift_rs_ch_after_auto_off(opt: *const c_char) -> c_int {
    let Some(s) = (unsafe { opt_cstr(opt) }) else {
        return -1;
    };
    match after_auto(s) {
        Some(rest) => (s.len() - rest.len()) as i32,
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
pub(crate) struct SiftRsChFormatNoticeArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) name: *const c_char,
    pub(crate) kind_bits: &'a0 [c_int],
    pub(crate) choices: &'a1 [*const c_char],
    pub(crate) values: &'a2 [*const c_char],
    pub(crate) n: c_int,
    pub(crate) head_buf: *mut c_char,
    pub(crate) head_cap: usize,
    pub(crate) head_need_out: &'a3 mut usize,
    pub(crate) detail_buf: *mut c_char,
    pub(crate) detail_cap: usize,
    pub(crate) detail_need_out: &'a4 mut usize,
}
pub(crate) unsafe fn sift_rs_ch_format_notice(
    SiftRsChFormatNoticeArgs {
        name,
        kind_bits,
        choices,
        values,
        n,
        head_buf,
        head_cap,
        head_need_out,
        detail_buf,
        detail_cap,
        detail_need_out,
    }: SiftRsChFormatNoticeArgs<'_, '_, '_, '_, '_>,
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
pub(crate) struct SiftRsColFormatCapsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9> {
    pub(crate) units: u32,
    pub(crate) sets_units: u32,
    pub(crate) pres_units: u32,
    pub(crate) rows_units: u32,
    pub(crate) fixed: bool,
    pub(crate) keyauto: bool,
    pub(crate) ndims: c_int,
    pub(crate) dim_labels: &'a0 [*const c_char],
    pub(crate) with_dim: &'a1 [u32],
    pub(crate) ncols: c_int,
    pub(crate) col_labels: &'a2 [*const c_char],
    pub(crate) col_pres: &'a3 [bool],
    pub(crate) bloom: &'a4 [u32],
    pub(crate) no_set: &'a5 [u32],
    pub(crate) no_pres: &'a6 [u32],
    pub(crate) nrolls: c_int,
    pub(crate) roll_labels: &'a7 [*const c_char],
    pub(crate) roll_is_rows: &'a8 [bool],
    pub(crate) with_roll: &'a9 [u32],
    pub(crate) out_buf: *mut c_char,
    pub(crate) out_cap: usize,
}
pub(crate) unsafe fn sift_rs_col_format_caps(
    SiftRsColFormatCapsArgs {
        units,
        sets_units,
        pres_units,
        rows_units,
        fixed,
        keyauto,
        ndims,
        dim_labels,
        with_dim,
        ncols,
        col_labels,
        col_pres,
        bloom,
        no_set,
        no_pres,
        nrolls,
        roll_labels,
        roll_is_rows,
        with_roll,
        out_buf,
        out_cap,
    }: SiftRsColFormatCapsArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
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

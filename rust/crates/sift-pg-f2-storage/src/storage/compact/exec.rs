use core::ffi::c_int;
use sift_f2_compact::compact_exec::{FilterRowOutcome, classify_filter_row};
pub use sift_pg_table::types::CSiftCompactResult;
/* ---- 2. compact/par.c ---- */
pub(crate) fn sift_rs_par_res_add(dst: &mut CSiftCompactResult, src: &CSiftCompactResult) {
    if dst.new_gen == 0 {
        dst.new_gen = src.new_gen;
    }
    for (d, s) in [
        (&mut dst.rows_in, src.rows_in),
        (&mut dst.rows_out, src.rows_out),
        (&mut dst.dead_dropped, src.dead_dropped),
        (&mut dst.aborted_dropped, src.aborted_dropped),
        (&mut dst.frozen, src.frozen),
        (&mut dst.granules_copied, src.granules_copied),
        (&mut dst.granules_written, src.granules_written),
        (&mut dst.bytes_out, src.bytes_out),
        (&mut dst.dict_cols_remapped, src.dict_cols_remapped),
        (&mut dst.dict_codes_remapped, src.dict_codes_remapped),
    ] {
        *d += s;
    }
    dst.stripped = dst.stripped.max(src.stripped);
    dst.writer_bytes = dst.writer_bytes.max(src.writer_bytes);
}
/* ---- 3. compact/compact.c ---- */
pub fn sift_rs_compact_filter_row_cls(keep_dead: bool, is_dead: bool, xmin: u32, xid_status: c_int) -> c_int {
    match classify_filter_row(keep_dead, is_dead, xmin, xid_status) {
        FilterRowOutcome::KeepAsIs => 0,
        FilterRowOutcome::KeepFreeze { mark_settled, strip_xid } => {
            1 | (if mark_settled { 4 } else { 0 }) | (if strip_xid { 8 } else { 0 })
        }
        FilterRowOutcome::Drop { dead: true, .. } => 2,
        FilterRowOutcome::Drop { .. } => 3,
    }
}

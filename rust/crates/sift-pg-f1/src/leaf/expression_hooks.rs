use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{SiftF1RelC, SiftF1ScanC};
use crate::leaf::pg;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
pub(crate) fn get_base_type_try(typid: u32) -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::get_base_type(u64::from(typid)) }?;
    Ok(c as u32)
}
pub(crate) fn get_typtype_try(typid: u32) -> Result<c_char, sift_host::SiftError> {
    let c = pg::get_typtype(u64::from(typid))?;
    Ok(c as u8 as c_char)
}
pub(crate) fn get_typlenbyval_try(typid: u32) -> Result<(i16, bool), sift_host::SiftError> {
    let (mut typlen, mut typbyval) = (0, false);
    // SAFETY: both outputs are locals of this call.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| sift_pg_sys::pg::get_typlenbyval(typid, &mut typlen, &mut typbyval))?;
    }
    Ok((typlen, typbyval))
}
pub(crate) fn att_opfamily_try(typid: u32) -> Result<u32, sift_host::SiftError> {
    let c = pg::default_btree_opclass(u64::from(typid))?;
    Ok(c as u32)
}
pub(crate) fn f1_owns_rel_try(relid: u32, is_table: bool) -> Result<bool, SiftError> {
    Ok(pg::run(|err| unsafe { pg::raw::get_rel_relkind(u64::from(relid), is_table, err) })? != 0)
}
pub(crate) fn f1_rel_open_try(relid: u32, is_table: bool) -> Result<SiftF1RelC, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::store::eng::sift_f1_rel_open(relid, is_table)) }
}
pub(crate) unsafe fn f1_rel_close_try(r: &SiftF1RelC) -> Result<(), SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::store::eng::sift_f1_rel_close(r)) }
}
pub(crate) fn table_relation_size_try(heap: &HostRel) -> Result<u64, sift_host::SiftError> {
    let c = unsafe { pg::table_relation_size(heap.as_ptr()) }?;
    Ok(c)
}
pub(crate) unsafe fn delta_next_try(s: &mut SiftF1SrcC<'_>) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::delta_next(ptr::from_mut(s).cast()) }?;
    Ok(c != 0)
}
pub(crate) use pg::delta_close as delta_close_try;
pub(crate) unsafe fn src_bridge_unit_try(s: &mut SiftF1SrcC<'_>) -> Result<bool, sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::store::eng_tbl::sift_f1_src_bridge_unit(s)) }
}
pub(crate) unsafe fn src_text_pass_try(s: &mut SiftF1SrcC<'_>) -> Result<bool, sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_jsonb::sift_f1_src_text_pass(s)) }
}
pub(crate) unsafe fn src_read_types_try(s: &mut SiftF1SrcC<'_>, i: c_int) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_docs::sift_f1_src_read_types(s, i)) }
}
pub(crate) unsafe fn src_read_presence_try(s: &mut SiftF1SrcC<'_>, i: c_int) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_jsonb::sift_f1_src_read_presence(s, i)) }
}
pub(crate) unsafe fn src_put_num_match_try(
    s: &mut SiftF1SrcC<'_>,
    i: c_int,
    r: u32,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_docs::sift_f1_src_put_num_match(s, i, r, n))? }
}
pub(crate) unsafe fn src_put_f8_int_try(s: &mut SiftF1SrcC<'_>, i: c_int, n: c_int, f: f64) -> Result<(), SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_docs::sift_f1_src_put_f8_int(s, i, n, f))? }
}
pub(crate) fn numeric_datum_try(scale: c_int, val: i64, is_nan: bool) -> Result<usize, sift_host::SiftError> {
    let c = pg::col_nan_numeric(is_nan, i64::from(scale), val)?;
    Ok(c as usize)
}
#[inline]
pub(crate) fn f8_datum(f: f64) -> usize {
    f.to_bits() as usize
}
#[inline]
pub(crate) unsafe fn agg_in_vec_fill(s: &mut SiftF1SrcC<'_>, i: c_int, n: u16) {
    unsafe { pg::agg_in_vec(ptr::from_mut(s).cast(), i64::from(i), u64::from(n)) };
}
pub(crate) unsafe fn src_fetch_row_try(
    s: &mut SiftF1SrcC<'_>,
    tag: u64,
    attnos: &[i16],
    values: &mut [usize],
    isnull: &mut [bool],
) -> Result<bool, SiftError> {
    let (values, isnull) = (values.as_mut_ptr(), isnull.as_mut_ptr());
    Ok(pg::run(|err| unsafe {
        let (s, n) = (ptr::from_mut(s).cast(), attnos.len() as i64);
        pg::raw::f1_src_fetch_row(s, tag, n, values.cast(), attnos.as_ptr().cast(), isnull.cast(), err)
    })? != 0)
}
pub(crate) use pg::source_close as f1_close_pg_try;
pub(crate) unsafe fn src_open_mid_try(
    s: &mut SiftF1SrcC<'_>,
    quals: Option<&sift_pg_agg_exec::abi::agg::CSiftAggVexpr>,
) -> Result<(), sift_host::SiftError> {
    let quals = quals.map_or(ptr::null(), ptr::from_ref);
    unsafe { pg::agg_vexpr_dup(ptr::from_mut(s).cast(), quals.cast()) }.map(|_| ())
}
pub(crate) unsafe fn src_open_post_try(s: &mut SiftF1SrcC<'_>, scan: &SiftF1ScanC) -> Result<(), sift_host::SiftError> {
    unsafe { pg::source_bind(ptr::from_mut(s).cast(), ptr::from_ref(scan).cast()) }
}
#[inline]
pub(crate) unsafe fn f1_init_source_base(s: &mut SiftF1SrcC<'_>) {
    unsafe { pg::base(ptr::from_mut(s).cast()) };
}
#[inline]
pub(crate) fn store_ops_register() {
    pg::store_ops_register();
}

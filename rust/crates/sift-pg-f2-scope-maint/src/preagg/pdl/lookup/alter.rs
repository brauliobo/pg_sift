//! Split submodule of `pdl_pg::lookup_core`.

use crate::preagg::pdl::lookup::*;

fn each_foreign_lookup_index(
    obj_oid: u32,
    subid: i32,
    skip_heap: u32,
    mut f: impl FnMut(u32) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let preagg_am = sift_pdl_preagg_am();
    depend_scan_each(obj_oid, |edge| {
        if edge.deptype != PDL_DEPENDENCY_NORMAL || edge.subid != subid || edge.rel_subid != 0 {
            return Ok(());
        }
        let isc = sift_pdl_pg_col_is_index_oid(u64::from(edge.rel))?;
        let am_a = sift_pdl_pg_relid_relam(u64::from(edge.rel))?;
        let hr = sift_pdl_pg_index_get_relation(u64::from(edge.rel), 1)?;
        if (isc == 0 && am_a as u32 != preagg_am) || hr as u32 == skip_heap {
            return Ok(());
        }
        f(edge.rel)
    })
}

pub extern "C" fn sift_list_lookup_journal_alter(index: &sift_abi::HostRel, before: u64) {
    unsafe {
        pg_call(|| {
            f2c_phase_visit(165);
            let ok_a = sift_pdl_pg_am_col_amoptions(before)?;
            let old_key = cstr_to_str(ok_a.cast());
            let rk = sift_pdl_pg_col_options_row_key(index.as_ptr().cast())?;
            if old_key == cstr_to_str(rk) {
                return Ok(());
            }
            let my_heap = rel_indrelid(index.as_ptr().cast());
            each_foreign_lookup_index(rel_oid(index.as_ptr().cast()), 0, my_heap, |dep_rel| {
                let (ok, user) = list_lookup_open_index_rs(dep_rel, false)?;
                if !ok {
                    let rn = sift_pdl_pg_get_rel_name(u64::from(dep_rel))?;
                    ereport_err(
                        PDL_ERR_LOCK_NOT_AVAIL,
                        &format!("could not lock dependent index \"{}\"", cstr_to_str(rn)),
                        None,
                        None,
                    )?;
                }
                if user.is_null() {
                    return Ok(());
                }
                if !list_lookup_option_ptr(sift_pg_base::pg::held(user.cast::<sift_abi::HostRel>())).is_null() {
                    let uname = rel_name(user.cast());
                    let iname = rel_name(index.as_ptr().cast());
                    sift_pdl_pg_index_close(user.cast(), PDL_ACCESS_SHARE_LOCK)?;
                    ereport_err(
                        PDL_ERR_DEP_OBJECTS,
                        &format!("cannot change track_changes on list_lookup journal \"{iname}\""),
                        Some(&format!("Index \"{uname}\" depends on this journal.")),
                        None,
                    )?;
                }
                sift_pdl_pg_index_close(user.cast(), PDL_ACCESS_SHARE_LOCK)
            })
        });
    }
}

pub extern "C" fn sift_list_lookup_check_type(heap: u32, col: sift_pg_base::pg::borrow::PgRef<'_, c_char>) {
    unsafe {
        pg_call(|| {
            f2c_phase_visit(166);
            let col = col.as_ptr().cast_const();
            let an = sift_pdl_pg_get_attnum(col.cast(), u64::from(heap))?;
            let att = an as i16;
            if att <= 0 {
                return Ok(());
            }
            each_foreign_lookup_index(heap, i32::from(att), heap, |dep_rel| {
                let rn = sift_pdl_pg_get_rel_name(u64::from(dep_rel))?;
                ereport_err(
                    PDL_ERR_DEP_OBJECTS,
                    "cannot alter type of a column used by list_lookup",
                    Some(&format!("Index {} depends on column \"{}\".", cstr_to_str(rn), cstr_to_str(col))),
                    None,
                )
            })
        });
    }
}

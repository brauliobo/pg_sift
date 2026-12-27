//! Split submodule of `pdl_pg::lookup_core`.

use crate::preagg::pdl::lookup::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_journal_alter(
    index: *mut sift_abi::HostRel,
    before: u64,
) {
    pg_call(|| {
        f2c_phase_visit(165);
        let ok_a = sift_pdl_pg_am_col_amoptions(before)?;
        let old_key = unsafe { cstr_to_str(ok_a.cast()) };
        let rk = sift_pdl_pg_col_options_row_key(index.cast())?;
        if old_key == unsafe { cstr_to_str(rk) } {
            return Ok(());
        }
        let preagg_am = sift_pdl_preagg_am();
        let my_heap = rel_indrelid(index.cast());
        depend_scan_each(rel_oid(index.cast()), |edge| {
            if edge.deptype != PDL_DEPENDENCY_NORMAL || edge.subid != 0 || edge.rel_subid != 0 {
                return Ok(());
            }
            let isc = sift_pdl_pg_col_is_index_oid(u64::from(edge.rel))?;
            let am_a = sift_pdl_pg_relid_relam(u64::from(edge.rel))?;
            let hr = sift_pdl_pg_index_get_relation(u64::from(edge.rel), 1)?;
            if (isc == 0 && am_a as u32 != preagg_am) || hr as u32 == my_heap {
                return Ok(());
            }
            let (ok, user) = list_lookup_open_index_rs(edge.rel, false)?;
            if !ok {
                let rn = sift_pdl_pg_get_rel_name(u64::from(edge.rel))?;
                ereport_err(
                    PDL_ERR_LOCK_NOT_AVAIL,
                    &format!("could not lock dependent index \"{}\"", unsafe {
                        cstr_to_str(rn)
                    }),
                    None,
                    None,
                )?;
            }
            if user.is_null() {
                return Ok(());
            }
            if !list_lookup_option_ptr(user).is_null() {
                let uname = rel_name(user);
                let iname = rel_name(index.cast());
                sift_pdl_pg_index_close(user, PDL_ACCESS_SHARE_LOCK)?;
                ereport_err(
                    PDL_ERR_DEP_OBJECTS,
                    &format!("cannot change track_changes on list_lookup journal \"{iname}\""),
                    Some(&format!("Index \"{uname}\" depends on this journal.")),
                    None,
                )?;
            }
            sift_pdl_pg_index_close(user, PDL_ACCESS_SHARE_LOCK)
        })
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_check_type(heap: u32, col: *const c_char) {
    pg_call(|| {
        f2c_phase_visit(166);
        let an = sift_pdl_pg_get_attnum(col.cast_mut().cast(), u64::from(heap))?;
        let att = an as i16;
        if att <= 0 {
            return Ok(());
        }
        let preagg_am = sift_pdl_preagg_am();
        depend_scan_each(heap, |edge| {
            if edge.subid != i32::from(att)
                || edge.deptype != PDL_DEPENDENCY_NORMAL
                || edge.rel_subid != 0
            {
                return Ok(());
            }
            let isc = sift_pdl_pg_col_is_index_oid(u64::from(edge.rel))?;
            let am_a = sift_pdl_pg_relid_relam(u64::from(edge.rel))?;
            let hr = sift_pdl_pg_index_get_relation(u64::from(edge.rel), 1)?;
            if (isc != 0 || am_a as u32 == preagg_am) && hr as u32 != heap {
                let rn = sift_pdl_pg_get_rel_name(u64::from(edge.rel))?;
                ereport_err(
                    PDL_ERR_DEP_OBJECTS,
                    "cannot alter type of a column used by list_lookup",
                    Some(&format!(
                        "Index {} depends on column \"{}\".",
                        unsafe { cstr_to_str(rn) },
                        unsafe { cstr_to_str(col) }
                    )),
                    None,
                )?;
            }
            Ok(())
        })
    });
}

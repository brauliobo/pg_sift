//! Split submodule of `pdl_pg::lookup_core`.

use super::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_journal_alter(index: *mut c_void, before: u64) {
    pg_call(|| {
        f2c_phase_visit(165);
        let ok_a = call_b(2, &[], &[before], &[1, 6])?;
        let old_key = unsafe { cstr_to_str(ok_a.p[0].cast()) };
        let rk = call_b(2, &[index], &[], &[0, 20])?;
        if old_key == unsafe { cstr_to_str(rk.u[0] as *const c_char) } {
            return Ok(());
        }
        let preagg_am = qa(1, ptr::null(), ptr::null(), 1) as u32;
        let my_heap = rel_indrelid(index);
        depend_scan_each(rel_oid(index), |edge| {
            if edge.deptype != PDL_DEPENDENCY_NORMAL || edge.subid != 0 || edge.rel_subid != 0 {
                return Ok(());
            }
            let isc = call_b(2, &[], &[u64::from(edge.rel)], &[0, 18])?;
            let am_a = call_a(4, &[], &[u64::from(edge.rel)], &[2])?;
            let hr = call_a(4, &[], &[u64::from(edge.rel), 1], &[1])?;
            if (isc.u[0] == 0 && am_a.u[0] as u32 != preagg_am) || hr.u[0] as u32 == my_heap {
                return Ok(());
            }
            let (ok, user) = list_lookup_open_index_rs(edge.rel, false)?;
            if !ok {
                let rn = call_a(4, &[], &[u64::from(edge.rel)], &[7])?;
                ereport_err(
                    PDL_ERR_LOCK_NOT_AVAIL,
                    &format!("could not lock dependent index \"{}\"", unsafe {
                        cstr_to_str(rn.u[0] as *const c_char)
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
                let iname = rel_name(index);
                rel_close_op(3, user, PDL_ACCESS_SHARE_LOCK)?;
                ereport_err(
                    PDL_ERR_DEP_OBJECTS,
                    &format!("cannot change track_changes on list_lookup journal \"{iname}\""),
                    Some(&format!("Index \"{uname}\" depends on this journal.")),
                    None,
                )?;
            }
            rel_close_op(3, user, PDL_ACCESS_SHARE_LOCK)
        })
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_check_type(heap: u32, col: *const c_char) {
    pg_call(|| {
        f2c_phase_visit(166);
        let an = call_b(1, &[col.cast_mut().cast()], &[u64::from(heap)], &[5, 8])?;
        let att = an.u[0] as i16;
        if att <= 0 {
            return Ok(());
        }
        let preagg_am = qa(1, ptr::null(), ptr::null(), 1) as u32;
        depend_scan_each(heap, |edge| {
            if edge.subid != i32::from(att)
                || edge.deptype != PDL_DEPENDENCY_NORMAL
                || edge.rel_subid != 0
            {
                return Ok(());
            }
            let isc = call_b(2, &[], &[u64::from(edge.rel)], &[0, 18])?;
            let am_a = call_a(4, &[], &[u64::from(edge.rel)], &[2])?;
            let hr = call_a(4, &[], &[u64::from(edge.rel), 1], &[1])?;
            if (isc.u[0] != 0 || am_a.u[0] as u32 == preagg_am) && hr.u[0] as u32 != heap {
                let rn = call_a(4, &[], &[u64::from(edge.rel)], &[7])?;
                ereport_err(
                    PDL_ERR_DEP_OBJECTS,
                    "cannot alter type of a column used by list_lookup",
                    Some(&format!(
                        "Index {} depends on column \"{}\".",
                        unsafe { cstr_to_str(rn.u[0] as *const c_char) },
                        unsafe { cstr_to_str(col) }
                    )),
                    None,
                )?;
            }
            Ok(())
        })
    });
}

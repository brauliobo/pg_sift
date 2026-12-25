//! Direct Rust dispatch for Format 1 storage/column/reader/segment `sift_rs_*`
//! functions already living inside `sift-ffi`, eliminating ~190 lines of C bounce
//! wrappers in `src/host_pg/table_f1_pg_ext.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::f1_tbl_dml_ffi::f1_c_prims::{OP_F1_STOR_A, OP_F1_STOR_B, ptr_at, rd_at, wr_at};
use crate::f1_tbl_dml_ffi::f1_core_ops::wbuf_page_rs;
use crate::f1_tbl_dml_ffi::f1_leaf::CSiftTblSeg;
use crate::flip2_f1::batch::sift_cbatch_reset;
use crate::flip2_f1::batch_copy::sift_cbatch_row;
use crate::guard::host_try;
use crate::r3_core_ffi::errctx_extlock::{sift_rs_r3_check_step, sift_rs_r3_extension_lock};
use crate::r3_core_ffi::meta_peek::sift_rs_r3_meta_resolve_major;
use crate::r3_f1_bm_ffi::keycols::sift_rs_col_key_attr;
use crate::r3_f1_bm_ffi::root::cluster::sift_rs_col_zone_point;
use crate::r3_f1_bm_ffi::seg::maint_ffi::{sift_rs_cseg_bulkdelete, sift_rs_cseg_decode_unit};
use crate::r3_f1_bm_ffi::seg::maint_verify::sift_rs_cseg_verify;
use crate::r3_f1_bm_ffi::seg::pagg::{sift_rs_cseg_cube, sift_rs_cseg_preagg_bytes};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{
    sift_rs_cseg_close, sift_rs_cseg_live, sift_rs_cseg_live_rows, sift_rs_cseg_open,
    sift_rs_cseg_page_rows, sift_rs_cseg_unit_keys,
};
use crate::r3_f1_bm_ffi::seg::vers_live::{
    sift_rs_cseg_ver_range, sift_rs_cseg_ver_sum, sift_rs_cseg_ver_unit,
};
use crate::r3_f1_bm_ffi::seg::zone_prune::{sift_rs_cseg_kinds_exact, sift_rs_cseg_leaf_stats};
use crate::r3_f1_bm_ffi::seg_write::begin::sift_rs_colw_begin;
use crate::r3_f1_bm_ffi::seg_write::finish::sift_rs_colw_finish;
use crate::r3_f1_bm_ffi::seg_write::{sift_rs_colw_add, sift_rs_colw_set_preagg};
use crate::r3_f1_bm_ffi::track::track::sift_rs_col_track_rechain;
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ws_ffi::reader_meta::{sift_rs_src_def_leaf, sift_src_leaf_stats};
use crate::r3_f1_ws_ffi::reader_unit::{
    sift_rs_f1_seg_hist, sift_rs_f1_unit_agg, sift_rs_f1_unit_head, sift_rs_f1_unit_hist,
    sift_rs_f1_unit_presence, sift_rs_f1_unit_rollup, sift_rs_f1_unit_rows,
};
use crate::r3_f1_ws_ffi::scan::read::ops::{
    sift_rs_col_lane_n, sift_rs_col_leaf_windowed, sift_rs_col_read, sift_rs_col_read_rows,
    sift_rs_col_row_tids, sift_rs_col_tids, sift_rs_col_unit_dict_match,
    sift_rs_col_unit_filter_inline_text, sift_rs_col_unit_index, sift_rs_col_unit_index_find,
};
use crate::r3_f1_ws_ffi::scan::source::ops::{
    sift_col_drop_batches, sift_rs_col_add_batches, sift_rs_col_begin_zones, sift_rs_col_close,
    sift_rs_col_next, sift_rs_col_open_table, sift_rs_col_sel_all,
};
use crate::r3_f1_ws_ffi::src_sel::{
    sift_rs_srcsel_fill, sift_rs_srcsel_filter_types, sift_rs_srcsel_leaf_buf, sift_rs_srcsel_live,
    sift_rs_srcsel_ords, sift_rs_srcsel_read, sift_rs_srcsel_read_lane, sift_rs_srcsel_unit,
    sift_rs_srcsel_vet, sift_rs_srcsel_vet_needed, sift_srcsel_init,
};
use crate::r3_tbl2_ffi::col_am_lock::sift_rs_col_prepare_connect;
use crate::r3_tbl2_ffi::pg_alloc_in;
use crate::r3_tbl2_ffi::tbl_leaf::{OP_DERIVED, OP_SYSCAT, SiftTblLeafArgs};

unsafe extern "C" {
    static CurrentMemoryContext: *mut c_void;
}

pub(crate) fn direct_stor_op(op: u32, a: &mut SiftTblLeafArgs) -> Option<Result<(), SiftError>> {
    unsafe {
        match op {
            OP_SYSCAT if a.i[0] == 19 => {
                let mut m: u16 = 0;
                let r = host_try(|eb| sift_rs_r3_meta_resolve_major(a.p[0], &mut m, eb));
                a.u[0] = u64::from(m);
                Some(r)
            }
            OP_DERIVED if a.i[0] == 12 => {
                a.u[0] = 0;
                Some(host_try(|eb| sift_rs_col_prepare_connect(a.p[0], eb)))
            }
            OP_F1_STOR_A => match a.i[0] {
                0 => {
                    let n = a.i[1].max(0) as usize;
                    let sz = 736 + n * core::mem::size_of::<CSiftSegEntry>();
                    Some(pg_alloc_in(ptr::null_mut(), sz, true).map(|p| {
                        a.u[0] = p as usize as u64;
                    }))
                }
                19 => {
                    let seg = a.p[1].cast::<CSiftTblSeg>();
                    (*seg).npages = 0;
                    Some(wbuf_page_rs(a.p[0], seg, 0).map(|_| {
                        a.u[0] = 0;
                    }))
                }
                29 => {
                    let mut ok = false;
                    let step_fn: unsafe extern "C" fn(*mut c_void) = *(&raw const a.p[1]).cast();
                    let r = host_try(|eb| {
                        sift_rs_r3_check_step(a.p[0].cast(), a.u[0], step_fn, a.p[2], &mut ok, eb)
                    });
                    a.u[0] = u64::from(ok);
                    Some(r)
                }
                31 => {
                    a.u[0] = 0;
                    Some(host_try(|eb| sift_rs_r3_extension_lock(a.p[0], eb)))
                }
                _ => None,
            },
            OP_F1_STOR_B => direct_stor_b(a),
            _ => None,
        }
    }
}

unsafe fn direct_stor_b(a: &mut SiftTblLeafArgs) -> Option<Result<(), SiftError>> {
    match a.i[0] {
        3..=6 | 10..=44 | 46 | 47 | 51..=54 | 56 | 57 | 59..=67 | 69..=75 => {}
        _ => return None,
    }
    Some(unsafe {
        (|| -> Result<(), SiftError> {
            match a.i[0] {
                3 => {
                    let mut out = ptr::null_mut();
                    host_try(|eb| {
                        sift_rs_colw_begin(
                            a.p[0],
                            a.u[0],
                            a.p[1].cast(),
                            a.p[2].cast(),
                            a.i[1] as c_int,
                            a.p[3].cast(),
                            a.u[1] as usize,
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = out as usize as u64;
                    Ok(())
                }
                4 => host_try(|eb| sift_rs_colw_add(a.p[0].cast(), a.p[1].cast(), eb)),
                5 => host_try(|eb| sift_rs_colw_finish(a.p[0].cast(), a.p[1].cast(), eb)),
                6 => host_try(|eb| sift_rs_colw_set_preagg(a.p[0].cast(), a.p[1].cast(), eb)),
                10 => {
                    let cx = if a.p[2].is_null() {
                        CurrentMemoryContext
                    } else {
                        a.p[2]
                    };
                    let mut out = ptr::null_mut();
                    host_try(|eb| {
                        sift_rs_cseg_open(a.p[0], a.p[1].cast(), cx.cast(), &mut out, eb)
                    })?;
                    a.u[0] = out as usize as u64;
                    Ok(())
                }
                11 => host_try(|eb| sift_rs_cseg_close(a.p[0].cast(), eb)),
                12 => host_try(|eb| {
                    sift_rs_cseg_ver_sum(a.p[0].cast(), a.u[0] as u32, a.p[1].cast(), eb)
                }),
                13 => host_try(|eb| {
                    sift_rs_cseg_ver_unit(
                        a.p[0].cast(),
                        a.u[0] as u32,
                        a.p[1].cast(),
                        a.p[2].cast(),
                        eb,
                    )
                }),
                14 => {
                    let mut out = 0u64;
                    host_try(|eb| sift_rs_cseg_verify(a.p[0].cast(), &mut out, eb))?;
                    a.u[0] = out;
                    Ok(())
                }
                15 => {
                    let mut out = ptr::null_mut();
                    host_try(|eb| {
                        sift_rs_col_open_table(
                            a.p[0],
                            a.p[1].cast(),
                            a.p[2],
                            a.p[3].cast(),
                            a.p[4].cast(),
                            a.u[0] as u32,
                            a.p[5].cast(),
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = out as usize as u64;
                    Ok(())
                }
                16 => host_try(|eb| sift_rs_col_close(a.p[0], eb)),
                17 => host_try(|eb| {
                    sift_rs_col_begin_zones(
                        a.p[0],
                        a.p[1].cast(),
                        a.i[1] as c_int,
                        ptr::null(),
                        0,
                        a.u[0] as u32,
                        a.u[1] as u32,
                        eb,
                    )
                }),
                18 => {
                    let mut ok = false;
                    host_try(|eb| sift_rs_col_next(a.p[0], a.p[1].cast(), &mut ok, eb))?;
                    a.u[0] = u64::from(ok);
                    Ok(())
                }
                19 => host_try(|eb| sift_rs_col_sel_all(a.p[0].cast(), a.p[1].cast(), eb)),
                20 => {
                    host_try(|eb| sift_rs_col_tids(a.p[0].cast(), a.p[1].cast(), a.p[2].cast(), eb))
                }
                21 => {
                    let mut out = ptr::null_mut();
                    host_try(|eb| sift_rs_col_unit_index(a.p[0].cast(), &mut out, eb))?;
                    a.u[0] = out as usize as u64;
                    Ok(())
                }
                22 => {
                    let mut out = u32::MAX;
                    host_try(|eb| {
                        sift_rs_col_unit_index_find(
                            a.p[0].cast(),
                            a.u[0] as u32,
                            a.u[1],
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                23 => {
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_col_leaf_windowed(a.p[0].cast(), a.i[1] as c_int, &mut out, eb)
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                24 => host_try(|eb| {
                    sift_rs_col_read(
                        a.p[0].cast(),
                        a.i[1] as c_int,
                        a.p[1].cast(),
                        a.p[2].cast(),
                        eb,
                    )
                }),
                25 => host_try(|eb| {
                    sift_rs_col_read_rows(
                        a.p[0].cast(),
                        a.i[1] as c_int,
                        a.u[0] as u32,
                        a.u[1] as u32,
                        a.p[1].cast(),
                        a.p[2].cast(),
                        eb,
                    )
                }),
                26 => {
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_col_unit_dict_match(
                            a.p[0].cast(),
                            a.i[1] as c_int,
                            a.u[0] as c_int,
                            a.p[1].cast(),
                            a.p[2].cast(),
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                27 => {
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_col_unit_filter_inline_text(
                            a.p[0].cast(),
                            a.i[1] as c_int,
                            a.u[0] as c_int,
                            a.p[1].cast(),
                            a.u[1] != 0,
                            a.p[2].cast(),
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                28 => host_try(|eb| {
                    sift_rs_col_begin_zones(
                        a.p[0],
                        a.p[1].cast(),
                        a.i[1] as c_int,
                        a.p[2].cast(),
                        a.i[2] as c_int,
                        a.u[0] as u32,
                        a.u[1] as u32,
                        eb,
                    )
                }),
                29 => host_try(|eb| {
                    sift_rs_col_add_batches(a.p[0], a.p[1].cast(), a.i[1] as c_int, eb)
                }),
                30 => host_try(|eb| {
                    sift_rs_col_row_tids(
                        a.p[0].cast(),
                        a.p[1].cast(),
                        a.i[1] as u32,
                        a.p[2].cast(),
                        eb,
                    )
                }),
                31 => host_try(|eb| {
                    sift_rs_srcsel_leaf_buf(a.p[0].cast(), a.p[1].cast(), a.u[0] as usize, eb)
                }),
                32 => host_try(|eb| {
                    sift_rs_srcsel_live(a.p[0].cast(), a.p[1].cast(), a.p[2].cast(), eb)
                }),
                33 => host_try(|eb| {
                    sift_rs_srcsel_vet(a.p[0].cast(), a.p[1], a.p[2].cast(), a.p[3].cast(), eb)
                }),
                34 => {
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_srcsel_filter_types(
                            a.p[0].cast(),
                            a.p[1],
                            a.p[2].cast(),
                            a.i[1] as c_int,
                            a.u[0] as u32,
                            a.u[1] != 0,
                            a.u[2] as u32,
                            a.p[3].cast(),
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                35 => host_try(|eb| {
                    sift_rs_srcsel_read(
                        a.p[0].cast(),
                        a.p[1].cast(),
                        a.i[1] as c_int,
                        a.p[2].cast(),
                        eb,
                    )
                }),
                36 => {
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_f1_unit_head(
                            a.p[0].cast(),
                            a.i[1] as c_int,
                            a.u[0] != 0,
                            a.u[1] as u32,
                            a.p[1].cast(),
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                37 => {
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_f1_unit_agg(
                            a.p[0].cast(),
                            a.i[1] as c_int,
                            a.p[1].cast(),
                            a.p[2].cast(),
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                38 => {
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_f1_unit_hist(
                            a.p[0].cast(),
                            a.i[1] as c_int,
                            a.p[1].cast(),
                            a.p[2].cast(),
                            a.p[3].cast(),
                            a.p[4].cast(),
                            a.p[5].cast(),
                            a.p[6].cast(),
                            a.p[7].cast(),
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                39 => {
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_f1_unit_rollup(
                            a.p[0].cast(),
                            a.i[1] as c_int,
                            a.p[1].cast(),
                            a.p[2].cast(),
                            a.p[3].cast(),
                            a.p[4].cast(),
                            a.p[5].cast(),
                            a.p[6].cast(),
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                40 => {
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_f1_unit_presence(
                            a.p[0].cast(),
                            a.i[1] as c_int,
                            a.p[1].cast(),
                            a.p[2].cast(),
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                41 => {
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_f1_seg_hist(
                            a.p[0].cast(),
                            a.i[1] as c_int,
                            a.p[1].cast(),
                            a.p[2].cast(),
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                42 => {
                    let mut out = 0u64;
                    host_try(|eb| sift_rs_cseg_live_rows(a.p[0].cast(), &mut out, eb))?;
                    a.u[0] = out;
                    Ok(())
                }
                43 => {
                    let mut out = 0i64;
                    host_try(|eb| {
                        sift_rs_cseg_bulkdelete(a.p[0].cast(), a.p[1], a.p[2], a.p[3], &mut out, eb)
                    })?;
                    a.u[0] = out as u64;
                    Ok(())
                }
                44 => {
                    let (mut lo, mut hi) = (0u32, 0u32);
                    host_try(|eb| sift_rs_cseg_ver_range(a.p[0].cast(), &mut lo, &mut hi, eb))?;
                    a.u[0] = u64::from(lo);
                    a.u[1] = u64::from(hi);
                    Ok(())
                }
                46 => host_try(|eb| {
                    sift_rs_cseg_live(a.p[0].cast(), a.u[0] as u32, a.p[1].cast(), eb)
                }),
                47 => host_try(|eb| {
                    sift_rs_cseg_unit_keys(a.p[0].cast(), a.u[0] as u32, a.p[1].cast(), eb)
                }),
                51 => host_try(|eb| sift_rs_col_track_rechain(a.u[0] as u32, eb)),
                52 => {
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_col_key_attr(
                            a.p[0],
                            a.i[1] as i16,
                            a.p[1].cast(),
                            a.p[2].cast(),
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                53 => {
                    let mut len = 0u32;
                    let mut out = ptr::null();
                    host_try(|eb| {
                        sift_rs_cseg_cube(a.p[0].cast(), a.u[0] as u32, &mut len, &mut out, eb)
                    })?;
                    a.p[0] = out.cast_mut().cast();
                    a.u[0] = u64::from(len);
                    Ok(())
                }
                54 => {
                    let mut out = 0u64;
                    host_try(|eb| sift_rs_cseg_preagg_bytes(a.p[0].cast(), &mut out, eb))?;
                    a.u[0] = out;
                    Ok(())
                }
                56 => {
                    let vp = a.p[1];
                    let first_p = ptr_at(vp, 16).cast::<u32>();
                    let om_p = ptr_at(vp, 24).cast::<u64>();
                    let mut out = false;
                    host_try(|eb| {
                        sift_rs_cseg_page_rows(
                            a.p[0].cast(),
                            a.u[0] as u32,
                            a.u[1] as u32,
                            first_p,
                            om_p,
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                57 => {
                    let mut out = false;
                    host_try(|eb| sift_rs_cseg_kinds_exact(a.p[0].cast(), &mut out, eb))?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                61 => host_try(|eb| {
                    sift_rs_cseg_decode_unit(
                        a.p[0].cast(),
                        a.u[0] as u32,
                        a.p[1].cast(),
                        ptr::null(),
                        ptr::null(),
                        ptr::null_mut(),
                        eb,
                    )
                }),
                62 => host_try(|eb| {
                    sift_rs_cseg_leaf_stats(a.p[0].cast(), a.i[1] as c_int, a.p[1].cast(), eb)
                }),
                63 => {
                    let (mut pt, mut ok) = (0.0f64, false);
                    host_try(|eb| {
                        sift_rs_col_zone_point(
                            a.p[0].cast(),
                            a.i[1] as c_int,
                            a.i[2] as c_int,
                            a.u[0] as i64,
                            &mut pt,
                            &mut ok,
                            eb,
                        )
                    })?;
                    a.u[0] = u64::from(ok);
                    a.u[1] = pt.to_bits();
                    Ok(())
                }
                64 => host_try(|eb| {
                    sift_rs_src_def_leaf(a.p[0].cast(), a.i[1] as c_int, a.p[1], a.p[2].cast(), eb)
                }),
                65 => {
                    sift_src_leaf_stats(
                        a.p[0].cast(),
                        a.i[1] as c_int,
                        a.p[1],
                        a.p[2].cast(),
                        a.p[3].cast(),
                        a.p[4].cast(),
                    );
                    a.u[0] = 0;
                    Ok(())
                }
                66 => {
                    sift_srcsel_init(a.p[0].cast(), a.p[1].cast(), a.u[0] as u32);
                    a.u[0] = 0;
                    Ok(())
                }
                69 => {
                    let (mut nrow, mut ok) = (0u32, false);
                    host_try(|eb| {
                        sift_rs_srcsel_unit(a.p[0].cast(), a.p[1].cast(), &mut nrow, &mut ok, eb)
                    })?;
                    a.u[0] = u64::from(ok);
                    a.u[1] = u64::from(nrow);
                    Ok(())
                }
                70 => host_try(|eb| {
                    sift_rs_srcsel_read_lane(
                        a.p[0].cast(),
                        a.p[1].cast(),
                        a.i[1] as c_int,
                        a.p[2].cast(),
                        a.p[3].cast(),
                        a.p[4].cast(),
                        a.p[5].cast(),
                        eb,
                    )
                }),
                71 => host_try(|eb| {
                    sift_rs_srcsel_fill(
                        a.p[0].cast(),
                        a.p[1].cast(),
                        a.p[2].cast(),
                        a.p[3].cast(),
                        a.p[4].cast(),
                        a.p[5].cast(),
                        eb,
                    )
                }),
                72 => {
                    let mut out = ptr::null_mut();
                    host_try(|eb| {
                        sift_rs_srcsel_ords(
                            a.p[0].cast(),
                            a.p[1].cast(),
                            a.i[1] as c_int,
                            &mut out,
                            eb,
                        )
                    })?;
                    a.u[0] = out as usize as u64;
                    Ok(())
                }
                73 => {
                    let mut out = 0u32;
                    host_try(|eb| {
                        sift_rs_col_lane_n(a.p[0].cast(), a.i[1] as c_int, &mut out, eb)
                    })?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                74 => {
                    let mut out = false;
                    host_try(|eb| sift_rs_srcsel_vet_needed(a.p[0].cast(), &mut out, eb))?;
                    a.u[0] = u64::from(out);
                    Ok(())
                }
                59 => {
                    sift_cbatch_reset(a.p[0].cast(), a.u[0] as u32);
                    a.u[0] = 0;
                    Ok(())
                }
                60 => {
                    sift_cbatch_row(a.p[0].cast(), a.u[0] as u32, a.p[1].cast());
                    a.u[0] = 0;
                    Ok(())
                }
                67 => {
                    sift_col_drop_batches(a.p[0].cast(), a.u[0] as u32, a.u[1] as u32);
                    a.u[0] = 0;
                    Ok(())
                }
                75 => {
                    let mut out = -1i32;
                    host_try(|eb| sift_rs_f1_unit_rows(a.p[0].cast(), &mut out, eb))?;
                    a.u[0] = i64::from(out) as u64;
                    Ok(())
                }
                _ => {
                    let _ = (rd_at::<u8>, wr_at::<u8>);
                    Ok(())
                }
            }
        })()
    })
}

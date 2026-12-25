//! Direct Rust replacement for DDL schema-evolution sections of
//! `src/host_pg/table_f2_ddl_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::ffi::CSiftColDef;
use sift_abi::pg::{DATEOID, FLOAT4OID, JSONBOID, USECS_PER_DAY, UUIDOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2_fsm_manifest_ffi::mf_rt_read::collect_range_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner;
use crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_col_meta_read_try;
use crate::f2_storage::store::store_open_impl;
use crate::f2_storage::store::types::CSiftCell;
use crate::f2c_preagg_derived_ffi::preagg_decl::{sift_preagg_decl_any, sift_preagg_decl_parse};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2Store, CSiftPartTailView};
use crate::ffi_guard;
use crate::flip4_table_f2::tbl_wal::check_publication_res;
use crate::flip4_table_f2::vac_helpers::fold_col_deltas_res;
use crate::flip7_core_root::col_names_text::sift_names_option_names_column;
use crate::guard::host_try;
use crate::r3_core_ffi::sift_r3_host_rel_name;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section;
use crate::r3_f2_gp_ffi::l0_ffi::l0_api::sift_l0_slab_flush;
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::sift_r3_stage_flush;
use crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_part_spec_stamp;
use crate::r3_f2_pc_ffi::tier_policy_ffi::{CSiftTtlPolicy, sift_ttl_policy_of};
use crate::r3_tbl2_ffi::pg_leaf::aux::{def_natts, upg_peek_try};
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, CSiftTblF2ExtraPrefix, c_op, sift_f2_pg_def_pth_op_try, sift_f2_pg_rel_info,
    tbl_extra,
};
use crate::r3_tbl2_ffi::table_am_router::sift_tbl_forget_catalogs;
use crate::r3_tbl2_ffi::table_utility::sift_tbl_rewrite_source;
use crate::r3_tbl2_ffi::tbl_ddl::{
    sift_rs_tbl_f2_adopt_layout, sift_rs_tbl_f2_flush_all_slabs, sift_rs_tbl_f2_schema_identities,
};
use crate::r3_tbl2_ffi::tbl_defaults_paths::{
    sift_rs_tbl_f2_add_path_leaves, sift_rs_tbl_f2_check_ncols, sift_rs_tbl_f2_declared_paths,
    sift_rs_tbl_f2_defaults_attach, sift_rs_tbl_f2_path_identity, sift_rs_tbl_f2_path_leaf_count,
};
use crate::r3_tbl2_ffi::tbl_f2_engines::{
    CColMapEntry, CCurColSpec, sift_rs_f2_ddl_col_map_plan, sift_rs_f2_ddl_is_time,
    sift_rs_f2_ddl_type_compat,
};
use crate::r3_tbl2_ffi::tbl_ops_upgrade::CR3MetaPeek;
use crate::r3_tbl2_ffi::{INVALID_BLOCK_NUMBER, R3_ERR_INVALID_PARAM, cstr_str, raise_pg_err};

const SIFT_FMT_EMPTY: c_int = 0;
const SIFT_FORMAT_MAJOR: u16 = 1;
const SIFT_COMPAT_NATIVE_STRINGS: u64 = 64;
const SIFT_CHINT_NUM64: u8 = 1;
const SIFT_CHINT_F4: u8 = 10;
const SIFT_CHINT_UUID: u8 = 3;
const SIFT_COLID_HEADERLESS: u8 = 1 << 0;
const SIFT_MANIFEST_TIME_COLS: usize = 2;
const SEC_SCHEMA: u16 = 0x0001;

const AT_ADD_COLUMN: u32 = 1;
const AT_DROP_NOT_NULL: u32 = 2;
const AT_DROP_COLUMN: u32 = 3;
const AT_DROP_CONSTRAINT: u32 = 4;
const AT_ALTER_COLUMN_TYPE: u32 = 5;
const AT_SET_TABLESPACE: u32 = 6;
const AT_SET_LOGGED: u32 = 7;
const AT_SET_UNLOGGED: u32 = 8;
const AT_SET_ACCESS_METHOD: u32 = 9;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CSiftPartColIdentity {
    attnum: i16,
    phys_kind: u8,
    phys_hint: u8,
    phys_scale: u8,
    flags: u8,
    path_hash16: u16,
}
const _: () = assert!(size_of::<CSiftPartColIdentity>() == 8);

#[repr(C)]
struct CSiftF2ColMap {
    cur_ncols: u16,
    has_missing: bool,
    _pad: u8,
    phys_ncols: c_int,
    leaf_of_phys: *mut i16,
    phys_col: *mut i16,
    mode: *mut c_int,
    old_scale: *mut u8,
    phys_kind: *mut u8,
    missing_val: *mut usize,
    missing_null: *mut bool,
    missing_cell: *mut CSiftCell,
}

fn alloc_cx(cx: *mut c_void, bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let p = unsafe { sift_host_alloc(cx.cast(), ptr::null_mut(), bytes.max(1), 8, zero, &mut eb) };
    if p.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p)
}

fn strdup_cx(cx: *mut c_void, s: *const c_char) -> Result<*mut c_char, SiftError> {
    if s.is_null() {
        return Ok(ptr::null_mut());
    }
    let bytes = unsafe { core::ffi::CStr::from_ptr(s) }.to_bytes_with_nul();
    let dst = alloc_cx(cx, bytes.len(), false)?;
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast(), bytes.len()) };
    Ok(dst.cast())
}

fn ids_hash(ids: *const CSiftPartColIdentity, n: usize) -> Result<u32, SiftError> {
    let mut io = CSiftF2PgIo {
        cp0: ids.cast(),
        u0: (n * size_of::<CSiftPartColIdentity>()) as u64,
        ..Default::default()
    };
    c_op(31, &mut io)?;
    Ok(io.a)
}

fn leaf_is_path(s: &CSiftF2Store, leaf: usize) -> bool {
    !s.path_def.is_null() && !unsafe { (*s.path_def.add(leaf)).path }.is_null()
}

fn ddl_define_from(rel: *mut c_void, st_p: *mut c_void, prid: u32) -> Result<(), SiftError> {
    let st = unsafe { &mut *st_p.cast::<CSiftF2Store>() };
    let cx = st.cx.cast::<c_void>();
    let natts = unsafe { def_natts(rel) };
    let x_ptr = alloc_cx(cx, size_of::<CSiftTblF2ExtraPrefix>(), true)?;
    st.host_data = x_ptr;
    st.natts = natts;
    st.paths = ptr::null_mut();
    st.has_groups = false;
    let mut decl_paths: *mut c_char = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_rs_tbl_f2_declared_paths(rel, prid, 0, ptr::null(), cx.cast(), &mut decl_paths, eb)
    })?;
    let mut plc = 0;
    host_try(|eb| unsafe { sift_rs_tbl_f2_path_leaf_count(rel, st_p, decl_paths, &mut plc, eb) })?;
    let cap = (natts + plc).max(1) as usize;
    st.att_first = alloc_cx(cx, (natts as usize + 1) * size_of::<c_int>(), false)?.cast();
    st.leaf_attno = alloc_cx(cx, cap * size_of::<i16>(), false)?.cast();
    st.kinds = alloc_cx(cx, cap * size_of::<c_int>(), false)?.cast();
    st.hints = alloc_cx(cx, cap, true)?.cast();
    st.scales = alloc_cx(cx, cap, true)?.cast();
    if !st.paths.is_null() {
        st.parent = alloc_cx(cx, cap * size_of::<i16>(), false)?.cast();
        st.path_def = alloc_cx(cx, cap * size_of::<CSiftColDef>(), true)?.cast();
        st.path_first = alloc_cx(cx, (natts as usize + 1) * size_of::<c_int>(), false)?.cast();
        unsafe {
            ptr::write_bytes(st.parent.cast::<u8>(), 0xFF, cap * size_of::<i16>());
            ptr::write_bytes(
                st.path_first.cast::<u8>(),
                0xFF,
                (natts as usize + 1) * size_of::<c_int>(),
            );
        }
    }
    unsafe { *st.att_first = -1 };
    let mut pk = CR3MetaPeek::default();
    host_try(|eb| unsafe { upg_peek_try(rel, &mut pk, eb) })?;
    st.headerless = if pk.status == SIFT_FMT_EMPTY {
        true
    } else if pk.major != SIFT_FORMAT_MAJOR {
        let mut meta = SiftColMetaPageData::default();
        host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut meta, eb) })?;
        (meta.common.compat_flags & SIFT_COMPAT_NATIVE_STRINGS) != 0
    } else {
        false
    };
    let x = unsafe { &mut *tbl_extra(st_p) };
    let mut n = 0i32;
    for a in 1..=natts {
        unsafe { *st.att_first.add(a as usize) = -1 };
        let mut io = CSiftF2PgIo {
            p0: rel,
            a: a as u32,
            ..Default::default()
        };
        c_op(32, &mut io)?;
        if (io.u0 & 1) == 0 {
            continue;
        }
        let nu = n as usize;
        unsafe {
            *st.att_first.add(a as usize) = n;
            *st.leaf_attno.add(nu) = a as i16;
            *st.kinds.add(nu) = io.b as c_int;
        }
        if (io.u0 & 2) != 0 {
            unsafe {
                *st.scales.add(nu) = io.u1 as u8;
                *st.hints.add(nu) = SIFT_CHINT_NUM64;
            }
        } else if io.c == FLOAT4OID {
            unsafe { *st.hints.add(nu) = SIFT_CHINT_F4 };
        } else if st.headerless && io.c == UUIDOID {
            unsafe { *st.hints.add(nu) = SIFT_CHINT_UUID };
        }
        if io.b == SIFT_CELL_STR && (io.u0 & 8) != 0 {
            x.has_wide = true;
        }
        n += 1;
        if !st.paths.is_null() {
            let mut next_n = n;
            host_try(|eb| unsafe {
                sift_rs_tbl_f2_add_path_leaves(rel, st_p, a, n, &mut next_n, eb)
            })?;
            n = next_n;
        }
        if io.c == JSONBOID {
            st.has_jsonb = true;
        }
    }
    host_try(|eb| unsafe { sift_rs_tbl_f2_check_ncols(rel, n, eb) })?;
    st.ncols = n;
    let mut mk: *mut bool = ptr::null_mut();
    for c in 0..n as usize {
        if leaf_is_path(st, c) {
            let mut mio = CSiftF2PgIo {
                cp0: unsafe { st.path_def.add(c) }.cast(),
                ..Default::default()
            };
            c_op(44, &mut mio)?;
            if mio.b0 {
                if mk.is_null() {
                    mk = alloc_cx(cx, n as usize, true)?.cast();
                }
                unsafe { *mk.add(c) = true };
            }
        }
    }
    st.spec = unsafe { zeroed() };
    st.spec.ncols = n;
    st.spec.kinds = st.kinds;
    st.spec.sort_cols = st.key_cols.as_mut_ptr();
    st.spec.hints = st.hints;
    st.spec.scales = st.scales;
    st.spec.parent = if st.has_groups {
        st.parent
    } else {
        ptr::null_mut()
    };
    st.spec.map_key = mk;
    let mut t = 0usize;
    for a in 1..=natts {
        if t >= SIFT_MANIFEST_TIME_COLS {
            break;
        }
        let mut io = CSiftF2PgIo {
            p0: rel,
            a: a as u32,
            ..Default::default()
        };
        c_op(32, &mut io)?;
        if (io.u0 & 1) != 0 && sift_rs_f2_ddl_is_time(io.c) {
            st.spec.time_cols[t] = unsafe { *st.att_first.add(a as usize) } + 1;
            st.time_unit[t] = if io.c == DATEOID { USECS_PER_DAY } else { 1 };
            t += 1;
        }
    }
    st.spec.time_col = st.spec.time_cols[0];
    if !st.opts.scope.is_null() {
        let sc = unsafe { cstr_str(st.opts.scope) };
        if !sc.is_empty() && sc != "off" {
            c_op(
                42,
                &mut CSiftF2PgIo {
                    p0: rel,
                    p1: st_p,
                    a: 0,
                    ..Default::default()
                },
            )?;
        }
    }
    c_op(
        42,
        &mut CSiftF2PgIo {
            p0: rel,
            p1: st_p,
            a: 1,
            ..Default::default()
        },
    )?;
    st.spec.nsort = st.nkey;
    let ids = alloc_cx(
        cx,
        (n as usize).max(1) * size_of::<CSiftPartColIdentity>(),
        false,
    )?
    .cast::<CSiftPartColIdentity>();
    for c in 0..n as usize {
        let attno = unsafe { *st.leaf_attno.add(c) };
        let mut io = CSiftF2PgIo {
            p0: rel,
            a: attno as u32,
            ..Default::default()
        };
        c_op(32, &mut io)?;
        let mut cid = CSiftPartColIdentity {
            attnum: attno,
            phys_kind: unsafe { *st.kinds.add(c) } as u8,
            phys_hint: unsafe { *st.hints.add(c) },
            phys_scale: unsafe { *st.scales.add(c) },
            flags: if st.headerless && (io.u0 & 4) != 0 {
                SIFT_COLID_HEADERLESS
            } else {
                0
            },
            path_hash16: 0,
        };
        if leaf_is_path(st, c) {
            unsafe {
                sift_rs_tbl_f2_path_identity(st_p, c as c_int, &mut cid.flags, &mut cid.path_hash16)
            };
        }
        unsafe { *ids.add(c) = cid };
    }
    st.spec.col_ids = ids.cast();
    st.spec.ncol_ids = n;
    st.schema_hash = ids_hash(ids, n as usize)?;
    c_op(
        42,
        &mut CSiftF2PgIo {
            p0: rel,
            p1: st_p,
            a: 2,
            ..Default::default()
        },
    )?;
    let pd = alloc_cx(cx, 1024, true)?;
    let mut off = false;
    let bad = unsafe {
        sift_preagg_decl_parse(st.opts.preagg, st.schema.cast(), false, pd.cast(), &mut off)
    };
    if !bad.is_null() {
        let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
        let bmsg = unsafe { cstr_str(bad) };
        return Err(raise_pg_err(
            R3_ERR_INVALID_PARAM,
            &format!("option preagg of table \"{rname}\" is not valid: {bmsg}"),
            None,
            None,
        ));
    }
    st.spec.preagg = !off;
    st.spec.preagg_decl = if unsafe { sift_preagg_decl_any(pd.cast()) } {
        pd
    } else {
        ptr::null_mut()
    };
    host_try(|eb| unsafe { sift_rs_tbl_f2_defaults_attach(rel, st_p, eb) })?;
    unsafe { sift_part_spec_stamp(ptr::from_mut(&mut st.spec).cast()) };
    c_op(
        33,
        &mut CSiftF2PgIo {
            p0: rel,
            p1: st_p,
            ..Default::default()
        },
    )?;
    Ok(())
}

pub(crate) unsafe fn ddl_define_leaves_try(
    rel: *mut c_void,
    store: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let fr = unsafe { sift_tbl_rewrite_source(rel) };
        if fr == 0 {
            let mut rid = 0u32;
            unsafe {
                sift_f2_pg_rel_info(
                    rel,
                    ptr::null_mut(),
                    &mut rid,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            ddl_define_from(rel, store, rid)?;
        } else {
            let mut io = CSiftF2PgIo {
                a: fr,
                ..Default::default()
            };
            c_op(34, &mut io)?;
            let o = io.p1;
            let res = (|| -> Result<(), SiftError> {
                let s_o = store_open_impl(o)?;
                host_try(|eb| unsafe { sift_rs_tbl_f2_adopt_layout(rel, store, s_o.cast(), eb) })?;
                Ok(())
            })();
            let _ = c_op(
                35,
                &mut CSiftF2PgIo {
                    p1: o,
                    ..Default::default()
                },
            );
            res?;
        }
        Ok(())
    })
}

pub(crate) unsafe fn ddl_adopt_layout_try(
    tr: *mut c_void,
    to_p: *mut c_void,
    fr_p: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let to = unsafe { &mut *to_p.cast::<CSiftF2Store>() };
        let fr = unsafe { &*fr_p.cast::<CSiftF2Store>() };
        let cx = to.cx.cast();
        to.opts.preagg = strdup_cx(cx, fr.opts.preagg)?;
        to.opts.sketches = strdup_cx(cx, fr.opts.sketches)?;
        to.opts.compression = strdup_cx(cx, fr.opts.compression)?;
        to.opts.skip_index = strdup_cx(cx, fr.opts.skip_index)?;
        ddl_define_from(tr, to_p, fr.relid)?;
        to.nkey = 0;
        for k in 0..fr.nkey.max(0) as usize {
            let src_att = unsafe { *fr.leaf_attno.add(usize::from(fr.key_cols[k])) } as usize;
            let dst_lf = unsafe { *to.att_first.add(src_att) };
            if dst_lf < 0 {
                break;
            }
            to.spec.sort_flags[k] = fr.spec.sort_flags[k];
            let nk = to.nkey as usize;
            to.key_cols[nk] = dst_lf as u16;
            to.nkey += 1;
        }
        to.spec.nsort = to.nkey;
        unsafe { sift_part_spec_stamp(ptr::from_mut(&mut to.spec).cast()) };
        Ok(())
    })
}

pub(crate) unsafe fn ddl_build_col_map_try(
    s_p: *const c_void,
    rel: *mut c_void,
    part: *const c_void,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { *out = ptr::null_mut() };
        let mut slen = 0u64;
        let mut sc: *mut c_void = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_r3_part_read_section(rel, part, SEC_SCHEMA, &mut slen, &mut sc, eb)
        })?;
        if sc.is_null() {
            return Ok(());
        }
        let s = unsafe { &*s_p.cast::<CSiftF2Store>() };
        let mut nids = 0i32;
        let mut ids_raw: *const c_void = ptr::null();
        let id_res = host_try(|eb| unsafe {
            sift_rs_tbl_f2_schema_identities(sc.cast(), slen, &mut nids, &mut ids_raw, eb)
        });
        if let Err(e) = id_res {
            unsafe { sift_host_free(sc) };
            return Err(e);
        }
        if ids_raw.is_null() {
            unsafe { sift_host_free(sc) };
            return Ok(());
        }
        let ids = ids_raw.cast::<CSiftPartColIdentity>();
        let h = ids_hash(ids, nids.max(0) as usize)?;
        if h == s.schema_hash {
            unsafe { sift_host_free(sc) };
            return Ok(());
        }
        let ncols = s.ncols.max(0) as usize;
        let mut cs = vec![CCurColSpec::default(); ncols.max(1)];
        let mut pe = vec![CColMapEntry::default(); ncols.max(1)];
        for c in 0..ncols {
            let ip = leaf_is_path(s, c);
            cs[c] = CCurColSpec {
                attnum: unsafe { *s.leaf_attno.add(c) },
                kind: unsafe { *s.kinds.add(c) } as u8,
                hint: unsafe { *s.hints.add(c) },
                scale: unsafe { *s.scales.add(c) },
                is_path: ip,
                path_flags: 0,
                _pad: 0,
                path_hash16: 0,
                _pad2: 0,
            };
            if ip {
                unsafe {
                    sift_rs_tbl_f2_path_identity(
                        s_p,
                        c as c_int,
                        &mut cs[c].path_flags,
                        &mut cs[c].path_hash16,
                    );
                }
            }
        }
        let m_raw = alloc_cx(cx, size_of::<CSiftF2ColMap>(), true)?;
        let m = unsafe { &mut *m_raw.cast::<CSiftF2ColMap>() };
        m.cur_ncols = s.ncols as u16;
        m.phys_ncols = nids;
        m.leaf_of_phys = alloc_cx(cx, (nids.max(1) as usize) * 2, false)?.cast();
        m.phys_col = alloc_cx(cx, ncols.max(1) * 2, false)?.cast();
        m.mode = alloc_cx(cx, ncols.max(1) * 4, false)?.cast();
        m.old_scale = alloc_cx(cx, ncols.max(1), true)?.cast();
        m.phys_kind = alloc_cx(cx, ncols.max(1), true)?.cast();
        m.missing_val = alloc_cx(cx, ncols.max(1) * size_of::<usize>(), true)?.cast();
        m.missing_null = alloc_cx(cx, ncols.max(1), true)?.cast();
        m.missing_cell = alloc_cx(cx, ncols.max(1) * size_of::<CSiftCell>(), true)?.cast();
        unsafe {
            sift_rs_f2_ddl_col_map_plan(
                ids.cast(),
                nids,
                cs.as_ptr(),
                s.ncols,
                pe.as_mut_ptr(),
                m.leaf_of_phys,
                &mut m.has_missing,
            );
        }
        for c in 0..ncols {
            unsafe {
                *m.phys_col.add(c) = pe[c].phys_col;
                *m.mode.add(c) = pe[c].mode;
                *m.phys_kind.add(c) = pe[c].phys_kind;
                *m.old_scale.add(c) = pe[c].old_scale;
            }
            if pe[c].phys_col < 0 {
                let mut mio = CSiftF2PgIo {
                    p0: rel,
                    p1: cx,
                    p2: unsafe { m.missing_cell.add(c) }.cast(),
                    cp0: s_p,
                    a: unsafe { *s.leaf_attno.add(c) } as u32,
                    b0: leaf_is_path(s, c),
                    ..Default::default()
                };
                c_op(36, &mut mio)?;
                unsafe {
                    *m.missing_val.add(c) = mio.u0 as usize;
                    *m.missing_null.add(c) = mio.b1;
                    (*m.missing_cell.add(c)).isnull = mio.b1;
                }
            }
        }
        unsafe {
            sift_host_free(sc);
            *out = m_raw;
        }
        Ok(())
    })
}

pub(crate) unsafe fn ddl_flush_all_slabs_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        host_try(|eb| unsafe { sift_r3_stage_flush(rel, eb) })?;
        let mut pk = CR3MetaPeek::default();
        host_try(|eb| unsafe { upg_peek_try(rel, &mut pk, eb) })?;
        if pk.status == SIFT_FMT_EMPTY {
            return Ok(());
        }
        let mut meta = SiftColMetaPageData::default();
        host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut meta, eb) })?;
        let (mr, _) = if meta.partdir_root_blk == INVALID_BLOCK_NUMBER {
            (Vec::new(), 0)
        } else {
            collect_range_inner(
                rel,
                meta.partdir_root_blk,
                meta.partdir_level as u16,
                None,
                None,
                false,
            )?
        };
        let mut store: *mut CSiftF2Store = ptr::null_mut();
        for e in &mr {
            let mut tv: CSiftPartTailView = unsafe { zeroed() };
            part_tail_read_inner(rel, e, unsafe { &mut *ptr::from_mut(&mut tv).cast() })?;
            if tv.l0_head != INVALID_BLOCK_NUMBER {
                if store.is_null() {
                    store = store_open_impl(rel)?;
                }
                let spec = ptr::from_ref(unsafe { &(*store).spec }).cast();
                unsafe { sift_l0_slab_flush(rel, e.part_id, e.key_lo.as_ptr(), spec) };
            }
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn ddl_before_try(
    rel: *mut c_void,
    stmt: *mut c_void,
    ek: *mut c_int,
    co: *mut *const c_char,
    ow: *mut *const c_char,
    to_t: *mut *const c_char,
    qc: *mut *const c_char,
    is_s: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = unsafe { &*store_open_impl(rel)? };
        let mut rid = 0u32;
        unsafe {
            sift_f2_pg_rel_info(
                rel,
                ptr::null_mut(),
                &mut rid,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        let topts: [(&core::ffi::CStr, *const c_char); 8] = [
            (c"key_order", s.opts.key_order),
            (c"scope", s.opts.scope),
            (c"connect", s.opts.connect),
            (c"paths", s.opts.paths),
            (c"preagg", s.opts.preagg),
            (c"sketches", s.opts.sketches),
            (c"skip_index", s.opts.skip_index),
            (c"compression", s.opts.compression),
        ];
        let (mut fence, mut fold, mut drp) = (false, false, false);
        unsafe { *ek = 0 };
        let mut idx = 0u32;
        loop {
            let mut cio = CSiftF2PgIo {
                p0: rel,
                p1: stmt,
                a: idx,
                ..Default::default()
            };
            c_op(37, &mut cio)?;
            if !cio.b0 {
                break;
            }
            idx += 1;
            let sub = cio.b;
            let cname = cio.cp0.cast::<c_char>();
            let mut ttl: CSiftTtlPolicy = unsafe { zeroed() };
            if sub == AT_DROP_NOT_NULL {
                if unsafe { sift_ttl_policy_of(rel, &mut ttl) }
                    && unsafe { cstr_str(ttl.col) == cstr_str(cname) }
                {
                    unsafe {
                        *ek = 2;
                        *co = cname;
                        *ow = c"drop NOT NULL of".as_ptr();
                    }
                    return Ok(());
                }
            } else if sub == AT_DROP_CONSTRAINT {
                if unsafe { sift_ttl_policy_of(rel, &mut ttl) } {
                    let mut nio = CSiftF2PgIo {
                        p0: rel,
                        cp0: ttl.col.cast(),
                        ..Default::default()
                    };
                    c_op(38, &mut nio)?;
                    if !nio.cp1.is_null() && unsafe { cstr_str(nio.cp1.cast()) == cstr_str(cname) }
                    {
                        let dup = strdup_cx(
                            unsafe { crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current() },
                            ttl.col,
                        )?;
                        unsafe {
                            *ek = 2;
                            *co = dup;
                            *ow = c"drop NOT NULL of".as_ptr();
                        }
                        return Ok(());
                    }
                }
            } else if sub == AT_DROP_COLUMN {
                for &(nm, val) in &topts {
                    if unsafe { sift_names_option_names_column(nm.as_ptr(), val, rid, cname) } {
                        unsafe {
                            *ek = 1;
                            *co = cname;
                            *ow = nm.as_ptr();
                        }
                        return Ok(());
                    }
                }
                if unsafe { sift_ttl_policy_of(rel, &mut ttl) }
                    && unsafe { cstr_str(ttl.col) == cstr_str(cname) }
                {
                    unsafe {
                        *ek = 2;
                        *co = cname;
                        *ow = c"drop".as_ptr();
                    }
                    return Ok(());
                }
                fence = true;
            } else if sub == AT_ALTER_COLUMN_TYPE {
                let mut tio = CSiftF2PgIo {
                    p0: rel,
                    p1: cio.p2,
                    cp0: cname.cast(),
                    ..Default::default()
                };
                c_op(39, &mut tio)?;
                if !sift_rs_f2_ddl_is_time(tio.u0 as u32)
                    && unsafe { sift_ttl_policy_of(rel, &mut ttl) }
                    && unsafe { cstr_str(ttl.col) == cstr_str(cname) }
                {
                    unsafe {
                        *ek = 2;
                        *co = cname;
                        *ow = c"change the type of".as_ptr();
                    }
                    return Ok(());
                }
                if (tio.a as i32) > 0 {
                    let kf = (tio.b & 0xFF) as u8;
                    let kt = ((tio.b >> 8) & 0xFF) as u8;
                    let sf = sift_rs_f2_ddl_type_compat(
                        s.headerless,
                        kf,
                        kt,
                        (tio.b & (1 << 16)) != 0,
                        (tio.b & (1 << 17)) != 0,
                        (tio.b & (1 << 18)) != 0,
                    );
                    if !sf && !tio.b0 {
                        unsafe {
                            *ek = 3;
                            *co = cname;
                            *to_t = tio.cp1.cast();
                            *qc = tio.p2.cast();
                            *is_s = u32::from(kt) == SIFT_CELL_STR;
                        }
                        return Ok(());
                    }
                }
                fold = true;
                fence = true;
            } else if sub == AT_SET_ACCESS_METHOD {
                let am_name = if !cname.is_null() {
                    cname
                } else {
                    cio.cp1.cast()
                };
                if unsafe { cstr_str(am_name) } != "sift_table" {
                    drp = true;
                }
            } else if sub == AT_ADD_COLUMN
                || sub == AT_SET_TABLESPACE
                || sub == AT_SET_LOGGED
                || sub == AT_SET_UNLOGGED
            {
                fence = true;
            }
        }
        if drp {
            c_op(
                40,
                &mut CSiftF2PgIo {
                    p0: rel,
                    ..Default::default()
                },
            )?;
        }
        if fold {
            unsafe { fold_col_deltas_res(rel, c"change the type of a column of".as_ptr())? };
        }
        if fence {
            host_try(|eb| unsafe { sift_rs_tbl_f2_flush_all_slabs(rel, eb) })?;
        }
        Ok(())
    })
}

pub(crate) unsafe fn ddl_after_try(
    rel: *mut c_void,
    pt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut io = CSiftF2PgIo {
            p0: rel,
            p1: pt,
            ..Default::default()
        };
        c_op(41, &mut io)?;
        if !io.b0 {
            let mut rid = 0u32;
            unsafe {
                sift_f2_pg_rel_info(
                    rel,
                    ptr::null_mut(),
                    &mut rid,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            unsafe { sift_tbl_forget_catalogs(rid, true) };
        } else if io.b1 {
            let _ = unsafe { check_publication_res(rel)? };
        } else if io.b2 {
            let _ = store_open_impl(rel)?;
        }
        Ok(())
    })
}

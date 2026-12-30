use crate::am::router::sift_tbl_forget_catalogs;
use crate::am::utility_pg::sift_tbl_rewrite_source;
use crate::am::vac::fold_col_deltas_res;
use crate::am::wal::check_publication_res;
use crate::common::{
    CSiftF2ColMap, INVALID_BLOCK_NUMBER, TABLE_ERR_INVALID_PARAM, cstr_str, raise_pg_err,
};
use crate::f2::ddl::sift_rs_tbl_f2_schema_identities;
use crate::f2::defaults_paths::{
    sift_rs_tbl_f2_add_path_leaves, sift_rs_tbl_f2_check_ncols, sift_rs_tbl_f2_declared_paths,
    sift_rs_tbl_f2_defaults_attach, sift_rs_tbl_f2_path_identity, sift_rs_tbl_f2_path_leaf_count,
};
use crate::f2::engines::{CCurColSpec, sift_rs_f2_ddl_col_map_plan, sift_rs_f2_ddl_is_time};
use crate::host::{
    collect_range_inner, part_tail_read_inner, sift_l0_slab_flush, sift_names_option_names_column,
    sift_part_spec_stamp, sift_preagg_decl_any, sift_preagg_decl_parse, sift_r3_part_read_section,
    sift_r3_stage_flush, sift_ttl_policy_of, store_open_impl,
};
use crate::leaf::aux::{def_natts, upg_peek_try};
use crate::leaf::{CSiftF2PgIo, CSiftTblF2ExtraPrefix, c_op, tbl_extra};
use crate::types::{CSiftF2Store, CSiftPartTailView, CSiftTtlPolicy};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::ffi::CSiftColDef;
use sift_abi::pg::{DATEOID, FLOAT4OID, JSONBOID, USECS_PER_DAY, UUIDOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_FMT_EMPTY, SIFT_FORMAT_MAJOR};
use sift_pg_base::abi::sift_types::CSiftCell;
use sift_pg_base::c::{sift_host_alloc, sift_host_free};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::externs::sift_r3_host_rel_name;
use sift_pg_base::zero::FromZeros;
const SIFT_COMPAT_NATIVE_STRINGS: u64 = 64;
use sift_pg_base::abi::consts_shared::{SIFT_CHINT_F4, SIFT_CHINT_NUM64, SIFT_CHINT_UUID};
const SIFT_COLID_HEADERLESS: u8 = 1 << 0;
use sift_pg_base::abi::consts_shared::{SEC_SCHEMA, SIFT_MANIFEST_TIME_COLS};
const AT_ADD_COLUMN: u32 = 1;
const DDL_AT_REMOVE_NOT_NULL: u32 = 2;
const AT_REMOVE_COLUMN: u32 = 3;
const DDL_AT_REMOVE_CONSTRAINT: u32 = 4;
const AT_ALTER_COLUMN_TYPE: u32 = 5;
const AT_SET_TABLESPACE: u32 = 6;
const AT_SET_LOGGED: u32 = 7;
const AT_SET_UNLOGGED: u32 = 8;
const AT_SET_ACCESS_METHOD: u32 = 9;
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftPartColIdentity {
    pub attnum: i16,
    pub phys_kind: u8,
    pub phys_hint: u8,
    pub phys_scale: u8,
    pub flags: u8,
    pub path_hash16: u16,
}
const _: () = assert!(size_of::<CSiftPartColIdentity>() == 8);
fn alloc_cx(cx: *mut sift_abi::HostMemCtx, bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    let p = unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 8, zero, &mut eb) };
    if p.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p)
}
fn strdup_cx(cx: *mut sift_abi::HostMemCtx, s: *const c_char) -> Result<*mut c_char, SiftError> {
    if s.is_null() {
        return Ok(ptr::null_mut());
    }
    let bytes = unsafe { core::ffi::CStr::from_ptr(s) }.to_bytes_with_nul();
    let dst = alloc_cx(cx, bytes.len(), false)?;
    unsafe { sift_pg_base::guard::write_slice(dst.cast(), bytes.as_ref()) };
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
    !s.path_def.is_null() && !unsafe { opt_slice(s.path_def, leaf + 1)[leaf].path }.is_null()
}
fn ddl_define_from(rel: *mut HostRel, st_p: *mut CSiftF2Store, prid: u32) -> Result<(), SiftError> {
    unsafe {
        let st = &mut *st_p.cast::<CSiftF2Store>();
        let cx: *mut u8 = st.cx.cast();
        let natts = def_natts(rel);
        let x_ptr = alloc_cx(cx.cast(), size_of::<CSiftTblF2ExtraPrefix>(), true)?;
        st.host_data = x_ptr.cast();
        st.natts = natts;
        st.paths = ptr::null_mut();
        st.has_groups = false;
        let mut decl_paths = ptr::null_mut();
        sift_rs_tbl_f2_declared_paths(rel, prid, 0, ptr::null(), cx.cast(), &mut decl_paths)?;
        let mut plc = 0;
        sift_rs_tbl_f2_path_leaf_count(rel, st_p.cast(), decl_paths, &mut plc)?;
        let cap = (natts + plc).max(1) as usize;
        st.att_first =
            alloc_cx(cx.cast(), (natts as usize + 1) * size_of::<c_int>(), false)?.cast();
        st.leaf_attno = alloc_cx(cx.cast(), cap * size_of::<i16>(), false)?.cast();
        st.kinds = alloc_cx(cx.cast(), cap * size_of::<c_int>(), false)?.cast();
        st.hints = alloc_cx(cx.cast(), cap, true)?.cast();
        st.scales = alloc_cx(cx.cast(), cap, true)?.cast();
        if !st.paths.is_null() {
            st.parent = alloc_cx(cx.cast(), cap * size_of::<i16>(), false)?.cast();
            st.path_def = alloc_cx(cx.cast(), cap * size_of::<CSiftColDef>(), true)?.cast();
            st.path_first =
                alloc_cx(cx.cast(), (natts as usize + 1) * size_of::<c_int>(), false)?.cast();
            sift_pg_base::guard::opt_slice_mut(st.parent.cast::<u8>(), cap * size_of::<i16>())
                .fill(0xFF);
            sift_pg_base::guard::opt_slice_mut(
                st.path_first.cast::<u8>(),
                (natts.max(0) as usize + 1) * size_of::<c_int>(),
            )
            .fill(0xFF);
        }
        *st.att_first = -1;
        let mut pk = crate::am::ops_upgrade::CR3MetaPeek::default();
        upg_peek_try(rel, &mut pk)?;
        st.headerless = if pk.status == SIFT_FMT_EMPTY as i32 {
            true
        } else if pk.major != SIFT_FORMAT_MAJOR {
            let meta = crate::leaf::read_col_meta(rel)?;
            (meta.common.compat_flags & SIFT_COMPAT_NATIVE_STRINGS) != 0
        } else {
            false
        };
        let x = &mut *tbl_extra(&*st_p.cast::<CSiftF2Store>());
        let mut n = 0i32;
        for a in 1..=natts {
            opt_slice_mut(st.att_first, natts as usize + 1)[a as usize] = -1;
            let mut io = CSiftF2PgIo {
                p0: rel.cast(),
                a: a as u32,
                ..Default::default()
            };
            c_op(32, &mut io)?;
            if (io.u0 & 1) == 0 {
                continue;
            }
            let nu = n as usize;
            opt_slice_mut(st.att_first, natts as usize + 1)[a as usize] = n;
            opt_slice_mut(st.leaf_attno, cap)[nu] = a as i16;
            opt_slice_mut(st.kinds, cap)[nu] = io.b as i32;
            if (io.u0 & 2) != 0 {
                opt_slice_mut(st.scales, cap)[nu] = io.u1 as u8;
                opt_slice_mut(st.hints, cap)[nu] = SIFT_CHINT_NUM64;
            } else if io.c == FLOAT4OID {
                opt_slice_mut(st.hints, cap)[nu] = SIFT_CHINT_F4;
            } else if st.headerless && io.c == UUIDOID {
                opt_slice_mut(st.hints, cap)[nu] = SIFT_CHINT_UUID;
            }
            if io.b == SIFT_CELL_STR && (io.u0 & 8) != 0 {
                x.has_wide = true;
            }
            n += 1;
            if !st.paths.is_null() {
                let mut next_n = n;
                sift_rs_tbl_f2_add_path_leaves(rel, st_p.cast(), a, n, &mut next_n)?;
                n = next_n;
            }
            if io.c == JSONBOID {
                st.has_jsonb = true;
            }
        }
        sift_rs_tbl_f2_check_ncols(rel, n)?;
        st.ncols = n;
        let nu_total = n.max(0) as usize;
        let mut mk: *mut bool = ptr::null_mut();
        for c in 0..nu_total {
            if leaf_is_path(st, c) {
                let pdefs = opt_slice(st.path_def, nu_total);
                let mut mio = CSiftF2PgIo {
                    cp0: (&raw const pdefs[c]).cast(),
                    ..Default::default()
                };
                c_op(44, &mut mio)?;
                if mio.b0 {
                    if mk.is_null() {
                        mk = alloc_cx(cx.cast(), nu_total, true)?.cast();
                    }
                    opt_slice_mut(mk, nu_total)[c] = true;
                }
            }
        }
        st.spec = FromZeros::new_zeroed();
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
        let att_first = opt_slice(st.att_first, natts as usize + 1);
        let mut t = 0usize;
        for a in 1..=natts {
            if t >= SIFT_MANIFEST_TIME_COLS {
                break;
            }
            let mut io = CSiftF2PgIo {
                p0: rel.cast(),
                a: a as u32,
                ..Default::default()
            };
            c_op(32, &mut io)?;
            if (io.u0 & 1) != 0 && sift_rs_f2_ddl_is_time(io.c) {
                st.spec.time_cols[t] = att_first[a as usize] + 1;
                st.time_unit[t] = if io.c == DATEOID { USECS_PER_DAY } else { 1 };
                t += 1;
            }
        }
        st.spec.time_col = st.spec.time_cols[0];
        if !st.opts.scope.is_null() {
            let sc = cstr_str(st.opts.scope);
            if !sc.is_empty() && sc != "off" {
                c_op(
                    42,
                    &mut CSiftF2PgIo {
                        p0: rel.cast(),
                        p1: st_p.cast(),
                        a: 0,
                        ..Default::default()
                    },
                )?;
            }
        }
        c_op(
            42,
            &mut CSiftF2PgIo {
                p0: rel.cast(),
                p1: st_p.cast(),
                a: 1,
                ..Default::default()
            },
        )?;
        st.spec.nsort = st.nkey;
        let ids = alloc_cx(
            cx.cast(),
            nu_total.max(1) * size_of::<CSiftPartColIdentity>(),
            false,
        )?
        .cast::<CSiftPartColIdentity>();
        let st_kinds = opt_slice(st.kinds, nu_total);
        let st_hints = opt_slice(st.hints, nu_total);
        let st_scales = opt_slice(st.scales, nu_total);
        let ids_slice = opt_slice_mut(ids, nu_total);
        for (c, &attno) in opt_slice(st.leaf_attno, nu_total).iter().enumerate() {
            let mut io = CSiftF2PgIo {
                p0: rel.cast(),
                a: attno as u32,
                ..Default::default()
            };
            c_op(32, &mut io)?;
            let mut cid = CSiftPartColIdentity {
                attnum: attno,
                phys_kind: st_kinds[c] as u8,
                phys_hint: st_hints[c],
                phys_scale: st_scales[c],
                flags: if st.headerless && (io.u0 & 4) != 0 {
                    SIFT_COLID_HEADERLESS
                } else {
                    0
                },
                path_hash16: 0,
            };
            if leaf_is_path(st, c) {
                sift_rs_tbl_f2_path_identity(
                    st_p.cast(),
                    c as i32,
                    &mut cid.flags,
                    &mut cid.path_hash16,
                );
            }
            ids_slice[c] = cid;
        }
        st.spec.col_ids = ids.cast();
        st.spec.ncol_ids = n;
        st.schema_hash = ids_hash(ids, n as usize)?;
        c_op(
            42,
            &mut CSiftF2PgIo {
                p0: rel.cast(),
                p1: st_p.cast(),
                a: 2,
                ..Default::default()
            },
        )?;
        let pd = alloc_cx(cx.cast(), 1024, true)?;
        let mut off = false;
        let bad =
            sift_preagg_decl_parse(st.opts.preagg, st.schema.cast(), false, pd.cast(), &mut off);
        if !bad.is_null() {
            let (rname, bmsg) = (cstr_str(sift_r3_host_rel_name(rel)), cstr_str(bad));
            return Err(raise_pg_err(
                TABLE_ERR_INVALID_PARAM,
                &format!("option preagg of table \"{rname}\" is not valid: {bmsg}"),
                None,
                None,
            ));
        }
        st.spec.preagg = !off;
        st.spec.preagg_decl = if sift_preagg_decl_any(pd.cast()) {
            pd.cast()
        } else {
            ptr::null_mut()
        };
        sift_rs_tbl_f2_defaults_attach(rel, st_p.cast())?;
        sift_part_spec_stamp(ptr::from_mut(&mut st.spec).cast());
        c_op(
            33,
            &mut CSiftF2PgIo {
                p0: rel.cast(),
                p1: st_p.cast(),
                ..Default::default()
            },
        )?;
        Ok(())
    }
}
pub unsafe fn ddl_define_leaves_try(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
) -> Result<(), sift_host::SiftError> {
    let fr = unsafe { sift_tbl_rewrite_source(rel) };
    if fr == 0 {
        let rid = crate::leaf::rel_id(rel);
        ddl_define_from(rel, store.cast(), rid)?;
    } else {
        let mut io = CSiftF2PgIo {
            a: fr,
            ..Default::default()
        };
        c_op(34, &mut io)?;
        let o = io.p1;
        let res = (|| -> Result<(), SiftError> {
            let s_o = store_open_impl(o.cast())?;
            unsafe {
                crate::leaf::ddl::ddl_adopt_layout_try(rel.cast(), store.cast(), s_o.cast())
            }?;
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
}
pub unsafe fn ddl_adopt_layout_try(
    tr: *mut c_void,
    to_p: *mut CSiftF2Store,
    fr_p: *const CSiftF2Store,
) -> Result<(), sift_host::SiftError> {
    let to = unsafe { &mut *to_p.cast::<CSiftF2Store>() };
    let fr = unsafe { &*fr_p.cast::<CSiftF2Store>() };
    let cx = to.cx;
    to.opts.preagg = strdup_cx(cx, fr.opts.preagg)?;
    to.opts.sketches = strdup_cx(cx, fr.opts.sketches)?;
    to.opts.compression = strdup_cx(cx, fr.opts.compression)?;
    to.opts.skip_index = strdup_cx(cx, fr.opts.skip_index)?;
    ddl_define_from(tr.cast(), to_p, fr.relid)?;
    to.nkey = 0;
    let fr_leaf_attno = unsafe { opt_slice(fr.leaf_attno, fr.ncols.max(0) as usize) };
    let to_att_first = unsafe { opt_slice(to.att_first, (to.natts.max(0) as usize) + 1) };
    for k in 0..fr.nkey.max(0) as usize {
        let src_att = fr_leaf_attno[usize::from(fr.key_cols[k])] as usize;
        let dst_lf = to_att_first[src_att];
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
}
pub unsafe fn ddl_build_col_map_try(
    s_p: *const CSiftF2Store,
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        let mut slen = 0u64;
        let mut sc = ptr::null_mut();
        sift_r3_part_read_section(rel, part, SEC_SCHEMA, &mut slen, &mut sc)?;
        if sc.is_null() {
            return Ok(());
        }
        let s = &*s_p.cast::<CSiftF2Store>();
        let mut nids = 0i32;
        let mut ids_raw = ptr::null();
        let id_res = sift_rs_tbl_f2_schema_identities(sc.cast(), slen, &mut nids, &mut ids_raw);
        if let Err(e) = id_res {
            sift_host_free(sc);
            return Err(e);
        }
        if ids_raw.is_null() {
            sift_host_free(sc);
            return Ok(());
        }
        let ids = ids_raw.cast::<CSiftPartColIdentity>();
        let h = ids_hash(ids, nids.max(0) as usize)?;
        if h == s.schema_hash {
            sift_host_free(sc);
            return Ok(());
        }
        let ncols = s.ncols.max(0) as usize;
        let mut cs = vec![crate::f2::engines::CCurColSpec::default(); ncols.max(1)];
        let mut pe = vec![crate::f2::engines::CColMapEntry::default(); ncols.max(1)];
        for c in 0..ncols {
            let ip = leaf_is_path(s, c);
            cs[c] = CCurColSpec {
                attnum: *s.leaf_attno.add(c),
                kind: (*s.kinds.add(c)) as u8,
                hint: *s.hints.add(c),
                scale: *s.scales.add(c),
                is_path: ip,
                path_flags: 0,
                _pad: 0,
                path_hash16: 0,
                _pad2: 0,
            };
            if ip {
                sift_rs_tbl_f2_path_identity(
                    s_p.cast(),
                    c as i32,
                    &mut cs[c].path_flags,
                    &mut cs[c].path_hash16,
                );
            }
        }
        let m_raw = alloc_cx(cx, size_of::<CSiftF2ColMap>(), true)?;
        let m = &mut *m_raw.cast::<CSiftF2ColMap>();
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
        sift_rs_f2_ddl_col_map_plan(
            opt_slice(ids.cast(), nids.max(0) as usize),
            nids,
            opt_slice(cs.as_ptr(), s.ncols.max(0) as usize),
            opt_slice_mut(pe.as_mut_ptr(), s.ncols.max(0) as usize),
            m.leaf_of_phys,
            &mut m.has_missing,
        );
        for c in 0..ncols {
            *m.phys_col.add(c) = pe[c].phys_col;
            *m.mode.add(c) = pe[c].mode;
            *m.phys_kind.add(c) = pe[c].phys_kind;
            *m.old_scale.add(c) = pe[c].old_scale;
            if pe[c].phys_col < 0 {
                let mut mio = CSiftF2PgIo {
                    p0: rel.cast(),
                    p1: cx.cast(),
                    p2: m.missing_cell.add(c).cast(),
                    cp0: s_p.cast(),
                    a: (*s.leaf_attno.add(c)) as u32,
                    b0: leaf_is_path(s, c),
                    ..Default::default()
                };
                c_op(36, &mut mio)?;
                *m.missing_val.add(c) = mio.u0 as usize;
                *m.missing_null.add(c) = mio.b1;
                (*m.missing_cell.add(c)).isnull |= mio.b1;
            }
        }
        sift_host_free(sc);
        *out = m_raw.cast();
        Ok(())
    }
}
pub unsafe fn ddl_flush_all_slabs_try(rel: *mut HostRel) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_stage_flush(rel) }?;
    let mut pk = crate::am::ops_upgrade::CR3MetaPeek::default();
    unsafe { upg_peek_try(rel, &mut pk) }?;
    if pk.status == SIFT_FMT_EMPTY as i32 {
        return Ok(());
    }
    let meta = crate::leaf::read_col_meta(rel)?;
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
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        part_tail_read_inner(rel, e, unsafe { &mut *ptr::from_mut(&mut tv) })?;
        if tv.l0_head != INVALID_BLOCK_NUMBER {
            if store.is_null() {
                store = store_open_impl(rel)?;
            }
            let spec = ptr::from_ref(unsafe { &(*store).spec });
            unsafe { sift_l0_slab_flush(rel, e.part_id, e.key_lo.as_ptr(), spec) };
        }
    }
    Ok(())
}
#[derive(Copy, Clone, Debug)]
pub struct DdlBeforeErr {
    pub kind: c_int,
    pub col: *const c_char,
    pub opt_or_what: *const c_char,
    pub to_type: *const c_char,
    pub qcol: *const c_char,
    pub is_str: bool,
}
impl Default for DdlBeforeErr {
    fn default() -> Self {
        Self {
            kind: 0,
            col: ptr::null(),
            opt_or_what: ptr::null(),
            to_type: ptr::null(),
            qcol: ptr::null(),
            is_str: false,
        }
    }
}
pub unsafe fn ddl_before_try(
    rel: *mut HostRel,
    stmt: *mut c_void,
) -> Result<DdlBeforeErr, sift_host::SiftError> {
    unsafe {
        let s = &*store_open_impl(rel)?;
        let rid = crate::leaf::rel_id(rel);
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
        let mut idx = 0u32;
        loop {
            let mut cio = CSiftF2PgIo {
                p0: rel.cast(),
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
            let mut ttl: CSiftTtlPolicy = FromZeros::new_zeroed();
            if sub == DDL_AT_REMOVE_NOT_NULL {
                if sift_ttl_policy_of(rel, &mut ttl) && cstr_str(ttl.col) == cstr_str(cname) {
                    return Ok(DdlBeforeErr {
                        kind: 2,
                        col: cname,
                        opt_or_what: c"drop NOT NULL of".as_ptr(),
                        ..DdlBeforeErr::default()
                    });
                }
            } else if sub == DDL_AT_REMOVE_CONSTRAINT {
                if sift_ttl_policy_of(rel, &mut ttl) {
                    let mut nio = CSiftF2PgIo {
                        p0: rel.cast(),
                        cp0: ttl.col.cast(),
                        ..Default::default()
                    };
                    c_op(38, &mut nio)?;
                    if !nio.cp1.is_null() && cstr_str(nio.cp1.cast()) == cstr_str(cname) {
                        let dup = strdup_cx(crate::host::sift_r3_mcxt_current(), ttl.col)?;
                        return Ok(DdlBeforeErr {
                            kind: 2,
                            col: dup,
                            opt_or_what: c"drop NOT NULL of".as_ptr(),
                            ..DdlBeforeErr::default()
                        });
                    }
                }
            } else if sub == AT_REMOVE_COLUMN {
                for &(nm, val) in &topts {
                    if sift_names_option_names_column(nm.as_ptr(), val, rid, cname) {
                        return Ok(DdlBeforeErr {
                            kind: 1,
                            col: cname,
                            opt_or_what: nm.as_ptr(),
                            ..DdlBeforeErr::default()
                        });
                    }
                }
                if sift_ttl_policy_of(rel, &mut ttl) && cstr_str(ttl.col) == cstr_str(cname) {
                    return Ok(DdlBeforeErr {
                        kind: 2,
                        col: cname,
                        opt_or_what: c"drop".as_ptr(),
                        ..DdlBeforeErr::default()
                    });
                }
                fence = true;
            } else if sub == AT_ALTER_COLUMN_TYPE {
                let mut tio = CSiftF2PgIo {
                    p0: rel.cast(),
                    p1: cio.p2,
                    cp0: cname.cast(),
                    ..Default::default()
                };
                c_op(39, &mut tio)?;
                if !sift_rs_f2_ddl_is_time(tio.u0 as u32)
                    && sift_ttl_policy_of(rel, &mut ttl)
                    && cstr_str(ttl.col) == cstr_str(cname)
                {
                    return Ok(DdlBeforeErr {
                        kind: 2,
                        col: cname,
                        opt_or_what: c"change the type of".as_ptr(),
                        ..DdlBeforeErr::default()
                    });
                }
                if (tio.a as i32) > 0 {
                    let kf = (tio.b & 0xFF) as u8;
                    let kt = ((tio.b >> 8) & 0xFF) as u8;
                    let sf = sift_table_am::ddl_vac_engine::ddl_type_storage_compat(
                        s.headerless,
                        kf,
                        kt,
                        (tio.b & (1 << 16)) != 0,
                        (tio.b & (1 << 17)) != 0,
                        (tio.b & (1 << 18)) != 0,
                    );
                    if !sf && !tio.b0 {
                        return Ok(DdlBeforeErr {
                            kind: 3,
                            col: cname,
                            to_type: tio.cp1.cast(),
                            qcol: tio.p2.cast(),
                            is_str: u32::from(kt) == SIFT_CELL_STR,
                            ..DdlBeforeErr::default()
                        });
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
                if cstr_str(am_name) != "sift_table" {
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
                    p0: rel.cast(),
                    ..Default::default()
                },
            )?;
        }
        if fold {
            fold_col_deltas_res(rel, c"change the type of a column of".as_ptr())?;
        }
        if fence {
            crate::leaf::ddl::ddl_flush_all_slabs_try(rel)?;
        }
        Ok(DdlBeforeErr::default())
    }
}
pub unsafe fn ddl_after_try(
    rel: *mut HostRel,
    pt: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut io = CSiftF2PgIo {
        p0: rel.cast(),
        p1: pt,
        ..Default::default()
    };
    c_op(41, &mut io)?;
    if !io.b0 {
        let rid = crate::leaf::rel_id(rel);
        unsafe { sift_tbl_forget_catalogs(rid, true) };
    } else if io.b1 {
        let _ = unsafe { check_publication_res(rel)? };
    } else if io.b2 {
        let _ = store_open_impl(rel)?;
    }
    Ok(())
}

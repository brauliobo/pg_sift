use crate::am::router::sift_tbl_forget_catalogs;
use crate::am::utility_pg::rewrite_source_impl;
use crate::am::vac::fold_col_deltas_res;
use crate::am::wal::check_publication_res;
use crate::common::{CSiftF2ColMap, INVALID_BLOCK_NUMBER, TABLE_ERR_INVALID_PARAM, cstr_str, raise_pg_err};
use crate::f2::ddl::sift_rs_tbl_f2_schema_identities;
use crate::f2::defaults_paths::{resolved_paths, sift_rs_tbl_f2_check_ncols, sift_rs_tbl_f2_path_identity};
pub use crate::f2::engines::CPartColId as CSiftPartColIdentity;
use crate::f2::engines::{CCurColSpec, sift_rs_f2_ddl_col_map_plan, sift_rs_f2_ddl_is_time};
use crate::host::{
    part_tail_read_inner, sift_l0_slab_flush, sift_names_option_names_column, sift_part_spec_stamp,
    sift_preagg_decl_any, sift_preagg_decl_parse, sift_r3_part_read_section, sift_r3_stage_flush, sift_ttl_policy_of,
    store_open_impl,
};
use crate::leaf::aux::{def_attach_scan_try, pth_leaf_count_try, rel_natts, upg_peek_try};
use crate::leaf::{CSiftTblF2ExtraPrefix, tbl_extra};
use crate::types::{CSiftF2Store, CSiftPartTailView, CSiftTtlPolicy};
use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::pg::{DATEOID, FLOAT4OID, JSONBOID, USECS_PER_DAY, UUIDOID};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_FMT_EMPTY, SIFT_FORMAT_MAJOR};
use sift_pg_base::abi::consts_shared::{SEC_SCHEMA, SIFT_MANIFEST_TIME_COLS};
use sift_pg_base::abi::consts_shared::{SIFT_CHINT_F4, SIFT_CHINT_NUM64, SIFT_CHINT_UUID};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;
use sift_pg_base::zero::FromZeros;
use sift_table_f2::leaf_ddl_records::{
    AT_ADD_COLUMN, AT_ALTER_COLUMN_TYPE, AT_REMOVE_COLUMN, AT_SET_ACCESS_METHOD, AT_SET_LOGGED, AT_SET_TABLESPACE,
    AT_SET_UNLOGGED, DDL_AT_REMOVE_CONSTRAINT, DDL_AT_REMOVE_NOT_NULL, SIFT_COLID_HEADERLESS,
    SIFT_COMPAT_NATIVE_STRINGS,
};
const _: () = assert!(size_of::<CSiftPartColIdentity>() == 8);
fn strdup_cx<'a>(cx: sift_pg_base::pg::McxtRef<'a>, s: Option<&CStr>) -> Result<Option<&'a CStr>, SiftError> {
    s.map(|value| {
        let bytes = cx.alloc_slice(value.to_bytes_with_nul())?;
        Ok(unsafe { CStr::from_bytes_with_nul_unchecked(bytes) })
    })
    .transpose()
}
fn ids_hash(ids: &[CSiftPartColIdentity]) -> u32 {
    let mut bytes = Vec::with_capacity(ids.len() * 8);
    for id in ids {
        bytes.extend_from_slice(&id.attnum.to_ne_bytes());
        bytes.extend_from_slice(&[id.phys_kind, id.phys_hint, id.phys_scale, id.flags]);
        bytes.extend_from_slice(&id.path_hash16.to_ne_bytes());
    }
    sift_pg_base::hash::hash_bytes(&bytes)
}
fn leaf_is_path(s: &CSiftF2Store, leaf: usize) -> bool {
    !s.path_def.is_null() && !unsafe { opt_slice(s.path_def, leaf + 1)[leaf].path }.is_null()
}
fn ddl_define_from(rel: &HostRel, st: &mut CSiftF2Store, prid: u32) -> Result<(), SiftError> {
    unsafe {
        let cx = sift_pg_base::pg::McxtRef::from_raw(st.cx);
        let natts = rel_natts(rel)?;
        st.host_data = ptr::from_mut(cx.zeroed::<CSiftTblF2ExtraPrefix>()?.leak()).cast();
        st.natts = natts;
        st.paths = ptr::null_mut();
        st.has_groups = false;
        let paths = resolved_paths(&*rel, prid, 0, None)?;
        let plc = pth_leaf_count_try(rel, st, paths.as_deref())?;
        let cap = (natts + plc).max(1) as usize;
        st.att_first = cx.alloc_zeroed_slice(natts as usize + 1)?.as_mut_ptr();
        st.leaf_attno = cx.alloc_zeroed_slice(cap)?.as_mut_ptr();
        st.kinds = cx.alloc_zeroed_slice(cap)?.as_mut_ptr();
        st.hints = cx.alloc_zeroed_slice(cap)?.as_mut_ptr();
        st.scales = cx.alloc_zeroed_slice(cap)?.as_mut_ptr();
        if !st.paths.is_null() {
            st.parent = cx.alloc_zeroed_slice(cap)?.as_mut_ptr();
            st.path_def = cx.alloc_zeroed_slice(cap)?.as_mut_ptr();
            st.path_first = cx.alloc_zeroed_slice(natts as usize + 1)?.as_mut_ptr();
            sift_pg_base::guard::opt_slice_mut(st.parent.cast::<u8>(), cap * size_of::<i16>()).fill(0xFF);
            sift_pg_base::guard::opt_slice_mut(
                st.path_first.cast::<u8>(),
                (natts.max(0) as usize + 1) * size_of::<c_int>(),
            )
            .fill(0xFF);
        }
        *st.att_first = -1;
        let pk = upg_peek_try(rel)?;
        st.headerless = if pk.status == SIFT_FMT_EMPTY as i32 {
            true
        } else if pk.major != SIFT_FORMAT_MAJOR {
            let meta = crate::leaf::read_col_meta(rel)?;
            (meta.common.compat_flags & SIFT_COMPAT_NATIVE_STRINGS) != 0
        } else {
            false
        };
        let x = &mut *tbl_extra(st).get();
        let mut n = 0i32;
        for a in 1..=natts {
            opt_slice_mut(st.att_first, natts as usize + 1)[a as usize] = -1;
            let io = crate::f2::pg::attr_layout(rel.as_ptr(), a)?;
            if (io.flags & 1) == 0 {
                continue;
            }
            let nu = n as usize;
            opt_slice_mut(st.att_first, natts as usize + 1)[a as usize] = n;
            opt_slice_mut(st.leaf_attno, cap)[nu] = a as i16;
            opt_slice_mut(st.kinds, cap)[nu] = io.kind as i32;
            if (io.flags & 2) != 0 {
                opt_slice_mut(st.scales, cap)[nu] = io.scale;
                opt_slice_mut(st.hints, cap)[nu] = SIFT_CHINT_NUM64;
            } else if io.typid == FLOAT4OID {
                opt_slice_mut(st.hints, cap)[nu] = SIFT_CHINT_F4;
            } else if st.headerless && io.typid == UUIDOID {
                opt_slice_mut(st.hints, cap)[nu] = SIFT_CHINT_UUID;
            }
            if io.kind == SIFT_CELL_STR && (io.flags & 8) != 0 {
                x.has_wide = true;
            }
            n += 1;
            if !st.paths.is_null() {
                n = crate::leaf::aux::pth_add_leaves_try(rel, st, a, n)?;
            }
            if io.typid == JSONBOID {
                st.has_jsonb = true;
            }
        }
        sift_rs_tbl_f2_check_ncols(&*rel, n)?;
        st.ncols = n;
        let nu_total = n.max(0) as usize;
        let mut mk: *mut bool = ptr::null_mut();
        for c in 0..nu_total {
            if leaf_is_path(st, c) {
                let pdefs = opt_slice(st.path_def, nu_total);
                if crate::host::sift_f2_def_map_key(&*ptr::from_ref(&pdefs[c]).cast()) {
                    if mk.is_null() {
                        mk = cx.alloc_zeroed_slice(nu_total)?.as_mut_ptr();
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
        st.spec.parent = if st.has_groups { st.parent } else { ptr::null_mut() };
        st.spec.map_key = mk;
        let att_first = opt_slice(st.att_first, natts as usize + 1);
        let mut t = 0usize;
        for a in 1..=natts {
            if t >= SIFT_MANIFEST_TIME_COLS {
                break;
            }
            let io = crate::f2::pg::attr_layout(rel.as_ptr(), a)?;
            if (io.flags & 1) != 0 && sift_rs_f2_ddl_is_time(io.typid) {
                st.spec.time_cols[t] = att_first[a as usize] + 1;
                st.time_unit[t] = if io.typid == DATEOID { USECS_PER_DAY } else { 1 };
                t += 1;
            }
        }
        st.spec.time_col = st.spec.time_cols[0];
        if !st.opts.scope.is_null() {
            let sc = cstr_str(st.opts.scope);
            if !sc.is_empty() && sc != "off" {
                crate::host::sift_r3_rs_store_scopes_inner(rel, ptr::from_mut(st).cast())?;
            }
        }
        crate::f2::pg::apply_key_order(rel.as_ptr(), ptr::from_mut(st).cast())?;
        st.spec.nsort = st.nkey;
        let mut ids = Vec::with_capacity(nu_total);
        let st_kinds = opt_slice(st.kinds, nu_total);
        let st_hints = opt_slice(st.hints, nu_total);
        let st_scales = opt_slice(st.scales, nu_total);
        for (c, &attno) in opt_slice(st.leaf_attno, nu_total).iter().enumerate() {
            let io = crate::f2::pg::attr_layout(rel.as_ptr(), attno as i32)?;
            let mut cid = CSiftPartColIdentity {
                attnum: attno,
                phys_kind: st_kinds[c] as u8,
                phys_hint: st_hints[c],
                phys_scale: st_scales[c],
                flags: if st.headerless && (io.flags & 4) != 0 { SIFT_COLID_HEADERLESS } else { 0 },
                path_hash16: 0,
            };
            if leaf_is_path(st, c) {
                (cid.flags, cid.path_hash16) = sift_rs_tbl_f2_path_identity(&*st.path_def.add(c));
            }
            ids.push(cid);
        }
        st.spec.col_ids = cx.alloc_slice(&ids)?.as_mut_ptr().cast();
        st.spec.ncol_ids = n;
        st.schema_hash = ids_hash(&ids);
        crate::host::sift_r3_rs_store_hydrate_inner(rel, ptr::from_mut(st).cast())?;
        let pd = cx.alloc_zeroed_slice::<u8>(1024)?.as_mut_ptr();
        let mut off = false;
        let bad = sift_preagg_decl_parse(
            sift_pg_base::pg::borrow::PgRef::from_raw(st.opts.preagg),
            st.schema.cast::<crate::col::api::SiftColSchema>().as_ref(),
            false,
            &mut *pd.cast(),
            &mut off,
        );
        if !bad.is_null() {
            let (rname, bmsg) = (cstr_str(sift_r3_host_rel_name(rel.as_ptr())), cstr_str(bad));
            return Err(raise_pg_err(
                TABLE_ERR_INVALID_PARAM,
                &format!("option preagg of table \"{rname}\" is not valid: {bmsg}"),
                None,
                None,
            ));
        }
        st.spec.preagg = !off;
        st.spec.preagg_decl = if sift_preagg_decl_any(&*pd.cast()) { pd.cast() } else { ptr::null_mut() };
        def_attach_scan_try(rel, st)?;
        sift_part_spec_stamp(ptr::from_mut(&mut st.spec).cast());
        crate::leaf::dispatch::define_index_attrs(rel, st)?;
        Ok(())
    }
}
pub fn ddl_define_leaves_try(rel: &HostRel, store: &mut CSiftF2Store) -> Result<(), sift_host::SiftError> {
    let fr = rewrite_source_impl(rel)?;
    if fr == 0 {
        let rid = crate::leaf::rel_id(rel);
        ddl_define_from(rel, store, rid)?;
    } else {
        let source = sift_pg_base::pg::OpenRel::<HostRel>::open(fr, sift_pg_base::pg::LockMode::NO_LOCK)?;
        let original = store_open_impl(&source)?.as_ptr();
        unsafe { ddl_adopt_layout_try(rel, store, &*original) }?;
    }
    Ok(())
}
pub fn ddl_adopt_layout_try(tr: &HostRel, to: &mut CSiftF2Store, fr: &CSiftF2Store) -> Result<(), SiftError> {
    unsafe {
        let cx = sift_pg_base::pg::McxtRef::from_raw(to.cx);
        let copy = |p: *const c_char| {
            let value = (!p.is_null()).then(|| CStr::from_ptr(p));
            strdup_cx(cx, value).map(|s| s.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut()))
        };
        to.opts.preagg = copy(fr.opts.preagg)?;
        to.opts.sketches = copy(fr.opts.sketches)?;
        to.opts.compression = copy(fr.opts.compression)?;
        to.opts.skip_index = copy(fr.opts.skip_index)?;
        ddl_define_from(tr, to, fr.relid)?;
        to.nkey = 0;
        let fr_leaf_attno = opt_slice(fr.leaf_attno, fr.ncols.max(0) as usize);
        let to_att_first = opt_slice(to.att_first, (to.natts.max(0) as usize) + 1);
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
        sift_part_spec_stamp(ptr::from_mut(&mut to.spec).cast());
    }
    Ok(())
}
pub fn ddl_build_col_map_try<'a>(
    s: &'a CSiftF2Store,
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    cx: sift_pg_base::pg::McxtRef<'a>,
) -> Result<Option<sift_pg_base::pg::borrow::PgRef<'a, CSiftF2ColMap>>, SiftError> {
    unsafe {
        let Some(schema) =
            sift_r3_part_read_section(sift_pg_col::host::types::PartReader::borrow(rel, part)?, SEC_SCHEMA)?
        else {
            return Ok(None);
        };
        let Some(ids) = sift_rs_tbl_f2_schema_identities(&schema)? else { return Ok(None) };
        let nids = ids.len() as i32;
        if ids_hash(&ids) == s.schema_hash {
            return Ok(None);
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
                (cs[c].path_flags, cs[c].path_hash16) = sift_rs_tbl_f2_path_identity(&*s.path_def.add(c));
            }
        }
        let m = cx.zeroed::<CSiftF2ColMap>()?.leak();
        m.cur_ncols = s.ncols as u16;
        m.phys_ncols = nids;
        m.leaf_of_phys = cx.alloc_zeroed_slice(nids.max(1) as usize)?.as_mut_ptr();
        m.phys_col = cx.alloc_zeroed_slice(ncols.max(1))?.as_mut_ptr();
        m.mode = cx.alloc_zeroed_slice(ncols.max(1))?.as_mut_ptr();
        m.old_scale = cx.alloc_zeroed_slice(ncols.max(1))?.as_mut_ptr();
        m.phys_kind = cx.alloc_zeroed_slice(ncols.max(1))?.as_mut_ptr();
        m.missing_val = cx.alloc_zeroed_slice(ncols.max(1))?.as_mut_ptr();
        m.missing_null = cx.alloc_zeroed_slice(ncols.max(1))?.as_mut_ptr();
        m.missing_cell = cx.alloc_zeroed_slice(ncols.max(1))?.as_mut_ptr();
        let (leaves, missing) = sift_rs_f2_ddl_col_map_plan(&ids, &cs[..ncols], &mut pe[..ncols]);
        sift_pg_base::guard::write_slice(m.leaf_of_phys, &leaves);
        m.has_missing = missing;
        for c in 0..ncols {
            *m.phys_col.add(c) = pe[c].phys_col;
            *m.mode.add(c) = pe[c].mode;
            *m.phys_kind.add(c) = pe[c].phys_kind;
            *m.old_scale.add(c) = pe[c].old_scale;
            if pe[c].phys_col < 0 {
                if leaf_is_path(s, c) {
                    *m.missing_val.add(c) = 0;
                    *m.missing_null.add(c) = true;
                    (*m.missing_cell.add(c)).isnull = true;
                } else {
                    let missing = crate::f2::pg::missing_cell(
                        rel.as_ptr(),
                        ptr::from_ref(s).cast(),
                        cx.as_ptr(),
                        (*s.leaf_attno.add(c)) as i32,
                        true,
                        m.missing_cell.add(c),
                    )?;
                    *m.missing_val.add(c) = missing.datum;
                    *m.missing_null.add(c) = missing.is_null;
                    (*m.missing_cell.add(c)).isnull |= missing.is_null;
                }
            }
        }
        Ok(sift_pg_base::pg::borrow::PgRef::from_raw(ptr::from_mut(m)))
    }
}
pub fn ddl_flush_all_slabs_try(rel: &HostRel) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_stage_flush(rel)?;
        let pk = upg_peek_try(rel)?;
        if pk.status == SIFT_FMT_EMPTY as i32 {
            return Ok(());
        }
        let mr = crate::leaf::partitions(rel, None, None)?;
        let mut store: *mut CSiftF2Store = ptr::null_mut();
        for e in &mr {
            let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
            part_tail_read_inner(rel, e, &mut *ptr::from_mut(&mut tv))?;
            if tv.l0_head != INVALID_BLOCK_NUMBER {
                if store.is_null() {
                    store = store_open_impl(rel)?.as_ptr();
                }
                sift_l0_slab_flush(rel, e.part_id, &e.key_lo, &(*store).spec);
            }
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
pub fn ddl_before_try(
    rel: &HostRel,
    stmt: PgRef<'_, sift_pg_base::sys::pg::AlterTableStmt>,
) -> Result<DdlBeforeErr, sift_host::SiftError> {
    unsafe {
        let s = &*store_open_impl(rel)?.as_ptr();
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
            let cio = crate::f2::pg::alter_cmd(stmt.as_ptr().cast(), idx as i32)?;
            if !cio.ok {
                break;
            }
            idx += 1;
            let sub = cio.kind;
            let cname = cio.name;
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
                    let nn = crate::f2::pg::not_null_name(rel.as_ptr(), ttl.col)?;
                    if !nn.is_null() && cstr_str(nn) == cstr_str(cname) {
                        let dup = strdup_cx(
                            sift_pg_base::pg::McxtRef::from_raw(crate::host::sift_r3_mcxt_current()),
                            (!ttl.col.is_null()).then(|| core::ffi::CStr::from_ptr(ttl.col)),
                        )?;
                        return Ok(DdlBeforeErr {
                            kind: 2,
                            col: dup.map_or(ptr::null(), CStr::as_ptr),
                            opt_or_what: c"drop NOT NULL of".as_ptr(),
                            ..DdlBeforeErr::default()
                        });
                    }
                }
            } else if sub == AT_REMOVE_COLUMN {
                for &(nm, val) in &topts {
                    if let (Some(val_cs), Some(col_cs)) =
                        (sift_pg_base::cstr::opt_c_str(val), sift_pg_base::cstr::opt_c_str(cname))
                        && sift_names_option_names_column(nm.to_str().unwrap_or(""), val_cs, rid, col_cs)
                    {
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
                let tio = crate::f2::pg::alter_type(rel.as_ptr(), cio.def, cname)?;
                if !sift_rs_f2_ddl_is_time(tio.base)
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
                if tio.attnum > 0 {
                    let kf = (tio.flags & 0xFF) as u8;
                    let kt = ((tio.flags >> 8) & 0xFF) as u8;
                    let sf = sift_table_am::ddl_vac_engine::ddl_type_storage_compat(
                        s.headerless,
                        kf,
                        kt,
                        (tio.flags & (1 << 16)) != 0,
                        (tio.flags & (1 << 17)) != 0,
                        (tio.flags & (1 << 18)) != 0,
                    );
                    if !sf && !tio.rewrites {
                        return Ok(DdlBeforeErr {
                            kind: 3,
                            col: cname,
                            to_type: tio.kind,
                            qcol: tio.quoted,
                            is_str: u32::from(kt) == SIFT_CELL_STR,
                            ..DdlBeforeErr::default()
                        });
                    }
                }
                fold = true;
                fence = true;
            } else if sub == AT_SET_ACCESS_METHOD {
                let am_name = if !cname.is_null() { cname } else { cio.default_am };
                if cstr_str(am_name) != "sift_table" {
                    drp = true;
                }
            } else if sub == AT_ADD_COLUMN || sub == AT_SET_TABLESPACE || sub == AT_SET_LOGGED || sub == AT_SET_UNLOGGED
            {
                fence = true;
            }
        }
        if drp {
            crate::leaf::dispatch::drop_derived_indexes(rel)?;
        }
        if fold {
            fold_col_deltas_res(rel, "change the type of a column of")?;
        }
        if fence {
            crate::leaf::ddl::ddl_flush_all_slabs_try(rel)?;
        }
        Ok(DdlBeforeErr::default())
    }
}
pub fn ddl_after_try(rel: &HostRel, pt: Option<PgRef<'_, sift_abi::PgNode>>) -> Result<(), sift_host::SiftError> {
    let io = crate::f2::pg::after_ddl(rel.as_ptr(), pt.map_or(ptr::null_mut(), |p| p.as_ptr().cast()))?;
    if !io.table {
        let rid = crate::leaf::rel_id(rel);
        sift_tbl_forget_catalogs(rid, true);
    } else if io.schema {
        check_publication_res(rel)?;
    } else if io.alter {
        let _ = store_open_impl(rel)?.as_ptr();
    }
    Ok(())
}

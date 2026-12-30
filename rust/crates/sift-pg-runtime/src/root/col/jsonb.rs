use crate::col::am::tramps_c::sift_col_options_paths;
use crate::col::shred::abi::{
    SIFT_SHRED_ABSENT, SIFT_SHRED_ASTEXT, SIFT_SHRED_BOOL, SIFT_SHRED_FLOAT4, SIFT_SHRED_FLOAT8,
    SIFT_SHRED_INT2, SIFT_SHRED_INT4, SIFT_SHRED_MAP, SIFT_SHRED_NO_KEY, SIFT_SHRED_NULL,
    SIFT_SHRED_OVERFLOW, SIFT_SHRED_TEXT, SIFT_SHRED_VALUE,
};
use crate::root::col::abi::{
    SIFT_COLD_ASTEXT, SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT,
    SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2,
    SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_TEXT, SiftColDef, SiftColRow, SiftColValue,
};
use crate::root::host_alloc_in;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::HostMemCtx;
pub use sift_pg_col::host::types::SiftColShredAdapter;
use sift_pg_col::host::types::{LeafKind, ShredAttr, ShredLeaf};
pub(crate) use sift_pg_col::host::types::{SlotData, SpecColInfo, SpecGroupInfo};
#[cfg(feature = "testing")]
use sift_pg_col::test::gucs::SIFT_TEST_COL_NO_PRESENT;
use sift_pg_table::host_helpers::host_strdup_bytes;
unsafe fn sift_shred_reset_keys(sh: *mut c_void) {
    unsafe { crate::col::shred::exports::sift_shred_reset_keys(sh.cast()) }
}
use crate::col::shred::host::{
    SiftFlip7JsonbShredRowFillArgs, sift_flip7_jsonb_desc_attr_info,
    sift_flip7_jsonb_doc_group_info, sift_flip7_jsonb_doc_group_key, sift_flip7_jsonb_doc_pay,
    sift_flip7_jsonb_doc_slot, sift_flip7_jsonb_index_desc, sift_flip7_jsonb_present_mask,
    sift_flip7_jsonb_shred_ensure, sift_flip7_jsonb_shred_row_fill,
    sift_flip7_jsonb_shred_set_pay_fn, sift_flip7_jsonb_spec_col, sift_flip7_jsonb_spec_group,
    sift_flip7_jsonb_spec_parse,
};
fn leading_key(path: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if path.first() == Some(&b'"') {
        let mut iter = path[1..].iter().peekable();
        while let Some(&b) = iter.next() {
            if b == b'"' {
                if iter.peek() == Some(&&b'"') {
                    out.push(b'"');
                    iter.next();
                    continue;
                }
                break;
            }
            out.push(b);
        }
    } else {
        for &b in path {
            if b == b'.' || b == b'[' {
                break;
            }
            out.push(b);
        }
    }
    out
}
fn leaf_type(t: c_int) -> (u8, u8) {
    match t {
        SIFT_SHRED_BOOL => (SIFT_COLS_INT, SIFT_COLT_BOOL),
        SIFT_SHRED_INT2 => (SIFT_COLS_INT, SIFT_COLT_INT2),
        SIFT_SHRED_INT4 => (SIFT_COLS_INT, SIFT_COLT_INT4),
        SIFT_SHRED_FLOAT4 => (SIFT_COLS_F4, SIFT_COLT_FLOAT4),
        SIFT_SHRED_FLOAT8 => (SIFT_COLS_F8, SIFT_COLT_FLOAT8),
        SIFT_SHRED_TEXT | SIFT_SHRED_ASTEXT => (SIFT_COLS_STR, SIFT_COLT_TEXT),
        _ => (SIFT_COLS_INT, SIFT_COLT_INT8),
    }
}
unsafe fn take_image_marks(
    cx: *mut HostMemCtx,
    paths: *const c_char,
    attr: *mut ShredAttr,
    natts: c_int,
) -> *mut c_char {
    unsafe {
        let bytes = sift_pg_base::cstr::cstr_bytes(paths);
        let mut out = Vec::with_capacity(bytes.len());
        let (mut depth, mut start) = (0i32, true);
        for (idx, &b) in bytes.iter().enumerate() {
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
            }
            if start && depth == 0 && b == b'+' {
                let rest = &bytes[idx + 1..];
                let ws = rest.iter().take_while(|&&c| c == b' ').count();
                let name_slice = &rest[ws..];
                let name_len = name_slice
                    .iter()
                    .take_while(|&&c| c != b'[' && c != b' ')
                    .count();
                let cand = &name_slice[..name_len];
                if !attr.is_null() {
                    for i in 1..=(natts as usize) {
                        let at = &mut *attr.add(i);
                        if at.array && !at.name.is_null() {
                            let an = CStr::from_ptr(at.name).to_bytes();
                            if an == cand {
                                at.image = true;
                            }
                        }
                    }
                }
                continue;
            }
            if b != b' ' {
                start = (b == b',' && depth == 0) || (start && b == b'+');
            }
            out.push(b);
        }
        host_strdup_bytes(cx, &out)
    }
}
pub unsafe fn sift_col_shred_strip_image_marks(paths: *const c_char) -> *mut c_char {
    if paths.is_null() {
        return ptr::null_mut();
    }
    unsafe { take_image_marks(ptr::null_mut(), paths, ptr::null_mut(), 0) }
}
unsafe fn attr_of(a: &SiftColShredAdapter, path: *const c_char) -> Result<usize, Vec<u8>> {
    unsafe {
        let key = leading_key(sift_pg_base::cstr::cstr_bytes(path));
        for i in 1..=(a.natts as usize) {
            let at = &*a.attr.add(i);
            if !at.name.is_null() {
                if CStr::from_ptr(at.name).to_bytes() == key.as_slice() {
                    return Ok(i);
                }
            }
        }
        Err(key)
    }
}
unsafe fn add_leaf(
    at: &mut ShredAttr,
    kind: LeafKind,
    parent: i16,
    kind_def: u8,
    path: *const c_char,
    col: c_int,
    group: c_int,
) -> &mut ShredLeaf {
    let idx = at.n as usize;
    at.n += 1;
    let l = unsafe { &mut *at.leaf.add(idx) };
    l.kind = kind;
    l.col = col;
    l.group = group;
    l.def = SiftColDef {
        id: 0,
        parent,
        kind: kind_def,
        store: 0,
        flags: 0,
        attno: 0,
        col_type: 0,
        path,
        scale: 0,
        lanes: 0,
        lane: 0,
        name: ptr::null(),
    };
    l
}
pub unsafe fn sift_rs_col_shred_create_for(
    mcxt: *mut HostMemCtx,
    desc: *const sift_abi::PgTupleDesc,
    natts: c_int,
    paths: *const c_char,
    bad_key_out: *mut c_char,
    bad_key_cap: usize,
) -> Result<*mut SiftColShredAdapter, sift_host::SiftError> {
    unsafe {
        let a_ptr = crate::root::filter::host_alloc_typed::<SiftColShredAdapter>(mcxt, 1, true);
        if a_ptr.is_null() {
            return Ok(ptr::null_mut());
        }
        let natts_u = natts.max(0) as usize;
        let attr_ptr = crate::root::filter::host_alloc_typed::<ShredAttr>(mcxt, natts_u + 1, true);
        if attr_ptr.is_null() {
            return Ok(ptr::null_mut());
        }
        let a = &mut *a_ptr;
        a.natts = natts;
        a.mcxt = mcxt;
        a.attr = attr_ptr;
        for i in 1..=natts_u {
            let mut is_jsonb = false;
            let mut is_array = false;
            let name_ptr =
                sift_flip7_jsonb_desc_attr_info(desc, i as c_int, &mut is_jsonb, &mut is_array);
            if (is_jsonb || is_array) && !name_ptr.is_null() {
                let name_bytes = CStr::from_ptr(name_ptr).to_bytes();
                let at = &mut *a.attr.add(i);
                at.name = host_strdup_bytes(mcxt, name_bytes);
                at.attno = i as c_int;
                at.array = is_array;
            }
        }
        let cleaned = take_image_marks(mcxt, paths, a.attr, natts);
        let (mut ncols, mut ngroups) = (0i32, 0i32);
        a.spec = sift_flip7_jsonb_spec_parse(mcxt, cleaned, &mut ncols, &mut ngroups)?;
        if a.spec.is_null() || ngroups < 1 {
            return Ok(ptr::null_mut());
        }
        let per_attr = (ncols as usize) + (ngroups as usize) * 2 + 2;
        for i in 1..=natts_u {
            let lp = host_alloc_in(
                mcxt,
                per_attr * size_of::<ShredLeaf>(),
                align_of::<ShredLeaf>(),
                true,
            )
            .cast::<ShredLeaf>();
            (*a.attr.add(i)).leaf = lp;
        }
        let write_bad_key = |bad: &[u8]| {
            if !bad_key_out.is_null() && bad_key_cap > 0 {
                let n = bad.len().min(bad_key_cap - 1);
                sift_pg_base::guard::copy_opt(bad.as_ptr(), bad_key_out.cast::<u8>(), n);
                *bad_key_out.add(n) = 0;
            }
        };
        for c in 0..ncols {
            let mut ci = SpecColInfo::default();
            sift_flip7_jsonb_spec_col(a.spec.cast(), c, &mut ci);
            if ci.group == 0 {
                let idx = match attr_of(a, ci.name) {
                    Ok(i) => i,
                    Err(bad) => {
                        write_bad_key(&bad);
                        return Ok(ptr::null_mut());
                    }
                };
                let path = host_strdup_bytes(mcxt, sift_pg_base::cstr::cstr_bytes(ci.name));
                let l = add_leaf(
                    &mut *a.attr.add(idx),
                    LeafKind::RootCol,
                    -1,
                    SIFT_COLK_SCALAR,
                    path,
                    c,
                    0,
                );
                let (store, ctype) = leaf_type(ci.shred_type);
                l.def.store = store;
                l.def.col_type = ctype;
                if ci.shred_type == SIFT_SHRED_ASTEXT {
                    l.def.flags |= SIFT_COLD_ASTEXT;
                }
            }
        }
        for g in 1..ngroups {
            let mut gi = SpecGroupInfo::default();
            sift_flip7_jsonb_spec_group(a.spec.cast(), g, &mut gi);
            let idx = match attr_of(a, gi.name) {
                Ok(i) => i,
                Err(bad) => {
                    write_bad_key(&bad);
                    return Ok(ptr::null_mut());
                }
            };
            let at = &mut *a.attr.add(idx);
            let gid = at.n as i16;
            let gname_bytes = sift_pg_base::cstr::cstr_bytes(gi.name);
            let gpath = host_strdup_bytes(mcxt, gname_bytes);
            let gl = add_leaf(at, LeafKind::Group, -1, SIFT_COLK_GROUP, gpath, -1, g);
            gl.def.store = SIFT_COLS_INT;
            gl.def.col_type = SIFT_COLT_INT8;
            if gi.kind == SIFT_SHRED_MAP {
                let mut kbuf = Vec::with_capacity(gname_bytes.len() + 4);
                kbuf.extend_from_slice(gname_bytes);
                kbuf.extend_from_slice(b"#key");
                let kpath = host_strdup_bytes(mcxt, &kbuf);
                let kl = add_leaf(at, LeafKind::MapKey, gid, SIFT_COLK_SCALAR, kpath, -1, g);
                kl.def.store = SIFT_COLS_STR;
                kl.def.col_type = SIFT_COLT_TEXT;
            }
            for &c in sift_pg_base::guard::opt_slice(gi.cols, gi.ncols as usize) {
                let mut ci = SpecColInfo::default();
                sift_flip7_jsonb_spec_col(a.spec.cast(), c, &mut ci);
                let cpath = host_strdup_bytes(mcxt, sift_pg_base::cstr::cstr_bytes(ci.name));
                let cl = add_leaf(at, LeafKind::ChildCol, gid, SIFT_COLK_SCALAR, cpath, c, g);
                let (store, ctype) = leaf_type(ci.shred_type);
                cl.def.store = store;
                cl.def.col_type = ctype;
                if ci.shred_type == SIFT_SHRED_ASTEXT {
                    cl.def.flags |= SIFT_COLD_ASTEXT;
                }
            }
        }
        Ok(a_ptr)
    }
}
pub unsafe fn sift_rs_col_shred_add_present(a: *mut SiftColShredAdapter, present: u32) {
    unsafe {
        let Some(a) = a.as_mut() else {
            return;
        };
        for i in 1..=(a.natts as usize) {
            let at = &mut *a.attr.add(i);
            if at.n > 0 && !at.array && i < 32 && ((present >> i) & 1) != 0 && !at.name.is_null() {
                let nbytes = CStr::from_ptr(at.name).to_bytes();
                let mut pbuf = Vec::with_capacity(nbytes.len() + 8);
                pbuf.extend_from_slice(nbytes);
                pbuf.extend_from_slice(b"#present");
                let path = host_strdup_bytes(a.mcxt, &pbuf);
                let l = add_leaf(at, LeafKind::Present, -1, SIFT_COLK_SCALAR, path, -1, -1);
                l.def.store = SIFT_COLS_INT;
                l.def.col_type = SIFT_COLT_BOOL;
            }
        }
    }
}
pub unsafe fn sift_col_shred_drop_present(a: *mut SiftColShredAdapter, attno: c_int) -> bool {
    unsafe {
        let Some(a) = a.as_mut() else {
            return false;
        };
        let at = &mut *a.attr.add(attno as usize);
        if at.n == 0 || (&*at.leaf.add((at.n - 1) as usize)).kind != LeafKind::Present {
            return false;
        }
        at.n -= 1;
        true
    }
}
pub unsafe fn sift_col_present_attrs(index: *const sift_abi::HostRel, which: c_int) -> u32 {
    #[cfg(feature = "testing")]
    let no_present = SIFT_TEST_COL_NO_PRESENT.load(Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let no_present = false;
    unsafe { sift_flip7_jsonb_present_mask(index, which, no_present) }
}
pub unsafe fn sift_col_shred_nleaves(a: *const SiftColShredAdapter, attno: c_int) -> c_int {
    unsafe { (&*(&*a).attr.add(attno as usize)).n }
}
pub unsafe fn sift_col_shred_leaf(
    a: *const SiftColShredAdapter,
    attno: c_int,
    i: c_int,
    def: *mut SiftColDef,
) {
    unsafe {
        let at = &*(&*a).attr.add(attno as usize);
        let d = &mut *def;
        *d = (&*at.leaf.add(i as usize)).def;
        if d.parent >= 0 {
            d.parent += at.base as i16;
        }
    }
}
pub unsafe extern "C" fn sift_col_shred_reset_keys(a: *mut SiftColShredAdapter) {
    unsafe {
        if let Some(a) = a.as_ref()
            && !a.sh.is_null()
        {
            sift_shred_reset_keys(a.sh.cast());
        }
    }
}
pub unsafe extern "C" fn sift_col_shred_keep_payloads(a: *mut SiftColShredAdapter) {
    if let Some(a) = unsafe { a.as_mut() } {
        a.keep_payloads = true;
        if !a.sh.is_null() {
            unsafe { sift_flip7_jsonb_shred_set_pay_fn(a.sh.cast()) };
        }
    }
}
pub unsafe fn sift_col_shred_keeps_image(a: *const SiftColShredAdapter, attno: c_int) -> bool {
    unsafe { (&*(&*a).attr.add(attno as usize)).image }
}
pub unsafe fn sift_col_shred_set_base(a: *mut SiftColShredAdapter, attno: c_int, base: c_int) {
    unsafe { (&mut *(&*a).attr.add(attno as usize)).base = base };
}
unsafe fn keep_payload(
    v: &mut SiftColValue,
    sh: *const c_void,
    mcxt: *mut HostMemCtx,
    key: i32,
    slot: u32,
) {
    unsafe {
        let mut len = 0u32;
        let mut tag = 0u8;
        let p = sift_flip7_jsonb_doc_pay(sh.cast(), key, slot, &mut len, &mut tag);
        if p.is_null() {
            return;
        }
        let dst = host_alloc_in(mcxt, len as usize, 8, false).cast::<u8>();
        if dst.is_null() {
            return;
        }
        if len > 0 {
            sift_pg_base::guard::copy_opt(p.cast::<u8>(), dst, len as usize);
        }
        v.xp = dst.cast::<c_char>();
        v.xplen = len;
        v.tag = tag;
    }
}
unsafe fn set_value(
    v: &mut SiftColValue,
    sh: *const c_void,
    mcxt: *mut HostMemCtx,
    text: *const c_char,
    col: c_int,
    shred_type: c_int,
    slot: u32,
) {
    unsafe {
        *v = SiftColValue::zero();
        let mut sd = SlotData::default();
        sift_flip7_jsonb_doc_slot(sh.cast(), col, slot, &mut sd);
        v.tag = sd.tag;
        match sd.state {
            SIFT_SHRED_ABSENT | SIFT_SHRED_NULL => {
                v.isnull = true;
                return;
            }
            SIFT_SHRED_OVERFLOW => {
                v.isnull = true;
                v.overflow = true;
                keep_payload(v, sh, mcxt, col, slot);
                return;
            }
            _ => {}
        }
        match shred_type {
            SIFT_SHRED_FLOAT4 | SIFT_SHRED_FLOAT8 => v.v.f = sd.val_f,
            SIFT_SHRED_TEXT | SIFT_SHRED_ASTEXT => {
                v.v.s = if text.is_null() {
                    ptr::null()
                } else {
                    text.add(sd.str_off as usize)
                };
                v.len = sd.str_len;
            }
            _ => v.v.i = sd.val_i,
        }
    }
}
pub unsafe fn sift_rs_col_shred_row_rc(
    a: *mut SiftColShredAdapter,
    values: *const usize,
    isnull: *const bool,
    row: *mut SiftColRow,
    first: *const c_int,
    mcxt: *mut HostMemCtx,
    rc: *mut c_void,
) -> bool {
    unsafe {
        let Some(a) = a.as_mut() else {
            return true;
        };
        if a.sh.is_null() {
            a.sh = sift_flip7_jsonb_shred_ensure(a.mcxt, a.spec.cast(), a.keep_payloads);
            if a.sh.is_null() {
                return false;
            }
        }
        let natts_u = a.natts.max(0) as usize;
        let mut names = Vec::with_capacity(natts_u);
        let mut has_leaves = Vec::with_capacity(natts_u);
        let mut is_array = Vec::with_capacity(natts_u);
        for i in 1..=natts_u {
            let at = &*a.attr.add(i);
            names.push(at.name as *const c_char);
            has_leaves.push(at.n > 0);
            is_array.push(at.array);
        }
        let mut text = ptr::null();
        let ok = sift_flip7_jsonb_shred_row_fill(SiftFlip7JsonbShredRowFillArgs {
            sh_p: a.sh.cast(),
            mcxt,
            natts: a.natts,
            names: names.as_ptr(),
            has_leaves: has_leaves.as_ptr(),
            is_array: is_array.as_ptr(),
            values,
            isnull,
            rc: rc.cast(),
            text_out: &mut text,
        });
        if !ok {
            return false;
        }
        let row_ref = &mut *row;
        let first_s = sift_pg_base::guard::opt_slice(first, natts_u + 1);
        let isnull_s = sift_pg_base::guard::opt_slice(isnull, natts_u);
        for i in 1..=natts_u {
            let at = &*a.attr.add(i);
            let base_slot = (first_s[i] + at.base) as usize;
            for l in 0..(at.n as usize) {
                let lf = &*at.leaf.add(l);
                match lf.kind {
                    LeafKind::RootCol => {
                        let mut ci = SpecColInfo::default();
                        sift_flip7_jsonb_spec_col(a.spec.cast(), lf.col, &mut ci);
                        set_value(
                            &mut *row_ref.val.add(base_slot + l),
                            a.sh,
                            mcxt,
                            text,
                            lf.col,
                            ci.shred_type,
                            0,
                        );
                    }
                    LeafKind::Group => {
                        let mut n = 0u32;
                        let mut lstate = 0u8;
                        let mut ltag = 0u8;
                        sift_flip7_jsonb_doc_group_info(
                            a.sh.cast(),
                            lf.group,
                            &mut n,
                            &mut lstate,
                            &mut ltag,
                        );
                        let gv = &mut *row_ref.val.add(base_slot + l);
                        *gv = SiftColValue::zero();
                        if lstate != SIFT_SHRED_VALUE {
                            gv.isnull = true;
                            gv.overflow = lstate == SIFT_SHRED_OVERFLOW;
                            gv.tag = ltag;
                            if gv.overflow {
                                keep_payload(gv, a.sh, mcxt, -(1 + lf.group), 0);
                            }
                            continue;
                        }
                        gv.v.i = n as i64;
                        for child_idx in (l + 1)..(at.n as usize) {
                            let cl = &*at.leaf.add(child_idx);
                            if cl.def.parent != (l as i16) {
                                break;
                            }
                            let alloc_n = (n as usize).max(1);
                            let e_ptr = host_alloc_in(
                                mcxt,
                                alloc_n * size_of::<SiftColValue>(),
                                align_of::<SiftColValue>(),
                                true,
                            )
                            .cast::<SiftColValue>();
                            if !e_ptr.is_null() {
                                let mut ci = SpecColInfo::default();
                                if cl.kind != LeafKind::MapKey {
                                    sift_flip7_jsonb_spec_col(a.spec.cast(), cl.col, &mut ci);
                                }
                                for (k, slot_v) in
                                    sift_pg_base::guard::opt_slice_mut(e_ptr, n as usize)
                                        .iter_mut()
                                        .enumerate()
                                {
                                    if cl.kind == LeafKind::MapKey {
                                        *slot_v = SiftColValue::zero();
                                        let mut klen = 0u32;
                                        let ks = sift_flip7_jsonb_doc_group_key(
                                            a.sh.cast(),
                                            lf.group,
                                            k as u32,
                                            &mut klen,
                                        );
                                        if ks.is_null() {
                                            slot_v.isnull = true;
                                            slot_v.overflow = true;
                                        } else {
                                            slot_v.v.s = ks;
                                            slot_v.len = klen;
                                        }
                                    } else {
                                        set_value(
                                            slot_v,
                                            a.sh,
                                            mcxt,
                                            text,
                                            cl.col,
                                            ci.shred_type,
                                            k as u32,
                                        );
                                    }
                                }
                            }
                            *row_ref.elem.add(base_slot + child_idx) = e_ptr;
                        }
                    }
                    LeafKind::Present => {
                        let v = &mut *row_ref.val.add(base_slot + l);
                        *v = SiftColValue::zero();
                        v.isnull = isnull_s[i - 1];
                        v.v.i = 1;
                    }
                    LeafKind::ChildCol | LeafKind::MapKey => {}
                }
            }
        }
        let _ = SIFT_SHRED_NO_KEY;
        true
    }
}
pub unsafe fn sift_rs_col_shred_index_paths(
    index: *const sift_abi::HostRel,
    desc_out: *mut *const sift_abi::PgTupleDesc,
    natts_out: *mut c_int,
) -> *const c_char {
    unsafe {
        let paths = sift_col_options_paths(index.cast_mut().cast());
        if paths.is_null() {
            return ptr::null();
        }
        if *paths == 0 {
            return ptr::null();
        }
        *desc_out = sift_flip7_jsonb_index_desc(index, natts_out);
        paths
    }
}

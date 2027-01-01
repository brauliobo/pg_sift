use crate::col::am::tramps_c::sift_col_options_paths;
use crate::col::shred::abi::{
    SIFT_SHRED_ABSENT, SIFT_SHRED_ASTEXT, SIFT_SHRED_BOOL, SIFT_SHRED_FLOAT4, SIFT_SHRED_FLOAT8, SIFT_SHRED_INT2,
    SIFT_SHRED_INT4, SIFT_SHRED_MAP, SIFT_SHRED_NO_KEY, SIFT_SHRED_NULL, SIFT_SHRED_OVERFLOW, SIFT_SHRED_TEXT,
    SIFT_SHRED_VALUE,
};
use crate::root::col::abi::{
    SIFT_COLD_ASTEXT, SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_BOOL, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_TEXT,
    SiftColDef, SiftColRow, SiftColValue,
};
use crate::root::host_alloc_in;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::HostMemCtx;
use sift_pg_base::pg::{McxtOps, McxtRef};
pub use sift_pg_col::host::types::SiftColShredAdapter;
use sift_pg_col::host::types::{LeafKind, ShredAttr, ShredLeaf};
use sift_pg_col::shred::abi::CSiftShred;
#[cfg(feature = "testing")]
use sift_pg_col::test::gucs::SIFT_TEST_COL_NO_PRESENT;
use sift_pg_table::host_helpers::host_strdup_bytes;
unsafe fn sift_shred_reset_keys(sh: *mut c_void) {
    unsafe { crate::col::shred::exports::sift_shred_reset_keys(sh.cast()) }
}
use crate::col::shred::host::{
    sift_flip7_jsonb_desc_attr_info, sift_flip7_jsonb_index_desc, sift_flip7_jsonb_present_mask,
    sift_flip7_jsonb_shred_ensure, sift_flip7_jsonb_shred_row_fill, sift_flip7_jsonb_spec_parse,
};
trait AdapterEntries {
    /// The attributes of the relation, after an unused entry 0.
    fn attrs(&self) -> &[ShredAttr];
    fn attrs_mut(&mut self) -> &mut [ShredAttr];
}
impl AdapterEntries for SiftColShredAdapter {
    fn attrs(&self) -> &[ShredAttr] {
        // SAFETY: the adapter is made with `natts + 1` entries, which live as long as it does.
        unsafe { sift_pg_base::guard::opt_slice(self.attr, self.natts.max(0) as usize + 1) }
    }
    fn attrs_mut(&mut self) -> &mut [ShredAttr] {
        // SAFETY: as in `attrs`, and the adapter is borrowed for writing.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.attr, self.natts.max(0) as usize + 1) }
    }
}
trait AttrEntries {
    fn leaves(&self) -> &[ShredLeaf];
    /// The name of an attribute that can be shredded, empty for the others.
    fn name_bytes(&self) -> &[u8];
}
impl AttrEntries for ShredAttr {
    fn leaves(&self) -> &[ShredLeaf] {
        // SAFETY: the first `n` leaves were added one by one.
        unsafe { sift_pg_base::guard::opt_slice(self.leaf, self.n.max(0) as usize) }
    }
    fn name_bytes(&self) -> &[u8] {
        // SAFETY: null, or a string that the adapter copied.
        unsafe { sift_pg_base::cstr::cstr_bytes(self.name) }
    }
}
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
                let name_len = name_slice.iter().take_while(|&&c| c != b'[' && c != b' ').count();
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
fn attr_of(a: &SiftColShredAdapter, path: &[u8]) -> Result<usize, Vec<u8>> {
    let key = leading_key(path);
    let named = |at: &ShredAttr| !at.name.is_null() && at.name_bytes() == key.as_slice();
    a.attrs().iter().skip(1).position(named).map_or(Err(key), |at| Ok(at + 1))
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
    mcxt: &HostMemCtx,
    desc: *const sift_abi::PgTupleDesc,
    natts: c_int,
    paths: *const c_char,
    bad_key_out: *mut c_char,
    bad_key_cap: usize,
) -> Result<*mut SiftColShredAdapter, sift_host::SiftError> {
    unsafe {
        let a_ptr = crate::root::filter::host_alloc_typed::<SiftColShredAdapter>(mcxt.as_ptr(), 1, true);
        if a_ptr.is_null() {
            return Ok(ptr::null_mut());
        }
        let natts_u = natts.max(0) as usize;
        let attr_ptr = crate::root::filter::host_alloc_typed::<ShredAttr>(mcxt.as_ptr(), natts_u + 1, true);
        if attr_ptr.is_null() {
            return Ok(ptr::null_mut());
        }
        let a = &mut *a_ptr;
        a.natts = natts;
        a.mcxt = mcxt.as_ptr();
        a.attr = attr_ptr;
        for i in 1..=natts_u {
            if let Some((name, is_array)) = sift_flip7_jsonb_desc_attr_info(&*desc, i as c_int) {
                let name_bytes = name.to_bytes();
                let at = &mut *a.attr.add(i);
                at.name = host_strdup_bytes(mcxt.as_ptr(), name_bytes);
                at.attno = i as c_int;
                at.array = is_array;
            }
        }
        let cleaned = take_image_marks(mcxt.as_ptr(), paths, a.attr, natts);
        if cleaned.is_null() {
            return Ok(ptr::null_mut());
        }
        let spec = sift_flip7_jsonb_spec_parse(McxtRef::from_raw(mcxt.as_ptr()), CStr::from_ptr(cleaned))?;
        a.spec = ptr::from_ref(spec.raw).cast_mut().cast();
        let (ncols, ngroups) = (spec.cols.len(), spec.groups().len());
        if ngroups < 1 {
            return Ok(ptr::null_mut());
        }
        let per_attr = ncols + ngroups * 2 + 2;
        for i in 1..=natts_u {
            let lp = host_alloc_in(mcxt.as_ptr(), per_attr * size_of::<ShredLeaf>(), align_of::<ShredLeaf>(), true)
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
        for (c, ci) in spec.cols.iter().enumerate() {
            let c = c as c_int;
            if ci.group == 0 {
                let idx = match attr_of(a, sift_pg_base::cstr::cstr_bytes(ci.name)) {
                    Ok(i) => i,
                    Err(bad) => {
                        write_bad_key(&bad);
                        return Ok(ptr::null_mut());
                    }
                };
                let path = host_strdup_bytes(mcxt.as_ptr(), sift_pg_base::cstr::cstr_bytes(ci.name));
                let l = add_leaf(&mut *a.attr.add(idx), LeafKind::RootCol, -1, SIFT_COLK_SCALAR, path, c, 0);
                let (store, ctype) = leaf_type(ci.ty);
                l.def.store = store;
                l.def.col_type = ctype;
                if ci.ty == SIFT_SHRED_ASTEXT {
                    l.def.flags |= SIFT_COLD_ASTEXT;
                }
            }
        }
        for (g, gi) in spec.groups().iter().enumerate().skip(1) {
            let g = g as c_int;
            let idx = match attr_of(a, sift_pg_base::cstr::cstr_bytes(gi.name)) {
                Ok(i) => i,
                Err(bad) => {
                    write_bad_key(&bad);
                    return Ok(ptr::null_mut());
                }
            };
            let at = &mut *a.attr.add(idx);
            let gid = at.n as i16;
            let gname_bytes = sift_pg_base::cstr::cstr_bytes(gi.name);
            let gpath = host_strdup_bytes(mcxt.as_ptr(), gname_bytes);
            let gl = add_leaf(at, LeafKind::Group, -1, SIFT_COLK_GROUP, gpath, -1, g);
            gl.def.store = SIFT_COLS_INT;
            gl.def.col_type = SIFT_COLT_INT8;
            if gi.kind == SIFT_SHRED_MAP {
                let mut kbuf = Vec::with_capacity(gname_bytes.len() + 4);
                kbuf.extend_from_slice(gname_bytes);
                kbuf.extend_from_slice(b"#key");
                let kpath = host_strdup_bytes(mcxt.as_ptr(), &kbuf);
                let kl = add_leaf(at, LeafKind::MapKey, gid, SIFT_COLK_SCALAR, kpath, -1, g);
                kl.def.store = SIFT_COLS_STR;
                kl.def.col_type = SIFT_COLT_TEXT;
            }
            for &c in spec.group_cols(g as usize) {
                let ci = &spec.cols[c as usize];
                let cpath = host_strdup_bytes(mcxt.as_ptr(), sift_pg_base::cstr::cstr_bytes(ci.name));
                let cl = add_leaf(at, LeafKind::ChildCol, gid, SIFT_COLK_SCALAR, cpath, c, g);
                let (store, ctype) = leaf_type(ci.ty);
                cl.def.store = store;
                cl.def.col_type = ctype;
                if ci.ty == SIFT_SHRED_ASTEXT {
                    cl.def.flags |= SIFT_COLD_ASTEXT;
                }
            }
        }
        Ok(a_ptr)
    }
}
pub fn sift_rs_col_shred_add_present(a: &mut SiftColShredAdapter, present: u32) {
    let (mcxt, natts) = (a.mcxt, a.natts.max(0) as usize);
    for (i, at) in a.attrs_mut().iter_mut().enumerate().take(natts + 1).skip(1) {
        if at.n == 0 || at.array || i >= 32 || (present >> i) & 1 == 0 {
            continue;
        }
        if at.name.is_null() {
            continue;
        }
        let named = [at.name_bytes(), b"#present"].concat();
        // SAFETY: the context of the adapter lives, and the leaves have room for the marker.
        unsafe {
            let path = host_strdup_bytes(mcxt, &named);
            let l = add_leaf(at, LeafKind::Present, -1, SIFT_COLK_SCALAR, path, -1, -1);
            l.def.store = SIFT_COLS_INT;
            l.def.col_type = SIFT_COLT_BOOL;
        }
    }
}
pub fn sift_col_shred_drop_present(a: &mut SiftColShredAdapter, attno: c_int) -> bool {
    let at = &mut a.attrs_mut()[attno as usize];
    if at.leaves().last().is_none_or(|leaf| leaf.kind != LeafKind::Present) {
        return false;
    }
    at.n -= 1;
    true
}
pub unsafe fn sift_col_present_attrs(index: *const sift_abi::HostRel, which: c_int) -> u32 {
    #[cfg(feature = "testing")]
    let no_present = SIFT_TEST_COL_NO_PRESENT.load(Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let no_present = false;
    unsafe { sift_flip7_jsonb_present_mask(&*index, which, no_present) }
}
pub fn sift_col_shred_nleaves(a: &SiftColShredAdapter, attno: c_int) -> c_int {
    a.attrs()[attno as usize].n
}
pub fn sift_col_shred_leaf(a: &SiftColShredAdapter, attno: c_int, i: c_int, def: &mut SiftColDef) {
    let at = &a.attrs()[attno as usize];
    *def = at.leaves()[i as usize].def;
    if def.parent >= 0 {
        def.parent += at.base as i16;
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
        if let Some(sh) = unsafe { a.sh.cast::<CSiftShred>().as_mut() } {
            sh.enable_jsonb_payloads();
        }
    }
}
pub fn sift_col_shred_keeps_image(a: &SiftColShredAdapter, attno: c_int) -> bool {
    a.attrs()[attno as usize].image
}
pub fn sift_col_shred_set_base(a: &mut SiftColShredAdapter, attno: c_int, base: c_int) {
    a.attrs_mut()[attno as usize].base = base;
}
fn keep_payload(
    v: &mut SiftColValue,
    sh: &CSiftShred,
    cx: McxtRef<'_>,
    key: i32,
    slot: u32,
) -> Result<(), sift_host::SiftError> {
    if let Some((bytes, tag)) = sh.doc().find_pay(key, slot) {
        v.xp = cx.alloc_slice(bytes)?.as_ptr().cast();
        v.xplen = bytes.len() as u32;
        v.tag = tag;
    }
    Ok(())
}
fn set_value(
    v: &mut SiftColValue,
    sh: &CSiftShred,
    cx: McxtRef<'_>,
    text: &[u8],
    col: c_int,
    slot: u32,
) -> Result<(), sift_host::SiftError> {
    *v = SiftColValue::zero();
    let i = slot as usize;
    let column = sh.col(col as usize, i + 1);
    v.tag = column.tag[i];
    match column.state[i] {
        SIFT_SHRED_ABSENT | SIFT_SHRED_NULL => {
            v.isnull = true;
            return Ok(());
        }
        SIFT_SHRED_OVERFLOW => {
            v.isnull = true;
            v.overflow = true;
            return keep_payload(v, sh, cx, col, slot);
        }
        _ => {}
    }
    let val = column.val[i];
    unsafe {
        match sh.spec().cols[col as usize].ty {
            SIFT_SHRED_FLOAT4 | SIFT_SHRED_FLOAT8 => v.v.f = val.f,
            SIFT_SHRED_TEXT | SIFT_SHRED_ASTEXT => {
                v.v.s = if text.is_empty() { ptr::null() } else { text[val.s.off as usize..].as_ptr().cast() };
                v.len = val.s.len;
            }
            _ => v.v.i = val.i,
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_col_shred_row_rc(
    a: *mut SiftColShredAdapter,
    values: *const usize,
    isnull: *const bool,
    row: *mut SiftColRow,
    first: *const c_int,
    mcxt: &HostMemCtx,
    rc: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(a) = a.as_mut() else {
            return Ok(());
        };
        if a.sh.is_null() {
            a.sh = sift_flip7_jsonb_shred_ensure(McxtRef::from_raw(a.mcxt), &*a.spec.cast(), a.keep_payloads)?
                .into_raw()
                .cast();
        }
        let sh = &mut *a.sh.cast::<CSiftShred>();
        let cx = McxtRef::from_raw(mcxt.as_ptr());
        let natts_u = a.natts.max(0) as usize;
        let attrs = sift_pg_base::guard::opt_slice(a.attr, natts_u + 1);
        let isnull_s = sift_pg_base::guard::opt_slice(isnull, natts_u);
        let text = sift_flip7_jsonb_shred_row_fill(
            sh,
            cx,
            &attrs[1..],
            sift_pg_base::guard::opt_slice(values, natts_u),
            isnull_s,
            rc.cast::<sift_pg_col::shred::recheck::CSiftShredRecheck>().as_mut(),
        )?;
        let row_ref = &mut *row;
        let first_s = sift_pg_base::guard::opt_slice(first, natts_u + 1);
        for i in 1..=natts_u {
            let at = &*a.attr.add(i);
            let base_slot = (first_s[i] + at.base) as usize;
            for l in 0..(at.n as usize) {
                let lf = &*at.leaf.add(l);
                match lf.kind {
                    LeafKind::RootCol => {
                        set_value(&mut *row_ref.val.add(base_slot + l), sh, cx, text, lf.col, 0)?;
                    }
                    LeafKind::Group => {
                        let group = sh.group(lf.group as usize);
                        let n = group.n;
                        let lstate = group.lstate.first().copied().unwrap_or(0);
                        let ltag = group.ltag.first().copied().unwrap_or(0);
                        let gv = &mut *row_ref.val.add(base_slot + l);
                        *gv = SiftColValue::zero();
                        if lstate != SIFT_SHRED_VALUE {
                            gv.isnull = true;
                            gv.overflow = lstate == SIFT_SHRED_OVERFLOW;
                            gv.tag = ltag;
                            if gv.overflow {
                                keep_payload(gv, sh, cx, -(1 + lf.group), 0)?;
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
                                mcxt.as_ptr(),
                                alloc_n * size_of::<SiftColValue>(),
                                align_of::<SiftColValue>(),
                                true,
                            )
                            .cast::<SiftColValue>();
                            if !e_ptr.is_null() {
                                for (k, slot_v) in
                                    sift_pg_base::guard::opt_slice_mut(e_ptr, n as usize).iter_mut().enumerate()
                                {
                                    if cl.kind == LeafKind::MapKey {
                                        *slot_v = SiftColValue::zero();
                                        if let Some(bytes) = group.keyids.get(k).and_then(|&id| sh.dict_key(id)) {
                                            slot_v.v.s = bytes.as_ptr().cast();
                                            slot_v.len = bytes.len() as u32;
                                        } else {
                                            slot_v.isnull = true;
                                            slot_v.overflow = true;
                                        }
                                    } else {
                                        set_value(slot_v, sh, cx, text, cl.col, k as u32)?;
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
        Ok(())
    }
}
pub unsafe fn sift_rs_col_shred_index_paths(
    index: *const sift_abi::HostRel,
    desc_out: *mut *const sift_abi::PgTupleDesc,
    natts_out: *mut c_int,
) -> *const c_char {
    unsafe {
        let paths = sift_col_options_paths(crate::ffi_ptr(index));
        if paths.is_null() {
            return ptr::null();
        }
        if *paths == 0 {
            return ptr::null();
        }
        let (desc, natts) = sift_flip7_jsonb_index_desc(&*index);
        *desc_out = desc;
        sift_pg_base::guard::write_opt(natts_out, natts);
        paths
    }
}

use super::cstr_or_empty;
use crate::c::sift_host_alloc;
use crate::guard::opt_slice;
use core::ffi::{c_char, c_int};
use sift_abi::HostMemCtx;
use sift_col_am::col_names_orch::{
    ConnItem, ListLookupItem, NameChange, ScopeItem, ScopeRelRef, rewrite_connect,
    rewrite_list_lookup, rewrite_pairs, rewrite_scope,
};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CNameChange {
    pub kind: c_int,
    pub relid: u32,
    pub from_schema: *const c_char,
    pub from: *const c_char,
    pub to_schema: *const c_char,
    pub to: *const c_char,
}
#[derive(Copy, Clone, Debug)]
pub struct CConnItem {
    pub fk: *const c_char,
    pub parent_schema: *const c_char,
    pub parent_table: *const c_char,
    pub parent_key: *const c_char,
}
#[derive(Copy, Clone, Debug)]
pub struct CScopeRel {
    pub schema: *const c_char,
    pub name: *const c_char,
    pub a: *const c_char,
    pub b: *const c_char,
    pub index_name: *const c_char,
}
#[derive(Copy, Clone, Debug)]
pub struct CScopeItem {
    pub key_name: *const c_char,
    pub fk: *const c_char,
    pub rel: CScopeRel,
    pub has_joined: bool,
    pub joined: CScopeRel,
    pub via: CScopeRel,
    pub cols: *const *const c_char,
    pub ncols: c_int,
    pub max_multiplicity: f64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CListLookupItem {
    pub list_path: *const c_char,
    pub fk: *const c_char,
    pub schema0: *const c_char,
    pub rel0: *const c_char,
    pub entity_pk: *const c_char,
    pub entity_attr: *const c_char,
    pub schema1: *const c_char,
    pub rel1: *const c_char,
    pub lk_attr: *const c_char,
    pub key0: *const c_char,
    pub key1: *const c_char,
    pub raw0: *const c_char,
    pub raw1: *const c_char,
    pub out0: *const c_char,
    pub out1: *const c_char,
    pub where_sql: *const c_char,
    pub bypass: *const c_char,
}
pub type NamesQuoteCb = unsafe fn(*const c_char) -> *const c_char;
pub type NamesResolveOidCb = unsafe fn(u32, *const c_char, *const c_char) -> u32;
pub type NamesOptCb =
    unsafe fn(*const c_char, *const c_char, *const c_char, *const c_char) -> *const c_char;
pub type NamesExprCb = unsafe fn(*const c_char, *const c_char, *const c_char) -> *const c_char;
unsafe fn opt_str(p: *const c_char) -> Option<String> {
    if p.is_null() {
        None
    } else {
        Some(unsafe { cstr_or_empty(p) }.to_owned())
    }
}
fn to_scope_rel(r: &CScopeRel) -> ScopeRelRef {
    unsafe {
        ScopeRelRef {
            schema: opt_str(r.schema),
            name: cstr_or_empty(r.name).to_owned(),
            a: cstr_or_empty(r.a).to_owned(),
            b: opt_str(r.b),
            index_name: opt_str(r.index_name),
        }
    }
}
fn to_pg_cstr(mcxt: *mut HostMemCtx, s: Option<String>) -> *mut c_char {
    unsafe {
        let Some(text) = s else {
            return core::ptr::null_mut();
        };
        let bytes = text.as_bytes();
        let mut eb = sift_abi::SiftErrBuf::default();
        let dst = sift_host_alloc(
            mcxt,
            core::ptr::null_mut(),
            bytes.len() + 1,
            1,
            false,
            &mut eb,
        )
        .cast::<u8>();
        if dst.is_null() {
            return core::ptr::null_mut();
        }
        sift_pg_base::guard::write_cstr(dst, bytes.as_ref());
        dst.cast::<c_char>()
    }
}
fn make_c_quote(cb: NamesQuoteCb) -> impl FnMut(&str) -> String {
    unsafe {
        move |ident: &str| {
            let mut buf = ident.as_bytes().to_vec();
            buf.push(0);
            let q = cb(buf.as_ptr().cast::<c_char>());
            cstr_or_empty(q).to_owned()
        }
    }
}
fn make_c_resolve(host: u32, cb: NamesResolveOidCb) -> impl FnMut(Option<&str>, &str) -> u32 {
    move |schema: Option<&str>, name: &str| {
        let mut nb = name.as_bytes().to_vec();
        nb.push(0);
        let sb = schema.map(|s| {
            let mut v = s.as_bytes().to_vec();
            v.push(0);
            v
        });
        let sp = sb
            .as_ref()
            .map_or(core::ptr::null(), |v| v.as_ptr().cast::<c_char>());
        unsafe { cb(host, sp, nb.as_ptr().cast::<c_char>()) }
    }
}
fn to_nc<'a>(c: &'a CNameChange) -> NameChange<'a> {
    unsafe {
        NameChange {
            kind: c.kind,
            relid: c.relid,
            from_schema: cstr_or_empty(c.from_schema),
            from: cstr_or_empty(c.from),
            to_schema: cstr_or_empty(c.to_schema),
            to: cstr_or_empty(c.to),
        }
    }
}
#[derive(Debug)]
pub struct SiftRsNamesRewriteConnectArgs<'a0> {
    pub mcxt: *mut HostMemCtx,
    pub automatic: bool,
    pub items: &'a0 [CConnItem],
    pub host: u32,
    pub now_schema: *const c_char,
    pub c: *const CNameChange,
    pub resolve_cb: NamesResolveOidCb,
    pub quote_cb: NamesQuoteCb,
}
pub unsafe fn sift_rs_names_rewrite_connect(
    SiftRsNamesRewriteConnectArgs {
        mcxt,
        automatic,
        items,
        host,
        now_schema,
        c,
        resolve_cb,
        quote_cb,
    }: SiftRsNamesRewriteConnectArgs<'_>,
) -> *mut c_char {
    unsafe {
        let (sl, now, nc) = (items, cstr_or_empty(now_schema), to_nc(&*c));
        let mut vec: Vec<ConnItem> = sl
            .iter()
            .map(|it| ConnItem {
                fk: cstr_or_empty(it.fk).to_owned(),
                parent_schema: opt_str(it.parent_schema),
                parent_table: cstr_or_empty(it.parent_table).to_owned(),
                parent_key: cstr_or_empty(it.parent_key).to_owned(),
            })
            .collect();
        let mut res = make_c_resolve(host, resolve_cb);
        let mut q = make_c_quote(quote_cb);
        to_pg_cstr(
            mcxt,
            rewrite_connect(automatic, &mut vec, host, now, &nc, &mut res, &mut q),
        )
    }
}
pub unsafe fn sift_rs_names_rewrite_scope(
    mcxt: *mut HostMemCtx,
    items: &[CScopeItem],
    host: u32,
    now_schema: *const c_char,
    c: *const CNameChange,
    resolve_cb: NamesResolveOidCb,
    quote_cb: NamesQuoteCb,
) -> *mut c_char {
    unsafe {
        let (sl, now, nc) = (items, cstr_or_empty(now_schema), to_nc(&*c));
        let mut vec: Vec<ScopeItem> = sl
            .iter()
            .map(|it| {
                let csl = opt_slice(it.cols, it.ncols.max(0) as usize);
                ScopeItem {
                    key_name: cstr_or_empty(it.key_name).to_owned(),
                    fk: cstr_or_empty(it.fk).to_owned(),
                    rel: to_scope_rel(&it.rel),
                    joined: it.has_joined.then(|| to_scope_rel(&it.joined)),
                    via: it.has_joined.then(|| to_scope_rel(&it.via)),
                    cols: csl.iter().map(|&p| cstr_or_empty(p).to_owned()).collect(),
                    max_multiplicity: it.max_multiplicity,
                }
            })
            .collect();
        let mut res = make_c_resolve(host, resolve_cb);
        let mut q = make_c_quote(quote_cb);
        to_pg_cstr(
            mcxt,
            rewrite_scope(&mut vec, host, now, &nc, &mut res, &mut q),
        )
    }
}
#[derive(Debug)]
pub struct SiftRsNamesRewritePairsArgs<'a0, 'a1, 'a2> {
    pub mcxt: *mut HostMemCtx,
    pub rel: &'a0 CScopeRel,
    pub has_joined: bool,
    pub joined: &'a1 CScopeRel,
    pub via: &'a2 CScopeRel,
    pub host: u32,
    pub now_schema: *const c_char,
    pub c: *const CNameChange,
    pub resolve_cb: NamesResolveOidCb,
    pub quote_cb: NamesQuoteCb,
}
pub unsafe fn sift_rs_names_rewrite_pairs(
    SiftRsNamesRewritePairsArgs {
        mcxt,
        rel,
        has_joined,
        joined,
        via,
        host,
        now_schema,
        c,
        resolve_cb,
        quote_cb,
    }: SiftRsNamesRewritePairsArgs<'_, '_, '_>,
) -> *mut c_char {
    let (mut r, mut j, mut v, now, nc) = unsafe {
        (
            to_scope_rel(&*rel),
            has_joined.then(|| to_scope_rel(&*joined)),
            has_joined.then(|| to_scope_rel(&*via)),
            cstr_or_empty(now_schema),
            to_nc(&*c),
        )
    };
    let mut res = make_c_resolve(host, resolve_cb);
    let mut q = make_c_quote(quote_cb);
    to_pg_cstr(
        mcxt,
        rewrite_pairs(&mut r, &mut j, &mut v, host, now, &nc, &mut res, &mut q),
    )
}
#[derive(Debug)]
pub struct SiftRsNamesRewriteListLookupArgs {
    pub mcxt: *mut HostMemCtx,
    pub item: *const CListLookupItem,
    pub host: u32,
    pub now_schema: *const c_char,
    pub c: *const CNameChange,
    pub resolve_cb: NamesResolveOidCb,
    pub quote_cb: NamesQuoteCb,
    pub opt_cb: NamesOptCb,
    pub expr_cb: NamesExprCb,
}
pub unsafe fn sift_rs_names_rewrite_list_lookup(
    SiftRsNamesRewriteListLookupArgs {
        mcxt,
        item,
        host,
        now_schema,
        c,
        resolve_cb,
        quote_cb,
        opt_cb,
        expr_cb,
    }: SiftRsNamesRewriteListLookupArgs,
) -> *mut c_char {
    unsafe {
        let (it, now, nc) = (&*item, cstr_or_empty(now_schema), to_nc(&*c));
        let mut d = ListLookupItem {
            list_path: cstr_or_empty(it.list_path).to_owned(),
            fk: cstr_or_empty(it.fk).to_owned(),
            schema0: opt_str(it.schema0),
            rel0: cstr_or_empty(it.rel0).to_owned(),
            entity_pk: cstr_or_empty(it.entity_pk).to_owned(),
            entity_attr: cstr_or_empty(it.entity_attr).to_owned(),
            schema1: opt_str(it.schema1),
            rel1: cstr_or_empty(it.rel1).to_owned(),
            lk_attr: cstr_or_empty(it.lk_attr).to_owned(),
            key: [opt_str(it.key0), opt_str(it.key1)],
            raw: [opt_str(it.raw0), opt_str(it.raw1)],
            out: [opt_str(it.out0), opt_str(it.out1)],
            where_sql: opt_str(it.where_sql),
            bypass: opt_str(it.bypass),
        };
        let mut res = make_c_resolve(host, resolve_cb);
        let mut q = make_c_quote(quote_cb);
        let mut opt_rw = |lp: &str, from: &str, to: &str| {
            let mut lb = lp.as_bytes().to_vec();
            lb.push(0);
            let mut fb = from.as_bytes().to_vec();
            fb.push(0);
            let mut tb = to.as_bytes().to_vec();
            tb.push(0);
            let p = opt_cb(
                c"paths".as_ptr(),
                lb.as_ptr().cast::<c_char>(),
                fb.as_ptr().cast::<c_char>(),
                tb.as_ptr().cast::<c_char>(),
            );
            opt_str(p)
        };
        let mut expr_rw = |w: &str, from: &str, to: &str| {
            let mut wb = w.as_bytes().to_vec();
            wb.push(0);
            let mut fb = from.as_bytes().to_vec();
            fb.push(0);
            let mut tb = to.as_bytes().to_vec();
            tb.push(0);
            let p = expr_cb(
                wb.as_ptr().cast::<c_char>(),
                fb.as_ptr().cast::<c_char>(),
                tb.as_ptr().cast::<c_char>(),
            );
            cstr_or_empty(p).to_owned()
        };
        to_pg_cstr(
            mcxt,
            rewrite_list_lookup(
                &mut d,
                host,
                now,
                &nc,
                &mut res,
                &mut q,
                &mut opt_rw,
                &mut expr_rw,
            ),
        )
    }
}

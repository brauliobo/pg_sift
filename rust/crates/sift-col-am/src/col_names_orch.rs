//! Pure-Rust structured reference option rewriting (`connect`, `scope`, `pairs`, `list_lookup`)
//! for `src/col/flip7_col_names_hooks.c`.

use core::fmt::Write;

pub const NAME_COLUMN: i32 = 0;
pub const NAME_TABLE: i32 = 1;
pub const NAME_INDEX: i32 = 2;
pub const NAME_SCHEMA: i32 = 3;

#[derive(Copy, Clone, Debug)]
pub struct NameChange<'a> {
    pub kind: i32,
    pub relid: u32,
    pub from_schema: &'a str,
    pub from: &'a str,
    pub to_schema: &'a str,
    pub to: &'a str,
}

#[derive(Clone, Debug, Default)]
pub struct ScopeRelRef {
    pub schema: Option<String>,
    pub name: String,
    pub a: String,
    pub b: Option<String>,
    pub index_name: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ConnItem {
    pub fk: String,
    pub parent_schema: Option<String>,
    pub parent_table: String,
    pub parent_key: String,
}

#[derive(Clone, Debug)]
pub struct ScopeItem {
    pub key_name: String,
    pub fk: String,
    pub rel: ScopeRelRef,
    pub joined: Option<ScopeRelRef>,
    pub via: Option<ScopeRelRef>,
    pub cols: Vec<String>,
    pub max_multiplicity: f64,
}

#[derive(Clone, Debug)]
pub struct ListLookupItem {
    pub list_path: String,
    pub fk: String,
    pub schema0: Option<String>,
    pub rel0: String,
    pub entity_pk: String,
    pub entity_attr: String,
    pub schema1: Option<String>,
    pub rel1: String,
    pub lk_attr: String,
    pub key: [Option<String>; 2],
    pub raw: [Option<String>; 2],
    pub out: [Option<String>; 2],
    pub where_sql: Option<String>,
    pub bypass: Option<String>,
}

#[inline]
pub fn follow_host(c: &NameChange<'_>, host: u32, col: &mut String) -> bool {
    if c.kind != NAME_COLUMN || host != c.relid || col != c.from {
        return false;
    }
    col.clear();
    col.push_str(c.to);
    true
}

#[allow(clippy::too_many_arguments)]
pub fn follow_ref(
    c: &NameChange<'_>,
    host: u32,
    now_schema: &str,
    resolve_oid: &mut impl FnMut(Option<&str>, &str) -> u32,
    schema: &mut Option<String>,
    name: &mut String,
    cols: &mut [&mut String],
    index_name: Option<&mut Option<String>>,
) -> bool {
    if c.kind == NAME_SCHEMA {
        if schema.as_deref() != Some(c.from_schema) {
            return false;
        }
        *schema = Some(c.to_schema.to_owned());
        return true;
    }
    if c.kind == NAME_TABLE {
        let was = if host == c.relid {
            c.from_schema
        } else {
            now_schema
        };
        let eff_schema = schema.as_deref().unwrap_or(was);
        if eff_schema == c.from_schema && name == c.from {
            name.clear();
            name.push_str(c.to);
            if schema.is_some() || c.to_schema != now_schema {
                *schema = Some(c.to_schema.to_owned());
            }
            return true;
        }
        if schema.is_none() && was != now_schema {
            *schema = Some(was.to_owned());
            return true;
        }
        return false;
    }
    if resolve_oid(schema.as_deref(), name) != c.relid {
        return false;
    }
    if c.kind == NAME_INDEX {
        if let Some(Some(iname)) = index_name
            && iname == c.from
        {
            iname.clear();
            iname.push_str(c.to);
            return true;
        }
        return false;
    }
    let mut changed = false;
    if c.kind == NAME_COLUMN {
        for col in cols.iter_mut() {
            if col.as_str() == c.from {
                col.clear();
                col.push_str(c.to);
                changed = true;
            }
        }
    }
    changed
}

fn follow_scope_rel(
    c: &NameChange<'_>,
    host: u32,
    now_schema: &str,
    resolve_oid: &mut impl FnMut(Option<&str>, &str) -> u32,
    r: &mut ScopeRelRef,
) -> bool {
    match &mut r.b {
        Some(b) => {
            let mut cols = [&mut r.a, b];
            follow_ref(
                c,
                host,
                now_schema,
                resolve_oid,
                &mut r.schema,
                &mut r.name,
                &mut cols,
                Some(&mut r.index_name),
            )
        }
        None => {
            let mut cols = [&mut r.a];
            follow_ref(
                c,
                host,
                now_schema,
                resolve_oid,
                &mut r.schema,
                &mut r.name,
                &mut cols,
                Some(&mut r.index_name),
            )
        }
    }
}

fn put_ref(
    out: &mut String,
    quote: &mut impl FnMut(&str) -> String,
    schema: Option<&str>,
    name: &str,
    a: &str,
    b: Option<&str>,
) {
    if let Some(sc) = schema {
        out.push_str(&quote(sc));
        out.push('.');
    }
    out.push_str(&quote(name));
    out.push('(');
    out.push_str(&quote(a));
    if let Some(bv) = b {
        out.push_str(", ");
        out.push_str(&quote(bv));
    }
    out.push(')');
}

fn put_scope_rel(out: &mut String, quote: &mut impl FnMut(&str) -> String, r: &ScopeRelRef) {
    put_ref(
        out,
        quote,
        r.schema.as_deref(),
        &r.name,
        &r.a,
        r.b.as_deref(),
    );
    if let Some(ix) = &r.index_name {
        out.push_str(" using ");
        out.push_str(&quote(ix));
    }
}

/// Rewrites a parsed `connect` option spec; returns `None` when nothing changed.
pub fn rewrite_connect(
    automatic: bool,
    items: &mut [ConnItem],
    host: u32,
    now_schema: &str,
    c: &NameChange<'_>,
    resolve_oid: &mut impl FnMut(Option<&str>, &str) -> u32,
    quote: &mut impl FnMut(&str) -> String,
) -> Option<String> {
    let mut out = String::new();
    let mut changed = false;
    if automatic {
        out.push_str("auto: ");
    }
    for (i, s) in items.iter_mut().enumerate() {
        changed |= follow_host(c, host, &mut s.fk);
        let mut keys = [&mut s.parent_key];
        changed |= follow_ref(
            c,
            host,
            now_schema,
            resolve_oid,
            &mut s.parent_schema,
            &mut s.parent_table,
            &mut keys,
            None,
        );
        if i > 0 {
            out.push_str("; ");
        }
        out.push_str(&quote(&s.fk));
        out.push_str(" -> ");
        put_ref(
            &mut out,
            quote,
            s.parent_schema.as_deref(),
            &s.parent_table,
            &s.parent_key,
            None,
        );
    }
    changed.then_some(out)
}

/// Rewrites a parsed `scope` option spec; returns `None` when nothing changed.
pub fn rewrite_scope(
    items: &mut [ScopeItem],
    host: u32,
    now_schema: &str,
    c: &NameChange<'_>,
    resolve_oid: &mut impl FnMut(Option<&str>, &str) -> u32,
    quote: &mut impl FnMut(&str) -> String,
) -> Option<String> {
    let mut out = String::new();
    let mut changed = false;
    for (i, s) in items.iter_mut().enumerate() {
        changed |= follow_host(c, host, &mut s.fk);
        changed |= follow_scope_rel(c, host, now_schema, resolve_oid, &mut s.rel);
        if let (Some(j), Some(v)) = (&mut s.joined, &mut s.via) {
            changed |= follow_scope_rel(c, host, now_schema, resolve_oid, j);
            changed |= follow_scope_rel(c, host, now_schema, resolve_oid, v);
        }
        for col in &mut s.cols {
            changed |= follow_host(c, host, col);
        }
        if i > 0 {
            out.push_str("; ");
        }
        out.push_str(&quote(&s.key_name));
        out.push_str(": ");
        out.push_str(&quote(&s.fk));
        out.push_str(" -> ");
        put_scope_rel(&mut out, quote, &s.rel);
        if let (Some(j), Some(v)) = (&s.joined, &s.via) {
            out.push_str(" | ");
            put_scope_rel(&mut out, quote, j);
            out.push_str(" via ");
            put_scope_rel(&mut out, quote, v);
        }
        if !s.cols.is_empty() {
            out.push_str(" cols(");
            for (ci, col) in s.cols.iter().enumerate() {
                if ci > 0 {
                    out.push_str(", ");
                }
                out.push_str(&quote(col));
            }
            out.push(')');
        }
        if s.max_multiplicity > 0.0 {
            let _ = write!(out, " max_multiplicity({})", s.max_multiplicity);
        }
    }
    changed.then_some(out)
}

/// Rewrites a parsed `pairs` option spec; returns `None` when nothing changed.
pub fn rewrite_pairs(
    rel: &mut ScopeRelRef,
    joined: &mut Option<ScopeRelRef>,
    via: &mut Option<ScopeRelRef>,
    host: u32,
    now_schema: &str,
    c: &NameChange<'_>,
    resolve_oid: &mut impl FnMut(Option<&str>, &str) -> u32,
    quote: &mut impl FnMut(&str) -> String,
) -> Option<String> {
    let mut changed = follow_scope_rel(c, host, now_schema, resolve_oid, rel);
    if let (Some(j), Some(v)) = (joined.as_mut(), via.as_mut()) {
        changed |= follow_scope_rel(c, host, now_schema, resolve_oid, j);
        changed |= follow_scope_rel(c, host, now_schema, resolve_oid, v);
    }
    if !changed {
        return None;
    }
    let mut out = String::new();
    put_scope_rel(&mut out, quote, rel);
    if let (Some(j), Some(v)) = (joined.as_ref(), via.as_ref()) {
        out.push_str(" | ");
        put_scope_rel(&mut out, quote, j);
        out.push_str(" via ");
        put_scope_rel(&mut out, quote, v);
    }
    Some(out)
}

/// Rewrites a parsed `list_lookup` option spec; returns `None` when nothing changed.
#[allow(clippy::too_many_arguments)]
pub fn rewrite_list_lookup(
    d: &mut ListLookupItem,
    host: u32,
    now_schema: &str,
    c: &NameChange<'_>,
    resolve_oid: &mut impl FnMut(Option<&str>, &str) -> u32,
    quote: &mut impl FnMut(&str) -> String,
    rewrite_paths_opt: &mut impl FnMut(&str, &str, &str) -> Option<String>,
    rewrite_expr: &mut impl FnMut(&str, &str, &str) -> String,
) -> Option<String> {
    let has_list_prefix = !d.list_path.is_empty();
    let mut changed = false;
    if has_list_prefix
        && c.kind == NAME_COLUMN
        && host == c.relid
        && let Some(lp) = rewrite_paths_opt(&d.list_path, c.from, c.to)
    {
        d.list_path = lp;
        changed = true;
    }
    changed |= follow_host(c, host, &mut d.fk);
    {
        let mut cols0 = [&mut d.entity_pk, &mut d.entity_attr];
        changed |= follow_ref(
            c,
            host,
            now_schema,
            resolve_oid,
            &mut d.schema0,
            &mut d.rel0,
            &mut cols0,
            None,
        );
    }
    {
        let mut cols1: Vec<&mut String> = Vec::with_capacity(5);
        cols1.push(&mut d.lk_attr);
        for k in &mut d.key {
            if let Some(s) = k.as_mut() {
                cols1.push(s);
            }
        }
        for o in &mut d.out {
            if let Some(s) = o.as_mut() {
                cols1.push(s);
            }
        }
        changed |= follow_ref(
            c,
            host,
            now_schema,
            resolve_oid,
            &mut d.schema1,
            &mut d.rel1,
            &mut cols1,
            None,
        );
    }
    if let Some(w) = d.where_sql.as_mut()
        && c.kind == NAME_COLUMN
        && resolve_oid(d.schema1.as_deref(), &d.rel1) == c.relid
    {
        let nw = rewrite_expr(w, c.from, c.to);
        if nw != *w {
            *w = nw;
            changed = true;
        }
    }
    if !changed {
        return None;
    }
    let mut out = String::new();
    if has_list_prefix {
        out.push_str(&d.list_path);
        out.push(':');
    }
    out.push_str(&quote(&d.fk));
    out.push_str(" -> ");
    if let Some(sc) = &d.schema0 {
        out.push_str(&quote(sc));
        out.push('.');
    }
    out.push_str(&quote(&d.rel0));
    out.push('(');
    out.push_str(&quote(&d.entity_pk));
    out.push_str(", ");
    out.push_str(&quote(&d.entity_attr));
    out.push_str(") | ");
    if let Some(sc) = &d.schema1 {
        out.push_str(&quote(sc));
        out.push('.');
    }
    out.push_str(&quote(&d.rel1));
    out.push('(');
    out.push_str(&quote(&d.lk_attr));
    for i in 0..2 {
        if let (Some(k), Some(r)) = (&d.key[i], &d.raw[i]) {
            out.push_str(", ");
            out.push_str(&quote(k));
            out.push('=');
            out.push_str(&quote(r));
        }
    }
    out.push_str(") -> (");
    if let Some(o0) = &d.out[0] {
        out.push_str(&quote(o0));
    }
    if let Some(o1) = &d.out[1] {
        out.push_str(", ");
        out.push_str(&quote(o1));
    }
    out.push(')');
    if let Some(w) = &d.where_sql {
        out.push_str(" where ");
        out.push_str(w);
    }
    if let Some(bp) = &d.bypass {
        out.push_str(" bypass ");
        out.push_str(&quote(bp));
    }
    Some(out)
}

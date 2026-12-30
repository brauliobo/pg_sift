//! Safe Rust declaration parser, schema leaf matcher, derived-list section
//! decoder/validator, and impact/build helpers (`src/col/f2/lookup/{decl.c,
//! read.c, impact.c, build.c, pg_bridge.c}`).

use crate::le;
use crate::lookup::codecs::lookup_dict_decode_validate;
use crate::lookup::{
    SIFT_DERIVED_LEAF_BASE, SIFT_DERIVED_LIST_BYPASS_ONLY, SIFT_DERIVED_LIST_HDR_BYTES,
    SIFT_DERIVED_LIST_REFS, validate_derived_list_hdr,
};
use crate::prune::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};
use crate::{range_within, rup8_u64};

/// Parsed fields of a `list_lookup` option string (`SiftListLookupDecl`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ParsedLookupDecl {
    pub list_path: String,
    pub fk: String,
    pub schema: [Option<String>; 2],
    pub relation: [String; 2],
    pub entity_pk: String,
    pub entity_attr: String,
    pub lk_attr: String,
    pub key: [Option<String>; 2],
    pub raw: [Option<String>; 2],
    pub out: [Option<String>; 2],
    pub where_tail: Option<String>,
    pub bypass: Option<String>,
}

fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0x0b)
}

fn skip_ws(s: &str) -> &str {
    let b = s.as_bytes();
    let i = b.iter().take_while(|&&c| is_ascii_ws(c)).count();
    &s[i..]
}

fn take_token<'a>(s: &'a str, tok: &str) -> Option<&'a str> {
    let s = skip_ws(s);
    if !s.starts_with(tok) {
        return None;
    }
    let rest = &s[tok.len()..];
    if tok
        .as_bytes()
        .first()
        .is_some_and(|&b| b.is_ascii_alphabetic())
        && !rest.as_bytes().first().is_some_and(|&b| is_ascii_ws(b))
    {
        return None;
    }
    Some(skip_ws(rest))
}

/// Parses one identifier matching `sift_ident_take` (`col/api/ident.h`).
/// Returns `Ok((ident, rest))` or `Err(is_unclosed_quote)`.
pub(crate) fn take_ident<'a>(s: &'a str, stops: &str) -> Result<(String, &'a str), bool> {
    let s = skip_ws(s);
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return Ok((String::new(), s));
    }
    if bytes[0] == b'"' {
        let mut out = String::new();
        let mut rest = &s[1..];
        while let Some(ch) = rest.chars().next() {
            if ch == '"' {
                if let Some(after) = rest.strip_prefix("\"\"") {
                    out.push('"');
                    rest = after;
                    continue;
                }
                return Ok((out, &rest[1..]));
            }
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
        return Err(true);
    }
    let end = bytes
        .iter()
        .take_while(|b| !stops.as_bytes().contains(b))
        .count();
    let trimmed = s[..end].trim_end_matches(|c: char| is_ascii_ws(c as u8));
    Ok((trimmed.to_string(), &s[end..]))
}

/// Checks whether `s` is a valid trailing `bypass <ident>` suffix (`bypass_suffix` in `decl.c`).
pub fn is_bypass_suffix(s: &str) -> bool {
    if !s.starts_with("bypass") {
        return false;
    }
    let after = &s[6..];
    if !after.as_bytes().first().is_some_and(|&b| is_ascii_ws(b)) {
        return false;
    }
    let p = skip_ws(after);
    let b = p.as_bytes();
    if b.is_empty() {
        return false;
    }
    let end = if b[0] == b'"' {
        let mut rest = &b[1..];
        let mut closed = false;
        while let Some((&ch, tail)) = rest.split_first() {
            if ch == b'"' {
                if let Some(after) = tail.strip_prefix(b"\"") {
                    rest = after;
                    continue;
                }
                rest = tail;
                closed = true;
                break;
            }
            rest = tail;
        }
        if !closed {
            return false;
        }
        b.len() - rest.len()
    } else {
        b.iter().take_while(|&&c| !is_ascii_ws(c)).count()
    };
    if end == 0 {
        return false;
    }
    skip_ws(&p[end..]).is_empty()
}

/// Error returned by [`parse_lookup_decl`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LookupDeclErr {
    UnclosedQuote,
    Expected(&'static str),
}

fn need_ident<'a>(p: &'a str, stops: &str) -> Result<(String, &'a str), LookupDeclErr> {
    let (id, rest) = take_ident(p, stops).map_err(|_| LookupDeclErr::UnclosedQuote)?;
    if id.is_empty() {
        return Err(LookupDeclErr::Expected("a name"));
    }
    Ok((id, rest))
}

fn need_tok<'a>(p: &'a str, tok: &'static str) -> Result<&'a str, LookupDeclErr> {
    take_token(p, tok).ok_or(LookupDeclErr::Expected(tok))
}

fn parse_rel(p: &str) -> Result<(Option<String>, String, &str), LookupDeclErr> {
    let (first, p) = need_ident(p, ".(")?;
    let (schema, rel, p) = if let Some(p2) = take_token(p, ".") {
        let (r, p3) = need_ident(p2, "(")?;
        (Some(first), r, p3)
    } else {
        (None, first, p)
    };
    let p = need_tok(p, "(")?;
    Ok((schema, rel, p))
}

/// Parses a `list_lookup` declaration string (`sift_list_lookup_parse` in `decl.c`).
///
/// When a `where` clause is present, `where_tail` receives the raw substring after
/// `where` (trimmed of leading whitespace) so PG's SQL scanner can split any trailing
/// `bypass` outside string literals and validate the WHERE expression.
pub fn parse_lookup_decl(
    input: &str,
    unnest: Option<&str>,
) -> Result<ParsedLookupDecl, LookupDeclErr> {
    let mut d = ParsedLookupDecl::default();
    let stops = if unnest.is_some() { ":-" } else { ":" };
    let (first, p) = need_ident(input, stops)?;
    let p = if let Some(p2) = take_token(p, ":") {
        d.list_path = first;
        let (fk, p3) = need_ident(p2, "-")?;
        d.fk = fk;
        p3
    } else {
        let Some(u) = unnest else {
            return Err(LookupDeclErr::Expected(":"));
        };
        d.list_path = u.to_string();
        d.fk = first;
        p
    };
    let p = need_tok(p, "->")?;
    let (s0, r0, p) = parse_rel(p)?;
    d.schema[0] = s0;
    d.relation[0] = r0;
    let (epk, p) = need_ident(p, ",")?;
    d.entity_pk = epk;
    let p = need_tok(p, ",")?;
    let (eattr, p) = need_ident(p, ")")?;
    d.entity_attr = eattr;
    let p = need_tok(p, ")")?;
    let p = need_tok(p, "|")?;
    let (s1, r1, p) = parse_rel(p)?;
    d.schema[1] = s1;
    d.relation[1] = r1;
    let (la, p) = need_ident(p, ",")?;
    d.lk_attr = la;
    let mut p = need_tok(p, ",")?;
    for i in 0..2 {
        let (k, p2) = need_ident(p, "=")?;
        d.key[i] = Some(k);
        let p2 = need_tok(p2, "=")?;
        let (raw, p3) = need_ident(p2, ",)")?;
        d.raw[i] = Some(raw);
        p = p3;
        if i == 0
            && let Some(p4) = take_token(p, ",")
        {
            p = p4;
            continue;
        }
        break;
    }
    let p = need_tok(p, ")")?;
    let p = need_tok(p, "->")?;
    let p = need_tok(p, "(")?;
    let (o0, mut p) = need_ident(p, ",)")?;
    d.out[0] = Some(o0);
    if let Some(p2) = take_token(p, ",") {
        let (o1, p3) = need_ident(p2, ")")?;
        d.out[1] = Some(o1);
        p = p3;
    }
    let mut p = need_tok(p, ")")?;
    if let Some(wt) = take_token(p, "where") {
        d.where_tail = Some(wt.to_string());
        return Ok(d);
    }
    if let Some(p2) = take_token(p, "bypass") {
        let (bp, p3) = need_ident(p2, " \t\n\r\x0c\x0b")?;
        d.bypass = Some(bp);
        p = p3;
    }
    let p = skip_ws(p);
    if !p.is_empty() {
        return Err(LookupDeclErr::Expected("the end of the declaration"));
    }
    Ok(d)
}

/// Column metadata descriptor for schema leaf matching (`leaf()` in `decl.c`).
#[derive(Copy, Clone, Debug)]
pub struct SchemaLeafMeta<'a> {
    pub parent: i32,
    pub lane: u8,
    pub derived: bool,
    pub att_name: &'a str,
    pub path: &'a str,
}

/// Matches a leaf name against schema columns (`leaf()` in `decl.c`).
pub fn match_schema_leaf(cols: &[SchemaLeafMeta<'_>], name: &str, parent: i32) -> Option<usize> {
    let parent_path = if parent >= 0 {
        cols.get(parent as usize).map_or("", |c| c.path)
    } else {
        ""
    };
    for (i, d) in cols.iter().enumerate() {
        if d.parent != parent || d.lane != 0 || d.derived {
            continue;
        }
        let mut path = name;
        if parent < 0
            && name.starts_with(d.att_name)
            && name.as_bytes().get(d.att_name.len()) == Some(&b'.')
        {
            path = &name[d.att_name.len() + 1..];
        }
        if (parent < 0 && d.path.is_empty() && d.att_name == name)
            || (!d.path.is_empty() && (d.path == path || d.path == name))
        {
            return Some(i);
        }
        if parent >= 0
            && d.path.starts_with(parent_path)
            && d.path.as_bytes().get(parent_path.len()) == Some(&b'.')
            && &d.path[parent_path.len() + 1..] == name
        {
            return Some(i);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Derived-list section prefix & dependency decoder (`src/col/f2/lookup/read.c`)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DecodedDerivedDict {
    pub n: u32,
    pub off_pos: usize,
    pub bytes_pos: usize,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DerivedPrefixErr {
    Truncated,
    InvalidHeader,
    PreaggOutOfBounds,
    InvalidPredicate,
    InvalidDict,
}

/// Validates the prefix of `SEC_DERIVED_LIST` (header, optional predicate, and 1..2 sorted dicts).
pub fn decode_derived_list_prefix(
    data: &[u8],
    full_len: u64,
    ncols: i32,
) -> Result<(u16, [DecodedDerivedDict; 2]), DerivedPrefixErr> {
    if data.len() < SIFT_DERIVED_LIST_HDR_BYTES as usize {
        return Err(DerivedPrefixErr::Truncated);
    }
    let magic = le::u32_at(data, 0);
    let version = le::u16_at(data, 4);
    let flags = le::u16_at(data, 6);
    let entity_relid = le::u32_at(data, 8);
    let entity_jrnl_oid = le::u32_at(data, 12);
    let lookup_relid = le::u32_at(data, 56);
    let lookup_jrnl_oid = le::u32_at(data, 60);
    let fk_leaf = le::i16_at(data, 104);
    let list_group1 = le::i16_at(data, 106);
    let bypass_leaf = le::i16_at(data, 108);
    let n_out = le::u16_at(data, 110);
    let raw_key_leaf = [le::i16_at(data, 112), le::i16_at(data, 114)];
    let out_attnum = [le::i16_at(data, 116), le::i16_at(data, 118)];
    let entity_pk_attnum = le::i16_at(data, 120);
    let entity_attr_attnum = le::i16_at(data, 122);
    let lk_attr_attnum = le::i16_at(data, 124);
    let lk_key_attnum0 = le::i16_at(data, 126);
    let where_off = le::u32_at(data, 132);
    let where_len = le::u32_at(data, 136);
    let dict_off = [le::u32_at(data, 140), le::u32_at(data, 144)];
    let dict_len = [le::u32_at(data, 148), le::u32_at(data, 152)];
    let preagg_off = le::u32_at(data, 156);
    let preagg_len = le::u32_at(data, 160);

    let hdr_check = crate::lookup::DerivedListHdrCheck {
        magic,
        version,
        flags,
        entity_relid,
        entity_jrnl_oid,
        lookup_relid,
        lookup_jrnl_oid,
        fk_leaf,
        list_group1,
        bypass_leaf,
        n_out,
        raw_key_leaf,
        entity_pk_attnum,
        entity_attr_attnum,
        lk_attr_attnum,
        lk_key_attnum0,
        preagg_off,
        preagg_len,
    };
    if let Err(e) = validate_derived_list_hdr(&hdr_check, full_len, ncols) {
        return Err(match e {
            crate::lookup::DerivedHdrErr::InvalidFields => DerivedPrefixErr::InvalidHeader,
            crate::lookup::DerivedHdrErr::PreaggOutOfBounds => DerivedPrefixErr::PreaggOutOfBounds,
        });
    }
    if (preagg_off as usize) > data.len() {
        return Err(DerivedPrefixErr::PreaggOutOfBounds);
    }
    let span_ok = |off: u32, len: u32, limit: u64| {
        off >= SIFT_DERIVED_LIST_HDR_BYTES && range_within(u64::from(off), u64::from(len), limit)
    };
    let mut end = u64::from(SIFT_DERIVED_LIST_HDR_BYTES);
    let poff = u64::from(preagg_off);
    if where_len != 0 {
        if !span_ok(where_off, where_len, poff)
            || data[where_off as usize..(where_off + where_len) as usize].contains(&0)
        {
            return Err(DerivedPrefixErr::InvalidPredicate);
        }
        end = u64::from(where_off) + u64::from(where_len);
    }
    let mut dicts = [DecodedDerivedDict::default(); 2];
    for i in 0..usize::from(n_out) {
        let doff = dict_off[i];
        let dlen = dict_len[i];
        if out_attnum[i] < 1
            || u64::from(doff) < end
            || !doff.is_multiple_of(4)
            || !span_ok(doff, dlen, poff)
        {
            return Err(DerivedPrefixErr::InvalidDict);
        }
        let dslice = &data[doff as usize..(doff + dlen) as usize];
        let Some((n, off_rel, str_rel)) = lookup_dict_decode_validate(dslice, true) else {
            return Err(DerivedPrefixErr::InvalidDict);
        };
        dicts[i] = DecodedDerivedDict {
            n,
            off_pos: (doff as usize) + off_rel,
            bytes_pos: (doff as usize) + str_rel,
        };
        end = u64::from(doff) + u64::from(dlen);
    }
    Ok((n_out, dicts))
}

/// Validated offsets into the legacy granule-dependency tail of `SEC_DERIVED_LIST` (`read_dependencies`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LegacyDepsLayout {
    pub has_dependent: bool,
    pub dependent_off: usize,
    pub has_refs: bool,
    pub refs_off: usize,
    pub ref_data_off: usize,
}

pub fn validate_legacy_dependencies(
    data: &[u8],
    flags: u16,
    preagg_off: u32,
    start_off: u64,
    ng: u32,
) -> Option<LegacyDepsLayout> {
    let poff = u64::from(preagg_off);
    if poff == start_off {
        return ((flags & SIFT_DERIVED_LIST_REFS) == 0).then_some(LegacyDepsLayout::default());
    }
    let dep_bytes = u64::from(ng).div_ceil(8);
    let bitmap = rup8_u64(dep_bytes);
    let dir_bytes = u64::from(ng) * 8;
    if bitmap == 0 || (flags & SIFT_DERIVED_LIST_BYPASS_ONLY) != 0 || start_off + bitmap > poff {
        return None;
    }
    let mut off = start_off;
    let dependent_off = off as usize;
    off += bitmap;
    if (flags & SIFT_DERIVED_LIST_REFS) == 0 {
        return (off == poff).then_some(LegacyDepsLayout {
            has_dependent: true,
            dependent_off,
            ..LegacyDepsLayout::default()
        });
    }
    if off + dir_bytes > poff {
        return None;
    }
    let refs_off = off as usize;
    off += dir_bytes;
    let ref_data_off = off as usize;
    let avail = poff - off;
    let mut used = 0u64;
    for g in 0..(ng as usize) {
        let ro = refs_off + g * 8;
        if ro + 8 > data.len() {
            return None;
        }
        let span_off = u64::from(le::u32_at(data, ro));
        let span_len = u64::from(le::u32_at(data, ro + 4));
        if span_len != 0 {
            if span_off != used || !range_within(used, span_len, avail) {
                return None;
            }
            used += span_len;
        }
    }
    (rup8_u64(used) == avail).then_some(LegacyDepsLayout {
        has_dependent: true,
        dependent_off,
        has_refs: true,
        refs_off,
        ref_data_off,
    })
}

/// Checks if a sorted `i64` slice overlaps `[lo, hi]` (`range_overlaps_sorted_pg`).
pub(crate) fn sorted_i64_overlaps_range(keys: &[i64], lo: i64, hi: i64) -> bool {
    if keys.is_empty() || lo > hi || keys[keys.len() - 1] < lo || keys[0] > hi {
        return false;
    }
    let idx = keys.partition_point(|&k| k < lo);
    idx < keys.len() && keys[idx] <= hi
}

/// Checks whether a base part's FK zone array is completely disjoint from sorted dirty entity IDs
/// (`sift_deps_base_part_pruned` in `pg_bridge.c`).
pub fn base_part_zones_pruned(zones: &[(u32, i64, i64)], dirty_ids: &[i64]) -> bool {
    if dirty_ids.is_empty() {
        return true;
    }
    for &(flags, zmin, zmax) in zones {
        if (flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) != 0 {
            return false;
        }
        if sorted_i64_overlaps_range(dirty_ids, zmin, zmax) {
            return false;
        }
    }
    true
}

/// Maps `SIFT_LOOKUP_IMPACT_*` bitmask to its EXPLAIN/log label (`sift_lookup_impact_label`).
pub const LOOKUP_IMPACT_UNUSED: u32 = 1 << 0;
pub const LOOKUP_IMPACT_ENTITY: u32 = 1 << 1;
pub const LOOKUP_IMPACT_MAPPING: u32 = 1 << 2;
pub const LOOKUP_IMPACT_ROUTE_ONLY: u32 = 1 << 3;

pub fn lookup_impact_label(kinds: u32) -> &'static str {
    let ent = (kinds & LOOKUP_IMPACT_ENTITY) != 0;
    let map = (kinds & LOOKUP_IMPACT_MAPPING) != 0;
    if ent && map {
        "entity+mapping"
    } else if ent {
        "entity"
    } else if map {
        "mapping"
    } else if (kinds & LOOKUP_IMPACT_ROUTE_ONLY) != 0 {
        "route-only"
    } else if (kinds & LOOKUP_IMPACT_UNUSED) != 0 {
        "unused"
    } else {
        "lookup"
    }
}

/// Maps `SiftLookupStatus` enum value to stage description (`lookup_stage` in `build.c`).
pub fn lookup_stage_name(status: i32) -> &'static str {
    match status {
        1 => "lock acquisition",
        2 => "relation and column resolution",
        3 => "predicate preparation",
        4 => "journal validation",
        5 => "snapshot acquisition",
        6 => "probe planning",
        7 => "cache initialization",
        _ => "unknown",
    }
}

/// Remaps derived leaf indices (`>= SIFT_DERIVED_LEAF_BASE`) to `ncols + (leaf - base)`
/// (`sift_derived_list_use_cubes` in `build.c`).
pub fn remap_derived_cube_leaves(dim_leaf: &mut [u16], ndims: u8, ncols: i32) {
    let base_off = ncols.max(0) as u16;
    for leaf in dim_leaf.iter_mut().take(usize::from(ndims)) {
        if *leaf >= SIFT_DERIVED_LEAF_BASE {
            *leaf = base_off.wrapping_add(*leaf - SIFT_DERIVED_LEAF_BASE);
        }
    }
}

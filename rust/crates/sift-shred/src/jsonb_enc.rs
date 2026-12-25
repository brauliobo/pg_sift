//! Pure-Rust PostgreSQL `JsonbContainer` & `Jsonb` varlena binary encoder
//! (used for exception payload capture, dynamic reconstruction, and binary fixtures).

use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_host::SiftError;

use crate::jsonb::{
    JB_CMASK, JB_FARRAY, JB_FOBJECT, JB_FSCALAR, JB_OFFSET_STRIDE, JENTRY_HAS_OFF,
    JENTRY_ISBOOL_FALSE, JENTRY_ISBOOL_TRUE, JENTRY_ISCONTAINER, JENTRY_ISNULL, JENTRY_ISNUMERIC,
    JENTRY_ISSTRING, JENTRY_OFFLENMASK, cmp_jsonb_key, intalign,
};
use crate::numeric::{encode_pg_numeric_i64, encode_pg_numeric_str};

/// Owned JSONB value tree for constructing genuine PostgreSQL binary `JsonbContainer`
/// and `Jsonb` varlena byte buffers.
#[derive(Clone, Debug, PartialEq)]
pub enum JsonbOwned {
    Null,
    Bool(bool),
    String(String),
    Int64(i64),
    Float64(f64),
    NumericStr(String),
    RawContainer(Vec<u8>),
    Array(Vec<JsonbOwned>),
    Object(Vec<(String, JsonbOwned)>),
}

impl JsonbOwned {
    /// Encodes this value into a PostgreSQL `JsonbContainer` byte vector (no outer varlena header).
    pub fn to_container_bytes(&self) -> Result<Vec<u8>, SiftError> {
        match self {
            Self::RawContainer(bytes) => Ok(bytes.clone()),
            Self::Array(elems) => encode_array_container(elems),
            Self::Object(pairs) => encode_object_container(pairs),
            scalar => encode_scalar_container(scalar),
        }
    }

    /// Encodes this value into a full PostgreSQL `Jsonb` datum with 4-byte varlena header.
    pub fn to_varlena_bytes(&self) -> Result<Vec<u8>, SiftError> {
        let body = self.to_container_bytes()?;
        let total = 4 + body.len();
        if total > PG_MAX_ALLOC_SIZE {
            return Err(SiftError::limit(
                "jsonb datum exceeds PostgreSQL 1 GB varlena limit",
                "Store smaller JSONB values.",
            ));
        }
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&((total as u32) << 2).to_le_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }
}

fn push_jentry_value(
    val: &JsonbOwned,
    jentries: &mut Vec<u32>,
    data: &mut Vec<u8>,
) -> Result<(), SiftError> {
    let start = data.len();
    let tag = match val {
        JsonbOwned::Null => JENTRY_ISNULL,
        JsonbOwned::Bool(false) => JENTRY_ISBOOL_FALSE,
        JsonbOwned::Bool(true) => JENTRY_ISBOOL_TRUE,
        JsonbOwned::String(s) => {
            data.extend_from_slice(s.as_bytes());
            JENTRY_ISSTRING
        }
        JsonbOwned::Int64(i) => {
            let pad = intalign(data.len()) - data.len();
            data.resize(data.len() + pad, 0);
            data.extend_from_slice(&encode_pg_numeric_i64(*i));
            JENTRY_ISNUMERIC
        }
        JsonbOwned::Float64(f) => {
            let pad = intalign(data.len()) - data.len();
            data.resize(data.len() + pad, 0);
            let s = format!("{f}");
            data.extend_from_slice(&encode_pg_numeric_str(&s)?);
            JENTRY_ISNUMERIC
        }
        JsonbOwned::NumericStr(s) => {
            let pad = intalign(data.len()) - data.len();
            data.resize(data.len() + pad, 0);
            data.extend_from_slice(&encode_pg_numeric_str(s)?);
            JENTRY_ISNUMERIC
        }
        JsonbOwned::RawContainer(raw) => {
            let pad = intalign(data.len()) - data.len();
            data.resize(data.len() + pad, 0);
            data.extend_from_slice(raw);
            JENTRY_ISCONTAINER
        }
        JsonbOwned::Array(_) | JsonbOwned::Object(_) => {
            let pad = intalign(data.len()) - data.len();
            data.resize(data.len() + pad, 0);
            data.extend_from_slice(&val.to_container_bytes()?);
            JENTRY_ISCONTAINER
        }
    };
    finish_jentry(
        tag,
        start,
        data.len(),
        jentries,
        "jsonb entry offset/length exceeds 28-bit JEntry limit",
        "Store smaller JSONB values.",
    )
}

fn finish_jentry(
    tag: u32,
    start: usize,
    end: usize,
    jentries: &mut Vec<u32>,
    msg: &str,
    hint: &str,
) -> Result<(), SiftError> {
    let use_off = jentries.len().is_multiple_of(JB_OFFSET_STRIDE);
    let offlen = if use_off { end } else { end - start };
    if offlen > JENTRY_OFFLENMASK as usize {
        return Err(SiftError::limit(msg, hint));
    }
    let mut je = tag | (offlen as u32);
    if use_off {
        je |= JENTRY_HAS_OFF;
    }
    jentries.push(je);
    Ok(())
}

fn finish_container(header: u32, jentries: &[u32], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + jentries.len() * 4 + data.len());
    out.extend_from_slice(&header.to_le_bytes());
    for &je in jentries {
        out.extend_from_slice(&je.to_le_bytes());
    }
    out.extend_from_slice(data);
    out
}

fn encode_scalar_container(val: &JsonbOwned) -> Result<Vec<u8>, SiftError> {
    let mut jentries = Vec::with_capacity(1);
    let mut data = Vec::new();
    push_jentry_value(val, &mut jentries, &mut data)?;
    if let Some(first) = jentries.first_mut() {
        *first &= !JENTRY_HAS_OFF;
    }
    Ok(finish_container(
        JB_FARRAY | JB_FSCALAR | 1,
        &jentries,
        &data,
    ))
}

fn encode_array_container(elems: &[JsonbOwned]) -> Result<Vec<u8>, SiftError> {
    if elems.len() > JB_CMASK as usize {
        return Err(SiftError::limit(
            "jsonb array element count exceeds 28-bit limit",
            "Use smaller arrays.",
        ));
    }
    let mut jentries = Vec::with_capacity(elems.len());
    let mut data = Vec::new();
    for elem in elems {
        push_jentry_value(elem, &mut jentries, &mut data)?;
    }
    Ok(finish_container(
        JB_FARRAY | (elems.len() as u32),
        &jentries,
        &data,
    ))
}

fn encode_object_container(pairs: &[(String, JsonbOwned)]) -> Result<Vec<u8>, SiftError> {
    let mut indexed: Vec<(usize, &str, &JsonbOwned)> = pairs
        .iter()
        .enumerate()
        .map(|(i, (k, v))| (i, k.as_str(), v))
        .collect();
    indexed
        .sort_by(|a, b| cmp_jsonb_key(a.1.as_bytes(), b.1.as_bytes()).then_with(|| a.0.cmp(&b.0)));

    let mut deduped: Vec<(&str, &JsonbOwned)> = Vec::with_capacity(indexed.len());
    for (_, k, v) in indexed {
        if let Some(last) = deduped.last_mut()
            && last.0 == k
        {
            last.1 = v;
        } else {
            deduped.push((k, v));
        }
    }

    if deduped.len() > JB_CMASK as usize {
        return Err(SiftError::limit(
            "jsonb object key count exceeds 28-bit limit",
            "Use objects with fewer keys.",
        ));
    }

    let mut jentries = Vec::with_capacity(deduped.len() * 2);
    let mut data = Vec::new();
    for &(k, _) in &deduped {
        let start = data.len();
        data.extend_from_slice(k.as_bytes());
        finish_jentry(
            JENTRY_ISSTRING,
            start,
            data.len(),
            &mut jentries,
            "jsonb key offset/length exceeds 28-bit JEntry limit",
            "Use shorter object keys.",
        )?;
    }
    for &(_, v) in &deduped {
        push_jentry_value(v, &mut jentries, &mut data)?;
    }

    Ok(finish_container(
        JB_FOBJECT | (deduped.len() as u32),
        &jentries,
        &data,
    ))
}

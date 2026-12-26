//! `sift.index_choices(index)` for Format 2 (replaces `src/host_pg/f2_root_pg_choices.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{CGranuleDesc, pg_free};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    SIFT_PART_EXT_REMOTE, sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch,
};
use crate::f2d_storage_ffi::granule_abi::{CChunkRef, CGranuleView, SIFT_ENC_MASK};
use crate::f2d_storage_ffi::pg_prims::{mf_read_parts, mf_read_range};
use crate::f2d_storage_ffi::{check_eb, err_from_buf};
use crate::f2e_f2agg_ffi::f2_root_ffi::{
    sift_f2rs_encoding_label, sift_f2rs_tier_of_level, sift_f2rs_top_k_encodings,
};
use crate::guard::{opt_slice, run_ffi};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset, pg_rs_call};

const ENC_SLOTS: usize = 27;
const TIER_SLOTS: usize = 3;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_UNKEYED;
const SIFT_TIER_REMOTE_ONLY: u8 = 1 << 0;

struct SecRow {
    choice: &'static str,
    why: &'static str,
    tags: &'static [u16],
}

const SECTIONS: &[SecRow] = &[
    SecRow {
        choice: "zone_maps",
        why: "The least and the greatest value of each column in each granule: a predicate skips the granules its range excludes.",
        tags: &[SiftSectionTag::SecZones as u16],
    },
    SecRow {
        choice: "skip_index",
        why: "A Bloom filter or trigram index per granule for a high-cardinality column: an equality, IN or LIKE skips the granules that cannot match.",
        tags: &[SiftSectionTag::SecSkipIndex as u16],
    },
    SecRow {
        choice: "value_sets",
        why: "The distinct values of a low-cardinality column in each granule: an equality or IN list skips the granules without them.",
        tags: &[SiftSectionTag::SecSets as u16],
    },
    SecRow {
        choice: "preaggregates",
        why: "Counts, sums and extremes of the granules, by the dimensions of the index: an aggregate reads them instead of the chunks.",
        tags: &[
            SiftSectionTag::SecPreagg as u16,
            SiftSectionTag::SecPreaggSuper as u16,
            SiftSectionTag::SecPreaggRollup as u16,
            SiftSectionTag::SecPreaggExcept as u16,
        ],
    },
    SecRow {
        choice: "sketches",
        why: "Distinct-count (HyperLogLog) and quantile sketches: approximate aggregates read them instead of the chunks.",
        tags: &[SiftSectionTag::SecHll as u16, SiftSectionTag::SecKll as u16],
    },
    SecRow {
        choice: "runs_and_keys",
        why: "Run-length summaries and key tables of the granules: a grouped scan reads them before the chunks.",
        tags: &[
            SiftSectionTag::SecRuns as u16,
            SiftSectionTag::SecKtab as u16,
        ],
    },
    SecRow {
        choice: "point_directory",
        why: "A directory from a key to its granule and row: a point lookup reads one granule.",
        tags: &[SiftSectionTag::SecPoint as u16],
    },
    SecRow {
        choice: "address_index",
        why: "The addresses of the rows (a hash directory for key-ordered parts): a row of the heap is found without scanning the part.",
        tags: &[
            SiftSectionTag::SecTidIndex as u16,
            SiftSectionTag::SecTidHash as u16,
        ],
    },
    SecRow {
        choice: "row_pack",
        why: "64-row LZ4 micro-blocks of whole rows: a point fetch of a sift_table row decodes one block.",
        tags: &[SiftSectionTag::SecRowPack as u16],
    },
    SecRow {
        choice: "time_strides",
        why: "The time range of each 256-row stride of a granule: a time filter skips strides inside a granule.",
        tags: &[SiftSectionTag::SecGranuleTstride as u16],
    },
    SecRow {
        choice: "key_marks",
        why: "The first and the last key of each granule: a key range skips granules and an ordered scan merges parts by them.",
        tags: &[SiftSectionTag::SecKeyMarks as u16],
    },
    SecRow {
        choice: "column_stats",
        why: "The bytes, the distinct estimate and the dominant encoding of each column: they order the filters of a scan.",
        tags: &[
            SiftSectionTag::SecColStats as u16,
            SiftSectionTag::SecMergeableStats as u16,
        ],
    },
    SecRow {
        choice: "dictionaries",
        why: "The strings of a column shared by the granules of a part: the chunks hold their codes.",
        tags: &[SiftSectionTag::SecDicts as u16],
    },
];

#[derive(Clone)]
struct ColTally {
    chunks: u64,
    bytes: u64,
    enc: [u64; ENC_SLOTS],
}

impl Default for ColTally {
    fn default() -> Self {
        Self {
            chunks: 0,
            bytes: 0,
            enc: [0; ENC_SLOTS],
        }
    }
}

#[derive(Default)]
struct Tally {
    parts: i32,
    remote: i32,
    slab_partitions: i32,
    with_dv: i32,
    tier: [i32; TIER_SLOTS],
    rows: u64,
    dead: u64,
    bytes: u64,
    granules: u64,
    remote_bytes: u64,
    sec_parts: [i32; 13],
    sec_bytes: [u64; 13],
    cols: Vec<ColTally>,
}

use super::prims::{
    sift_f2s3_choices_col_label_try, sift_f2s3_choices_l0_has_try, sift_f2s3_choices_put_row_try,
    sift_f2s3_choices_read_gran_try, sift_f2s3_choices_rel_info_try,
};
use crate::f2d_storage_ffi::f2_check_ffi::prims::sift_f2s3_chk_part_open_try;

fn cstr_bytes(s: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(s.len() + 1);
    v.extend_from_slice(s.as_bytes());
    v.push(0);
    v
}

unsafe fn emit_choice(
    rsi: *mut c_void,
    qname: *const c_char,
    choice: &str,
    value: &str,
    cost: Option<&str>,
    why: &str,
    off: Option<&str>,
) -> Result<(), SiftError> {
    let c0 = cstr_bytes(choice);
    let c1 = cstr_bytes(value);
    let c2 = cost.map(cstr_bytes);
    let c3 = cstr_bytes(why);
    let c4 = off.map(cstr_bytes);
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_choices_put_row_try(
            rsi,
            qname,
            c0.as_ptr().cast(),
            c1.as_ptr().cast(),
            c2.as_ref().map_or(ptr::null(), |v| v.as_ptr().cast()),
            c3.as_ptr().cast(),
            c4.as_ref().map_or(ptr::null(), |v| v.as_ptr().cast()),
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

/// Core implementation of `sift_f2_index_choices` invoked from thin PG SRF entrypoint.
///
/// # Safety
/// `rel`, `rsi`, and `qname` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_index_choices_rs(
    rel: *mut c_void,
    rsi: *mut c_void,
    qname: *const c_char,
    is_index: bool,
) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::zeroed();
                let mut ncols: c_int = 0;
                let mut nblocks = 0u32;
                let mut state_flags = 0u32;
                let mut ntier: c_int = 0;
                let mut remote_only: c_int = 0;
                let st = sift_f2s3_choices_rel_info_try(
                    rel,
                    is_index,
                    &mut ncols,
                    &mut nblocks,
                    &mut state_flags,
                    &mut ntier,
                    &mut remote_only,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let mut t = Tally::default();
                if is_index {
                    t.cols = vec![ColTally::default(); usize::try_from(ncols).unwrap_or(0)];
                }
                let mut gcx = ptr::null_mut();
                let st = sift_f2s3_chk_mcxt_create_try(
                    c"sift choices granule".as_ptr(),
                    &mut gcx,
                    &mut ceb,
                );
                check_eb(st, &ceb)?;
                let tally_res = (|| -> Result<(), SiftError> {
                    let mr = mf_read_range(rel, ptr::null(), ptr::null())?;
                    let nmr = usize::try_from(mr.n).unwrap_or(0);
                    let entries = opt_slice(mr.entries, nmr);
                    for ent in entries {
                        let mut has_l0 = false;
                        let st = sift_f2s3_choices_l0_has_try(
                            rel,
                            ptr::from_ref(ent).cast(),
                            &mut has_l0,
                            &mut ceb,
                        );
                        if let Err(err) = check_eb(st, &ceb) {
                            if !mr.entries.is_null() {
                                pg_free(mr.entries.cast());
                            }
                            return Err(err);
                        }
                        if has_l0 {
                            t.slab_partitions += 1;
                        }
                        let (pd_ptr, np) = mf_read_parts(rel, ent)?;
                        let npu = usize::try_from(np).unwrap_or(0);
                        for p in 0..npu {
                            let d = &*pd_ptr.cast::<CSiftPartDesc>().add(p);
                            t.parts += 1;
                            let tier =
                                (sift_f2rs_tier_of_level(d.level) as usize).min(TIER_SLOTS - 1);
                            t.tier[tier] += 1;
                            t.rows += d.nrows;
                            t.dead += d.ndead;
                            t.bytes += d.nbytes;
                            if d.dv_blk != INVALID_BLOCK_NUMBER {
                                t.with_dv += 1;
                            }
                            if (d.ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
                                t.remote += 1;
                                t.remote_bytes += d.nbytes;
                                continue;
                            }
                            let mut part_ptr = ptr::null_mut();
                            let st = sift_f2s3_chk_part_open_try(
                                rel,
                                d,
                                ent.part_id as u32,
                                &mut part_ptr,
                                &mut ceb,
                            );
                            if st != SiftStatus::Ok {
                                return Err(err_from_buf(st, &ceb));
                            }
                            let part = &*part_ptr;
                            t.granules += u64::from(part.hdr.ngranules);
                            for (si, row) in SECTIONS.iter().enumerate() {
                                let mut found = false;
                                for &tag in row.tags {
                                    let sec = sift_part_section(part_ptr.cast(), tag);
                                    if !sec.is_null() {
                                        found = true;
                                        t.sec_bytes[si] +=
                                            (*sec
                                                .cast::<crate::f2d_storage_ffi::abi::CSecDirEntry>(
                                                ))
                                            .len;
                                    }
                                }
                                if found {
                                    t.sec_parts[si] += 1;
                                }
                            }
                            if !t.cols.is_empty() {
                                for g in 0..part.hdr.ngranules {
                                    let old = sift_f2s3_chk_mcxt_switch(gcx);
                                    let mut gd: CGranuleDesc = zeroed();
                                    let mut v: CGranuleView = zeroed();
                                    let st = sift_f2s3_choices_read_gran_try(
                                        rel, part, g, &mut gd, &mut v, &mut ceb,
                                    );
                                    if st == SiftStatus::Ok {
                                        let nch = usize::from((*v.hdr).nchunks).saturating_sub(1);
                                        let limit = nch.min(t.cols.len());
                                        let chunks = v.hdr.add(1).cast::<CChunkRef>();
                                        for c in 0..limit {
                                            let cref = &*chunks.add(c + 1);
                                            let enc = usize::from(cref.enc & SIFT_ENC_MASK);
                                            let ct = &mut t.cols[c];
                                            ct.chunks += 1;
                                            ct.bytes += u64::from(cref.len);
                                            ct.enc[if enc < ENC_SLOTS { enc } else { 0 }] += 1;
                                        }
                                    }
                                    sift_f2s3_chk_mcxt_switch(old);
                                    pg_mcxt_reset(gcx);
                                    if st != SiftStatus::Ok {
                                        return Err(err_from_buf(st, &ceb));
                                    }
                                }
                            }
                        }
                        if !pd_ptr.is_null() {
                            pg_free(pd_ptr.cast());
                        }
                    }
                    if !mr.entries.is_null() {
                        pg_free(mr.entries.cast());
                    }
                    Ok(())
                })();
                pg_mcxt_delete(gcx);
                tally_res?;

                let layout_val = format!(
                    "{} parts, {} rows ({} dead), {} granules",
                    t.parts, t.rows, t.dead, t.granules
                );
                let rel_bytes = format!("{} bytes", u64::from(nblocks) * 8192);
                emit_choice(
                    rsi,
                    qname,
                    "layout",
                    &layout_val,
                    Some(&rel_bytes),
                    "Rows are held in parts of granules of up to 8,192 rows, one chunk per column in each granule, listed in the manifest (sift.parts, sift.col_granules).",
                    None,
                )?;
                let tier_val = format!(
                    "hot level 0: {} parts, warm level 1: {}, cold level 2 and up: {}",
                    t.tier[0], t.tier[1], t.tier[2]
                );
                let part_bytes = format!("{} bytes", t.bytes);
                emit_choice(
                    rsi,
                    qname,
                    "compression_tier",
                    &tier_val,
                    Some(&part_bytes),
                    "Level 0 parts keep to the lightweight codecs (constant, run length, delta, frame of reference, a small dictionary); level 1 parts try every codec; the chunks of level 2 and up that a codec wraps are wrapped in zstd.",
                    None,
                )?;
                let slab_val = if t.slab_partitions > 0 {
                    format!(
                        "{} partitions hold rows in an L0 slab, not yet in a part",
                        t.slab_partitions
                    )
                } else {
                    "none: every row is in a part".to_owned()
                };
                emit_choice(
                    rsi,
                    qname,
                    "l0_slab",
                    &slab_val,
                    None,
                    "Inserts land in the slab of their partition and are flushed to a level 0 part by the maintenance; a read merges the slab with the parts.",
                    None,
                )?;
                if t.remote > 0 || ntier > 0 {
                    let rem_val = format!(
                        "{} parts in object storage ({} with no local copy), {} in the tier directory",
                        t.remote, remote_only, ntier
                    );
                    let rem_bytes = format!("{} bytes", t.remote_bytes);
                    emit_choice(
                        rsi,
                        qname,
                        "object_storage",
                        &rem_val,
                        Some(&rem_bytes),
                        "Cold parts are copied to object storage by the tier policy; their stream is read from the object, and these rows count them from their descriptors.",
                        None,
                    )?;
                }
                for (si, row) in SECTIONS.iter().enumerate() {
                    if t.sec_parts[si] > 0 {
                        let sv = format!("{} of {} parts", t.sec_parts[si], t.parts - t.remote);
                        let sb = format!("{} bytes", t.sec_bytes[si]);
                        emit_choice(rsi, qname, row.choice, &sv, Some(&sb), row.why, None)?;
                    }
                }
                if t.with_dv > 0 {
                    let dv_val = format!("{} of {} parts", t.with_dv, t.parts);
                    emit_choice(
                        rsi,
                        qname,
                        "delete_vectors",
                        &dv_val,
                        None,
                        "The rows a DELETE or UPDATE removed from a part, until a compaction rewrites it.",
                        None,
                    )?;
                }
                if is_index {
                    let keyed = (state_flags & SIFT_META_FLAG_UNKEYED) == 0;
                    emit_choice(
                        rsi,
                        qname,
                        "key_order",
                        if keyed {
                            "parts are sorted by the key and partitioned by its ranges"
                        } else {
                            "none: parts are in insert order"
                        },
                        None,
                        "A key order lets a key range or an ordered scan read only the parts and granules its range covers.",
                        if keyed {
                            Some("ALTER INDEX %s SET (key_order = 'off'); REINDEX INDEX %s")
                        } else {
                            None
                        },
                    )?;
                    for (c, ct) in t.cols.iter().enumerate() {
                        if ct.chunks == 0 {
                            continue;
                        }
                        let mut label_buf = [0u8; 256];
                        let st = sift_f2s3_choices_col_label_try(
                            rel,
                            c as c_int,
                            label_buf.as_mut_ptr().cast(),
                            label_buf.len(),
                            &mut ceb,
                        );
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
                        let lbl = CStr::from_ptr(label_buf.as_ptr().cast())
                            .to_string_lossy()
                            .into_owned();
                        let mut encs = [0u16; 4];
                        let mut cnts = [0u64; 4];
                        let shown = sift_f2rs_top_k_encodings(
                            ct.enc.as_ptr(),
                            ENC_SLOTS as c_int,
                            4,
                            encs.as_mut_ptr(),
                            cnts.as_mut_ptr(),
                        ) as usize;
                        let mut etext = String::new();
                        for i in 0..shown {
                            if i > 0 {
                                etext.push_str(", ");
                            }
                            let en =
                                CStr::from_ptr(sift_f2rs_encoding_label(encs[i])).to_string_lossy();
                            etext.push_str(&format!("{en} x{}", cnts[i]));
                        }
                        if etext.is_empty() {
                            etext.push_str("no chunks");
                        }
                        let ch = format!("encoding({lbl})");
                        let cb = format!("{} bytes", ct.bytes);
                        emit_choice(
                            rsi,
                            qname,
                            &ch,
                            &etext,
                            Some(&cb),
                            "Chosen granule by granule: the codec that stores the chunk in the fewest bytes, from constant, delta, frame of reference and bit-packing, a dictionary, FSST, ALP for doubles and zstd on the cold tier.",
                            None,
                        )?;
                    }
                }
                let _ = SIFT_TIER_REMOTE_ONLY;
                Ok(())
            })
        });
    }
}

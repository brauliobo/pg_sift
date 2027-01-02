use super::*;
use crate::chunk::sift_grp_count;
use crate::consts::SIFT_KERN_PAD;
use crate::pos_api::*;
use crate::posting_api::*;
use crate::posting_tf_api::*;
use crate::seg_abi::SIFT_TERM_INLINE;
use crate::{SiftPosBuf, SiftTermInfo};
use sift_abi::HostMemCtx;
use sift_bm25::bitmap::{chunk_check_cstr, chunk_offsets, chunk_pagemask, pages_count};

#[repr(C)]
struct Job {
    data: *mut u8,
    len: usize,
    arg: u32,
    mode: i32,
    digest: u64,
    mcxt: *mut HostMemCtx,
    scratch: *mut u8,
    tids: *mut u64,
}

fn mix(hash: u64, value: u64) -> u64 {
    (hash ^ value).wrapping_mul(0x100000001b3)
}

impl Job {
    unsafe fn blob(&self) -> u64 {
        let strict = self.mode == 1;
        unsafe {
            if strict && !sift_blob_check(self.data, self.len).is_null() {
                return 0;
            }
            let mut cur: SiftCur<'_> = std::mem::zeroed();
            let open = |cur: &mut SiftCur<'_>| sift_cur_blob(cur, self.data, self.len, self.scratch);
            open(&mut cur);
            let mut last = None;
            let mut total = 0;
            let mut hash = 0;
            while let Some(g) = cur_next(&mut cur) {
                let count = sift_grp_count(g);
                let n = (active_kernels().count_mask)(g, [u64::MAX; 4].as_ptr());
                if strict {
                    assert!(last.is_none_or(|id| g.gid > id));
                }
                last = Some(g.gid);
                if n > (MAX_GROUP * 8 - total) as u64 {
                    return hash;
                }
                if strict {
                    assert_eq!(count, n);
                }
                assert_eq!((active_kernels().tids)(g, ptr::null(), self.tids.add(total)) as u64, n);
                for i in total..total + n as usize {
                    hash = mix(hash, *self.tids.add(i));
                }
                total += n as usize;
            }
            hash = mix(hash, total as u64);
            if !strict {
                open(&mut cur);
                for target in self.arg.to_le_bytes() {
                    if let Some(g) = (cur.seek.unwrap())(&mut cur, target as u32).as_ref() {
                        hash = mix(hash, g.gid as u64);
                    }
                }
            }
            open(&mut cur);
            let n = sift_cur_count(&mut cur);
            if strict {
                assert!(n <= (MAX_GROUP * 8) as u64);
                hash
            } else {
                mix(hash, n)
            }
        }
    }

    unsafe fn postings(&self, pc: &mut CSiftPostingCursor<'_>, df: u32, mut hash: u64) -> u64 {
        unsafe {
            let cur = sift_post_cursor(pc);
            sift_post_bounds(pc, &mut 0);
            sift_post_rewind(pc);
            for _ in 0..64 {
                let Some(g) = cur_next(&mut *cur).copied() else { break };
                let n = sift_grp_count(&g) as usize;
                assert!(n <= MAX_GROUP);
                let mut tf = [0u8; MAX_GROUP + SIFT_KERN_PAD];
                sift_post_group_tf(pc, tf.as_mut_ptr());
                for &value in &tf[..n] {
                    hash = mix(hash, value as u64);
                }
                if sift_post_has_positions(pc) {
                    for i in 0..n.min(3) {
                        let mut buf = SiftPosBuf { v: ptr::null_mut(), n: 0, cap: 0, mcxt: self.mcxt };
                        sift_post_positions(pc, (g.base as u32).wrapping_add(i as u32), &mut buf);
                        for k in 0..buf.n as usize {
                            hash = mix(hash, *buf.v.add(k) as u64);
                        }
                    }
                }
            }
            if sift_post_has_positions(pc) {
                let reader = &mut *sift_post_pos_reader(pc, self.mcxt.as_ref());
                for _ in 0..df.min(64) {
                    let mut len = 0;
                    let byte = *sift_post_pos_next(reader, &mut len);
                    hash = mix(hash, len.wrapping_add(byte as u32) as u64);
                }
            }
            sift_post_check(pc);
            hash
        }
    }

    unsafe fn term(&self, data: &[u8]) -> u64 {
        let (head, stream) = data.split_at(25);
        let word = |i: usize| u32::from_ne_bytes(head[i..i + 4].try_into().unwrap());
        let mut info = SiftTermInfo {
            df: word(0),
            flags: head[4],
            max_bound: head[5],
            post_len: word(6) as u64,
            codec_len: word(10) as u64,
            nnib: word(14),
            pos_len: word(18) as u64,
            post_off: (head[22] as usize % (stream.len() + 1)) as u64,
            ..Default::default()
        };
        let inline = info.flags & SIFT_TERM_INLINE != 0;
        if inline {
            for (i, key) in info.inline_keys.iter_mut().enumerate() {
                *key = (head[23] as u64) << 16 | (1 + head[24] as u64 + i as u64);
                info.inline_tf[i] = 1 + i as u8;
            }
            info.inline_pos = stream.as_ptr();
            info.pos_len = stream.len().min(info.pos_len as usize) as u64;
        }
        unsafe {
            let sr = &mut *stream.as_ptr().cast_mut().cast();
            let pc = &mut *sift_post_open(sr, &info, self.mcxt.as_ref());
            let hash = self.postings(pc, info.df, 0);
            if inline {
                return hash;
            }
            let pc = &mut *sift_post_open_verified(sr, &info, self.mcxt.as_ref());
            self.postings(pc, info.df, hash)
        }
    }
}

fn chunk(data: &[u8]) -> u64 {
    if chunk_check_cstr(data).is_some() {
        return 0;
    }
    let pages = pages_count(&chunk_pagemask(data)) as usize;
    let mut offsets = vec![0; pages * 8];
    assert_eq!(chunk_offsets(data, &[u64::MAX; 4], &mut offsets) as usize, pages);
    mix(pages as u64, offsets.iter().map(|w| w.count_ones() as u64).sum())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sift_bm25_run(job: &mut Job) {
    // The shim owns the input, aligned cursor scratch and output until fz_try returns.
    unsafe {
        let data = std::slice::from_raw_parts(job.data, job.len);
        job.digest = match job.mode {
            0 | 1 => job.blob(),
            2 => job.term(data),
            _ => chunk(data),
        };
    }
}

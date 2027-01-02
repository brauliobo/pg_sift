#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use sift_bm25::bitmap::{
    BlobKind, ContainerType, EncodeOpts, SIFT_BLOB_LIST, check_blob_cstr, chunk_check_cstr, chunk_count,
    chunk_encode_with_scan, chunk_offsets, chunk_pagemask, chunk_width, decode_keylist_cstr, encode_blob,
    encode_blob_size, om_scan, sift_tid,
};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn popcount4(pm: &[u64; 4]) -> usize {
    pm.iter().map(|w| w.count_ones() as usize).sum()
}

fn check_one(data: &[u8], forced_mode: Option<u8>) {
    if data.len() < 6 {
        return;
    }
    let mode = forced_mode.unwrap_or(data[0]) % 4;
    let payload = &data[5..];
    match mode {
        0 | 1 => {
            if check_blob_cstr(payload).is_none() {
                if payload[0] & 0x0F == SIFT_BLOB_LIST {
                    let tids = decode_keylist_cstr(payload).expect("checked LIST blob must decode");
                    for w in tids.windows(2) {
                        assert!(w[0] < w[1], "decoded LIST tids must strictly increase");
                    }
                }
            }
        }
        2 => {
            if payload.len() >= 25 {
                let stream = &payload[25..];
                let post_len = u32::from_ne_bytes([payload[6], payload[7], payload[8], payload[9]]) as usize;
                let codec_len = u32::from_ne_bytes([payload[10], payload[11], payload[12], payload[13]]) as usize;
                let off = usize::from(payload[22]) % (stream.len() + 1);
                let avail = stream.len() - off;
                if codec_len > 0 && codec_len <= post_len && codec_len <= avail {
                    let _ = check_blob_cstr(&stream[off..off + codec_len]);
                }
            }
        }
        _ => {
            if chunk_check_cstr(payload).is_none() {
                let pm = chunk_pagemask(payload);
                let pages = popcount4(&pm);
                let _ = chunk_count(payload);
                let _ = chunk_width(payload);
                let mut om = vec![0u64; pages * 8];
                assert_eq!(chunk_offsets(payload, &[u64::MAX; 4], &mut om), pages);
            }
        }
    }
}

fn emit_seed(dir: &Path, name: &str, k: u32, mode: u8, head: &[u8], payload: &[u8]) {
    let arg = if mode == 3 { 0 } else { k };
    let mut out = Vec::with_capacity(5 + head.len() + payload.len());
    out.push(mode);
    out.extend_from_slice(&arg.to_ne_bytes());
    out.extend_from_slice(head);
    out.extend_from_slice(payload);
    fs::write(dir.join(format!("{name}-{k}")), out).expect("write seed");
}

fn gen_seeds(dir: &Path) {
    fs::create_dir_all(dir).expect("create seed dir");
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    for k in 0..8u32 {
        let mut pages = [0u64; 4];
        let mut offsets = Vec::new();
        for pg in 0..256usize {
            if rng.below(if k % 2 == 1 { 3 } else { 40 }) != 0 {
                continue;
            }
            pages[pg / 64] |= 1u64 << (pg % 64);
            let mut mask = [0u64; 8];
            for _ in 0..(1 + rng.below(6)) {
                let off = rng.below(if k < 4 { 40 } else { 500 }) as usize;
                mask[off / 64] |= 1u64 << (off % 64);
            }
            offsets.extend_from_slice(&mask);
        }
        if offsets.is_empty() {
            continue;
        }
        let ctype = match k % 4 {
            2 => ContainerType::Array,
            3 => ContainerType::Bitmap,
            _ => ContainerType::Auto,
        };
        let (count, maxbit) = om_scan(&offsets);
        let len = chunk_encode_with_scan(&pages, &offsets, count, maxbit, ctype, None);
        let mut bytes = vec![0u8; len];
        chunk_encode_with_scan(&pages, &offsets, count, maxbit, ctype, Some(&mut bytes));
        assert!(chunk_check_cstr(&bytes).is_none());
        emit_seed(dir, "chunk", k, 3, &[], &bytes);
    }
    for k in 0..12u32 {
        let n = if k < 4 { 3 + k } else { 100 + 700 * k };
        let span = if k < 6 { 40 } else { 3000 };
        let width = if k & 1 == 1 { 300 } else { 60 };
        let mut tids: Vec<u64> =
            (0..n).map(|_| sift_tid(rng.below(span) as u32, (1 + rng.below(width)) as u16)).collect();
        tids.sort_unstable();
        tids.dedup();
        let tf: Vec<u8> = tids.iter().map(|_| (1 + rng.below(3)) as u8).collect();
        let ub: Vec<u8> = tids.iter().map(|_| rng.below(256) as u8).collect();
        let opts = EncodeOpts {
            kind: match k % 3 {
                1 => Some(BlobKind::List),
                2 => Some(BlobKind::Grouped),
                _ => None,
            },
            ctype: match k % 4 {
                1 => ContainerType::Bitmap,
                2 => ContainerType::Array,
                3 => ContainerType::Packed,
                _ => ContainerType::Auto,
            },
            bias: 1.0,
            store_tf: k & 1 == 1,
            poff64: k & 2 != 0,
        };
        let blob = encode_blob(&tids, opts.store_tf.then_some(&tf[..]), opts.store_tf.then_some(&ub[..]), &opts);
        assert_eq!(blob.len(), encode_blob_size(&tids, opts.store_tf.then_some(&tf[..]), &opts));
        emit_seed(dir, "codec", k, 0, &[], &blob);
        emit_seed(dir, "codecchecked", k, 1, &[], &blob);
        let mut head = [0u8; 25];
        head[0..4].copy_from_slice(&(tids.len() as u32).to_ne_bytes());
        head[6..10].copy_from_slice(&(blob.len() as u32).to_ne_bytes());
        head[10..14].copy_from_slice(&(blob.len() as u32).to_ne_bytes());
        emit_seed(dir, "term", k, 2, &head, &blob);
    }
}

fn mutate(buf: &mut Vec<u8>, rng: &mut Rng, max_len: usize) {
    for _ in 0..(1 + rng.below(4)) {
        let len = buf.len();
        match rng.below(6) {
            0 if len > 0 => {
                let i = rng.below(len as u64) as usize;
                buf[i] ^= 1u8 << rng.below(8);
            }
            1 if len > 0 => {
                let i = rng.below(len as u64) as usize;
                buf[i] = rng.next() as u8;
            }
            2 if len > 1 => {
                let i = rng.below(len as u64) as usize;
                let d = (1 + rng.below((len / 2 + 1) as u64) as usize).min(len - i);
                buf.drain(i..i + d);
            }
            3 if len + 8 <= max_len => {
                let extra = 1 + rng.below(8) as usize;
                let i = if len == 0 { 0 } else { rng.below(len as u64) as usize };
                for _ in 0..extra {
                    buf.insert(i, rng.next() as u8);
                }
            }
            4 if len > 1 => {
                buf.truncate(1 + rng.below(len as u64) as usize);
            }
            _ if len + 8 <= max_len => {
                buf.resize(len + 8, 0);
            }
            _ => {}
        }
    }
}

fn main() -> ExitCode {
    if let Some(dir) = env::var_os("FZ_GEN") {
        gen_seeds(Path::new(&dir));
        return ExitCode::SUCCESS;
    }
    let forced_mode = env::var("FZ_MODE").ok().filter(|s| !s.is_empty()).and_then(|s| s.parse::<u8>().ok());
    let mut max_time = Duration::ZERO;
    let mut max_runs: Option<u64> = None;
    let mut max_len = 1usize << 16;
    let mut seed = 88_172_645_463_325_252u64;
    let mut corpus: Vec<Vec<u8>> = Vec::new();
    let mut saw_dir = false;

    for arg in env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("-max_total_time=") {
            max_time = Duration::from_secs(v.parse().unwrap_or(0));
        } else if let Some(v) = arg.strip_prefix("-runs=") {
            max_runs = v.parse().ok();
        } else if let Some(v) = arg.strip_prefix("-seed=") {
            seed ^= v.parse::<u64>().unwrap_or(0).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        } else if let Some(v) = arg.strip_prefix("-max_len=") {
            max_len = v.parse().unwrap_or(max_len);
        } else if arg.starts_with('-') {
            continue;
        } else {
            let p = Path::new(&arg);
            if p.is_dir() {
                saw_dir = true;
                if let Ok(rd) = fs::read_dir(p) {
                    for ent in rd.flatten() {
                        if let Ok(mut bytes) = fs::read(ent.path()) {
                            bytes.truncate(max_len);
                            corpus.push(bytes);
                        }
                    }
                }
            } else {
                let bytes = match fs::read(p) {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("cannot read {arg}: {e}");
                        return ExitCode::from(2);
                    }
                };
                check_one(&bytes, forced_mode);
                eprintln!("Executed {arg}");
                if !saw_dir {
                    return ExitCode::SUCCESS;
                }
            }
        }
    }

    if corpus.is_empty() {
        corpus.push(vec![0; 8]);
    }
    let mut runs = 0u64;
    for inp in &corpus {
        check_one(inp, forced_mode);
        runs += 1;
    }
    if !saw_dir && max_runs.is_none() && max_time.is_zero() {
        return ExitCode::SUCCESS;
    }
    let start = Instant::now();
    let mut rng = Rng(seed.max(1));
    let mut buf = Vec::with_capacity(max_len + 16);
    while max_runs.is_none_or(|m| runs < m) {
        if !max_time.is_zero() && start.elapsed() >= max_time {
            break;
        }
        if max_runs.is_none() && max_time.is_zero() && runs >= 100_000 {
            break;
        }
        let base = &corpus[rng.below(corpus.len() as u64) as usize];
        buf.clear();
        buf.extend_from_slice(&base[..base.len().min(max_len)]);
        mutate(&mut buf, &mut rng, max_len);
        check_one(&buf, forced_mode);
        runs += 1;
    }
    eprintln!("Done {runs} runs, corpus {}", corpus.len());
    ExitCode::SUCCESS
}

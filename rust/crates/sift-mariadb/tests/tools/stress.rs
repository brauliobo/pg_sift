//! Concurrent reader/writer/drain/merge stress client for `mariadb/tests/stress.sh`.
#![forbid(unsafe_code)]

#[path = "mdb_client.rs"]
mod mdb_client;

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::time::Duration;

use mdb_client::Client;

#[derive(Default)]
struct Counters {
    stop: AtomicBool,
    reads: AtomicI64,
    inserts: AtomicI64,
    deletes: AtomicI64,
    drains: AtomicI64,
    merges: AtomicI64,
    violations: AtomicI64,
    errors: AtomicI64,
}

fn next_rand(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    *seed >> 32
}

fn connect(sock: &str, db: &str) -> Client {
    Client::connect(sock, db).unwrap_or_else(|e| {
        eprintln!("connect: {e}");
        std::process::exit(2);
    })
}

fn one(m: &mut Client, c: &Counters, q: &str) -> i64 {
    let mut val = None;
    match m.query(q.as_bytes(), |row| {
        if val.is_none() {
            val = row
                .first()
                .and_then(|f| *f)
                .and_then(|b| core::str::from_utf8(b).ok())
                .and_then(|s| s.trim().parse().ok());
        }
    }) {
        Ok(()) => val.unwrap_or(-1),
        Err(e) => {
            eprintln!("error: {q}: {}", e.message);
            c.errors.fetch_add(1, Relaxed);
            -1
        }
    }
}

fn run(m: &mut Client, c: &Counters, q: &str) {
    if let Err(e) = m.run_drain(q) {
        eprintln!("error: {q}: {}", e.message);
        c.errors.fetch_add(1, Relaxed);
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [sock, db, tbl, secs_s, nr_s, nw_s] = args.as_slice() else {
        eprintln!("usage: stress SOCKET DB TABLE SECONDS READERS WRITERS");
        return ExitCode::from(2);
    };
    let (secs, nr, nw) =
        (secs_s.parse().unwrap_or(0u64), nr_s.parse().unwrap_or(0usize), nw_s.parse().unwrap_or(0usize));
    let c = Counters::default();
    let cr = &c;
    let terms = ["common", "common AND alpha", "alpha OR beta", "\"common alpha\"", "beta AND NOT alpha"];

    std::thread::scope(|s| {
        for i in 0..nr {
            s.spawn(move || {
                let (mut m, mut seed) = (connect(sock, db), (i + 1) as u64);
                while !cr.stop.load(Relaxed) {
                    let t = terms[(next_rand(&mut seed) as usize) % terms.len()];
                    if one(&mut m, cr, &format!("SELECT JSON_LENGTH(sift_topk('{tbl}', '{t}', 10))")) != 10
                        && t != "beta AND NOT alpha"
                        && t != "\"common alpha\""
                    {
                        cr.violations.fetch_add(1, Relaxed);
                        eprintln!("short top-10 for {t}");
                    }
                    let _ = one(&mut m, cr, &format!("SELECT sift_count('{tbl}', '{t}')"));
                    cr.reads.fetch_add(2, Relaxed);
                }
            });
        }
        for w in 1..=nw as i64 {
            s.spawn(move || {
                let (mut m, mut seed, mut n) = (connect(sock, db), w as u64, 0i64);
                while !cr.stop.load(Relaxed) {
                    n += 1;
                    let (id, word) = (1_000_000 * w + n, if n % 2 != 0 { "alpha" } else { "beta" });
                    run(&mut m, cr, &format!("INSERT INTO {tbl} VALUES ({id}, 'common {word} tok{n} w{w}')"));
                    cr.inserts.fetch_add(1, Relaxed);
                    std::thread::sleep(Duration::from_millis(2));
                    if n > 5 && next_rand(&mut seed) % 3 == 0 {
                        let pick = 1_000_000 * w + 1 + (next_rand(&mut seed) % (n - 1) as u64) as i64;
                        run(&mut m, cr, &format!("DELETE FROM {tbl} WHERE id = {pick}"));
                        cr.deletes.fetch_add(1, Relaxed);
                    }
                }
            });
        }
        for is_merge in [false, true] {
            s.spawn(move || {
                let mut m = connect(sock, db);
                while !cr.stop.load(Relaxed) {
                    if is_merge {
                        let _ = one(&mut m, cr, &format!("SELECT sift_merge('{tbl}', 'auto')"));
                        cr.merges.fetch_add(1, Relaxed);
                        std::thread::sleep(Duration::from_millis(200));
                    } else {
                        run(&mut m, cr, &format!("CALL sift_sync('{tbl}')"));
                        cr.drains.fetch_add(1, Relaxed);
                        std::thread::sleep(Duration::from_millis(30));
                    }
                }
            });
        }
        std::thread::sleep(Duration::from_secs(secs));
        cr.stop.store(true, Relaxed);
    });

    let mut m = connect(sock, db);
    run(&mut m, &c, &format!("CALL sift_sync('{tbl}')"));
    let want = one(&mut m, &c, &format!("SELECT COUNT(*) FROM {tbl}"));
    let got = one(&mut m, &c, &format!("SELECT sift_count('{tbl}', 'common')"));
    let (v, e) = (c.violations.load(Relaxed), c.errors.load(Relaxed));
    println!(
        "stress: {secs}s readers {nr} writers {nw}: queries {} inserts {} deletes {} drains {} merges {}; index {got} table {want}; violations {v} errors {e}",
        c.reads.load(Relaxed),
        c.inserts.load(Relaxed),
        c.deletes.load(Relaxed),
        c.drains.load(Relaxed),
        c.merges.load(Relaxed),
    );
    if got != want || v != 0 || e != 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

//! Where opening a new session's record spends its time (diagnostic for plan §5.8's start-up number).
use emptyhand_store::{Encoding, Entry, Index, SessionRecord, key};
use std::time::Instant;
fn main() {
    let home = std::env::temp_dir().join(format!("eh-opencost-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    for round in 0..8 {
        let d = home.join("sessions").join(format!("s{round}"));
        std::fs::create_dir_all(d.join(".state")).unwrap();
        std::fs::write(d.join("session.json"), r#"{"id":"s","cwd":"/w"}"#).unwrap();
        std::fs::write(d.join("transcript.json"), r#"{"items":[{"role":"user","content":"hi"}]}"#).unwrap();
        let t = Instant::now();
        let k = key(&home).unwrap();
        let t_key = t.elapsed();
        let mut rec = SessionRecord::open(&d, k.clone()).unwrap();
        let t_open = t.elapsed();
        rec.sync_from_files(&d).unwrap();
        let t_sync = t.elapsed();
        Index::new(&home, k, Encoding::Json).put(&Entry::of(&d, "s")).unwrap();
        let t_idx = t.elapsed();
        drop(rec);
        let k = key(&home).unwrap();
        let t2 = Instant::now();
        let rec = SessionRecord::open(&d, k).unwrap();
        let t_reopen = t2.elapsed();
        drop(rec);
        println!(
            "round {round}: key {:.1} | open+provision {:.1} | sync {:.1} | index {:.1} | total {:.1} ms | reopen existing {:.1} ms",
            t_key.as_secs_f64() * 1e3,
            (t_open - t_key).as_secs_f64() * 1e3,
            (t_sync - t_open).as_secs_f64() * 1e3,
            (t_idx - t_sync).as_secs_f64() * 1e3,
            t_idx.as_secs_f64() * 1e3,
            t_reopen.as_secs_f64() * 1e3
        );
    }
    let _ = std::fs::remove_dir_all(&home);
}

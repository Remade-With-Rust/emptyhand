//! Crash points for the kill-at-any-point test (plan Phase 3 exit), behind the `faults` feature, which only that test
//! turns on: no environment variable can end a program that embeds this crate. With it, `EMPTYHAND_CRASH_AT=N` ends
//! the process, as a kill would, at the Nth persistence point it passes, and `EMPTYHAND_CRASH_LOG=1` prints every
//! point passed, to see the numbering. Without it, every point is nothing.

/// The exit status a crash point ends the process with (128 + SIGKILL, as a shell reports a kill).
pub const CRASH_STATUS: i32 = 137;

#[cfg(feature = "faults")]
mod on {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TARGET: OnceLock<Option<u64>> = OnceLock::new();
    static PASSED: AtomicU64 = AtomicU64::new(0);

    fn target() -> Option<u64> {
        *TARGET.get_or_init(|| std::env::var("EMPTYHAND_CRASH_AT").ok().and_then(|v| v.parse().ok()))
    }

    /// Whether the process should die here. The caller may leave a torn write first, then call [`die`].
    pub fn hit(label: &str) -> bool {
        let Some(n) = target() else { return false };
        let passed = PASSED.fetch_add(1, Ordering::SeqCst) + 1;
        if std::env::var_os("EMPTYHAND_CRASH_LOG").is_some() {
            eprintln!("crash point {passed}: {label}");
        }
        passed == n
    }

    pub fn die(label: &str) {
        eprintln!("[crash point: {label}]");
        std::process::exit(super::CRASH_STATUS)
    }
}

#[cfg(not(feature = "faults"))]
mod on {
    #[inline(always)]
    pub fn hit(_: &str) -> bool {
        false
    }

    #[inline(always)]
    pub fn die(_: &str) {}
}

pub use on::{die, hit};

/// A crash point with nothing torn: die here when it is the one.
pub fn point(label: &str) {
    if hit(label) {
        die(label);
    }
}

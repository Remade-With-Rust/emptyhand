//! Stopping a turn from another thread: the person's Ctrl-C, or a controller. One handle cuts the open network socket
//! (even before response headers arrive), kills the running command's process group, and wakes any retry wait.

use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

type Killer = Box<dyn FnMut() + Send>;

#[derive(Default)]
struct Inner {
    flag: AtomicBool,
    wake: Mutex<()>,
    cond: Condvar,
    sockets: Mutex<Vec<TcpStream>>,
    killer: Mutex<Option<Killer>>,
}

/// A cloneable cancellation handle shared by the agent, its provider and its tools.
#[derive(Clone, Default)]
pub struct Cancel(Arc<Inner>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stop the running turn: set the flag, cut every tracked socket, kill the running command, wake sleepers.
    pub fn cancel(&self) {
        self.0.flag.store(true, Ordering::SeqCst);
        if let Ok(socks) = self.0.sockets.lock() {
            for s in socks.iter() {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
        if let Ok(mut k) = self.0.killer.lock()
            && let Some(kill) = k.as_mut()
        {
            kill();
        }
        let _guard = self.0.wake.lock();
        self.0.cond.notify_all();
    }

    pub fn is_set(&self) -> bool {
        self.0.flag.load(Ordering::SeqCst)
    }

    pub fn reset(&self) {
        self.0.flag.store(false, Ordering::SeqCst);
    }

    /// Sleep up to `seconds`; true when cancelled meanwhile (or already).
    pub fn sleep(&self, seconds: f64) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds.max(0.0));
        let mut guard = match self.0.wake.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        loop {
            if self.is_set() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            guard = match self.0.cond.wait_timeout(guard, deadline - now) {
                Ok((g, _)) => g,
                Err(p) => p.into_inner().0,
            };
        }
    }

    /// Track a socket of the call in flight so `cancel` can cut it. Fails (and cuts it) when already cancelled.
    pub fn track(&self, sock: &TcpStream) -> std::io::Result<()> {
        let clone = sock.try_clone()?;
        let mut socks = self.0.sockets.lock().map_err(|_| std::io::Error::other("cancel lock poisoned"))?;
        if self.is_set() {
            let _ = clone.shutdown(Shutdown::Both);
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
        }
        socks.push(clone);
        Ok(())
    }

    /// Forget the tracked sockets (the call is over).
    pub fn untrack_all(&self) {
        if let Ok(mut socks) = self.0.sockets.lock() {
            socks.clear();
        }
    }

    /// Register how to kill the running command. When already cancelled, it is called at once.
    pub fn set_killer(&self, mut kill: Killer) {
        let cancelled = self.is_set();
        if cancelled {
            kill();
        }
        if let Ok(mut k) = self.0.killer.lock() {
            *k = Some(kill);
        }
    }

    pub fn clear_killer(&self) {
        if let Ok(mut k) = self.0.killer.lock() {
            *k = None;
        }
    }
}

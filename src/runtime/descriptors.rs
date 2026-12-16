//! Every running container needs a few open files in the server. Raise the
//! server's own limit, and let containers start with the original one, because
//! some programs loop over all descriptors up to this limit.
use std::{io, sync::OnceLock};

/// Enough for thousands of containers, and far below any kernel maximum.
const WANTED: libc::rlim_t = 1 << 20;
static ORIGINAL: OnceLock<libc::rlimit> = OnceLock::new();

/// Call this once, before any container starts.
pub(crate) fn raise() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit only writes the supplied structure.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } < 0 {
        return;
    }
    let raised = libc::rlimit {
        rlim_cur: limit.rlim_max.min(WANTED).max(limit.rlim_cur),
        ..limit
    };
    if raised.rlim_cur == limit.rlim_cur {
        return;
    }
    // Failure only means that fewer containers can run at the same time.
    // SAFETY: setrlimit reads the supplied structure.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raised) } == 0 {
        let _ = ORIGINAL.set(limit);
    }
}

/// Call this in a child that is about to run a container's program. It costs
/// nothing in processes that never raised the limit.
pub(super) fn restore() -> io::Result<()> {
    let Some(limit) = ORIGINAL.get() else {
        return Ok(());
    };
    // SAFETY: setrlimit reads the supplied structure.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, limit) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

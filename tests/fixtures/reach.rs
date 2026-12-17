//! Built by tests/reach.rs and started inside a container. Prints what it
//! reaches outside of it. The first argument is the number of a host key.
use std::{
    env,
    ffi::{c_int, c_long, c_ulong},
};

extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn ioctl(fd: c_int, request: c_int, ...) -> c_int;
}

#[cfg(target_arch = "x86_64")]
const KEYCTL: c_long = 250;
#[cfg(target_arch = "aarch64")]
const KEYCTL: c_long = 219;
const SESSION: c_long = -3;

fn keyctl(operation: c_long, a: c_long, b: c_long, c: c_long) -> c_long {
    // SAFETY: callers pass live buffers that match the operation.
    unsafe { syscall(KEYCTL, operation, a, b, c, 0 as c_long) }
}

/// KEYCTL_READ, after KEYCTL_SEARCH or KEYCTL_LINK.
fn readable(key: c_long) -> bool {
    let mut text = [0u8; 64];
    key > 0 && keyctl(11, key, text.as_mut_ptr() as c_long, 64) > 0
}

fn main() {
    let number: c_long = env::args().nth(1).unwrap().parse().unwrap();
    let (kind, name) = (c"user".as_ptr() as c_long, c"bolt-test".as_ptr() as c_long);
    if readable(keyctl(10, SESSION, kind, name)) {
        println!("key");
    }
    if keyctl(8, number, SESSION, 0) == 0 && readable(number) {
        println!("linked key");
    } else {
        eprintln!("link: {}", std::io::Error::last_os_error());
    }
    // SAFETY: plain calls without pointers.
    if unsafe { socket(40, 1, 0) } >= 0 {
        println!("vsock");
    }
    for fd in 0..3 {
        // TIOCSTI types a character into the terminal.
        // SAFETY: the pointer names one byte.
        unsafe { ioctl(fd, 0x5412u32 as c_int, c"#".as_ptr() as c_ulong) };
    }
    println!("done");
}

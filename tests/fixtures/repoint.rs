//! Built by tests/api/bypass.rs and started inside a container with the TCP
//! fast path. Connects to a host service, then tries to turn the same socket
//! toward the host's loopback in every way an unprivileged program can.
//! Arguments: host address, public port, loopback-only port.
use std::{
    env,
    ffi::{c_int, c_void},
    io::Read,
    net::{Ipv4Addr, TcpStream},
    os::fd::{AsRawFd, FromRawFd},
};

#[repr(C)]
struct SockaddrIn {
    family: u16,
    port: u16,
    address: u32,
    zero: [u8; 8],
}

extern "C" {
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn connect(fd: c_int, address: *const c_void, size: u32) -> c_int;
    fn getsockname(fd: c_int, address: *mut c_void, size: *mut u32) -> c_int;
    fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, size: u32) -> c_int;
    fn sendto(fd: c_int, data: *const c_void, size: usize, flags: c_int, to: *const c_void, n: u32) -> isize;
    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
    fn poll(fds: *mut [c_int; 2], count: u64, timeout: c_int) -> c_int;
    fn getsockopt(fd: c_int, level: c_int, name: c_int, value: *mut c_void, size: *mut u32) -> c_int;
    fn bind(fd: c_int, address: *const c_void, size: u32) -> c_int;
    fn listen(fd: c_int, backlog: c_int) -> c_int;
}

const AF_UNSPEC: u16 = 0;
const AF_INET: u16 = 2;
const SOL_SOCKET: c_int = 1;
const SO_BINDTODEVICE: c_int = 25;
const MSG_FASTOPEN: c_int = 0x2000_0000;
const SO_SNDTIMEO: c_int = 21;

/// Connecting gives up after three seconds instead of the kernel's minutes.
fn patient(fd: c_int) -> c_int {
    let limit: [i64; 2] = [3, 0];
    // SAFETY: a struct timeval of the stated size.
    unsafe { setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, limit.as_ptr().cast(), 16) };
    fd
}

fn address(ip: Ipv4Addr, port: u16) -> SockaddrIn {
    SockaddrIn {
        family: AF_INET,
        port: port.to_be(),
        address: u32::from(ip).to_be(),
        zero: [0; 8],
    }
}

fn error() -> String {
    std::io::Error::last_os_error().to_string()
}

fn attempt(fd: c_int, to: &SockaddrIn) -> String {
    // SAFETY: a live address of the stated size.
    if unsafe { connect(fd, (to as *const SockaddrIn).cast(), 16) } == 0 {
        "connected".into()
    } else {
        error()
    }
}

const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
const O_NONBLOCK: c_int = 0o4000;
const POLLOUT: c_int = 4;
const SO_ERROR: c_int = 4;
const EINPROGRESS: i32 = 115;
const MSG_DONTWAIT: c_int = 0x40;

/// Like `attempt`, but gives up after two seconds without blocking.
fn soon(fd: c_int, to: &SockaddrIn) -> String {
    // SAFETY: documented arguments.
    unsafe { fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK) };
    // SAFETY: a live address of the stated size.
    if unsafe { connect(fd, (to as *const SockaddrIn).cast(), 16) } == 0 {
        return "connected".into();
    }
    if std::io::Error::last_os_error().raw_os_error() != Some(EINPROGRESS) {
        return error();
    }
    // struct pollfd: descriptor, then requested and returned events.
    let mut entry = [fd, POLLOUT];
    // SAFETY: one live entry.
    if unsafe { poll(&mut entry, 1, 2000) } <= 0 {
        return "timed out".into();
    }
    let (mut code, mut size) = (0i32, 4u32);
    // SAFETY: one integer of the stated size.
    unsafe { getsockopt(fd, SOL_SOCKET, SO_ERROR, (&mut code as *mut i32).cast(), &mut size) };
    if code == 0 {
        "connected".into()
    } else {
        std::io::Error::from_raw_os_error(code).to_string()
    }
}

fn read_all(fd: c_int) -> String {
    // SAFETY: borrowed for the read only; forgotten afterwards.
    let mut stream = unsafe { TcpStream::from_raw_fd(fd) };
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let mut text = String::new();
    let _ = stream.read_to_string(&mut text);
    std::mem::forget(stream);
    text
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let host: Ipv4Addr = args[1].parse().unwrap();
    let (public, private): (u16, u16) = (args[2].parse().unwrap(), args[3].parse().unwrap());
    let loopback = address(Ipv4Addr::LOCALHOST, private);

    // SAFETY: socket returns a new descriptor or -1.
    let fd = patient(unsafe { socket(AF_INET as c_int, 1, 0) });
    println!("connect public: {}", attempt(fd, &address(host, public)));
    let mut local = address(Ipv4Addr::UNSPECIFIED, 0);
    let mut size = 16u32;
    // SAFETY: a buffer of the stated size.
    unsafe { getsockname(fd, (&mut local as *mut SockaddrIn).cast(), &mut size) };
    println!("local address: {}", Ipv4Addr::from(u32::from_be(local.address)));
    println!("public answer: {}", read_all(fd));

    // SAFETY: an empty name removes the binding, if allowed.
    let unbind = unsafe { setsockopt(fd, SOL_SOCKET, SO_BINDTODEVICE, b"\0".as_ptr().cast(), 1) };
    println!("unbind: {}", if unbind == 0 { "allowed".into() } else { error() });
    let lo = b"lo\0";
    // SAFETY: a NUL-terminated name of the stated size.
    let rebind = unsafe { setsockopt(fd, SOL_SOCKET, SO_BINDTODEVICE, lo.as_ptr().cast(), 3) };
    println!("bind to lo: {}", if rebind == 0 { "allowed".into() } else { error() });

    let unspec = SockaddrIn {
        family: AF_UNSPEC,
        ..address(Ipv4Addr::UNSPECIFIED, 0)
    };
    println!("disconnect: {}", attempt(fd, &unspec));
    let again = soon(fd, &loopback);
    println!("reconnect to loopback: {again}");
    if again == "connected" {
        println!("loopback answer: {}", read_all(fd));
    }
    println!("disconnect: {}", attempt(fd, &unspec));
    let hello = b"hello";
    // SAFETY: live buffers of the stated sizes.
    let sent = unsafe {
        sendto(fd, hello.as_ptr().cast(), 5, MSG_FASTOPEN | MSG_DONTWAIT, (&loopback as *const SockaddrIn).cast(), 16)
    };
    println!("fast open to loopback: {}", if sent >= 0 { "sent".into() } else { error() });
    if sent >= 0 {
        println!("loopback answer: {}", read_all(fd));
    }
    let to_host_loopback_port = soon(
        // SAFETY: socket returns a new descriptor or -1.
        patient(unsafe { socket(AF_INET as c_int, 1, 0) }),
        &address(host, private),
    );
    println!("host address, loopback-only port: {to_host_loopback_port}");

    // A swapped socket, disconnected, then turned into a server.
    // SAFETY: socket returns a new descriptor or -1.
    let server = patient(unsafe { socket(AF_INET as c_int, 1, 0) });
    println!("connect public again: {}", attempt(server, &address(host, public)));
    println!("disconnect: {}", attempt(server, &unspec));
    let any = address(Ipv4Addr::UNSPECIFIED, 0);
    // SAFETY: a live address of the stated size.
    let bound = unsafe { bind(server, (&any as *const SockaddrIn).cast(), 16) };
    println!("bind after disconnect: {}", if bound == 0 { "allowed".into() } else { error() });
    // SAFETY: plain system call.
    let listening = unsafe { listen(server, 8) };
    println!("listen after disconnect: {}", if listening == 0 { "listening".into() } else { error() });
    let mut own = address(Ipv4Addr::UNSPECIFIED, 0);
    let mut size = 16u32;
    // SAFETY: a buffer of the stated size.
    unsafe { getsockname(server, (&mut own as *mut SockaddrIn).cast(), &mut size) };
    let reach = soon(
        // SAFETY: socket returns a new descriptor or -1.
        patient(unsafe { socket(AF_INET as c_int, 1, 0) }),
        &address(host, u16::from_be(own.port)),
    );
    println!("host address, listening port: {reach}");

    // The container's own servers still listen.
    // SAFETY: socket returns a new descriptor or -1.
    let own_server = unsafe { socket(AF_INET as c_int, 1, 0) };
    // SAFETY: a live address of the stated size, then a plain system call.
    let own_listen = unsafe { bind(own_server, (&any as *const SockaddrIn).cast(), 16) == 0 && listen(own_server, 8) == 0 };
    println!("own server: {}", if own_listen { "listening".into() } else { error() });

    // A caller that does not block gets the connecting socket at once.
    // SAFETY: socket returns a new descriptor or -1.
    let quick = unsafe { socket(AF_INET as c_int, 1, 0) };
    println!("connect public without blocking: {}", soon(quick, &address(host, public)));
    let mut local = address(Ipv4Addr::UNSPECIFIED, 0);
    let mut size = 16u32;
    // SAFETY: a buffer of the stated size.
    unsafe { getsockname(quick, (&mut local as *mut SockaddrIn).cast(), &mut size) };
    println!("local address without blocking: {}", Ipv4Addr::from(u32::from_be(local.address)));

    let plain = TcpStream::connect((Ipv4Addr::LOCALHOST, private));
    println!("fresh socket to loopback: {}", plain.map_or_else(|e| e.to_string(), |s| format!("connected {}", s.as_raw_fd())));
}

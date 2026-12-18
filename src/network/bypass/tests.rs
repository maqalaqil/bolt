use super::*;
use std::os::fd::FromRawFd;

fn subnet(text: &str) -> Subnet {
    let (gateway, prefix) = text.split_once('/').unwrap();
    Subnet {
        gateway: gateway.parse().unwrap(),
        prefix: prefix.parse().unwrap(),
    }
}

#[test]
fn only_ordinary_outside_addresses_take_the_fast_path() {
    let own = [subnet("10.0.2.1/24"), subnet("172.18.0.1/16")];
    for refused in [
        "127.0.0.1",
        "127.1.2.3",
        "0.0.0.0",
        "0.1.2.3",
        "169.254.169.254",
        "224.0.0.1",
        "239.255.255.250",
        "240.0.0.1",
        "255.255.255.255",
        "10.0.2.5",
        "172.18.3.4",
        "192.0.0.53",
    ] {
        assert!(!eligible(refused.parse().unwrap(), &own), "{refused}");
    }
    for allowed in ["1.1.1.1", "192.168.5.15", "10.0.3.1", "172.19.0.1"] {
        assert!(eligible(allowed.parse().unwrap(), &own), "{allowed}");
    }
}

#[test]
fn options_take_out_only_the_bypass_flag() {
    let all = ["--tcp-bypass", "--no-standby"].map(std::ffi::OsString::from);
    let (wanted, rest) = options(all.into_iter());
    assert!(wanted);
    assert_eq!(rest.collect::<Vec<_>>(), ["--no-standby"]);
}

/// A socket tied to the outside interface reaches the host's address but
/// never its loopback, and the binding cannot be changed without
/// privileges. The fast path relies on this.
#[test]
fn a_socket_bound_to_the_outside_interface_never_reaches_loopback() {
    let skip = |why: &str| {
        assert!(std::env::var_os("CI").is_none(), "must run on CI: {why}");
        eprintln!("skipped: {why}");
    };
    let Ok(host) = Interface::find() else {
        return skip("no default route");
    };
    let Some(&address) = host.addresses.iter().next() else {
        return skip("no outside address");
    };
    let local = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let every = std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let attempt = |to: Ipv4Addr, port: u16| {
        let socket = open_tcp().unwrap();
        bind_to_device(&socket, &host.name).unwrap();
        let unbound = set_option(&socket, libc::SOL_SOCKET, libc::SO_BINDTODEVICE, 0);
        let result = connect_and_wait(&socket, std::net::SocketAddrV4::new(to, port), || false);
        (result, unbound)
    };
    let port = |l: &std::net::TcpListener| l.local_addr().unwrap().port();
    for (to, listener) in [
        (Ipv4Addr::LOCALHOST, &local),
        (Ipv4Addr::new(127, 0, 0, 2), &every),
        (Ipv4Addr::UNSPECIFIED, &local),
        (address, &local),
    ] {
        let (result, _) = attempt(to, port(listener));
        assert!(result.is_err(), "{to} reached a loopback service");
    }
    let (result, unbound) = attempt(address, port(&every));
    result.expect("the host's own address");
    if unsafe { libc::geteuid() } != 0 {
        assert!(
            unbound.is_err(),
            "an unprivileged process removed the binding"
        );
    }
}

fn listen_local() -> std::net::TcpListener {
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
}

fn address_of(listener: &std::net::TcpListener) -> std::net::SocketAddrV4 {
    match listener.local_addr().unwrap() {
        std::net::SocketAddr::V4(address) => address,
        std::net::SocketAddr::V6(_) => unreachable!(),
    }
}

fn disconnect(socket: &OwnedFd) -> io::Result<()> {
    // SAFETY: all-zero with family AF_UNSPEC asks to disconnect.
    let mut raw: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    raw.sin_family = libc::AF_UNSPEC as _;
    let size = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: a live address of the stated size.
    check(unsafe { libc::connect(socket.as_raw_fd(), (&raw const raw).cast(), size) }.into())
        .map(drop)
}

fn local_port(socket: &OwnedFd) -> u16 {
    // SAFETY: all-zero is a valid address buffer.
    let mut name: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut size = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: the buffer and its size are stated.
    unsafe { libc::getsockname(socket.as_raw_fd(), (&raw mut name).cast(), &mut size) };
    u16::from_be(name.sin_port)
}

/// A swapped socket keeps the port it was given: after a disconnect it can
/// take no other port of the host.
#[test]
fn a_disconnected_swapped_socket_keeps_its_port() {
    let peer = listen_local();
    let socket = open_tcp().unwrap();
    let pinned = pin_port(&socket).unwrap();
    connect_and_wait(&socket, address_of(&peer), || true).expect("the peer");
    disconnect(&socket).unwrap();
    // SAFETY: all-zero is valid for this plain structure.
    let mut raw: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    raw.sin_family = libc::AF_INET as _;
    let size = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: a live address of the stated size.
    let bound = unsafe { libc::bind(socket.as_raw_fd(), (&raw const raw).cast(), size) };
    assert!(bound < 0, "the socket moved to another port");
    assert_eq!(local_port(&socket), pinned);
}

fn listen_request(fd: RawFd) -> libc::seccomp_notif {
    // SAFETY: all-zero is a valid request.
    let mut request: libc::seccomp_notif = unsafe { std::mem::zeroed() };
    // SAFETY: gettid has no failure mode.
    request.pid = unsafe { libc::gettid() } as u32;
    request.data.nr = libc::SYS_listen as i32;
    request.data.args[0] = fd as u64;
    request.data.args[1] = 8;
    request
}

fn listening(socket: &OwnedFd) -> bool {
    option(socket, libc::SOL_SOCKET, libc::SO_ACCEPTCONN) == Some(1)
}

/// A socket of the host's network never listens for a container, and a
/// descriptor that is no socket is refused. The container's own sockets
/// listen as asked: that needs the server's capabilities over the
/// container's network, so tests/api/bypass.rs checks it ("own server").
#[test]
fn sockets_of_the_host_never_listen_for_a_container() {
    let host = fs::metadata("/proc/thread-self/ns/net").unwrap().ino();
    let swapped = open_tcp().unwrap();
    pin_port(&swapped).unwrap();
    let refused = listen_for(&listen_request(swapped.as_raw_fd()), host);
    assert_eq!(refused, libc::EOPNOTSUPP);
    assert!(!listening(&swapped));
    // Also when the socket's network cannot be read, as for a server
    // without rights over the host's network.
    let unknown = listen_for(&listen_request(swapped.as_raw_fd()), host ^ 1);
    if unknown != 0 {
        assert_eq!(unknown, libc::EOPNOTSUPP);
        assert!(!listening(&swapped));
    }
    let file = fs::File::open("/proc/self/status").unwrap();
    let not_socket = listen_for(&listen_request(file.as_raw_fd()), host ^ 1);
    // EBADF where the kernel checks the descriptor by its link (before 6.9).
    assert!(
        [libc::EOPNOTSUPP, libc::EBADF].contains(&not_socket),
        "{not_socket}"
    );
}

/// A refused attempt that ends before the handover reports its error, not
/// a connection: reading the error once clears it.
#[test]
fn an_early_refusal_is_reported_once_and_kept() {
    let closed = listen_local();
    let target = address_of(&closed);
    drop(closed);
    let socket = open_tcp().unwrap();
    set_blocking(&socket, false).unwrap();
    let _ = start_connect(&socket, target);
    let first = loop {
        if let Some(result) = outcome(&socket, 1000) {
            break result;
        }
    };
    assert!(first.is_err(), "nothing listens there");
    // A second read would wrongly report success: that is why the server
    // keeps the first one.
    assert!(matches!(outcome(&socket, 0), Some(Ok(()))));
}

/// Run the system call filter on one call, as the kernel would.
fn verdict(program: &[libc::sock_filter], arch: u32, nr: u32) -> u32 {
    let (mut pc, mut a) = (0usize, 0u32);
    loop {
        let op = program[pc];
        let code = u32::from(op.code);
        match code {
            c if c == libc::BPF_LD | libc::BPF_W | libc::BPF_ABS => {
                a = if op.k == ARCH { arch } else { nr };
                pc += 1;
            }
            c if c == libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K => {
                pc += 1 + usize::from(if a == op.k { op.jt } else { op.jf });
            }
            c if c == libc::BPF_RET | libc::BPF_K => return op.k,
            other => panic!("unexpected instruction {other:#x}"),
        }
    }
}

#[test]
fn the_filter_reports_connect_and_listen_and_refuses_io_uring() {
    let program = program();
    let native = |nr: libc::c_long| verdict(&program, AUDIT_ARCH, nr as u32);
    assert_eq!(native(libc::SYS_connect), libc::SECCOMP_RET_USER_NOTIF);
    assert_eq!(native(libc::SYS_listen), libc::SECCOMP_RET_USER_NOTIF);
    assert_eq!(
        native(libc::SYS_io_uring_setup),
        libc::SECCOMP_RET_ERRNO | libc::EPERM as u32
    );
    for other in [
        libc::SYS_bind,
        libc::SYS_sendto,
        libc::SYS_read,
        libc::SYS_socket,
    ] {
        assert_eq!(native(other), libc::SECCOMP_RET_ALLOW);
    }
    // Another architecture goes its usual way.
    let foreign = AUDIT_ARCH ^ 1;
    let other = verdict(&program, foreign, libc::SYS_connect as u32);
    assert_eq!(other, libc::SECCOMP_RET_ALLOW);
}

#[test]
fn waiting_connections_are_limited_per_container_and_in_all() {
    static ALL: AtomicUsize = AtomicUsize::new(0);
    let (one, two) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let mut held: Vec<Slot> = (0..3)
        .map(|_| Slot::take_from(&one, &ALL, 3, 5).unwrap())
        .collect();
    assert!(Slot::take_from(&one, &ALL, 3, 5).is_none(), "per container");
    held.extend((0..2).map(|_| Slot::take_from(&two, &ALL, 3, 5).unwrap()));
    assert!(Slot::take_from(&two, &ALL, 3, 5).is_none(), "in all");
    assert_eq!(
        (one.load(Ordering::Acquire), two.load(Ordering::Acquire)),
        (3, 2)
    );
    held.truncate(1);
    assert_eq!(ALL.load(Ordering::Acquire), 1);
    assert!(Slot::take_from(&two, &ALL, 3, 5).is_some());
    drop(held);
    assert_eq!(ALL.load(Ordering::Acquire), 0);
}

#[test]
fn routes_of_the_container_keep_their_destinations_inside() {
    let text =
        "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
        eth0\t00000000\t010012AC\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
        eth0\t000012AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n\
        eth1\t0003000A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n\
        eth0\t350000C0\t010012AC\t0007\t0\t0\t0\tFFFFFFFF\t0\t0\t0\n";
    let table = parse_routes(text);
    assert_eq!(table.len(), 3, "the default route is left out");
    let mut routes = Routes {
        read: Some(CHANGES.load(Ordering::Acquire)),
        table,
    };
    let inside = |routes: &mut Routes, ip: &str| routes.cover(0, ip.parse().unwrap());
    for ip in ["172.18.9.9", "10.0.3.200", "192.0.0.53"] {
        assert!(inside(&mut routes, ip), "{ip}");
    }
    for ip in ["1.1.1.1", "10.0.4.1", "192.0.0.54"] {
        assert!(!inside(&mut routes, ip), "{ip}");
    }
    // After a change the routes are read again; unreadable ones keep every
    // destination inside.
    networks_change();
    assert!(inside(&mut routes, "1.1.1.1"));
}

/// Fork a child that runs `body` with only raw system calls and returns its
/// exit status, or panics after ten seconds.
/// The child first closes its copies of `foreign`: descriptors that other
/// threads of the test use.
fn in_child(foreign: &[RawFd], body: impl FnOnce() -> i32) -> i32 {
    // SAFETY: the child runs only `body` and then _exit.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        for &fd in foreign {
            // SAFETY: the child's own copy.
            unsafe { libc::close(fd) };
        }
        let code = body();
        // SAFETY: end the child without running the parent's handlers.
        unsafe { libc::_exit(code) }
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut status = 0;
    // SAFETY: our own child.
    while unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } == 0 {
        if Instant::now() > deadline {
            // SAFETY: our own child.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            panic!("the child did not end");
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(libc::WIFEXITED(status), "status {status}");
    libc::WEXITSTATUS(status)
}

fn no_new_privileges() {
    // SAFETY: documented arguments.
    unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
}

/// The container must not run if the server never took its filter: every
/// connect() would fail.
#[test]
fn a_filter_that_nobody_takes_over_stops_the_start() {
    for taken in [true, false] {
        let (server, container) = UnixStream::pair().unwrap();
        let foreign = [server.as_raw_fd()];
        let answer = thread::spawn(move || {
            let listener = receive_descriptor(&server).unwrap();
            assert!(listener.is_some());
            if taken {
                std::io::Write::write_all(&mut &server, b"A").unwrap();
            }
            // Dropped without an answer: the server ended or failed.
            drop(server);
            listener
        });
        let code = in_child(&foreign, || {
            no_new_privileges();
            i32::from(install(container).is_err())
        });
        answer.join().unwrap();
        assert_eq!(code, i32::from(!taken), "taken {taken}");
    }
}

/// After the server ends, its watcher lets every connection take the usual
/// path, so that containers which outlive it keep their network.
#[test]
fn after_the_server_ends_connections_take_the_usual_path() {
    let (server, watcher) = UnixStream::pair().unwrap();
    let watcher_fd = watcher.as_raw_fd();
    let serving = thread::spawn(move || watch::serve(&watcher));
    let service = listen_local();
    let to = address_of(&service);
    // SAFETY: all-zero is valid for this plain structure.
    let mut raw: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    raw.sin_family = libc::AF_INET as _;
    raw.sin_port = to.port().to_be();
    raw.sin_addr.s_addr = u32::from(*to.ip()).to_be();
    let program = program();
    let fprog = libc::sock_fprog {
        len: program.len() as u16,
        filter: program.as_ptr().cast_mut(),
    };
    let (parent, child) = UnixStream::pair().unwrap();
    let foreign = [server.as_raw_fd(), watcher_fd, parent.as_raw_fd()];
    let handover = thread::spawn(move || {
        let listener = receive_descriptor(&parent).unwrap().unwrap();
        send_descriptor(&server, &listener).unwrap();
        drop(listener);
        // The child is now blocked in connect(): only the watcher could
        // answer, and it must not while the server lives.
        thread::sleep(Duration::from_millis(300));
        let early = parent.set_nonblocking(true).is_ok()
            && std::io::Read::read(&mut &parent, &mut [0u8]).is_ok();
        drop(server);
        early
    });
    let code = in_child(&foreign, || {
        no_new_privileges();
        // SAFETY: a valid program that outlives the call.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                1,
                libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
                std::ptr::from_ref(&fprog),
            )
        };
        if fd < 0 {
            return 2;
        }
        // SAFETY: the kernel returned a new descriptor.
        let listener = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
        if send_descriptor(&child, &listener).is_err() {
            return 3;
        }
        drop(listener);
        // SAFETY: plain system calls with live buffers.
        unsafe {
            let socket = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
            let size = size_of::<libc::sockaddr_in>() as libc::socklen_t;
            if libc::connect(socket, (&raw const raw).cast(), size) != 0 {
                return 4;
            }
            libc::write(child.as_raw_fd(), b"x".as_ptr().cast(), 1);
        }
        0
    });
    assert_eq!(code, 0, "the connection failed");
    assert!(
        !handover.join().unwrap(),
        "the watcher answered while the server lived"
    );
    serving.join().unwrap().unwrap();
}

/// Only a fresh IPv4 TCP socket is swapped: not UDP, IPv6, a bound or a
/// listening socket.
#[test]
fn only_fresh_ipv4_tcp_sockets_qualify() {
    let fresh = open_tcp().unwrap();
    assert!(unbound_tcp(&fresh));
    let udp: OwnedFd = std::net::UdpSocket::bind("0.0.0.0:0").unwrap().into();
    assert!(!unbound_tcp(&udp));
    // SAFETY: socket returns a new descriptor or -1.
    let v6 = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if v6 >= 0 {
        // SAFETY: a new descriptor that nothing else owns.
        let v6 = unsafe { OwnedFd::from_raw_fd(v6) };
        assert!(!unbound_tcp(&v6));
    }
    let bound = open_tcp().unwrap();
    pin_port(&bound).unwrap();
    assert!(!unbound_tcp(&bound));
    let listening: OwnedFd = listen_local().into();
    assert!(!unbound_tcp(&listening));
}

/// Fresh values are read once; a changed option is still copied.
#[test]
fn changed_options_are_copied_to_the_replacement() {
    let from = open_tcp().unwrap();
    set_option(&from, libc::IPPROTO_TCP, libc::TCP_NODELAY, 1).unwrap();
    set_option(&from, libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1).unwrap();
    for _ in 0..2 {
        let to = open_tcp().unwrap();
        copy_options(&from, &to);
        assert_eq!(option(&to, libc::IPPROTO_TCP, libc::TCP_NODELAY), Some(1));
        assert_eq!(option(&to, libc::SOL_SOCKET, libc::SO_KEEPALIVE), Some(1));
        assert_eq!(option(&to, libc::SOL_SOCKET, libc::SO_REUSEADDR), Some(0));
    }
}

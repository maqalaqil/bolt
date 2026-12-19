use super::{clean::Fresh, *};
use std::{io::Write, net::Ipv4Addr, os::fd::AsRawFd};

#[allow(dead_code)]
#[path = "../../../tests/fixtures/plant.rs"]
mod plant;

/// What a container may leave: each must either keep the namespace from
/// reuse, or be gone after the check.
const ITEMS: [&str; 11] = [
    "link",
    "address",
    "route",
    "rule",
    "neighbour",
    "qdisc",
    "ipsec",
    "nftables",
    "sysctl",
    "loopback",
    "timewait",
];
/// Leftovers that outlive the container's own devices, so the check must
/// find them.
const FOUND: [&str; 10] = [
    "link", "address", "route", "rule", "qdisc", "ipsec", "nftables", "sysctl", "loopback",
    "timewait",
];
/// Leftovers that every kernel with network namespaces can hold.
const ALWAYS: [&str; 8] = [
    "link", "address", "route", "rule", "qdisc", "sysctl", "loopback", "timewait",
];

/// Run `body` in a child that owns a user namespace with root mapped to the
/// caller. Code 2 means such namespaces are not available here.
fn in_user_namespace(body: impl FnOnce() -> i32) -> Option<i32> {
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    // SAFETY: the child only makes system calls and runs the body.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        let entered = unsafe { libc::unshare(libc::CLONE_NEWUSER) } == 0
            && std::fs::write("/proc/self/setgroups", "deny").is_ok()
            && std::fs::write("/proc/self/uid_map", format!("0 {uid} 1")).is_ok()
            && std::fs::write("/proc/self/gid_map", format!("0 {gid} 1")).is_ok()
            && unsafe { libc::unshare(libc::CLONE_NEWNET) } == 0;
        let code = match entered {
            // A failed check must end this child, never the copied harness.
            true => std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).unwrap_or(1),
            false => 2,
        };
        let _ = std::io::stdout().flush();
        unsafe { libc::_exit(code) }
    }
    let mut status = 0;
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    let code = libc::WEXITSTATUS(status);
    (code != 2).then_some(code)
}

/// A namespace as a container leaves it: loopback up, a cable, and maybe a
/// leftover. Returns a handle and whether the leftover was planted.
fn container(home: &File, item: Option<&str>) -> (OwnedFd, bool) {
    assert_eq!(unsafe { libc::unshare(libc::CLONE_NEWNET) }, 0);
    let mut batch = crate::network::netlink::Batch::new();
    batch.enable(1);
    crate::network::netlink::configure(&batch).unwrap();
    crate::network::allow_low_ports().unwrap();
    let cable = std::process::Command::new("ip")
        .args([
            "link", "add", "eth0", "type", "veth", "peer", "name", "peer0",
        ])
        .status();
    assert!(cable.is_ok_and(|status| status.success()), "ip link add");
    let planted = item.is_none_or(|item| match plant::plant(item) {
        Ok(()) => true,
        Err(error) => {
            println!("could not plant {item}: {error}");
            false
        }
    });
    let namespace = File::open("/proc/thread-self/ns/net").unwrap();
    assert_eq!(
        unsafe { libc::setns(home.as_raw_fd(), libc::CLONE_NEWNET) },
        0
    );
    (namespace.into(), planted)
}

/// What a container finds in `namespace`, without what differs by nature.
fn seen(home: &File, namespace: &OwnedFd) -> String {
    assert_eq!(
        unsafe { libc::setns(namespace.as_raw_fd(), libc::CLONE_NEWNET) },
        0
    );
    let text = plant::report_text().unwrap();
    assert_eq!(
        unsafe { libc::setns(home.as_raw_fd(), libc::CLONE_NEWNET) },
        0
    );
    let lines = text.lines().filter(|line| !line.starts_with("identity"));
    lines.collect::<Vec<_>>().join("\n")
}

#[test]
fn no_leftover_reaches_the_next_container() {
    let code = in_user_namespace(|| {
        let home = File::open("/proc/thread-self/ns/net").unwrap();
        let fresh = Fresh::measure(&home).unwrap();
        let (empty, _) = container(&home, None);
        // What a container sees in a namespace that was just made.
        let (made, _) = container(&home, None);
        assert!(fresh.clean(&home, &made).unwrap());
        let expected = seen(&home, &made);
        assert!(fresh.clean(&home, &empty).unwrap(), "a clean namespace");
        let mut failed = 0;
        for (bit, item) in ITEMS.iter().enumerate() {
            let (namespace, planted) = container(&home, Some(item));
            if !planted {
                // Planting needs kernel parts that this machine lacks.
                assert!(!ALWAYS.contains(item), "{item} must be planted");
                continue;
            }
            let reused = fresh.clean(&home, &namespace).unwrap();
            let clean = !reused || seen(&home, &namespace) == expected;
            if !clean || (reused && FOUND.contains(item)) {
                println!("{item}: reused {reused}\n{}", seen(&home, &namespace));
                failed |= 1 << bit;
            }
        }
        println!("failed items: {failed:#x}");
        i32::from(failed != 0)
    });
    match code {
        None => println!("no user namespaces with networks here"),
        Some(code) => assert_eq!(code, 0),
    }
}

#[test]
fn keys_and_numbers_cross_the_channel_with_a_descriptor() {
    let (a, b) = UnixDatagram::pair().unwrap();
    let file = File::open("/proc/self/ns/net").unwrap();
    send(&a, 7, 3, file.as_raw_fd()).unwrap();
    let (key, number, fd) = receive(&b).unwrap();
    assert_eq!((key, number), (7, 3));
    let same = |fd: RawFd| std::fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
    assert_eq!(same(fd.as_raw_fd()), same(file.as_raw_fd()));
    // A datagram without a descriptor is refused.
    a.send(&[0; 12]).unwrap();
    assert!(receive(&b).is_err());
}

#[test]
fn reuse_stays_within_the_same_networks() {
    let _ = HELPER.set(UnixDatagram::pair().unwrap().0);
    let one = |name: &str, subnet: &str| vec![(name.to_owned(), subnet.to_owned())];
    let a = Plan::new(true, &one("a", "10.0.0.0/24")).unwrap();
    let again = Plan::new(true, &one("a", "10.0.0.0/24")).unwrap();
    let other = Plan::new(true, &one("b", "10.0.0.0/24")).unwrap();
    let moved = Plan::new(true, &one("a", "10.0.1.0/24")).unwrap();
    assert_eq!(a.key, again.key);
    assert_ne!(a.key, other.key);
    assert_ne!(a.key, moved.key);
    let both = [one("a", "x"), one("b", "y")].concat();
    let swapped = [one("b", "y"), one("a", "x")].concat();
    assert_eq!(
        Plan::new(true, &both).unwrap().key,
        Plan::new(true, &swapped).unwrap().key
    );
    // More privileges, or no network, never take part.
    assert!(Plan::new(false, &one("a", "x")).is_none() || test_any());
    assert!(Plan::new(true, &[]).is_none());
}

#[test]
fn a_namespace_with_another_user_is_forgotten() {
    let file = File::open("/proc/self/ns/net").unwrap();
    let plan = Plan { key: 1 };
    let me = std::process::id() as libc::pid_t;
    plan.pin(me, None);
    assert!(RUNNING.with_borrow(|running| running.contains_key(&me)));
    // Lent through a pidfd of the container's process.
    let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, me, 0) } as RawFd;
    if pidfd >= 0 {
        let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd) };
        lent(&pidfd);
        assert!(!RUNNING.with_borrow(|running| running.contains_key(&me)));
    }
    plan.pin(
        me,
        Some(Reused {
            namespace: file.into(),
            first: 2,
        }),
    );
    forget(me);
    assert!(!RUNNING.with_borrow(|running| running.contains_key(&me)));
}

/// One netlink attribute, padded.
fn attribute(kind: u16, value: &[u8]) -> Vec<u8> {
    let mut out = ((value.len() + 4) as u16).to_ne_bytes().to_vec();
    out.extend(kind.to_ne_bytes());
    out.extend(value);
    out.resize(out.len().next_multiple_of(4), 0);
    out
}

/// A tracked UDP flow, as ctnetlink takes it.
fn track(from: [u8; 4], to: [u8; 4]) -> io::Result<()> {
    let tuple = |a: [u8; 4], b: [u8; 4], sport: u16, dport: u16| {
        let ip = [attribute(1, &a), attribute(2, &b)].concat();
        let proto = [
            attribute(1, &[libc::IPPROTO_UDP as u8]),
            attribute(2, &sport.to_be_bytes()),
            attribute(3, &dport.to_be_bytes()),
        ]
        .concat();
        [attribute(1 | 0x8000, &ip), attribute(2 | 0x8000, &proto)].concat()
    };
    let mut batch = crate::network::netlink::Batch::new();
    batch.message(1 << 8, 0x400 | 0x200 | 4, &[libc::AF_INET as u8, 0, 0, 0]);
    batch.attribute(1 | 0x8000, &tuple(from, to, 4000, 53));
    batch.attribute(2 | 0x8000, &tuple(to, from, 53, 4000));
    batch.attribute(7, &100u32.to_be_bytes());
    crate::network::netlink::Socket::open(libc::NETLINK_NETFILTER)?.run(&batch)
}

#[test]
fn connections_of_a_given_back_address_are_forgotten() {
    let code = in_user_namespace(|| {
        let (old, other) = ([10, 9, 0, 2], [10, 9, 0, 3]);
        let outside = [192, 0, 2, 1];
        if let Err(error) = track(old, outside).and_then(|()| track(outside, other)) {
            println!("no connection tracking here: {error}");
            return 3;
        }
        assert_eq!(conntrack::forget(Ipv4Addr::from(old)).unwrap(), 1);
        // The other address keeps its connection.
        assert_eq!(conntrack::forget(Ipv4Addr::from(old)).unwrap(), 0);
        assert_eq!(conntrack::forget(Ipv4Addr::from(other)).unwrap(), 1);
        0
    });
    match code {
        None => println!("no user namespaces with networks here"),
        Some(3) => (),
        Some(code) => assert_eq!(code, 0),
    }
}

#[test]
fn a_namespace_that_another_process_joined_is_dropped() {
    let code = in_user_namespace(|| {
        let home = File::open("/proc/thread-self/ns/net").unwrap();
        let fresh = Fresh::measure(&home).unwrap();
        let (namespace, _) = container(&home, None);
        // SAFETY: the child joins the namespace and waits to be killed.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            unsafe {
                libc::setns(namespace.as_raw_fd(), libc::CLONE_NEWNET);
                loop {
                    libc::pause();
                }
            }
        }
        // Wait until it is in.
        let wanted = std::fs::read_link(format!("/proc/self/fd/{}", namespace.as_raw_fd()));
        let path = format!("/proc/{pid}/ns/net");
        while std::fs::read_link(&path).ok() != wanted.as_ref().ok().cloned() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let joined = fresh.clean(&home, &namespace).unwrap();
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
        let alone = fresh.clean(&home, &namespace).unwrap();
        i32::from(joined || !alone)
    });
    if let Some(code) = code {
        assert_eq!(code, 0);
    }
}

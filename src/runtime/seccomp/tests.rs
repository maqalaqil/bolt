use super::{
    bpf::{Arch, ARM, ARM64, HOST, I386, X86_64},
    table::CALLS,
    *,
};
use std::collections::BTreeSet;

/// Run a program the way the kernel does, for one system call.
fn run(program: &[u64], arch: Arch, number: u32, args: [u64; 6]) -> u32 {
    let mut data = vec![number, arch.audit, 0, 0];
    data.extend(args.iter().flat_map(|a| [*a as u32, (*a >> 32) as u32]));
    let (mut at, mut value) = (0, 0u32);
    loop {
        let instruction = program[at];
        let operand = (instruction >> 32) as u32;
        let (yes, no) = ((instruction >> 16) as u8, (instruction >> 24) as u8);
        let mut branch = |taken| at += usize::from(if taken { yes } else { no });
        match instruction as u16 {
            0x20 => value = data[operand as usize / 4],
            0x54 => value &= operand,
            0x05 => at += operand as usize,
            0x15 => branch(value == operand),
            0x25 => branch(value > operand),
            0x35 => branch(value >= operand),
            0x06 => return operand,
            code => panic!("unexpected instruction {code:#x}"),
        }
        at += 1;
    }
}

fn number(arch: Arch, name: &str) -> u32 {
    let index = CALLS.binary_search_by_key(&name, |(n, _)| n).unwrap();
    CALLS[index].1[arch.column].try_into().unwrap()
}

/// The action for a named call with its first arguments.
fn act(filter: &Filter, arch: Arch, name: &str, args: &[u64]) -> u32 {
    let mut all = [0; 6];
    all[..args.len()].copy_from_slice(args);
    run(&filter.program, arch, number(arch, name), all)
}

fn filter(options: &[&str], caps: &[&str]) -> Filter {
    let mut privileges = Privileges::default();
    for option in options {
        privileges.security(option).unwrap();
    }
    privileges.add = caps.iter().map(|c| format!("CAP_{c}")).collect();
    Filter::new(&privileges, false).unwrap()
}

#[test]
fn the_prepared_programs_are_current() {
    const DEFAULT: u64 = crate::runtime::capabilities::DEFAULT;
    let mut outdated = Vec::new();
    for (name, arches, caps, current) in [
        (
            "X86_64_DEFAULT",
            [X86_64, I386],
            DEFAULT,
            builtin::X86_64_DEFAULT,
        ),
        ("X86_64_NONE", [X86_64, I386], 0, builtin::X86_64_NONE),
        (
            "ARM64_DEFAULT",
            [ARM64, ARM],
            DEFAULT,
            builtin::ARM64_DEFAULT,
        ),
        ("ARM64_NONE", [ARM64, ARM], 0, builtin::ARM64_NONE),
    ] {
        let mut rules = permanent(false);
        rules.extend(defaults::rules(caps, arches[0]));
        let program = bpf::compile(&rules, DENY, &arches).unwrap();
        if program != current {
            // Paste this into the module.
            eprintln!("PROGRAM {name}");
            for line in program.chunks(4) {
                let line: Vec<_> = line.iter().map(|i| format!("{i:#x}")).collect();
                eprintln!("    {},", line.join(", "));
            }
            eprintln!("END");
            outdated.push(name);
        }
    }
    assert!(
        outdated.is_empty(),
        "builtin.rs is out of date: {outdated:?}"
    );
}

#[test]
fn the_table_is_sorted_and_has_no_shared_numbers() {
    assert!(CALLS.windows(2).all(|pair| pair[0].0 < pair[1].0));
    for arch in [X86_64, I386, ARM64, ARM] {
        let mut seen = BTreeSet::new();
        for (name, numbers) in CALLS {
            let number = numbers[arch.column];
            let alias = matches!(*name, "arm_sync_file_range" | "sync_file_range2");
            assert!(
                number < 0 || alias || seen.insert(number),
                "{name} {number}"
            );
        }
    }
}

#[test]
fn the_default_refuses_dangerous_calls_on_both_architectures() {
    let filter = filter(&[], &[]);
    for arch in HOST {
        for name in ["read", "execve", "mmap2", "clock_gettime64", "ptrace"] {
            let index = CALLS.binary_search_by_key(&name, |(n, _)| n).unwrap();
            if CALLS[index].1[arch.column] >= 0 {
                assert_eq!(act(&filter, arch, name, &[]), ALLOW, "{name}");
            }
        }
        for name in [
            "bpf",
            "mount",
            "unshare",
            "setns",
            "io_uring_setup",
            "userfaultfd",
            "perf_event_open",
            "kexec_load",
            "init_module",
            "open_by_handle_at",
        ] {
            assert_eq!(act(&filter, arch, name, &[]), DENY, "{name}");
        }
        for name in ["clone3", "keyctl", "add_key", "request_key"] {
            assert_eq!(act(&filter, arch, name, &[]), MISSING, "{name}");
        }
        assert_eq!(act(&filter, arch, "clone", &[0x11]), ALLOW);
        assert_eq!(act(&filter, arch, "clone", &[0x1000_0011]), DENY);
        for (family, action) in [(1, ALLOW), (2, ALLOW), (10, ALLOW), (16, ALLOW)] {
            assert_eq!(act(&filter, arch, "socket", &[family]), action);
        }
        for family in [3, 38, 40, 46, 1 << 32 | 40] {
            assert_eq!(act(&filter, arch, "socket", &[family]), DENY, "{family}");
        }
        // Newer than every known call.
        assert_eq!(run(&filter.program, arch, 5000, [0; 6]), MISSING);
    }
    let foreign = Arch {
        audit: 0xc000_00f3,
        column: 0,
    };
    assert_eq!(run(&filter.program, foreign, 0, [0; 6]), KILL_PROCESS);
}

#[test]
fn capabilities_open_their_calls() {
    for (cap, name) in [
        ("SYS_ADMIN", "mount"),
        ("SYS_ADMIN", "clone3"),
        ("SYS_TIME", "clock_settime"),
        ("BPF", "bpf"),
        ("SYS_NICE", "mbind"),
        ("DAC_READ_SEARCH", "open_by_handle_at"),
    ] {
        assert_ne!(act(&filter(&[], &[]), HOST[0], name, &[]), ALLOW, "{name}");
        assert_eq!(
            act(&filter(&[], &[cap]), HOST[0], name, &[]),
            ALLOW,
            "{name}"
        );
    }
    let mut bare = Privileges::default();
    bare.drop.push("ALL".into());
    let bare = Filter::new(&bare, false).unwrap();
    assert_eq!(act(&bare, HOST[0], "chroot", &[]), DENY);
    assert_eq!(act(&bare, HOST[0], "read", &[]), ALLOW);
}

#[test]
fn some_rules_stay_without_a_profile() {
    let privileged = Privileges {
        privileged: true,
        ..Default::default()
    };
    for filter in [
        filter(&["seccomp=unconfined"], &[]),
        Filter::new(&privileged, false).unwrap(),
    ] {
        for arch in HOST {
            for name in ["mount", "bpf", "unshare", "clone3"] {
                assert_eq!(act(&filter, arch, name, &[]), ALLOW, "{name}");
            }
            assert_eq!(act(&filter, arch, "io_uring_setup", &[]), DENY);
            assert_eq!(act(&filter, arch, "keyctl", &[]), MISSING);
            assert_eq!(act(&filter, arch, "socket", &[1]), ALLOW);
            for family in [40, 1 << 32 | 40] {
                assert_eq!(act(&filter, arch, "socket", &[family]), DENY);
            }
            assert_eq!(act(&filter, arch, "ioctl", &[0, 0x5412]), ALLOW);
        }
        assert_eq!(run(&filter.program, HOST[0], 5000, [0; 6]), ALLOW);
        assert_eq!(act(&filter, I386_OR_ARM, "ioctl", &[]), ALLOW);
    }
    let terminal = Filter::new(&privileged, true).unwrap();
    for request in [0x5412, 0x541c, 1 << 32 | 0x5412] {
        assert_eq!(act(&terminal, HOST[0], "ioctl", &[0, request]), DENY);
    }
    assert_eq!(act(&terminal, HOST[0], "ioctl", &[0, 0x5413]), ALLOW);
}
const I386_OR_ARM: Arch = HOST[1];

#[test]
fn the_x32_interface_is_never_available() {
    let rules = permanent(false);
    let program = bpf::compile(&rules, ALLOW, &[X86_64, I386]).unwrap();
    assert_eq!(run(&program, X86_64, 0x4000_0000, [0; 6]), MISSING);
    assert_eq!(run(&program, X86_64, 0, [0; 6]), ALLOW);
    assert_eq!(run(&program, I386, 102, [1, 0, 0, 0, 0, 0]), DENY);
    assert_eq!(run(&program, I386, 102, [3, 0, 0, 0, 0, 0]), ALLOW);
}

#[test]
fn every_comparison_uses_all_64_bits() {
    let values = [
        0,
        1,
        5,
        6,
        7,
        u32::MAX as u64,
        1 << 32,
        5 | 1 << 32,
        6 | 1 << 32,
        u64::MAX,
    ];
    for (op, holds) in [
        ("NE", (|a, b| a != b) as fn(u64, u64) -> bool),
        ("LT", |a, b| a < b),
        ("LE", |a, b| a <= b),
        ("EQ", |a, b| a == b),
        ("GE", |a, b| a >= b),
        ("GT", |a, b| a > b),
    ] {
        for limit in values {
            let json = format!(
                r#"{{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{{"names":["read"],
                "action":"SCMP_ACT_ERRNO","errnoRet":7,"args":[
                {{"index":2,"value":{limit},"op":"SCMP_CMP_{op}"}},
                {{"index":1,"value":3,"op":"SCMP_CMP_EQ"}}]}}]}}"#
            );
            let filter = filter(&[&format!("seccomp={json}")], &[]);
            for value in values {
                let expected = if holds(value, limit) {
                    ERRNO | 7
                } else {
                    ALLOW
                };
                let got = act(&filter, HOST[0], "read", &[0, 3, value]);
                assert_eq!(got, expected, "{value} {op} {limit}");
                assert_eq!(act(&filter, HOST[0], "read", &[0, 4, value]), ALLOW);
            }
        }
    }
}

#[test]
fn custom_profiles_follow_docker() {
    let json = r#"{"defaultAction":"SCMP_ACT_ERRNO","defaultErrnoRet":13,
        "archMap":[{"architecture":"SCMP_ARCH_X86_64","subArchitectures":["SCMP_ARCH_X86"]},
                   {"architecture":"SCMP_ARCH_AARCH64","subArchitectures":["SCMP_ARCH_ARM"]}],
        "syscalls":[
        {"names":["read","io_uring_setup","socket","not_a_call"],"action":"SCMP_ACT_ALLOW","args":null},
        {"name":"write","action":"SCMP_ACT_KILL_PROCESS"},
        {"names":["getpid"],"action":"SCMP_ACT_ALLOW","args":[
            {"index":0,"value":1,"op":"SCMP_CMP_EQ"},{"index":0,"value":2,"op":"SCMP_CMP_EQ"}]},
        {"names":["mount"],"action":"SCMP_ACT_ALLOW","includes":{"caps":["CAP_SYS_ADMIN"]}},
        {"names":["chroot"],"action":"SCMP_ACT_ALLOW","excludes":{"caps":["CAP_SYS_ADMIN"]}},
        {"names":["getuid"],"action":"SCMP_ACT_ALLOW","includes":{"minKernel":"4.8"}},
        {"names":["getgid"],"action":"SCMP_ACT_ALLOW","includes":{"minKernel":"99.0"}},
        {"names":["getppid"],"action":"SCMP_ACT_ALLOW","includes":{"arches":["s390x"]}}]}"#;
    let option = format!("seccomp={json}");
    let plain = filter(&[&option], &[]);
    let admin = filter(&[&option], &["SYS_ADMIN"]);
    let refused = ERRNO | 13;
    for arch in HOST {
        let act = |filter, name, args: &[u64]| act(filter, arch, name, args);
        for name in ["read", "io_uring_setup", "getuid", "chroot"] {
            assert_eq!(act(&plain, name, &[]), ALLOW, "{name}");
        }
        for name in ["getgid", "getppid", "mount", "dup"] {
            assert_eq!(act(&plain, name, &[]), refused, "{name}");
        }
        assert_eq!(act(&plain, "write", &[]), KILL_PROCESS);
        assert_eq!(act(&admin, "mount", &[]), ALLOW);
        assert_eq!(act(&admin, "chroot", &[]), refused);
        assert_eq!(act(&plain, "getpid", &[2]), ALLOW);
        assert_eq!(act(&plain, "getpid", &[3]), refused);
        assert_eq!(act(&plain, "socket", &[1]), ALLOW);
        assert_eq!(act(&plain, "socket", &[40]), DENY);
    }
    // Only the native architecture runs unless the profile lists another.
    let native = filter(&[r#"seccomp={"defaultAction":"SCMP_ACT_ALLOW"}"#], &[]);
    assert_eq!(run(&native.program, HOST[1], 3, [0; 6]), KILL_PROCESS);
}

#[test]
fn profiles_that_would_lose_a_rule_are_rejected() {
    for json in [
        "{}",
        "{",
        r#"{"defaultAction":"SCMP_ACT_NOTIFY"}"#,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","listenerPath":"/run/agent"}"#,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","architectures":["SCMP_ARCH_S390X"]}"#,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","flags":["SECCOMP_FILTER_FLAG_NEW"]}"#,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"action":"SCMP_ACT_ERRNO"}]}"#,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["raed"],"action":"SCMP_ACT_ERRNO"}]}"#,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["read"],"action":"SCMP_ACT_ERRNO",
            "args":[{"index":6,"value":0,"op":"SCMP_CMP_EQ"}]}]}"#,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["read"],"action":"SCMP_ACT_ERRNO",
            "args":[{"index":0,"value":0,"op":"EQ"}]}]}"#,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["read"],"action":"SCMP_ACT_ERRNO",
            "includes":{"caps":["CAP_NONE"]}}]}"#,
    ] {
        assert!(Choice::parse(json).is_err(), "{json}");
    }
}

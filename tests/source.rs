//! Rules about the source text that no compiler or linter checks.
use std::{fs, path::Path};

/// Every argument of `custom_flags` in a file, without white space.
fn custom_flags(text: &str) -> Vec<String> {
    text.split("custom_flags(")
        .skip(1)
        .map(|rest| {
            let end = rest.find(')').unwrap_or(rest.len());
            rest[..end].split_whitespace().collect()
        })
        .collect()
}

/// `OpenOptions` silently drops the access mode from custom flags. O_PATH is
/// part of the access mode in musl, which the release binary uses, so the
/// file would really be opened. Other names could hide the flag.
fn survives(argument: &str) -> bool {
    argument
        .split('|')
        .all(|flag| flag.starts_with("libc::O_") && flag != "libc::O_PATH")
}

fn check(path: &Path, found: &mut usize) {
    if path.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            check(&entry.unwrap().path(), found);
        }
    } else if path.extension().is_some_and(|name| name == "rs") {
        for argument in custom_flags(&fs::read_to_string(path).unwrap()) {
            *found += 1;
            assert!(
                survives(&argument),
                "{path:?}: custom_flags({argument}) must list libc::O_ flags without O_PATH. \
                 Call libc::open or openat for O_PATH"
            );
        }
    }
}

#[test]
fn open_options_never_get_o_path() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = 0;
    check(&root.join("src"), &mut found);
    check(&root.join("macos/guest/src"), &mut found);
    assert!(found > 0, "the search no longer finds any call");
}

#[test]
fn hidden_and_direct_uses_are_recognized() {
    let text = ".custom_flags(libc::O_NOFOLLOW\n | libc::O_PATH).custom_flags(FLAGS)";
    let arguments = custom_flags(text);
    assert_eq!(arguments, ["libc::O_NOFOLLOW|libc::O_PATH", "FLAGS"]);
    assert!(!arguments.iter().any(|argument| survives(argument)));
    assert!(survives("libc::O_NOFOLLOW|libc::O_NONBLOCK"));
}

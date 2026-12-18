//! Run x86-64 programs through the Rosetta translator of the Mac.
use crate::sys;
use std::{fs, io};

const FOLDER: &str = "/run/rosetta";
/// 64-bit little-endian x86-64 executables and shared objects. "F" opens the
/// translator now, so containers need no access to it. "C" keeps the rights of
/// set-user-ID programs and "O" passes the program as an open file.
const RULE: &[u8] = b":rosetta:M::\\x7fELF\\x02\\x01\\x01\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x02\\x00\\x3e\\x00:\\xff\\xff\\xff\\xff\\xff\\xfe\\xfe\\x00\\xff\\xff\\xff\\xff\\xff\\xff\\xff\\xff\\xfe\\xff\\xff\\xff:/run/rosetta/rosetta:OCF";

pub fn register(arguments: &str) -> io::Result<()> {
    if !arguments
        .split_ascii_whitespace()
        .any(|word| word == "bolt.rosetta")
    {
        return Ok(());
    }
    const RULES: &str = "/proc/sys/fs/binfmt_misc";
    fs::create_dir_all(FOLDER)?;
    sys::mount(
        "rosetta",
        FOLDER,
        "virtiofs",
        libc::MS_NODEV | libc::MS_NOSUID | libc::MS_RDONLY,
        "",
    )?;
    sys::mount(
        "binfmt_misc",
        RULES,
        "binfmt_misc",
        libc::MS_NODEV | libc::MS_NOSUID | libc::MS_NOEXEC,
        "",
    )?;
    fs::write(format!("{RULES}/register"), RULE)
}

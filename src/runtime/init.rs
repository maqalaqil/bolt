//! A minimal PID 1 for `--init`, like the docker-init of Docker. It collects
//! orphaned processes, passes signals on to the payload and ends with the
//! payload's status.
//!
//! The process is a fork of the launcher, whose memory can hold settings of
//! other containers. It therefore becomes a program of its own, a few hundred
//! bytes in a sealed memory file. This also gives it memory that belongs to
//! the container's user namespace, which `bolt exec` needs to join it.
use super::check;
use anyhow::{ensure, Context, Result};
use std::{
    ffi::{CStr, CString},
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    ptr,
};

// The program starts with every signal blocked. Its arguments are its name
// and the payload's PID. All of its state lives in registers and on the stack.
//
// Once it has its name, it closes all inherited files above standard error.
// One of them is the pipe that holds the payload back. If a filter refuses to
// close it (any error except EBADF), the payload must not start, so kill it.
//
// SI_KERNEL (128) marks a signal that a terminal sent to the whole foreground
// process group. The payload is in that group and has received it already.
// Only a hangup goes to the session's leader alone.
//
// A seccomp profile can refuse rt_sigtimedwait. The program then only waits
// for processes instead of spinning.
#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".pushsection .rodata.bolt_init,\"a\",@progbits",
    ".globl bolt_init_start",
    "bolt_init_start:",
    "mov rsi, [rsp + 8]",
    "mov edi, 15", // PR_SET_NAME
    "mov eax, 157",
    "syscall",
    "mov rsi, [rsp + 16]",
    "xor ebx, ebx",
    "2: movzx eax, byte ptr [rsi]",
    "test eax, eax",
    "jz 3f",
    "imul ebx, ebx, 10",
    "lea ebx, [rbx + rax - 48]",
    "inc rsi",
    "jmp 2b",
    "3: mov r13d, 63",
    "20: mov edi, r13d",
    "mov eax, 3", // close
    "syscall",
    "test eax, eax",
    "jz 21f",
    "cmp eax, -9", // EBADF
    "je 21f",
    "mov edi, ebx",
    "mov esi, 9",  // SIGKILL
    "mov eax, 62", // kill
    "syscall",
    "jmp 22f",
    "21: dec r13d",
    "cmp r13d, 2",
    "jg 20b",
    "22: sub rsp, 144",
    "mov qword ptr [rsp], -1",
    "mov r12d, 1", // WNOHANG
    "4: mov rdi, rsp",
    "lea rsi, [rsp + 8]",
    "xor edx, edx",
    "mov r10d, 8",
    "mov eax, 128", // rt_sigtimedwait
    "syscall",
    "cmp eax, 17", // SIGCHLD
    "je 6f",
    "cmp eax, -4", // EINTR
    "je 4b",
    "test eax, eax",
    "js 5f",
    "cmp eax, 1", // SIGHUP
    "je 9f",
    "cmp dword ptr [rsp + 16], 128",
    "je 4b",
    "9: mov esi, eax",
    "mov edi, ebx",
    "mov eax, 62", // kill
    "syscall",
    "jmp 4b",
    "5: xor r12d, r12d",
    "6: mov edi, -1",
    "lea rsi, [rsp + 8]",
    "mov edx, r12d",
    "xor r10d, r10d",
    "mov eax, 61", // wait4
    "syscall",
    "test eax, eax",
    "jle 7f",
    "cmp eax, ebx",
    "jne 6b",
    "mov eax, [rsp + 8]",
    "movzx edi, ah",
    "and eax, 127",
    "jz 8f",
    "lea edi, [rax + 128]",
    "8: mov eax, 231", // exit_group
    "syscall",
    "7: test r12d, r12d",
    "jnz 4b",
    "mov edi, 125",
    "jmp 8b",
    ".globl bolt_init_end",
    "bolt_init_end:",
    ".popsection",
);

#[cfg(target_arch = "aarch64")]
std::arch::global_asm!(
    ".pushsection .rodata.bolt_init,\"a\",@progbits",
    ".balign 4",
    ".globl bolt_init_start",
    "bolt_init_start:",
    "ldr x1, [sp, #8]",
    "mov x0, #15", // PR_SET_NAME
    "mov x8, #167",
    "svc #0",
    "ldr x9, [sp, #16]",
    "mov w19, #0",
    "mov w10, #10",
    "2: ldrb w11, [x9], #1",
    "cbz w11, 3f",
    "madd w19, w19, w10, w11",
    "sub w19, w19, #48",
    "b 2b",
    "3: mov w21, #63",
    "20: mov w0, w21",
    "mov x8, #57", // close
    "svc #0",
    "cbz w0, 21f",
    "cmn w0, #9", // EBADF
    "b.eq 21f",
    "mov w0, w19",
    "mov x1, #9",   // SIGKILL
    "mov x8, #129", // kill
    "svc #0",
    "b 22f",
    "21: sub w21, w21, #1",
    "cmp w21, #2",
    "b.gt 20b",
    "22: sub sp, sp, #144",
    "mov x12, #-1",
    "str x12, [sp]",
    "mov w20, #1", // WNOHANG
    "4: mov x0, sp",
    "add x1, sp, #8",
    "mov x2, #0",
    "mov x3, #8",
    "mov x8, #137", // rt_sigtimedwait
    "svc #0",
    "cmp w0, #17", // SIGCHLD
    "b.eq 6f",
    "cmn w0, #4", // EINTR
    "b.eq 4b",
    "tbnz w0, #31, 5f",
    "cmp w0, #1", // SIGHUP
    "b.eq 9f",
    "ldr w1, [sp, #16]",
    "cmp w1, #128",
    "b.eq 4b",
    "9: mov w1, w0",
    "mov w0, w19",
    "mov x8, #129", // kill
    "svc #0",
    "b 4b",
    "5: mov w20, #0",
    "6: mov x0, #-1",
    "add x1, sp, #8",
    "mov w2, w20",
    "mov x3, #0",
    "mov x8, #260", // wait4
    "svc #0",
    "cmp w0, #0",
    "b.le 7f",
    "cmp w0, w19",
    "b.ne 6b",
    "ldr w1, [sp, #8]",
    "ubfx w0, w1, #8, #8",
    "ands w2, w1, #0x7f",
    "b.eq 8f",
    "add w0, w2, #128",
    "8: mov x8, #94", // exit_group
    "svc #0",
    "7: cbnz w20, 4b",
    "mov w0, #125",
    "b 8b",
    ".globl bolt_init_end",
    "bolt_init_end:",
    ".popsection",
);

extern "C" {
    static bolt_init_start: u8;
    static bolt_init_end: u8;
}

#[cfg(target_arch = "x86_64")]
const MACHINE: u16 = 62;
#[cfg(target_arch = "aarch64")]
const MACHINE: u16 = 183;
const NAME: &CStr = c"bolt-init";
const HEADERS: usize = 64 + 2 * 56;
const ADDRESS: u64 = 0x40_0000;

fn code() -> &'static [u8] {
    // SAFETY: both symbols delimit the read-only section defined above.
    unsafe {
        let start = ptr::addr_of!(bolt_init_start);
        let end = ptr::addr_of!(bolt_init_end);
        std::slice::from_raw_parts(start, end.offset_from(start) as usize)
    }
}

/// An ELF file with one segment for the headers and code, and a stack that
/// cannot hold code.
fn executable() -> Vec<u8> {
    let size = (HEADERS + code().len()) as u64;
    let segment = |kind: u32, flags: u32, address: u64, size: u64, align: u64| {
        let words = [0, address, address, size, size, align];
        let head = [kind.to_le_bytes(), flags.to_le_bytes()].concat();
        [head, words.map(u64::to_le_bytes).concat()].concat()
    };
    let identity = [0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0u8];
    let entry = ADDRESS + HEADERS as u64;
    [
        &identity[..],
        &[2u16, MACHINE].map(u16::to_le_bytes).concat(),
        &1u32.to_le_bytes(),
        &[entry, 64, 0].map(u64::to_le_bytes).concat(),
        &0u32.to_le_bytes(),
        &[64u16, 56, 2, 64, 0, 0].map(u16::to_le_bytes).concat(),
        &segment(1, 5, ADDRESS, size, 0x1_0000),
        &segment(0x6474_e551, 6, 0, 0, 16),
        code(),
    ]
    .concat()
}

/// The init program closes the files below this number.
const FILES: i32 = 64;

pub(super) struct Program {
    file: File,
    hold: Hold,
}

/// Holds the payload back until init has closed the other end of a pipe.
struct Hold {
    reader: File,
    /// Survives exec, so that only the running init program closes it.
    writer: File,
}

impl Hold {
    fn new() -> Result<Self> {
        let mut ends = [0; 2];
        // SAFETY: the array holds the two new descriptors that pipe2 returns.
        let hold = unsafe {
            check(libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC))
                .context("creating the init pipe")?;
            Self {
                reader: File::from_raw_fd(ends[0]),
                writer: File::from_raw_fd(ends[1]),
            }
        };
        let writer = hold.writer.as_raw_fd();
        ensure!(writer < FILES, "too many open files to start init");
        // SAFETY: the descriptor stays open for the call.
        check(unsafe { libc::fcntl(writer, libc::F_SETFD, 0) })
            .context("preparing the init pipe")?;
        Ok(hold)
    }

    /// Until init is ready, /proc/1 shows the command line of the launcher,
    /// with paths of the host. Wait in the payload and fail if init did.
    fn wait(self) -> Result<()> {
        let Self { mut reader, writer } = self;
        drop(writer);
        let mut failed = Vec::new();
        reader
            .read_to_end(&mut failed)
            .context("waiting for init")?;
        ensure!(failed.is_empty(), "init did not start");
        Ok(())
    }
}

impl Program {
    /// Call this before the container's system call filter applies.
    pub(super) fn prepare() -> Result<Self> {
        const EXECUTABLE: u32 = 0x10;
        let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
        // SAFETY: a static name and documented flags.
        let create = |flags| unsafe { libc::memfd_create(NAME.as_ptr(), flags) };
        let mut fd = create(flags | EXECUTABLE);
        // Linux before 6.3 does not know the flag and needs none.
        if fd < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
            fd = create(flags);
        }
        check(fd).context("creating the init program")?;
        // SAFETY: memfd_create returned a new descriptor.
        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(&executable())
            .context("writing the init program")?;
        let seals =
            libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
        // SAFETY: the descriptor stays open for the call.
        check(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) })
            .context("sealing the init program")?;
        let hold = Hold::new()?;
        Ok(Self { file, hold })
    }

    /// Returns only in a new child, which runs the payload. The caller stays
    /// PID 1. It keeps its copy of the launch gate until it has become the
    /// init program, so nobody sees the container running before that.
    pub(super) fn start(self) -> Result<()> {
        // SAFETY: the launch path is single-threaded and owns these values.
        unsafe {
            // Both processes have the memory of the launcher until they exec.
            // No process of the container can read it.
            check(libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0))?;
            let (mut all, mut old) = (std::mem::zeroed(), std::mem::zeroed());
            libc::sigfillset(&mut all);
            check(libc::sigprocmask(libc::SIG_SETMASK, &all, &mut old))?;
            let pid = libc::fork();
            check(pid).context("starting the command under init")?;
            if pid == 0 {
                check(libc::sigprocmask(libc::SIG_SETMASK, &old, ptr::null_mut()))?;
                return self.hold.wait();
            }
            let error = self.become_init(pid);
            // Either of these keeps the payload from starting.
            libc::kill(pid, libc::SIGKILL);
            let _ = (&self.hold.writer).write_all(b"!");
            eprintln!("bolt: starting init: {error}");
            libc::_exit(125)
        }
    }

    fn become_init(&self, payload: libc::pid_t) -> io::Error {
        let Ok(payload) = CString::new(payload.to_string()) else {
            return io::ErrorKind::InvalidInput.into();
        };
        let args = [NAME.as_ptr(), payload.as_ptr(), ptr::null()];
        let env = [ptr::null::<libc::c_char>()];
        // SAFETY: both arrays end with null and outlive the call.
        unsafe {
            libc::syscall(
                libc::SYS_execveat,
                self.file.as_raw_fd(),
                c"".as_ptr(),
                args.as_ptr(),
                env.as_ptr(),
                libc::AT_EMPTY_PATH,
            );
        }
        io::Error::last_os_error()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::process::{CommandExt, ExitStatusExt},
        process::{Child, Command, Stdio},
        time::Duration,
    };

    /// Spawn a command below init, outside a container. Like the launcher,
    /// close every inherited file first. That includes the pipe on which
    /// `spawn` reports errors, so print them here.
    fn spawn(mut command: Command, start: fn() -> Result<()>) -> Child {
        let begin = move || {
            if let Err(error) = super::super::close_except([]).and_then(|()| start()) {
                eprintln!("bolt: {error:#}");
                // SAFETY: ends this child, which shares no state.
                unsafe { libc::_exit(125) };
            }
            Ok(())
        };
        // SAFETY: the closure only uses system calls and short allocations in
        // a child that replaces itself right afterwards.
        unsafe { command.pre_exec(begin) };
        command.stdout(Stdio::piped()).spawn().unwrap()
    }

    /// Run a shell script below the init program.
    fn run(script: &str) -> Child {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        spawn(command, || Program::prepare()?.start())
    }

    fn line(child: &mut Child) -> String {
        use std::io::{BufRead, BufReader};
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        line
    }

    #[test]
    fn the_payloads_status_becomes_the_status_of_init() {
        for (script, code) in [
            ("exit 0", 0),
            ("exit 42", 42),
            ("exit 255", 255),
            ("kill -KILL $$", 137),
            ("kill -TERM $$", 143),
            ("sleep 0.05 & exit 7", 7),
            ("(exit 3) & (exit 4) & wait; exit 5", 5),
        ] {
            let status = run(script).wait().unwrap();
            assert_eq!(status.code(), Some(code), "{script}: {:?}", status.signal());
        }
    }

    #[test]
    fn signals_reach_the_payload() {
        for (signal, name) in [
            (libc::SIGTERM, "TERM"),
            (libc::SIGHUP, "HUP"),
            (libc::SIGUSR1, "USR1"),
            (libc::SIGQUIT, "QUIT"),
            (libc::SIGWINCH, "WINCH"),
        ] {
            let mut child = run(&format!(
                "trap 'exit 9' {name}; echo ready; while :; do sleep 0.01; done"
            ));
            assert_eq!(line(&mut child), "ready\n");
            // SAFETY: an unreaped child of this test.
            check(unsafe { libc::kill(child.id() as i32, signal) }).unwrap();
            assert_eq!(child.wait().unwrap().code(), Some(9), "{name}");
        }
    }

    #[test]
    fn init_uses_almost_no_memory_and_no_processor_time() {
        let mut child = run("echo ready; exec sleep 30");
        assert_eq!(line(&mut child), "ready\n");
        let read = |name: &str| {
            std::fs::read_to_string(format!("/proc/{}/{name}", child.id())).unwrap_or_default()
        };
        assert_eq!(read("comm"), "bolt-init\n");
        let resident: u64 = read("statm")
            .split(' ')
            .nth(1)
            .and_then(|pages| pages.parse().ok())
            .unwrap();
        assert!(resident < 64, "{resident} pages");
        std::thread::sleep(Duration::from_millis(50));
        assert!(read("status").contains("State:\tS"), "{}", read("status"));
        // SAFETY: an unreaped child of this test.
        check(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(143));
    }

    #[test]
    fn the_command_does_not_start_without_init() {
        // This file is no program, so the exec fails.
        let mut command = Command::new("/bin/echo");
        command.arg("started");
        let child = spawn(command, || {
            let mut program = Program::prepare()?;
            program.file = File::open("/dev/null")?;
            program.start()
        });
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(125));
        assert!(out.stdout.is_empty(), "{out:?}");
    }

    #[test]
    fn open_files_of_the_launcher_do_not_matter() {
        // Other tests in this process can also hold many files.
        let _files: Vec<File> = (0..200).map(|_| File::open("/dev/null").unwrap()).collect();
        assert_eq!(run("exit 7").wait().unwrap().code(), Some(7));
    }

    #[test]
    fn the_command_never_sees_what_init_was_before() {
        // A shell reads the name of its parent as the first thing it does.
        let seen = |script: &str| {
            let out = run(script).wait_with_output().unwrap();
            assert!(out.status.success(), "{out:?}");
            out.stdout
        };
        let runs = 300;
        let late = (0..runs)
            .filter(|_| seen("read name </proc/$PPID/comm; echo $name") != b"bolt-init\n")
            .count();
        assert_eq!(late, 0, "of {runs}");
    }
}

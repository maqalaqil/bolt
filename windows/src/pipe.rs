//! A named pipe that behaves like a Unix stream socket. Docker clients on
//! Windows finish their input with an empty message, so the pipe keeps message
//! boundaries. Only the Windows user who started the engine can open it.
use crate::mux::Endpoint;
use std::{
    ffi::c_void,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        GetLastError, LocalFree, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_PIPE_CONNECTED,
        GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    },
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER,
    },
    Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
        OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    },
    System::{
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, SetNamedPipeHandleState,
            PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
            PIPE_UNLIMITED_INSTANCES,
        },
        Threading::{CreateEventW, GetCurrentProcess, OpenProcessToken},
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
    },
};

const BUFFER: u32 = 64 * 1024;

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn last() -> io::Error {
    io::Error::last_os_error()
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(last());
    }
    // SAFETY: the call that made this handle passed ownership to us.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// The account of this process as text, for example `S-1-5-21-...`.
fn account() -> io::Result<String> {
    let mut token = null_mut();
    // SAFETY: the pseudo handle is always valid and `token` is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(last());
    }
    let token = owned(token)?;
    // Aligned for TOKEN_USER, which holds a pointer, and longer than any SID.
    let mut buffer = [0u64; 32];
    let mut size = 0;
    // SAFETY: the buffer is writable for the given number of bytes.
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut size,
        )
    };
    if read == 0 {
        return Err(last());
    }
    let mut text = null_mut();
    // SAFETY: a successful call filled the buffer with a TOKEN_USER whose SID
    // points into the same buffer.
    let converted = unsafe {
        ConvertSidToStringSidW((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text)
    };
    if converted == 0 {
        return Err(last());
    }
    // SAFETY: the system returned a zero-terminated string that we must free.
    unsafe {
        let length = (0..).take_while(|&i| *text.add(i) != 0).count();
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(result)
    }
}

/// Access for the current user and nobody else, not even for reading.
struct Descriptor(PSECURITY_DESCRIPTOR);

// SAFETY: the memory belongs to this value alone and any thread may free it.
unsafe impl Send for Descriptor {}

impl Descriptor {
    fn current_user() -> io::Result<Self> {
        let rules = wide(&format!("D:P(A;;GA;;;{})", account()?));
        let mut descriptor = null_mut();
        // SAFETY: the text ends with zero and `descriptor` is writable.
        let made = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                rules.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        };
        if made == 0 {
            return Err(last());
        }
        Ok(Self(descriptor))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the system for us.
        unsafe { LocalFree(self.0.cast()) };
    }
}

/// Run one overlapped call and wait for it. Reads and writes of one pipe can
/// wait at the same time, because each has its own event.
fn finish(handle: HANDLE, call: impl FnOnce(*mut OVERLAPPED) -> i32) -> io::Result<(usize, bool)> {
    // SAFETY: creates an unnamed manual-reset event.
    let event = owned(unsafe { CreateEventW(null(), 1, 0, null()) })?;
    // SAFETY: zero is the documented initial state.
    let mut state: OVERLAPPED = unsafe { std::mem::zeroed() };
    state.hEvent = event.as_raw_handle();
    if call(&mut state) == 0 {
        // SAFETY: reads the error of the call above.
        let code = unsafe { GetLastError() };
        if code != ERROR_IO_PENDING && code != ERROR_MORE_DATA {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
    }
    let mut size = 0;
    // SAFETY: waits until the system no longer uses `state` or the buffer.
    if unsafe { GetOverlappedResult(handle, &state, &mut size, 1) } == 0 {
        let code = unsafe { GetLastError() };
        if code != ERROR_MORE_DATA {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        return Ok((size as usize, true));
    }
    Ok((size as usize, false))
}

pub struct Pipe {
    handle: OwnedHandle,
    server: bool,
}

// SAFETY: Windows allows concurrent overlapped calls on one pipe handle.
unsafe impl Sync for Pipe {}

impl Pipe {
    fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }

    pub fn connect(name: &str) -> io::Result<Self> {
        let name = wide(name);
        // SAFETY: the name ends with zero.
        let handle = owned(unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        })?;
        let mode = PIPE_READMODE_MESSAGE;
        // SAFETY: `mode` is readable during the call.
        if unsafe { SetNamedPipeHandleState(handle.as_raw_handle(), &mode, null(), null()) } == 0 {
            return Err(last());
        }
        Ok(Self {
            handle,
            server: false,
        })
    }
}

impl Endpoint for Pipe {
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        // SAFETY: `finish` waits, so the buffer outlives the operation.
        let result = finish(self.raw(), |state| unsafe {
            ReadFile(
                self.raw(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                null_mut(),
                state,
            )
        });
        // An empty message ends the input. A client that has left is an error,
        // so that nothing keeps following logs or events for it.
        result.map(|(size, _)| size)
    }

    fn write_all(&self, mut bytes: &[u8]) -> io::Result<()> {
        // An empty write would end the stream for the reader.
        while !bytes.is_empty() {
            // SAFETY: as in `read`.
            let (size, _) = finish(self.raw(), |state| unsafe {
                WriteFile(
                    self.raw(),
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    null_mut(),
                    state,
                )
            })?;
            bytes = &bytes[size..];
        }
        Ok(())
    }

    fn finish_writing(&self) {
        // SAFETY: an empty message needs no buffer.
        let _ = finish(self.raw(), |state| unsafe {
            WriteFile(self.raw(), [].as_ptr(), 0, null_mut(), state)
        });
    }

    fn abort(&self) {
        // SAFETY: plain calls on an open handle.
        unsafe {
            CancelIoEx(self.raw(), null());
            if self.server {
                DisconnectNamedPipe(self.raw());
            }
        }
    }
}

pub struct Listener {
    name: Vec<u16>,
    access: Descriptor,
    next: OwnedHandle,
}

impl Listener {
    /// Fails if any process already serves this name, also another user's.
    pub fn bind(name: &str) -> io::Result<Self> {
        let name = wide(name);
        let access = Descriptor::current_user()?;
        let next = instance(&name, &access, FILE_FLAG_FIRST_PIPE_INSTANCE)?;
        Ok(Self { name, access, next })
    }

    pub fn accept(&mut self) -> io::Result<Pipe> {
        let handle = self.next.as_raw_handle();
        // SAFETY: `finish` waits for the operation to end.
        let connected = finish(handle, |state| unsafe { ConnectNamedPipe(handle, state) });
        if let Err(error) = connected {
            if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
                self.next = instance(&self.name, &self.access, 0)?;
                return Err(error);
            }
        }
        let fresh = instance(&self.name, &self.access, 0)?;
        Ok(Pipe {
            handle: std::mem::replace(&mut self.next, fresh),
            server: true,
        })
    }
}

fn instance(name: &[u16], access: &Descriptor, first: u32) -> io::Result<OwnedHandle> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: access.0 as *mut c_void,
        bInheritHandle: 0,
    };
    // SAFETY: the name ends with zero and the attributes live during the call.
    owned(unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | first,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER,
            BUFFER,
            0,
            &attributes,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn keeps_both_directions_apart() {
        let name = format!(r"\\.\pipe\bolt-test-{}", std::process::id());
        let mut listener = Listener::bind(&name).unwrap();
        assert!(Listener::bind(&name).is_err(), "the name was taken twice");
        let server = std::thread::spawn(move || {
            let client = Arc::new(listener.accept().unwrap());
            let mut all = Vec::new();
            let mut buffer = [0u8; 1000];
            loop {
                match client.read(&mut buffer).unwrap() {
                    0 => break,
                    size => all.extend_from_slice(&buffer[..size]),
                }
            }
            client.write_all(&all).unwrap();
            client.finish_writing();
            // Keep the pipe until the client has read everything.
            assert!(
                client.read(&mut buffer).is_err(),
                "the client is still there"
            );
        });
        let client = Arc::new(Pipe::connect(&name).unwrap());
        // A read that waits must not hold up a write.
        let reader = {
            let client = client.clone();
            std::thread::spawn(move || {
                let mut all = Vec::new();
                let mut buffer = [0u8; 777];
                loop {
                    match client.read(&mut buffer).unwrap() {
                        0 => return all,
                        size => all.extend_from_slice(&buffer[..size]),
                    }
                }
            })
        };
        let sent: Vec<u8> = (0..300_000u32).map(|i| (i * 7) as u8).collect();
        client.write_all(&sent).unwrap();
        client.finish_writing();
        assert!(reader.join().unwrap() == sent);
        drop(client);
        server.join().unwrap();
    }
}

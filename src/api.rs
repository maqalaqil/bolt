//! Small Unix-only Docker lifecycle API for trusted, local batch clients.
//! Serial HTTP/1.1 (one connection at a time). No daemon-managed networking,
//! arbitrary mounts, attach streams or persistent container state.
use crate::{job_from, registry, runtime};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

struct Container {
    image: PathBuf,
    job: runtime::Job,
    child: Option<runtime::Child>,
}

type Reply = (u16, Value);
fn error(code: u16, msg: &str) -> Reply {
    (code, json!({"message":msg}))
}

// Parsing must have no registry side effects, even for a deferred tag.
fn parse_create(body: &[u8]) -> Result<(String, runtime::Job)> {
    let v: Value = serde_json::from_slice(body)?;
    let obj = v.as_object().context("expected JSON object")?;
    ensure!(
        obj.keys().all(|k| matches!(
            k.as_str(),
            "Image" | "Cmd" | "HostConfig" | "WorkingDir" | "Env" | "Hostname"
        )),
        "unsupported create option"
    );
    let host = v["HostConfig"].as_object().context("HostConfig required")?;
    ensure!(
        host.len() == 1 && v["HostConfig"]["NetworkMode"] == "none",
        "HostConfig must specify NetworkMode none only"
    );
    let tag = v["Image"].as_str().context("missing image")?;
    crate::image::validate_tag(tag)?;
    let mut argv = vec![];
    let mut opt = |key: &str, val: &Value| -> Result<()> {
        argv.push(OsString::from(key));
        argv.push(OsString::from(
            val.as_str().context("option must be a string")?,
        ));
        Ok(())
    };
    for (field, key) in [("WorkingDir", "-w"), ("Hostname", "--hostname")] {
        if let Some(value) = obj.get(field) {
            opt(key, value)?;
        }
    }
    if let Some(env) = obj.get("Env") {
        for kv in env.as_array().context("Env must be an array")? {
            opt("-e", kv)?;
        }
    }
    argv.push(tag.into());
    let cmd = v["Cmd"].as_array().context("Cmd must be an array")?;
    ensure!(!cmd.is_empty(), "empty command");
    for arg in cmd {
        argv.push(arg.as_str().context("commands must be strings")?.into());
    }
    use std::os::unix::ffi::OsStrExt;
    ensure!(
        argv.iter().all(|arg| !arg.as_bytes().contains(&0)),
        "NUL in create option or command"
    );
    job_from(argv)
}

fn lookup(base: &Path, tag: &str) -> std::result::Result<PathBuf, Reply> {
    crate::image::validate_tag(tag).map_err(|_| error(400, "invalid local tag"))?;
    registry::resolve(base, tag).map_err(|e| {
        let absent = |dir: &str| matches!(base.join(dir).join(tag).try_exists(), Ok(false));
        if absent("pending") && absent("tags") {
            error(404, "unknown image")
        } else {
            eprintln!("bolt: resolving image {tag}: {e:#}");
            error(500, "failed to resolve local or deferred image")
        }
    })
}

#[derive(Default)]
struct State {
    jobs: HashMap<String, Container>,
    next: u64,
}
impl State {
    fn dispatch(&mut self, base: &Path, method: &str, url: &str, body: &[u8]) -> Result<Reply> {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let path = path
            .strip_prefix("/v1.44/")
            .or_else(|| path.strip_prefix('/'))
            .unwrap_or(path);
        match (method, path) {
            ("GET", "version") => {
                let ver = env!("CARGO_PKG_VERSION");
                return Ok((
                    200,
                    json!({"Version":ver,"BoltVersion":ver,"Platform":{"Name":"Bolt"},
                    "ApiVersion":"1.44","MinAPIVersion":"1.44","Os":"linux"}),
                ));
            }
            ("GET", p) if p.starts_with("images/") && p.ends_with("/json") => {
                let Some(name) = p
                    .strip_prefix("images/")
                    .and_then(|s| s.strip_suffix("/json"))
                else {
                    return Ok(error(404, "unknown image"));
                };
                let image = match lookup(base, name) {
                    Ok(p) => p,
                    Err(reply) => return Ok(reply),
                };
                let hex = image
                    .file_name()
                    .and_then(|s| s.to_str())
                    .context("missing digest")?;
                let diff = fs::read_to_string(base.join("layers").join(hex))
                    .context("missing rootfs digest, reimport this image")?;
                return Ok((
                    200,
                    json!({"Id":format!("sha256:{hex}"),"RootFS":{"Type":"layers",
                    "Layers":[format!("sha256:{diff}")]}}),
                ));
            }
            ("POST", "containers/create") => {
                ensure!(query.is_empty(), "unsupported create query");
                if self.jobs.len() >= 64 {
                    return Ok(error(409, "remove containers before creating more"));
                }
                let (tag, job) = parse_create(body)?;
                let image = match lookup(base, &tag) {
                    Ok(p) => p,
                    Err(reply) => return Ok(reply),
                };
                let c = Container {
                    image,
                    job,
                    child: None,
                };
                self.next += 1;
                let id = format!("{:016x}{:016x}", std::process::id(), self.next);
                self.jobs.insert(id.clone(), c);
                return Ok((201, json!({"Id":id,"Warnings":[]})));
            }
            _ => {}
        }
        let Some(tail) = path.strip_prefix("containers/") else {
            return Ok(error(404, "unknown endpoint"));
        };
        let (id, action) = tail.split_once('/').unwrap_or((tail, ""));
        let Some(c) = self.jobs.get_mut(id) else {
            return Ok(error(404, "unknown container"));
        };
        match (method, action) {
            ("POST", "start") => {
                if c.child.is_some() {
                    return Ok(error(409, "already started"));
                }
                c.child = Some(runtime::spawn(&c.image, &c.job)?);
            }
            ("POST", "wait") => {
                ensure!(
                    query.is_empty() || query == "condition=not-running",
                    "unsupported wait condition"
                );
                let child = c.child.as_mut().context("not started")?;
                return Ok((200, json!({"StatusCode":child.wait()?})));
            }
            ("POST", "stop" | "kill") => {
                c.child.as_mut().context("not started")?.stop()?;
            }
            ("DELETE", "") => {
                if let Some(child) = &mut c.child {
                    if child.try_wait()?.is_none() && query != "force=1" {
                        return Ok(error(409, "still running"));
                    }
                }
                self.jobs.remove(id);
            }
            _ => return Ok(error(404, "unsupported operation")),
        }
        Ok((204, Value::Null))
    }
}

// Limit both header size and payload. This API only accepts Content-Length,
// never Transfer-Encoding or HTTP upgrades. No exposure on TCP.
fn connection(base: &Path, s: &mut State, stream: UnixStream) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let mut reader = BufReader::new(stream);
    let mut header = Vec::with_capacity(1024);
    loop {
        header.clear();
        loop {
            let left = 16384 - header.len();
            ensure!(left > 0, "header too large");
            let n = reader
                .by_ref()
                .take(left as u64)
                .read_until(b'\n', &mut header)?;
            if n == 0 {
                return Ok(());
            }
            if header.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let mut fields = [httparse::EMPTY_HEADER; 48];
        let mut request = httparse::Request::new(&mut fields);
        ensure!(request.parse(&header)?.is_complete(), "incomplete request");
        let mut length = None;
        let mut close = false;
        for item in request.headers.iter() {
            ensure!(
                !item.name.eq_ignore_ascii_case("transfer-encoding"),
                "no transfer encoding"
            );
            if item.name.eq_ignore_ascii_case("content-length") {
                ensure!(length.is_none(), "duplicate length");
                length = Some(std::str::from_utf8(item.value)?.parse::<usize>()?);
            }
            if item.name.eq_ignore_ascii_case("connection")
                && item.value.eq_ignore_ascii_case(b"close")
            {
                close = true;
            }
        }
        let n = length.unwrap_or(0);
        ensure!(n <= 65536, "request too large");
        let mut body = vec![0; n];
        reader.read_exact(&mut body)?;
        let (code, value) = s
            .dispatch(
                base,
                request.method.context("method")?,
                request.path.context("path")?,
                &body,
            )
            .unwrap_or_else(|e| error(400, &e.to_string()));
        let reason = match code {
            200 => "OK",
            201 => "Created",
            204 => "No Content",
            404 => "Not Found",
            409 => "Conflict",
            500 => "Internal Server Error",
            _ => "Bad Request",
        };
        let data = if code == 204 {
            String::new()
        } else {
            value.to_string()
        };
        let mode = if close { "close" } else { "keep-alive" };
        write!(reader.get_mut(),"HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {mode}\r\n\r\n{data}",data.len())?;
        if close {
            return Ok(());
        }
    }
}

pub fn serve(base: &Path, socket: &Path) -> Result<()> {
    ensure!(
        socket.is_absolute(),
        "provide an absolute socket path in a private directory"
    );
    // SAFETY: process-wide umask in the dedicated single-threaded daemon.
    unsafe {
        libc::umask(0o077);
    }
    let listener =
        UnixListener::bind(socket).context("binding Unix socket (path must be unused)")?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
    let mut state = State::default();
    for conn in listener.incoming() {
        if let Err(e) = connection(base, &mut state, conn?) {
            eprintln!("bolt: client: {e:#}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_requests_are_rejected_before_image_lookup() {
        let mut state = State::default();
        for (cmd, message) in [
            (json!(null), "Cmd must be an array"),
            (json!([]), "empty command"),
            (json!(["echo", "a\0b"]), "NUL"),
        ] {
            let body = json!({"Image":"demo","Cmd":cmd,"HostConfig":{"NetworkMode":"none"}});
            let e = state
                .dispatch(
                    Path::new("/no_bolt_store"),
                    "POST",
                    "/containers/create",
                    body.to_string().as_bytes(),
                )
                .unwrap_err();
            assert!(e.to_string().contains(message));
        }
        assert!(state.jobs.is_empty());
    }

    #[test]
    fn distinguish_missing_images_from_failed_pulls() -> Result<()> {
        let base = std::env::temp_dir().join(format!("bolt-api-test-{}", std::process::id()));
        fs::create_dir(&base)?;
        let mut state = State::default();
        let endpoint = "/images/demo/json";
        let missing = state.dispatch(&base, "GET", endpoint, &[])?;
        fs::create_dir(base.join("pending"))?;
        fs::write(base.join("pending/demo"), "docker-archive:")?;
        let broken = state.dispatch(&base, "GET", endpoint, &[])?;
        fs::remove_dir_all(&base)?;
        assert_eq!(missing.0, 404);
        assert_eq!(broken.0, 500);
        Ok(())
    }

    #[test]
    fn subset_rejects_unsupported_settings() {
        let mut state = State::default();
        let base = Path::new("/no_bolt_store");
        for body in [
            r#"{"HostConfig":{"NetworkMode":"host"}}"#,
            r#"{"HostConfig":{"NetworkMode":"none","Privileged":true}}"#,
        ] {
            let e = state
                .dispatch(base, "POST", "/v1.44/containers/create", body.as_bytes())
                .unwrap_err();
            assert!(e.to_string().contains("NetworkMode"));
        }
        assert_eq!(
            state.dispatch(base, "GET", "/version", &[]).unwrap().1["Platform"]["Name"],
            "Bolt"
        );
        assert_eq!(
            state
                .dispatch(base, "POST", "/v1.44/containers/missing/start", &[])
                .unwrap()
                .0,
            404
        );
    }
}

//! Uploads that the server refuses. The client learns the reason, whether it
//! sends the rest, stops halfway or never stops. No other client waits.
use super::*;

/// The server process refuses the first two, a transfer process the last one.
const UPLOADS: [(&str, &str); 3] = [
    ("/images/load", "unsupported HTTP framing"),
    ("/containers/create?name=demo", "unsupported HTTP framing"),
    ("/images/create?fromSrc=-&repo=demo", "use bolt import"),
];
const CHUNK: usize = 0x8000;

fn begin(server: &Server, path: &str) -> UnixStream {
    let mut stream = server.connect();
    let head = "Transfer-Encoding: chunked\r\n\r\n";
    write!(stream, "POST /v1.44{path} HTTP/1.1\r\n{head}").unwrap();
    stream
}

fn send_chunk(stream: &mut UnixStream) -> std::io::Result<()> {
    write!(stream, "{CHUNK:x}\r\n")?;
    stream.write_all(&[0; CHUNK])?;
    stream.write_all(b"\r\n")
}

/// The complete answer, up to the end of the connection.
fn answer(stream: &mut UnixStream) -> String {
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    assert!(text.starts_with("HTTP/1.1 400 "), "{text}");
    text
}

#[test]
fn a_client_that_sends_everything_first_still_gets_the_reason() {
    let mut server = Server::start("refused-all");
    for (path, reason) in UPLOADS {
        let mut stream = begin(&server, path);
        // Let the answer arrive before the rest is on its way.
        thread::sleep(Duration::from_millis(100));
        for _ in 0..32 {
            send_chunk(&mut stream).unwrap();
        }
        stream.write_all(b"0\r\n\r\n").unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let text = answer(&mut stream);
        assert!(text.contains(reason), "{text}");
    }
    server.shutdown();
}

/// Docker's client reads while it sends. On a busy machine it can have sent
/// megabytes before it looks. This one never looks before the end.
#[test]
fn a_large_upload_that_is_sent_before_the_answer_is_read_still_gets_the_reason() {
    let mut server = Server::start("refused-large");
    for (path, reason) in UPLOADS {
        let mut stream = begin(&server, path);
        for sent in 0..(12 << 20) / CHUNK {
            send_chunk(&mut stream).unwrap_or_else(|e| panic!("{path}, chunk {sent}: {e}"));
        }
        stream.write_all(b"0\r\n\r\n").unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let text = answer(&mut stream);
        assert!(text.contains(reason), "{text}");
    }
    server.shutdown();
}

/// Such a client sends nothing until the server agrees.
#[test]
fn a_client_that_asks_first_gets_the_reason_before_it_sends() {
    let mut server = Server::start("refused-expect");
    for (path, reason) in UPLOADS {
        let mut stream = server.connect();
        let head = "Content-Length: 8388608\r\nExpect: 100-continue\r\n\r\n";
        write!(stream, "POST /v1.44{path} HTTP/1.1\r\n{head}").unwrap();
        let text = answer(&mut stream);
        assert!(text.contains(reason), "{text}");
    }
    server.shutdown();
}

#[test]
fn a_client_that_stops_halfway_holds_up_nobody() {
    let mut server = Server::start("refused-half");
    let mut silent = Vec::new();
    for (path, reason) in UPLOADS {
        let mut stream = begin(&server, path);
        send_chunk(&mut stream).unwrap();
        let text = answer(&mut stream);
        assert!(text.contains(reason), "{text}");
        silent.push(stream);
    }
    let started = Instant::now();
    for _ in 0..100 {
        server.call("GET", "/version", 200);
    }
    assert!(started.elapsed() < Duration::from_secs(2));
    server.shutdown();
}

#[test]
fn a_client_that_never_stops_is_cut_off_and_holds_up_nobody() {
    let mut server = Server::start("refused-endless");
    for (path, reason) in UPLOADS {
        let mut stream = begin(&server, path);
        let mut reader = stream.try_clone().unwrap();
        let endless = thread::spawn(move || {
            let mut sent = 0;
            while send_chunk(&mut stream).is_ok() {
                sent += CHUNK;
                assert!(sent < 64 << 20, "no limit");
            }
        });
        let mut slowest = Duration::ZERO;
        while !endless.is_finished() {
            let started = Instant::now();
            server.call("GET", "/version", 200);
            slowest = slowest.max(started.elapsed());
        }
        endless.join().unwrap();
        assert!(slowest < Duration::from_secs(1), "{slowest:?}");
        // The answer was sent long before the connection ended.
        let mut text = [0; 1024];
        let count = reader.read(&mut text).unwrap();
        let text = String::from_utf8_lossy(&text[..count]);
        assert!(text.contains(reason), "{text}");
    }
    server.shutdown();
}

#[test]
fn docker_shows_why_an_upload_was_refused() {
    let mut server = Server::start("refused-cli");
    let archive = server.base.join("archive");
    fs::write(&archive, vec![0; 8 << 20]).unwrap();
    let archive = archive.to_str().unwrap();
    for (args, reason) in [
        (["import", archive], UPLOADS[2].1),
        (["load", "--input"], UPLOADS[0].1),
    ] {
        let Some(mut command) = docker_command(&server, &args) else {
            return;
        };
        if args[0] == "load" {
            command.arg(archive);
        }
        let output = command.output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains(reason),
            "{error}"
        );
    }
    server.shutdown();
}

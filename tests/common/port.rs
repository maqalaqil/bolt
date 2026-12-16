use std::{
    fs::File,
    io::Read,
    net::{Ipv4Addr, TcpListener},
};

/// Hold a localhost port that a test gives back and expects to find free
/// again. The kernel hands out ports from 32768 to everything else that asks
/// for any port, so such a port could go to another program in between.
pub fn hold() -> TcpListener {
    let mut random = File::open("/dev/urandom").unwrap();
    for _ in 0..100 {
        let mut bytes = [0; 2];
        random.read_exact(&mut bytes).unwrap();
        let port = 20_000 + u16::from_ne_bytes(bytes) % 12_000;
        if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            return listener;
        }
    }
    panic!("no free port from 20000 to 32000");
}

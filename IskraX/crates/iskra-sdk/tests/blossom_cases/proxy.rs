use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    thread::{self, JoinHandle},
    time::Duration,
};

use serde_json::{Value, json};

use super::{Fixture, HOST, route};

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Socks5,
    HttpConnect,
}

pub(super) fn selected(fixture: &Fixture, kind: Kind, count: usize) -> (Value, JoinHandle<()>) {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = proxy.local_addr().unwrap();
    let destination = fixture.address;
    let mut selected = route(fixture);
    selected.as_object_mut().unwrap().remove("address");
    let label = match kind {
        Kind::Socks5 => "socks5",
        Kind::HttpConnect => "http_connect",
    };
    selected["proxy"] = json!({"kind":label,"address":proxy_address.to_string()});

    let forwarder = thread::spawn(move || {
        for _ in 0..count {
            let (mut client, _) = proxy.accept().unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            client
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            match kind {
                Kind::Socks5 => socks(&mut client, destination.port()),
                Kind::HttpConnect => connect(&mut client, destination.port()),
            }
            // Only the proxy maps HOST's reserved .invalid hostname to this
            // origin. Forward the complete TLS handshake before any HTTP.
            let mut handshake = [0; 5];
            client.read_exact(&mut handshake).unwrap();
            assert_eq!(handshake[0], 22);
            assert_eq!(handshake[1], 3);
            let mut origin = TcpStream::connect(destination).unwrap();
            origin.write_all(&handshake).unwrap();
            pipe(client, origin);
        }
    });
    (selected, forwarder)
}

fn socks(client: &mut TcpStream, port: u16) {
    let mut greeting = [0; 3];
    client.read_exact(&mut greeting).unwrap();
    assert_eq!(greeting, [5, 1, 0]);
    client.write_all(&[5, 0]).unwrap();
    let mut command = [0; 5];
    client.read_exact(&mut command).unwrap();
    assert_eq!(command, [5, 1, 0, 3, HOST.len().try_into().unwrap()]);
    let mut target = vec![0; usize::from(command[4]) + 2];
    client.read_exact(&mut target).unwrap();
    assert_eq!(&target[..HOST.len()], HOST.as_bytes());
    assert_eq!(&target[HOST.len()..], &port.to_be_bytes());
    client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
}

fn connect(client: &mut TcpStream, port: u16) {
    let expected = format!("CONNECT {HOST}:{port} HTTP/1.1\r\nHost: {HOST}:{port}\r\n\r\n");
    let mut wire = vec![0; expected.len()];
    client.read_exact(&mut wire).unwrap();
    assert_eq!(wire, expected.as_bytes());
    client.write_all(b"HTTP/1.1 200 Tunnel\r\n\r\n").unwrap();
}

fn pipe(mut client: TcpStream, mut origin: TcpStream) {
    let mut down = client.try_clone().unwrap();
    let mut up = origin.try_clone().unwrap();
    let send = thread::spawn(move || {
        let _ = io::copy(&mut client, &mut up);
        let _ = up.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut origin, &mut down);
    let _ = down.shutdown(Shutdown::Write);
    send.join().unwrap();
}

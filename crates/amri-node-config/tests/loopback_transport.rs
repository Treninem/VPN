//! Exercises the production import, renderer and process supervisor with the packaged core.
//! Both the encrypted peer and the HTTP destination listen exclusively on loopback.
use amri_external_core::{sing_box_process_spec, SupervisedProcessAdapter};
use amri_node_config::{materialize_connect_request, MaterializeOptions};
use amri_singbox_renderer::ProductionSingBoxRenderer;
use amri_subscriptions::parse_node_uri;
use amri_transport::TransportManager;
use serde_json::json;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct Peer(Child);

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_peer(core: &str, port: u16) -> Peer {
    let mut peer = Peer(
        Command::new(core)
            .args(["run", "-c", "stdin"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let config = json!({
        "log": {"disabled": true},
        "inbounds": [{"type":"shadowsocks","listen":"127.0.0.1","listen_port":port,
                      "method":"aes-128-gcm","password":"local-fixture"}],
        "outbounds": [{"type":"direct"}]
    });
    serde_json::to_writer(peer.0.stdin.take().unwrap(), &config).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline && peer.0.try_wait().unwrap().is_none());
        thread::sleep(Duration::from_millis(50));
    }
    peer
}

fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn fetch(proxy: u16, destination: u16) -> std::io::Result<String> {
    let mut socket = TcpStream::connect(("127.0.0.1", proxy))?;
    socket.set_read_timeout(Some(Duration::from_secs(6)))?;
    write!(socket, "GET http://127.0.0.1:{destination}/ HTTP/1.1\r\nHost: 127.0.0.1:{destination}\r\nConnection: close\r\n\r\n")?;
    let mut response = String::new();
    socket.read_to_string(&mut response)?;
    Ok(response)
}

#[test]
#[ignore = "requires the packaged sing-box binary"]
fn encrypted_peer_loss_and_return() {
    let core = std::env::var("AMRI_TEST_CORE").unwrap();
    let destination = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = destination.local_addr().unwrap().port();
    thread::spawn(move || {
        for connection in destination.incoming() {
            let mut socket = connection.unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = [0; 1024];
            if socket.read(&mut request).is_ok() {
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\namri-loopback");
            }
        }
    });

    let peer_port = free_port();
    let peer = start_peer(&core, peer_port);
    let proxy = free_port();
    let uri = format!("ss://aes-128-gcm:local-fixture@127.0.0.1:{peer_port}");
    let node = parse_node_uri("local", &uri).unwrap();
    let request = materialize_connect_request(
        node,
        "loopback",
        MaterializeOptions {
            local_port: Some(proxy),
        },
    )
    .unwrap();
    let mut manager = TransportManager::new();
    manager
        .register(SupervisedProcessAdapter::new(
            sing_box_process_spec(core.clone()),
            ProductionSingBoxRenderer,
        ))
        .unwrap();
    let session = manager.connect(request).unwrap();
    assert!(fetch(proxy, port).unwrap().ends_with("amri-loopback"));
    drop(peer);
    assert!(!fetch(proxy, port)
        .unwrap_or_default()
        .contains("amri-loopback"));
    let _restored_peer = start_peer(&core, peer_port);
    assert!(fetch(proxy, port).unwrap().ends_with("amri-loopback"));
    manager.disconnect(&session.route_id).unwrap();
}

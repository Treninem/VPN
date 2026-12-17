//! Exercises the production import, renderer and process supervisor with the packaged core.
//! Both the encrypted peer and the HTTP destination listen exclusively on loopback.
use amri_external_core::{sing_box_process_spec, SupervisedProcessAdapter};
use amri_node_config::{materialize_connect_request, MaterializeOptions};
use amri_singbox_renderer::ProductionSingBoxRenderer;
use amri_subscriptions::parse_node_uri;
use amri_transport::TransportManager;
use serde_json::{json, Value};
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

fn spawn_peer(core: &str, config: Value) -> Peer {
    let mut peer = Peer(
        Command::new(core)
            .args(["run", "-c", "stdin"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    serde_json::to_writer(peer.0.stdin.take().unwrap(), &config).unwrap();
    peer
}

fn start_peer(core: &str, port: u16) -> Peer {
    let config = json!({
        "log": {"disabled": true},
        "inbounds": [{"type":"shadowsocks","listen":"127.0.0.1","listen_port":port,
                      "method":"aes-128-gcm","password":"local-fixture"}],
        "outbounds": [{"type":"direct"}]
    });
    let mut peer = spawn_peer(core, config);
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

fn fetch(proxy: u16, host: &str, destination: u16) -> std::io::Result<String> {
    let mut socket = TcpStream::connect(("127.0.0.1", proxy))?;
    socket.set_read_timeout(Some(Duration::from_secs(6)))?;
    write!(socket, "GET http://{host}:{destination}/ HTTP/1.1\r\nHost: {host}:{destination}\r\nConnection: close\r\n\r\n")?;
    let mut response = String::new();
    socket.read_to_string(&mut response)?;
    Ok(response)
}

#[test]
#[ignore = "requires the packaged sing-box binary"]
fn encrypted_peer_loss_and_return() {
    let core = std::env::var("AMRI_TEST_CORE").unwrap();
    let port = local_http_server();
    let peer_port = free_port();
    let peer = start_peer(&core, peer_port);
    let proxy = free_port();
    let uri = format!("ss://aes-128-gcm:local-fixture@127.0.0.1:{peer_port}");
    let (mut manager, route) = connect(&core, &uri, proxy);
    assert!(fetch(proxy, "127.0.0.1", port)
        .unwrap()
        .ends_with("amri-loopback"));
    drop(peer);
    assert!(!fetch(proxy, "127.0.0.1", port)
        .unwrap_or_default()
        .contains("amri-loopback"));
    let _restored_peer = start_peer(&core, peer_port);
    assert!(fetch(proxy, "127.0.0.1", port)
        .unwrap()
        .ends_with("amri-loopback"));
    manager.disconnect(&route).unwrap();
}

fn local_http_server() -> u16 {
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

    port
}

fn connect(core: &str, uri: &str, proxy: u16) -> (TransportManager, String) {
    let node = parse_node_uri("local", uri).unwrap();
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
            sing_box_process_spec(core),
            ProductionSingBoxRenderer,
        ))
        .unwrap();
    let session = manager.connect(request).unwrap();
    (manager, session.route_id)
}

fn key_pair(core: &str) -> (String, String) {
    let output = Command::new(core)
        .args(["generate", "wg-keypair"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let keys = String::from_utf8(output.stdout).unwrap();
    let mut lines = keys
        .lines()
        .map(|line| line.split_whitespace().last().unwrap().to_owned());
    (lines.next().unwrap(), lines.next().unwrap())
}

#[test]
#[ignore = "requires the packaged sing-box binary"]
fn wireguard_carries_http_to_the_controlled_peer() {
    let core = std::env::var("AMRI_TEST_CORE").unwrap();
    let (server_private, server_public) = key_pair(&core);
    let (client_private, client_public) = key_pair(&core);
    let destination = local_http_server();
    let server = std::net::UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    let port = server.local_addr().unwrap().port();
    drop(server);
    let peer = spawn_peer(
        &core,
        json!({
            "log":{"disabled":true},
            "endpoints":[{"type":"wireguard","tag":"wg","system":false,
               "address":["10.77.0.1/32"],"listen_port":port,"private_key":server_private,
               "peers":[{"public_key":client_public,"allowed_ips":["10.77.0.2/32"]}]}],
            "outbounds":[{"type":"direct","tag":"local"}],
            "route":{"rules":[{"inbound":["wg"],"ip_cidr":["198.18.0.9/32"],"port":[destination],"action":"route",
                               "outbound":"local","override_address":"127.0.0.1"},
                              {"action":"reject"}]}
        }),
    );
    let mut url = url::Url::parse(&format!("wg://127.0.0.1:{port}")).unwrap();
    url.set_username(&client_private).unwrap();
    url.query_pairs_mut()
        .append_pair("publickey", &server_public)
        .append_pair("address", "10.77.0.2/32");
    let proxy = free_port();
    let (mut manager, route) = connect(&core, url.as_str(), proxy);
    assert!(fetch(proxy, "198.18.0.9", destination)
        .unwrap()
        .ends_with("amri-loopback"));
    drop(peer);
    assert!(!fetch(proxy, "198.18.0.9", destination)
        .unwrap_or_default()
        .contains("amri-loopback"));
    manager.disconnect(&route).unwrap();
}

#[test]
fn wireguard_rejects_incomplete_keys_and_unimplemented_options() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let key = STANDARD.encode([7u8; 32]);
    let mut uri = url::Url::parse("wireguard://127.0.0.1:51820").unwrap();
    uri.set_username(&key).unwrap();
    uri.query_pairs_mut().append_pair("address", "10.77.0.2/32");
    let parse = |url: &url::Url| {
        let node = parse_node_uri("test", url.as_str()).unwrap();
        materialize_connect_request(node, "test", MaterializeOptions::default())
    };
    assert!(parse(&uri).is_err());
    uri.query_pairs_mut().append_pair("publickey", &key);
    let request = parse(&uri).unwrap();
    assert!(!format!("{request:?}").contains(&key));
    uri.query_pairs_mut().append_pair("presharedkey", "bad");
    assert!(parse(&uri).is_err());
    uri.set_query(None);
    uri.query_pairs_mut()
        .append_pair("address", "10.77.0.2/32")
        .append_pair("publickey", &key)
        .append_pair("postup", "unsupported");
    assert!(parse(&uri).is_err());
}

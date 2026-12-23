//! @author kongweiguang

use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

use ghostdesk_infrastructure::cloud::server_client::ServerApiClient;

/// Serves exactly one HTTP response and returns the base URL.
fn serve_once(response: &'static str) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
    let url = format!("http://{}", listener.local_addr().expect("local addr"));
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut request = [0_u8; 4096];
        let read = stream.read(&mut request).expect("read request");
        assert!(read > 0);
        stream
            .write_all(response.as_bytes())
            .expect("write response");
    });
    (url, server)
}

#[tokio::test]
async fn relay_address_in_account_server_box_explains_where_it_belongs() {
    // iroh-relay answers unknown paths with a plain-text 404.
    let (url, server) = serve_once(
        "HTTP/1.1 404 Not Found\r\ncontent-length: 9\r\nconnection: close\r\n\r\nNot Found",
    );
    let err = ServerApiClient::new()
        .expect("client")
        .health(&url)
        .await
        .expect_err("a relay is not an account server");
    server.join().expect("server thread");
    assert!(err.contains("not a GhostDesk account server"), "got: {err}");
    assert!(err.contains("relay policy"), "got: {err}");
}

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Response, StatusCode},
    routing::get,
};
use crayon_core::{
    config::{MAX_CONFIG_SOURCE_BYTES, load_payload},
    http::{Net, Request},
};
use reqwest::Method;
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Notify,
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

struct Server {
    address: String,
    sent: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Server {
    async fn new(headers: &str, body: Vec<u8>, finish: bool) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/fixture", listener.local_addr().unwrap());
        let sent = Arc::new(Notify::new());
        let response = format!("HTTP/1.1 200 OK\r\n{headers}\r\n").into_bytes();
        let task = tokio::spawn({
            let sent = sent.clone();
            async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let count = socket.read(&mut buffer).await.unwrap();
                    assert_ne!(count, 0);
                    request.extend_from_slice(&buffer[..count]);
                }
                if socket.write_all(&response).await.is_err() {
                    return;
                }
                if socket.write_all(&body).await.is_err() {
                    return;
                }
                sent.notify_one();
                if finish {
                    socket.shutdown().await.unwrap();
                } else {
                    std::future::pending::<()>().await;
                }
            }
        });
        Self {
            address,
            sent,
            task,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn content_length_above_limit_is_rejected_before_the_body_arrives() {
    let server = Server::new("Content-Length: 4\r\n", vec![], false).await;
    let error = tokio::time::timeout(
        Duration::from_secs(2),
        Net::new().unwrap().get_limited(
            &server.address,
            &json!({}),
            30.0,
            &CancellationToken::new(),
            3,
        ),
    )
    .await
    .expect("the advertised length must fail without awaiting body bytes")
    .unwrap_err();
    assert!(error.to_string().contains("3 字节"));
}

#[tokio::test]
async fn oversized_request_body_is_rejected_before_connecting() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/fixture", listener.local_addr().unwrap());
    let body = vec![b'x'; 32 * 1024 * 1024 + 1];
    let result = Net::new()
        .unwrap()
        .request_limited(
            Request {
                url: &address,
                method: Method::POST,
                headers: &json!({"Content-Type":"application/octet-stream"}),
                body: Some(body),
                timeout: 30.0,
                allow_http_error: false,
            },
            &CancellationToken::new(),
            1024,
        )
        .await;
    assert!(
        result.unwrap_err().to_string().contains("33554432 字节"),
        "oversized request bodies must be rejected locally"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "the request must fail before opening a connection"
    );
}

#[tokio::test]
async fn limited_get_keeps_exact_limits_for_chunked_and_unknown_lengths() {
    for (headers, body) in [
        ("Connection: close\r\n", b"abcd".to_vec()),
        (
            "Transfer-Encoding: chunked\r\n",
            b"2\r\nab\r\n2\r\ncd\r\n0\r\n\r\n".to_vec(),
        ),
        ("Content-Length: 4\r\n", b"abcd".to_vec()),
    ] {
        let server = Server::new(headers, body, true).await;
        let response = Net::new()
            .unwrap()
            .get_limited(
                &server.address,
                &json!({}),
                30.0,
                &CancellationToken::new(),
                4,
            )
            .await
            .unwrap();
        assert_eq!(response.bytes, b"abcd");
        assert_eq!(response.status, 200);
        assert_eq!(response.url, server.address);
    }
}

#[tokio::test]
async fn unknown_and_chunked_bodies_stop_at_the_first_excess_byte_without_eof() {
    for (headers, body) in [
        ("Connection: close\r\n", b"abcd".to_vec()),
        (
            "Transfer-Encoding: chunked\r\n",
            b"2\r\nab\r\n2\r\ncd\r\n".to_vec(),
        ),
    ] {
        let server = Server::new(headers, body, false).await;
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            Net::new().unwrap().get_limited(
                &server.address,
                &json!({}),
                30.0,
                &CancellationToken::new(),
                3,
            ),
        )
        .await
        .expect("an excess chunk must fail before the server closes the response")
        .unwrap_err();
        assert!(error.to_string().contains("3 字节"));
    }
}

#[tokio::test]
async fn limited_request_preserves_cancellation_while_body_is_incomplete() {
    let server = Server::new("Content-Length: 4\r\n", b"a".to_vec(), false).await;
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        let address = server.address.clone();
        async move {
            Net::new()
                .unwrap()
                .request_limited(
                    Request {
                        url: &address,
                        method: Method::GET,
                        headers: &json!({}),
                        body: None,
                        timeout: 30.0,
                        allow_http_error: false,
                    },
                    &cancel,
                    4,
                )
                .await
        }
    });
    server.sent.notified().await;
    cancel.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("cancellation must interrupt an incomplete body")
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("取消"));
}

#[tokio::test]
async fn response_limits_apply_to_decoded_gzip_bytes() {
    use std::io::Write;
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(&vec![b'x'; 4096]).unwrap();
    let compressed = gzip.finish().unwrap();
    assert!(compressed.len() < 64);
    let headers = format!(
        "Content-Encoding: gzip\r\nContent-Length: {}\r\n",
        compressed.len()
    );
    let server = Server::new(&headers, compressed, true).await;
    let error = Net::new()
        .unwrap()
        .get_limited(
            &server.address,
            &json!({}),
            30.0,
            &CancellationToken::new(),
            64,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("64 字节"));
}

#[tokio::test]
async fn zero_byte_limit_accepts_only_an_empty_response() {
    for (body, expected_ok) in [(vec![], true), (b"x".to_vec(), false)] {
        let headers = format!("Content-Length: {}\r\n", body.len());
        let server = Server::new(&headers, body, true).await;
        let result = Net::new()
            .unwrap()
            .get_limited(
                &server.address,
                &json!({}),
                30.0,
                &CancellationToken::new(),
                0,
            )
            .await;
        assert_eq!(result.is_ok(), expected_ok);
    }
}

#[tokio::test]
async fn config_rejects_an_oversized_advertised_body_before_downloading() {
    let headers = format!("Content-Length: {}\r\n", MAX_CONFIG_SOURCE_BYTES + 1);
    let server = Server::new(&headers, vec![], false).await;
    let error = tokio::time::timeout(
        Duration::from_secs(2),
        load_payload(
            &Net::new().unwrap(),
            &server.address,
            30.0,
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("configuration must apply its own limit before downloading")
    .unwrap_err();
    assert!(error.to_string().contains("33554432 字节"));
}

#[tokio::test]
async fn config_stops_oversized_unknown_length_and_chunked_streams() {
    for chunked in [false, true] {
        let bytes = vec![b' '; MAX_CONFIG_SOURCE_BYTES + 1];
        let (headers, body) = if chunked {
            let mut body = format!("{:x}\r\n", bytes.len()).into_bytes();
            body.extend_from_slice(&bytes);
            body.extend_from_slice(b"\r\n");
            ("Transfer-Encoding: chunked\r\n", body)
        } else {
            ("Connection: close\r\n", bytes)
        };
        let server = Server::new(headers, body, false).await;
        let error = tokio::time::timeout(
            Duration::from_secs(5),
            load_payload(
                &Net::new().unwrap(),
                &server.address,
                30.0,
                &CancellationToken::new(),
            ),
        )
        .await
        .expect("configuration must reject excess bytes without waiting for EOF")
        .unwrap_err();
        assert!(error.to_string().contains("33554432 字节"));
    }
}

#[tokio::test]
async fn cross_origin_redirect_does_not_forward_custom_source_headers() {
    let received_headers = Arc::new(Mutex::new(Vec::<HeaderMap>::new()));
    let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_url = format!("http://{}/target", target_listener.local_addr().unwrap());
    let target_task = tokio::spawn({
        let received_headers = received_headers.clone();
        async move {
            let app = Router::new().route(
                "/target",
                get(move |headers: HeaderMap| {
                    let received_headers = received_headers.clone();
                    async move {
                        received_headers.lock().unwrap().push(headers);
                        "target"
                    }
                }),
            );
            axum::serve(target_listener, app).await.unwrap();
        }
    });

    let source_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source_url = format!("http://{}/redirect", source_listener.local_addr().unwrap());
    let source_task = tokio::spawn({
        let target_url = target_url.clone();
        async move {
            let app = Router::new().route(
                "/redirect",
                get(move || {
                    let target_url = target_url.clone();
                    async move {
                        Response::builder()
                            .status(StatusCode::FOUND)
                            .header("Location", target_url)
                            .body(Body::empty())
                            .unwrap()
                    }
                }),
            );
            axum::serve(source_listener, app).await.unwrap();
        }
    });

    let result = Net::new()
        .unwrap()
        .get(
            &source_url,
            &json!({"X-Api-Key":"source-secret"}),
            5.0,
            &CancellationToken::new(),
        )
        .await;

    source_task.abort();
    target_task.abort();
    assert!(result.is_err(), "cross-origin redirects must be rejected");
    assert!(
        received_headers.lock().unwrap().is_empty(),
        "the redirected host must not receive any source headers"
    );
}

#[tokio::test]
async fn cross_origin_redirect_strips_standard_credentials_and_keeps_media_headers() {
    let received_headers = Arc::new(Mutex::new(Vec::<HeaderMap>::new()));
    let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_url = format!("http://{}/target", target_listener.local_addr().unwrap());
    let target_task = tokio::spawn({
        let received_headers = received_headers.clone();
        async move {
            let app = Router::new().route(
                "/target",
                get(move |headers: HeaderMap| {
                    let received_headers = received_headers.clone();
                    async move {
                        received_headers.lock().unwrap().push(headers);
                        "target"
                    }
                }),
            );
            axum::serve(target_listener, app).await.unwrap();
        }
    });

    let source_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source_url = format!("http://{}/redirect", source_listener.local_addr().unwrap());
    let source_task = tokio::spawn(async move {
        let app = Router::new().route(
            "/redirect",
            get(move || {
                let target_url = target_url.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::FOUND)
                        .header("Location", target_url)
                        .body(Body::empty())
                        .unwrap()
                }
            }),
        );
        axum::serve(source_listener, app).await.unwrap();
    });

    let result = Net::new()
        .unwrap()
        .get(
            &source_url,
            &json!({
                "Authorization":"Bearer source-secret",
                "Cookie":"session=source-secret",
                "Range":"bytes=0-4095"
            }),
            5.0,
            &CancellationToken::new(),
        )
        .await;

    source_task.abort();
    target_task.abort();
    let response = result.expect("public media redirects to a CDN must be followed");
    assert_eq!(response.text(), "target");
    let received_headers = received_headers.lock().unwrap();
    assert_eq!(received_headers.len(), 1);
    assert!(!received_headers[0].contains_key("authorization"));
    assert!(!received_headers[0].contains_key("cookie"));
    assert_eq!(received_headers[0]["range"], "bytes=0-4095");
}

#[tokio::test]
async fn same_origin_redirect_preserves_custom_source_headers() {
    let received_headers = Arc::new(Mutex::new(Vec::<HeaderMap>::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn({
        let received_headers = received_headers.clone();
        let target_url = format!("{base_url}/target");
        async move {
            let app = Router::new()
                .route(
                    "/redirect",
                    get(move || {
                        let target_url = target_url.clone();
                        async move {
                            Response::builder()
                                .status(StatusCode::FOUND)
                                .header("Location", target_url)
                                .body(Body::empty())
                                .unwrap()
                        }
                    }),
                )
                .route(
                    "/target",
                    get(move |headers: HeaderMap| {
                        let received_headers = received_headers.clone();
                        async move {
                            received_headers.lock().unwrap().push(headers);
                            "target"
                        }
                    }),
                );
            axum::serve(listener, app).await.unwrap();
        }
    });

    let response = Net::new()
        .unwrap()
        .get(
            &format!("{base_url}/redirect"),
            &json!({"X-Api-Key":"source-secret"}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    task.abort();
    assert_eq!(response.text(), "target");
    assert_eq!(
        received_headers.lock().unwrap()[0]["x-api-key"],
        "source-secret"
    );
}

#![allow(dead_code)]

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

pub struct TestServerState {
    pub data: Arc<Vec<u8>>,
    pub supports_range: bool,
    pub throttle_first_range_ms: u64,
}

pub async fn spawn_test_server(state: TestServerState) -> String {
    let shared = Arc::new(state);
    let app = Router::new()
        .route("/sample.bin", get(serve_file).head(head_file))
        .with_state(shared);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/sample.bin")
}

async fn head_file(State(state): State<Arc<TestServerState>>) -> Response {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_LENGTH, state.data.len().to_string())
        .header(header::ETAG, "\"purrdl-test-etag-v1\"")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"verified_payload.bin\"",
        );
    if state.supports_range {
        builder = builder.header(header::ACCEPT_RANGES, "bytes");
    }
    builder.body(Body::empty()).unwrap()
}

async fn serve_file(State(state): State<Arc<TestServerState>>, headers: HeaderMap) -> Response {
    let total = state.data.len();

    if state.supports_range
        && let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
        && let Some(spec) = range_val.strip_prefix("bytes=")
        && let Some((s, e)) = spec.split_once('-')
        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
        && start <= end
        && end < total
    {
        let slice = state.data[start..=end].to_vec();
        let content_range = format!("bytes {start}-{end}/{total}");
        let slow = start == 0 && state.throttle_first_range_ms > 0;
        let delay_ms = state.throttle_first_range_ms;

        if slow {
            // Stream slowly in 64 KiB chunks so faster workers steal the tail of segment 0!
            let stream = async_stream_chunks(slice, 64 * 1024, delay_ms);
            return Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::CONTENT_RANGE, content_range)
                .header(header::CONTENT_LENGTH, (end - start + 1).to_string())
                .header(header::ETAG, "\"purrdl-test-etag-v1\"")
                .header(
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"verified_payload.bin\"",
                )
                .body(Body::from_stream(stream))
                .unwrap();
        }

        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_RANGE, content_range)
            .header(header::CONTENT_LENGTH, slice.len().to_string())
            .header(header::ETAG, "\"purrdl-test-etag-v1\"")
            .header(
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"verified_payload.bin\"",
            )
            .body(Body::from(slice))
            .unwrap();
    }

    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_LENGTH, total.to_string())
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"verified_payload.bin\"",
        );
    if state.supports_range {
        resp = resp.header(header::ACCEPT_RANGES, "bytes");
    }
    resp.body(Body::from(state.data.as_ref().clone())).unwrap()
}

pub fn async_stream_chunks(
    data: Vec<u8>,
    chunk_size: usize,
    delay_ms: u64,
) -> impl futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> {
    futures_util::stream::unfold((data, 0usize), move |(buf, pos)| async move {
        if pos >= buf.len() {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        let next_end = (pos + chunk_size).min(buf.len());
        let chunk = bytes::Bytes::copy_from_slice(&buf[pos..next_end]);
        Some((Ok(chunk), (buf, next_end)))
    })
}

pub fn make_deterministic_payload(size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size);
    let mut state: u64 = 0x5EED_CAFE_BEEF_1234;
    for _ in 0..size {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        out.push((state >> 56) as u8);
    }
    out
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

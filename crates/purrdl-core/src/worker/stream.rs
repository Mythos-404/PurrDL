use super::mirror::MirrorPool;
use super::pool::SegmentPool;
use super::{CancelReason, WRITE_BUFFER_SIZE, WorkerTuning};
use crate::error::{CoreError, CoreResult};
use crate::limiter::BandwidthLimiter;
use crate::writer::RandomAccessFile;
use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, IF_RANGE, RANGE};
use reqwest::{Client, StatusCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;
use tokio::sync::watch;

/// Races a fresh connection against a stalled tail segment and commits atomically if it wins.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_tail_hedge(
    client: &Client,
    mirrors: &Arc<MirrorPool>,
    custom_headers: &HeaderMap,
    if_range: Option<&str>,
    pool: &Arc<SegmentPool>,
    file: &RandomAccessFile,
    global_limiter: &BandwidthLimiter,
    task_limiter: &BandwidthLimiter,
    tuning: WorkerTuning,
    cancel_rx: &mut watch::Receiver<CancelReason>,
    completed_atomic: &Arc<AtomicU64>,
    connections_atomic: &Arc<AtomicUsize>,
    seg_id: u32,
    start: u64,
    end: u64,
    victim_mirror: Option<usize>,
) {
    let expected_len = (end - start + 1) as usize;
    let (mirror_idx, url) = mirrors.acquire(victim_mirror);

    let range_header = format!("bytes={start}-{end}");
    let mut req = client
        .get(&url)
        .headers(custom_headers.clone())
        .header(RANGE, range_header);
    if let Some(token) = if_range
        && mirror_idx == 0
        && mirrors.mirror_count() == 1
    {
        req = req.header(IF_RANGE, token);
    }

    let started = Instant::now();
    let resp = tokio::select! {
        biased;
        _ = cancel_rx.changed() => {
            mirrors.release(mirror_idx);
            pool.release_hedge(seg_id);
            return;
        }
        res = req.send() => match res {
            Ok(r) if r.status() == StatusCode::PARTIAL_CONTENT || (r.status() == StatusCode::OK && start == 0) => r,
            _ => {
                mirrors.release(mirror_idx);
                mirrors.report_failure(mirror_idx);
                pool.release_hedge(seg_id);
                return;
            }
        }
    };

    connections_atomic.fetch_add(1, Ordering::Relaxed);
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::with_capacity(expected_len);

    while buf.len() < expected_len {
        if pool.is_segment_done(seg_id) {
            break;
        }
        let next = tokio::select! {
            biased;
            _ = cancel_rx.changed() => break,
            timed = tokio::time::timeout(tuning.read_stall_timeout, stream.next()) => {
                match timed {
                    Ok(item) => item,
                    Err(_) => break,
                }
            }
        };
        match next {
            Some(Ok(chunk)) => {
                let take = chunk.len().min(expected_len - buf.len());
                if !super::acquire_bandwidth(global_limiter, task_limiter, take, cancel_rx).await {
                    break;
                }
                buf.extend_from_slice(&chunk[..take]);
            }
            _ => break,
        }
    }

    connections_atomic.fetch_sub(1, Ordering::Relaxed);
    mirrors.release(mirror_idx);

    if buf.len() == expected_len && !pool.is_segment_done(seg_id) {
        mirrors.report_throughput(mirror_idx, expected_len as u64, started.elapsed());
        if file.write_all_at(start, Bytes::from(buf)).await.is_ok() {
            let delta = pool.complete_hedged_segment(seg_id, end);
            completed_atomic.fetch_add(delta, Ordering::Relaxed);
            tracing::debug!(seg_id, expected_len, "tail hedged request won the race!");
        }
    }

    pool.release_hedge(seg_id);
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn single_stream_download(
    client: Client,
    url: String,
    custom_headers: HeaderMap,
    file: RandomAccessFile,
    global_limiter: BandwidthLimiter,
    task_limiter: BandwidthLimiter,
    tuning: WorkerTuning,
    mut cancel_rx: watch::Receiver<CancelReason>,
    completed_atomic: Arc<AtomicU64>,
    connections_atomic: Arc<AtomicUsize>,
    mirrors: &MirrorPool,
    mirror_id: usize,
) -> CoreResult<u64> {
    completed_atomic.store(0, Ordering::Relaxed);
    let resp = tokio::select! {
        biased;
        _ = cancel_rx.changed() => return Err(CoreError::Cancelled),
        res = client.get(&url).headers(custom_headers).send() => res?,
    };

    let status = resp.status();
    if !status.is_success() {
        return Err(CoreError::HttpStatus {
            status: status.as_u16(),
            url,
        });
    }

    connections_atomic.fetch_add(1, Ordering::Relaxed);
    let mut stream = resp.bytes_stream();
    let mut offset: u64 = 0;
    let mut write_buf = Vec::with_capacity(WRITE_BUFFER_SIZE);
    let mut buf_start_offset = 0u64;
    let mut result = Ok(());
    let mut sample_start = Instant::now();
    let mut sample_offset = 0;

    loop {
        let next = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                result = Err(CoreError::Cancelled);
                break;
            }
            timed = tokio::time::timeout(tuning.read_stall_timeout, stream.next()) => {
                match timed {
                    Ok(item) => item,
                    Err(_) => {
                        result = Err(CoreError::Other("connection stalled (read timeout)".into()));
                        break;
                    }
                }
            }
        };

        match next {
            Some(Ok(chunk)) => {
                if chunk.is_empty() {
                    continue;
                }
                let len = chunk.len();
                if !super::acquire_bandwidth(&global_limiter, &task_limiter, len, &mut cancel_rx)
                    .await
                {
                    result = Err(CoreError::Cancelled);
                    break;
                }

                if !write_buf.is_empty() && write_buf.len() + len > WRITE_BUFFER_SIZE {
                    match file
                        .write_all_at_reuse(buf_start_offset, std::mem::take(&mut write_buf))
                        .await
                    {
                        Ok(mut reused) => {
                            reused.clear();
                            write_buf = reused;
                        }
                        Err(err) => {
                            result = Err(err);
                            break;
                        }
                    }
                }

                if len >= WRITE_BUFFER_SIZE {
                    if let Err(err) = file.write_all_at(offset, chunk).await {
                        result = Err(err);
                        break;
                    }
                } else {
                    if write_buf.is_empty() {
                        buf_start_offset = offset;
                    }
                    write_buf.extend_from_slice(&chunk);
                }
                offset += len as u64;
                completed_atomic.store(offset, Ordering::Relaxed);
                if sample_start.elapsed() >= std::time::Duration::from_millis(250) {
                    mirrors.report_throughput(
                        mirror_id,
                        offset - sample_offset,
                        sample_start.elapsed(),
                    );
                    sample_start = Instant::now();
                    sample_offset = offset;
                }

                if write_buf.len() >= WRITE_BUFFER_SIZE {
                    match file
                        .write_all_at_reuse(buf_start_offset, std::mem::take(&mut write_buf))
                        .await
                    {
                        Ok(mut reused) => {
                            reused.clear();
                            write_buf = reused;
                        }
                        Err(err) => {
                            result = Err(err);
                            break;
                        }
                    }
                }
            }
            Some(Err(err)) => {
                result = Err(CoreError::Http(err));
                break;
            }
            None => break,
        }
    }

    if result.is_ok() && !write_buf.is_empty() {
        let payload = Bytes::from(std::mem::take(&mut write_buf));
        result = file.write_all_at(buf_start_offset, payload).await;
    }

    connections_atomic.fetch_sub(1, Ordering::Relaxed);
    mirrors.report_throughput(mirror_id, offset - sample_offset, sample_start.elapsed());
    result?;
    Ok(offset)
}

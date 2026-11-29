use super::mirror::MirrorPool;
use super::pool::{SegmentPool, WorkItem};
use super::{CancelReason, MAX_SEGMENT_RETRIES, WRITE_BUFFER_SIZE, WorkerTuning};
use crate::error::{CoreError, CoreResult};
use crate::limiter::BandwidthLimiter;
use crate::writer::RandomAccessFile;
use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, IF_RANGE, RANGE};
use reqwest::{Client, StatusCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::watch;

#[allow(clippy::too_many_arguments)]
pub(super) async fn segmented_worker_loop(
    http1_client: Client,
    fallback_client: Client,
    mirrors: Arc<MirrorPool>,
    custom_headers: HeaderMap,
    if_range: Option<String>,
    pool: Arc<SegmentPool>,
    file: RandomAccessFile,
    global_limiter: BandwidthLimiter,
    task_limiter: BandwidthLimiter,
    tuning: WorkerTuning,
    mut cancel_rx: watch::Receiver<CancelReason>,
    completed_atomic: Arc<AtomicU64>,
    connections_atomic: Arc<AtomicUsize>,
    rate_limit_hit: Arc<AtomicBool>,
) -> CoreResult<()> {
    let mut use_fallback_client = false;

    loop {
        if *cancel_rx.borrow() != CancelReason::None {
            return Err(CoreError::Cancelled);
        }

        let Some(work) = pool.claim_work(tuning.tail_hedge_delay) else {
            if !pool.has_pending_work() {
                break;
            }
            // Wait briefly so if a remaining tail segment stalls past `tail_hedge_delay`,
            // this idle worker immediately jumps in with a hedged race!
            let poll_wait = (tuning.tail_hedge_delay / 3)
                .clamp(Duration::from_millis(50), Duration::from_millis(300));
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => return Err(CoreError::Cancelled),
                _ = tokio::time::sleep(poll_wait) => continue,
            }
        };

        match work {
            WorkItem::Owned { seg_id, start, end } => {
                download_owned_segment(
                    &http1_client,
                    &fallback_client,
                    &mut use_fallback_client,
                    &mirrors,
                    &custom_headers,
                    if_range.as_deref(),
                    &pool,
                    &file,
                    &global_limiter,
                    &task_limiter,
                    tuning,
                    &mut cancel_rx,
                    &completed_atomic,
                    &connections_atomic,
                    &rate_limit_hit,
                    seg_id,
                    start,
                    end,
                )
                .await?;
            }
            WorkItem::TailHedge {
                seg_id,
                start,
                end,
                victim_mirror,
            } => {
                let client = if use_fallback_client {
                    &fallback_client
                } else {
                    &http1_client
                };
                run_tail_hedge(
                    client,
                    &mirrors,
                    &custom_headers,
                    if_range.as_deref(),
                    &pool,
                    &file,
                    &global_limiter,
                    &task_limiter,
                    tuning,
                    &mut cancel_rx,
                    &completed_atomic,
                    &connections_atomic,
                    seg_id,
                    start,
                    end,
                    victim_mirror,
                )
                .await;
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn download_owned_segment(
    http1_client: &Client,
    fallback_client: &Client,
    use_fallback_client: &mut bool,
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
    rate_limit_hit: &Arc<AtomicBool>,
    seg_id: u32,
    mut start: u64,
    end: u64,
) -> CoreResult<()> {
    let mut attempt = 0usize;
    let mut last_failed_mirror: Option<usize> = None;

    loop {
        if *cancel_rx.borrow() != CancelReason::None {
            pool.release(seg_id);
            return Err(CoreError::Cancelled);
        }
        if pool.is_segment_done(seg_id) {
            pool.release(seg_id);
            return Ok(());
        }

        let (mirror_idx, url) = mirrors.acquire(last_failed_mirror);
        pool.set_owner_mirror(seg_id, mirror_idx);

        let active_client = if *use_fallback_client {
            fallback_client
        } else {
            http1_client
        };

        let range_header = format!("bytes={start}-{end}");
        let mut req = active_client
            .get(&url)
            .headers(custom_headers.clone())
            .header(RANGE, range_header);
        if let Some(token) = if_range {
            req = req.header(IF_RANGE, token);
        }

        let resp_res = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                mirrors.release(mirror_idx);
                pool.release(seg_id);
                return Err(CoreError::Cancelled);
            }
            _ = pool.wait_segment_done(seg_id) => {
                mirrors.release(mirror_idx);
                pool.release(seg_id);
                return Ok(());
            }
            res = req.send() => res,
        };

        let resp = match resp_res {
            Ok(r) => r,
            Err(err) => {
                mirrors.release(mirror_idx);
                mirrors.report_failure(mirror_idx);
                last_failed_mirror = Some(mirror_idx);
                // If HTTP/1.1 handshake failed on an exotic H2-only server, fall back once.
                if !*use_fallback_client && mirrors.mirror_count() == 1 && attempt == 0 {
                    *use_fallback_client = true;
                }
                attempt += 1;
                if attempt > MAX_SEGMENT_RETRIES {
                    pool.release(seg_id);
                    return Err(CoreError::Http(err));
                }
                sleep_backoff(attempt, cancel_rx).await?;
                continue;
            }
        };

        let status = resp.status();
        if status == StatusCode::OK && start > 0 {
            mirrors.release(mirror_idx);
            mirrors.report_failure(mirror_idx);
            last_failed_mirror = Some(mirror_idx);
            if mirrors.mirror_count() > 1 && attempt < MAX_SEGMENT_RETRIES {
                attempt += 1;
                continue;
            }
            pool.release(seg_id);
            return Err(CoreError::RemoteFileChanged);
        }
        if status != StatusCode::PARTIAL_CONTENT && status != StatusCode::OK {
            mirrors.release(mirror_idx);
            mirrors.report_failure(mirror_idx);
            last_failed_mirror = Some(mirror_idx);
            if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE
            {
                rate_limit_hit.store(true, Ordering::Relaxed);
            }
            let retryable = status.is_server_error()
                || status == StatusCode::TOO_MANY_REQUESTS
                || mirrors.mirror_count() > 1;
            if retryable {
                attempt += 1;
                if attempt > MAX_SEGMENT_RETRIES {
                    pool.release(seg_id);
                    return Err(CoreError::HttpStatus {
                        status: status.as_u16(),
                        url,
                    });
                }
                sleep_backoff(attempt, cancel_rx).await?;
                continue;
            }
            pool.release(seg_id);
            return Err(CoreError::HttpStatus {
                status: status.as_u16(),
                url,
            });
        }

        connections_atomic.fetch_add(1, Ordering::Relaxed);
        let mut stream = resp.bytes_stream();
        let mut write_buf = Vec::with_capacity(WRITE_BUFFER_SIZE);
        let mut buf_start_offset = start;
        let mut stream_err: Option<CoreError> = None;
        let mut seg_finished = false;
        let mut kicked_slow = false;

        let stream_started = Instant::now();
        let mut window_started = Instant::now();
        let mut window_bytes = 0u64;
        let rate_limited = global_limiter.limit() > 0 || task_limiter.limit() > 0;

        loop {
            if pool.is_segment_done(seg_id) {
                seg_finished = true;
                break;
            }

            let next_chunk = tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    stream_err = Some(CoreError::Cancelled);
                    break;
                }
                _ = pool.wait_segment_done(seg_id) => {
                    seg_finished = true;
                    break;
                }
                timed = tokio::time::timeout(tuning.read_stall_timeout, stream.next()) => {
                    match timed {
                        Ok(item) => item,
                        Err(_) => {
                            stream_err = Some(CoreError::Other("connection stalled (read timeout)".into()));
                            break;
                        }
                    }
                }
            };

            match next_chunk {
                Some(Ok(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    let (offset, allowed, reached_end) =
                        pool.claim_write_window(seg_id, chunk.len());
                    if allowed == 0 {
                        seg_finished = true;
                        break;
                    }

                    global_limiter.acquire(allowed).await;
                    task_limiter.acquire(allowed).await;

                    // Flush before exceeding WRITE_BUFFER_SIZE to avoid Vec capacity doubling.
                    if !write_buf.is_empty() && write_buf.len() + allowed > WRITE_BUFFER_SIZE {
                        let flush_len = write_buf.len() as u64;
                        match file
                            .write_all_at_reuse(buf_start_offset, std::mem::take(&mut write_buf))
                            .await
                        {
                            Ok(mut reused) => {
                                reused.clear();
                                write_buf = reused;
                            }
                            Err(io_err) => {
                                stream_err = Some(io_err);
                                break;
                            }
                        }
                        let new_flushed = buf_start_offset + flush_len;
                        pool.mark_flushed(seg_id, new_flushed);
                        start = new_flushed;
                    }

                    if allowed >= WRITE_BUFFER_SIZE {
                        let payload = chunk.slice(..allowed);
                        if let Err(io_err) = file.write_all_at(offset, payload).await {
                            stream_err = Some(io_err);
                            break;
                        }
                        let new_flushed = offset + allowed as u64;
                        pool.mark_flushed(seg_id, new_flushed);
                        start = new_flushed;
                    } else {
                        if write_buf.is_empty() {
                            buf_start_offset = offset;
                        }
                        write_buf.extend_from_slice(&chunk[..allowed]);
                    }
                    completed_atomic.fetch_add(allowed as u64, Ordering::Relaxed);
                    window_bytes += allowed as u64;

                    let elapsed = window_started.elapsed();
                    if elapsed >= Duration::from_millis(250) {
                        mirrors.report_throughput(mirror_idx, window_bytes, elapsed);
                        let current_bps = window_bytes as f64 / elapsed.as_secs_f64();
                        window_bytes = 0;
                        window_started = Instant::now();

                        // Zombie / slow-connection kick-out when not rate-limited.
                        if !rate_limited
                            && stream_started.elapsed() >= tuning.low_speed_grace
                            && current_bps < tuning.min_speed_bps as f64
                            && (mirrors.mirror_count() > 1
                                || mirrors.average_peer_bps() > current_bps * 6.0)
                        {
                            tracing::debug!(
                                seg_id,
                                mirror_idx,
                                bps = current_bps as u64,
                                "kicking slow connection to switch mirror / socket"
                            );
                            kicked_slow = true;
                            break;
                        }
                    }

                    if !write_buf.is_empty()
                        && (write_buf.len() >= WRITE_BUFFER_SIZE || reached_end)
                    {
                        let flush_len = write_buf.len() as u64;
                        match file
                            .write_all_at_reuse(buf_start_offset, std::mem::take(&mut write_buf))
                            .await
                        {
                            Ok(mut reused) => {
                                reused.clear();
                                write_buf = reused;
                            }
                            Err(io_err) => {
                                stream_err = Some(io_err);
                                break;
                            }
                        }
                        let new_flushed = buf_start_offset + flush_len;
                        pool.mark_flushed(seg_id, new_flushed);
                        start = new_flushed;
                    }

                    if reached_end {
                        seg_finished = true;
                        break;
                    }
                }
                Some(Err(err)) => {
                    stream_err = Some(CoreError::Http(err));
                    break;
                }
                None => {
                    if !write_buf.is_empty() {
                        let flush_len = write_buf.len() as u64;
                        match file
                            .write_all_at_reuse(buf_start_offset, std::mem::take(&mut write_buf))
                            .await
                        {
                            Ok(mut reused) => {
                                reused.clear();
                                write_buf = reused;
                                let new_flushed = buf_start_offset + flush_len;
                                pool.mark_flushed(seg_id, new_flushed);
                                start = new_flushed;
                            }
                            Err(io_err) => {
                                stream_err = Some(io_err);
                            }
                        }
                    }
                    break;
                }
            }
        }

        if window_bytes > 0 {
            mirrors.report_throughput(mirror_idx, window_bytes, window_started.elapsed());
        }

        if !write_buf.is_empty() && !pool.is_segment_done(seg_id) {
            let flush_len = write_buf.len() as u64;
            let payload = Bytes::from(std::mem::take(&mut write_buf));
            if file.write_all_at(buf_start_offset, payload).await.is_ok() {
                let new_flushed = buf_start_offset + flush_len;
                pool.mark_flushed(seg_id, new_flushed);
                start = new_flushed;
            }
        }

        connections_atomic.fetch_sub(1, Ordering::Relaxed);
        mirrors.release(mirror_idx);

        if pool.is_segment_done(seg_id) {
            pool.release(seg_id);
            return Ok(());
        }

        if kicked_slow {
            mirrors.report_failure(mirror_idx);
            last_failed_mirror = Some(mirror_idx);
            continue;
        }

        match stream_err {
            None if seg_finished => {
                pool.release(seg_id);
                return Ok(());
            }
            None => {
                let (_, _, is_done) = pool.claim_write_window(seg_id, 0);
                if is_done {
                    pool.release(seg_id);
                    return Ok(());
                }
                mirrors.report_failure(mirror_idx);
                last_failed_mirror = Some(mirror_idx);
                attempt += 1;
                if attempt > MAX_SEGMENT_RETRIES {
                    pool.release(seg_id);
                    return Err(CoreError::Other(
                        "unexpected EOF before segment completed".to_string(),
                    ));
                }
                sleep_backoff(attempt, cancel_rx).await?;
            }
            Some(CoreError::Cancelled) => {
                pool.release(seg_id);
                return Err(CoreError::Cancelled);
            }
            Some(err) => {
                mirrors.report_failure(mirror_idx);
                last_failed_mirror = Some(mirror_idx);
                attempt += 1;
                if attempt > MAX_SEGMENT_RETRIES {
                    pool.release(seg_id);
                    return Err(err);
                }
                sleep_backoff(attempt, cancel_rx).await?;
            }
        }
    }
}

/// Races a fresh connection against a stalled tail segment and commits atomically if it wins.
#[allow(clippy::too_many_arguments)]
async fn run_tail_hedge(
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
    if let Some(token) = if_range {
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
                global_limiter.acquire(take).await;
                task_limiter.acquire(take).await;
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
                global_limiter.acquire(len).await;
                task_limiter.acquire(len).await;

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
    result?;
    Ok(offset)
}

async fn sleep_backoff(
    attempt: usize,
    cancel_rx: &mut watch::Receiver<CancelReason>,
) -> CoreResult<()> {
    let millis = (300u64 << attempt.min(5)).min(8_000);
    tokio::select! {
        biased;
        _ = cancel_rx.changed() => Err(CoreError::Cancelled),
        _ = tokio::time::sleep(Duration::from_millis(millis)) => Ok(()),
    }
}

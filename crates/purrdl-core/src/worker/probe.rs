use super::mirror::MirrorPool;
use crate::config::AppConfig;
use crate::error::{CoreError, CoreResult};
use crate::model::TaskOptions;
use crate::writer::sanitize_filename;
use percent_encoding::percent_decode_str;
use reqwest::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, ETAG, HeaderMap, HeaderName,
    HeaderValue, LAST_MODIFIED, RANGE,
};
use reqwest::{Client, StatusCode};
use std::str::FromStr;
use std::time::Duration;
use url::Url;

#[derive(Debug, Clone)]
pub struct ProbeInfo {
    pub final_url: String,
    pub total_length: Option<u64>,
    pub supports_range: bool,
    pub filename: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// When `dedicated_http1` is true, forces HTTP/1.1 so concurrent workers open independent TCP sockets
/// instead of sharing a single HTTP/2 congestion window.
pub fn build_http_client(
    options: &TaskOptions,
    config: &AppConfig,
    dedicated_http1: bool,
    read_timeout: Duration,
) -> CoreResult<Client> {
    let ua = options
        .user_agent
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&config.user_agent);

    let mut default_headers = HeaderMap::new();
    default_headers.insert(reqwest::header::ACCEPT, HeaderValue::from_static("*/*"));

    let connect_timeout = read_timeout.max(Duration::from_secs(10));
    let mut builder = Client::builder()
        .user_agent(ua)
        .default_headers(default_headers)
        .connect_timeout(connect_timeout)
        .read_timeout(read_timeout)
        .tcp_nodelay(true)
        .tcp_keepalive(Some(Duration::from_secs(15)))
        .pool_idle_timeout(Some(Duration::from_secs(15)))
        .pool_max_idle_per_host(if dedicated_http1 { 32 } else { 8 })
        .redirect(reqwest::redirect::Policy::limited(10));

    if dedicated_http1 {
        builder = builder.http1_only();
    }

    if options.no_proxy {
        builder = builder.no_proxy();
    } else {
        let proxy_url = options.proxy.as_deref().or(config.proxy.as_deref());
        if let Some(proxy_str) = proxy_url
            && !proxy_str.trim().is_empty()
        {
            let proxy = reqwest::Proxy::all(proxy_str)
                .map_err(|e| CoreError::InvalidUrl(format!("invalid proxy '{proxy_str}': {e}")))?;
            builder = builder.proxy(proxy);
        }
    }

    Ok(builder.build()?)
}

pub(super) fn build_custom_headers(options: &TaskOptions) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (k, v) in &options.headers {
        if let (Ok(name), Ok(val)) = (HeaderName::from_str(k.trim()), HeaderValue::from_str(v)) {
            map.insert(name, val);
        }
    }
    if let Some(ref referer) = options.referer
        && !referer.trim().is_empty()
        && let Ok(val) = HeaderValue::from_str(referer)
    {
        map.insert(reqwest::header::REFERER, val);
    }
    map
}

pub async fn probe_url(client: &Client, url: &str, options: &TaskOptions) -> CoreResult<ProbeInfo> {
    let parsed = Url::parse(url).map_err(|e| CoreError::InvalidUrl(e.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::InvalidUrl(format!(
            "unsupported URL scheme '{}'",
            parsed.scheme()
        )));
    }

    let custom_headers = build_custom_headers(options);
    let mut last_err: Option<CoreError> = None;

    // Single-shot `GET Range: bytes=0-0` fetches metadata + range support in one request
    // and stays compatible with presigned URLs that reject HEAD.
    for attempt in 0..3usize {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(600u64 << (attempt - 1))).await;
        }

        let resp = match client
            .get(url)
            .headers(custom_headers.clone())
            .header(RANGE, "bytes=0-0")
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                last_err = Some(CoreError::Http(err));
                continue;
            }
        };

        let status = resp.status();
        let final_url = resp.url().to_string();
        let h = resp.headers().clone();

        if status == StatusCode::PARTIAL_CONTENT {
            let total_length = h
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range_total);
            let etag = header_str(&h, ETAG);
            let last_modified = header_str(&h, LAST_MODIFIED);
            let content_disposition = header_str(&h, CONTENT_DISPOSITION);
            let filename = derive_filename(
                options.out.as_deref(),
                content_disposition.as_deref(),
                &final_url,
            );
            drop(resp);
            return Ok(ProbeInfo {
                final_url,
                total_length,
                supports_range: true,
                filename,
                etag,
                last_modified,
            });
        }

        if status.is_success() {
            let total_length = parse_content_length(&h);
            let supports_range = h
                .get(ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.eq_ignore_ascii_case("bytes"))
                .unwrap_or(false);
            let etag = header_str(&h, ETAG);
            let last_modified = header_str(&h, LAST_MODIFIED);
            let content_disposition = header_str(&h, CONTENT_DISPOSITION);
            let filename = derive_filename(
                options.out.as_deref(),
                content_disposition.as_deref(),
                &final_url,
            );
            drop(resp);
            return Ok(ProbeInfo {
                final_url,
                total_length,
                supports_range,
                filename,
                etag,
                last_modified,
            });
        }

        // Handle 0-byte files (`416 Range Not Satisfiable` with `Content-Range: bytes */0`).
        if status == StatusCode::RANGE_NOT_SATISFIABLE
            && h.get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range_total)
                == Some(0)
        {
            let content_disposition = header_str(&h, CONTENT_DISPOSITION);
            let filename = derive_filename(
                options.out.as_deref(),
                content_disposition.as_deref(),
                &final_url,
            );
            drop(resp);
            return Ok(ProbeInfo {
                final_url,
                total_length: Some(0),
                supports_range: false,
                filename,
                etag: header_str(&h, ETAG),
                last_modified: header_str(&h, LAST_MODIFIED),
            });
        }

        drop(resp);

        // Retry on rate limit or temporary server error.
        if status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::SERVICE_UNAVAILABLE
            || status == StatusCode::BAD_GATEWAY
            || status == StatusCode::GATEWAY_TIMEOUT
        {
            last_err = Some(CoreError::HttpStatus {
                status: status.as_u16(),
                url: final_url,
            });
            continue;
        }

        // If the server rejected the Range header itself (400 / 416 / 405 / 501), fall back
        // to plain HEAD -> plain GET without Range.
        if matches!(
            status,
            StatusCode::BAD_REQUEST
                | StatusCode::RANGE_NOT_SATISFIABLE
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::NOT_IMPLEMENTED
        ) {
            return probe_without_range(client, url, &custom_headers, options).await;
        }

        return Err(CoreError::HttpStatus {
            status: status.as_u16(),
            url: final_url,
        });
    }

    Err(last_err.unwrap_or_else(|| CoreError::Other(format!("failed to probe {url}"))))
}

async fn probe_without_range(
    client: &Client,
    url: &str,
    custom_headers: &HeaderMap,
    options: &TaskOptions,
) -> CoreResult<ProbeInfo> {
    if let Ok(resp) = client
        .head(url)
        .headers(custom_headers.clone())
        .send()
        .await
        && resp.status().is_success()
    {
        let final_url = resp.url().to_string();
        let h = resp.headers().clone();
        let filename = derive_filename(
            options.out.as_deref(),
            header_str(&h, CONTENT_DISPOSITION).as_deref(),
            &final_url,
        );
        return Ok(ProbeInfo {
            final_url,
            total_length: parse_content_length(&h),
            supports_range: false,
            filename,
            etag: header_str(&h, ETAG),
            last_modified: header_str(&h, LAST_MODIFIED),
        });
    }

    let resp = client
        .get(url)
        .headers(custom_headers.clone())
        .send()
        .await?;
    let status = resp.status();
    let final_url = resp.url().to_string();
    if !status.is_success() {
        return Err(CoreError::HttpStatus {
            status: status.as_u16(),
            url: final_url,
        });
    }
    let h = resp.headers().clone();
    let filename = derive_filename(
        options.out.as_deref(),
        header_str(&h, CONTENT_DISPOSITION).as_deref(),
        &final_url,
    );
    drop(resp);
    Ok(ProbeInfo {
        final_url,
        total_length: parse_content_length(&h),
        supports_range: false,
        filename,
        etag: header_str(&h, ETAG),
        last_modified: header_str(&h, LAST_MODIFIED),
    })
}

pub(super) async fn probe_mirrors(
    client: &Client,
    urls: &[String],
    options: &TaskOptions,
    mirrors: &MirrorPool,
) -> CoreResult<ProbeInfo> {
    let mut last_err: Option<CoreError> = None;
    for (idx, url) in urls.iter().enumerate() {
        match probe_url(client, url, options).await {
            Ok(info) => {
                mirrors.update_url(idx, info.final_url.clone());
                return Ok(info);
            }
            Err(err) => {
                tracing::warn!(url, "mirror probe failed, trying next mirror: {err}");
                mirrors.report_failure(idx);
                last_err = Some(err);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| CoreError::InvalidUrl("empty URL list".to_string())))
}

fn header_str(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn parse_content_range_total(header: &str) -> Option<u64> {
    let (_, total_part) = header.rsplit_once('/')?;
    total_part.trim().parse::<u64>().ok()
}

pub fn derive_filename(
    override_name: Option<&str>,
    content_disposition: Option<&str>,
    url: &str,
) -> String {
    if let Some(name) = override_name
        && !name.trim().is_empty()
    {
        return sanitize_filename(name);
    }

    if let Some(cd) = content_disposition
        && let Some(parsed) = parse_content_disposition(cd)
    {
        return sanitize_filename(&parsed);
    }

    if let Ok(parsed_url) = Url::parse(url)
        && let Some(mut segments) = parsed_url.path_segments()
        && let Some(last) = segments.rfind(|s| !s.is_empty())
    {
        let decoded = percent_decode_str(last).decode_utf8_lossy();
        if !decoded.trim().is_empty() {
            return sanitize_filename(&decoded);
        }
    }

    "download.bin".to_string()
}

fn parse_content_disposition(cd: &str) -> Option<String> {
    for part in cd.split(';') {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("filename*=") {
            let value = trimmed[10..].trim().trim_matches('"');
            if let Some((_, encoded)) = value.split_once("''") {
                let decoded = percent_decode_str(encoded).decode_utf8_lossy();
                if !decoded.trim().is_empty() {
                    return Some(decoded.into_owned());
                }
            }
        }
    }
    for part in cd.split(';') {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("filename=") {
            let value = trimmed[9..].trim().trim_matches('"');
            if !value.trim().is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

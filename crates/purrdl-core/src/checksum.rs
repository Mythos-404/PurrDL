//! Streaming, cancellable integrity checks for completed downloads.
use crate::error::{CoreError, CoreResult};
use crate::worker::CancelReason;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::fmt;
use std::io::Read;
use std::path::Path;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChecksumAlgo {
    #[serde(rename = "sha-256", alias = "sha256")]
    Sha256,
    #[serde(rename = "sha-1", alias = "sha1")]
    Sha1,
    Md5,
}

impl ChecksumAlgo {
    pub fn aria2_name(self) -> &'static str {
        match self {
            Self::Sha256 => "sha-256",
            Self::Sha1 => "sha-1",
            Self::Md5 => "md5",
        }
    }
}

impl fmt::Display for ChecksumAlgo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.aria2_name())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecksumSpec {
    pub algo: ChecksumAlgo,
    pub digest_hex: String,
}

impl ChecksumSpec {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        let (name, hex) = match raw.split_once(['=', ':']) {
            Some((name, hex)) => (Some(name.trim().to_ascii_lowercase()), hex.trim()),
            None => (None, raw),
        };
        let algo = match hex.len() {
            64 => ChecksumAlgo::Sha256,
            40 => ChecksumAlgo::Sha1,
            32 => ChecksumAlgo::Md5,
            _ => return Err("expected a 64, 40 or 32 character hex digest".into()),
        };
        if let Some(name) = name
            && name != algo.aria2_name()
            && name != algo.aria2_name().replace('-', "")
        {
            return Err(format!(
                "unsupported checksum algorithm or wrong digest length for '{name}'"
            ));
        }
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("checksum contains non-hex characters".into());
        }
        Ok(Self {
            algo,
            digest_hex: hex.to_ascii_lowercase(),
        })
    }

    pub fn to_aria2_string(&self) -> String {
        format!("{}={}", self.algo, self.digest_hex)
    }
}

pub async fn verify_file_checksum(
    path: &Path,
    spec: &ChecksumSpec,
    cancel_rx: &watch::Receiver<CancelReason>,
) -> CoreResult<()> {
    let path = path.to_owned();
    let cancel_rx = cancel_rx.clone();
    let algo = spec.algo;
    let actual = tokio::task::spawn_blocking(move || {
        if *cancel_rx.borrow() != CancelReason::None {
            return Err(CoreError::Cancelled);
        }
        let mut file = std::fs::File::open(path)?;
        let mut hasher: Box<dyn sha2::digest::DynDigest> = match algo {
            ChecksumAlgo::Sha256 => Box::new(sha2::Sha256::new()),
            ChecksumAlgo::Sha1 => Box::new(sha1::Sha1::new()),
            ChecksumAlgo::Md5 => Box::new(md5::Md5::new()),
        };
        let mut buf = vec![0; 1024 * 1024];
        loop {
            if *cancel_rx.borrow() != CancelReason::None {
                return Err(CoreError::Cancelled);
            }
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        use std::fmt::Write;
        let mut hex = String::with_capacity(hasher.output_size() * 2);
        for byte in hasher.finalize().iter() {
            write!(hex, "{byte:02x}").expect("writing to a String");
        }
        Ok(hex)
    })
    .await
    .map_err(|e| CoreError::Other(format!("checksum worker failed: {e}")))??;
    if actual != spec.digest_hex {
        return Err(CoreError::ChecksumMismatch {
            algo: algo.to_string(),
            expected: spec.digest_hex.clone(),
            actual,
        });
    }
    Ok(())
}

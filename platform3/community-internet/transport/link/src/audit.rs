// SPDX-License-Identifier: GPL-3.0-only

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use route_b_wire::Failure;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_RECORD: usize = 512;
const CHAIN_DOMAIN: &[u8] = b"sco-route-b audit chain v1\0";
const SUBJECT_DOMAIN: &[u8] = b"sco-route-b audit subject v1\0";
type Digest = Hmac<Sha256>;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Event {
    Joined,
    Refused,
    Resumed,
    Revoked,
    Stopped,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Details {
    unix: u64,
    seq: u64,
    event: Event,
    subject: Option<String>,
    reason: Option<Failure>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    details: Details,
    mac: String,
}

pub(crate) struct Audit {
    file: File,
    key: [u8; 32],
    previous: [u8; 32],
    seq: u64,
    size: usize,
    poisoned: bool,
}

impl Audit {
    pub(crate) fn open(path: &Path, key: [u8; 32]) -> Result<Self, Failure> {
        Self::open_checked(path, key).map_err(|_| Failure::Configuration)
    }

    fn open_checked(path: &Path, key: [u8; 32]) -> io::Result<Self> {
        if path.exists() && !path.metadata()?.is_file() {
            return Err(invalid());
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        file.try_lock().map_err(|_| invalid())?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_BYTES as u64 {
            return Err(invalid());
        }
        file.rewind()?;
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        (&mut file)
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_BYTES {
            return Err(invalid());
        }

        let mut previous = [0; 32];
        let mut seq = 0;
        for line in bytes.split_inclusive(|&byte| byte == b'\n') {
            if line.len() > MAX_RECORD {
                return Err(invalid());
            }
            let line = line.strip_suffix(b"\n").ok_or_else(invalid)?;
            let record: Record = serde_json::from_slice(line).map_err(|_| invalid())?;
            seq += 1;
            if record.details.seq != seq || serde_json::to_vec(&record)? != line {
                return Err(invalid());
            }
            let mut mac = [0; 32];
            hex::decode_to_slice(&record.mac, &mut mac).map_err(|_| invalid())?;
            chain_mac(&key, &previous, &record.details)?
                .verify_slice(&mac)
                .map_err(|_| invalid())?;
            previous = mac;
        }
        Ok(Self {
            file,
            key,
            previous,
            seq,
            size: bytes.len(),
            poisoned: false,
        })
    }

    pub(crate) fn record(
        &mut self,
        event: Event,
        id: Option<&str>,
        reason: Option<Failure>,
    ) -> Result<(), Failure> {
        self.append(event, id, reason)
            .map_err(|_| Failure::Configuration)
    }

    fn append(&mut self, event: Event, id: Option<&str>, reason: Option<Failure>) -> io::Result<()> {
        if self.poisoned {
            return Err(invalid());
        }
        let subject = id.map(|id| {
            let mut mac = keyed(&self.key, SUBJECT_DOMAIN);
            mac.update(id.as_bytes());
            hex::encode(mac.finalize().into_bytes())
        });
        let details = Details {
            unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| invalid())?
                .as_secs(),
            seq: self.seq + 1,
            event,
            subject,
            reason,
        };
        let mac: [u8; 32] = chain_mac(&self.key, &self.previous, &details)?
            .finalize()
            .into_bytes()
            .into();
        let mut line = serde_json::to_vec(&Record {
            details,
            mac: hex::encode(mac),
        })?;
        line.push(b'\n');
        // Keep space for a gateway stop even when the next other record cannot fit.
        let shutdown = matches!(event, Event::Stopped) && id.is_none();
        let limit = if shutdown { MAX_BYTES } else { MAX_BYTES - MAX_RECORD };
        if line.len() > MAX_RECORD || self.size + line.len() > limit {
            return Err(invalid());
        }
        if let Err(error) = self.file.write_all(&line).and_then(|()| self.file.sync_data()) {
            self.poisoned = true;
            return Err(error);
        }
        self.previous = mac;
        self.seq += 1;
        self.size += line.len();
        Ok(())
    }
}

fn keyed(key: &[u8; 32], domain: &[u8]) -> Digest {
    let mut mac = Digest::new_from_slice(key).expect("HMAC-SHA256 accepts this key length");
    mac.update(domain);
    mac
}

fn chain_mac(key: &[u8; 32], previous: &[u8; 32], details: &Details) -> io::Result<Digest> {
    let mut mac = keyed(key, CHAIN_DOMAIN);
    mac.update(previous);
    mac.update(&serde_json::to_vec(details)?);
    Ok(mac)
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "audit unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let mut random = [0; 16];
            getrandom::getrandom(&mut random).unwrap();
            let path = std::env::temp_dir().join(format!("route-b-audit-{}", hex::encode(random)));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn audit_reopen_continues_chain_and_refuses_tamper() {
        let dir = TempDir::new();
        let path = dir.0.join("audit.ndjson");
        let key = [0x35; 32];
        {
            let mut audit = Audit::open(&path, key).unwrap();
            audit.record(Event::Joined, Some("private-id"), None).unwrap();
            assert!(Audit::open(&path, key).is_err(), "second writer admitted");
        }
        {
            let mut audit = Audit::open(&path, key).unwrap();
            audit.record(Event::Resumed, Some("private-id"), None).unwrap();
        }
        let original = fs::read_to_string(&path).unwrap();
        assert!(!original.contains("private-id"));
        assert!(Audit::open(&path, key).is_ok());
        assert!(Audit::open(&path, [0x53; 32]).is_err());

        let (first, last) = original.split_once('\n').unwrap();
        for tampered in [
            original.replace("joined", "stopped"),
            format!("{last}{first}\n"),
            original.trim_end_matches('\n').to_owned(),
        ] {
            fs::write(&path, tampered).unwrap();
            assert!(Audit::open(&path, key).is_err());
        }
    }
}

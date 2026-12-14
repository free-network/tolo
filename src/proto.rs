//! The `/tolo/1` wire protocol: one CBOR map per channel message (DESIGN.md, *Wire protocol*).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
/// 256 KiB keeps libp2p-rtc's 4 MiB channel window full.
pub const CHUNK: usize = 256 * 1024;

/// The invite's own protocol, `/tolo/1/<id in hex>`, so one rtc-node (or one tab) can share
/// several invites at once, and a receiver of a finished one is told so by libp2p.
pub fn protocol(id: &[u8]) -> String {
    format!("/tolo/1/{}", data_encoding::HEXLOWER.encode(id))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Msg {
    Hello {
        v: u32,
        #[serde(with = "serde_bytes")]
        token: Vec<u8>,
    },
    Manifest {
        files: Vec<FileEntry>,
        dirs: Vec<String>,
    },
    Get {
        file: usize,
        offset: u64,
    },
    Data {
        file: usize,
        offset: u64,
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    Done,
    Error {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    #[serde(with = "serde_bytes")]
    pub hash: Vec<u8>,
    pub exec: bool,
}

impl Msg {
    pub fn error(code: &str, message: impl Into<String>) -> Self {
        Msg::Error { code: code.into(), message: message.into() }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        ciborium::into_writer(self, &mut out).expect("CBOR into a Vec can't fail");
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ciborium::from_reader(bytes).context("malformed /tolo/1 message")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let entry = FileEntry { path: "a/b.txt".into(), size: 3, hash: vec![1; 32], exec: true };
        for msg in [
            Msg::Hello { v: VERSION, token: vec![9; 16] },
            Msg::Manifest { files: vec![entry], dirs: vec!["a/empty".into()] },
            Msg::Get { file: 0, offset: 1 << 40 },
            Msg::Data { file: 0, offset: 0, bytes: b"abc".to_vec() },
            Msg::Done,
            Msg::error("used_up", "no downloads left"),
        ] {
            assert_eq!(Msg::decode(&msg.encode()).unwrap(), msg);
        }
    }

    /// The shape the browser app (cbor-x) reads and writes: a map with `t`, bytes as byte strings.
    #[test]
    fn wire_shape() {
        let bytes = Msg::Hello { v: 1, token: vec![0xab; 2] }.encode();
        let value: ciborium::Value = ciborium::from_reader(&bytes[..]).unwrap();
        let map = value.as_map().unwrap();
        let get = |k: &str| map.iter().find(|(key, _)| key.as_text() == Some(k)).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("t").as_text(), Some("hello"));
        assert_eq!(get("token").as_bytes(), Some(&vec![0xab, 0xab]));
        assert_eq!(Msg::Done.encode(), [0xa1, 0x61, b't', 0x64, b'd', b'o', b'n', b'e']);
        // The browser app's protocolFor gives the same.
        assert_eq!(protocol(&[0, 1, 2, 3, 0xfc, 0xfd, 0xfe, 0xff]), "/tolo/1/00010203fcfdfeff");
    }
}

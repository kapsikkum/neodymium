use thiserror::Error;

use crate::db::TorrentFile;
use crate::dht::bencode::{self, BValue, BencodeError};

/// Minimum accepted torrent payload size (1 KiB).
pub const MIN_TORRENT_SIZE: u64 = 1024;
/// Maximum accepted torrent payload size (1 PiB).
pub const MAX_TORRENT_SIZE: u64 = 1u64 << 50;
/// Maximum number of file entries permitted in a multi-file torrent.
pub const MAX_FILES: usize = 50_000;
/// Bencode item ceiling for torrent `info` dicts (allows multi-file lists up to `MAX_FILES`
/// while remaining bounded by `bencode::MAX_BYTES` and `bencode::MAX_DEPTH`).
const INFO_MAX_BENCODE_ITEMS: usize = 400_000;

/// Validated metadata extracted from a SHA-1-verified bencoded `info` dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTorrentInfo {
    pub name: String,
    pub total_size: u64,
    pub files: Vec<TorrentFile>,
    pub is_private: bool,
}

/// Errors produced when validating a torrent `info` dictionary.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum InfoError {
    #[error("bencode decode failed: {0}")]
    Bencode(#[from] BencodeError),
    #[error("info payload is not a dictionary")]
    NotADict,
    #[error("private torrent rejected (BEP 27 private=1)")]
    PrivateTorrent,
    #[error("torrent name is missing or empty")]
    MissingOrEmptyName,
    #[error("NUL byte found in torrent name or file path")]
    NullByte,
    #[error("invalid or empty torrent file path")]
    InvalidPath,
    #[error("torrent length missing or invalid")]
    InvalidLength,
    #[error(
        "torrent total size {0} outside allowed bounds ({MIN_TORRENT_SIZE}..={MAX_TORRENT_SIZE})"
    )]
    SizeOutOfBounds(u64),
    #[error("torrent total size overflowed u64")]
    SizeOverflow,
    #[error("torrent exceeds max file count ({MAX_FILES})")]
    TooManyFiles,
}

/// Parse and validate a SHA-1-verified bencoded `info` dictionary.
pub fn parse_info_bytes(info_bytes: &[u8]) -> Result<ParsedTorrentInfo, InfoError> {
    let val = bencode::decode_lenient_with_max_items(info_bytes, INFO_MAX_BENCODE_ITEMS)?;
    let dict = val.as_dict().ok_or(InfoError::NotADict)?;

    let is_private = dict
        .get(b"private".as_slice())
        .and_then(BValue::as_int)
        .is_some_and(|v| v == 1);
    if is_private {
        return Err(InfoError::PrivateTorrent);
    }

    let raw_name = dict
        .get(b"name.utf-8".as_slice())
        .or_else(|| dict.get(b"name".as_slice()))
        .and_then(BValue::as_bytes)
        .ok_or(InfoError::MissingOrEmptyName)?;
    let name = normalize_relative_path(&[raw_name]).map_err(|err| match err {
        InfoError::InvalidPath => InfoError::MissingOrEmptyName,
        other => other,
    })?;

    let (files, total_size) =
        if let Some(file_list) = dict.get(b"files".as_slice()).and_then(BValue::as_list) {
            if file_list.is_empty() {
                return Err(InfoError::InvalidLength);
            }
            if file_list.len() > MAX_FILES {
                return Err(InfoError::TooManyFiles);
            }

            let mut files = Vec::with_capacity(file_list.len());
            let mut total = 0u64;
            for entry in file_list {
                let entry_dict = entry.as_dict().ok_or(InfoError::InvalidPath)?;
                let length_raw = entry_dict
                    .get(b"length".as_slice())
                    .and_then(BValue::as_int)
                    .ok_or(InfoError::InvalidLength)?;
                if length_raw < 0 {
                    return Err(InfoError::InvalidLength);
                }
                let size = length_raw as u64;
                total = total.checked_add(size).ok_or(InfoError::SizeOverflow)?;

                let path_items = entry_dict
                    .get(b"path.utf-8".as_slice())
                    .or_else(|| entry_dict.get(b"path".as_slice()))
                    .and_then(BValue::as_list)
                    .ok_or(InfoError::InvalidPath)?;
                let mut raw_segments = Vec::with_capacity(path_items.len());
                for seg in path_items {
                    raw_segments.push(seg.as_bytes().ok_or(InfoError::InvalidPath)?);
                }
                let path = normalize_relative_path(&raw_segments)?;
                files.push(TorrentFile { path, size });
            }
            (files, total)
        } else {
            let length_raw = dict
                .get(b"length".as_slice())
                .and_then(BValue::as_int)
                .ok_or(InfoError::InvalidLength)?;
            if length_raw < 0 {
                return Err(InfoError::InvalidLength);
            }
            let total = length_raw as u64;
            (
                vec![TorrentFile {
                    path: name.clone(),
                    size: total,
                }],
                total,
            )
        };

    if !(MIN_TORRENT_SIZE..=MAX_TORRENT_SIZE).contains(&total_size) {
        return Err(InfoError::SizeOutOfBounds(total_size));
    }

    Ok(ParsedTorrentInfo {
        name,
        total_size,
        files,
        is_private,
    })
}

fn normalize_relative_path(raw_segments: &[&[u8]]) -> Result<String, InfoError> {
    let mut clean_parts = Vec::new();
    for raw in raw_segments {
        if raw.contains(&0) {
            return Err(InfoError::NullByte);
        }
        let decoded = String::from_utf8_lossy(raw);
        for part in decoded.split(['/', '\\']) {
            let trimmed = part.trim();
            if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
                continue;
            }
            clean_parts.push(trimmed.to_string());
        }
    }
    if clean_parts.is_empty() {
        return Err(InfoError::InvalidPath);
    }
    Ok(clean_parts.join("/"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn single_file_info(name: &[u8], length: i64, private: Option<i64>) -> Vec<u8> {
        let mut dict = BTreeMap::new();
        dict.insert(b"length".to_vec(), BValue::Int(length));
        dict.insert(b"name".to_vec(), BValue::Bytes(name.to_vec()));
        if let Some(p) = private {
            dict.insert(b"private".to_vec(), BValue::Int(p));
        }
        bencode::encode(&BValue::Dict(dict))
    }

    #[test]
    fn parses_single_and_multi_file_with_path_normalization() {
        let single = single_file_info(b"Ubuntu.24.04.iso", 2048, Some(0));
        let parsed = parse_info_bytes(&single).unwrap();
        assert_eq!(parsed.name, "Ubuntu.24.04.iso");
        assert_eq!(parsed.total_size, 2048);
        assert!(!parsed.is_private);
        assert_eq!(parsed.files.len(), 1);

        let mut f1 = BTreeMap::new();
        f1.insert(b"length".to_vec(), BValue::Int(1024));
        f1.insert(
            b"path".to_vec(),
            BValue::List(vec![
                BValue::Bytes(b"..".to_vec()),
                BValue::Bytes(b"Season 1".to_vec()),
                BValue::Bytes(b".".to_vec()),
                BValue::Bytes(b"ep01.mkv".to_vec()),
            ]),
        );
        let mut f2 = BTreeMap::new();
        f2.insert(b"length".to_vec(), BValue::Int(512));
        f2.insert(
            b"path".to_vec(),
            BValue::List(vec![BValue::Bytes(b"../subs\\ep01.srt".to_vec())]),
        );
        let mut info = BTreeMap::new();
        info.insert(
            b"files".to_vec(),
            BValue::List(vec![BValue::Dict(f1), BValue::Dict(f2)]),
        );
        info.insert(b"name".to_vec(), BValue::Bytes(b"My.Show".to_vec()));

        let parsed_multi = parse_info_bytes(&bencode::encode(&BValue::Dict(info))).unwrap();
        assert_eq!(parsed_multi.total_size, 1536);
        assert_eq!(parsed_multi.files[0].path, "Season 1/ep01.mkv");
        assert_eq!(parsed_multi.files[1].path, "subs/ep01.srt");
    }

    #[test]
    fn rejects_private_size_bounds_empty_name_and_nul_bytes() {
        assert_eq!(
            parse_info_bytes(&single_file_info(b"secret.mkv", 4096, Some(1))),
            Err(InfoError::PrivateTorrent)
        );
        assert_eq!(
            parse_info_bytes(&single_file_info(b"tiny.txt", 1023, None)),
            Err(InfoError::SizeOutOfBounds(1023))
        );
        assert_eq!(
            parse_info_bytes(&single_file_info(b"huge.bin", (1i64 << 50) + 1, None)),
            Err(InfoError::SizeOutOfBounds((1u64 << 50) + 1))
        );
        assert_eq!(
            parse_info_bytes(&single_file_info(b"bad\0name.mkv", 4096, None)),
            Err(InfoError::NullByte)
        );
        assert_eq!(
            parse_info_bytes(&single_file_info(b"   ", 4096, None)),
            Err(InfoError::MissingOrEmptyName)
        );
        assert_eq!(
            parse_info_bytes(&single_file_info(b"../../..", 4096, None)),
            Err(InfoError::MissingOrEmptyName)
        );
    }

    #[test]
    fn parses_multi_file_torrent_with_2000_files() {
        let mut file_entries = Vec::with_capacity(2_000);
        for i in 0..2_000 {
            let mut entry = BTreeMap::new();
            entry.insert(b"length".to_vec(), BValue::Int(1024));
            entry.insert(
                b"path".to_vec(),
                BValue::List(vec![
                    BValue::Bytes(b"dir".to_vec()),
                    BValue::Bytes(format!("file_{i:04}.bin").into_bytes()),
                ]),
            );
            file_entries.push(BValue::Dict(entry));
        }
        let mut info = BTreeMap::new();
        info.insert(b"files".to_vec(), BValue::List(file_entries));
        info.insert(b"name".to_vec(), BValue::Bytes(b"BigPack".to_vec()));

        let encoded = bencode::encode(&BValue::Dict(info));
        assert_eq!(
            bencode::decode_lenient(&encoded),
            Err(BencodeError::MaxItemsExceeded)
        );
        let parsed = parse_info_bytes(&encoded).expect("2000-file info dict should parse");
        assert_eq!(parsed.name, "BigPack");
        assert_eq!(parsed.files.len(), 2_000);
        assert_eq!(parsed.total_size, 2_000 * 1024);
    }
}

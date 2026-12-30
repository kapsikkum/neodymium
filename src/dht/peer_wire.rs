use std::collections::BTreeMap;

use sha1::{Digest, Sha1};
use thiserror::Error;

use crate::dht::bencode::{self, BValue, BencodeError};
use crate::dht::krpc::INFO_HASH_LEN;

pub const PSTR: &[u8] = b"BitTorrent protocol";
pub const HANDSHAKE_LEN: usize = 68;
pub const EXTENDED_BIT_BYTE: usize = 5;
pub const EXTENDED_BIT_MASK: u8 = 0x10;
pub const MSG_EXTENDED: u8 = 20;
pub const EXT_HANDSHAKE_ID: u8 = 0;
pub const OUR_UT_METADATA_ID: u8 = 1;
pub const METADATA_PIECE_SIZE: usize = 16_384;
pub const MAX_METADATA_SIZE: usize = 10 * 1024 * 1024;
pub const MAX_WIRE_MESSAGE_LEN: u32 = 128 * 1024;

/// Errors produced by BEP 3/9/10 peer-wire handshake and metadata exchange validation.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PeerWireError {
    #[error("invalid bittorrent handshake protocol header")]
    InvalidProtocol,
    #[error("peer does not support BEP 10 extended protocol")]
    ExtendedProtocolUnsupported,
    #[error("peer handshake info_hash mismatch")]
    HandshakeInfoHashMismatch,
    #[error("extended message payload is empty")]
    EmptyExtendedPayload,
    #[error("invalid wire message length: {0}")]
    InvalidFrameLength(u32),
    #[error("bencode error in peer-wire message: {0}")]
    Bencode(#[from] BencodeError),
    #[error("extended handshake missing ut_metadata extension id")]
    MissingUtMetadata,
    #[error("invalid ut_metadata extension id: {0}")]
    InvalidUtMetadataId(i64),
    #[error("metadata_size missing or out of bounds (1..={MAX_METADATA_SIZE}): {0}")]
    InvalidMetadataSize(i64),
    #[error("duplicate extended handshake")]
    DuplicateExtendedHandshake,
    #[error("ut_metadata received before extended handshake")]
    MetadataBeforeHandshake,
    #[error("ut_metadata message missing or invalid msg_type")]
    InvalidMessageType,
    #[error("ut_metadata piece index out of bounds: {0}")]
    PieceIndexOutOfBounds(i64),
    #[error("ut_metadata piece length mismatch: expected {expected}, got {actual}")]
    PieceLengthMismatch { expected: usize, actual: usize },
    #[error("ut_metadata total_size mismatch: expected {expected}, got {actual}")]
    TotalSizeMismatch { expected: usize, actual: i64 },
    #[error("peer rejected metadata piece {0}")]
    PieceRejected(u32),
    #[error("assembled info metadata SHA-1 does not match target info_hash")]
    InfoHashMismatch,
}

/// Parsed BEP 3 handshake header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerHandshake {
    pub reserved: [u8; 8],
    pub info_hash: [u8; INFO_HASH_LEN],
    pub peer_id: [u8; 20],
}

/// Encode a 68-byte BEP 3 handshake advertising BEP 10 extension support (`reserved[5] |= 0x10`).
pub fn encode_handshake(info_hash: [u8; INFO_HASH_LEN], peer_id: [u8; 20]) -> [u8; HANDSHAKE_LEN] {
    let mut buf = [0u8; HANDSHAKE_LEN];
    buf[0] = PSTR.len() as u8;
    buf[1..20].copy_from_slice(PSTR);
    buf[20 + EXTENDED_BIT_BYTE] |= EXTENDED_BIT_MASK;
    buf[28..48].copy_from_slice(&info_hash);
    buf[48..68].copy_from_slice(&peer_id);
    buf
}

/// Validate and parse a peer's 68-byte BEP 3 handshake against `expected_info_hash`.
pub fn parse_handshake(
    buf: &[u8; HANDSHAKE_LEN],
    expected_info_hash: [u8; INFO_HASH_LEN],
) -> Result<PeerHandshake, PeerWireError> {
    if buf[0] != PSTR.len() as u8 || &buf[1..20] != PSTR {
        return Err(PeerWireError::InvalidProtocol);
    }
    let mut reserved = [0u8; 8];
    reserved.copy_from_slice(&buf[20..28]);
    if reserved[EXTENDED_BIT_BYTE] & EXTENDED_BIT_MASK == 0 {
        return Err(PeerWireError::ExtendedProtocolUnsupported);
    }
    let mut info_hash = [0u8; INFO_HASH_LEN];
    info_hash.copy_from_slice(&buf[28..48]);
    if info_hash != expected_info_hash {
        return Err(PeerWireError::HandshakeInfoHashMismatch);
    }
    let mut peer_id = [0u8; 20];
    peer_id.copy_from_slice(&buf[48..68]);
    Ok(PeerHandshake {
        reserved,
        info_hash,
        peer_id,
    })
}

/// Frame a standard peer-wire message `[len_be4][msg_id][payload]`.
pub fn encode_message(msg_id: u8, payload: &[u8]) -> Vec<u8> {
    let len = (1 + payload.len()) as u32;
    let mut out = Vec::with_capacity(4 + 1 + payload.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.push(msg_id);
    out.extend_from_slice(payload);
    out
}

/// Frame a BEP 10 extended message `[len_be4][20][ext_id][body]`.
pub fn encode_extended_message(ext_id: u8, body: &[u8]) -> Vec<u8> {
    let len = (2 + body.len()) as u32;
    let mut out = Vec::with_capacity(4 + 2 + body.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.push(MSG_EXTENDED);
    out.push(ext_id);
    out.extend_from_slice(body);
    out
}

/// Encode our BEP 10 extended handshake advertising `ut_metadata`.
pub fn encode_extended_handshake() -> Vec<u8> {
    let mut m = BTreeMap::new();
    m.insert(
        b"ut_metadata".to_vec(),
        BValue::Int(i64::from(OUR_UT_METADATA_ID)),
    );
    let mut root = BTreeMap::new();
    root.insert(b"m".to_vec(), BValue::Dict(m));
    let body = bencode::encode(&BValue::Dict(root));
    encode_extended_message(EXT_HANDSHAKE_ID, &body)
}

/// Encode a BEP 9 `ut_metadata` piece request (`msg_type = 0`).
pub fn encode_metadata_request(peer_ut_metadata_id: u8, piece: u32) -> Vec<u8> {
    let mut root = BTreeMap::new();
    root.insert(b"msg_type".to_vec(), BValue::Int(0));
    root.insert(b"piece".to_vec(), BValue::Int(i64::from(piece)));
    let body = bencode::encode(&BValue::Dict(root));
    encode_extended_message(peer_ut_metadata_id, &body)
}

/// Encode a BEP 9 `ut_metadata` data message (`msg_type = 1`) with trailing raw piece bytes.
#[cfg(test)]
pub fn encode_metadata_data(ext_id: u8, piece: u32, total_size: usize, data: &[u8]) -> Vec<u8> {
    let mut root = BTreeMap::new();
    root.insert(b"msg_type".to_vec(), BValue::Int(1));
    root.insert(b"piece".to_vec(), BValue::Int(i64::from(piece)));
    root.insert(b"total_size".to_vec(), BValue::Int(total_size as i64));
    let mut body = bencode::encode(&BValue::Dict(root));
    body.extend_from_slice(data);
    encode_extended_message(ext_id, &body)
}

/// Split a BEP 10 extended message payload into `(ext_id, body)`.
pub fn parse_extended_payload(payload: &[u8]) -> Result<(u8, &[u8]), PeerWireError> {
    let (&ext_id, body) = payload
        .split_first()
        .ok_or(PeerWireError::EmptyExtendedPayload)?;
    Ok((ext_id, body))
}

/// Pure BEP 9 `ut_metadata` reassembly and SHA-1 verification state machine.
#[derive(Debug, Clone)]
pub struct MetadataFetcherState {
    info_hash: [u8; INFO_HASH_LEN],
    peer_ut_metadata_id: Option<u8>,
    metadata_size: Option<usize>,
    pieces: Vec<Option<Vec<u8>>>,
    received_count: usize,
}

impl MetadataFetcherState {
    pub fn new(info_hash: [u8; INFO_HASH_LEN]) -> Self {
        Self {
            info_hash,
            peer_ut_metadata_id: None,
            metadata_size: None,
            pieces: Vec::new(),
            received_count: 0,
        }
    }

    pub fn peer_ut_metadata_id(&self) -> Option<u8> {
        self.peer_ut_metadata_id
    }

    pub fn metadata_size(&self) -> Option<usize> {
        self.metadata_size
    }

    /// Process the peer's BEP 10 extended handshake body and return piece indices to request.
    pub fn on_extended_handshake(&mut self, body: &[u8]) -> Result<Vec<u32>, PeerWireError> {
        if self.peer_ut_metadata_id.is_some() {
            return Err(PeerWireError::DuplicateExtendedHandshake);
        }
        let val = bencode::decode_lenient(body)?;
        let m = val
            .dict_get_dict(b"m")
            .ok_or(PeerWireError::MissingUtMetadata)?;
        let ut_id_raw = m
            .get(b"ut_metadata".as_slice())
            .and_then(BValue::as_int)
            .ok_or(PeerWireError::MissingUtMetadata)?;
        if !(1..=255).contains(&ut_id_raw) {
            return Err(PeerWireError::InvalidUtMetadataId(ut_id_raw));
        }
        let size_raw = val
            .dict_get_int(b"metadata_size")
            .ok_or(PeerWireError::InvalidMetadataSize(0))?;
        if size_raw <= 0 || size_raw > MAX_METADATA_SIZE as i64 {
            return Err(PeerWireError::InvalidMetadataSize(size_raw));
        }

        let metadata_size = size_raw as usize;
        let num_pieces = metadata_size.div_ceil(METADATA_PIECE_SIZE);
        self.peer_ut_metadata_id = Some(ut_id_raw as u8);
        self.metadata_size = Some(metadata_size);
        self.pieces = vec![None; num_pieces];
        self.received_count = 0;

        Ok((0..num_pieces as u32).collect())
    }

    /// Process a BEP 9 `ut_metadata` message body.
    ///
    /// Returns `Ok(Some(raw_info_bytes))` only after all pieces arrive and SHA-1 matches `info_hash`.
    pub fn on_ut_metadata(&mut self, body: &[u8]) -> Result<Option<Vec<u8>>, PeerWireError> {
        let metadata_size = self
            .metadata_size
            .ok_or(PeerWireError::MetadataBeforeHandshake)?;
        let (header, piece_bytes) = bencode::decode_prefix_lenient(body)?;
        let msg_type = header
            .dict_get_int(b"msg_type")
            .ok_or(PeerWireError::InvalidMessageType)?;

        match msg_type {
            0 => Ok(None), // peer request to us: ignored
            2 => {
                let piece = header
                    .dict_get_int(b"piece")
                    .filter(|&p| p >= 0 && p <= i64::from(u32::MAX))
                    .map(|p| p as u32)
                    .unwrap_or(0);
                Err(PeerWireError::PieceRejected(piece))
            }
            1 => {
                let piece_raw = header
                    .dict_get_int(b"piece")
                    .ok_or(PeerWireError::PieceIndexOutOfBounds(-1))?;
                let num_pieces = self.pieces.len();
                if piece_raw < 0 || (piece_raw as usize) >= num_pieces {
                    return Err(PeerWireError::PieceIndexOutOfBounds(piece_raw));
                }
                if let Some(total_size) = header.dict_get_int(b"total_size") {
                    if total_size != metadata_size as i64 {
                        return Err(PeerWireError::TotalSizeMismatch {
                            expected: metadata_size,
                            actual: total_size,
                        });
                    }
                }

                let idx = piece_raw as usize;
                let expected_len = expected_piece_len(metadata_size, num_pieces, idx);
                if piece_bytes.len() != expected_len {
                    return Err(PeerWireError::PieceLengthMismatch {
                        expected: expected_len,
                        actual: piece_bytes.len(),
                    });
                }

                if self.pieces[idx].is_none() {
                    self.pieces[idx] = Some(piece_bytes.to_vec());
                    self.received_count += 1;
                }

                if self.received_count == num_pieces {
                    let mut assembled = Vec::with_capacity(metadata_size);
                    for bytes in self.pieces.iter().flatten() {
                        assembled.extend_from_slice(bytes);
                    }
                    let digest: [u8; INFO_HASH_LEN] = Sha1::digest(&assembled).into();
                    if digest != self.info_hash {
                        return Err(PeerWireError::InfoHashMismatch);
                    }
                    return Ok(Some(assembled));
                }
                Ok(None)
            }
            _ => Err(PeerWireError::InvalidMessageType),
        }
    }
}

fn expected_piece_len(metadata_size: usize, num_pieces: usize, piece_idx: usize) -> usize {
    if piece_idx + 1 < num_pieces {
        METADATA_PIECE_SIZE
    } else {
        metadata_size - piece_idx * METADATA_PIECE_SIZE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext_handshake_body(ut_id: i64, metadata_size: i64) -> Vec<u8> {
        let mut m = BTreeMap::new();
        m.insert(b"ut_metadata".to_vec(), BValue::Int(ut_id));
        let mut root = BTreeMap::new();
        root.insert(b"m".to_vec(), BValue::Dict(m));
        root.insert(b"metadata_size".to_vec(), BValue::Int(metadata_size));
        bencode::encode(&BValue::Dict(root))
    }

    #[test]
    fn handshake_roundtrip_and_validation() {
        let hash = [0x42u8; 20];
        let peer_id = [0x01u8; 20];
        let raw = encode_handshake(hash, peer_id);
        let parsed = parse_handshake(&raw, hash).unwrap();
        assert_eq!(parsed.info_hash, hash);
        assert_eq!(parsed.peer_id, peer_id);
        assert_ne!(parsed.reserved[EXTENDED_BIT_BYTE] & EXTENDED_BIT_MASK, 0);

        assert_eq!(
            parse_handshake(&raw, [0x99u8; 20]),
            Err(PeerWireError::HandshakeInfoHashMismatch)
        );
        let mut no_ext = raw;
        no_ext[20 + EXTENDED_BIT_BYTE] = 0;
        assert_eq!(
            parse_handshake(&no_ext, hash),
            Err(PeerWireError::ExtendedProtocolUnsupported)
        );
    }

    #[test]
    fn multi_piece_reassembly_verifies_sha1_and_passes() {
        let data = vec![b'A'; METADATA_PIECE_SIZE + 500];
        let hash: [u8; 20] = Sha1::digest(&data).into();

        let mut state = MetadataFetcherState::new(hash);
        let pieces = state
            .on_extended_handshake(&ext_handshake_body(3, data.len() as i64))
            .unwrap();
        assert_eq!(pieces, vec![0, 1]);
        assert_eq!(state.peer_ut_metadata_id(), Some(3));

        let msg0 = encode_metadata_data(
            OUR_UT_METADATA_ID,
            0,
            data.len(),
            &data[..METADATA_PIECE_SIZE],
        );
        let (_, body0) = parse_extended_payload(&msg0[5..]).unwrap();
        assert_eq!(state.on_ut_metadata(body0).unwrap(), None);

        let msg1 = encode_metadata_data(
            OUR_UT_METADATA_ID,
            1,
            data.len(),
            &data[METADATA_PIECE_SIZE..],
        );
        let (_, body1) = parse_extended_payload(&msg1[5..]).unwrap();
        let assembled = state
            .on_ut_metadata(body1)
            .unwrap()
            .expect("complete metadata");
        assert_eq!(assembled, data);
    }

    #[test]
    fn rejects_tampered_piece_oversized_metadata_and_oob_piece() {
        let data = vec![b'B'; METADATA_PIECE_SIZE + 123];
        let hash: [u8; 20] = Sha1::digest(&data).into();

        // Oversized metadata_size rejected
        let mut big = MetadataFetcherState::new(hash);
        assert!(matches!(
            big.on_extended_handshake(&ext_handshake_body(2, (MAX_METADATA_SIZE + 1) as i64)),
            Err(PeerWireError::InvalidMetadataSize(_))
        ));

        // Out-of-bounds piece index rejected
        let mut oob = MetadataFetcherState::new(hash);
        oob.on_extended_handshake(&ext_handshake_body(2, data.len() as i64))
            .unwrap();
        let bad_idx = encode_metadata_data(OUR_UT_METADATA_ID, 2, data.len(), b"x");
        let (_, bad_body) = parse_extended_payload(&bad_idx[5..]).unwrap();
        assert_eq!(
            oob.on_ut_metadata(bad_body),
            Err(PeerWireError::PieceIndexOutOfBounds(2))
        );

        // Tampered piece fails SHA-1 verification
        let mut tampered = MetadataFetcherState::new(hash);
        tampered
            .on_extended_handshake(&ext_handshake_body(2, data.len() as i64))
            .unwrap();
        let p0 = encode_metadata_data(
            OUR_UT_METADATA_ID,
            0,
            data.len(),
            &data[..METADATA_PIECE_SIZE],
        );
        let (_, b0) = parse_extended_payload(&p0[5..]).unwrap();
        assert_eq!(tampered.on_ut_metadata(b0).unwrap(), None);

        let mut evil_tail = data[METADATA_PIECE_SIZE..].to_vec();
        evil_tail[0] ^= 0xFF;
        let p1 = encode_metadata_data(OUR_UT_METADATA_ID, 1, data.len(), &evil_tail);
        let (_, b1) = parse_extended_payload(&p1[5..]).unwrap();
        assert_eq!(
            tampered.on_ut_metadata(b1),
            Err(PeerWireError::InfoHashMismatch)
        );

        // Wrong piece length rejected
        let mut bad_len = MetadataFetcherState::new(hash);
        bad_len
            .on_extended_handshake(&ext_handshake_body(2, data.len() as i64))
            .unwrap();
        let short = encode_metadata_data(OUR_UT_METADATA_ID, 0, data.len(), b"short");
        let (_, short_body) = parse_extended_payload(&short[5..]).unwrap();
        assert!(matches!(
            bad_len.on_ut_metadata(short_body),
            Err(PeerWireError::PieceLengthMismatch { .. })
        ));
    }
}

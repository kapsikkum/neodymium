use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::dht::bencode::{self, BValue, BencodeError};
use crate::dht::bloom::BloomFilter;
use crate::net_safety::is_globally_routable_ip;

pub const NODE_ID_LEN: usize = 20;
pub const INFO_HASH_LEN: usize = 20;
pub const COMPACT_NODE_V4_LEN: usize = 26;
pub const COMPACT_PEER_V4_LEN: usize = 6;
pub const COMPACT_PEER_V6_LEN: usize = 18;
pub const BEP51_MIN_INTERVAL_SECS: u64 = 300;

/// Compact IPv4 DHT node descriptor decoded from KRPC `r.nodes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactNode {
    pub id: [u8; NODE_ID_LEN],
    pub addr: SocketAddr,
}

/// Decoded payload of a KRPC response dictionary (`y == "r"`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KrpcResponse {
    pub id: Option<[u8; NODE_ID_LEN]>,
    pub nodes: Vec<CompactNode>,
    pub samples: Vec<[u8; INFO_HASH_LEN]>,
    pub interval: Option<u64>,
    pub num: Option<u64>,
    pub values: Vec<SocketAddr>,
    pub bfsd: Option<BloomFilter>,
    pub bfpe: Option<BloomFilter>,
}

/// Decoded KRPC message. Incoming queries (`y == "q"`) are never answered (BEP 43).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KrpcMessage {
    Response {
        tx_id: Vec<u8>,
        body: Box<KrpcResponse>,
    },
    Error {
        tx_id: Vec<u8>,
        code: i64,
        message: String,
    },
    IncomingQuery,
}

fn build_query(tx_id: &[u8], method: &str, args: BTreeMap<Vec<u8>, BValue>) -> Vec<u8> {
    let mut msg = BTreeMap::new();
    msg.insert(b"t".to_vec(), BValue::Bytes(tx_id.to_vec()));
    msg.insert(b"y".to_vec(), BValue::Bytes(b"q".to_vec()));
    msg.insert(b"q".to_vec(), BValue::Bytes(method.as_bytes().to_vec()));
    // BEP 43: read-only flag MUST sit in the top-level KRPC dictionary on every outgoing query.
    msg.insert(b"ro".to_vec(), BValue::Int(1));
    msg.insert(b"a".to_vec(), BValue::Dict(args));
    bencode::encode(&BValue::Dict(msg))
}

/// Encode a BEP 5 `ping` query with BEP 43 `"ro": 1`.
pub fn encode_ping(tx_id: &[u8], node_id: [u8; NODE_ID_LEN]) -> Vec<u8> {
    let mut args = BTreeMap::new();
    args.insert(b"id".to_vec(), BValue::Bytes(node_id.to_vec()));
    build_query(tx_id, "ping", args)
}

/// Encode a BEP 5 `find_node` query with BEP 43 `"ro": 1`.
pub fn encode_find_node(
    tx_id: &[u8],
    node_id: [u8; NODE_ID_LEN],
    target: [u8; NODE_ID_LEN],
) -> Vec<u8> {
    let mut args = BTreeMap::new();
    args.insert(b"id".to_vec(), BValue::Bytes(node_id.to_vec()));
    args.insert(b"target".to_vec(), BValue::Bytes(target.to_vec()));
    build_query(tx_id, "find_node", args)
}

/// Encode a BEP 51 `sample_infohashes` query with BEP 43 `"ro": 1`.
pub fn encode_sample_infohashes(
    tx_id: &[u8],
    node_id: [u8; NODE_ID_LEN],
    target: [u8; NODE_ID_LEN],
) -> Vec<u8> {
    let mut args = BTreeMap::new();
    args.insert(b"id".to_vec(), BValue::Bytes(node_id.to_vec()));
    args.insert(b"target".to_vec(), BValue::Bytes(target.to_vec()));
    build_query(tx_id, "sample_infohashes", args)
}

/// Encode a BEP 5 `get_peers` query with BEP 43 `"ro": 1` and optional BEP 33 `"scrape": 1`.
pub fn encode_get_peers(
    tx_id: &[u8],
    node_id: [u8; NODE_ID_LEN],
    info_hash: [u8; INFO_HASH_LEN],
    scrape: bool,
) -> Vec<u8> {
    let mut args = BTreeMap::new();
    args.insert(b"id".to_vec(), BValue::Bytes(node_id.to_vec()));
    args.insert(b"info_hash".to_vec(), BValue::Bytes(info_hash.to_vec()));
    if scrape {
        args.insert(b"scrape".to_vec(), BValue::Int(1));
    }
    build_query(tx_id, "get_peers", args)
}

/// Decode a KRPC UDP packet, filtering every node/peer IP through `is_globally_routable_ip`.
pub fn decode_message(packet: &[u8]) -> Result<KrpcMessage, BencodeError> {
    let val = bencode::decode_lenient(packet)?;
    let dict = val
        .as_dict()
        .ok_or(BencodeError::InvalidSyntax("krpc root must be dict"))?;
    let y = dict
        .get(b"y".as_slice())
        .and_then(BValue::as_bytes)
        .ok_or(BencodeError::InvalidSyntax("missing krpc message type y"))?;

    if y == b"q" {
        return Ok(KrpcMessage::IncomingQuery);
    }

    let tx_id = dict
        .get(b"t".as_slice())
        .and_then(BValue::as_bytes)
        .ok_or(BencodeError::InvalidSyntax("missing krpc tx id t"))?
        .to_vec();

    match y {
        b"r" => {
            let r = dict
                .get(b"r".as_slice())
                .and_then(BValue::as_dict)
                .ok_or(BencodeError::InvalidSyntax("missing krpc response dict r"))?;
            Ok(KrpcMessage::Response {
                tx_id,
                body: Box::new(decode_response_dict(r)),
            })
        }
        b"e" => {
            let (code, message) = match dict.get(b"e".as_slice()).and_then(BValue::as_list) {
                Some([code_v, msg_v, ..]) => (
                    code_v.as_int().unwrap_or(0),
                    msg_v.as_str().unwrap_or("krpc error").to_string(),
                ),
                _ => (0, "malformed krpc error".to_string()),
            };
            Ok(KrpcMessage::Error {
                tx_id,
                code,
                message,
            })
        }
        _ => Err(BencodeError::InvalidSyntax("unknown krpc message type y")),
    }
}

fn decode_response_dict(r: &BTreeMap<Vec<u8>, BValue>) -> KrpcResponse {
    let id = r
        .get(b"id".as_slice())
        .and_then(BValue::as_bytes)
        .and_then(|b| <[u8; NODE_ID_LEN]>::try_from(b).ok());

    let nodes = r
        .get(b"nodes".as_slice())
        .and_then(BValue::as_bytes)
        .map(decode_compact_nodes_v4)
        .unwrap_or_default();

    let samples = r
        .get(b"samples".as_slice())
        .and_then(BValue::as_bytes)
        .map(decode_compact_samples)
        .unwrap_or_default();

    let interval = r
        .get(b"interval".as_slice())
        .and_then(BValue::as_int)
        .filter(|&v| v > 0)
        .map(|v| v as u64);

    let num = r
        .get(b"num".as_slice())
        .and_then(BValue::as_int)
        .filter(|&v| v >= 0)
        .map(|v| v as u64);

    let values = r
        .get(b"values".as_slice())
        .and_then(BValue::as_list)
        .map(decode_compact_peers)
        .unwrap_or_default();

    let bfsd = r
        .get(b"BFsd".as_slice())
        .and_then(BValue::as_bytes)
        .and_then(BloomFilter::from_bytes);

    let bfpe = r
        .get(b"BFpe".as_slice())
        .and_then(BValue::as_bytes)
        .and_then(BloomFilter::from_bytes);

    KrpcResponse {
        id,
        nodes,
        samples,
        interval,
        num,
        values,
        bfsd,
        bfpe,
    }
}

/// Decode compact 26-byte IPv4 node entries, dropping non-public IPs and port 0.
pub fn decode_compact_nodes_v4(raw: &[u8]) -> Vec<CompactNode> {
    let mut out = Vec::with_capacity(raw.len() / COMPACT_NODE_V4_LEN);
    for chunk in raw.as_chunks::<COMPACT_NODE_V4_LEN>().0 {
        let Ok(id) = <[u8; NODE_ID_LEN]>::try_from(&chunk[..NODE_ID_LEN]) else {
            continue;
        };
        let ip = IpAddr::V4(Ipv4Addr::new(chunk[20], chunk[21], chunk[22], chunk[23]));
        let port = u16::from_be_bytes([chunk[24], chunk[25]]);
        if port == 0 || !is_globally_routable_ip(ip) {
            continue;
        }
        out.push(CompactNode {
            id,
            addr: SocketAddr::new(ip, port),
        });
    }
    out
}

/// Decode compact 20-byte BEP 51 infohash samples.
pub fn decode_compact_samples(raw: &[u8]) -> Vec<[u8; INFO_HASH_LEN]> {
    raw.as_chunks::<INFO_HASH_LEN>().0.to_vec()
}

/// Decode compact peer entries (6-byte IPv4 or 18-byte IPv6), dropping non-public IPs and port 0.
pub fn decode_compact_peers(items: &[BValue]) -> Vec<SocketAddr> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(bytes) = item.as_bytes() else {
            continue;
        };
        let addr = match bytes.len() {
            COMPACT_PEER_V4_LEN => {
                let ip = IpAddr::V4(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]));
                let port = u16::from_be_bytes([bytes[4], bytes[5]]);
                (ip, port)
            }
            COMPACT_PEER_V6_LEN => {
                let Ok(octets) = <[u8; 16]>::try_from(&bytes[..16]) else {
                    continue;
                };
                let ip = IpAddr::V6(Ipv6Addr::from(octets));
                let port = u16::from_be_bytes([bytes[16], bytes[17]]);
                (ip, port)
            }
            _ => continue,
        };
        if addr.1 == 0 || !is_globally_routable_ip(addr.0) {
            continue;
        }
        out.push(SocketAddr::new(addr.0, addr.1));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_ro_one(pkt: &[u8], expected_q: &[u8]) {
        let val = bencode::decode(pkt).expect("valid bencode");
        assert_eq!(val.dict_get_bytes(b"y"), Some(b"q".as_slice()));
        assert_eq!(val.dict_get_bytes(b"q"), Some(expected_q));
        assert_eq!(val.dict_get_int(b"ro"), Some(1));
        let args = val.dict_get_dict(b"a").expect("args dict");
        assert!(args.get(b"ro".as_slice()).is_none());
    }

    #[test]
    fn every_outgoing_query_sets_bep43_ro_flag() {
        let node_id = [0x11u8; 20];
        let target = [0x22u8; 20];
        let tx = b"ab";

        assert_ro_one(&encode_ping(tx, node_id), b"ping");
        assert_ro_one(&encode_find_node(tx, node_id, target), b"find_node");
        assert_ro_one(
            &encode_sample_infohashes(tx, node_id, target),
            b"sample_infohashes",
        );

        let gp = encode_get_peers(tx, node_id, target, true);
        assert_ro_one(&gp, b"get_peers");
        let parsed = bencode::decode(&gp).unwrap();
        assert_eq!(
            parsed
                .dict_get_dict(b"a")
                .unwrap()
                .get(b"scrape".as_slice()),
            Some(&BValue::Int(1))
        );

        let gp_noscrape = encode_get_peers(tx, node_id, target, false);
        assert_ro_one(&gp_noscrape, b"get_peers");
        let parsed_no = bencode::decode(&gp_noscrape).unwrap();
        assert!(parsed_no
            .dict_get_dict(b"a")
            .unwrap()
            .get(b"scrape".as_slice())
            .is_none());
    }

    #[test]
    fn decodes_nodes_samples_values_and_filters_bogon_ips() {
        let mut nodes_raw = Vec::new();
        // Public node 1.1.1.1:6881
        nodes_raw.extend_from_slice(&[1u8; 20]);
        nodes_raw.extend_from_slice(&[1, 1, 1, 1]);
        nodes_raw.extend_from_slice(&6881u16.to_be_bytes());
        // Bogon nodes that MUST be dropped
        for ip in [[127, 0, 0, 1], [192, 168, 1, 1], [10, 0, 0, 1]] {
            nodes_raw.extend_from_slice(&[2u8; 20]);
            nodes_raw.extend_from_slice(&ip);
            nodes_raw.extend_from_slice(&6881u16.to_be_bytes());
        }
        // Public IP with port 0 dropped
        nodes_raw.extend_from_slice(&[3u8; 20]);
        nodes_raw.extend_from_slice(&[8, 8, 8, 8]);
        nodes_raw.extend_from_slice(&0u16.to_be_bytes());

        let mut samples_raw = Vec::new();
        samples_raw.extend_from_slice(&[0xAAu8; 20]);
        samples_raw.extend_from_slice(&[0xBBu8; 20]);

        let values = BValue::List(vec![
            BValue::Bytes(vec![8, 8, 8, 8, 0x1A, 0xE1]), // 8.8.8.8:6881
            BValue::Bytes(vec![127, 0, 0, 1, 0x1A, 0xE1]),
            BValue::Bytes(vec![192, 168, 1, 1, 0x1A, 0xE1]),
            BValue::Bytes(vec![10, 0, 0, 1, 0x1A, 0xE1]),
            BValue::Bytes(vec![9, 9, 9, 9, 0x1A, 0xE2]), // 9.9.9.9:6882
        ]);

        let mut bf = BloomFilter::empty();
        bf.insert_ip(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)));

        let mut r = BTreeMap::new();
        r.insert(b"BFpe".to_vec(), BValue::Bytes(bf.as_bytes().to_vec()));
        r.insert(b"BFsd".to_vec(), BValue::Bytes(bf.as_bytes().to_vec()));
        r.insert(b"id".to_vec(), BValue::Bytes([0x55u8; 20].to_vec()));
        r.insert(b"interval".to_vec(), BValue::Int(600));
        r.insert(b"nodes".to_vec(), BValue::Bytes(nodes_raw));
        r.insert(b"num".to_vec(), BValue::Int(12));
        r.insert(b"samples".to_vec(), BValue::Bytes(samples_raw));
        r.insert(b"values".to_vec(), values);

        let mut msg = BTreeMap::new();
        msg.insert(b"r".to_vec(), BValue::Dict(r));
        msg.insert(b"t".to_vec(), BValue::Bytes(b"tx".to_vec()));
        msg.insert(b"y".to_vec(), BValue::Bytes(b"r".to_vec()));

        let decoded = decode_message(&bencode::encode(&BValue::Dict(msg))).unwrap();
        let KrpcMessage::Response { tx_id, body } = decoded else {
            panic!("expected response");
        };
        assert_eq!(tx_id, b"tx");
        assert_eq!(body.id, Some([0x55u8; 20]));
        assert_eq!(body.interval, Some(600));
        assert_eq!(body.num, Some(12));
        assert_eq!(body.nodes.len(), 1);
        assert_eq!(body.nodes[0].addr, "1.1.1.1:6881".parse().unwrap());
        assert_eq!(body.samples, vec![[0xAAu8; 20], [0xBBu8; 20]]);
        assert_eq!(
            body.values,
            vec![
                "8.8.8.8:6881".parse().unwrap(),
                "9.9.9.9:6882".parse().unwrap(),
            ]
        );
        assert!(body.bfsd.is_some());
        assert!(body.bfpe.is_some());
    }

    #[test]
    fn incoming_query_is_classified_as_ignored() {
        let pkt = encode_ping(b"q1", [0x99u8; 20]);
        assert_eq!(decode_message(&pkt).unwrap(), KrpcMessage::IncomingQuery);
    }

    #[test]
    fn decodes_lenient_real_world_krpc_with_unsorted_keys_and_trailing_bytes() {
        let raw = b"d1:y1:r1:t2:ok1:rd2:id20:012345678901234567898:intervali600eee\x00";
        let KrpcMessage::Response { tx_id, body } = decode_message(raw).unwrap() else {
            panic!("expected response");
        };
        assert_eq!(tx_id, b"ok");
        assert_eq!(body.interval, Some(600));
    }
}

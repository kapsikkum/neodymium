use std::cmp::Ordering;
use std::collections::BTreeMap;

use thiserror::Error;

/// Maximum nesting depth permitted for bencoded lists and dictionaries.
pub const MAX_DEPTH: usize = 32;
/// Maximum number of bencoded values permitted in a single payload.
pub const MAX_ITEMS: usize = 10_000;
/// Maximum byte length permitted for a single payload or byte string.
pub const MAX_BYTES: usize = 10 * 1024 * 1024;

/// Canonical bencode value representation with lexicographically sorted dict keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BValue {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<BValue>),
    Dict(BTreeMap<Vec<u8>, BValue>),
}

impl BValue {
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(b) => Some(b.as_slice()),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        self.as_bytes().and_then(|b| std::str::from_utf8(b).ok())
    }

    pub fn as_list(&self) -> Option<&[BValue]> {
        match self {
            Self::List(l) => Some(l.as_slice()),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&BTreeMap<Vec<u8>, BValue>> {
        match self {
            Self::Dict(d) => Some(d),
            _ => None,
        }
    }

    pub fn dict_get(&self, key: &[u8]) -> Option<&BValue> {
        self.as_dict().and_then(|d| d.get(key))
    }

    pub fn dict_get_int(&self, key: &[u8]) -> Option<i64> {
        self.dict_get(key).and_then(Self::as_int)
    }

    pub fn dict_get_bytes(&self, key: &[u8]) -> Option<&[u8]> {
        self.dict_get(key).and_then(Self::as_bytes)
    }

    pub fn dict_get_str(&self, key: &[u8]) -> Option<&str> {
        self.dict_get(key).and_then(Self::as_str)
    }

    pub fn dict_get_list(&self, key: &[u8]) -> Option<&[BValue]> {
        self.dict_get(key).and_then(Self::as_list)
    }

    pub fn dict_get_dict(&self, key: &[u8]) -> Option<&BTreeMap<Vec<u8>, BValue>> {
        self.dict_get(key).and_then(Self::as_dict)
    }
}

/// Errors produced by strict bounded bencode decoding.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum BencodeError {
    #[error("unexpected end of bencode input")]
    UnexpectedEof,
    #[error("invalid bencode syntax: {0}")]
    InvalidSyntax(&'static str),
    #[error("bencode nesting depth exceeded limit of {MAX_DEPTH}")]
    MaxDepthExceeded,
    #[error("bencode item count exceeded limit")]
    MaxItemsExceeded,
    #[error("bencode byte length exceeded limit of {MAX_BYTES}")]
    MaxBytesExceeded,
    #[error("invalid bencode integer")]
    InvalidInteger,
    #[error("bencode string length overflows slice bounds")]
    LengthOverflow,
    #[error("unexpected trailing bytes ({0}) after bencode value")]
    TrailingBytes(usize),
    #[error("bencode dictionary keys are not sorted")]
    UnsortedDictKeys,
    #[error("duplicate bencode dictionary key")]
    DuplicateDictKey,
}

struct Decoder<'a> {
    input: &'a [u8],
    pos: usize,
    items: usize,
    max_items: usize,
    lenient: bool,
}

impl<'a> Decoder<'a> {
    fn new(input: &'a [u8], lenient: bool, max_items: usize) -> Self {
        Self {
            input,
            pos: 0,
            items: 0,
            max_items,
            lenient,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.input.get(self.pos).copied()
    }

    fn bump_item(&mut self) -> Result<(), BencodeError> {
        self.items = self.items.saturating_add(1);
        if self.items > self.max_items {
            return Err(BencodeError::MaxItemsExceeded);
        }
        Ok(())
    }

    fn decode_value(&mut self, depth: usize) -> Result<BValue, BencodeError> {
        self.bump_item()?;
        let tag = self.peek().ok_or(BencodeError::UnexpectedEof)?;
        match tag {
            b'i' => self.decode_int().map(BValue::Int),
            b'l' => self.decode_list(depth),
            b'd' => self.decode_dict(depth),
            b'0'..=b'9' => self.decode_bytes().map(BValue::Bytes),
            _ => Err(BencodeError::InvalidSyntax("unknown value prefix")),
        }
    }

    fn decode_int(&mut self) -> Result<i64, BencodeError> {
        self.pos += 1; // skip 'i'
        let start = self.pos;
        let rel_end = self.input[start..]
            .iter()
            .position(|&b| b == b'e')
            .ok_or(BencodeError::UnexpectedEof)?;
        let raw = &self.input[start..start + rel_end];
        self.pos = start + rel_end + 1;

        if raw.is_empty() {
            return Err(BencodeError::InvalidInteger);
        }
        if raw == b"-0" {
            return Err(BencodeError::InvalidInteger);
        }
        if raw.len() > 1 && raw[0] == b'0' {
            return Err(BencodeError::InvalidInteger);
        }
        if raw.len() > 2 && raw[0] == b'-' && raw[1] == b'0' {
            return Err(BencodeError::InvalidInteger);
        }
        let digits = raw.strip_prefix(b"-").unwrap_or(raw);
        if digits.is_empty() || !digits.iter().all(|b| b.is_ascii_digit()) {
            return Err(BencodeError::InvalidInteger);
        }

        let s = std::str::from_utf8(raw).map_err(|_| BencodeError::InvalidInteger)?;
        s.parse::<i64>().map_err(|_| BencodeError::InvalidInteger)
    }

    fn decode_bytes(&mut self) -> Result<Vec<u8>, BencodeError> {
        let start = self.pos;
        let rel_colon = self.input[start..]
            .iter()
            .position(|&b| b == b':')
            .ok_or(BencodeError::UnexpectedEof)?;
        let len_raw = &self.input[start..start + rel_colon];
        if len_raw.is_empty() || !len_raw.iter().all(|b| b.is_ascii_digit()) {
            return Err(BencodeError::InvalidSyntax("invalid byte string length"));
        }
        if len_raw.len() > 1 && len_raw[0] == b'0' {
            return Err(BencodeError::InvalidSyntax(
                "leading zero in byte string length",
            ));
        }

        let len_str = std::str::from_utf8(len_raw)
            .map_err(|_| BencodeError::InvalidSyntax("non-utf8 byte string length"))?;
        let len = len_str
            .parse::<usize>()
            .map_err(|_| BencodeError::MaxBytesExceeded)?;
        if len > MAX_BYTES {
            return Err(BencodeError::MaxBytesExceeded);
        }

        let data_start = start
            .checked_add(rel_colon + 1)
            .ok_or(BencodeError::LengthOverflow)?;
        let remaining = self
            .input
            .len()
            .checked_sub(data_start)
            .ok_or(BencodeError::UnexpectedEof)?;
        if remaining < len {
            return Err(BencodeError::LengthOverflow);
        }

        let data_end = data_start + len;
        let bytes = self.input[data_start..data_end].to_vec();
        self.pos = data_end;
        Ok(bytes)
    }

    fn decode_list(&mut self, depth: usize) -> Result<BValue, BencodeError> {
        let next_depth = depth.saturating_add(1);
        if next_depth > MAX_DEPTH {
            return Err(BencodeError::MaxDepthExceeded);
        }
        self.pos += 1; // skip 'l'
        let mut items = Vec::new();
        loop {
            match self.peek() {
                None => return Err(BencodeError::UnexpectedEof),
                Some(b'e') => {
                    self.pos += 1;
                    return Ok(BValue::List(items));
                }
                Some(_) => {
                    items.push(self.decode_value(next_depth)?);
                }
            }
        }
    }

    fn decode_dict(&mut self, depth: usize) -> Result<BValue, BencodeError> {
        let next_depth = depth.saturating_add(1);
        if next_depth > MAX_DEPTH {
            return Err(BencodeError::MaxDepthExceeded);
        }
        self.pos += 1; // skip 'd'
        let mut map = BTreeMap::new();
        let mut prev_key: Option<Vec<u8>> = None;
        loop {
            match self.peek() {
                None => return Err(BencodeError::UnexpectedEof),
                Some(b'e') => {
                    self.pos += 1;
                    return Ok(BValue::Dict(map));
                }
                Some(b'0'..=b'9') => {
                    self.bump_item()?;
                    let key = self.decode_bytes()?;
                    if !self.lenient {
                        if let Some(ref prev) = prev_key {
                            match prev.cmp(&key) {
                                Ordering::Equal => return Err(BencodeError::DuplicateDictKey),
                                Ordering::Greater => return Err(BencodeError::UnsortedDictKeys),
                                Ordering::Less => {}
                            }
                        }
                    }
                    let val = self.decode_value(next_depth)?;
                    if !self.lenient {
                        prev_key = Some(key.clone());
                    }
                    map.insert(key, val);
                }
                Some(_) => return Err(BencodeError::InvalidSyntax("dict key must be byte string")),
            }
        }
    }
}

/// Strictly decode a single bencode value, rejecting any trailing bytes.
pub fn decode(input: &[u8]) -> Result<BValue, BencodeError> {
    let (value, rest) = decode_prefix(input)?;
    if !rest.is_empty() {
        return Err(BencodeError::TrailingBytes(rest.len()));
    }
    Ok(value)
}

/// Strictly decode a single bencode value from the front of `input` and return remaining bytes.
pub fn decode_prefix(input: &[u8]) -> Result<(BValue, &[u8]), BencodeError> {
    if input.len() > MAX_BYTES {
        return Err(BencodeError::MaxBytesExceeded);
    }
    let mut decoder = Decoder::new(input, false, MAX_ITEMS);
    let value = decoder.decode_value(0)?;
    Ok((value, &input[decoder.pos..]))
}

/// Decode a single bencode value enforcing all safety bounds while tolerating unsorted/duplicate
/// dict keys (last value wins) and ignoring trailing bytes.
pub fn decode_lenient(input: &[u8]) -> Result<BValue, BencodeError> {
    decode_lenient_with_max_items(input, MAX_ITEMS)
}

/// Decode a single bencode value leniently with an explicit item-count limit while still
/// enforcing `MAX_BYTES` and `MAX_DEPTH`.
pub fn decode_lenient_with_max_items(
    input: &[u8],
    max_items: usize,
) -> Result<BValue, BencodeError> {
    let (value, _) = decode_prefix_lenient_with_max_items(input, max_items)?;
    Ok(value)
}

/// Decode a single bencode value from the front of `input` enforcing all safety bounds while
/// tolerating unsorted/duplicate dict keys (last value wins), returning any remaining bytes.
pub fn decode_prefix_lenient(input: &[u8]) -> Result<(BValue, &[u8]), BencodeError> {
    decode_prefix_lenient_with_max_items(input, MAX_ITEMS)
}

fn decode_prefix_lenient_with_max_items(
    input: &[u8],
    max_items: usize,
) -> Result<(BValue, &[u8]), BencodeError> {
    if input.len() > MAX_BYTES {
        return Err(BencodeError::MaxBytesExceeded);
    }
    let mut decoder = Decoder::new(input, true, max_items);
    let value = decoder.decode_value(0)?;
    Ok((value, &input[decoder.pos..]))
}

/// Encode a `BValue` into canonical bencode bytes with sorted dictionary keys.
pub fn encode(value: &BValue) -> Vec<u8> {
    let mut out = Vec::new();
    encode_into(value, &mut out);
    out
}

fn write_usize_ascii(mut value: usize, out: &mut Vec<u8>) {
    let mut buf = [0u8; 24];
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[pos..]);
}

fn write_i64_ascii(value: i64, out: &mut Vec<u8>) {
    if value < 0 {
        out.push(b'-');
    }
    let mut mag = value.unsigned_abs();
    let mut buf = [0u8; 24];
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (mag % 10) as u8;
        mag /= 10;
        if mag == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[pos..]);
}

/// Append canonical bencode representation of `value` into `out`.
pub fn encode_into(value: &BValue, out: &mut Vec<u8>) {
    match value {
        BValue::Int(v) => {
            out.push(b'i');
            write_i64_ascii(*v, out);
            out.push(b'e');
        }
        BValue::Bytes(bytes) => {
            write_usize_ascii(bytes.len(), out);
            out.push(b':');
            out.extend_from_slice(bytes);
        }
        BValue::List(items) => {
            out.push(b'l');
            for item in items {
                encode_into(item, out);
            }
            out.push(b'e');
        }
        BValue::Dict(map) => {
            out.push(b'd');
            for (k, v) in map {
                write_usize_ascii(k.len(), out);
                out.push(b':');
                out.extend_from_slice(k);
                encode_into(v, out);
            }
            out.push(b'e');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_encoding_and_sorted_dict_keys() {
        let mut dict = BTreeMap::new();
        dict.insert(b"z".to_vec(), BValue::Int(-42));
        dict.insert(b"a".to_vec(), BValue::Bytes(b"hello".to_vec()));
        dict.insert(
            b"l".to_vec(),
            BValue::List(vec![BValue::Int(0), BValue::Bytes(b"".to_vec())]),
        );
        let original = BValue::Dict(dict);

        let encoded = encode(&original);
        assert_eq!(encoded, b"d1:a5:hello1:lli0e0:e1:zi-42ee");
        assert_eq!(decode(&encoded).unwrap(), original);
    }

    #[test]
    fn decode_prefix_preserves_trailing_piece_bytes() {
        let mut payload = b"d8:msg_typei1e5:piecei0e10:total_sizei4ee".to_vec();
        payload.extend_from_slice(b"\xde\xad\xbe\xef");

        let (val, rest) = decode_prefix(&payload).unwrap();
        assert_eq!(val.dict_get_int(b"msg_type"), Some(1));
        assert_eq!(val.dict_get_int(b"total_size"), Some(4));
        assert_eq!(rest, b"\xde\xad\xbe\xef");
        assert!(matches!(
            decode(&payload),
            Err(BencodeError::TrailingBytes(4))
        ));
    }

    #[test]
    fn rejects_depth_bomb_beyond_max_depth() {
        let mut ok_nested = vec![b'l'; MAX_DEPTH];
        ok_nested.push(b'e');
        ok_nested.extend(std::iter::repeat_n(b'e', MAX_DEPTH - 1));
        assert!(decode(&ok_nested).is_ok());

        let mut bomb = vec![b'l'; MAX_DEPTH + 1];
        bomb.extend(std::iter::repeat_n(b'e', MAX_DEPTH + 1));
        assert_eq!(decode(&bomb), Err(BencodeError::MaxDepthExceeded));
    }

    #[test]
    fn rejects_huge_length_prefixes_without_allocating() {
        assert_eq!(
            decode(b"999999999999999:abc"),
            Err(BencodeError::MaxBytesExceeded)
        );
        assert_eq!(decode(b"10485761:a"), Err(BencodeError::MaxBytesExceeded));
        assert_eq!(decode(b"500:abc"), Err(BencodeError::LengthOverflow));
    }

    #[test]
    fn rejects_invalid_integers_and_unsorted_or_duplicate_keys() {
        assert_eq!(decode(b"i-0e"), Err(BencodeError::InvalidInteger));
        assert_eq!(decode(b"i01e"), Err(BencodeError::InvalidInteger));
        assert_eq!(decode(b"i-01e"), Err(BencodeError::InvalidInteger));
        assert_eq!(decode(b"ie"), Err(BencodeError::InvalidInteger));
        assert_eq!(
            decode(b"d1:bi1e1:ai2ee"),
            Err(BencodeError::UnsortedDictKeys)
        );
        assert_eq!(
            decode(b"d1:ai1e1:ai2ee"),
            Err(BencodeError::DuplicateDictKey)
        );
    }

    #[test]
    fn rejects_item_count_bomb() {
        let mut list = Vec::with_capacity(2 + (MAX_ITEMS + 1) * 3);
        list.push(b'l');
        for _ in 0..=MAX_ITEMS {
            list.extend_from_slice(b"i0e");
        }
        list.push(b'e');
        assert_eq!(decode(&list), Err(BencodeError::MaxItemsExceeded));
    }

    #[test]
    fn lenient_decode_allows_unsorted_duplicate_and_trailing_but_keeps_bounds() {
        let unsorted_dup = b"d1:bi1e1:ai2e1:ai9eetrail";
        assert!(decode(unsorted_dup).is_err());

        let val = decode_lenient(unsorted_dup).unwrap();
        assert_eq!(val.dict_get_int(b"b"), Some(1));
        assert_eq!(val.dict_get_int(b"a"), Some(9));

        let (pref_val, rest) = decode_prefix_lenient(unsorted_dup).unwrap();
        assert_eq!(pref_val.dict_get_int(b"a"), Some(9));
        assert_eq!(rest, b"trail");

        let mut bomb = vec![b'l'; MAX_DEPTH + 1];
        bomb.extend(std::iter::repeat_n(b'e', MAX_DEPTH + 1));
        assert_eq!(decode_lenient(&bomb), Err(BencodeError::MaxDepthExceeded));
        assert_eq!(
            decode_lenient(b"999999999999999:abc"),
            Err(BencodeError::MaxBytesExceeded)
        );
    }
}

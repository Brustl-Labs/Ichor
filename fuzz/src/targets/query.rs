//! In-process fuzz target for `ichor-query` binary cache decoding and content fingerprinting.

use ichor_query::{
    decode_disk_cache, fingerprint_bytes, fingerprint_str, CACHE_FORMAT_VERSION, CACHE_MAGIC,
};

use crate::FuzzTarget;

pub struct QueryTarget;

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl FuzzTarget for QueryTarget {
    const NAME: &'static str = "fuzz_query";

    fn run(data: &[u8]) {
        // 1. Fuzz fingerprinting directly.
        let _ = fingerprint_bytes(data);
        let lossy = String::from_utf8_lossy(data);
        let _ = fingerprint_str(&lossy);

        // 2. Fuzz raw binary cache bytes (tests magic/version/checksum rejection).
        let _ = decode_disk_cache(data, "0.1.0");

        // 3. Construct a header+checksum-valid envelope around `data` so the fuzzer
        //    reaches deep into `BinReader` AST/signature/memo deserialization.
        let ver = b"0.1.0";
        let mut payload = Vec::with_capacity(CACHE_MAGIC.len() + 4 + 4 + ver.len() + data.len() + 8);
        payload.extend_from_slice(CACHE_MAGIC);
        payload.extend_from_slice(&CACHE_FORMAT_VERSION.to_le_bytes());
        payload.extend_from_slice(&(ver.len() as u32).to_le_bytes());
        payload.extend_from_slice(ver);
        payload.extend_from_slice(data);
        let checksum = fnv1a_64(&payload);
        payload.extend_from_slice(&checksum.to_le_bytes());
        let _ = decode_disk_cache(&payload, "0.1.0");
    }
}
